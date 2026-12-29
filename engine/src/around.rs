// SPDX-License-Identifier: GPL-3.0-only

//! Makes a copy of a video that goes around: an AI draws how its end turns into its start, while both of them run on.

use std::{fs, mem, path::Path, time::Instant};

use anyhow::{Context, Result, ensure};
use cosmic_config::{ConfigGet, ConfigSet};
use gst::ClockTime;
use kosmicengine::Wallpaper;

use crate::{
    fps::{Colors, Folder, Job, Stopped, cover, name, notify, save},
    loops::{Add, Both, Copy, FORMAT, Over, encoder, overlap, write},
    player::{Video, seamless},
};

/// So long it takes from the end to the start, as one sees it.
const SECONDS: f32 = 1.0;
/// So many pictures the AI draws at once. All of them would take gigabytes on the disk.
const PIECE: usize = 24;
/// Over this part of the way the video turns into what the AI makes of it, and back. The first pictures of the AI are a few
/// pixels too far on their way already.
const EDGE: f32 = 0.2;
/// It draws one picture while so many others are written.
const SLOWER: f64 = 40.0;

/// How much of a picture is from the AI, on the way from 0 to 1
fn drawn(part: f32) -> f32 {
    let way = (part.min(1.0 - part) / EDGE).clamp(0.0, 1.0);
    way * way * (3.0 - 2.0 * way)
}

/// 8 bits for each number of a picture that has 10
fn eight(ten: &[u8]) -> Vec<u8> {
    let numbers = ten.as_chunks::<2>().0.iter();
    numbers
        .map(|ten| ((u16::from_le_bytes(*ten) + 2) >> 2).min(255) as u8)
        .collect()
}

impl Job {
    pub fn go_around(&mut self) -> Result<Result<(), Stopped>> {
        let wallpaper = self.wallpaper()?;
        let file = wallpaper.straight().filter(|file| file.is_file());
        let file = file.context("Its file is gone")?;
        ensure!(!seamless(&file)?, "It already starts again without a jump");
        let screen = self.largest()?;
        let video = Video::open(&file, FORMAT)?;
        let size = cover(video.size().context("It has no size")?, screen);
        let colors = Colors::new(&video.colors().context("It has no colors")?);
        let seconds = SECONDS * wallpaper.look.speed;
        let (rate, fade) = overlap(&video, seconds)?;
        let rate = rate.context("It does not say how many pictures a second it has")?;
        let pictures = video.length.seconds_f64() * rate;
        drop(video);

        let folder = file.parent().context("It has no folder")?;
        let work = Folder::new(folder.join("making"))?;
        let nothing = work.0.join("nothing.png");
        save(&[0; 64 * 64 * 3], (64, 64), &nothing)?;
        let part = work.0.join("around.mp4");
        // Without the graphics card it takes minutes longer, but the AI does that as well.
        let encoder = match encoder()? {
            Some(encoder) => format!("video/x-raw, {FORMAT} ! {encoder}"),
            None => {
                "video/x-raw, format=I420_10LE ! x265enc speed-preset=medium option-string=crf=15"
                    .into()
            }
        };
        let copy = Copy {
            to: &part,
            screen,
            // The AI wants all colors for every pixel.
            format: "format=Y444_10LE",
            encoder: &format!("videoconvert dither=none n-threads=4 ! {encoder}"),
        };
        self.last = Instant::now();
        let mut artist = Artist {
            job: self,
            colors,
            size,
            count: (fade * rate).round() as usize,
            pictures,
            work: &work.0,
            given: None,
            waiting: Vec::new(),
            written: 0.0,
            drew: 0,
        };
        if write(&file, seconds, &copy, &mut artist)?.is_none() {
            return Ok(Err(Stopped));
        }

        // Only now, because someone may have changed the list meanwhile
        let mut list = self.config.get::<Vec<Wallpaper>>("list")?;
        let Some(wallpaper) = list.iter_mut().find(|wallpaper| wallpaper.id == self.id) else {
            return Ok(Err(Stopped));
        };
        let old = mem::replace(&mut wallpaper.file, path(&file)?);
        let around = wallpaper.around();
        fs::rename(part, &around)?;
        // It may play another version by now.
        wallpaper.file = if old == wallpaper.file {
            path(&around)?
        } else {
            old
        };
        let name = wallpaper.name.clone();
        self.config.set("list", list)?;
        notify(
            &format!("{name} has a loop now"),
            "Its end turns into its start",
        );
        Ok(Ok(()))
    }
}

fn path(file: &Path) -> Result<String> {
    let path = file.to_str().context("Its folder has a strange name")?;
    Ok(path.into())
}

/// Lets the AI draw the pictures between the end and the start of a video.
struct Artist<'a> {
    job: &'a mut Job,
    colors: Colors,
    size: (u32, u32),
    /// So many pictures it takes from the end to the start.
    count: usize,
    /// So many the video has.
    pictures: f64,
    work: &'a Path,
    given: Option<Folder>,
    /// The places of the pictures that the AI gets next, in the video and on the way
    waiting: Vec<(ClockTime, usize)>,
    /// How much of the copy is written, from 0 to 1
    written: f64,
    drew: usize,
}

impl Over for Artist<'_> {
    fn go_on(&mut self, done: f64) -> Result<bool> {
        self.written = done;
        self.job.go_on(self.done(self.drew))
    }

    fn next(&mut self, both: Option<Both>, add: Add) -> Result<bool> {
        if let Some(both) = &both {
            self.give(both)?;
        }
        if self.waiting.is_empty() || both.is_some() && self.waiting.len() < PIECE {
            return Ok(true);
        }
        self.draw(add)
    }
}

impl Artist<'_> {
    fn done(&self, drew: usize) -> f64 {
        let all = self.pictures + self.count as f64 * SLOWER;
        (self.written * self.pictures + drew as f64 * SLOWER) / all
    }

    /// The AI spreads its pictures evenly over all that it gets, two by two. With one more than two for each, the first one
    /// lies on the first of its two, and each one after it a bit further on its way to the second: just what this needs. It
    /// takes no time to go from nothing to nothing where other pieces are.
    fn give(&mut self, both: &Both) -> Result<()> {
        let given = match &mut self.given {
            Some(given) => given,
            given => {
                let folder = Folder::new(self.work.join("given"))?;
                for picture in 0..=self.count * 2 {
                    fs::hard_link(self.work.join("nothing.png"), name(&folder.0, picture))?;
                }
                given.insert(folder)
            }
        };
        let at = (both.part * self.count as f32).round() as usize;
        let after = self.waiting.last().is_none_or(|last| last.1 < at);
        ensure!(after && at < self.count, "Its pictures come unevenly");
        for (picture, which) in [(&*both.end, 0), (both.start, 1)] {
            let to = name(&given.0, at * 2 + which);
            fs::remove_file(&to)?; // or it would write into all of them
            let rgb = self.colors.rgb(&eight(&picture.map_readable()?));
            save(&rgb, self.size, &to)?;
        }
        self.waiting.push((both.place, at));
        Ok(())
    }

    fn draw(&mut self, add: Add) -> Result<bool> {
        let given = self.given.take().context("The AI has nothing to do")?;
        let new = Folder::new(self.work.join("new"))?;
        let waiting = mem::take(&mut self.waiting);
        let done = self.done(self.drew);
        self.drew += waiting.len();
        let part = (done, self.done(self.drew) - done);
        if (self.job.ask(&given.0, &new.0, self.count, part)?).is_err() {
            return Ok(false);
        }
        for (place, at) in waiting {
            if !self.job.go_on(self.done(self.drew))? {
                return Ok(false);
            }
            let way = at as f32 / self.count as f32;
            let mut rgb = image::open(name(&new.0, at + 1))?.into_rgb8().into_raw();
            let drawn = drawn(way);
            if drawn < 1.0 {
                let real = name(&given.0, at * 2 + usize::from(way > 0.5));
                let real = image::open(real)?.into_rgb8();
                for (color, real) in rgb.iter_mut().zip(real.iter()) {
                    let (ours, real) = (f32::from(*color), f32::from(*real));
                    *color = (real + (ours - real) * drawn).round() as u8;
                }
            }
            add(place, gst::Buffer::from_mut_slice(self.colors.planes(&rgb)))?;
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gst_video::VideoColorimetry;

    #[test]
    fn begins_and_ends_with_the_video_itself() {
        let parts = [0.0, 0.05, 0.1, 0.2, 0.5, 0.8, 0.9, 0.95, 1.0].map(drawn);
        assert_eq!(parts[..1], [0.0]);
        assert!((parts[2] - 0.5).abs() < 0.001 && parts[1] > 0.0 && parts[1] < 0.25);
        assert_eq!(parts[3..6], [1.0; 3]);
        for (one, other) in parts.iter().zip(parts.iter().rev()) {
            assert!((one - other).abs() < 0.001);
        }
    }

    #[test]
    fn colors_stay_the_same_on_the_way_to_the_ai() {
        gst::init().unwrap();
        let colors: VideoColorimetry = "bt709".parse().unwrap();
        let colors = Colors::new(&colors);
        let rgb = [
            255, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 255, 0, 0, 0, 120, 80, 200,
        ];
        let back = colors.rgb(&eight(&colors.planes(&rgb)));
        assert_eq!(back.len(), rgb.len());
        for (one, other) in back.iter().zip(&rgb) {
            assert!(one.abs_diff(*other) <= 2, "{back:?}");
        }
    }
}
