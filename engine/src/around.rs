// SPDX-License-Identifier: GPL-3.0-only

//! Makes a copy of a video that goes around: an AI draws the pictures that are missing between its end and its start.

use std::{
    fs, mem,
    path::{Path, PathBuf},
    time::Instant,
};

use anyhow::{Context, Result, ensure};
use cosmic_config::{ConfigGet, ConfigSet};
use gst::ClockTime;
use kosmicengine::Wallpaper;

use crate::{
    artist::{Folder, name, save},
    fps::{Colors, ENCODER, Job, Stopped, cover, notify},
    loops::{Add, Both, Copy, FORMAT, Over, Way, write},
    player::{SHORTEST, Video},
    read,
    ways::{Choice, Shot, choices, ends, seen},
};

/// It tries the ways with small pictures, and with no more than so many in a second.
const SMALL: (u32, u32) = (640, 360);
const RATE: f64 = 60.0;
/// At most this part of a video is left out to find a better way, and no more than so many seconds.
const LESS: f64 = 0.1;
const SECONDS: f64 = 3.0;
/// It tries one way while so many pictures are written.
const SLOWER: f64 = 5.0;
/// About so many more ways it tries that are hardly different from the best one.
const MORE: usize = 18;
/// On a way with more steps the AI has to go closer to the end and to the start. Alone it draws nothing that is less than a
/// tenth away from them, so the first step would be a jump.
const CLOSE: usize = 10;

/// 8 bits for each number of a picture that has 10
fn eight(ten: &[u8]) -> Vec<u8> {
    let numbers = ten.as_chunks::<2>().0.iter();
    numbers
        .map(|ten| ((u16::from_le_bytes(*ten) + 2) >> 2).min(255) as u8)
        .collect()
}

/// What the way to the AI and back takes from a picture: colors beyond red, green and blue, and two of its ten bits
fn lost(colors: &Colors, ten: &[u8]) -> Vec<i16> {
    let number = |ten: &[u8; 2]| u16::from_le_bytes(*ten) as i16;
    let back = colors.planes(&colors.rgb(&eight(ten)));
    let both = ten.as_chunks().0.iter().zip(back.as_chunks().0);
    both.map(|(ten, back)| number(ten) - number(back)).collect()
}

/// A picture that the AI drew, with what the two pictures it is between had lost
fn whole(colors: &Colors, rgb: &[u8], [one, other]: &[Vec<i16>; 2], part: f32) -> Vec<u8> {
    let mut ten = colors.planes(rgb);
    for ((ten, one), other) in ten.as_chunks_mut().0.iter_mut().zip(one).zip(other) {
        let lost = f32::from(*one) * (1.0 - part) + f32::from(*other) * part;
        let all = f32::from(u16::from_le_bytes(*ten)) + lost.round();
        *ten = (all.clamp(0.0, 1023.0) as u16).to_le_bytes();
    }
    ten
}

impl Job {
    pub fn go_around(&mut self) -> Result<Result<(), Stopped>> {
        let wallpaper = self.wallpaper()?;
        let file = wallpaper.straight().filter(|file| file.is_file());
        let file = file.context("Its file is gone")?;
        ensure!(
            !read::loops(&file)?,
            "It already starts again without a jump"
        );
        let screen = self.largest()?;
        let video = Video::open(&file, FORMAT)?;
        ensure!(video.length.seconds_f32() >= SHORTEST, "It is too short");
        let size = cover(video.size().context("It has no size")?, screen);
        let colors = Colors::new(&video.colors().context("It has no colors")?);
        let rate = video
            .rate()
            .context("It does not say how many pictures a second it has")?;
        drop(video);

        let folder = file.parent().context("It has no folder")?;
        let work = Folder::new(folder.join("making"))?;
        let part = work.0.join("around.mp4");
        self.last = Instant::now();
        let Ok((way, tried)) = self.best(&file, rate, &colors, &work.0)? else {
            return Ok(Err(Stopped));
        };
        println!("{}: {way:?}", wallpaper.name);
        let copy = Copy {
            to: &part,
            screen,
            // The AI wants all colors for every pixel.
            format: "format=Y444_10LE",
            encoder: ENCODER,
        };
        let mut artist = Artist {
            job: self,
            colors,
            size,
            work: &work.0,
            places: Vec::new(),
            lost: Default::default(),
            tried,
            done: tried,
        };
        if write(&file, &way, &copy, &mut artist)?.is_none() {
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

    /// Lets the AI draw many ways from the end to the start in small pictures, and tells which one is seen least. And how
    /// much of the whole work that was.
    fn best(
        &mut self,
        file: &Path,
        rate: f64,
        colors: &Colors,
        work: &Path,
    ) -> Result<Result<(Way, f64), Stopped>> {
        let video = Video::open(file, "format=Y444")?;
        let size = cover(video.size().context("It has no size")?, SMALL);
        drop(video);
        let what = format!("format=Y444, width={}, height={}", size.0, size.1);
        let video = Video::open(file, &what)?;
        let all = video.length.seconds_f64() * rate;
        let every = (rate / RATE).round().max(1.0);
        let (pictures, second) = (all / every, (rate / every).round() as usize);
        let most = (pictures * LESS).min(SECONDS * second as f64) as usize;
        let every = every as usize;
        let count = (most + second).min(pictures as usize / 2);
        let (end, start) = ends(&video, rate, every, count)?;
        drop(video);
        ensure!(end.len().min(start.len()) > most + 2, "It is too short");

        let mut choices = choices(&lights(&end), &lights(&start), most, second);
        let expected = choices.len() + MORE;
        let part = SLOWER / (expected as f64 * SLOWER + all);
        let files = ["end.png", "start.png"].map(|name| work.join(name));
        let mut best: Option<(f32, Choice)> = None;
        let mut tried = 0;
        while let Some(choice) = choices.get(tried).copied() {
            let shots = [&end[choice.end], &start[choice.start]];
            for (shot, to) in shots.into_iter().zip(&files) {
                save(&colors.rgb(&shot.planes), size, to)?;
            }
            let lost = shots.map(|shot| {
                let ten = shot.planes.iter();
                let ten = ten.flat_map(|eight| (u16::from(*eight) << 2).to_le_bytes());
                lost(colors, &ten.collect::<Vec<_>>())
            });
            let part = (tried.min(expected) as f64 * part, part);
            let Ok(drawn) = self.between(&files, choice.between, work, part)? else {
                return Ok(Err(Stopped));
            };
            let mut way = Vec::new();
            for (at, picture) in drawn.iter().enumerate() {
                let part = (at + 1) as f32 / (choice.between + 1) as f32;
                let planes = whole(colors, &image::open(picture)?.into_rgb8(), &lost, part);
                way.push(eight(&planes[..planes.len() / 3]));
            }
            let way: Vec<_> = way.iter().map(Vec::as_slice).collect();
            let mut before = lights(&end[choice.end..]);
            before.truncate(second);
            before.reverse();
            let mut after = lights(&start[choice.start..]);
            after.truncate(second);
            let seen = seen(&before, &way, &after, size.0 as usize);
            println!("{choice:?}: {seen:.2}");
            if best.is_none_or(|(least, _)| seen < least) {
                best = Some((seen, choice));
            }
            tried += 1;
            // After the last one, what is near the best one. Until nothing there is better.
            if let Some((_, best)) = best.filter(|_| tried == choices.len()) {
                let mut near = best.near(most);
                near.retain(|way| !choices.contains(way));
                choices.extend(near);
            }
        }
        let (_, best) = best.context("There is no way")?;
        let way = Way {
            start: start[best.start].place,
            end: end[best.end].place + ClockTime::from_seconds_f64(1.0 / rate),
            fade: ClockTime::ZERO,
            between: (best.between + 1) * every - 1,
        };
        Ok(Ok((way, expected as f64 * part)))
    }

    /// Lets the AI draw so many pictures between two others, evenly on the way from the one to the other. Tells where they
    /// are.
    fn between(
        &mut self,
        [one, other]: &[PathBuf; 2],
        count: usize,
        work: &Path,
        part: (f64, f64),
    ) -> Result<Result<Vec<PathBuf>, Stopped>> {
        if count == 0 {
            return Ok(Ok(Vec::new()));
        }
        let steps = count + 1;
        // The AI spreads its pictures from the first one over the time of all that it gets. That is twice the way to the
        // second one, and for the rest it only repeats that.
        let mut draw = |one: &Path, other: &Path, to: &str, count, part| {
            let given = Folder::new(work.join("given"))?;
            for (at, picture) in [one, other].into_iter().enumerate() {
                fs::hard_link(picture, name(&given.0, at))?;
            }
            let to = work.join(to);
            let _ = fs::remove_dir_all(&to); // from the way before
            fs::create_dir(&to)?;
            let drawn = self.ask(&given.0, &to, count, part)?;
            anyhow::Ok(drawn.map(|()| to))
        };
        let Ok(all) = draw(one, other, "all", steps * 2, part)? else {
            return Ok(Err(Stopped));
        };
        let mut pictures: Vec<_> = (1..steps).map(|at| name(&all, at + 1)).collect();
        if steps > CLOSE {
            let part = (part.0 + part.1, 0.0);
            let Ok(quarters) = draw(one, other, "quarters", 8, part)? else {
                return Ok(Err(Stopped));
            };
            for (from, quarter, to) in [(one, 1, "first"), (other, 3, "last")] {
                let quarter = name(&quarters, quarter + 1);
                let Ok(near) = draw(from, &quarter, to, steps, part)? else {
                    return Ok(Err(Stopped));
                };
                for at in (1..steps).take_while(|at| at * 4 < steps) {
                    let place = if to == "first" { at } else { steps - at };
                    pictures[place - 1] = name(&near, at * 2 + 1);
                }
            }
        }
        Ok(Ok(pictures))
    }
}

fn lights(film: &[Shot]) -> Vec<&[u8]> {
    film.iter().map(Shot::light).collect()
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
    work: &'a Path,
    /// Where its pictures belong, and how far each is on the way
    places: Vec<(ClockTime, f32)>,
    lost: [Vec<i16>; 2],
    /// How much of the work was done before, and is done now
    tried: f64,
    done: f64,
}

impl Over for Artist<'_> {
    fn go_on(&mut self, done: f64) -> Result<bool> {
        self.done = self.tried + done * (1.0 - self.tried);
        self.job.go_on(self.done)
    }

    fn next(&mut self, both: Option<Both>, add: Add) -> Result<bool> {
        let files = ["end.png", "start.png"].map(|name| self.work.join(name));
        if let Some(both) = both {
            if self.places.is_empty() {
                let pictures = [&*both.end, both.start].into_iter();
                for ((picture, to), lost) in pictures.zip(&files).zip(&mut self.lost) {
                    let ten = picture.map_readable()?;
                    save(&self.colors.rgb(&eight(&ten)), self.size, to)?;
                    *lost = self::lost(&self.colors, &ten);
                }
            }
            self.places.push((both.place, both.part));
            return Ok(true);
        }
        let count = self.places.len();
        let Ok(drawn) = self
            .job
            .between(&files, count, self.work, (self.done, 0.0))?
        else {
            return Ok(false);
        };
        for ((place, part), picture) in self.places.iter().zip(drawn) {
            if !self.job.go_on(self.done)? {
                return Ok(false);
            }
            let rgb = image::open(picture)?.into_rgb8();
            let whole = whole(&self.colors, &rgb, &self.lost, *part);
            add(*place, gst::Buffer::from_mut_slice(whole))?;
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gst_video::VideoColorimetry;

    #[test]
    fn a_picture_gets_back_what_it_lost_on_the_way_to_the_ai() {
        gst::init().unwrap();
        let colors: VideoColorimetry = "bt709".parse().unwrap();
        let colors = Colors::new(&colors);
        let ten = |planes: [[u16; 2]; 3]| -> Vec<u8> {
            let all = planes.as_flattened().iter();
            all.flat_map(|number| number.to_le_bytes()).collect()
        };
        // A dark red that no screen can show and an even gray, then the same two a bit brighter
        let one = ten([[133, 501], [401, 512], [803, 512]]);
        let other = ten([[141, 509], [401, 512], [803, 512]]);
        let rgb = colors.rgb(&eight(&one));
        assert_ne!(colors.planes(&rgb), one);
        let lost = [&one, &other].map(|ten| lost(&colors, ten));
        assert_eq!(whole(&colors, &rgb, &lost, 0.0), one);
        let rgb = colors.rgb(&eight(&other));
        assert_eq!(whole(&colors, &rgb, &lost, 1.0), other);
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
