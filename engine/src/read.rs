// SPDX-License-Identifier: GPL-3.0-only

//! Reads a video by what moves in it: which of its pictures are really different, when each of them was filmed, and whether
//! it goes on at its start.

use std::{ops::Range, path::Path};

use anyhow::{Context, Result, bail, ensure};
use gst::ClockTime;

use crate::player::Video;

/// It looks at pictures of this size, in blocks.
pub const SMALL: (usize, usize) = (960, 540);
pub const BLOCK: usize = 30;
pub const SOFT: f32 = 1.2;
/// How far a picture moved is what so many of its blocks did, those that moved most.
const MOST: usize = 60;

/// What is different in a picture of a video than in the one before it
#[derive(Clone, Default)]
pub struct Step {
    /// When it comes in the file
    pub place: ClockTime,
    /// How far every block moved, in pixels of a small picture
    pub moved: Vec<[f32; 2]>,
    /// How far the ones moved that moved most
    pub far: f32,
    /// How much brighter or darker the block got that changed most, and the whole picture on average
    pub change: f32,
    pub all: f32,
    /// The same with the noise of compressing in it
    pub raw: f32,
    pub sharp: f32,
    /// How bright every block is
    pub light: Vec<f32>,
}

/// The video as `look` wants it
pub fn open(file: &Path) -> Result<Video> {
    let small = format!("format=GRAY8, width={}, height={}", SMALL.0, SMALL.1);
    Video::open(file, &small)
}

/// Compares every picture of a video with the one before it, and the first one with the last one. Only one of `every` so many
/// counts. `seen` is asked at every one whether to go on.
pub fn look(
    video: &Video,
    every: usize,
    seen: &mut dyn FnMut(usize) -> Result<()>,
) -> Result<Vec<Step>> {
    let mut steps = Vec::new();
    let (mut first, mut before): (Option<Picture>, Option<Picture>) = (None, None);
    let mut at = 0;
    while let Some((place, sample)) = video.next()? {
        at += 1;
        if (at - 1) % every != 0 {
            continue;
        }
        let now = Picture::new(&sample)?;
        let mut step = before
            .as_ref()
            .map_or_else(Step::default, |before| now.after(before));
        step.place = place;
        steps.push(step);
        if let Some(old) = before.replace(now)
            && first.is_none()
        {
            first = Some(old);
        }
        seen(steps.len())?;
    }
    if let Some(last) = &before {
        let first = first.as_ref().unwrap_or(last);
        steps[0] = Step {
            place: steps[0].place,
            ..first.after(last)
        };
    }
    Ok(steps)
}

/// Whether a video goes on at its start without a jump. Only looks at both ends of it. One that does would only get blurry from
/// a loop fade.
pub fn loops(file: &Path) -> Result<bool> {
    let video = open(file)?;
    let near = near(video.rate().unwrap_or(60.0));
    let next = || -> Result<Option<Picture>> {
        let picture = video.next()?;
        picture.map(|(_, sample)| Picture::new(&sample)).transpose()
    };
    let mut start = Vec::new();
    while start.len() <= near
        && let Some(picture) = next()?
    {
        start.push(picture);
    }
    let near_end = video.length.saturating_sub(ClockTime::from_mseconds(500));
    video.go_to(gst::SeekFlags::ACCURATE, near_end)?;
    let mut end = Vec::new();
    while let Some(picture) = next()? {
        end.push(picture);
    }
    let end = &end[end.len().saturating_sub(near + 1)..];
    let (Some(first), Some(last)) = (start.first(), end.last()) else {
        bail!("There is no picture in it");
    };
    let steps = start.windows(2).chain(end.windows(2));
    let steps = steps.map(|two| two[1].after(&two[0]));
    let steps: Vec<Step> = [first.after(last)].into_iter().chain(steps).collect();
    Ok(goes_on(&steps, 0..1, near))
}

/// A picture as they are compared
struct Picture {
    gray: Vec<u8>,
    soft: Soft,
}

impl Picture {
    fn new(sample: &gst::Sample) -> Result<Self> {
        let gray = sample.buffer().context("A picture is empty")?;
        let gray = gray.map_readable()?.to_vec();
        ensure!(
            gray.len() == SMALL.0 * SMALL.1,
            "A picture has another size"
        );
        Ok(Self {
            soft: Soft::new(&gray, SMALL.0, SOFT),
            gray,
        })
    }

    fn after(&self, before: &Self) -> Step {
        let (width, height) = SMALL;
        let across = width / BLOCK;
        // How bright every block is, and how much of that is new. Blurred pictures have no noise of compressing.
        let mut blocks = vec![[0.0_f32; 2]; across * (height / BLOCK)];
        let (light, old) = (&self.soft.light, &before.soft.light);
        for (y, (now, old)) in light.chunks(width).zip(old.chunks(width)).enumerate() {
            let parts = now.chunks(BLOCK).zip(old.chunks(BLOCK));
            for (block, (now, old)) in blocks[y / BLOCK * across..].iter_mut().zip(parts) {
                block[0] += now.iter().sum::<f32>();
                block[1] += now.iter().zip(old).map(|(a, b)| (a - b).abs()).sum::<f32>();
            }
        }
        let size = (BLOCK * BLOCK) as f32;
        let changes = blocks.iter().map(|block| block[1] / size);

        let pixels = self.gray.iter().zip(&before.gray);
        let raw = pixels.map(|(a, b)| u32::from(a.abs_diff(*b))).sum::<u32>();
        let mut edges = 0;
        for y in (1..height - 1).step_by(2) {
            let row = |y: usize| &self.gray[y * width..][..width];
            let (up, here, down) = (row(y - 1), row(y), row(y + 1));
            let edge = |x: usize| {
                let light = |row: &[u8], x: usize| i32::from(row[x]);
                let near = light(here, x - 1) + light(here, x + 1) + light(up, x) + light(down, x);
                (4 * light(here, x) - near).unsigned_abs()
            };
            edges += (1..width - 1).map(edge).sum::<u32>();
        }

        let moved = moved(&before.soft, &self.soft, BLOCK);
        let mut far: Vec<f32> = moved.iter().map(|[x, y]| x.hypot(*y)).collect();
        far.sort_by(|one, two| two.total_cmp(one));
        Step {
            place: ClockTime::ZERO,
            far: far[..MOST].iter().sum::<f32>() / MOST as f32,
            moved,
            change: changes.clone().fold(0.0, f32::max),
            all: changes.sum::<f32>() / blocks.len() as f32,
            raw: raw as f32 / (width * height) as f32,
            sharp: edges as f32 / (width * height / 2) as f32,
            light: blocks.iter().map(|block| block[0] / size).collect(),
        }
    }
}

/// The pictures of a video that are really different. Many with 60 pictures a second have only 24 of them, and show each of
/// them two or three times.
#[derive(Clone, Debug, Default)]
pub struct Film {
    /// Their numbers in the file. One that stands still for longer is there twice.
    pub pictures: Vec<usize>,
    /// When each of them was filmed, in steps: usually one from each to the next
    pub times: Vec<f64>,
    /// So many steps there are in a second.
    pub rate: f64,
    /// At which step the first one comes again, if the video goes on there
    pub around: Option<f64>,
    /// After these of them comes something else, with nothing in between.
    pub cuts: Vec<usize>,
}

/// What it finds in a file, for trying it out
pub fn tell(file: &Path) -> Result<String> {
    let video = open(file)?;
    let steps = look(&video, 1, &mut |_| Ok(()))?;
    let (rate, length) = (video.rate(), video.length.seconds_f64());
    let film = film(&steps, rate, length);
    let mut gaps: Vec<f64> = film.times.windows(2).map(|two| two[1] - two[0]).collect();
    gaps.sort_by(f64::total_cmp);
    let gap = |part: usize| gaps.get(gaps.len() * part / 20).copied().unwrap_or(1.0);
    Ok(format!(
        "{} pictures in {length:.2} s, {} of them real: {:.2} a second, {:.2} to {:.2} steps apart\n{}, {} cuts",
        steps.len(),
        film.pictures.len(),
        film.rate,
        gap(1),
        gap(19),
        film.around
            .map_or("It does not loop".into(), |steps| format!(
                "It loops after {steps:.2} steps"
            )),
        film.cuts.len(),
    ))
}

/// How many pictures a second films have, and what people draw or render
const FILMS: [f64; 15] = [
    10.0, 12.0, 12.5, 15.0, 16.0, 18.0, 20.0, 24.0, 25.0, 30.0, 36.0, 48.0, 50.0, 60.0, 72.0,
];
/// So much of what is usual around it has to be new in a picture, or it is the one from before.
const NEW: f32 = 0.3;
/// Less than that is no movement (in pixels), and no change of brightness.
const SLOW: f32 = 0.02;
const FAINT: f32 = 1.0;
/// If more than this does not fit into any rhythm in most half seconds, there is none.
const MISFITS: f32 = 0.05;
/// One that stays for so many steps stands still. Shorter ones only mean that some are missing.
const STAYS: f64 = 2.5;

/// Finds the film in a video. `rate` is how many pictures a second the file says it has, and `length` is in seconds.
pub fn film(steps: &[Step], rate: Option<f64>, length: f64) -> Film {
    let file = rate.unwrap_or(steps.len() as f64 / length);
    let loops = steps.len() > 1 && goes_on(steps, 0..1, near(file));
    let cuts = cuts(steps, file);
    if cuts.is_empty() {
        return scene(steps, file, length, loops);
    }
    // What comes after a cut can be from another video, with another rhythm.
    let starts: Vec<usize> = [0].into_iter().chain(cuts).chain([steps.len()]).collect();
    let time = |at: usize| steps.get(at).map_or(length, |_| second(steps, at));
    let long = |part: &[usize]| time(part[1]) - time(part[0]);
    let scenes = (starts.windows(2)).map(|part| {
        (
            part,
            scene(&steps[part[0]..part[1]], file, long(part), false),
        )
    });
    let scenes: Vec<(&[usize], Film)> = scenes.collect();
    let longest = scenes
        .iter()
        .max_by(|one, two| long(one.0).total_cmp(&long(two.0)));
    let rate = longest.map_or(file, |(_, scene)| scene.rate);

    let mut film = Film {
        rate,
        ..Film::default()
    };
    let mut start = 0.0;
    for (part, scene) in &scenes {
        if part[0] > 0 {
            film.cuts.push(film.pictures.len() - 1);
        }
        let pictures = scene.pictures.iter().map(|picture| part[0] + picture);
        film.pictures.extend(pictures);
        // It is not longer than in the file, also if its rhythm takes a bit longer. The next one starts where it ends.
        let steps = scene.times.last().map_or(1.0, |last| last + 1.0);
        let step = (long(part) / steps).min(1.0 / scene.rate) * rate;
        let times = scene.times.iter().map(|at| start + at.max(0.0) * step);
        film.times.extend(times);
        start += steps * step;
    }
    film.around = loops.then_some(start);
    if loops && again(&news(steps, file)[0]) {
        film.pictures.pop();
        film.around = film.times.pop();
    }
    film
}

/// The film in one scene, and whether it `loops`
fn scene(steps: &[Step], file: f64, length: f64, loops: bool) -> Film {
    if steps.len() < 2 {
        return Film {
            pictures: (0..steps.len()).collect(),
            times: vec![0.0; steps.len()],
            rate: file,
            ..Film::default()
        };
    }
    let news = news(steps, file);
    let even = (0..steps.len()).all(|at| (second(steps, at) * file - at as f64).abs() < 0.5);
    // If nothing fits, some pictures can be mixed from two, and then only what is clearly new counts.
    let limits = [NEW, 0.5].into_iter().filter(|_| even);
    let found = limits.filter_map(|limit| rhythm(&news, file, limit)).next();
    let mut film = found.map_or_else(
        || as_they_come(steps, &news, length),
        |film| filmed(steps, film),
    );
    film.leave_out_repeats(steps, &news);
    if !loops {
        film.around = None;
    } else if again(&news[0]) && film.pictures.len() > 1 {
        // The last one is the first one again.
        film.pictures.pop();
        film.around = film.times.pop();
    }
    film.times = true_times(&film.ways(steps), &film.times, film.around);
    film
}

/// When a picture comes, in seconds after the first one
fn second(steps: &[Step], at: usize) -> f64 {
    (steps[at].place.saturating_sub(steps[0].place)).seconds_f64()
}

/// When each picture was really filmed, in steps like `times`: how far everything had moved by then tells where it lies between
/// its neighbours. Many videos were made of others with another rhythm, and then nothing moves evenly in them. The times stay
/// as they are if that does not get better.
fn true_times(ways: &[Vec<[f32; 2]>], times: &[f64], around: Option<f64>) -> Vec<f64> {
    /// So many blocks have to say something.
    const ENOUGH: usize = 20;
    /// Further than that no picture is moved, in steps. If the next one is closer, it is less, so none overtakes another.
    const MOST: f64 = 0.35;
    let all = times.len();
    if all < 4 {
        return times.to_vec();
    }
    let next = |at: usize| (at + 1) % all;
    let gaps = |times: &[f64]| -> Vec<f64> {
        let end = |at: usize| times.get(at + 1).copied();
        let end = |at: usize| end(at).unwrap_or(times[0] + around.unwrap_or_default());
        (0..ways.len()).map(|at| end(at) - times[at]).collect()
    };
    let old = gaps(times);

    // For every picture with one before and one after it: how much of the way between them lies before it, and how sure that is
    let middle_one = |at: usize| {
        let (one, two) = (&ways[at], ways.get(next(at))?);
        let parts = one.iter().zip(two).map(|(one, two)| {
            let whole = [one[0] + two[0], one[1] + two[1]];
            let far = whole[0].hypot(whole[1]);
            let part = (one[0] * whole[0] + one[1] * whole[1]) / (far * far);
            (far, part, same_way(*one, *two))
        });
        let mut parts: Vec<(f32, f32, f32)> = parts.collect();
        parts.sort_by(|one, two| two.0.total_cmp(&one.0));
        parts.truncate(parts.len() / 5);
        // What does not go on in the same way may only seem to move. A lot does where the quality of the video changes, as it
        // often does from its last picture to the first one.
        parts.retain(|(far, _, same)| *far > 4.0 * SLOW && *same > 0.8);
        let mut parts: Vec<f32> = parts.into_iter().map(|(_, part, _)| part).collect();
        parts.sort_by(f32::total_cmp);
        let part = |of: usize| f64::from(parts[(parts.len() - 1) * of / 4]);
        // Near to one of them, it is the first or the last one that moves.
        (parts.len() >= ENOUGH && (0.15..0.85).contains(&part(2)))
            .then(|| (part(2), (0.05 + part(3) - part(1)).powi(-2)))
    };
    let found: Vec<Option<(f64, f64)>> = (0..ways.len()).map(middle_one).collect();
    let surest = found.iter().flatten().map(|one| one.1).fold(0.0, f64::max);

    // All of that fits together best if the pictures are moved by so much (least squares, and no more than it takes).
    let mut moved = vec![0.0; all];
    for _ in 0..2000 {
        let mut slope: Vec<f64> = moved.iter().map(|moved| moved * 0.15 * 0.15).collect();
        for (before, found) in found.iter().enumerate() {
            let Some((part, sure)) = found else { continue };
            let (here, after) = (next(before), next(next(before)));
            let is = part * (old[before] + old[here]) - old[before];
            let off = moved[here] - (1.0 - part) * moved[before] - part * moved[after] - is;
            let off = off * (4.0 * sure / surest).min(1.0);
            slope[here] += off;
            slope[before] -= (1.0 - part) * off;
            slope[after] -= part * off;
        }
        for (moved, slope) in moved.iter_mut().zip(slope) {
            *moved -= slope / 4.1;
        }
    }
    let room = |gap: Option<&f64>| MOST * gap.map_or(1.0, |gap| gap.min(1.0));
    let new = moved.iter().enumerate().map(|(at, moved)| {
        let before = old.get((at + all - 1) % all);
        times[at] + moved.clamp(-room(before), room(old.get(at)))
    });
    let new: Vec<f64> = new.collect();

    // How much faster or slower everything gets from one step to the next. Most of them can be right from the beginning, so all of
    // them count, but none for more than twice as fast.
    let far = |way: &Vec<[f32; 2]>| {
        let mut far: Vec<f32> = way.iter().map(|[x, y]| x.hypot(*y)).collect();
        far.sort_by(|one, two| two.total_cmp(one));
        far.iter().take(100).sum::<f32>() / 100.0
    };
    let far: Vec<f32> = ways.iter().map(far).collect();
    let uneven = |gaps: &[f64]| {
        let speed = |at: usize| far[at] / gaps[at] as f32;
        let moves = (0..far.len() - 1).filter(|at| far[*at].min(far[at + 1]) > SLOW);
        let steps = moves.map(|at| (speed(at + 1) / speed(at)).log2().abs().min(1.0));
        steps.sum::<f32>()
    };
    if uneven(&gaps(&new)) < uneven(&old) * 0.95 {
        new
    } else {
        times.to_vec()
    }
}

/// Whether anything changes at all
pub fn moves(steps: &[Step]) -> bool {
    (steps.iter()).any(|step| step.far > 3.0 * SLOW || step.change > 3.0 * FAINT)
}

/// Which part of the pictures is the same as the one before it, where everything else moves
pub fn still(steps: &[Step], rate: f64) -> f64 {
    if steps.is_empty() {
        return 0.0;
    }
    let news = news(steps, rate);
    let again = news.iter().skip(1).filter(|new| again(new)).count();
    again as f64 / steps.len() as f64
}

/// In so many pictures before and after it, a step that one could see is compared.
pub fn near(rate: f64) -> usize {
    (rate / 5.0).max(8.0) as usize
}

/// Whether nobody sees the steps in `range`: they are hardly larger than the largest ones `near` them. The steps are a ring.
/// Brightness may change a bit more, because the first picture of a file is often saved better than the last one.
pub fn goes_on(steps: &[Step], range: Range<usize>, near: usize) -> bool {
    let all = steps.len();
    let near = near.min((all - range.len()) / 2);
    let (before, after) = (
        range.start + all - near..range.start + all,
        range.end..range.end + near,
    );
    let around = || {
        before
            .clone()
            .chain(after.clone())
            .map(|at| &steps[at % all])
    };
    let most = |what: fn(&Step) -> f32| around().map(what).fold(0.0, f32::max);
    let (far, step) = (most(|step| step.far), most(|step| step.all));
    (steps[range].iter())
        .all(|now| now.far <= (far * 1.25).max(SLOW * 3.0) && now.all <= (step * 1.8).max(0.5))
}

/// Where something else starts: nothing looks like it did in the picture before. Those around do, so it is no fast turn of the
/// camera, and what was there before does not come back soon, as it would after lightning.
fn cuts(steps: &[Step], rate: f64) -> Vec<usize> {
    /// So much more those around look like it.
    const MORE: f32 = 0.3;
    let near = |seconds: f64| (rate * seconds).ceil() as usize;
    let (near, soon) = (near(0.1), near(0.35));
    let like = |one: usize, other: usize| alike(&steps[one].light, &steps[other].light);
    let cut = |new: &usize| {
        let (old, new) = (new - 1, *new);
        let jump = like(old, new);
        let before = |far: usize| old.saturating_sub(far)..old;
        let after = |far: usize| new + 1..(new + 1 + far).min(steps.len());
        jump < 0.4
            && before(near).all(|at| like(at, old) > jump + MORE)
            && after(near).all(|at| like(new, at) > jump + MORE)
            && before(soon).all(|at| like(at, new) < jump + MORE)
            && after(soon).all(|at| like(old, at) < jump + MORE)
    };
    (1..steps.len()).filter(cut).collect()
}

/// How much the edges in two pictures are the same, whatever their brightness is: 1 is the same, 0 is something else.
fn alike(one: &[f32], other: &[f32]) -> f32 {
    const ACROSS: usize = SMALL.0 / BLOCK;
    let edges = |light: &[f32], at: usize| {
        let to = |other: Option<&f32>| other.map_or(0.0, |other| other - light[at]);
        let right = light
            .get(at + 1)
            .filter(|_| !(at + 1).is_multiple_of(ACROSS));
        [to(right), to(light.get(at + ACROSS))]
    };
    let (mut both, mut ones, mut others) = (0.0, 0.0, 0.0);
    for at in 0..one.len() {
        for (one, other) in edges(one, at).into_iter().zip(edges(other, at)) {
            both += one * other;
            ones += one * one;
            others += other * other;
        }
    }
    // One color everywhere, like black
    let flat = one.len() as f32 * 0.01;
    match (ones < flat, others < flat) {
        (true, true) => 1.0,
        (false, false) => both / (ones * others).sqrt(),
        _ => 0.0,
    }
}

/// How new every picture is, compared with what usually is new around it. Nothing where the video stands still.
fn news(steps: &[Step], rate: f64) -> Vec<Option<f32>> {
    let all = steps.len();
    let near = |at: usize, seconds: f64| {
        let far = (rate * seconds / 2.0).ceil() as usize;
        // The first one comes after the last one, and that may be a jump.
        at.saturating_sub(far).max(1)..(at + far + 1).min(all)
    };
    // In a fifth of a second something new comes at least once. What is usual is so for most of a second.
    let usual = |what: fn(&Step) -> f32| -> Vec<f32> {
        let most = |at| (steps[near(at, 0.2)].iter().map(what)).fold(0.0, f32::max);
        let most: Vec<f32> = (0..all).map(most).collect();
        // Many things swing, and then it is less where they turn.
        let usual = |at: usize| {
            let usual = middle(&most[near(at, 1.0)]);
            most[at].clamp(usual / 3.0, usual)
        };
        let mut usual: Vec<f32> = (0..all).map(usual).collect();
        usual[0] = usual[0].min(usual[all - 1]);
        usual
    };
    let (far, change) = (usual(|step| step.far), usual(|step| step.change));
    let new = |at: usize| {
        let step = &steps[at];
        if far[at] > SLOW {
            Some(step.far / far[at])
        } else if change[at] > FAINT {
            Some(step.change / change[at])
        } else {
            // Something moves for a moment.
            (step.far > 3.0 * SLOW || step.change > 3.0 * FAINT).then_some(1.0)
        }
    };
    let mut news: Vec<Option<f32>> = (0..all).map(new).collect();
    // When the same picture comes for longer, that was meant to be.
    let pause = (rate / 4.0) as usize;
    for run in news.chunk_by_mut(|one, two| !fresh(one) && !fresh(two)) {
        if run.len() > pause && !fresh(&run[0]) {
            run.fill(None);
        }
    }
    news
}

fn fresh(new: &Option<f32>) -> bool {
    new.is_some_and(|new| new > NEW)
}

fn again(new: &Option<f32>) -> bool {
    new.is_some_and(|new| new <= NEW)
}

fn middle(all: &[f32]) -> f32 {
    let mut all = all.to_vec();
    all.sort_by(f32::total_cmp);
    all.get(all.len() / 2).copied().unwrap_or_default()
}

/// The pictures of a film that are evenly spread over the time of the video, if there is one. They are those where more than
/// `limit` is new.
fn rhythm(news: &[Option<f32>], file: f64, limit: f32) -> Option<Film> {
    // Films in America run a thousandth slower.
    let american = file * 1.001;
    let slower = if (american - american.round()).abs() < 0.005 {
        1.001
    } else {
        1.0
    };
    let films = FILMS.map(|film| film / slower).into_iter();
    let films = films.filter(|film| *film < file - 0.01).chain([file]);
    let moves = news.iter().any(fresh);
    let films = films.skip_while(|film| !moves && *film < file);

    // Where much is new, a picture starts. Where there is noise too, it starts where most is new.
    let signal = |new: &Option<f32>| match new {
        None => 0.0,
        Some(new) if *new > limit => (1.0 + new.min(1.0)) / 2.0,
        Some(_) => -0.3,
    };
    let signal: Vec<f32> = news.iter().map(signal).collect();
    let mut best: Option<(f32, Film)> = None;
    for rate in films {
        let every = file / rate;
        // The video may start in the middle of a step.
        for part in -3..=3 {
            let from = f64::from(part) * every / 4.0;
            let Some(starts) = starts(&signal, every, from) else {
                continue;
            };
            let next = starts.iter().skip(1).copied().chain([news.len()]);
            let (mut good, mut misfits) = (0.0, vec![0.0; news.len()]);
            for (start, next) in starts.iter().zip(next.clone()) {
                let new = news[*start..next].iter().flatten();
                let new = new.filter(|new| **new > limit).map(|new| new.min(1.0));
                let (most, all) =
                    new.fold((0.0, 0.0), |(most, all), new| (new.max(most), all + new));
                // The first one is a picture too if it only goes on from the last one.
                let first = *start == 0;
                let nothing = most == 0.0 && news[*start].is_some() && !first;
                misfits[*start] = if nothing { 1.0 } else { all - most };
                good += if first { 1.0 } else { most } - misfits[*start] / 2.0;
            }
            let exact = |at: usize| at as f64 * every + from;
            let off = |(at, start): (usize, &usize)| (*start as f64 - exact(at)).abs() / every;
            let off: f64 = starts.iter().enumerate().skip(1).map(off).sum();
            good -= 4.0 * (off / starts.len() as f64) as f32;
            // Noise or something mixed can hide it for a while.
            let misfits = misfits.chunks((file / 2.0).ceil() as usize);
            let misfits = misfits.map(|half| half.iter().sum::<f32>() / half.len() as f32);
            let misfits = middle(&misfits.collect::<Vec<_>>()) * every as f32;
            if misfits <= MISFITS && best.as_ref().is_none_or(|(best, _)| good > best + 0.05) {
                // The last time that a picture is repeated, it had the most time to get good. But it can already be mixed with
                // the next one.
                let shown = |(start, next): (&usize, usize)| {
                    let same = |at: &usize| news[*at].is_none_or(|new| new < NEW / 2.0);
                    (start + 1..next).rev().find(same).unwrap_or(next - 1)
                };
                let film = Film {
                    times: (0..starts.len()).map(|step| step as f64).collect(),
                    pictures: starts.iter().zip(next).map(shown).collect(),
                    rate,
                    around: Some(starts.len() as f64),
                    cuts: Vec::new(),
                };
                best = Some((good, film));
            }
        }
    }
    best.map(|(_, film)| film)
}

/// Where new pictures start, if there is one in `every` so many and the first one starts at `from`: the way that leaves out
/// the least.
fn starts(signal: &[f32], every: f64, from: f64) -> Option<Vec<usize>> {
    /// So far from its exact place a picture may start.
    const FAR: usize = 3;
    let exact = |picture: usize| picture as f64 * every + from;
    // Whatever the first one is, there is no less than what fits into the time.
    let count = ((signal.len() as f64 - from.min(0.0)) / every).round() as usize;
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
            let new = signal.get(at).copied().unwrap_or_default();
            from.map_or((f32::NEG_INFINITY, 0), |(good, start)| {
                (good + new - (off - 1.0).max(0.0) * 0.15, start)
            })
        };
        let last = exact(picture).round() as usize + FAR;
        ways.push((first(picture)..=last).map(way).collect());
    }
    // After the last one comes the end.
    let mut at = signal.len();
    let (good, _) = *ways[count].get(at.checked_sub(first(count))?)?;
    if count == 0 || !good.is_finite() {
        return None;
    }
    let mut starts = Vec::new();
    for picture in (1..=count).rev() {
        at = ways[picture][at - first(picture)].1;
        starts.push(at);
    }
    starts.reverse();
    Some(starts)
}

/// Every picture that is new, at the time that it has in the file
fn as_they_come(steps: &[Step], news: &[Option<f32>], length: f64) -> Film {
    let starts = (0..steps.len()).filter(|at| *at == 0 || fresh(&news[*at]));
    let starts: Vec<usize> = starts.collect();
    let time = |start: usize| second(steps, start);
    let end = |next: Option<&usize>| next.map_or(length, |next| time(*next));
    let long = |(at, start): (usize, &usize)| (end(starts.get(at + 1)) - time(*start)) as f32;
    let long: Vec<f32> = starts.iter().enumerate().map(long).collect();
    let usual = f64::from(middle(&long)).max(0.001);
    let mut film = Film {
        rate: 1.0 / usual,
        around: Some(length / usual),
        ..Film::default()
    };
    for (at, start) in starts.iter().enumerate() {
        let next = starts.get(at + 1);
        film.pictures
            .push(next.map_or(steps.len(), |next| *next) - 1);
        film.times.push(time(*start) / usual);
        if f64::from(long[at]) > STAYS * usual {
            film.pictures.push(film.pictures[film.pictures.len() - 1]);
            film.times.push(end(next) / usual - 1.0);
        }
    }
    film
}

/// Without the ones that another program already put in between. Our AI makes better ones from the rest.
fn filmed(steps: &[Step], film: Film) -> Film {
    let real = &film.pictures;
    if real.len() < 20 {
        return film;
    }
    let way = |two: &[usize]| (steps[two[0] + 1..=two[1]].iter().map(|step| step.raw)).sum();
    let ways: Vec<f32> = real.windows(2).map(way).collect();
    // They are softer than those next to them, and so every second one is. The movement around them is even.
    let sharp = |at: usize| steps[real[at]].sharp;
    let soft = |at: usize| sharp(at) * 2.0 < sharp(at - 1) + sharp(at + 1);
    let (made_up, others): (Vec<usize>, Vec<usize>) = (1..real.len() - 1).partition(|at| soft(*at));
    let uneven = |some: &[usize]| {
        let uneven = some.iter().map(|at| (ways[at - 1] - ways[*at]).abs());
        middle(&uneven.collect::<Vec<_>>())
    };
    let turns = (2..real.len() - 1).filter(|at| soft(*at) != soft(at - 1));
    if turns.count() * 10 < (real.len() - 3) * 9 || uneven(&made_up) * 2.0 >= uneven(&others) {
        return film;
    }
    let first = usize::from(!soft(1));
    let (mut found, mut at) = (Vec::new(), first);
    while at < real.len() {
        found.push(at);
        at += 2;
        // Where something was shown again, it can go on with the other ones.
        if at + 1 < real.len() && soft(at) && (at + 2 == real.len() || !soft(at + 1)) {
            at += 1;
        }
    }
    Film {
        pictures: found.iter().map(|at| real[*at]).collect(),
        times: found.iter().map(|at| (at - first) as f64 / 2.0).collect(),
        around: Some((real.len() - first).div_ceil(2) as f64),
        rate: film.rate / 2.0,
        ..film
    }
}

impl Film {
    /// How far everything moves from each picture to the next one, also from the last one to the first one if it goes around
    fn ways(&self, steps: &[Step]) -> Vec<Vec<[f32; 2]>> {
        let all = self.pictures.len() - usize::from(self.around.is_none());
        let next = |at: usize| self.pictures.get(at + 1).copied();
        let next = |at: usize| next(at).unwrap_or(steps.len() + self.pictures[0]);
        (0..all)
            .map(|at| way(steps, self.pictures[at], next(at)))
            .collect()
    }

    /// Some are only shown again, for a moment. If a program was too slow to film or to save, everything is further on
    /// afterwards, and it goes on evenly without them. If it only waited, their time goes too. At the end they would be a stop.
    fn leave_out_repeats(&mut self, steps: &[Step], news: &[Option<f32>]) {
        let again = |film: &Self, at: usize| {
            let new = &news[film.pictures[at - 1] + 1..=film.pictures[at]];
            !new.iter().any(fresh) && new.iter().any(again)
        };
        let mut at = 1;
        while let Some(first) = (at..self.pictures.len()).find(|at| again(self, *at)) {
            at = first;
            let next = (at..self.pictures.len()).find(|at| !again(self, *at));
            let waited = next.and_then(|next| self.waited(steps, at, next));
            let next = next.unwrap_or(self.pictures.len());
            if let Some((time, waited)) = waited {
                self.times[at - 1] = time;
                let later = self.times[next..].iter_mut().chain(&mut self.around);
                later.for_each(|time| *time -= waited);
            } else if next == self.pictures.len() {
                self.around = Some(self.times[at]);
            } else if next - at > 1 {
                at = next; // That can be meant.
                continue;
            }
            // The last time that it is shown, it had the most time to get good.
            self.pictures.drain(at - 1..next - 1);
            self.times.drain(at..next);
        }
    }

    /// When the picture before `at` was filmed, which is shown again until `next` comes, and how many steps of that time
    /// everything only waited. Nothing if it does not go on in the same way, because then it can have stopped on its own.
    fn waited(&self, steps: &[Step], at: usize, next: usize) -> Option<(f64, f64)> {
        let (real, times) = (&self.pictures, &self.times);
        let far = |from: usize, to: usize| -> f32 {
            (steps[real[from] + 1..=real[to]].iter().map(|step| step.far)).sum()
        };
        // Before the first one there is nothing.
        let start = at.saturating_sub(2);
        let [one, two, three] = if at > 1 {
            [start, at - 1, next]
        } else {
            [start, next, next + 1]
        };
        let (before, after) = (
            way(steps, real[one], real[two]),
            way(steps, real[two], *real.get(three)?),
        );
        let same = before.iter().zip(&after).map(|(one, two)| {
            let far = one[0].hypot(one[1]) + two[0].hypot(two[1]);
            (far, same_way(*one, *two))
        });
        let mut same: Vec<(f32, f32)> = same.collect();
        same.sort_by(|one, two| two.0.total_cmp(&one.0));
        let same: Vec<f32> = same.iter().take(MOST).map(|block| block.1).collect();

        let (from, to) = (start.saturating_sub(2), (next + 2).min(real.len() - 1));
        let time = times[start] - times[from] + times[to] - times[next];
        let usual = (far(from, start) + far(next, to)) / time as f32;
        if middle(&same) < 0.9 || usual.is_nan() || usual < SLOW {
            return None;
        }
        let long = times[next] - times[start];
        // Everything after it stays in the rhythm.
        let least = if (times[next] - times[at]).fract() == 0.0 {
            1.0
        } else {
            0.5
        };
        let waited = (long - f64::from(far(start, next) / usual)) / least;
        let waited = (waited.round() * least).clamp(0.0, (long - 1.0).max(0.0));
        let part = f64::from(far(start, at - 1) / far(start, next));
        Some((times[start] + (long - waited) * part, waited))
    }
}

/// 1 if two movements go the same way, 0 if the one goes across the other, and -1 if it goes back
fn same_way(one: [f32; 2], two: [f32; 2]) -> f32 {
    let far = one[0].hypot(one[1]) * two[0].hypot(two[1]);
    (one[0] * two[0] + one[1] * two[1]) / far.max(f32::MIN_POSITIVE)
}

/// How far everything moves from a picture of the video to a later one. They are a ring.
fn way(steps: &[Step], from: usize, to: usize) -> Vec<[f32; 2]> {
    let mut way = vec![[0.0; 2]; steps[0].moved.len()];
    for step in from + 1..=to {
        for (sum, moved) in way.iter_mut().zip(&steps[step % steps.len()].moved) {
            sum[0] += moved[0];
            sum[1] += moved[1];
        }
    }
    way
}

/// A gray picture, a bit blurred. That takes the noise of compressing away, and small movements can be measured.
pub struct Soft {
    light: Vec<f32>,
    width: usize,
}

impl Soft {
    /// `soft` is how far it is blurred, in pixels.
    pub fn new(gray: &[u8], width: usize, soft: f32) -> Self {
        let far = (soft * 3.0).ceil() as usize;
        let parts: Vec<f32> = (0..=far)
            .map(|off| (-((off * off) as f32) / (2.0 * soft * soft)).exp())
            .collect();
        let all = 2.0 * parts.iter().sum::<f32>() - parts[0];
        let height = gray.len() / width;
        let mut light = vec![0.0; width * height];
        // First up and down, then from left to right. Beyond the edge it goes on like the edge.
        let mut line = vec![0.0; width + 2 * far];
        for (y, to) in light.chunks_exact_mut(width).enumerate() {
            let middle = &mut line[far..far + width];
            middle.fill(0.0);
            for (off, part) in parts.iter().enumerate() {
                let row = |y: usize| &gray[y * width..][..width];
                let (up, down) = (row(y.saturating_sub(off)), row((y + off).min(height - 1)));
                let part = if off == 0 { part / 2.0 } else { *part } / all;
                for ((sum, up), down) in middle.iter_mut().zip(up).zip(down) {
                    *sum += part * (f32::from(*up) + f32::from(*down));
                }
            }
            let (left, right) = (line[far], line[far + width - 1]);
            line[..far].fill(left);
            line[far + width..].fill(right);
            for (off, part) in parts.iter().enumerate() {
                let part = if off == 0 { part / 2.0 } else { *part } / all;
                let (left, right) = (&line[far - off..][..width], &line[far + off..][..width]);
                for ((sum, left), right) in to.iter_mut().zip(left).zip(right) {
                    *sum += part * (left + right);
                }
            }
        }
        Self { light, width }
    }
}

/// How far every block of a picture moved to get to the `other` one, in pixels to the right and down. Nothing where there is
/// no pattern that could tell. It is the movement that explains best what changed (least squares).
pub fn moved(one: &Soft, other: &Soft, block: usize) -> Vec<[f32; 2]> {
    /// So steep the pattern has to be at least, in both directions.
    const STEEP: f32 = 2.0;
    let width = one.width;
    let (across, down) = (width / block, one.light.len() / width / block);
    let mut all = Vec::with_capacity(across * down);
    for top in 0..down {
        // What it takes, added up for every column
        let mut sums = [(); 5].map(|()| vec![0.0_f32; width]);
        let [xx, xy, yy, xt, yt] = &mut sums;
        for y in (top * block).max(1)..((top + 1) * block).min(one.light.len() / width - 1) {
            let (a, b) = (
                &one.light[(y - 1) * width..],
                &other.light[(y - 1) * width..],
            );
            let (a, b) = (&a[..3 * width], &b[..3 * width]);
            for x in 1..width - 1 {
                let both = |at: usize| a[at] + b[at];
                let right = (both(width + x + 1) - both(width + x - 1)) / 4.0;
                let under = (both(2 * width + x) - both(x)) / 4.0;
                let new = b[width + x] - a[width + x];
                xx[x] += right * right;
                xy[x] += right * under;
                yy[x] += under * under;
                xt[x] += right * new;
                yt[x] += under * new;
            }
        }
        for left in 0..across {
            let sum = |all: &[f32]| all[left * block..][..block].iter().sum::<f32>();
            let [xx, xy, yy, xt, yt] = [&*xx, &*xy, &*yy, &*xt, &*yt].map(|all| sum(all));
            let clear = xx * yy - xy * xy;
            all.push(if clear > ((block * block) as f32 * STEEP).powi(2) {
                [(xy * yt - yy * xt) / clear, (xy * xt - xx * yt) / clear]
            } else {
                [0.0; 2]
            });
        }
    }
    all
}

#[cfg(test)]
mod tests {
    use std::{fs::File, path::PathBuf, time::Duration};

    use image::{Delay, Frame, RgbaImage, codecs::gif::GifEncoder};

    use super::*;
    use crate::{artist::Folder, player};

    const WIDTH: usize = 120;

    /// A video of soft dots that go to the right, one step in each of these pictures and each shown so many milliseconds. After
    /// 10 steps they are where they were. Nothing in the file says how many pictures it has in a second.
    fn dots(name: &str, pictures: &[(u32, u64)]) -> (Folder, PathBuf) {
        let name = format!("kosmicengine-{name}-{}", std::process::id());
        let folder = Folder::new(std::env::temp_dir().join(name)).unwrap();
        let (gif, file) = (folder.0.join("dots.gif"), folder.0.join("dots.webm"));
        let mut frames = GifEncoder::new(File::create(&gif).unwrap());
        for (step, time) in pictures {
            let picture = RgbaImage::from_fn(320, 180, |x, y| {
                let wave = |at: u32| (at as f32 / 20.0 * std::f32::consts::TAU).sin();
                let light = (128.0 + 50.0 * wave(x + 20 - step % 10 * 2) + 50.0 * wave(y)) as u8;
                image::Rgba([light, light, light, 255])
            });
            let time = Delay::from_saturating_duration(Duration::from_millis(*time));
            let frame = Frame::from_parts(picture, 0, 0, time);
            frames.encode_frame(frame).unwrap();
        }
        drop(frames);
        player::film(&gif, &file).unwrap();
        (folder, file)
    }

    #[test]
    fn compares_every_picture_with_the_one_before_it() {
        // Every step is shown twice.
        let twice: Vec<_> = (0..20).map(|at| (at / 2, 20)).collect();
        let (_folder, file) = dots("look", &twice);
        let look = |every| {
            let mut last = 0;
            let steps = super::look(&open(&file).unwrap(), every, &mut |count| {
                last = count;
                Ok(())
            });
            (steps.unwrap(), last)
        };
        let (steps, last) = look(1);
        assert_eq!((steps.len(), last), (20, 20));
        for (at, step) in steps.iter().enumerate() {
            let new = at % 2 == 0; // also the first one, which comes after the last one
            assert_eq!(step.far > 1.0, new, "{at} {}", step.far);
            assert_eq!(step.change > 5.0, new, "{at} {}", step.change);
            assert_eq!(step.all > 5.0, new, "{at} {}", step.all);
            assert!(step.sharp > 0.0);
            assert_eq!(step.place.mseconds(), at as u64 * 20);
            assert_eq!((step.moved.len(), step.light.len()), (32 * 18, 32 * 18));
        }
        let (steps, _) = look(2);
        assert_eq!(steps.len(), 10);
        assert!(steps.iter().all(|step| step.far > 1.0));
    }

    #[test]
    fn knows_videos_that_loop_by_themselves() {
        let once = |steps: u32| (0..steps).map(|step| (step, 50)).collect::<Vec<_>>();
        let (_one, around) = dots("loops", &once(20));
        let (_other, jumps) = dots("jumps", &once(13));
        assert!(loops(&around).unwrap());
        assert!(!loops(&jumps).unwrap());
    }

    #[test]
    fn stops_when_it_should() {
        let (_folder, file) = dots("stop", &[(0, 20); 10]);
        let mut asked = 0;
        let steps = look(&open(&file).unwrap(), 1, &mut |_| {
            asked += 1;
            anyhow::ensure!(asked < 3, "enough");
            Ok(())
        });
        assert_eq!(steps.err().unwrap().to_string(), "enough");
        assert_eq!(asked, 3);
    }

    /// Soft waves in both directions, moved to the right and down. Nothing at all below them.
    fn waves(right: f32, down: f32) -> Vec<u8> {
        let one = |at: usize| {
            let (x, y) = ((at % WIDTH) as f32 - right, (at / WIDTH) as f32 - down);
            if at / WIDTH >= 60 {
                return 50;
            }
            (128.0 + 50.0 * (x / 5.0).sin() + 50.0 * (y / 6.0).sin()).round() as u8
        };
        (0..WIDTH * 90).map(one).collect()
    }

    #[test]
    fn movement_is_measured_in_parts_of_a_pixel() {
        let soft = |right, down| Soft::new(&waves(right, down), WIDTH, 1.2);
        for (right, down) in [(0.0, 0.0), (0.3, 0.0), (-0.3, 0.2), (1.5, -0.5)] {
            let found = moved(&soft(0.0, 0.0), &soft(right, down), 30);
            assert_eq!(found.len(), 4 * 3);
            // The waves end in the second row.
            for block in &found[..4] {
                let off = (block[0] - right).hypot(block[1] - down);
                // It takes every slope for a straight one, so large steps are a bit off.
                let least = 0.02 + 0.04 * right.hypot(down);
                assert!(off < least, "{block:?} is not {right} {down}");
            }
            assert_eq!(found[8..], [[0.0; 2]; 4]);
        }
    }

    #[test]
    fn a_blur_takes_noise_away_and_keeps_the_brightness() {
        let noise: Vec<u8> = (0..WIDTH * 90)
            .map(|at| if at * 7919 % 13 < 6 { 90 } else { 110 })
            .collect();
        let soft = Soft::new(&noise, WIDTH, 1.2);
        let mean = |all: &mut dyn Iterator<Item = f32>| all.sum::<f32>() / noise.len() as f32;
        let before = mean(&mut noise.iter().map(|light| f32::from(*light)));
        let after = mean(&mut soft.light.iter().copied());
        assert!((before - after).abs() < 0.5, "{before} {after}");
        let apart = mean(&mut soft.light.iter().map(|light| (light - after).abs()));
        assert!(apart < 5.0, "{apart}"); // before it is 10
    }

    /// A video that shows every picture of a film as often as `holds` says, in turns. The film never moves evenly.
    fn video(holds: &[usize], pictures: usize) -> (Vec<Step>, Vec<usize>) {
        let (mut video, mut last) = (Vec::new(), Vec::new());
        for (picture, hold) in holds.iter().cycle().take(pictures).enumerate() {
            let far = 0.2 + 0.1 * (picture as f32 * 0.7).sin();
            for again in 0..*hold {
                // A repeated picture is a bit different too, because the video is compressed.
                let far = if again == 0 { far } else { 0.02 };
                video.push(Step {
                    place: ClockTime::SECOND * video.len() as u64 / 60,
                    moved: vec![[0.0; 2]; 576],
                    far,
                    change: far * 50.0,
                    all: far * 5.0,
                    raw: far * 5.0,
                    sharp: 14.0,
                    light: vec![100.0; 576],
                });
            }
            last.push(video.len() - 1);
        }
        (video, last)
    }

    fn film(video: &[Step]) -> Film {
        super::film(video, Some(60.0), video.len() as f64 / 60.0)
    }

    fn assert_close(found: &[f64], expected: &[f64]) {
        let far = |(one, other): (&f64, &f64)| (one - other).abs() > 0.01;
        let off = found.iter().zip(expected).any(far);
        assert!(found.len() == expected.len() && !off, "{found:?}");
    }

    fn even(steps: usize) -> Vec<f64> {
        (0..steps).map(|step| step as f64).collect()
    }

    #[test]
    fn finds_the_film_in_a_video() {
        for (holds, rate) in [
            (&[1][..], 60.0),
            (&[2], 30.0),
            (&[2, 3], 24.0),
            (&[3, 2, 2, 3], 24.0),
            (&[3, 1, 1, 1, 1, 1, 1, 1], 48.0),
            (&[1, 1, 1, 1, 2], 50.0),
            (&[4], 15.0),
            (&[5], 12.0),
            (&[6], 10.0),
        ] {
            let (video, pictures) = video(holds, 120);
            let film = film(&video);
            assert_eq!(film.pictures, pictures, "{holds:?}");
            assert!((film.rate - rate).abs() < 0.01, "{holds:?} {}", film.rate);
            assert_eq!(film.times, even(120), "{holds:?}");
            assert_eq!(film.around, Some(120.0), "{holds:?}");
            assert_eq!(film.cuts, [0; 0]);
        }
    }

    #[test]
    fn a_video_can_start_in_the_middle_of_a_repeat() {
        let (video, pictures) = video(&[2, 3], 120);
        // Only the last time that the first picture is shown, and the third of the one after it
        for cut in [1, 2, 4] {
            let mut video = video[cut..].to_vec();
            (video[0].far, video[0].change) = (0.2, 10.0); // after the last one
            let film = film(&video);
            let left = pictures.iter().filter(|last| **last >= cut);
            let left: Vec<usize> = left.map(|last| last - cut).collect();
            assert_eq!(film.pictures, left, "{cut}");
        }
    }

    #[test]
    fn the_first_picture_stays_if_it_goes_on_from_the_last_one() {
        // The last step is shown once at the end and twice at the start.
        let (mut video, pictures) = video(&[2, 2, 3, 3], 192);
        video.rotate_left(1);
        for (at, step) in video.iter_mut().enumerate() {
            step.place = ClockTime::SECOND * at as u64 / 60;
        }
        let film = film(&video);
        assert_eq!(film.around, Some(192.0));
        // The one at the end is the same, so it is there only once.
        assert_eq!(film.pictures.len(), 192);
        assert_eq!(film.pictures[..4], [0, 2, 5, 8]);
        assert_eq!(pictures[..4], [1, 3, 6, 9]);
    }

    #[test]
    fn a_rhythm_can_slip() {
        let holds = [3, 2, 3, 1, 3, 2, 4, 2, 2, 3, 3, 2, 1, 3, 2, 3, 3, 2, 3, 3];
        let (video, pictures) = video(&holds, 200);
        let film = film(&video);
        assert_eq!(film.pictures, pictures);
        assert_eq!((film.rate, film.times), (24.0, even(200)));
    }

    /// Lets so much move in these pictures.
    fn move_by(video: &mut [Step], far: impl Fn(usize, f32) -> f32) {
        for (at, step) in video.iter_mut().enumerate() {
            step.far = far(at, step.far);
            step.change = step.far * 50.0;
        }
    }

    #[test]
    fn a_noisy_part_does_not_hide_the_rhythm() {
        let (mut video, _) = video(&[2], 240);
        // For two seconds the compressing changes half as much as what moves.
        move_by(&mut video, |at, far| match at % 2 {
            _ if at >= 120 => far,
            0 => 0.28,
            _ => 0.14,
        });
        let film = film(&video);
        assert_eq!(film.rate, 30.0);
        // Both times that a picture is shown are as good.
        let shown = film.pictures.iter().map(|last| last / 2);
        assert_eq!(shown.collect::<Vec<_>>(), (0..240).collect::<Vec<_>>());
    }

    #[test]
    fn what_swings_keeps_its_rhythm() {
        let (mut video, _) = video(&[2], 150);
        move_by(&mut video, |at, _| {
            let speed = (at as f32 / 25.0 + 1.0).sin().abs() + 0.05;
            speed * if at % 2 == 0 { 0.3 } else { 0.02 }
        });
        let film = film(&video);
        assert_eq!((film.rate, film.around), (30.0, Some(150.0)));
        // Where it turns nobody can tell.
        let real = film.pictures.iter().filter(|last| **last % 2 == 1);
        assert!(real.count() > 140, "{:?}", film.pictures);
    }

    #[test]
    fn what_is_mixed_from_two_pictures_is_none() {
        let (mut video, _) = video(&[4], 120);
        // Some steps have a picture that is mixed from two: after the new one came, or before it.
        let late = |step: usize| step * step % 7 < 2 && step < 30;
        let mixed = |step: usize| step * step % 11 < 2 && !late(step);
        move_by(&mut video, |at, _| match (at / 4, at % 4) {
            (step, 0) if step > 0 && mixed(step - 1) => 0.2,
            (_, 0) => 0.3,
            (step, 1) if late(step) => 0.12,
            (step, 3) if mixed(step) => 0.1,
            _ => 0.01,
        });
        let film = film(&video);
        let pictures = (0..120).map(|step| step * 4 + if mixed(step) { 2 } else { 3 });
        assert_eq!(film.pictures, pictures.collect::<Vec<_>>());
        assert_eq!(film.rate, 15.0);
    }

    /// Films in America run a thousandth slower, and so do videos made of them.
    #[test]
    fn knows_american_films() {
        let (video, pictures) = video(&[2, 3], 120);
        let length = video.len() as f64 * 1.001 / 60.0;
        let film = super::film(&video, Some(60.0 / 1.001), length);
        assert_eq!(film.pictures, pictures);
        assert!((film.rate - 24.0 / 1.001).abs() < 0.001, "{}", film.rate);
    }

    #[test]
    fn a_film_that_stands_still_for_a_while_keeps_its_rhythm() {
        let (mut video, pictures) = video(&[2, 3], 120);
        for step in &mut video[100..160] {
            (step.far, step.change, step.all) = (0.005, 0.2, 0.0);
        }
        let film = film(&video);
        assert_eq!((film.rate, film.pictures.len()), (24.0, pictures.len()));
        assert_eq!(film.times, even(120));
    }

    #[test]
    fn a_picture_that_is_a_video_does_not_move() {
        let (mut steps, _) = video(&[1], 100);
        for step in &mut steps {
            (step.far, step.change) = (0.01, 0.5); // from the compression
        }
        assert!(!moves(&steps) && !moves(&[]));
        // A light that goes on once is enough.
        steps[50].change = 10.0;
        assert!(moves(&steps));
        assert!(moves(&video(&[2], 20).0));
    }

    #[test]
    fn what_stands_still_is_found_again() {
        // Every fifth picture is shown twice, and then it stands still for a second because it was meant to.
        let (mut steps, _) = video(&[1, 1, 1, 1, 2], 200);
        let part = still(&steps, 60.0);
        assert!((part - 1.0 / 6.0).abs() < 0.01, "{part}");
        for step in &mut steps[100..160] {
            (step.far, step.change) = (0.0, 0.2);
        }
        let part = still(&steps, 60.0);
        assert!((part - 0.75 / 6.0).abs() < 0.01, "{part}");
        assert_eq!(still(&video(&[1], 200).0, 60.0), 0.0);
        assert_eq!(still(&[], 60.0), 0.0);
    }

    #[test]
    fn slow_movement_is_no_repetition() {
        let (mut slow, _) = video(&[1], 200);
        for step in &mut slow {
            (step.far, step.change, step.all) = (0.03, 1.2, 0.1);
        }
        assert_eq!(film(&slow).pictures.len(), 200);
        for step in &mut slow {
            (step.far, step.change, step.all) = (0.0, 0.0, 0.0); // or nothing moves at all
        }
        let still = film(&slow);
        assert_eq!((still.pictures.len(), still.rate), (200, 60.0));
    }

    #[test]
    fn what_only_glows_is_read_by_brightness() {
        let (mut video, pictures) = video(&[2, 3], 120);
        for step in &mut video {
            step.far = 0.001;
        }
        let film = film(&video);
        assert_eq!((film.pictures, film.rate), (pictures, 24.0));
    }

    /// In lightning a few pictures in a row are quite different. Those around them still are no repeats.
    #[test]
    fn lightning_hides_no_movement() {
        let (mut video, _) = video(&[1], 200);
        for step in &mut video[100..108] {
            (step.far, step.change) = (9.0, 90.0);
        }
        assert_eq!(film(&video).pictures.len(), 200);
    }

    /// When a program was too slow to film or to save, it shows the last picture again and then goes on where it should be.
    #[test]
    fn what_was_missed_keeps_its_time() {
        for missed in 1..4 {
            let times = (0..200).map(|at| {
                if (100..100 + missed).contains(&at) {
                    99
                } else {
                    at
                }
            });
            let film = film(&filmed_at(&times.map(f64::from).collect::<Vec<_>>()));
            let pictures = (0..200).filter(|at| !(99..99 + missed).contains(at));
            let pictures: Vec<usize> = pictures.map(|at| at as usize).collect();
            assert_eq!(film.pictures, pictures, "{missed}");
            let times = (0..200).filter(|at| !(100..100 + missed).contains(at));
            assert_close(&film.times, &times.map(f64::from).collect::<Vec<_>>());
            assert_eq!((film.rate, film.around), (60.0, Some(200.0)));
        }
    }

    /// Or it only waits, and then goes on where it was. In the copy it goes on at once.
    #[test]
    fn a_short_stop_takes_no_time() {
        for waited in 1..5 {
            let times =
                (0..200 + waited).map(|at| if at < 100 { at } else { (at - waited).max(99) });
            let mut video = filmed_at(&times.map(f64::from).collect::<Vec<_>>());
            (video[0].moved, video[0].far) = (video[1].moved.clone(), video[1].far);
            let film = film(&video);
            let pictures = (0..200).map(|at| if at < 99 { at } else { at + waited } as usize);
            assert_eq!(film.pictures, pictures.collect::<Vec<_>>(), "{waited}");
            assert_close(&film.times, &even(200));
            assert_eq!((film.rate, film.around), (60.0, Some(200.0)));
        }
        // Right at the start nothing tells how fast it was before.
        let times = (0..120).map(|at: i32| f64::from((at - 1).max(0)));
        let film = film(&filmed_at(&times.collect::<Vec<_>>()));
        assert_eq!(film.pictures, (1..120).collect::<Vec<_>>());
        assert_close(&film.times, &even(119));
    }

    /// One that came too early stays for longer, and nothing is missing after it.
    #[test]
    fn a_picture_that_came_too_early_gets_its_time() {
        let times = (0..200).map(|at| if at == 100 { 101 } else { at });
        let film = film(&filmed_at(&times.map(f64::from).collect::<Vec<_>>()));
        let pictures = (0..200).filter(|at| *at != 100);
        assert_eq!(film.pictures, pictures.collect::<Vec<_>>());
        let times = (0..200).filter(|at| *at != 100).map(f64::from);
        assert_close(&film.times, &times.collect::<Vec<_>>());
    }

    /// Where something swings back, it is as far away before as after it.
    #[test]
    fn what_turns_around_keeps_its_time() {
        let times: Vec<f64> = (0..480)
            .map(|at| 40.0 * (std::f64::consts::TAU * (f64::from(at) + 15.5) / 240.0).cos())
            .collect();
        let mut video = filmed_at(&times);
        for step in &mut video {
            step.far = step.far.abs();
        }
        (video[0].moved, video[0].far) = (vec![[0.0; 2]; 576], 0.0);
        let film = film(&video);
        assert_eq!(film.rate, 60.0);
        for (picture, time) in film.pictures.iter().zip(&film.times) {
            assert!((*picture as f64 - time).abs() < 1.5, "{picture} at {time}");
        }
    }

    #[test]
    fn pictures_without_a_rhythm_keep_their_own_times() {
        // The last one of three stays for longer.
        let (video, _) = video(&[2, 2, 12], 90);
        let film = film(&video);
        assert_eq!(film.pictures[..8], [1, 3, 15, 15, 17, 19, 31, 31]);
        let times = [0.0, 1.0, 2.0, 7.0, 8.0, 9.0, 10.0, 15.0];
        assert_close(&film.times[..8], &times);
        assert_close(&[film.rate, film.around.unwrap()], &[30.0, 240.0]);
    }

    #[test]
    fn a_file_with_uneven_times_keeps_them() {
        // Like in a gif: a tenth of a second each, but every fifth one stays for a second.
        let (mut video, _) = video(&[1], 50);
        for (at, step) in video.iter_mut().enumerate() {
            step.place = ClockTime::from_mseconds((at * 100 + at / 5 * 900) as u64);
        }
        let film = super::film(&video, None, 14.0);
        assert_eq!(film.pictures[..8], [0, 1, 2, 3, 4, 4, 5, 6]);
        let times = [0.0, 1.0, 2.0, 3.0, 4.0, 13.0, 14.0, 15.0];
        assert_close(&film.times[..8], &times);
        assert_close(&[film.rate, film.around.unwrap()], &[10.0, 140.0]);
    }

    #[test]
    fn the_last_picture_can_be_the_first_one_again() {
        let (mut video, _) = video(&[2, 3], 193);
        assert_eq!(film(&video).around, Some(193.0));
        (video[0].far, video[0].change, video[0].all) = (0.01, 0.5, 0.1);
        let around = film(&video);
        assert_eq!((around.pictures.len(), around.around), (192, Some(192.0)));
        assert_eq!(around.pictures[0], 1);
        // Or it jumps.
        (video[0].far, video[0].change, video[0].all) = (1.0, 50.0, 5.0);
        let jumps = film(&video);
        assert_eq!((jumps.pictures.len(), jumps.around), (193, None));
    }

    /// How bright the blocks of a picture are that looks like no other one
    fn scene(seed: usize) -> Vec<f32> {
        let light = |at: usize| ((at * seed) % 97 + at % 32) as f32;
        (0..576).map(light).collect()
    }

    #[test]
    fn a_flash_is_no_cut_but_another_scene_is() {
        let (mut video, _) = video(&[1], 120);
        for (picture, step) in video.iter_mut().enumerate() {
            step.light = match picture {
                50..53 => scene(61).iter().map(|light| 255.0 - light / 2.0).collect(), // lightning from behind
                0..80 => scene(13),
                _ => scene(29),
            };
        }
        assert_eq!(film(&video).cuts, [79]);
    }

    /// Like two dark pictures: both are dark at the edges, and everything else is different.
    #[test]
    fn scenes_can_have_the_same_light() {
        let (mut video, _) = video(&[1], 120);
        for (picture, step) in video.iter_mut().enumerate() {
            let scene = scene(if picture < 80 { 13 } else { 29 });
            let light = |at: usize| scene[at] + 8.0 * (at % 32).min(31 - at % 32) as f32;
            step.light = (0..576).map(light).collect();
        }
        assert_eq!(film(&video).cuts, [79]);
    }

    /// When the camera turns fast, every picture is new, also if it is shown twice.
    #[test]
    fn a_fast_turn_is_no_cut() {
        let (mut video, _) = video(&[2], 60);
        for (picture, step) in video.iter_mut().enumerate() {
            step.light = scene(13 + picture / 2);
        }
        assert_eq!(film(&video).cuts, [0; 0]);
    }

    #[test]
    fn every_scene_has_its_own_rhythm() {
        let scenes = [(&[2, 3][..], 48, 13), (&[2], 45, 29)];
        let (mut joined, mut pictures) = (Vec::new(), Vec::new());
        for (holds, count, seed) in scenes {
            let (mut video, last) = video(holds, count);
            pictures.extend(last.iter().map(|last| last + joined.len()));
            for step in &mut video {
                step.light = scene(seed);
                step.place += ClockTime::SECOND * joined.len() as u64 / 60;
            }
            (video[0].far, video[0].change, video[0].all) = (20.0, 180.0, 60.0); // nothing like the one before
            joined.extend(video);
        }
        // 48 pictures at 24 a second, and then 45 at 30 a second
        let parts = film(&joined);
        assert_eq!(parts.pictures, pictures);
        let other = (parts.rate, parts.around, &parts.cuts[..]);
        assert_eq!(other, (24.0, None, &[47][..]));
        let times = (0..48).map(f64::from);
        let times = times.chain((0..45).map(|at| 48.0 + f64::from(at) * 0.8));
        let times: Vec<f64> = times.collect();
        assert_close(&parts.times, &times);

        // The next one starts as soon as the one before it is over, also if that waits for a moment.
        let mut waits = joined.clone();
        for (at, step) in waits.iter_mut().enumerate().skip(1) {
            let new = step.far > 0.05 && !(50..55).contains(&at);
            step.far = if new { 0.2 } else { 0.0 };
            step.moved = vec![[if new { 0.2 } else { 0.0 }, 0.0]; 576];
        }
        (waits[120].far, waits[120].change) = (20.0, 180.0);
        let waits = film(&waits);
        assert_eq!((waits.pictures.len(), &waits.cuts[..]), (91, &[45][..]));
        let times = (0..46).map(f64::from);
        let times = times.chain((0..45).map(|at| 46.0 + f64::from(at) * 0.8));
        assert_close(&waits.times, &times.collect::<Vec<_>>());

        // It can go on at its start, or its last picture is the first one again.
        (joined[0].far, joined[0].change, joined[0].all) = (0.2, 10.0, 1.0);
        let parts = film(&joined);
        assert_eq!((parts.pictures.len(), parts.around), (93, Some(84.0)));
        (joined[0].far, joined[0].change, joined[0].all) = (0.01, 0.5, 0.1);
        let parts = film(&joined);
        assert_eq!(parts.pictures.len(), 92);
        assert_close(&[parts.around.unwrap()], &[48.0 + 44.0 * 0.8]);
    }

    #[test]
    fn reads_short_clips() {
        for pictures in 0..4 {
            let (video, last) = video(&[1], pictures);
            let film = film(&video);
            assert_eq!(film.pictures, last);
            assert_eq!(film.times, even(pictures));
        }
    }

    /// What a program puts in the middle between two pictures is softer, and as far from the one as from the other.
    #[test]
    fn leaves_out_what_was_made_up_before() {
        let found = |soft: f32, uneven: f32| {
            let (mut video, _) = video(&[1], 120);
            for (at, step) in video.iter_mut().enumerate() {
                step.far = 0.2;
                step.raw = 1.0 + 0.3 * (at.div_ceil(2) % 3) as f32 + uneven * (at % 2) as f32;
                step.sharp = if at % 2 == 1 { 14.0 - soft } else { 14.0 };
            }
            let film = film(&video);
            (film.pictures, film.rate, film.times)
        };
        let all: Vec<usize> = (0..120).collect();
        let half: Vec<usize> = (0..120).step_by(2).collect();
        assert_eq!(found(0.4, 0.0), (half, 30.0, even(60)));
        assert_eq!(found(0.0, 0.0), (all.clone(), 60.0, even(120)));
        // Compressed videos can have a softer picture after every sharp one too, but those were filmed.
        assert_eq!(found(0.4, 0.5), (all, 60.0, even(120)));
    }

    /// Where the film waits for a moment, the real ones can go on at the other places.
    #[test]
    fn no_picture_overtakes_the_next_one() {
        // Two are close to each other, and the movement around them is uneven.
        let times = [0.0, 1.0, 1.13, 2.13, 3.13, 4.13, 5.13];
        let far = [0.67, 0.11, 1.40, 0.80, 0.66, 1.23];
        let ways = far.map(|far| vec![[far * 3.0, 0.0]; 576]);
        let new = true_times(&ways, &times, None);
        assert!(new != times, "nothing is moved");
        assert!(new.is_sorted_by(|one, next| one + 0.03 < *next), "{new:?}");
    }

    #[test]
    fn finds_the_real_ones_after_a_stop() {
        // What each picture shows, in steps of the film. Those in the middle between two are made up.
        let shown =
            (0..120).map(|at| f64::from(if at <= 80 { at } else { (at - 3).max(80) }) / 2.0);
        let shown: Vec<f64> = shown.collect();
        let mut video = filmed_at(&shown);
        for (at, step) in video.iter_mut().enumerate() {
            step.raw = step.far * (1.0 + 0.3 * (shown[at].ceil() % 3.0) as f32);
            step.sharp = if shown[at].fract() == 0.0 { 14.0 } else { 13.6 };
        }
        let film = film(&video);
        let real: Vec<f64> = film.pictures.iter().map(|at| shown[*at]).collect();
        assert_eq!(real, even(59));
        assert_eq!(film.rate, 30.0);
        assert_close(&film.times, &even(59));
    }

    /// A video of pictures that were filmed at these times. Everything in them moves evenly, but not all of it as fast.
    fn filmed_at(times: &[f64]) -> Vec<Step> {
        let (mut video, _) = video(&[1], times.len());
        for (at, step) in video.iter_mut().enumerate() {
            // Before the first one comes the last one.
            let before = match at {
                0 => times[times.len() - 1] - times.len() as f64,
                _ => times[at - 1],
            };
            let time = (times[at] - before) as f32;
            let moved = |block: usize| [0.2 + 0.002 * block as f32, 0.1].map(|speed| speed * time);
            step.moved = (0..576).map(moved).collect();
            step.far = 1.3 * time;
        }
        video
    }

    #[test]
    fn true_times_follow_the_movement() {
        // Every second one is a third of a step late, as in videos that had another rhythm before. Or only a few are.
        for every in [2, 12] {
            let late = |at: usize| at as f64 + if at % every == 1 { 0.33 } else { 0.0 };
            let film = film(&filmed_at(&(0..120).map(late).collect::<Vec<_>>()));
            assert_eq!(film.pictures.len(), 120);
            assert_eq!(film.around, Some(120.0));
            for (at, two) in film.times.windows(2).enumerate() {
                let gap = late(at + 1) - late(at);
                assert!((two[1] - two[0] - gap).abs() < 0.03, "{at}: {two:?}");
            }
        }
        // There is nothing to find in a video that has even times.
        let even = super::tests::film(&filmed_at(&even(120)));
        assert_eq!(even.times, super::tests::even(120));
    }

    /// The first picture of a file is often saved in another quality than the last one, and then a lot seems to move that hardly
    /// does.
    #[test]
    fn what_only_seems_to_move_tells_no_times() {
        let late = |at: usize| at as f64 + if at % 2 == 1 { 0.33 } else { 0.0 };
        let mut video = filmed_at(&(0..120).map(late).collect::<Vec<_>>());
        for step in &mut video {
            for (block, moved) in step.moved.iter_mut().enumerate() {
                *moved = moved.map(|far| far * if block < 40 { 3.0 } else { 0.3 });
            }
        }
        for moved in &mut video[0].moved[40..] {
            moved[1] += 0.4;
        }
        let film = film(&video);
        let gap = film.around.unwrap() + film.times[0] - film.times[119];
        assert!((gap - 0.67).abs() < 0.05, "{gap}");
    }

    /// What goes far tells something else here than what most of it does: sparks that go to and fro all the time.
    #[test]
    fn true_times_are_left_out_if_they_dont_help() {
        let mut video = filmed_at(&even(120));
        for (at, step) in video.iter_mut().enumerate() {
            let slow = if at % 2 == 1 { 0.8 } else { 0.4 };
            let back = if at % 2 == 1 { 1.0 } else { -0.98 };
            for (block, moved) in step.moved.iter_mut().enumerate() {
                *moved = match block {
                    0..120 => [slow, 0.0],
                    120..240 => [0.0, back],
                    _ => [0.0, 0.0],
                };
            }
        }
        assert_eq!(film(&video).times, even(120));
    }

    /// When something stops, the last picture of its movement is not late.
    #[test]
    fn a_stop_does_not_change_the_times() {
        let mut video = filmed_at(&even(120));
        for step in &mut video[60..90] {
            step.moved = vec![[0.0; 2]; 576];
            (step.far, step.change, step.all) = (0.001, 0.1, 0.01);
        }
        assert_eq!(film(&video).times, even(120));
    }
}
