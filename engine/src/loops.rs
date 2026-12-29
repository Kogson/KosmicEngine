// SPDX-License-Identifier: GPL-3.0-only

//! Saves a video with its loop fade in a copy, so that it takes only one player to show it.

use std::{
    fs,
    hash::{DefaultHasher, Hash, Hasher},
    mem::ManuallyDrop,
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use gst::{ClockTime, prelude::*};
use kosmicengine::Wallpaper;

use crate::{
    fps::{Output, STEP, cover},
    player::{SHORTEST, Video, its_picture},
    screen::Screen,
};

/// The ones of the graphics card. Where it can write H.265 it can also play it, and nobody waits an hour for the processor.
/// 10 bits, or skies and fog get stripes.
const ENCODERS: [&str; 2] = [
    "cudaupload ! nvcudah265enc preset=p5 tune=high-quality rate-control=cqp qp-i=17 qp-p=19 gop-size=60",
    // shortcut: never tried, there was no AMD or Intel card. If it fails, the fade stays live.
    "vah265enc rate-control=cqp qpi=17 qpp=19 qpb=21 key-int-max=60",
];
pub const FORMAT: &str = "format=P010_10LE";
/// So many bytes stay free on the disk.
const FREE: u64 = 1 << 30;

/// The first one that works here
fn encoder() -> Result<Option<&'static str>> {
    gst::init()?;
    let works = |encoder: &&str| {
        let what = format!("video/x-raw, {FORMAT}, width=1280, height=720, framerate=30/1");
        let test = format!("videotestsrc num-buffers=3 ! {what} ! {encoder} ! fakesink");
        let Ok(test) = gst::parse::launch(&test) else {
            return false;
        };
        let end = test.set_state(gst::State::Playing).ok().and_then(|_| {
            let kinds = [gst::MessageType::Eos, gst::MessageType::Error];
            (test.bus()?).timed_pop_filtered(ClockTime::from_seconds(10), &kinds)
        });
        let _ = test.set_state(gst::State::Null);
        end.is_some_and(|end| end.type_() == gst::MessageType::Eos)
    };
    Ok(ENCODERS.into_iter().find(works))
}

fn fade(wallpaper: &Wallpaper) -> f32 {
    wallpaper.look.loop_fade * wallpaper.look.speed
}

/// How the name of the copy starts, or `None` if it needs none. After that comes where in the video it starts, in
/// milliseconds. `screen` is what it has to cover.
pub fn name(wallpaper: &Wallpaper, screen: (u32, u32)) -> Option<String> {
    let fade = (fade(wallpaper) * 1000.0).round() as u32;
    if !wallpaper.moving || fade == 0 {
        return None;
    }
    let mut hash = DefaultHasher::new();
    (Path::new(&wallpaper.file).file_name(), fade).hash(&mut hash);
    zoomed(wallpaper, screen).hash(&mut hash);
    Some(format!("loop-{:016x}-", hash.finish()))
}

fn zoomed(wallpaper: &Wallpaper, (width, height): (u32, u32)) -> (u32, u32) {
    let zoomed = |pixels| (pixels as f32 * wallpaper.look.zoom).round() as u32;
    (zoomed(width), zoomed(height))
}

/// The copy that is there already, and where in the video it starts
pub fn find(wallpaper: &Wallpaper, screen: (u32, u32)) -> Option<(PathBuf, ClockTime)> {
    let name = name(wallpaper, screen)?;
    let files = fs::read_dir(Path::new(&wallpaper.file).parent()?).ok()?;
    files.flatten().find_map(|file| {
        let start = file.file_name();
        let start = start.to_str()?.strip_prefix(&name)?.strip_suffix(".mp4")?;
        Some((file.path(), ClockTime::from_mseconds(start.parse().ok()?)))
    })
}

/// Deletes the copies with other fades.
pub fn forget(folder: &Path, keep: Option<&Path>) -> Result<()> {
    for file in fs::read_dir(folder)?.flatten() {
        let ours = file.file_name().to_string_lossy().starts_with("loop-");
        if ours && Some(&*file.path()) != keep {
            fs::remove_file(file.path())?;
        }
    }
    Ok(())
}

/// Makes the copy of one wallpaper. The service lets another process do that, like the picture with the look.
pub fn make(id: &str, screen: (u32, u32)) -> Result<()> {
    rustix::process::nice(19)?;
    let config = crate::config()?;
    let look = || {
        let settings = crate::read(&config);
        let mut list = settings.list.into_iter().filter(|_| settings.on);
        list.find(|wallpaper| wallpaper.id == id)
    };
    let wallpaper = look().context("There is no such wallpaper")?;
    let Some(name) = name(&wallpaper, screen) else {
        return Ok(());
    };
    let file = Path::new(&wallpaper.file);
    let folder = file.parent().context("It has no folder")?;
    let part = folder.join(format!("{name}0.new"));

    let mut desktop = Screen::new()?;
    let (_ringer, bell) = UnixStream::pair()?; // nobody rings
    let mut last = None::<Instant>;
    let mut go_on = || -> Result<bool> {
        if last.is_some_and(|last| last.elapsed() < STEP) {
            return Ok(true);
        }
        let since = Instant::now();
        let mut wait = Duration::ZERO;
        loop {
            desktop.wait(&bell, Some(wait))?;
            let now = look().and_then(|now| self::name(&now, screen));
            // A game gets the memory of the graphics card back, like from the wallpaper. The service asks again afterwards.
            if now.as_ref() != Some(&name) || since.elapsed() > crate::LET_GO_AFTER {
                return Ok(false);
            }
            let disk = rustix::fs::statvfs(folder)?;
            let free = disk.f_bavail * disk.f_frsize;
            ensure!(free > FREE, "The disk is almost full");
            if !crate::rests(&desktop) {
                last = Some(Instant::now());
                return Ok(true);
            }
            wait = STEP;
        }
    };
    let size = zoomed(&wallpaper, screen);
    let copy = Copy {
        to: &part,
        screen: size,
        format: FORMAT,
        encoder: encoder()?.context("The graphics card has no H.265 encoder")?,
    };
    let way = Way::fade(&Video::open(file, FORMAT)?, fade(&wallpaper))?;
    let made = write(file, &way, &copy, &mut Fade(&mut go_on));
    if let Ok(Some(start)) = made {
        let copy = folder.join(format!("{name}{}.mp4", start.mseconds()));
        fs::rename(part, &copy)?;
        return forget(folder, Some(&copy));
    }
    let _ = fs::remove_file(part);
    made.map(drop)
}

/// The last pictures of a video run together with its first ones.
pub struct Both<'a> {
    pub place: ClockTime,
    pub end: gst::Buffer,
    pub start: &'a gst::BufferRef,
    /// How far it is on the way from the end to the start, from 0 to 1
    pub part: f32,
}

/// Where the pictures between end and start go to, with their place
pub type Add<'a> = &'a mut dyn FnMut(ClockTime, gst::Buffer) -> Result<()>;

/// How a copy goes over from its end into its start
pub trait Over {
    /// Is asked at every picture. `done` is from 0 to 1.
    fn go_on(&mut self, done: f64) -> Result<bool>;
    /// Gets them all in order, and `None` after the last one. It may keep some and add them later. Tells whether to go on.
    fn next(&mut self, both: Option<Both>, add: Add) -> Result<bool>;
}

struct Fade<F>(F);

impl<F: FnMut() -> Result<bool>> Over for Fade<F> {
    fn go_on(&mut self, _done: f64) -> Result<bool> {
        self.0()
    }

    fn next(&mut self, both: Option<Both>, add: Add) -> Result<bool> {
        if let Some(mut both) = both {
            let mut end = both.end.make_mut().map_writable()?;
            mix(&mut end, &both.start.map_readable()?, both.part)?;
            drop(end);
            add(both.place, both.end)?;
        }
        Ok(true)
    }
}

/// How a copy is written
pub struct Copy<'a> {
    pub to: &'a Path,
    /// What it has to cover
    pub screen: (u32, u32),
    /// What GStreamer calls its pictures. They have 16 bits for each number.
    pub format: &'a str,
    pub encoder: &'a str,
}

/// So many pictures a second, if the video says that
pub fn rate(video: &Video) -> Option<f64> {
    let rate = video.rate().filter(|rate| rate.numer() > 0)?;
    Some(f64::from(rate.numer()) / f64::from(rate.denom()))
}

/// Where a copy leaves the end of its video, and how it gets to the start
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Way {
    /// What is before and after these places in the video is left out.
    pub start: ClockTime,
    pub end: ClockTime,
    /// For so long the end and the start run on together.
    pub fade: ClockTime,
    /// Or so many pictures come between the last one and the first one.
    pub between: usize,
}

impl Way {
    /// Nothing is left out, and both run on together for so many seconds. That is a whole number of pictures: then those of
    /// both are due together.
    fn fade(video: &Video, seconds: f32) -> Result<Self> {
        let length = video.length.seconds_f64();
        ensure!(length >= f64::from(SHORTEST), "It is too short");
        let fade = f64::from(seconds).min(length / 4.0);
        let whole = |rate: f64| (fade * rate).round().max(1.0) / rate;
        Ok(Self {
            start: ClockTime::ZERO,
            end: video.length,
            fade: ClockTime::from_seconds_f64(rate(video).map_or(fade, whole)),
            between: 0,
        })
    }
}

/// Writes the video from its picture on, once around: its end goes over into its start. Tells where in the video that is, or
/// `None` if it should not go on.
pub fn write(
    file: &Path,
    way: &Way,
    copy: &Copy,
    over: &mut dyn Over,
) -> Result<Option<ClockTime>> {
    let video = Video::open(file, copy.format)?;
    ensure!(video.square(), "Its pixels are no squares");
    let step = rate(&video).map(|rate| ClockTime::from_seconds_f64(1.0 / rate));
    let (width, height) = cover(video.size().context("It has no size")?, copy.screen);
    let what = format!("{}, width={width}, height={height}", copy.format);
    drop(video);

    let video = Video::open(file, &what)?;
    let step = step.unwrap_or(ClockTime::from_mseconds(2));
    let near = step / 2;
    // Here the start of the video begins to come in, and with the new pictures it is that much later.
    let turn = way.end - way.fade;
    let new = step * way.between as u64;

    let (how, place) = its_picture(file, video.length);
    video.go_to(how, place)?;
    let mut now = video.next_at()?;
    // The pictures in the fade are not there alone.
    let alone = way.start + way.fade;
    if now.as_ref().is_none_or(|(place, _)| *place + near < alone) {
        video.go_to(gst::SeekFlags::ACCURATE, alone)?;
        now = video.next_at()?;
    }
    let (first, sample) = now.as_ref().context("There is no picture in it")?;
    let first = *first;
    let caps = sample.caps_owned().context("It has no format")?;
    // Left as it is when this ends early: switched off, the processor would still work through all pictures it has, and the
    // program is over then anyway.
    let output = ManuallyDrop::new(Output::new(copy.to, copy.encoder, &caps)?);
    let mut add = |place: ClockTime, mut picture: gst::Buffer| {
        let data = picture.make_mut();
        data.set_pts(place - first);
        data.set_dts(None);
        output.add(picture)
    };
    let all = (turn + new - way.start).seconds_f64();
    let done = |place: ClockTime| (place - first).seconds_f64() / all;

    // Goes on in the start of the video, up to the picture at that place.
    let begin = |start: Option<(Video, _)>, place: ClockTime| {
        let (video, mut now) = match start {
            Some((video, picture)) => (video, Some(picture)),
            None => (Video::open(file, &what)?, None),
        };
        loop {
            match now {
                Some((at, sample)) if at + near >= place => {
                    break anyhow::Ok((video, (at, sample)));
                }
                _ => now = Some(video.next_at()?.context("It ends too early")?),
            }
        }
    };
    let mut start = None;
    let mut last = None;
    while let Some((place, sample)) = now
        && place + near < way.end
    {
        if !over.go_on(done(place))? {
            return Ok(None);
        }
        let picture = sample.buffer_owned().context("A picture is empty")?;
        drop(sample);
        if place + near >= turn {
            let inside = place.saturating_sub(turn);
            let there = begin(start.take(), way.start + inside)?;
            let (_, (_, other)) = start.insert(there);
            let both = Both {
                place,
                end: picture,
                start: other.buffer().context("A picture is empty")?,
                part: inside.seconds_f32() / way.fade.seconds_f32(),
            };
            if !over.next(Some(both), &mut add)? {
                return Ok(None);
            }
        } else {
            last = Some(picture.clone());
            add(place, picture)?;
        }
        now = video.next_at()?;
    }
    drop(video);
    let (video, other) = begin(start, way.start)?;
    for picture in 0..way.between {
        let both = Both {
            place: turn + step * picture as u64,
            end: last.clone().context("It is shorter than it says")?,
            start: other.1.buffer().context("A picture is empty")?,
            part: (picture + 1) as f32 / (way.between + 1) as f32,
        };
        if !over.next(Some(both), &mut add)? {
            return Ok(None);
        }
    }
    if !over.next(None, &mut add)? {
        return Ok(None);
    }
    // Then the start alone, up to where the copy began. The first one was in the fade already.
    let mut now = match way.fade.is_zero() {
        true => Some(other),
        false => video.next_at()?,
    };
    while let Some((place, sample)) = now
        && place + near < first
    {
        let there = turn + new + (place - way.start);
        if !over.go_on(done(there))? {
            return Ok(None);
        }
        add(there, sample.buffer_owned().context("A picture is empty")?)?;
        now = video.next_at()?;
    }
    Ok(output.finish(&mut || over.go_on(1.0))?.then_some(first))
}

/// Puts a part of the other picture into this one, from 0 to 1. They have 16 bits for each number.
fn mix(picture: &mut [u8], other: &[u8], part: f32) -> Result<()> {
    if picture.len() != other.len() {
        bail!("Its pictures have different sizes");
    }
    let part = (part.clamp(0.0, 1.0) * 65536.0) as u32;
    let both = picture
        .as_chunks_mut::<2>()
        .0
        .iter_mut()
        .zip(other.as_chunks::<2>().0);
    for (one, two) in both {
        let sum = u32::from(u16::from_le_bytes(*one)) * (65536 - part)
            + u32::from(u16::from_le_bytes(*two)) * part;
        *one = ((sum >> 16) as u16).to_le_bytes();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::player::Video;
    use kosmicengine::Look;
    use std::fs;

    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Self {
            let name = format!("kosmicengine-loops-{}-{name}", std::process::id());
            let folder = Self(std::env::temp_dir().join(name));
            fs::create_dir_all(&folder.0).unwrap();
            folder
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn wallpaper(file: &Path, loop_fade: f32) -> Wallpaper {
        Wallpaper {
            file: file.to_str().unwrap().into(),
            moving: true,
            look: Look {
                loop_fade,
                ..Look::default()
            },
            ..Wallpaper::default()
        }
    }

    const SCREEN: (u32, u32) = (2560, 1440);

    #[test]
    fn what_changes_the_copy_changes_its_name() {
        let normal = wallpaper(Path::new("/a/wallpaper.mp4"), 1.0);
        let name_of = |change: fn(&mut Wallpaper)| {
            let mut wallpaper = normal.clone();
            change(&mut wallpaper);
            name(&wallpaper, SCREEN)
        };
        let first = name_of(|_| {}).unwrap();
        assert!(
            first.starts_with("loop-") && first.ends_with('-'),
            "{first}"
        );
        for (what, change) in [
            ("fade", (|w| w.look.loop_fade = 0.5) as fn(&mut Wallpaper)),
            ("speed", |w| w.look.speed = 0.5),
            ("zoom", |w| w.look.zoom = 1.5),
            ("file", |w| w.file = "/a/smooth.mp4".into()),
        ] {
            assert_ne!(name_of(change).unwrap(), first, "{what}");
        }
        assert_ne!(name(&normal, (3840, 2160)).unwrap(), first);
        // The rest is drawn while it plays.
        let others = name_of(|w| (w.look.hue, w.look.blur, w.look.mirror) = (0.5, 0.5, true));
        assert_eq!(others.unwrap(), first);
        assert_eq!(name_of(|w| w.look.loop_fade = 0.0), None);
        assert_eq!(name_of(|w| w.moving = false), None);
    }

    #[test]
    fn finds_the_copy_and_forgets_the_others() {
        let folder = Folder::new("find");
        let file = folder.0.join("wallpaper.mp4");
        let wallpaper = wallpaper(&file, 1.0);
        assert_eq!(find(&wallpaper, SCREEN), None);
        let name = name(&wallpaper, SCREEN).unwrap();
        let copy = folder.0.join(format!("{name}1500.mp4"));
        let others = ["loop-0123456789abcdef-0.mp4", &format!("{name}1500.new")];
        for file in [&file, &copy, &folder.0.join("smooth.mp4")] {
            fs::write(file, "").unwrap();
        }
        for other in others {
            fs::write(folder.0.join(other), "").unwrap();
        }
        let found = Some((copy.clone(), ClockTime::from_mseconds(1500)));
        assert_eq!(find(&wallpaper, SCREEN), found);
        forget(&folder.0, Some(&copy)).unwrap();
        assert_eq!(fs::read_dir(&folder.0).unwrap().count(), 3);
        assert_eq!(find(&wallpaper, SCREEN), found);
        forget(&folder.0, None).unwrap();
        assert_eq!(fs::read_dir(&folder.0).unwrap().count(), 2);
        assert!(file.exists());
    }

    /// 40 pictures in 4 seconds, from dark to bright, with a place to start at every 10
    fn ramp(to: &Path) {
        gst::init().unwrap();
        let pipeline = gst::parse::launch(&format!(
            "appsrc name=source format=time caps=video/x-raw,format=GRAY8,width=64,height=64,framerate=10/1 \
             ! videoconvert ! video/x-raw,format=I420 ! x265enc key-int-max=10 option-string=crf=1:scenecut=0:open-gop=0 \
             ! h265parse ! mp4mux ! filesink location={}",
            to.display()
        ));
        let pipeline = pipeline.unwrap().downcast::<gst::Pipeline>().unwrap();
        let source = pipeline.by_name("source").unwrap();
        let source = source.downcast::<gst_app::AppSrc>().unwrap();
        pipeline.set_state(gst::State::Playing).unwrap();
        for picture in 0..40_u8 {
            let mut buffer = gst::Buffer::from_mut_slice(vec![40 + picture * 4; 64 * 64]);
            let data = buffer.get_mut().unwrap();
            data.set_pts(ClockTime::from_mseconds(100) * u64::from(picture));
            data.set_duration(ClockTime::from_mseconds(100));
            source.push_buffer(buffer).unwrap();
        }
        source.end_of_stream().unwrap();
        let end = [gst::MessageType::Eos, gst::MessageType::Error];
        let bus = pipeline.bus().unwrap();
        let end = bus.timed_pop_filtered(ClockTime::from_seconds(20), &end);
        assert_eq!(end.unwrap().type_(), gst::MessageType::Eos);
        pipeline.set_state(gst::State::Null).unwrap();
    }

    const ENCODER: &str =
        "videoconvert ! video/x-raw,format=I420_10LE ! x265enc option-string=crf=1";

    fn fade_into(
        file: &Path,
        seconds: f32,
        encoder: &str,
        to: &Path,
        go_on: bool,
    ) -> Result<Option<ClockTime>> {
        let copy = Copy {
            to,
            screen: SCREEN,
            format: FORMAT,
            encoder,
        };
        let way = Way::fade(&Video::open(file, FORMAT)?, seconds)?;
        write(file, &way, &copy, &mut Fade(|| Ok(go_on)))
    }

    /// Keeps what it gets and adds the pictures of the start all at once, like the AI.
    #[derive(Default)]
    struct Later {
        kept: Vec<(ClockTime, gst::Buffer)>,
        parts: Vec<f32>,
        done: Vec<f64>,
    }

    impl Over for Later {
        fn go_on(&mut self, done: f64) -> Result<bool> {
            self.done.push(done);
            Ok(true)
        }

        fn next(&mut self, both: Option<Both>, add: Add) -> Result<bool> {
            if let Some(both) = &both {
                self.parts.push(both.part);
                let start = both.start.copy_deep()?;
                self.kept.push((both.place, start));
            }
            if both.is_none() || self.kept.len() == 3 {
                for (place, picture) in self.kept.drain(..) {
                    add(place, picture)?;
                }
            }
            Ok(true)
        }
    }

    /// Which pictures of the ramp are in its copy, and how far each one that `Later` got was on the way
    fn later(name: &str, way: impl Fn(&Video) -> Way) -> (Vec<usize>, Vec<f32>) {
        let folder = Folder::new(name);
        let (file, to) = (folder.0.join("wallpaper.mp4"), folder.0.join("copy.mp4"));
        ramp(&file);
        let copy = Copy {
            to: &to,
            screen: SCREEN,
            format: "format=Y444_10LE",
            encoder: ENCODER,
        };
        let way = way(&Video::open(&file, FORMAT).unwrap());
        let mut later = Later::default();
        write(&file, &way, &copy, &mut later).unwrap();
        assert!(later.done.is_sorted() && later.done[0] == 0.0);
        assert!(
            later
                .done
                .last()
                .is_some_and(|done| (0.9..=1.0).contains(done))
        );
        let video = Video::open(&to, "format=GRAY8").unwrap();
        let mut seen = Vec::new();
        while let Some((place, picture)) = video.next_at().unwrap() {
            assert_eq!(place.mseconds(), seen.len() as u64 * 100);
            let light = picture.buffer().unwrap().map_readable().unwrap()[64 * 32 + 32];
            seen.push(((f32::from(light) - 40.0) / 4.0).round() as usize);
        }
        (seen, later.parts)
    }

    #[test]
    fn pictures_between_can_come_later() {
        let (seen, parts) = later("later", |video| Way::fade(video, 0.5).unwrap());
        assert_eq!(seen, (10..35).chain(0..10).collect::<Vec<_>>());
        let parts: Vec<_> = parts.iter().map(|part| (part * 10.0).round()).collect();
        assert_eq!(parts, [0.0, 2.0, 4.0, 6.0, 8.0]);
    }

    #[test]
    fn new_pictures_come_between_the_last_and_the_first_one() {
        let way = |start, end, fade, between| {
            let place = |picture| ClockTime::from_mseconds(100) * picture;
            move |_: &Video| Way {
                start: place(start),
                end: place(end),
                fade: place(fade),
                between,
            }
        };
        let (seen, parts) = later("between", way(2, 38, 0, 3));
        assert_eq!(parts, [0.25, 0.5, 0.75]);
        // `Later` puts the first one there.
        let new = [2; 3].into_iter();
        assert_eq!(seen, (10..38).chain(new).chain(2..10).collect::<Vec<_>>());
        let (seen, parts) = later("cut", way(2, 38, 0, 0));
        assert!(parts.is_empty());
        assert_eq!(seen, (10..38).chain(2..10).collect::<Vec<_>>());
        // And a fade can leave something out as well.
        let (seen, parts) = later("left-out", way(3, 36, 4, 0));
        assert_eq!(parts, [0.0, 0.25, 0.5, 0.75]);
        assert_eq!(seen, (10..32).chain(3..10).collect::<Vec<_>>());
    }

    #[test]
    fn the_copy_goes_around_with_the_end_in_the_start() {
        let folder = Folder::new("write");
        let (file, to) = (folder.0.join("wallpaper.mp4"), folder.0.join("copy.mp4"));
        ramp(&file);
        let first = fade_into(&file, 0.5, ENCODER, &to, true).unwrap();
        assert_eq!(first, Some(ClockTime::from_seconds(1)));
        let video = Video::open(&to, "format=GRAY8").unwrap();
        assert_eq!(video.length.mseconds(), 3500);
        assert_eq!(video.size(), Some((64, 64))); // never larger
        let mut seen = Vec::new();
        while let Some(picture) = video.next().unwrap() {
            seen.push(picture.map_readable().unwrap()[64 * 32 + 32]);
        }
        // Which picture of the video each one is. The last five fade into the first five.
        let mixed = |step: usize| {
            (35 + step) as f32 * (1.0 - step as f32 / 5.0) + step as f32 * (step as f32 / 5.0)
        };
        let expected = (10..35)
            .map(|at| at as f32)
            .chain((0..5).map(mixed))
            .chain((5..10).map(|at| at as f32));
        let expected: Vec<_> = expected.collect();
        assert_eq!(seen.len(), expected.len());
        for (at, (seen, expected)) in seen.iter().zip(&expected).enumerate() {
            let expected = 40.0 + expected * 4.0;
            assert!(
                (f32::from(*seen) - expected).abs() < 3.0,
                "{at}: {seen} is not {expected}"
            );
        }
    }

    #[test]
    fn a_fade_beyond_the_picture_starts_where_the_fade_ends() {
        let folder = Folder::new("beyond");
        let (file, to) = (folder.0.join("wallpaper.mp4"), folder.0.join("copy.mp4"));
        ramp(&file);
        // The picture is at 1.0 s. There is no more than a quarter for the fade.
        let first = fade_into(&file, 1.0, ENCODER, &to, true).unwrap();
        assert_eq!(first, Some(ClockTime::from_seconds(1)));
        assert_eq!(
            Video::open(&to, "format=GRAY8").unwrap().length.mseconds(),
            3000
        );
    }

    #[test]
    fn stops_when_nobody_wants_it() {
        let folder = Folder::new("stop");
        let (file, to) = (folder.0.join("wallpaper.mp4"), folder.0.join("copy.mp4"));
        ramp(&file);
        assert_eq!(fade_into(&file, 0.5, ENCODER, &to, false).unwrap(), None);
        assert!(fade_into(&file, 0.5, "nothing", &to, true).is_err());
    }
}
