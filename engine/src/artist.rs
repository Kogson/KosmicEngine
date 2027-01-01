// SPDX-License-Identifier: GPL-3.0-only

//! Lets an AI draw pictures between others, each at a moment of its own.

use std::{
    collections::HashMap,
    fs,
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use image::{
    ImageReader, RgbImage,
    imageops::{grayscale, thumbnail},
};
use kosmicengine::artist;
use rustix::process::Pid;

use crate::{
    job::{Job, STEP, at_once},
    read::{BLOCK, SMALL, SOFT, Soft, moved},
};

/// Newer ones and slower ways to use them come a bit closer to pictures that they did not get to see. But then everything
/// rests for a moment at every real picture, or the ones in between are softer.
const MODEL: &str = "rife-v4.18";

/// Between two of the pictures that the artist has: 0 is the one, 1 the other.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Moment {
    pub from: usize,
    pub to: usize,
    pub part: f64,
}

/// Runs the AI, again and again.
pub struct Artist {
    /// Where its pictures are
    work: Folder,
    /// Those that it got, by their number
    given: HashMap<usize, Arc<Coarse>>,
    curve: Curve,
    /// How often it ran already, and that it worked at least once
    runs: usize,
    drew: bool,
    /// The graphics card only has the memory for one picture at a time.
    careful: bool,
}

/// What it draws: a picture for each moment. All of them are gone with this.
pub struct Drawing {
    program: Child,
    since: Instant,
    folder: Folder,
    count: usize,
    wishes: Vec<Wish>,
    slots: Vec<usize>,
}

/// A moment, as the AI gets it
struct Wish {
    files: [PathBuf; 2],
    near: [Arc<Coarse>; 2],
    part: f64,
}

impl Artist {
    pub fn new(work: PathBuf) -> Result<Self> {
        ensure!(artist().is_dir(), "The AI for it is not installed");
        let work = Folder::new(work)?;
        fs::create_dir(work.0.join("given"))?;
        // For everything that nobody asked for. So small a picture takes no time.
        save(&[0; 3], (1, 1), &work.0.join("nothing.png"))?;
        Ok(Self {
            work,
            given: HashMap::new(),
            curve: Curve::middle(&[]),
            runs: 0,
            drew: false,
            careful: false,
        })
    }

    fn file(&self, picture: usize) -> PathBuf {
        name(&self.work.0.join("given"), picture)
    }

    pub fn give(&mut self, picture: usize, rgb: &RgbImage) -> Result<()> {
        save(rgb, rgb.dimensions(), &self.file(picture))?;
        self.given.insert(picture, Arc::new(coarse(rgb)));
        Ok(())
    }

    pub fn has(&self, picture: usize) -> bool {
        self.given.contains_key(&picture)
    }

    /// Forgets the pictures that are not needed any more.
    pub fn forget(&mut self, needed: impl Fn(usize) -> bool) -> Result<()> {
        let old: Vec<usize> = (self.given.keys().copied())
            .filter(|picture| !needed(*picture))
            .collect();
        for picture in old {
            fs::remove_file(self.file(picture))?;
            self.given.remove(&picture);
        }
        Ok(())
    }

    /// Lets it begin. Meanwhile there is time for something else.
    pub fn start(&mut self, job: &mut Job, moments: &[Moment]) -> Result<Drawing> {
        let wish = |moment: &Moment| {
            let near = |picture| self.given.get(&picture).cloned();
            Some(Wish {
                files: [moment.from, moment.to].map(|picture| self.file(picture)),
                near: [near(moment.from)?, near(moment.to)?],
                part: self.curve.ask(moment.part),
            })
        };
        let wishes: Option<Vec<Wish>> = moments.iter().map(wish).collect();
        self.draw(job, wishes.context("The AI did not get all pictures")?)
    }

    /// The AI can only draw at even steps from the first of its pictures to the last one. But it opens a file for both sides
    /// of every one of them, so each can get two pictures of its own.
    fn draw(&mut self, job: &mut Job, wishes: Vec<Wish>) -> Result<Drawing> {
        self.runs += 1;
        let folder = Folder::new(self.work.0.join(self.runs.to_string()))?;
        let given = folder.0.join("given");
        fs::create_dir(&given)?;
        fs::create_dir(folder.0.join("new"))?;
        let parts: Vec<f64> = wishes.iter().map(|wish| wish.part).collect();
        let (count, slots) = slots(&parts);
        let nothing = self.work.0.join("nothing.png");
        let mut files = vec![&nothing; count * 2 + 1];
        for (wish, slot) in wishes.iter().zip(&slots) {
            [files[slot * 2], files[slot * 2 + 1]] = [&wish.files[0], &wish.files[1]];
        }
        for (at, file) in files.into_iter().enumerate() {
            fs::hard_link(file, name(&given, at))?;
        }
        Ok(Drawing {
            program: self.run(job, &folder.0, count)?,
            since: Instant::now(),
            folder,
            count,
            wishes,
            slots,
        })
    }

    fn run(&self, job: &mut Job, folder: &Path, count: usize) -> Result<Child> {
        // Reading and saving the pictures takes longer than to draw them.
        let threads = if self.careful { "4:1:8" } else { "4:2:8" };
        let program = Command::new(artist().join("rife-ncnn-vulkan"))
            .arg("-i")
            .arg(folder.join("given"))
            .arg("-o")
            .arg(folder.join("new"))
            .arg("-m")
            .arg(artist().join(MODEL))
            .args(["-n", &count.to_string(), "-f", "%08d.png", "-j", threads])
            .stdout(Stdio::null())
            .stderr(fs::File::create(folder.join("log"))?)
            .spawn()
            .context("The AI does not start")?;
        job.helpers.push(Pid::from_child(&program));
        Ok(program)
    }

    /// Waits until it is ready. `done` tells how far the job is when so much of this is there, from 0 to 1.
    pub fn finish(
        &mut self,
        job: &mut Job,
        drawing: &mut Drawing,
        done: &dyn Fn(f64) -> f64,
    ) -> Result<()> {
        let new = drawing.folder.0.join("new");
        let there = || anyhow::Ok(fs::read_dir(&new)?.count());
        for tries in 0.. {
            let end = loop {
                if let Some(end) = drawing.program.try_wait()? {
                    break end;
                }
                // Small pictures are ready long before the first step is over.
                let soon = Duration::from_millis(20) + drawing.since.elapsed() / 4;
                let done = done(there()? as f64 / drawing.count as f64);
                job.wait(done, soon.min(STEP))?;
            };
            let process = Pid::from_child(&drawing.program);
            job.helpers.retain(|helper| *helper != process);
            if end.success() && there()? == drawing.count {
                self.drew = true;
                break;
            }
            let log = fs::read_to_string(drawing.folder.0.join("log"))?;
            println!("The AI failed: {}", reason(&log));
            if self.careful {
                // When it worked before, something else needs the memory of the graphics card right now.
                if !self.drew || tries == 10 {
                    bail!("The AI did not make it: {}", reason(&log));
                }
                let (again, worked) = (Instant::now() + crate::minute(), job.worked);
                while Instant::now() < again {
                    job.wait(done(0.0), STEP)?;
                }
                job.worked = worked;
            }
            self.careful = true;
            drawing.program = self.run(job, &drawing.folder.0, drawing.count)?;
            drawing.since = Instant::now();
        }
        Ok(())
    }

    /// Draws one that was broken once more.
    pub fn again(&mut self, job: &mut Job, drawing: &Drawing, moment: usize) -> Result<RgbImage> {
        println!("The AI draws a broken picture again");
        let (wish, slot) = (&drawing.wishes[moment], drawing.slots[moment]);
        let given = drawing.folder.0.join("given");
        let wish = Wish {
            // It may have forgotten the pictures themselves by now.
            files: [0, 1].map(|side| name(&given, slot * 2 + side)),
            near: wish.near.clone(),
            part: wish.part,
        };
        let mut again = self.draw(job, vec![wish])?;
        let done = job.done();
        self.finish(job, &mut again, &|_| done)?;
        again.picture(0).context("The AI draws broken pictures")
    }

    /// All of them, when they are few or small
    pub fn pictures(
        &mut self,
        job: &mut Job,
        moments: &[Moment],
        done: &dyn Fn(f64) -> f64,
    ) -> Result<Vec<RgbImage>> {
        if moments.is_empty() {
            return Ok(Vec::new());
        }
        let mut drawing = self.start(job, moments)?;
        self.finish(job, &mut drawing, done)?;
        let pictures = (0..moments.len()).map(|moment| match drawing.picture(moment) {
            Some(picture) => Ok(picture),
            None => self.again(job, &drawing, moment),
        });
        pictures.collect()
    }

    /// Finds out at which moments it really draws in this video, with some pictures that it got. From then on it is asked for
    /// others, so that they come out right.
    pub fn learn(
        &mut self,
        job: &mut Job,
        pairs: &[[usize; 2]],
        done: &dyn Fn(f64) -> f64,
    ) -> Result<()> {
        let moments = pairs.iter().flat_map(|[from, to]| {
            (1..8).map(|eighth| Moment {
                from: *from,
                to: *to,
                part: f64::from(eighth) / 8.0,
            })
        });
        let moments: Vec<Moment> = moments.collect();
        self.curve = Curve::middle(&[]);
        let mut drawing = self.start(job, &moments)?;
        self.finish(job, &mut drawing, done)?;
        let soft = |file: &PathBuf| -> Result<Soft> {
            let small = thumbnail(&read(file)?, SMALL.0 as u32, SMALL.1 as u32);
            Ok(Soft::new(&grayscale(&small), SMALL.0, SOFT))
        };
        let new = drawing.folder.0.join("new");
        let files = |(pair, drawn): (&[usize; 2], &[usize])| -> Vec<PathBuf> {
            let [from, to] = pair.map(|picture| self.file(picture));
            let drawn = drawn.iter().map(|slot| name(&new, slot + 1));
            [from].into_iter().chain(drawn).chain([to]).collect()
        };
        let files: Vec<_> = pairs
            .iter()
            .zip(drawing.slots.chunks(7))
            .map(files)
            .collect();
        let curve = |files: &[PathBuf]| -> Result<Option<Curve>> {
            let all: Vec<Soft> = files.iter().map(soft).collect::<Result<_>>()?;
            Ok(all.try_into().ok().and_then(|all| Curve::of(&all)))
        };
        let curves = at_once(&files, |files| curve(files)).into_iter();
        let curves: Vec<Option<Curve>> = curves.collect::<Result<_>>()?;
        let curves: Vec<Curve> = curves.into_iter().flatten().collect();
        self.curve = Curve::middle(&curves);
        println!(
            "The AI's timing, from {} of {}: {:.3?}",
            curves.len(),
            pairs.len(),
            self.curve.0
        );
        Ok(())
    }
}

impl Drawing {
    /// What was drawn for a moment. Nothing if it is broken: graphics cards make a black picture now and then.
    pub fn picture(&self, moment: usize) -> Option<RgbImage> {
        let new = self.folder.0.join("new");
        let picture = read(&name(&new, self.slots[moment] + 1)).ok()?;
        let near = &self.wishes[moment].near;
        (!broken(&coarse(&picture), [&near[0], &near[1]])).then_some(picture)
    }
}

impl Drop for Drawing {
    fn drop(&mut self) {
        let _ = self.program.kill();
        let _ = self.program.wait();
    }
}

/// A folder that is gone afterwards, however it ends
pub struct Folder(pub PathBuf);

impl Folder {
    pub fn new(path: PathBuf) -> Result<Self> {
        let _ = fs::remove_dir_all(&path); // from a time when the PC was switched off
        // It has to be a new one, because in memory others could have put one there.
        fs::DirBuilder::new().mode(0o700).create(&path)?;
        Ok(Self(path))
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// The name that the AI wants for a picture
fn name(folder: &Path, picture: usize) -> PathBuf {
    folder.join(format!("{picture:08}.png"))
}

/// Without packing it, or the AI would need a lot of time to unpack it. It looks at what is in a file and not at its name.
fn save(picture: &[u8], (width, height): (u32, u32), to: &Path) -> Result<()> {
    let head = format!("P6 {width} {height} 255\n");
    Ok(fs::write(to, [head.as_bytes(), picture].concat())?)
}

/// A picture that the AI got, or one that it drew. Only what is in the file tells which one it is.
fn read(file: &Path) -> Result<RgbImage> {
    let file = ImageReader::open(file)?.with_guessed_format()?;
    Ok(file.decode()?.into_rgb8())
}

/// How bright a picture is in each of its parts
type Coarse = [f32; ACROSS * DOWN];
const ACROSS: usize = 16;
const DOWN: usize = 9;

/// From every fourth pixel, that is enough
fn coarse(picture: &RgbImage) -> Coarse {
    let (width, height) = (picture.width() as usize, picture.height() as usize);
    let mut parts = [(0.0, 0.0_f32); ACROSS * DOWN];
    for (y, row) in picture.chunks_exact(width * 3).enumerate().step_by(4) {
        let (parts, _) = parts[y * DOWN / height * ACROSS..].split_at_mut(ACROSS);
        for (x, pixel) in row.chunks_exact(3).enumerate().step_by(4) {
            let part = &mut parts[x * ACROSS / width];
            part.0 += pixel.iter().copied().map(f32::from).sum::<f32>() / 3.0;
            part.1 += 1.0;
        }
    }
    parts.map(|(light, pixels)| light / pixels.max(1.0))
}

/// Whether a picture has nothing to do with the two that it belongs between: most of it is darker than both of them, or
/// brighter. Something that flies by only changes a part of it.
fn broken(picture: &Coarse, near: [&Coarse; 2]) -> bool {
    const PART: f32 = 0.3;
    let (mut darker, mut brighter, mut dark, mut bright) = (0.0, 0.0, 0.0, 0.0);
    for ((light, one), other) in picture.iter().zip(near[0]).zip(near[1]) {
        let (low, high) = (one.min(*other), one.max(*other));
        darker += (low - light).max(0.0);
        brighter += (light - high).max(0.0);
        dark += low;
        bright += 255.0 - high;
    }
    // In a dark or a bright video there is not much to lose, but two steps are always fine.
    let fine = 2.0 * picture.len() as f32;
    darker > dark * PART + fine || brighter > bright * PART + fine
}

/// The last thing the AI said, apart from what it tells about the graphics card
fn reason(log: &str) -> &str {
    let mut lines = log.lines().rev().map(str::trim);
    lines
        .find(|line| !line.is_empty() && !line.starts_with('['))
        .unwrap_or("it crashed")
}

/// How many pictures the AI has to draw for these moments, and which of them is the one for each. It draws the moment
/// `slot / count` in every slot, and each of them only once. In a film with even times many moments are the same, so there are
/// more slots than that, and those who share one spread around it in order of time. Then those beside each other are off by
/// the same.
pub fn slots(parts: &[f64]) -> (usize, Vec<usize>) {
    let (all, count) = (parts.len(), (parts.len() * 5 / 2).max(64));
    let mut order: Vec<usize> = (0..all).collect();
    // Not by what is only rounded
    order.sort_by_key(|at| (parts[*at] * 1000.0).round() as i64);
    let wanted = |at: usize| (parts[order[at]] * count as f64).round() as usize;
    // From below they get crowded upwards, from above downwards. The middle of both is where they belong.
    let (mut up, mut down) = (vec![0; all], vec![0; all]);
    let (mut last, mut next) = (0, 2 * count);
    for at in 0..all {
        last = wanted(at).max(last + 1);
        up[at] = last;
        next = (wanted(all - 1 - at) + count).min(next - 1);
        down[all - 1 - at] = next;
    }
    let mut slots = vec![0; all];
    for (at, moment) in order.into_iter().enumerate() {
        let middle = (up[at] + down[at]).saturating_sub(count) / 2;
        slots[moment] = middle.clamp(at + 1, count - all + at);
    }
    (count, slots)
}

/// Where the AI really draws something that was asked for at each eighth of the way
#[derive(Clone, Debug, PartialEq)]
pub struct Curve([f64; 9]);

impl Curve {
    /// From a picture, what it drew at each eighth of the way, and the next picture. Nothing if too little moves there.
    pub fn of(pictures: &[Soft; 9]) -> Option<Self> {
        /// Less than that is no movement, in pixels, and less blocks with it say nothing.
        const LEAST: f32 = 0.08;
        const ENOUGH: usize = 20;
        // Small steps are measured best, and together they are the whole way.
        let mut ways = vec![vec![[0.0_f32; 2]; 0]];
        for two in pictures.windows(2) {
            let mut way = moved(&two[0], &two[1], BLOCK);
            for (sum, before) in way.iter_mut().zip(&ways[ways.len() - 1]) {
                *sum = [sum[0] + before[0], sum[1] + before[1]];
            }
            ways.push(way);
        }
        let whole = &ways[8];
        let far = |way: &[f32; 2]| way[0].hypot(way[1]);
        let mut most: Vec<f32> = whole.iter().map(far).collect();
        most.sort_by(f32::total_cmp);
        let least = most[most.len() * 7 / 8].max(LEAST);
        let moves: Vec<usize> = (0..whole.len())
            .filter(|at| far(&whole[*at]) >= least)
            .collect();
        if moves.len() < ENOUGH {
            return None;
        }
        let along = |way: &[[f32; 2]]| -> f32 {
            let part = |at: &usize| way[*at][0] * whole[*at][0] + way[*at][1] * whole[*at][1];
            moves.iter().map(part).sum()
        };
        let mut curve = [0.0; 9];
        for (part, way) in curve.iter_mut().zip(&ways).skip(1) {
            *part = f64::from(along(way) / along(whole));
        }
        Some(Self(curve).rising())
    }

    /// Always a bit further than before, from 0 to 1
    fn rising(mut self) -> Self {
        for at in 1..9 {
            let least = self.0[at - 1] + 0.0001;
            self.0[at] = self.0[at].clamp(0.0, 1.0).max(least);
        }
        self.0[8] = self.0[8].max(1.0);
        self
    }

    /// What they have in common. There is no reason to be early on one half of the way and not late on the other.
    pub fn middle(all: &[Self]) -> Self {
        let middle = |at: usize| {
            let mut all: Vec<f64> = all.iter().map(|curve| curve.0[at]).collect();
            all.sort_by(f64::total_cmp);
            all.get(all.len() / 2).copied().unwrap_or(at as f64 / 8.0)
        };
        let middle: [f64; 9] = std::array::from_fn(middle);
        Self(std::array::from_fn(|at| {
            (middle[at] + 1.0 - middle[8 - at]) / 2.0
        }))
        .rising()
    }

    /// What to ask for to get something at this part of the way
    pub fn ask(&self, part: f64) -> f64 {
        let after = self.0.partition_point(|got| *got < part).clamp(1, 8);
        let (from, to) = (self.0[after - 1], self.0[after]);
        let inside = ((part - from) / (to - from)).clamp(0.0, 1.0);
        ((after - 1) as f64 + inside) / 8.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// How far each moment is off
    fn off(parts: &[f64]) -> Vec<f64> {
        let (count, slots) = slots(parts);
        let mut used = slots.clone();
        used.sort_unstable();
        used.dedup();
        assert_eq!(used.len(), parts.len(), "two in one slot");
        assert!(used.first().is_none_or(|slot| *slot > 0));
        assert!(used.last().is_none_or(|slot| *slot < count));
        let off = |(slot, part): (&usize, &f64)| *slot as f64 / count as f64 - part;
        slots.iter().zip(parts).map(off).collect()
    }

    #[test]
    fn every_moment_gets_a_slot_of_its_own() {
        // 24 to 180 pictures a second has only 15 different moments.
        let step = 24.0 / 180.0;
        let all = (0..200).map(|picture| (picture as f64 * step).fract());
        let even: Vec<f64> = all.filter(|part| (0.01..0.99).contains(part)).collect();
        let found = off(&even);
        assert!(found.iter().all(|off| off.abs() < 0.016), "{found:?}");
        // Those beside each other are off by the same, so the speed stays even.
        for two in found.windows(2) {
            assert!((two[1] - two[0]).abs() < 0.03 * step, "{two:?}");
        }
        let uneven: Vec<f64> = (0..150).map(|at| (at as f64 * 0.377).fract()).collect();
        let found = off(&uneven
            .iter()
            .map(|part| part.clamp(0.01, 0.99))
            .collect::<Vec<_>>());
        assert!(found.iter().all(|off| off.abs() < 0.01), "{found:?}");
        // However many there are, and wherever they crowd
        for parts in [
            vec![],
            vec![0.5],
            vec![0.99; 60],
            vec![0.01; 60],
            vec![0.3; 7],
        ] {
            off(&parts);
        }
    }

    #[test]
    fn pictures_can_be_read_whoever_made_them() {
        let folder = std::env::temp_dir().join(format!("kosmicengine-read-{}", std::process::id()));
        let folder = Folder::new(folder).unwrap();
        let picture = RgbImage::from_fn(7, 5, |x, y| image::Rgb([x as u8, y as u8, 200]));
        let file = name(&folder.0, 1);
        save(&picture, picture.dimensions(), &file).unwrap();
        assert_eq!(read(&file).unwrap(), picture);
        picture.save(&file).unwrap(); // as the AI does it
        assert_eq!(read(&file).unwrap(), picture);
        fs::write(&file, "nothing").unwrap();
        assert!(read(&file).is_err());
    }

    #[test]
    fn a_broken_picture_is_found() {
        let picture = |light: &dyn Fn(u32, u32) -> u8| {
            let color = |x, y| image::Rgb([light(x, y); 3]);
            coarse(&RgbImage::from_fn(320, 180, color))
        };
        let night = picture(&|x, _| (x / 20) as u8);
        let day = picture(&|x, y| (90 + x / 4 + y / 4) as u8);
        let (black, white) = (picture(&|_, _| 0), picture(&|_, _| 255));
        for near in [[&night, &night], [&day, &day], [&day, &night]] {
            assert!(!broken(near[0], near) && !broken(near[1], near));
            assert!(broken(&white, near));
        }
        assert!(broken(&black, [&night, &night]));
        assert!(broken(&black, [&day, &day]));
        // It is halfway to a flash of lightning, or right in it.
        let half = picture(&|x, y| (172 + x / 8 + y / 8) as u8);
        assert!(!broken(&half, [&day, &white]));
        assert!(!broken(&night, [&night, &day]));
        // Something bright flies by, and is in neither of the two at that place.
        let ball = |at: u32| {
            picture(&move |x: u32, y: u32| {
                let near = x.abs_diff(at) < 30 && y.abs_diff(90) < 30;
                if near {
                    250
                } else {
                    (90 + x / 4 + y / 4) as u8
                }
            })
        };
        assert!(!broken(&ball(160), [&ball(60), &ball(260)]));
        assert!(!broken(&ball(160), [&day, &day]));
    }

    #[test]
    fn the_reason_is_not_the_name_of_the_card() {
        let card = "[0 a graphics card]  fp16=1\n";
        let log = format!("{card}vkAllocateMemory failed\n\n{card}");
        assert_eq!(reason(&log), "vkAllocateMemory failed");
        assert_eq!(reason(card), "it crashed");
    }

    const WIDTH: usize = 600;

    /// Soft waves that are so far on their way to the right
    fn waves(part: f64) -> Soft {
        let light = |at: usize| {
            let (x, y) = ((at % WIDTH) as f32 - 2.0 * part as f32, (at / WIDTH) as f32);
            (128.0 + 50.0 * (x / 5.0).sin() + 50.0 * (y / 6.0).sin()) as u8
        };
        Soft::new(&(0..WIDTH * 300).map(light).collect::<Vec<_>>(), WIDTH, 1.2)
    }

    #[test]
    fn a_curve_is_taken_back() {
        // Rests at the real pictures and hurries in between, like RIFE does
        let draws = |asked: f64| asked - 0.12 * (asked * std::f64::consts::TAU).sin() / 2.0;
        let drawn = std::array::from_fn(|at| waves(draws(at as f64 / 8.0)));
        let curve = Curve::of(&drawn).unwrap();
        for part in [0.05, 0.125, 0.3, 0.5, 0.64, 0.9] {
            let got = draws(curve.ask(part));
            assert!((got - part).abs() < 0.02, "{part}: {got}");
        }
        assert_eq!((curve.ask(0.0), curve.ask(1.0)), (0.0, 1.0));
        // Nothing moves, so there is nothing to measure.
        assert_eq!(Curve::of(&std::array::from_fn(|_| waves(0.0))), None);
    }

    #[test]
    fn a_curve_is_the_same_on_both_halves() {
        // All of them rest at the real pictures, and one is early everywhere, one a bit and one a lot.
        let draws = |asked: f64| asked - 0.1 * (asked * std::f64::consts::TAU).sin();
        let curve = |early: f64| {
            let at = |at: usize| (draws(at as f64 / 8.0) + early).clamp(0.0, 1.0);
            Curve(std::array::from_fn(at))
        };
        let middle = Curve::middle(&[curve(0.0), curve(0.05), curve(0.3)]);
        assert!(middle.0.is_sorted(), "{middle:?}");
        for asked in [0.25, 0.375, 0.5, 0.625, 0.75] {
            let found = middle.ask(draws(asked));
            assert!((found - asked).abs() < 0.001, "{asked}: {found}");
        }
        // Without any it stays as it is.
        assert!((Curve::middle(&[]).ask(0.3) - 0.3).abs() < 0.001);
    }
}
