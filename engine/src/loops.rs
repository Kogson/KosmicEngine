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

use anyhow::{Context, Result, anyhow, bail, ensure};
use gst::{ClockTime, prelude::*};
use kosmicengine::Wallpaper;

use crate::{
    job::STEP,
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
const FORMAT: &str = "format=P010_10LE";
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
    let encoder = encoder()?.context("The graphics card has no H.265 encoder")?;
    let made = write(file, fade(&wallpaper), size, encoder, &part, &mut go_on);
    if let Ok(Some(start)) = made {
        let copy = folder.join(format!("{name}{}.mp4", start.mseconds()));
        fs::rename(part, &copy)?;
        return forget(folder, Some(&copy));
    }
    let _ = fs::remove_file(part);
    made.map(drop)
}

/// Writes the video from its picture on, once around: its end fades into its start, `fade` seconds long. Tells where in the
/// video that is, or `None` if it should not go on.
fn write(
    file: &Path,
    fade: f32,
    screen: (u32, u32),
    encoder: &str,
    to: &Path,
    go_on: &mut dyn FnMut() -> Result<bool>,
) -> Result<Option<ClockTime>> {
    let video = Video::open(file, FORMAT)?;
    let length = video.length.seconds_f64();
    ensure!(length >= f64::from(SHORTEST), "It is too short");
    let rate = video.rate();
    let (width, height) = cover(video.size().context("It has no size")?, screen);
    let what = format!("{FORMAT}, width={width}, height={height}");
    drop(video);

    let video = Video::open(file, &what)?;
    // A whole number of pictures: then those of the end and the start are due together.
    let whole = |fade: f64, rate: f64| (fade * rate).round().max(1.0) / rate;
    let fade = f64::from(fade).min(length / 4.0);
    let fade = ClockTime::from_seconds_f64(rate.map_or(fade, |rate| whole(fade, rate)));
    let near = ClockTime::from_seconds_f64(rate.map_or(0.001, |rate| 0.5 / rate));
    // Here the start of the video begins to come in.
    let turn = video.length - fade;

    let (how, place) = its_picture(file, video.length);
    video.go_to(how, place)?;
    let mut now = video.next()?;
    // The pictures in the fade are not there alone.
    if now.as_ref().is_none_or(|(place, _)| *place + near < fade) {
        video.go_to(gst::SeekFlags::ACCURATE, fade)?;
        now = video.next()?;
    }
    let (first, sample) = now.as_ref().context("There is no picture in it")?;
    let first = *first;
    let caps = sample.caps_owned().context("It has no format")?;
    // Left as it is when this ends early: switched off, the processor would still work through all pictures it has, and the
    // program is over then anyway.
    let output = ManuallyDrop::new(Output::new(to, encoder, &caps)?);
    let add = |place: ClockTime, mut picture: gst::Buffer| {
        let data = picture.make_mut();
        data.set_pts(place - first);
        data.set_dts(None);
        output.add(picture)
    };

    let mut start = None;
    while let Some((place, sample)) = now {
        if !go_on()? {
            return Ok(None);
        }
        let mut picture = sample.buffer_owned().context("A picture is empty")?;
        drop(sample);
        if place + near >= turn {
            let inside = place.saturating_sub(turn);
            let (video, other) = match &mut start {
                Some(start) => start,
                start => {
                    let video = Video::open(file, &what)?;
                    let other = video.next()?.context("There is no picture in it")?;
                    start.insert((video, other))
                }
            };
            while other.0 + near < inside {
                *other = video.next()?.context("It ends too early")?;
            }
            let other = other.1.buffer().context("A picture is empty")?;
            let part = inside.seconds_f32() / fade.seconds_f32();
            let mut mixed = picture.make_mut().map_writable()?;
            mix(&mut mixed, &other.map_readable()?, part)?;
        }
        add(place, picture)?;
        now = video.next()?;
    }
    drop(video);
    // Then the start alone, up to where the copy began
    let (video, _) = start.context("It is shorter than it says")?;
    while let Some((place, sample)) = video.next()?
        && place + near < first
    {
        if !go_on()? {
            return Ok(None);
        }
        let picture = sample.buffer_owned().context("A picture is empty")?;
        add(turn + place, picture)?;
    }
    Ok(output.finish(go_on)?.then_some(first))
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

/// Puts a part of the other picture into this one, from 0 to 1. They have 16 bits for each number.
pub fn mix(picture: &mut [u8], other: &[u8], part: f32) -> Result<()> {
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

    fn ramp(to: &Path) {
        ramp_of("1/1", to);
    }

    /// 40 pictures in 4 seconds, from dark to bright, with a place to start at every 10. `pixels` says how wide each of its
    /// 64 x 64 pixels is.
    fn ramp_of(pixels: &str, to: &Path) {
        gst::init().unwrap();
        let pipeline = gst::parse::launch(&format!(
            "appsrc name=source format=time caps=video/x-raw,format=GRAY8,width=64,height=64,framerate=10/1,pixel-aspect-ratio={pixels} \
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

    #[test]
    fn the_copy_goes_around_with_the_end_in_the_start() {
        let folder = Folder::new("write");
        let (file, to) = (folder.0.join("wallpaper.mp4"), folder.0.join("copy.mp4"));
        ramp(&file);
        let first = write(&file, 0.5, SCREEN, ENCODER, &to, &mut || Ok(true)).unwrap();
        assert_eq!(first, Some(ClockTime::from_seconds(1)));
        let video = Video::open(&to, "format=GRAY8").unwrap();
        assert_eq!(video.length.mseconds(), 3500);
        assert_eq!(video.size(), Some((64, 64))); // never larger
        let mut seen = Vec::new();
        while let Some((_, picture)) = video.next().unwrap() {
            let picture = picture.buffer().unwrap().map_readable().unwrap();
            seen.push(picture[64 * 32 + 32]);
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
    fn a_video_with_wide_pixels_keeps_its_shape() {
        let folder = Folder::new("wide");
        let (file, to) = (folder.0.join("wallpaper.mp4"), folder.0.join("copy.mp4"));
        ramp_of("4/3", &file);
        write(&file, 0.5, SCREEN, ENCODER, &to, &mut || Ok(true)).unwrap();
        let video = Video::open(&to, "format=GRAY8").unwrap();
        assert_eq!(video.size(), Some((84, 64)));
        let (_, picture) = video.next().unwrap().unwrap();
        let picture = picture.buffer().unwrap().map_readable().unwrap();
        // Nothing black around it
        let middle = picture[84 * 32 + 42];
        for corner in [0, 83, 84 * 63, 84 * 64 - 1] {
            assert!(
                picture[corner].abs_diff(middle) < 3,
                "{corner}: {}",
                picture[corner]
            );
        }
    }

    #[test]
    fn a_fade_beyond_the_picture_starts_where_the_fade_ends() {
        let folder = Folder::new("beyond");
        let (file, to) = (folder.0.join("wallpaper.mp4"), folder.0.join("copy.mp4"));
        ramp(&file);
        // The picture is at 1.0 s. There is no more than a quarter for the fade.
        let first = write(&file, 1.0, SCREEN, ENCODER, &to, &mut || Ok(true)).unwrap();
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
        assert_eq!(
            write(&file, 0.5, SCREEN, ENCODER, &to, &mut || Ok(false)).unwrap(),
            None
        );
        assert!(write(&file, 0.5, SCREEN, "nothing", &to, &mut || Ok(true)).is_err());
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
}
