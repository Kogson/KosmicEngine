// SPDX-License-Identifier: GPL-3.0-only

//! AI improve: makes a copy of a video with as many pictures a second as the screen can show, and with a loop if it has none.
//! It takes minutes, but only once.

use std::{
    collections::{BTreeSet, HashMap},
    fs,
    mem::ManuallyDrop,
    ops::Range,
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
};

use anyhow::{Context, Result, bail, ensure};
use cosmic_config::{ConfigGet, ConfigSet};
use image::RgbImage;
use kosmicengine::{Wallpaper, frames, workshop};

use crate::{
    artist::{Artist, Drawing, Folder, Moment},
    colors::{Colors, eight, lost, smaller, whole},
    job::{Job, Stopped, at_once},
    loops::{Output, cover, mix},
    player::{Video, its_picture},
    read::{self, Film, Step, goes_on},
    ways::{Kind, choices, needed, pace, seen, smooth, sudden},
};

/// A film with so many of the pictures that the screen can show has enough. It only gets a loop.
const ENOUGH: f64 = 0.95;
/// A moment so near to a real picture is that picture.
const NEAR: f64 = 0.01;
/// What takes even longer is hardly closer to the pictures. With `cutree` small things would stand still instead of moving, and
/// with less `psy` they would not move as evenly.
const ENCODER: &str = "x265enc speed-preset=slow option-string=crf=14:cutree=0:psy-rd=4:psy-rdoq=2";
/// It looks for a loop in small pictures, and then draws the best ones once more in full size. The best fades of each length
/// take part too.
const SMALL: (u32, u32) = (640, 360);
const BEST: usize = 3;
const LAST: usize = 8;
/// So large are the pictures in which it looks how sudden they are. Seeing all of a hard cut is as bad as resting for so many
/// steps, and less than that nobody sees at all.
const MIDDLE: (u32, u32) = (1280, 720);
const CUT: f32 = 4.0;
const NOTHING: f32 = 0.05;
/// So many pixels of the copy are made in one go. Twice as many have to fit into memory or on the disk. With less, starting the
/// AI would take too much of the time.
const BATCH: usize = 100 * 2560 * 1440;
/// So much free space it needs in the beginning, on the disk and in memory, and so much stays free.
const SPACE: u64 = 3 << 30;
const MEMORY: u64 = 6 << 30;
const FREE: u64 = 1 << 30;
/// So many pictures are made ready for the writer at once.
const AT_ONCE: usize = 8;
/// If more than that stand still in the copy, someone can see it.
const STILL: f64 = 0.03;

/// How a film goes around: after the picture `last` comes `first` again, so many steps later. Below 0 both go on together for
/// so long, and the one turns into the other.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Ring {
    first: usize,
    last: usize,
    gap: f64,
}

/// A picture of the copy: one of the video, or what was between two of them. In a fade there is so much of another one in it.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Shown {
    one: Moment,
    other: Option<(Moment, f64)>,
}

/// How many pictures a second the copy gets, and the film for that
fn goal(mut film: Film, screen: f64) -> (Film, f64) {
    if film.rate < screen * ENOUGH {
        return (film, screen);
    }
    // Then they all stay, and each at the time that the file says.
    for time in &mut film.times {
        *time = time.round();
    }
    let rate = film.rate;
    (film, rate)
}

/// Whether a copy with so many pictures a second would be the same: the film loops and never stops for a moment.
fn is_fine(film: &Film, rate: f64, steps: &[Step]) -> bool {
    // The file can be longer than that, because of its sound.
    let (all, last) = (steps.len() as f64, steps[steps.len() - 1].place);
    let length = last.saturating_sub(steps[0].place).seconds_f64() * all / (all - 1.0);
    rate == film.rate && (film.around).is_some_and(|around| around > length * rate - 0.5)
}

/// All pictures of the copy once around, so many a second. It starts with the picture `from` of the film, or with the nearest
/// one that is there alone.
fn plan(film: &Film, ring: &Ring, from: usize, rate: f64) -> Vec<Shown> {
    let (start, end) = (film.times[ring.first], film.times[ring.last]);
    let length = end - start + ring.gap;
    let count = (length / film.rate * rate).round().max(1.0);
    // What is between two pictures
    let between = |from: usize, to: usize, part: f64| {
        let (from, to) = (film.pictures[from], film.pictures[to]);
        let real = |picture| Moment {
            from: picture,
            to: picture,
            part: 0.0,
        };
        match part {
            part if part < NEAR || from == to => real(from),
            part if part > 1.0 - NEAR => real(to),
            part => Moment { from, to, part },
        }
    };
    let moment = |time: f64| {
        if time > end {
            return between(ring.last, ring.first, (time - end) / ring.gap);
        }
        let next = film.times.partition_point(|other| *other <= time);
        let next = next.clamp(ring.first + 1, ring.last);
        let times = [film.times[next - 1], film.times[next]];
        let part = (time - times[0]) / (times[1] - times[0]).max(f64::MIN_POSITIVE);
        // Something else comes after a cut, and until then it stands still.
        let cut = film.cuts.contains(&(next - 1)) && part <= 1.0 - NEAR;
        between(next - 1, next, if cut { 0.0 } else { part })
    };

    let both = (-ring.gap).max(0.0);
    let first = (film.times[from] - start).clamp(both, (end - start - both).max(both));
    let shown = |picture: f64| {
        let time = (first + picture * length / count).rem_euclid(length);
        let part = if time < both {
            smooth(time / both)
        } else {
            1.0
        };
        let (end, start) = (start + length + time, start + time);
        let (one, other) = match part {
            part if part >= 1.0 => (start, None),
            part if part <= 0.0 => (end, None),
            part => (end, Some((moment(start), part))),
        };
        Shown {
            one: moment(one),
            other,
        }
    };
    (0..count as usize)
        .map(|picture| shown(picture as f64))
        .collect()
}

/// The moments that the AI has to draw for these pictures
fn moments(shown: &[Shown]) -> impl Iterator<Item = Moment> + '_ {
    let all = shown.iter().flat_map(|shown| {
        let other = shown.other.map(|(other, _)| other);
        [Some(shown.one), other].into_iter().flatten()
    });
    all.filter(|moment| moment.from != moment.to)
}

/// Makes the improved copy of one wallpaper. The window can be closed meanwhile, it follows over the settings.
pub fn make(id: &str) -> Result<()> {
    let mut job = Job::new(id)?;
    match improve(&mut job) {
        Ok(note) => job.end(note),
        Err(err) if err.is::<Stopped>() => Ok(()),
        Err(err) => {
            job.tell(Some(format!("{err:#}")))?;
            Err(err)
        }
    }
}

/// How far the whole job is. Its parts take about so many seconds: to read the video, to find a loop, to draw and write the
/// copy, and to read that.
struct Share([f64; 4]);

impl Share {
    fn done(&self, part: usize, so_far: f64) -> f64 {
        let before: f64 = self.0[..part].iter().sum();
        (before + self.0[part] * so_far.min(1.0)) / self.0.iter().sum::<f64>()
    }
}

/// The video, and what was found in it
#[derive(Clone)]
struct Original {
    file: PathBuf,
    steps: Arc<[Step]>,
    film: Film,
    colors: Colors,
    /// Of the copy
    size: (u32, u32),
    /// What the AI drew for the film. Their numbers go on after those of the video.
    drawn: Vec<Vec<u8>>,
}

/// The pictures of a way from the end of a film to its start that the AI drew, and how many steps after the end each of them
/// comes
type Way<Picture = Vec<u8>> = Vec<(f64, Picture)>;

fn original(wallpaper: &Wallpaper) -> Result<PathBuf> {
    ensure!(
        !wallpaper.is_scene(),
        "A scene is drawn live, there is nothing to improve"
    );
    wallpaper.original().context("Its file is gone")
}

/// Makes the copy, or tells why there is nothing to improve.
fn improve(job: &mut Job) -> Result<Option<String>> {
    let wallpaper = job.wallpaper()?;
    let file = original(&wallpaper)?;
    let folder = file.parent().context("It has no folder")?;
    let work = Folder::new(folder.join("making"))?;
    // The AI makes many GB of pictures, and disks are slow for that and wear out.
    let memory = workshop();
    let room = |memory| free(memory).is_ok_and(|free| free > MEMORY);
    let enough = available() > Some(MEMORY) && room(Path::new("/dev/shm"));
    let in_memory = enough.then(|| Artist::new(memory).ok()).flatten();
    let mut artist = in_memory.map_or_else(|| Artist::new(work.0.join("artist")), Ok)?;
    ensure!(
        free(folder)? > SPACE,
        "It needs 3 GB of free space on the disk"
    );
    let screens = job.screen.modes();
    let largest = screens
        .iter()
        .map(|mode| mode.0)
        .max_by_key(|size| size.0 * size.1);
    // 179.98 Hz means 180.
    let fastest = screens
        .iter()
        .map(|mode| mode.1)
        .fold(0.0, f64::max)
        .round();

    let video = read::open(&file)?;
    let (rate, length) = (video.rate(), video.length.seconds_f64());
    let size = video.size().context("It has no size")?;
    let size = cover(size, largest.context("There is no screen")?);
    let colors = Colors::new(&video.colors().context("It has no colors")?);
    let pictures = rate.unwrap_or(60.0) * length;
    let large = f64::from(size.0 * size.1) / f64::from(2560 * 1440);
    let share = Share([
        pictures * 0.01,
        40.0,
        length * fastest * 0.11 * large,
        length * 0.6,
    ]);
    let steps = read::look(&video, 1, &mut |at| {
        job.go_on(share.done(0, at as f64 / pictures))
    })?;
    drop(video);
    let film = read::film(&steps, rate, length);
    if film.pictures.len() < 2 || !read::moves(&steps) {
        return Ok(Some("Nothing to improve: nothing moves in it".into()));
    }
    let around = film.around;
    let (film, rate) = goal(film, fastest);
    let fixed = rate == film.rate;
    let numbers = (film.rate as f32, rate as f32);
    if is_fine(&film, rate, &steps) {
        let note = format!("Nothing to improve: {}, and it loops", frames(numbers));
        return Ok(Some(note));
    }
    println!(
        "{}: {} real pictures, {}, {} x {}, {} cuts",
        wallpaper.name,
        film.pictures.len(),
        frames(numbers),
        size.0,
        size.1,
        film.cuts.len()
    );
    job.frames = Some(numbers);

    let samples = samples(&film, &steps);
    let mut video = Original {
        file,
        steps: steps.into(),
        film,
        colors,
        size,
        drawn: Vec::new(),
    };
    let mut source = video.source()?;
    for picture in samples.as_flattened() {
        video.give(&mut artist, &mut source, *picture)?;
    }
    drop(source);
    artist.learn(job, &samples, &|so_far| share.done(1, so_far * 0.3))?;
    let last = video.film.pictures.len() - 1;
    let (ring, way) = match around {
        Some(around) => {
            let gap = around - video.film.times[last];
            let first = 0;
            (Ring { first, last, gap }, Vec::new())
        }
        None => find(job, &mut artist, &video, fixed, &|so_far| {
            share.done(1, 0.3 + so_far * 0.7)
        })?,
    };
    println!(
        "{ring:?}, {:.2?}",
        way.iter().map(|one| one.0).collect::<Vec<_>>()
    );
    let ring = video.add(ring, way);

    let shown = plan(&video.film, &ring, video.its_picture()?, rate);
    let part = work.0.join("improved.mp4");
    draw(job, &mut artist, &video, &shown, rate, &part, &|so_far| {
        share.done(2, so_far)
    })?;
    let way = shown.iter().enumerate().filter(|(_, shown)| {
        let [from, to] = [ring.last, ring.first].map(|at| video.film.pictures[at]);
        let drawn = shown.one.to >= video.steps.len();
        shown.other.is_some() || drawn || (shown.one.from, shown.one.to) == (from, to)
    });
    let way: Vec<usize> = way.map(|(at, _)| at).collect();
    let way = way.first().map_or(0, |first| *first)..way.last().map_or(0, |last| last + 1);
    println!("Its pictures {way:?} lead from the end to the start");
    let (still, smooth) = check(job, &part, &shown, rate, way, &|so_far| {
        share.done(3, so_far)
    })?;
    println!("{:.1} % stand still, goes around: {smooth}", still * 100.0);
    let real = if still < STILL {
        rate
    } else {
        rate * (1.0 - still)
    };
    let looped = match around {
        Some(_) => "Already looped",
        None if !smooth => "a small jump is left",
        None if ring.gap < 0.0 => "Loop created with a soft fade",
        None => "Loop created",
    };

    // Only now, because someone may have changed the list meanwhile
    let mut list = job.config.get::<Vec<Wallpaper>>("list")?;
    let Some(wallpaper) = list.iter_mut().find(|wallpaper| wallpaper.id == job.id) else {
        bail!(Stopped);
    };
    let improved = wallpaper.improved();
    fs::rename(part, &improved)?;
    let path = improved.to_str().context("Its folder has a strange name")?;
    wallpaper.file = path.into();
    wallpaper.frames = Some((numbers.0, real as f32));
    wallpaper.looped = looped.into();
    let (name, old) = (wallpaper.name.clone(), wallpaper.copies());
    let told = wallpaper.improvement();
    job.config.set("list", list)?;
    for old in old.iter().filter(|old| **old != improved) {
        let _ = fs::remove_file(old);
    }
    // Without that program there is no message, but the window tells it too.
    let _ = Command::new("notify-send")
        .args(["--app-name=KosmicEngine", "--icon=video-x-generic", "--"])
        .args([format!("{name} is improved"), told])
        .status();
    Ok(None)
}

/// How much memory programs can still have
fn available() -> Option<u64> {
    let all = fs::read_to_string("/proc/meminfo").ok()?;
    let line = all
        .lines()
        .find_map(|line| line.strip_prefix("MemAvailable:"))?;
    Some(line.trim().strip_suffix(" kB")?.parse::<u64>().ok()? << 10)
}

/// How many bytes are free on the disk
fn free(folder: &Path) -> Result<u64> {
    let disk = rustix::fs::statvfs(folder)?;
    Ok(disk.f_bavail * disk.f_frsize)
}

/// Pictures that follow each other with much movement between them, from all over the film. They show how the AI draws here.
fn samples(film: &Film, steps: &[Step]) -> Vec<[usize; 2]> {
    const MOST: usize = 7;
    let pairs = film.pictures.windows(2).enumerate();
    let pairs = pairs.filter(|(at, two)| two[0] < two[1] && !film.cuts.contains(at));
    let moved = |two: &[usize]| steps[two[0] + 1..=two[1]].iter().map(|step| step.far).sum();
    let mut pairs: Vec<(f32, [usize; 2])> = pairs
        .map(|(_, two)| (moved(two), [two[0], two[1]]))
        .collect();
    let mut all: Vec<f32> = pairs.iter().map(|pair| pair.0).collect();
    all.sort_by(f32::total_cmp);
    let middle = all.get(all.len() / 2).copied().unwrap_or_default();
    pairs.retain(|pair| pair.0 >= middle);
    let count = pairs.len().min(MOST);
    let sample = |at: usize| pairs[(at * 2 + 1) * pairs.len() / (count * 2)].1;
    (0..count).map(sample).collect()
}

impl Original {
    fn source(&self) -> Result<Source<'_>> {
        let (width, height) = self.size;
        // As many bits as the file has
        let what = format!("format={{ I420, I420_10LE }}, width={width}, height={height}");
        Ok(Source {
            video: Video::open(&self.file, &what)?,
            of: self,
            next: 0,
        })
    }

    /// Makes a way a part of the film. If the AI draws a long one in one go, it jumps where it starts and ends.
    fn add(&mut self, ring: Ring, way: Way) -> Ring {
        let Some(gap) = way.last().map(|last| ring.gap - last.0) else {
            return ring;
        };
        let (film, last) = (&mut self.film, ring.last + way.len());
        film.pictures.truncate(ring.last + 1);
        film.times.truncate(ring.last + 1);
        film.cuts.retain(|cut| *cut < ring.last);
        let end = film.times[ring.last];
        for (time, picture) in way {
            film.pictures.push(self.steps.len() + self.drawn.len());
            film.times.push(end + time);
            self.drawn.push(picture);
        }
        Ring { last, gap, ..ring }
    }

    fn give(&self, artist: &mut Artist, source: &mut Source, picture: usize) -> Result<()> {
        if artist.has(picture) {
            return Ok(());
        }
        let ten = source.picture(picture)?;
        let rgb = self.colors.rgb(&ten, self.size.0 as usize);
        artist.give(picture, &image(rgb, self.size)?)
    }

    /// Which one of the film COSMIC shows
    fn its_picture(&self) -> Result<usize> {
        let video = read::open(&self.file)?;
        let (how, place) = its_picture(&self.file, video.length);
        video.go_to(how, place)?;
        let (place, _) = video.next()?.context("There is no picture in it")?;
        let number = self.steps.partition_point(|step| step.place < place);
        let pictures = &self.film.pictures;
        let at = pictures.partition_point(|picture| *picture < number);
        Ok(at.min(pictures.len() - 1))
    }
}

fn image(rgb: Vec<u8>, (width, height): (u32, u32)) -> Result<RgbImage> {
    RgbImage::from_raw(width, height, rgb).context("A picture has another size")
}

/// Gives the pictures of a video by their numbers.
struct Source<'a> {
    video: Video,
    of: &'a Original,
    /// The number of the one that comes next
    next: usize,
}

impl Source<'_> {
    fn picture(&mut self, number: usize) -> Result<Vec<u8>> {
        /// To one that comes later than that it is faster to jump.
        const SOON: usize = 120;
        let steps = &self.of.steps;
        if let Some(drawn) = number.checked_sub(steps.len()) {
            return Ok(self.of.drawn[drawn].clone());
        }
        let place = steps[number].place;
        let near = place.saturating_sub(steps[number.saturating_sub(1)].place) / 2;
        if !(self.next..self.next + SOON).contains(&number) {
            self.video.go_to(gst::SeekFlags::ACCURATE, place)?;
        }
        loop {
            let next = self.video.next()?;
            let (now, sample) = next.context("It is shorter than before")?;
            if now + near >= place {
                self.next = number + 1;
                return self.of.colors.ten(&sample);
            }
        }
    }
}

/// Looks for the way around that is seen least: one that the AI draws, or a fade in which the end and the start both go on.
/// What it drew for it comes along. `fixed`: no picture of the film may be moved, so each step is as long as the others.
fn find(
    job: &mut Job,
    artist: &mut Artist,
    video: &Original,
    fixed: bool,
    done: &dyn Fn(f64) -> f64,
) -> Result<(Ring, Way)> {
    let (film, colors) = (&video.film, &video.colors);
    let (all, small) = (film.pictures.len(), cover(video.size, SMALL));
    let count = needed(all, film.rate);
    let mut source = video.source()?;
    let mut read = |pictures: Range<usize>, so_far: f64| -> Result<Vec<Vec<u8>>> {
        let mut read = Vec::new();
        for some in film.pictures[pictures].chunks(AT_ONCE) {
            job.go_on(done(so_far + 0.15 * read.len() as f64 / count as f64))?;
            let mut large: Vec<Vec<u8>> = Vec::new();
            for (at, number) in some.iter().enumerate() {
                // One that stands still is there twice.
                let again = at > 0 && some[at - 1] == *number;
                let last = large.last().filter(|_| again).cloned();
                large.push(last.map_or_else(|| source.picture(*number), Ok)?);
            }
            for picture in at_once(&large, |ten| smaller(ten, video.size, small)) {
                read.push(picture?);
            }
        }
        Ok(read)
    };
    let start = read(0..count, 0.0)?;
    let mut end = read(all - count..all, 0.15)?;
    end.reverse();
    let light = |ten: &Vec<u8>| eight(&ten[..ten.len() / 3 * 2]);
    let (end_light, start_light): (Vec<_>, Vec<_>) = (
        end.iter().map(light).collect(),
        start.iter().map(light).collect(),
    );
    let (ends, starts) = (slices(&end_light), slices(&start_light));
    let choices = choices(&ends, &starts, all, film.rate);

    // In one run the AI draws all ways. Here the pictures have numbers of their own.
    let mut wanted = Vec::new();
    artist.forget(|_| false)?;
    for choice in &choices {
        let Kind::Drawn(steps) = choice.kind else {
            continue;
        };
        let (from, to) = (choice.end * 2, choice.start * 2 + 1);
        for (number, planes) in [(from, &end[choice.end]), (to, &start[choice.start])] {
            if !artist.has(number) {
                let rgb = colors.rgb(planes, small.0 as usize);
                artist.give(number, &image(rgb, small)?)?;
            }
        }
        wanted.extend(way(from, to, steps));
    }
    let light = |rgb: &RgbImage| -> Result<Vec<u8>> {
        let ten = colors.planes(rgb, rgb.width() as usize);
        Ok(light(&smaller(&ten, rgb.dimensions(), small)?))
    };
    let drawn = artist.pictures(job, &wanted, &|so_far| done(0.3 + so_far * 0.2))?;
    let drawn: Result<Vec<Vec<u8>>> = at_once(&drawn, light).into_iter().collect();
    let mut drawn = drawn?.into_iter();
    let ways = choices.iter().map(|choice| match choice.kind {
        Kind::Drawn(steps) => drawn.by_ref().take(steps - 1).collect(),
        Kind::Fade(_) => choice.mixed(&ends, &starts),
    });
    let ways: Vec<(_, Vec<Vec<u8>>)> = choices.iter().zip(ways).collect();
    let width = small.0 as usize;
    let judged = at_once(&ways, |(choice, way)| {
        let [before, after] = choice.beside(&ends, &starts);
        seen(&before, &slices(way), &after, width)
    });
    let mut order: Vec<usize> = (0..ways.len()).collect();
    order.sort_by(|one, two| judged[*one].total_cmp(&judged[*two]));
    for at in order.iter().take(8) {
        println!("  {:?}: {:.2}", ways[*at].0, judged[*at]);
    }

    let mut best: Option<(f32, Ring, Way<RgbImage>)> = None;
    let (mut drawn, mut faded) = (0, Vec::new());
    artist.forget(|_| false)?;
    let mut source = video.source()?;
    let mut small = Original {
        size: cover(video.size, MIDDLE),
        ..video.clone()
    };
    let mut cut = 0.0;
    if !ways.is_empty() {
        let (first, last, gap) = (0, all - 1, 0.0);
        let plain = Ring { first, last, gap };
        cut = eye(job, artist, &mut small, plain, Vec::new(), done(0.5))?;
        println!("  without a way, so much is sudden: {cut:.2}");
    }
    for at in order {
        let (choice, way) = &ways[at];
        let (first, last) = (choice.start, all - 1 - choice.end);
        let so_far = done(0.5 + 0.5 * (drawn + faded.len() + 1) as f64 / (LAST + 1) as f64);
        let (seen, gap, way) = match choice.kind {
            Kind::Fade(steps) if !faded.contains(&steps) => {
                faded.push(steps);
                (judged[at], -(steps as f64), Vec::new())
            }
            // Large movements the AI draws in another way than small ones.
            Kind::Drawn(steps) if drawn < BEST => {
                drawn += 1;
                let [before, after] = choice.beside(&ends, &starts);
                // So long the movement takes at its usual pace.
                let gap = pace(&before, &slices(way), &after, width)
                    .iter()
                    .sum::<f32>();
                let gap = f64::from(gap).clamp(1.0, (steps * 2) as f64).round() as usize;
                let [from, to] = [last, first].map(|at| film.pictures[at]);
                video.give(artist, &mut source, from)?;
                video.give(artist, &mut source, to)?;
                let wanted: Vec<Moment> = self::way(from, to, gap).collect();
                let large = artist.pictures(job, &wanted, &|_| so_far)?;
                let way: Result<Vec<Vec<u8>>> = at_once(&large, light).into_iter().collect();
                let way = way?;
                let way = slices(&way);
                // And so long each part of it.
                let pace = pace(&before, &way, &after, width).into_iter();
                let times = pace.scan(0.0, |time, pace| {
                    *time += if fixed {
                        1.0
                    } else {
                        f64::from(pace.clamp(0.5, 2.0))
                    };
                    Some(*time)
                });
                let times: Vec<f64> = times.collect();
                let seen = seen(&before, &way, &after, width);
                (seen, times[gap - 1], times.into_iter().zip(large).collect())
            }
            _ => continue,
        };
        let ring = Ring { first, last, gap };
        let mut sudden = 0.0;
        if cut > NOTHING {
            let smaller = |(time, rgb): &(f64, RgbImage)| -> Result<(f64, Vec<u8>)> {
                let ten = colors.planes(rgb, rgb.width() as usize);
                Ok((*time, smaller(&ten, rgb.dimensions(), small.size)?))
            };
            let way: Result<Way> = way.iter().map(smaller).collect();
            (small.film, small.drawn) = (film.clone(), Vec::new());
            sudden = eye(job, artist, &mut small, ring, way?, so_far)?;
        }
        println!("  in full size {choice:?}, {gap:.2} steps: {seen:.2}, and {sudden:.2} sudden");
        let seen = worth(seen, sudden, cut);
        if best.as_ref().is_none_or(|(least, ..)| seen < *least) {
            best = Some((seen, ring, way));
        }
    }
    let Some((_, ring, way)) = best else {
        // It is too short to choose.
        let (first, last, gap) = (0, all - 1, 1.0);
        return Ok((Ring { first, last, gap }, Vec::new()));
    };
    if way.is_empty() {
        return Ok((ring, Vec::new()));
    }
    let mut lost = |at: usize| -> Result<Vec<i16>> {
        let ten = source.picture(film.pictures[at])?;
        Ok(self::lost(colors, &ten, video.size.0 as usize))
    };
    let lost = [lost(ring.last)?, lost(ring.first)?];
    let all = way.len() + 1;
    let way = way.iter().enumerate().map(|(at, (time, drawn))| {
        let part = (at + 1) as f32 / all as f32;
        (*time, whole(colors, drawn, [&lost[0], &lost[1]], part))
    });
    Ok((ring, way.collect()))
}

/// How bad a way is in the end: what was `seen` of its movement, and how `sudden` it is beside a hard `cut`
fn worth(seen: f32, sudden: f32, cut: f32) -> f32 {
    if cut <= NOTHING {
        return seen;
    }
    seen + (sudden - NOTHING).max(0.0) / cut * CUT
}

/// How sudden a way around is for an eye. It gets to see what the copy would show there, but in the size of `small`, and not
/// more pictures a second than it takes.
fn eye(
    job: &mut Job,
    artist: &mut Artist,
    small: &mut Original,
    ring: Ring,
    way: Way,
    done: f64,
) -> Result<f32> {
    const RATE: f64 = 60.0;
    /// So much of the film comes before and after it, in seconds.
    const BESIDE: f64 = 0.7;
    let ring = small.add(ring, way);
    let (film, rate) = (&small.film, small.film.rate.max(RATE));
    // From the middle on, the end comes first, then the way, and then the start.
    let middle = (ring.first + ring.last) / 2;
    let shown = plan(film, &ring, middle, rate);
    let middle = film.pictures[middle];
    let end = shown.iter().position(|shown| shown.one.from < middle);
    let end = end.unwrap_or(shown.len());
    let begin = shown[..end].iter().position(|shown| {
        let drawn = shown.one.to >= small.steps.len();
        shown.other.is_some() || drawn || shown.one.to < middle
    });
    let begin = begin.unwrap_or(end);
    let beside = (BESIDE * rate) as usize;
    let from = begin.saturating_sub(beside);
    let shown = &shown[from..(end + beside).min(shown.len())];

    artist.forget(|_| false)?;
    let bright = |ten: &[u8]| ten[..ten.len() / 3 * 2].to_vec();
    let width = small.size.0 as usize;
    let both = (shown.iter()).flat_map(|shown| [Some(shown.one), shown.other.map(|other| other.0)]);
    let needed: BTreeSet<usize> = both
        .flatten()
        .flat_map(|moment| [moment.from, moment.to])
        .collect();
    let (mut source, mut real) = (small.source()?, HashMap::new());
    for picture in needed {
        job.go_on(done)?;
        let ten = source.picture(picture)?;
        artist.give(picture, &image(small.colors.rgb(&ten, width), small.size)?)?;
        real.insert(picture, bright(&ten));
    }
    let wanted: Vec<Moment> = moments(shown).collect();
    let drawn = artist.pictures(job, &wanted, &|_| done)?;
    artist.forget(|_| false)?;
    let drawn = at_once(&drawn, |rgb| bright(&small.colors.planes(rgb, width)));
    let mut drawn = drawn.into_iter();
    let mut picture = |moment: Moment| {
        let picture = match moment.from == moment.to {
            true => real.get(&moment.from).cloned(),
            false => drawn.next(),
        };
        picture.context("A picture is missing")
    };
    let mut pictures = Vec::new();
    for shown in shown {
        let mut one = picture(shown.one)?;
        if let Some((other, part)) = shown.other {
            mix(&mut one, &picture(other)?, part as f32)?;
        }
        pictures.push(eight(&one));
    }
    Ok(sudden(&pictures, begin - from..end - from, rate))
}

/// What is between two pictures that are so many steps apart
fn way(from: usize, to: usize, steps: usize) -> impl Iterator<Item = Moment> {
    (1..steps).map(move |step| Moment {
        from,
        to,
        part: step as f64 / steps as f64,
    })
}

fn slices(film: &[Vec<u8>]) -> Vec<&[u8]> {
    film.iter().map(Vec::as_slice).collect()
}

/// Lets the AI draw the copy and writes it. While some pictures are drawn, those from before are written.
fn draw(
    job: &mut Job,
    artist: &mut Artist,
    video: &Original,
    shown: &[Shown],
    rate: f64,
    to: &Path,
    done: &dyn Fn(f64) -> f64,
) -> Result<()> {
    let pixels = (video.size.0 * video.size.1) as usize;
    let batches: Vec<&[Shown]> = shown.chunks((BATCH / pixels).max(AT_ONCE)).collect();
    // Both are half of it: what is drawn and what is written.
    let all = shown.len() as f64 * 2.0;
    let done = |drawn: f64, written: usize| done((drawn + written as f64) / all);
    let mut writer = Writer::new(video, rate, to)?;
    let mut source = video.source()?;
    let mut drawn = 0.0;
    let mut give = |job: &mut Job, artist: &mut Artist, some: &[Shown], so_far| -> Result<()> {
        let both = moments(some).flat_map(|moment| [moment.from, moment.to]);
        let needed: BTreeSet<usize> = both.collect();
        artist.forget(|picture| needed.contains(&picture))?;
        for picture in needed {
            job.go_on(so_far)?;
            video.give(artist, &mut source, picture)?;
        }
        Ok(())
    };
    give(job, artist, batches[0], done(0.0, 0))?;
    let mut before: Option<(&[Shown], Option<Drawing>)> = None;
    for (at, now) in batches.iter().enumerate() {
        let folder = to.parent().context("It has no folder")?;
        ensure!(free(folder)? > FREE, "The disk is almost full");
        let wanted: Vec<Moment> = moments(now).collect();
        let mut drawing = match wanted.is_empty() {
            true => None,
            false => Some(artist.start(job, &wanted)?),
        };
        if let Some((some, drawing)) = before.take() {
            writer.write(job, artist, some, drawing.as_ref(), &|written| {
                done(drawn, written)
            })?;
        }
        if let Some(next) = batches.get(at + 1) {
            give(job, artist, next, done(drawn, writer.written))?;
        }
        if let Some(drawing) = &mut drawing {
            artist.finish(job, drawing, &|part| {
                done(drawn + part * now.len() as f64, writer.written)
            })?;
        }
        drawn += now.len() as f64;
        before = Some((now, drawing));
    }
    if let Some((some, drawing)) = before.take() {
        writer.write(job, artist, some, drawing.as_ref(), &|written| {
            done(drawn, written)
        })?;
    }
    let end = writer
        .output
        .finish(&mut || job.go_on(done(drawn, writer.written)).map(|()| true));
    end.map(drop)
}

/// A picture of the video as it is, and what the way to the AI and back takes from it
struct Real {
    ten: Vec<u8>,
    lost: Vec<i16>,
}

struct Writer<'a> {
    video: &'a Original,
    /// Left as it is when this ends early: switched off, it would still work through all pictures it has, and the program is
    /// over then anyway.
    output: ManuallyDrop<Output>,
    rate: f64,
    written: usize,
    /// For the film, and for its start while that fades in
    sources: [Option<Source<'a>>; 2],
    real: HashMap<usize, Real>,
}

impl<'a> Writer<'a> {
    fn new(video: &'a Original, rate: f64, to: &Path) -> Result<Self> {
        let framerate = gst::Fraction::approximate_f64(rate).context("Its rate is strange")?;
        let caps = gst::Caps::builder("video/x-raw")
            .field("format", "I420_10LE") // or skies and fog get stripes
            .field("colorimetry", &video.colors.name)
            .field("width", i32::try_from(video.size.0)?)
            .field("height", i32::try_from(video.size.1)?)
            .field("framerate", framerate)
            .build();
        Ok(Self {
            video,
            output: ManuallyDrop::new(Output::new(to, ENCODER, &caps)?),
            rate,
            written: 0,
            sources: [None, None],
            real: HashMap::new(),
        })
    }

    /// Writes these pictures, for which the AI drew something.
    fn write(
        &mut self,
        job: &mut Job,
        artist: &mut Artist,
        shown: &[Shown],
        drawing: Option<&Drawing>,
        done: &dyn Fn(usize) -> f64,
    ) -> Result<()> {
        let mut next = 0; // of the drawing
        for some in shown.chunks(AT_ONCE) {
            job.go_on(done(self.written))?;
            self.get(some)?;
            let numbers: Vec<usize> = (next..next + moments(some).count()).collect();
            next += numbers.len();
            let mut drawn = Vec::new();
            if let Some(drawing) = drawing {
                let pictures = at_once(&numbers, |number| drawing.picture(*number));
                for (number, picture) in numbers.iter().zip(pictures) {
                    drawn.push(match picture {
                        Some(picture) => picture,
                        None => artist.again(job, drawing, *number)?,
                    });
                }
            }

            let mut drawn = drawn.iter();
            let mut with_drawn = |moment: Moment| {
                let drawn = (moment.from != moment.to).then(|| drawn.next()).flatten();
                (moment, drawn)
            };
            let parts = some.iter().map(|shown| {
                let one = with_drawn(shown.one);
                (
                    one,
                    shown.other.map(|(other, part)| (with_drawn(other), part)),
                )
            });
            let parts: Vec<_> = parts.collect();
            let (real, colors) = (&self.real, &self.video.colors);
            let picture = |(moment, drawn): &(Moment, Option<&RgbImage>)| -> Vec<u8> {
                let (from, to) = (&real[&moment.from], &real[&moment.to]);
                let part = moment.part as f32;
                drawn.map_or_else(
                    || from.ten.clone(),
                    |drawn| whole(colors, drawn, [&from.lost, &to.lost], part),
                )
            };
            let pictures = at_once(&parts, |(one, other)| -> Result<Vec<u8>> {
                let mut one = picture(one);
                if let Some((other, part)) = other {
                    mix(&mut one, &picture(other), *part as f32)?;
                }
                Ok(one)
            });
            for picture in pictures {
                self.add(picture?)?;
            }
        }
        Ok(())
    }

    /// Gets the pictures of the video that these are made of.
    fn get(&mut self, shown: &[Shown]) -> Result<()> {
        let both = |moment: Moment| [moment.from, moment.to];
        let others = shown.iter().filter_map(|shown| shown.other);
        let needed: [Vec<usize>; 2] = [
            shown.iter().flat_map(|shown| both(shown.one)).collect(),
            others.flat_map(|(other, _)| both(other)).collect(),
        ];
        (self.real).retain(|picture, _| needed.iter().any(|needed| needed.contains(picture)));
        for (source, needed) in self.sources.iter_mut().zip(&needed) {
            for picture in needed {
                if self.real.contains_key(picture) {
                    continue;
                }
                if source.is_none() {
                    *source = Some(self.video.source()?);
                }
                let source = source.as_mut().context("There is no video")?;
                let real = Real {
                    ten: source.picture(*picture)?,
                    lost: Vec::new(),
                };
                self.real.insert(*picture, real);
            }
        }
        let bare: BTreeSet<usize> = moments(shown)
            .flat_map(both)
            .filter(|picture| self.real[picture].lost.is_empty())
            .collect();
        let bare: Vec<usize> = bare.into_iter().collect();
        let (real, colors) = (&self.real, &self.video.colors);
        let width = self.video.size.0 as usize;
        let all = at_once(&bare, |picture| lost(colors, &real[picture].ten, width));
        for (picture, lost) in bare.iter().zip(all) {
            if let Some(real) = self.real.get_mut(picture) {
                real.lost = lost;
            }
        }
        Ok(())
    }

    fn add(&mut self, picture: Vec<u8>) -> Result<()> {
        let time = |picture: usize| gst::ClockTime::from_seconds_f64(picture as f64 / self.rate);
        let (start, end) = (time(self.written), time(self.written + 1));
        self.written += 1;
        let mut buffer = gst::Buffer::from_mut_slice(picture);
        if let Some(buffer) = buffer.get_mut() {
            buffer.set_pts(start);
            buffer.set_duration(end - start);
        }
        self.output.add(buffer)
    }
}

/// Reads the finished copy: how much of it stands still although it should move, and whether nobody sees how it goes around,
/// which is in the pictures `way`.
fn check(
    job: &mut Job,
    copy: &Path,
    shown: &[Shown],
    rate: f64,
    way: Range<usize>,
    done: &dyn Fn(f64) -> f64,
) -> Result<(f64, bool)> {
    /// So many pictures in a second are enough for that.
    const RATE: f64 = 60.0;
    let every = (rate / RATE).round().max(1.0) as usize;
    let video = read::open(copy)?;
    let length = video.length.seconds_f64() * rate;
    let steps = read::look(&video, every, &mut |at| {
        job.go_on(done((at * every) as f64 / length))
    })?;
    let all = shown.len();
    ensure!(
        (length - all as f64).abs() < 0.5 && steps.len() == all.div_ceil(every),
        "The copy is not complete"
    );
    let rate = rate / every as f64;
    // Each step leads to a picture from the one before it, and the first one from the last one.
    let way = (way.start / every).max(1)..(way.end.div_ceil(every) + 1).min(steps.len());
    let fade = shown.iter().any(|shown| shown.other.is_some());
    let smooth = no_jump(&steps, way, fade, read::near(rate));
    Ok((read::still(&steps, rate), smooth))
}

/// Whether nobody sees a step where the copy starts again and on the `way` there. While a `fade` mixes two pictures, a bit more
/// may change, but not all at once.
fn no_jump(steps: &[Step], way: Range<usize>, fade: bool, near: usize) -> bool {
    let mut each = [0].into_iter().chain(way.clone().filter(|_| fade));
    each.all(|at| goes_on(steps, at..at + 1, near))
        && (fade || way.is_empty() || goes_on(steps, way, near))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each of its pictures is twice in the file.
    fn film(times: impl Iterator<Item = f64>) -> Film {
        let times: Vec<f64> = times.collect();
        Film {
            pictures: (0..times.len()).map(|at| at * 2 + 1).collect(),
            times,
            rate: 24.0,
            ..Film::default()
        }
    }

    fn even(pictures: usize) -> Film {
        film((0..pictures).map(|at| at as f64))
    }

    /// When that was, in steps of the film
    fn time(film: &Film, ring: &Ring, moment: &Moment) -> f64 {
        let at = |picture: usize| (picture - 1) / 2;
        let (from, to) = (at(moment.from), at(moment.to));
        if moment.from == moment.to {
            film.times[from]
        } else if (from, to) == (ring.last, ring.first) {
            film.times[from] + moment.part * ring.gap
        } else {
            assert_eq!(to, from + 1, "{moment:?}");
            film.times[from] + moment.part * (film.times[to] - film.times[from])
        }
    }

    #[test]
    fn the_ai_leaves_scenes_alone() {
        let scene = Wallpaper {
            file: "/1/wallpaper.pkg".into(),
            ..Wallpaper::default()
        };
        let why = original(&scene).unwrap_err().to_string();
        assert_eq!(why, "A scene is drawn live, there is nothing to improve");
    }

    #[test]
    fn what_no_eye_sees_decides_nothing() {
        // Both as in a video cut short. The second way leaves out more of it.
        assert!(worth(5.66, 0.03, 2.9) < worth(5.68, 0.0, 2.9));
        // Snow: a way on which all flakes become others, and a soft fade
        assert!(worth(0.56, 0.13, 0.19) > worth(1.5, 0.02, 0.19));
        // Here nobody sees even a hard cut.
        assert_eq!(worth(0.5, 0.04, 0.05), 0.5);
    }

    #[test]
    fn once_around_is_a_whole_number_of_pictures() {
        let whole = Ring {
            first: 0,
            last: 191,
            gap: 1.0,
        };
        assert_eq!(plan(&even(192), &whole, 0, 180.0).len(), 1440);
        let way = Ring { gap: 2.3, ..whole };
        assert_eq!(plan(&even(192), &way, 0, 180.0).len(), 1450); // 1449.75
        let fade = Ring {
            gap: -12.0,
            ..whole
        };
        assert_eq!(plan(&even(192), &fade, 0, 180.0).len(), 1343); // 1342.5
    }

    #[test]
    fn every_picture_is_due_in_time() {
        let uneven = film((0..100).map(|at| at as f64 + 0.3 * (at as f64 * 1.9).sin()));
        for (gap, from) in [(1.0, 50), (2.3, 3), (4.0, 90), (0.6, 89)] {
            let ring = Ring {
                first: 3,
                last: 90,
                gap,
            };
            let shown = plan(&uneven, &ring, from, 180.0);
            let length = uneven.times[90] - uneven.times[3] + gap;
            let step = length / shown.len() as f64;
            assert!((step * 7.5 - 1.0).abs() < 0.01);
            let next = shown.iter().cycle().skip(1);
            for (now, next) in shown.iter().zip(next) {
                assert_eq!(now.other, None);
                let [now, next] = [now, next].map(|shown| time(&uneven, &ring, &shown.one));
                let later = (next - now).rem_euclid(length);
                // Those beside a real picture may be that one.
                assert!((later - step).abs() < 0.025 * gap.max(1.5), "{now} {next}");
            }
        }
    }

    #[test]
    fn both_run_in_a_fade() {
        let ring = Ring {
            first: 2,
            last: 50,
            gap: -6.0,
        };
        let film = even(60);
        let shown = plan(&film, &ring, 30, 240.0);
        assert_eq!(shown.len(), 420);
        let time = |moment: &Moment| time(&film, &ring, moment);
        let fade = shown.iter().filter(|shown| shown.other.is_some());
        let fade: Vec<_> = fade
            .map(|shown| {
                let (other, part) = shown.other.unwrap();
                (time(&shown.one), time(&other), part)
            })
            .collect();
        // From step 44 to 50 of the end and from 2 to 8 of the start, a tenth each time. The first and the last one are alone.
        assert_eq!(fade.len(), 59);
        for (at, (end, start, part)) in fade.iter().enumerate() {
            let far = (at + 1) as f64 / 10.0;
            assert!((end - 44.0 - far).abs() < 0.011, "{at}: {end}");
            assert!((start - 2.0 - far).abs() < 0.011, "{at}: {start}");
            assert!((part - smooth(far / 6.0)).abs() < 1e-6, "{at}: {part}");
        }
        let alone = shown.iter().filter(|shown| shown.other.is_none());
        let alone = alone.map(|shown| time(&shown.one));
        assert!(alone.clone().all(|time| (7.99..=44.01).contains(&time)));
        assert_eq!(alone.count(), 361);
    }

    #[test]
    fn a_moment_on_a_real_picture_is_that_picture() {
        let ring = Ring {
            first: 0,
            last: 47,
            gap: 1.0,
        };
        let shown = plan(&even(48), &ring, 0, 180.0);
        let real = |shown: &Shown| shown.one.from == shown.one.to;
        for (at, shown) in shown.iter().enumerate() {
            assert_eq!(real(shown), at % 15 == 0, "{at}: {shown:?}");
        }
        assert_eq!(shown[15].one.from, 5);
        // From the last one it goes on to the first one.
        let last = shown.last().unwrap().one;
        assert_eq!((last.from, last.to), (95, 1));
    }

    #[test]
    fn a_fade_may_move_more_but_not_jump() {
        // In the middle third everything moves up to 1.6 times as much.
        let far = |at: usize| match at {
            20..40 => 1.0 + 0.6 * ((at - 20) as f32 * 0.157).sin(),
            _ => 1.0,
        };
        let step = |at| Step {
            far: far(at),
            all: far(at),
            ..Step::default()
        };
        let mut steps: Vec<Step> = (0..60).map(step).collect();
        assert!(no_jump(&steps, 20..40, true, 12));
        // The AI would draw something that is too fast.
        assert!(!no_jump(&steps, 20..40, false, 12));
        assert!(no_jump(&steps, 0..0, false, 12));
        steps[30].far = 2.5;
        assert!(!no_jump(&steps, 20..40, true, 12));
        // Where it starts again, nothing may jump either.
        steps[30].far = 1.6;
        steps[0].far = 2.5;
        assert!(!no_jump(&steps, 20..40, true, 12));
    }

    #[test]
    fn what_stands_still_is_not_drawn() {
        let mut film = film([0.0, 1.0, 6.0, 7.0, 8.0].into_iter());
        film.pictures = vec![1, 3, 3, 5, 7]; // the second one for five steps
        let ring = Ring {
            first: 0,
            last: 4,
            gap: 1.0,
        };
        let shown = plan(&film, &ring, 0, 240.0);
        assert_eq!(shown.len(), 90);
        for (at, shown) in shown[10..=60].iter().enumerate() {
            assert_eq!((shown.one.from, shown.one.to), (3, 3), "{at}");
        }
        assert_eq!((shown[61].one.from, shown[61].one.to), (3, 5));
    }

    #[test]
    fn two_can_have_the_same_time() {
        // Where a video stopped for a moment, they can come closer than a picture of the copy.
        let film = film([0.0, 1.0, 2.0, 2.0, 3.0, 4.0, 5.0, 5.0].into_iter());
        for (first, last) in [(0, 7), (2, 6), (3, 5)] {
            let ring = Ring {
                first,
                last,
                gap: 1.0,
            };
            for shown in plan(&film, &ring, first, 24.0) {
                assert_eq!(shown.one.from, shown.one.to, "{first}: {shown:?}");
            }
        }
    }

    #[test]
    fn nothing_is_drawn_across_a_cut() {
        let mut film = even(40);
        film.cuts = vec![10];
        let ring = Ring {
            first: 0,
            last: 39,
            gap: 1.0,
        };
        let shown = plan(&film, &ring, 0, 240.0);
        for (at, shown) in shown[100..=110].iter().enumerate() {
            let picture = if at < 10 { 21 } else { 23 };
            assert_eq!((shown.one.from, shown.one.to), (picture, picture), "{at}");
        }
        assert_eq!((shown[99].one.to, shown[111].one.from), (21, 23));
    }

    #[test]
    fn it_starts_with_its_picture() {
        let first = |ring: Ring, from: usize| plan(&even(60), &ring, from, 180.0)[0];
        let real = |picture: usize| Shown {
            one: Moment {
                from: picture,
                to: picture,
                part: 0.0,
            },
            other: None,
        };
        let way = Ring {
            first: 3,
            last: 50,
            gap: 2.0,
        };
        assert_eq!(first(way, 20), real(41));
        // Or with the nearest one that is left
        assert_eq!(first(way, 1), real(7));
        assert_eq!(first(way, 55), real(101));
        // In a fade it is not there alone.
        let fade = Ring { gap: -6.0, ..way };
        assert_eq!(first(fade, 20), real(41));
        assert_eq!(first(fade, 4), real(19));
        assert_eq!(first(fade, 48), real(89));
    }

    #[test]
    fn with_enough_pictures_only_the_way_is_new() {
        let mut file = film((0..100).map(|at| at as f64 + 0.2 * (at as f64 * 1.9).sin()));
        file.rate = 59.94;
        let (film, rate) = goal(file, 60.0);
        assert_eq!(rate, 59.94);
        let way = Ring {
            first: 2,
            last: 95,
            gap: 3.0,
        };
        let shown = plan(&film, &way, 40, rate);
        assert_eq!(shown.len(), 96);
        let new = shown.iter().filter(|shown| shown.one.from != shown.one.to);
        let new: Vec<_> = new.map(|shown| shown.one).collect();
        let drawn = |part: f64| Moment {
            from: 191,
            to: 5,
            part,
        };
        let same = |one: &Moment, other: Moment| {
            (one.from, one.to) == (other.from, other.to) && (one.part - other.part).abs() < 1e-6
        };
        assert!(
            new.len() == 2 && same(&new[0], drawn(1.0 / 3.0)) && same(&new[1], drawn(2.0 / 3.0))
        );
        // Nothing is drawn in a fade.
        let fade = Ring { gap: -8.0, ..way };
        for shown in plan(&film, &fade, 40, rate) {
            let other = shown.other.map_or(shown.one, |other| other.0);
            assert!(shown.one.from == shown.one.to && other.from == other.to);
        }
        // For a faster screen it is not enough.
        assert_eq!(goal(even(10), 180.0).1, 180.0);
        assert_eq!(goal(even(10), 25.0).1, 24.0);
        assert_eq!(goal(even(10), 30.0).1, 30.0);
    }

    #[test]
    fn a_video_that_stops_for_a_moment_is_not_fine() {
        let film = |around| Film {
            around,
            ..even(100)
        };
        // Each one is shown twice.
        let step = |at: u64| Step {
            place: gst::ClockTime::SECOND * at / 48,
            ..Step::default()
        };
        let steps: Vec<Step> = (0..200).map(step).collect();
        assert!(is_fine(&film(Some(100.0)), 24.0, &steps));
        assert!(!is_fine(&film(Some(99.0)), 24.0, &steps)); // one of them stayed for longer
        assert!(!is_fine(&film(None), 24.0, &steps));
        assert!(!is_fine(&film(Some(100.0)), 60.0, &steps));
    }

    #[test]
    fn a_way_that_was_drawn_belongs_to_the_film() {
        gst::init().unwrap();
        let mut film = even(10);
        film.cuts = vec![4, 8];
        let mut video = Original {
            file: PathBuf::new(),
            steps: vec![Step::default(); 20].into(),
            film,
            colors: Colors::new(&"bt709".parse().unwrap()),
            size: (4, 2),
            drawn: Vec::new(),
        };
        let ring = Ring {
            first: 2,
            last: 7,
            gap: 3.0,
        };
        let ring = video.add(ring, vec![(1.25, vec![1]), (2.0, vec![2])]);
        assert_eq!((ring.first, ring.last, ring.gap), (2, 9, 1.0));
        // What was left out at the end is gone.
        let film = &video.film;
        assert_eq!(film.pictures, [1, 3, 5, 7, 9, 11, 13, 15, 20, 21]);
        assert_eq!(film.times[7..], [7.0, 8.25, 9.0]);
        assert_eq!(film.cuts, [4]);
        assert_eq!(video.drawn, [[1], [2]]);
        // Nothing changes without one.
        assert_eq!(video.add(ring, Vec::new()), ring);
        assert_eq!(video.film.pictures.len(), 10);
    }

    #[test]
    fn a_picture_comes_out_as_it_is_in_the_file() {
        gst::init().unwrap();
        let folder =
            std::env::temp_dir().join(format!("kosmicengine-exact-{}", std::process::id()));
        let folder = Folder::new(folder).unwrap();
        let (wide, high) = (68, 36); // half of 68 is no multiple of 4, so GStreamer fills up the rows of 8 bits
        for (format, bytes) in [("I420", 1), ("I420_10LE", 2)] {
            let file = folder.0.join(format!("{format}.mp4"));
            let caps = format!(
                "video/x-raw, format={format}, width={wide}, height={high}, framerate=10/1, colorimetry=bt709"
            );
            let lossless = "x265enc option-string=lossless=1";
            let output = Output::new(&file, lossless, &caps.parse().unwrap()).unwrap();
            // No color is there twice beside itself.
            let number = |at: usize| 16 + (at * 37 % 220) as u16;
            let mut ten: Vec<u8> = Vec::new();
            let mut picture = Vec::new();
            let mut at = 0;
            for (wide, high) in [(wide, high), (wide / 2, high / 2), (wide / 2, high / 2)] {
                for _ in 0..high {
                    for _ in 0..wide {
                        at += 1;
                        ten.extend((number(at) * 4).to_le_bytes());
                        let number = if bytes == 1 {
                            number(at)
                        } else {
                            number(at) * 4
                        };
                        picture.extend(&number.to_le_bytes()[..bytes]);
                    }
                    picture.resize(picture.len().next_multiple_of(4), 0);
                }
            }
            for at in 0..5 {
                let mut buffer = gst::Buffer::from_mut_slice(picture.clone());
                let time = gst::ClockTime::from_mseconds(100);
                let data = buffer.get_mut().unwrap();
                data.set_pts(time * at);
                data.set_duration(time);
                output.add(buffer).unwrap();
            }
            assert!(output.finish(&mut || Ok(true)).unwrap());

            let video = read::open(&file).unwrap();
            let steps = read::look(&video, 1, &mut |_| Ok(())).unwrap();
            let colors = Colors::new(&video.colors().unwrap());
            let video = Original {
                file,
                film: read::film(&steps, video.rate(), 0.5),
                steps: steps.into(),
                colors,
                size: (wide, high),
                drawn: vec![vec![7]],
            };
            let mut source = video.source().unwrap();
            assert_eq!(source.picture(5).unwrap(), [7]); // after those in the file
            let now = source.picture(2).unwrap();
            assert_eq!(now.len(), ten.len(), "{format}");
            let off = now.iter().zip(&ten).filter(|(now, old)| now != old).count();
            assert_eq!(off, 0, "{format}");
        }
    }

    #[test]
    fn knows_how_much_memory_there_is() {
        assert!((64 << 20..1 << 50).contains(&available().unwrap()));
    }

    #[test]
    fn learns_where_much_moves() {
        let step = |far: f32| Step {
            far,
            ..Step::default()
        };
        // Only every second picture is new, and it moves more and more.
        let steps: Vec<Step> = (0..200)
            .map(|at| step(if at % 2 == 1 { at as f32 } else { 0.0 }))
            .collect();
        let mut film = even(100);
        film.cuts = vec![95];
        let pairs = samples(&film, &steps);
        assert_eq!(pairs.len(), 7);
        assert!(pairs.iter().all(|[one, other]| other - one == 2));
        assert!(pairs.is_sorted() && pairs[0][0] > 100 && pairs[6][0] > 170);
        assert!(!pairs.contains(&[191, 193]));
        // Of a short clip it takes what there is, but not where it stands still.
        let mut film = even(4);
        film.pictures = vec![1, 3, 3, 3];
        assert_eq!(samples(&film, &steps), [[1, 3]]);
    }
}
