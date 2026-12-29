// SPDX-License-Identifier: GPL-3.0-only

//! Makes a copy of a video with as many pictures a second as the screen can show. An AI draws the ones in between, once.

use std::{
    fs,
    io::BufWriter,
    mem::ManuallyDrop,
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use cosmic_config::{Config, ConfigGet, ConfigSet};
use gst::prelude::*;
use image::{
    ExtendedColorType, ImageEncoder,
    codecs::png::{CompressionType, FilterType, PngEncoder},
};
use kosmicengine::{Making, Wallpaper, artist};
use rustix::process::{Pid, Signal, kill_process};

use crate::{
    player::{Video, seamless},
    screen::Screen,
};

/// Newer ones and slower ways to use them come a bit closer to pictures that they did not get to see. But then everything
/// rests for a moment at every real picture, or the ones in between are softer.
const MODEL: &str = "rife-v4.18";
/// The first look is at small pictures, in blocks.
const SMALL: (usize, usize) = (960, 540);
const BLOCK: usize = 20;
/// 10 bits, or skies and fog get stripes. This takes longer than the AI, but only once.
pub const ENCODER: &str = "videoconvert dither=none ! video/x-raw, format=I420_10LE \
                           ! x265enc speed-preset=slower option-string=crf=15";
/// How often it looks whether it should go on
pub const STEP: Duration = Duration::from_millis(500);

/// What a first look at a picture tells
#[derive(Clone, Copy, Default)]
struct Glance {
    /// How much the place that changed most is another one than in the picture before
    change: f32,
    /// The same for all of the picture
    step: f32,
    sharp: f32,
}

/// The pictures of a video that are worth keeping
struct Film {
    pictures: Vec<usize>,
    /// How many the video has for each of them
    every: f64,
}

/// How many real pictures there are among so many of a video, for example 24 of 60. The slowest film comes first.
const FILMS: [(u32, u32); 8] = [
    (1, 5),
    (1, 4),
    (1, 3),
    (2, 5),
    (5, 12),
    (1, 2),
    (4, 5),
    (5, 6),
];

/// The pictures of the film that the video was made of, which are evenly spread over its time. Many videos with 60
/// pictures a second have only 24 of them, and show each two or three times.
fn real(video: &[Glance]) -> Film {
    let all = || Film {
        pictures: (0..video.len()).collect(),
        every: 1.0,
    };
    let mut sorted: Vec<f32> = video.iter().skip(1).map(|glance| glance.change).collect();
    sorted.sort_by(f32::total_cmp);
    let Some(large) = sorted.get(sorted.len() * 9 / 10) else {
        return all();
    };
    if *large <= 0.0 {
        return all(); // nothing moves
    }
    // One large change does not make up for many small ones.
    let changes: Vec<f32> = (video.iter().enumerate())
        .map(|(at, glance)| {
            if at == 0 {
                0.0
            } else {
                (glance.change / large).min(0.5)
            }
        })
        .collect();
    // Less than that is only compression.
    let noise = (large / 10.0).max(1.0);
    let moved = |at: usize| {
        if video[at].change > noise {
            changes[at]
        } else {
            0.0
        }
    };
    let all_moved: f32 = (0..video.len()).map(moved).sum();
    let films = FILMS.iter().rev().flat_map(|(film, video)| {
        let every = f64::from(*video) / f64::from(*film);
        [every * 1.001, every] // films in America run a thousandth slower
    });
    // How good a film is: what it keeps, less a bit for every picture in which nothing is new
    let good = |film: &Film| -> f32 {
        let new = film.pictures.iter().map(|at| moved(*at));
        new.map(|moved| if moved > 0.0 { moved } else { -0.3 })
            .sum()
    };
    films
        .filter_map(|every| {
            let pictures = rhythm(&changes, every)?;
            Some(Film { pictures, every })
        })
        .filter(|film| {
            let kept: f32 = film.pictures.iter().map(|at| moved(*at)).sum();
            all_moved - kept <= all_moved * 0.03
        })
        .max_by(|one, two| good(one).total_cmp(&good(two)))
        .map_or_else(all, |mut film| {
            // The last time that a picture is repeated, it had the most time to get good.
            let next = film.pictures.iter().skip(1).copied().chain([video.len()]);
            film.pictures = next.map(|next| next - 1).collect();
            film
        })
}

/// Where new pictures start, if there is one in `every` so many: the way that leaves out the least changes.
fn rhythm(changes: &[f32], every: f64) -> Option<Vec<usize>> {
    // The video may start in the middle of the rhythm.
    let starts = [0.0, 0.25, 0.5, 0.75].map(|part| part * every);
    let all = starts
        .iter()
        .filter_map(|from| rhythm_from(changes, every, *from));
    all.max_by(|one, two| one.0.total_cmp(&two.0))
        .map(|(_, film)| film)
}

/// The same if the exact place of the first picture is `from`, and how good that is
fn rhythm_from(changes: &[f32], every: f64, from: f64) -> Option<(f32, Vec<usize>)> {
    /// So far from its exact place a picture may start.
    const FAR: usize = 4;
    let exact = |picture: usize| picture as f64 * every + from;
    let count = ((changes.len() as f64 - from) / every).round() as usize;
    let first = |picture: usize| match picture {
        0 => 0,
        _ => (exact(picture).round() as usize).saturating_sub(FAR),
    };
    // For every picture and each place it may start at: how good that is, and where the one before it starts
    let mut ways = vec![vec![(0.0_f32, 0_usize)]];
    for picture in 1..=count {
        let before = &ways[picture - 1];
        let way = |at: usize| {
            let from = (before.iter().enumerate())
                .map(|(way, (good, _))| (*good, first(picture - 1) + way))
                .filter(|(good, start)| *start < at && good.is_finite());
            let from = from.max_by(|one, two| one.0.total_cmp(&two.0));
            let off = (at as f64 - exact(picture)).abs() as f32;
            let change = changes.get(at).copied().unwrap_or_default();
            from.map_or((f32::NEG_INFINITY, 0), |(good, start)| {
                (good + change - (off - 1.0).max(0.0) * 0.1, start)
            })
        };
        let last = exact(picture).round() as usize + FAR;
        ways.push((first(picture)..=last).map(way).collect());
    }
    // After the last one comes the end.
    let mut at = changes.len();
    let (good, _) = *ways[count].get(at.checked_sub(first(count))?)?;
    let mut starts = Vec::new();
    for picture in (1..=count).rev() {
        at = ways[picture][at - first(picture)].1;
        starts.push(at);
    }
    starts.reverse();
    (good.is_finite() && count > 0).then_some((good, starts))
}

/// Without the ones that another program already put in between. Our AI makes better ones from the rest.
fn filmed(video: &[Glance], film: Film) -> Film {
    let real = &film.pictures;
    if real.len() < 20 {
        return film;
    }
    let steps: Vec<f32> = (real.windows(2))
        .map(|two| {
            video[two[0] + 1..=two[1]]
                .iter()
                .map(|glance| glance.step)
                .sum()
        })
        .collect();
    // For every second one: how many are softer than those next to them, and how uneven the movement around them is
    let look = |start: usize| {
        let (mut all, mut soft, mut uneven) = (0.0, 0.0, 0.0);
        for at in (start..real.len() - 1).step_by(2) {
            let sharp = |at: usize| video[real[at]].sharp;
            all += 1.0;
            soft += f32::from(sharp(at) * 2.0 < sharp(at - 1) + sharp(at + 1));
            uneven += (steps[at - 1] - steps[at]).abs();
        }
        (soft / all, uneven / all)
    };
    let (odd, even) = (look(1), look(2));
    let made_up = |one: (f32, f32), other: (f32, f32)| {
        one.0 > 0.95 && other.0 < 0.05 && one.1 * 2.0 < other.1
    };
    let keep = match (made_up(odd, even), made_up(even, odd)) {
        (true, _) => 0,
        (_, true) => 1,
        _ => return film,
    };
    Film {
        pictures: real.iter().skip(keep).step_by(2).copied().collect(),
        every: film.every * 2.0,
    }
}

/// How many pictures there are for each one of the film: as many as the screen can show. Only quarters, so a piece of the
/// film gets a whole number of them.
fn times(film: f64, screen: f64) -> f64 {
    // The screen of a 180 Hz monitor can have 179.98.
    ((screen + 0.1) / film * 4.0).floor() / 4.0
}

/// A part of the film that the AI works on at once
struct Piece {
    /// So many pictures of the film it is long.
    film: usize,
    /// So many the AI gets: also the next one, and more until what it makes of them is a whole number.
    given: usize,
    /// So many of those that come out belong to it.
    kept: usize,
}

impl Piece {
    /// A second or two. The pictures of all pieces at once would not fit on many disks.
    const LONG: usize = 24;

    /// The one that starts at the picture `from`. `around`: from the last one it goes on to the first one.
    fn at(from: usize, film: usize, around: bool, times: f64) -> Option<Self> {
        let steps = if around { film } else { film.saturating_sub(1) };
        let left = steps.checked_sub(from).filter(|left| *left > 0)?;
        let film = left.min(Self::LONG);
        let kept = (film as f64 * times).floor() as usize;
        let whole = if (times * 2.0).fract() == 0.0 { 2 } else { 4 };
        Some(Self {
            film,
            given: (film + 1).next_multiple_of(whole),
            // The very last picture has nothing to go to, but it is there.
            kept: kept + usize::from(left == film && !around),
        })
    }
}

/// How large the copy is: as the video, but not larger than it takes to cover the screen. Encoders want even numbers, and
/// GStreamer starts every row at a multiple of four.
// shortcut: a wallpaper that is zoomed in later gets a bit softer, make it larger by its zoom if that bothers someone
pub fn cover(video: (u32, u32), screen: (u32, u32)) -> (u32, u32) {
    let whole = |two: (u32, u32)| (f64::from(two.0.max(1)), f64::from(two.1.max(1)));
    let (video, screen) = (whole(video), whole(screen));
    let scale = (screen.0 / video.0).max(screen.1 / video.1).min(1.0);
    let to = |pixels: f64, step: f64| ((pixels * scale / step).round() * step).max(step) as u32;
    (to(video.0, 4.0), to(video.1, 2.0))
}

/// Looks at every picture of a video. `go_on` is asked now and then.
fn glances(video: &Video, go_on: &mut impl FnMut() -> bool) -> Result<Option<Vec<Glance>>> {
    let (width, height) = SMALL;
    let row = |bytes: &[u8], y: usize| -> Vec<f32> {
        let row = &bytes[y * width..][..width];
        row.iter().map(|byte| f32::from(*byte)).collect()
    };
    let mut all: Vec<Glance> = Vec::new();
    let mut before: Option<Vec<u8>> = None;
    while let Some(picture) = video.next()? {
        let now = picture.map_readable()?.to_vec();
        let mut glance = Glance::default();
        if let Some(before) = &before {
            let mut blocks = vec![0_u32; (width / BLOCK) * (height / BLOCK)];
            for (at, (one, two)) in now.iter().zip(before).enumerate() {
                let (x, y) = (at % width / BLOCK, at / width / BLOCK);
                blocks[y * (width / BLOCK) + x] += u32::from(one.abs_diff(*two));
            }
            let pixels = (BLOCK * BLOCK) as f32;
            glance.change = blocks.iter().copied().max().unwrap_or_default() as f32 / pixels;
            glance.step = blocks.iter().sum::<u32>() as f32 / (width * height) as f32;
        }
        let mut edges = 0.0;
        for y in (1..height - 1).step_by(2) {
            let (up, here, down) = (row(&now, y - 1), row(&now, y), row(&now, y + 1));
            for x in 1..width - 1 {
                edges += (4.0 * here[x] - here[x - 1] - here[x + 1] - up[x] - down[x]).abs();
            }
        }
        glance.sharp = edges / (width * height / 2) as f32;
        all.push(glance);
        before = Some(now);
        if all.len().is_multiple_of(60) && !go_on() {
            return Ok(None);
        }
    }
    Ok(Some(all))
}

/// Saves pictures as a video.
pub struct Output {
    pipeline: gst::Pipeline,
    bus: gst::Bus,
    source: gst_app::AppSrc,
}

impl Output {
    /// `encoder` makes H.265 of pictures like `caps`.
    pub fn new(to: &Path, encoder: &str, caps: &gst::Caps) -> Result<Self> {
        let pipeline = gst::parse::launch(&format!(
            "appsrc name=source format=time block=true ! {encoder} ! h265parse \
             ! video/x-h265, stream-format=hvc1, alignment=au ! mp4mux ! filesink name=sink",
        ))?
        .downcast::<gst::Pipeline>()
        .map_err(|_| anyhow!("There is no pipeline"))?;
        let source = (pipeline.by_name("source"))
            .and_then(|source| source.downcast::<gst_app::AppSrc>().ok())
            .context("The pipeline has no source")?;
        source.set_caps(Some(caps));
        (pipeline.by_name("sink"))
            .context("The pipeline has no sink")?
            .set_property("location", to);
        let output = Self {
            bus: pipeline.bus().context("The pipeline has no bus")?,
            pipeline,
            source,
        };
        output.pipeline.set_state(gst::State::Playing)?;
        Ok(output)
    }

    pub fn add(&self, picture: gst::Buffer) -> Result<()> {
        if self.source.push_buffer(picture).is_err() {
            self.wait(gst::ClockTime::from_seconds(5))?;
            bail!("The video can't be written");
        }
        Ok(())
    }

    /// Whether everything is written, once there comes nothing more
    pub fn wait(&self, time: gst::ClockTime) -> Result<bool> {
        let end = self
            .bus
            .timed_pop_filtered(time, &[gst::MessageType::Eos, gst::MessageType::Error]);
        match end.as_ref().map(|message| message.view()) {
            Some(gst::MessageView::Error(err)) => bail!("{}", err.error()),
            end => Ok(end.is_some()),
        }
    }

    /// Writes the rest. Tells whether it got that far, `go_on` is asked meanwhile.
    pub fn finish(&self, go_on: &mut dyn FnMut() -> Result<bool>) -> Result<bool> {
        self.source.end_of_stream()?;
        while !self.wait(gst::ClockTime::from_mseconds(100))? {
            if !go_on()? {
                return Ok(false);
            }
        }
        self.pipeline.set_state(gst::State::Null)?;
        Ok(true)
    }
}

impl Drop for Output {
    fn drop(&mut self) {
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}

struct Writer {
    output: Output,
    size: (u32, u32),
    colors: Colors,
    /// In a second
    rate: f64,
    pictures: u64,
}

impl Writer {
    fn new(to: &Path, size: (u32, u32), colors: Colors, rate: f64) -> Result<Self> {
        let framerate = gst::Fraction::approximate_f64(rate).context("Its rate is strange")?;
        let caps = gst::Caps::builder("video/x-raw")
            .field("format", "Y444_10LE")
            .field("colorimetry", &colors.name)
            .field("width", i32::try_from(size.0)?)
            .field("height", i32::try_from(size.1)?)
            .field("framerate", framerate)
            .build();
        Ok(Self {
            output: Output::new(to, ENCODER, &caps)?,
            size,
            colors,
            rate,
            pictures: 0,
        })
    }

    fn add(&mut self, rgb: &[u8]) -> Result<()> {
        let time = |picture: u64| gst::ClockTime::from_seconds_f64(picture as f64 / self.rate);
        let (start, end) = (time(self.pictures), time(self.pictures + 1));
        self.pictures += 1;
        let mut buffer = gst::Buffer::from_mut_slice(self.colors.planes(rgb));
        if let Some(buffer) = buffer.get_mut() {
            buffer.set_pts(start);
            buffer.set_duration(end - start);
        }
        self.output.add(buffer)
    }
}

/// A folder that is gone afterwards, however it ends
pub struct Folder(pub PathBuf);

impl Folder {
    pub fn new(path: PathBuf) -> Result<Self> {
        let _ = fs::remove_dir_all(&path); // from a time when the PC was switched off
        fs::create_dir_all(&path)?;
        Ok(Self(path))
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Makes the copy of one wallpaper. The window can be closed meanwhile, it follows over the settings.
pub struct Job {
    pub config: Config,
    pub id: String,
    /// It makes a loop, see [`crate::around`].
    around: bool,
    screen: Screen,
    /// Nobody rings it, but the screen wants to have one.
    bell: UnixStream,
    /// From 0 to 1
    done: f64,
    frames: Option<(f32, f32)>,
    /// For how long already, without pauses
    worked: Duration,
    /// Until when that is counted
    pub last: Instant,
    told: Option<Making>,
    /// The AI worked at least once.
    drew: bool,
}

/// Without that program there is no message, but the window tells it too.
pub fn notify(what: &str, more: &str) {
    let _ = Command::new("notify-send")
        .args(["--app-name=KosmicEngine", "--icon=video-x-generic", "--"])
        .args([what, more])
        .status();
}

/// The name that the AI wants for a picture
pub fn name(folder: &Path, picture: usize) -> PathBuf {
    folder.join(format!("{picture:08}.png"))
}

/// It should end before it is done.
pub struct Stopped;

/// `around`: a loop, and not more pictures a second
pub fn make(id: &str, around: bool) -> Result<()> {
    let config = crate::config()?;
    let now = config.get::<Option<Making>>("making").ok().flatten();
    ensure!(
        !now.is_some_and(|now| now.goes_on() && now.process != std::process::id()),
        "The AI works on another wallpaper right now"
    );
    let (_ringer, bell) = UnixStream::pair()?;
    let mut job = Job {
        config,
        id: id.into(),
        around,
        screen: Screen::new()?,
        bell,
        done: 0.0,
        frames: None,
        worked: Duration::ZERO,
        last: Instant::now(),
        told: None,
        drew: false,
    };
    job.tell(None)?;
    match if around { job.go_around() } else { job.run() } {
        Ok(Ok(())) => job.config.set("making", None::<Making>)?,
        Ok(Err(Stopped)) => {}
        Err(err) => {
            job.tell(Some(format!("{err:#}")))?;
            return Err(err);
        }
    }
    Ok(())
}

impl Job {
    /// Says how far it is, if that is news.
    fn tell(&mut self, problem: Option<String>) -> Result<()> {
        let left = self.worked.as_secs_f64() * (1.0 - self.done) / self.done / 60.0;
        let new = Making {
            id: self.id.clone(),
            done: (self.done * 100.0).floor() as f32 / 100.0,
            left: (self.worked > Duration::from_secs(20) && left.is_finite())
                .then_some(left.ceil() as u32),
            frames: self.frames,
            process: std::process::id(),
            problem,
            around: self.around,
        };
        if self.told.as_ref() != Some(&new) {
            self.config.set("making", Some(&new))?;
            self.told = Some(new);
        }
        Ok(())
    }

    /// The window takes the job out of the settings to stop it. Without its wallpaper there is nothing to do either.
    fn wanted(&self) -> bool {
        let making = self.config.get::<Option<Making>>("making");
        let list = self.config.get::<Vec<Wallpaper>>("list");
        making.is_ok_and(|now| now.is_some_and(|now| now.process == std::process::id()))
            && list.is_ok_and(|list| list.iter().any(|wallpaper| wallpaper.id == self.id))
    }

    /// To be asked again and again. Says how far it is, and waits as long as it should rest.
    pub fn go_on(&mut self, done: f64) -> Result<bool> {
        if self.last.elapsed() < STEP {
            return Ok(true);
        }
        self.worked += self.last.elapsed();
        self.done = done;
        let mut wait = Duration::ZERO;
        loop {
            self.screen.wait(&self.bell, Some(wait))?;
            self.last = Instant::now();
            if !self.wanted() {
                return Ok(false);
            }
            self.tell(None)?;
            if !crate::rests(&self.screen) {
                return Ok(true);
            }
            wait = STEP;
        }
    }

    pub fn wallpaper(&self) -> Result<Wallpaper> {
        ensure!(artist().is_dir(), "The AI for it is not installed");
        let list = self.config.get::<Vec<Wallpaper>>("list")?;
        (list.into_iter().find(|wallpaper| wallpaper.id == self.id))
            .context("There is no such wallpaper")
    }

    /// The size of the largest screen
    pub fn largest(&self) -> Result<(u32, u32)> {
        let sizes = self.screen.modes().into_iter().map(|mode| mode.0);
        sizes
            .max_by_key(|size| size.0 * size.1)
            .context("There is no screen")
    }

    fn run(&mut self) -> Result<Result<(), Stopped>> {
        let wallpaper = self.wallpaper()?;
        let file = wallpaper.original().context("Its file is gone")?;
        let screen = self.largest()?;
        let modes = self.screen.modes();
        let fastest = modes.iter().map(|mode| mode.1).fold(0.0, f64::max);

        let small = format!("format=GRAY8, width={}, height={}", SMALL.0, SMALL.1);
        let video = Video::open(&file, &small)?;
        let Some(glances) = glances(&video, &mut || self.wanted())? else {
            return Ok(Err(Stopped));
        };
        let size = cover(video.size().context("It has no size")?, screen);
        // Some files don't say how many pictures they have.
        let rate = video
            .rate()
            .filter(|rate| rate.numer() > 0)
            .map_or(glances.len() as f64 / video.length.seconds_f64(), |rate| {
                f64::from(rate.numer()) / f64::from(rate.denom())
            });
        let colors = video.colors().context("It has no colors")?;
        let colors = Colors::new(&colors);
        drop(video);
        let film = filmed(&glances, real(&glances));
        let rate = rate / film.every;
        let times = times(rate, fastest);
        ensure!(
            times > 1.0,
            "It already has as many pictures a second as your screen can show"
        );
        let frames = (rate as f32, (rate * times) as f32);
        self.frames = Some(frames);
        let around = seamless(&file)?;
        println!(
            "{}: {} real pictures, {rate:.2} a second, now {:.2}, {} x {}{}",
            wallpaper.name,
            film.pictures.len(),
            rate * times,
            size.0,
            size.1,
            if around { ", around" } else { "" }
        );

        let folder = file.parent().context("It has no folder")?;
        let work = Folder::new(folder.join("making"))?;
        let part = work.0.join("smooth.mp4");
        // Left as it is when this ends early: switched off, it would still work through all pictures it has, and the program
        // is over then anyway.
        let mut writer = ManuallyDrop::new(Writer::new(&part, size, colors, rate * times)?);
        if self
            .draw(&file, &film.pictures, around, times, &work.0, &mut writer)?
            .is_err()
        {
            return Ok(Err(Stopped));
        }
        if !writer.output.finish(&mut || self.go_on(1.0))? {
            return Ok(Err(Stopped));
        }

        // Only now, because someone may have changed the list meanwhile
        let mut list = self.config.get::<Vec<Wallpaper>>("list")?;
        let Some(wallpaper) = list.iter_mut().find(|wallpaper| wallpaper.id == self.id) else {
            return Ok(Err(Stopped));
        };
        let smooth = wallpaper.smooth();
        fs::rename(part, &smooth)?;
        wallpaper.file = smooth
            .to_str()
            .context("Its folder has a strange name")?
            .into();
        wallpaper.frames = Some(frames);
        let _ = fs::remove_file(wallpaper.around()); // that was made of the copy from before
        let name = wallpaper.name.clone();
        self.config.set("list", list)?;
        notify(
            &format!("{name} is smoother now"),
            &kosmicengine::frames(frames),
        );
        Ok(Ok(()))
    }

    /// Gives the film to the AI, piece by piece, and what it makes to the writer.
    fn draw(
        &mut self,
        file: &Path,
        film: &[usize],
        around: bool,
        times: f64,
        work: &Path,
        writer: &mut Writer,
    ) -> Result<Result<(), Stopped>> {
        let size = writer.size;
        let (given, start) = (work.join("given"), work.join("start"));
        fs::create_dir(&given)?;
        fs::create_dir(&start)?;
        let video = Video::open(
            file,
            &format!("format=Y444, width={}, height={}", size.0, size.1),
        )?;
        let (mut at, mut have, mut from) = (0, 0, 0);
        self.last = Instant::now();
        while let Some(piece) = Piece::at(from, film.len(), around, times) {
            while have < from + piece.given {
                if have < film.len() {
                    let picture = video.next()?.context("It is shorter than before")?;
                    at += 1;
                    if at - 1 < film[have] {
                        continue;
                    }
                    let rgb = writer.colors.rgb(&picture.map_readable()?);
                    save(&rgb, size, &name(&given, have))?;
                    if have < 4 {
                        fs::hard_link(name(&given, have), name(&start, have))?;
                    }
                } else {
                    // After the last one comes the first one again. Or nothing, then these only fill it up.
                    let again = match around {
                        true => name(&start, (have - film.len()) % film.len()),
                        false => name(&given, film.len() - 1),
                    };
                    fs::hard_link(again, name(&given, have))?;
                }
                have += 1;
            }
            let steps = film.len() as f64;
            // The AI is the first half of it.
            let part = (from as f64 / steps, piece.film as f64 / steps / 2.0);
            let new = Folder::new(work.join("new"))?;
            let count = (piece.given as f64 * times) as usize;
            if self.ask(&given, &new.0, count, part)?.is_err() {
                return Ok(Err(Stopped));
            }
            for picture in 1..=piece.kept {
                let written = 1.0 + picture as f64 / piece.kept as f64;
                if !self.go_on(part.0 + part.1 * written)? {
                    return Ok(Err(Stopped));
                }
                writer.add(&image::open(name(&new.0, picture))?.into_rgb8())?;
            }
            from += piece.film;
            for old in from - piece.film..from {
                fs::remove_file(name(&given, old))?;
            }
        }
        Ok(Ok(()))
    }

    /// Runs the AI once: `count` pictures from those in `given`. `part` is how much is done before, and how much this is.
    pub fn ask(
        &mut self,
        given: &Path,
        new: &Path,
        count: usize,
        part: (f64, f64),
    ) -> Result<Result<(), Stopped>> {
        let log = new.with_file_name("log");
        for tries in 1.. {
            let mut artist = Command::new(artist().join("rife-ncnn-vulkan"))
                .arg("-i")
                .arg(given)
                .arg("-o")
                .arg(new)
                .arg("-m")
                .arg(artist().join(MODEL))
                .args(["-n", &count.to_string(), "-f", "%08d.png", "-j", "1:2:4"])
                .stdout(Stdio::null())
                .stderr(fs::File::create(&log)?)
                .spawn()
                .context("The AI does not start")?;
            let ended = self.watch(&mut artist, new, count, part);
            if !matches!(ended, Ok(Some(_))) {
                let _ = artist.kill();
                let _ = artist.wait();
            }
            let Some(good) = ended? else {
                return Ok(Err(Stopped));
            };
            if good && fs::read_dir(new)?.count() == count {
                self.drew = true;
                break;
            }
            // When it worked before, something else needs the memory of the graphics card right now.
            if !self.drew || tries == 10 {
                bail!(
                    "The AI did not make it: {}",
                    reason(&fs::read_to_string(&log)?)
                );
            }
            let again = Instant::now() + crate::minute();
            while Instant::now() < again {
                self.screen.wait(&self.bell, Some(STEP))?;
                if !self.wanted() {
                    return Ok(Err(Stopped));
                }
            }
            self.last = Instant::now();
        }
        Ok(Ok(()))
    }

    /// Until the AI is ready. Tells whether that went well, or nothing if it should stop.
    fn watch(
        &mut self,
        artist: &mut Child,
        new: &Path,
        count: usize,
        part: (f64, f64),
    ) -> Result<Option<bool>> {
        let process = Pid::from_child(artist);
        let mut paused = false;
        let start = Instant::now();
        loop {
            if let Some(status) = artist.try_wait()? {
                return Ok(Some(status.success()));
            }
            // Small pictures are ready long before the first step is over.
            let soon = Duration::from_millis(20) + start.elapsed() / 4;
            self.screen.wait(&self.bell, Some(soon.min(STEP)))?;
            if !paused {
                self.worked += self.last.elapsed();
            }
            self.last = Instant::now();
            let pause = crate::rests(&self.screen);
            if pause != paused {
                paused = pause;
                kill_process(process, if pause { Signal::STOP } else { Signal::CONT })?;
            }
            if !self.wanted() {
                return Ok(None);
            }
            let ready = fs::read_dir(new)?.count() as f64 / count as f64;
            self.done = part.0 + part.1 * ready;
            self.tell(None)?;
        }
    }
}

/// The last thing it said, apart from what it tells about the graphics card
fn reason(log: &str) -> &str {
    let mut lines = log.lines().rev().map(str::trim);
    lines
        .find(|line| !line.is_empty() && !line.starts_with('['))
        .unwrap_or("it crashed")
}

/// How a video stores its colors: as brightness and two differences to it. The AI wants red, green and blue. GStreamer is up
/// to three of 255 steps off on the way there, and what it adds on the way back does not make that good.
#[derive(Clone, Debug, PartialEq)]
pub struct Colors {
    /// How much of the brightness is red and blue
    red: f32,
    blue: f32,
    /// Where black is, how far white is from it, and how far the differences go
    black: f32,
    white: f32,
    most: f32,
    /// What GStreamer calls it
    name: String,
}

impl Colors {
    pub fn new(colors: &gst_video::VideoColorimetry) -> Self {
        let (red, blue) = colors.matrix().kr_kb().unwrap_or((0.2126, 0.0722));
        let full = colors.range() == gst_video::VideoColorRange::Range0_255;
        let (black, white, most) = if full {
            (0.0, 255.0, 255.0)
        } else {
            (16.0, 219.0, 224.0)
        };
        Self {
            red: red as f32,
            blue: blue as f32,
            black,
            white,
            most,
            name: colors.to_string(),
        }
    }

    /// From three planes, 8 bits each
    pub fn rgb(&self, planes: &[u8]) -> Vec<u8> {
        let (light, rest) = planes.split_at(planes.len() / 3);
        let (blues, reds) = rest.split_at(light.len());
        let mut rgb = Vec::with_capacity(planes.len());
        for ((light, blue), red) in light.iter().zip(blues).zip(reds) {
            let light = (f32::from(*light) - self.black) / self.white;
            let r = light + 2.0 * (1.0 - self.red) * (f32::from(*red) - 128.0) / self.most;
            let b = light + 2.0 * (1.0 - self.blue) * (f32::from(*blue) - 128.0) / self.most;
            let g = (light - self.red * r - self.blue * b) / (1.0 - self.red - self.blue);
            // `as` stops at 0 and 255.
            rgb.extend([r, g, b].map(|color| (color * 255.0).round() as u8));
        }
        rgb
    }

    /// To three planes, 10 bits each
    pub fn planes(&self, rgb: &[u8]) -> Vec<u8> {
        let size = rgb.len() / 3 * 2;
        let mut planes = vec![0; size * 3];
        let (lights, rest) = planes.split_at_mut(size);
        let (blues, reds) = rest.split_at_mut(size);
        let to = (lights.chunks_exact_mut(2).zip(blues.chunks_exact_mut(2)))
            .zip(reds.chunks_exact_mut(2));
        for (rgb, ((light, blue), red)) in rgb.chunks_exact(3).zip(to) {
            let [r, g, b] = [rgb[0], rgb[1], rgb[2]].map(|color| f32::from(color) / 255.0);
            let y = self.red * r + (1.0 - self.red - self.blue) * g + self.blue * b;
            let difference =
                |color: f32, part: f32| 128.0 + self.most * (color - y) / (2.0 * (1.0 - part));
            let ten = |value: f32| ((value * 4.0).round() as u16).min(1023).to_le_bytes();
            light.copy_from_slice(&ten(self.black + self.white * y));
            blue.copy_from_slice(&ten(difference(b, self.blue)));
            red.copy_from_slice(&ten(difference(r, self.red)));
        }
        planes
    }
}

/// Fast to write and read, because it is gone soon.
pub fn save(picture: &[u8], size: (u32, u32), to: &Path) -> Result<()> {
    let file = BufWriter::new(fs::File::create(to)?);
    let png = PngEncoder::new_with_quality(file, CompressionType::Fast, FilterType::Sub);
    Ok(png.write_image(picture, size.0, size.1, ExtendedColorType::Rgb8)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A video that shows every picture of a film as often as `holds` says, in turns. The film never moves evenly.
    fn video(holds: &[usize], pictures: usize) -> (Vec<Glance>, Vec<usize>) {
        let (mut video, mut last) = (Vec::new(), Vec::new());
        for (picture, hold) in holds.iter().cycle().take(pictures).enumerate() {
            let moved = 20.0 + 15.0 * (picture as f32 * 0.7).sin();
            for again in 0..*hold {
                // A repeated picture is a bit different too, because the video is compressed.
                let change = if again == 0 { moved } else { 0.3 };
                video.push(Glance {
                    change,
                    step: change / 20.0,
                    sharp: 14.0,
                });
            }
            last.push(video.len() - 1);
        }
        (video, last)
    }

    #[test]
    fn finds_the_film_in_a_video() {
        for holds in [
            &[1][..],
            &[2],
            &[2, 3],
            &[3, 2, 2, 3],
            &[3, 1, 1, 1, 1, 1, 1, 1],
            &[1, 1, 1, 1, 2],
            &[5],
        ] {
            let (video, film) = video(holds, 120);
            let found = real(&video);
            assert_eq!(found.pictures, film, "{holds:?}");
            let every = video.len() as f64 / film.len() as f64;
            assert!((found.every - every).abs() < 0.01, "{holds:?}");
        }
    }

    #[test]
    fn a_film_that_stands_still_for_a_while_keeps_its_rhythm() {
        let (mut video, film) = video(&[2, 3], 120);
        for glance in &mut video[100..160] {
            (glance.change, glance.step) = (0.2, 0.0);
        }
        assert_eq!(real(&video).pictures.len(), film.len());
    }

    #[test]
    fn slow_movement_is_no_repetition() {
        let slow = vec![
            Glance {
                change: 1.2,
                step: 0.1,
                sharp: 9.0,
            };
            200
        ];
        assert_eq!(real(&slow).pictures.len(), 200);
        assert_eq!(real(&vec![Glance::default(); 200]).pictures.len(), 200); // or nothing moves at all
        assert_eq!(real(&slow[..1]).pictures, [0]);
        assert_eq!(real(&[]).pictures, [0; 0]);
    }

    #[test]
    fn as_many_pictures_as_the_screen_shows() {
        assert_eq!(times(24.0, 180.0), 7.5);
        assert_eq!(times(24.0, 179.98), 7.5); // what screens really have
        assert_eq!(times(23.976, 180.0), 7.5);
        assert_eq!(times(25.0, 144.0), 5.75);
        assert_eq!(times(48.0, 180.0), 3.75);
        assert_eq!(times(60.0, 180.0), 3.0);
        assert_eq!(times(60.0, 60.0), 1.0);
        assert_eq!(times(120.0, 60.0), 0.5);
    }

    /// Together the pieces are the whole video, whatever its length is.
    #[test]
    fn pieces_fit_together() {
        for (film, times) in [
            (192, 7.5),
            (191, 7.5),
            (156, 7.5),
            (25, 3.0),
            (24, 5.5),
            (2, 2.0),
            (3, 7.5),
            (384, 3.75),
            (25, 3.75),
            (3, 2.25),
            (2, 3.75),
        ] {
            for around in [true, false] {
                let (mut made, mut from) = (0, 0);
                while let Some(piece) = Piece::at(from, film, around, times) {
                    // RIFE spreads what it makes evenly over what it gets, and only takes whole numbers.
                    assert!((piece.given as f64 * times).fract() == 0.0);
                    assert!(piece.given >= 2);
                    // Up to the end there is always a next picture to go to.
                    let last = (piece.kept - 1) as f64 / times;
                    assert!(last <= (piece.given - 1) as f64, "{film} {times}");
                    assert_eq!(from as f64 * times, made as f64, "{film} {times}");
                    made += piece.kept;
                    from += piece.film;
                }
                let steps = if around { film } else { film - 1 };
                let whole = (steps as f64 * times).floor() as usize;
                assert_eq!(
                    made,
                    if around { whole } else { whole + 1 },
                    "{film} {times} {around}"
                );
            }
        }
    }

    #[test]
    fn covers_the_screen_and_is_not_larger_than_the_video() {
        let screen = (2560, 1440);
        assert_eq!(cover((3840, 2160), screen), screen);
        assert_eq!(cover(screen, screen), screen);
        assert_eq!(cover((1920, 1080), screen), (1920, 1080));
        assert_eq!(cover((1080, 1920), (1920, 1080)), (1080, 1920));
        assert_eq!(cover((3840, 1600), screen), (3456, 1440));
        assert_eq!(cover((1366, 767), screen), (1368, 768));
    }

    #[test]
    fn colors_are_the_same_after_going_there_and_back() {
        gst::init().unwrap();
        for name in ["bt709", "bt601", "bt2020", "1:4:0:0"] {
            let colors = Colors::new(&name.parse().unwrap());
            // Only colors that exist in all of them, others are cut off
            let lights: Vec<u8> = (80..=180).collect();
            let size = lights.len();
            for (blue, red) in [(128, 128), (110, 140), (150, 120), (128, 160), (100, 128)] {
                let planes = [lights.clone(), vec![blue; size], vec![red; size]].concat();
                let back = colors.planes(&colors.rgb(&planes));
                for (old, new) in planes.iter().zip(back.chunks_exact(2)) {
                    let new = f32::from(u16::from_le_bytes([new[0], new[1]])) / 4.0;
                    assert!(
                        (f32::from(*old) - new).abs() <= 0.75,
                        "{name}: {old} is {new}"
                    );
                }
            }
        }
        let colors = Colors::new(&"bt709".parse().unwrap());
        assert_eq!(colors.rgb(&[16, 128, 128]), [0, 0, 0]);
        assert_eq!(colors.rgb(&[235, 128, 128]), [255, 255, 255]);
        assert_eq!(colors.rgb(&[63, 102, 240]), [255, 1, 0]);
        let full = Colors::new(&"1:4:0:0".parse().unwrap());
        assert_eq!(full.rgb(&[0, 128, 128]), [0, 0, 0]);
        assert_eq!(full.rgb(&[255, 128, 128]), [255, 255, 255]);
    }

    #[test]
    fn the_reason_is_not_the_name_of_the_card() {
        let card = "[0 a graphics card]  fp16=1\n";
        assert_eq!(
            reason(&format!("{card}vkAllocateMemory failed\n\n{card}")),
            "vkAllocateMemory failed"
        );
        assert_eq!(reason(card), "it crashed");
    }

    /// Prints what it finds in a list of `change step sharp`.
    #[test]
    #[ignore = "needs a file"]
    fn try_out() {
        let text = std::fs::read_to_string(std::env::var("GLANCES").unwrap()).unwrap();
        let glances = text.lines().map(|line| {
            let mut numbers = line.split(' ').map(|number| number.parse().unwrap());
            let mut next = || numbers.next().unwrap();
            Glance {
                change: next(),
                step: next(),
                sharp: next(),
            }
        });
        let video: Vec<Glance> = glances.collect();
        println!("FILM {:?}", filmed(&video, real(&video)).pictures);
    }

    /// What a program puts in the middle between two pictures is softer, and as far from the one as from the other.
    #[test]
    fn leaves_out_what_was_made_up_before() {
        let film = |soft: f32, uneven: f32| -> Vec<Glance> {
            (0..120)
                .map(|i| Glance {
                    change: 20.0,
                    step: 1.0 + 0.3 * ((i + 1) / 2 % 3) as f32 + uneven * (i % 2) as f32,
                    sharp: if i % 2 == 1 { 14.0 - soft } else { 14.0 },
                })
                .collect()
        };
        let all: Vec<usize> = (0..120).collect();
        let even: Vec<usize> = (0..120).step_by(2).collect();
        let filmed = |video: Vec<Glance>| {
            let film = Film {
                pictures: all.clone(),
                every: 1.25,
            };
            let film = filmed(&video, film);
            (film.pictures, film.every)
        };
        assert_eq!(filmed(film(0.4, 0.0)), (even, 2.5));
        assert_eq!(filmed(film(0.0, 0.0)), (all.clone(), 1.25));
        // Compressed videos can have a softer picture after every sharp one too, but those were filmed.
        assert_eq!(filmed(film(0.4, 0.5)), (all.clone(), 1.25));
    }
}
