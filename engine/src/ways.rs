// SPDX-License-Identifier: GPL-3.0-only

//! Finds the way from the end of a video to its start that is seen least. What is worth a try comes from small pictures.

use anyhow::Result;
use gst::ClockTime;

use crate::player::Video;

/// So many places to go over from the end to the start it tries, and no two of them so near to each other.
const PLACES: usize = 7;
const NEAR: usize = 5;
/// How long the ways are that it tries, compared to how far the end and the start are apart
const LENGTHS: [f32; 6] = [0.35, 0.5, 0.65, 0.8, 1.0, 1.2];
/// It compares pictures in blocks of so many pixels.
const BLOCK: usize = 10;
/// Less than that is no movement.
const NOISE: f32 = 0.05;
/// So much changes in a block from one picture to the next only because its numbers are rounded.
const ROUNDED: f32 = 0.35;

/// A small picture of a video, in three planes
pub struct Shot {
    pub place: ClockTime,
    pub planes: Vec<u8>,
}

impl Shot {
    pub fn light(&self) -> &[u8] {
        &self.planes[..self.planes.len() / 3]
    }
}

/// The last pictures of a video, from the very last one backwards, and its first ones: one of `every` so many, up to
/// `count`. `rate` is how many it has in a second.
pub fn ends(
    video: &Video,
    rate: f64,
    every: usize,
    count: usize,
) -> Result<(Vec<Shot>, Vec<Shot>)> {
    let next = || -> Result<Option<Shot>> {
        let Some((place, sample)) = video.next_at()? else {
            return Ok(None);
        };
        let picture = sample
            .buffer()
            .and_then(|buffer| buffer.map_readable().ok());
        let planes = picture.map(|picture| picture.to_vec()).unwrap_or_default();
        Ok(Some(Shot { place, planes }))
    };
    let mut start = Vec::new();
    let mut at = 0;
    while start.len() < count
        && let Some(shot) = next()?
    {
        if at % every == 0 {
            start.push(shot);
        }
        at += 1;
    }
    let long = ClockTime::from_seconds_f64((count * every) as f64 / rate);
    video.go_to(gst::SeekFlags::ACCURATE, video.length.saturating_sub(long))?;
    let mut end = Vec::new();
    while let Some(shot) = next()? {
        end.push(shot);
    }
    let end = end.into_iter().rev().step_by(every).take(count);
    Ok((end.collect(), start))
}

/// A way to try: how many pictures of the end and of the start are left out, and how many new ones come between them
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Choice {
    pub end: usize,
    pub start: usize,
    pub between: usize,
}

impl Choice {
    /// The ways that are hardly different from this one
    pub fn near(self, most: usize) -> Vec<Self> {
        let other = |end, start, between| {
            Some(Self {
                end: self.end.checked_add_signed(end)?,
                start: self.start.checked_add_signed(start)?,
                between: self.between.checked_add_signed(between)?,
            })
        };
        let both = [-1, 1].into_iter();
        let all = both.flat_map(|step| [other(step, 0, 0), other(0, step, 0), other(0, 0, step)]);
        all.flatten()
            .filter(|way| way.end + way.start <= most)
            .collect()
    }
}

/// The ways that are worth a try. `end` starts with the last picture. At most `most` pictures are left out, and a second
/// has so many as `second`.
pub fn choices(end: &[&[u8]], start: &[&[u8]], most: usize, second: usize) -> Vec<Choice> {
    let usual = usual([end, start], second);
    let apart = |at: usize, other: usize| apart(end[at], start[other]);
    let places = places(most, NEAR, PLACES, apart);
    let ways = places.into_iter().flat_map(|(end, start)| {
        let steps = later(&usual, apart(end, start)).unwrap_or(second);
        let mut lengths = LENGTHS.map(|part| (steps as f32 * part).round().max(1.0) as usize - 1);
        lengths.sort_unstable();
        let mut lengths = lengths.to_vec();
        lengths.dedup();
        lengths.into_iter().map(move |between| Choice {
            end,
            start,
            between,
        })
    });
    ways.collect()
}

/// How different two pictures are
fn apart(one: &[u8], other: &[u8]) -> f32 {
    let steps = one
        .iter()
        .zip(other)
        .map(|(a, b)| u64::from(a.abs_diff(*b)));
    steps.sum::<u64>() as f32 / one.len() as f32
}

/// How different the pictures of a video are from the ones 1, 2, 3 and so on after them. Never less than before.
fn usual(parts: [&[&[u8]]; 2], most: usize) -> Vec<f32> {
    let mut least = 0.0_f32;
    let far = |later: usize| {
        let pairs = (parts.iter()).flat_map(|film| film.iter().zip(film.iter().skip(later)));
        let all: Vec<f32> = pairs.step_by(3).map(|(one, two)| apart(one, two)).collect();
        if !all.is_empty() {
            least = least.max(mean(&all));
        }
        least
    };
    (1..=most).map(far).collect()
}

/// How many pictures later the video usually looks as different as that
fn later(usual: &[f32], apart: f32) -> Option<usize> {
    let off = |later: &usize| (usual[*later] - apart).abs();
    let all = 0..usual.len();
    let nearest = all.min_by(|one, other| off(one).total_cmp(&off(other)))?;
    (apart <= *usual.last()?).then_some(nearest + 1)
}

/// The places where `apart` is least: how much of the end and of the start is left out there. The first one leaves
/// out nothing, and no two of the others are next to each other.
fn places(
    most: usize,
    near: usize,
    count: usize,
    apart: impl Fn(usize, usize) -> f32,
) -> Vec<(usize, usize)> {
    let all = (0..=most).flat_map(|end| (0..=most - end).map(move |start| (end, start)));
    let mut all: Vec<_> = all
        .map(|(end, start)| (apart(end, start), (end, start)))
        .collect();
    all.sort_by(|one, two| one.0.total_cmp(&two.0));
    let mut found = vec![(0, 0)];
    for (_, place) in all {
        let far = |other: &(usize, usize)| {
            place.0.abs_diff(other.0).max(place.1.abs_diff(other.1)) > near
        };
        if place != (0, 0) && found.len() < count && found.iter().skip(1).all(far) {
            found.push(place);
        }
    }
    found
}

fn mean(all: &[f32]) -> f32 {
    all.iter().sum::<f32>() / all.len() as f32
}

/// What one sees in pictures that follow each other, in every block of them
struct Feel {
    /// How much changes from one to the next
    steps: Vec<Vec<f32>>,
    /// How uneven that is
    jerks: Vec<Vec<f32>>,
    sharp: Vec<Vec<f32>>,
}

impl Feel {
    fn of(film: &[&[u8]], width: usize) -> Self {
        let height = film[0].len() / width;
        let blocks = |value: &dyn Fn(usize) -> i32| -> Vec<f32> {
            let (across, down) = (width / BLOCK, height / BLOCK);
            let mut all = vec![0; across * down];
            for y in 0..down * BLOCK {
                for x in 0..across * BLOCK {
                    all[y / BLOCK * across + x / BLOCK] += value(y * width + x).abs();
                }
            }
            let pixels = (BLOCK * BLOCK) as f32;
            all.into_iter().map(|sum| sum as f32 / pixels).collect()
        };
        let edge = |film: &[u8], at: usize| {
            let (x, y) = (at % width, at / width);
            if x == 0 || y == 0 || x == width - 1 || y == height - 1 {
                return 0;
            }
            let light = |at: usize| i32::from(film[at]);
            4 * light(at) - light(at - 1) - light(at + 1) - light(at - width) - light(at + width)
        };
        let light = |film: &[u8], at: usize| i32::from(film[at]);
        let steps = film.windows(2);
        let steps = steps.map(|two| blocks(&|at| light(two[1], at) - light(two[0], at)));
        let jerks = film.windows(3).map(|three| {
            blocks(&|at| light(three[0], at) - 2 * light(three[1], at) + light(three[2], at))
        });
        Self {
            steps: steps.collect(),
            jerks: jerks.collect(),
            sharp: film
                .iter()
                .map(|film| blocks(&|at| edge(film, at)))
                .collect(),
        }
    }
}

/// How much more there is of something than usual, all of it together. Less than `least` nobody sees.
fn too_much(now: &[Vec<f32>], before: &[Vec<f32>], after: &[Vec<f32>], least: f32) -> f32 {
    let usual = || before.iter().chain(after);
    let more = |block: usize| {
        let mut usual: Vec<f32> = usual().map(|blocks| blocks[block]).collect();
        usual.sort_by(f32::total_cmp);
        let high = usual[(usual.len() - 1) * 19 / 20].max(least);
        now.iter().map(|now| (now[block] - high).max(0.0)).sum()
    };
    let more: Vec<f32> = (0..now[0].len()).map(more).collect();
    let usual: Vec<f32> = usual().map(|blocks| mean(blocks)).collect();
    mean(&more) / mean(&usual).max(NOISE)
}

/// How much one sees of a way, 0 is nothing: what moves too fast, moves unevenly, is soft or rests. `before` and `after`
/// are the pictures of the video next to it.
pub fn seen(before: &[&[u8]], way: &[&[u8]], after: &[&[u8]], width: usize) -> f32 {
    let near = before[before.len() - 2..]
        .iter()
        .chain(way)
        .chain(&after[..2]);
    let now = Feel::of(&near.copied().collect::<Vec<_>>(), width);
    let (before, after) = (Feel::of(before, width), Feel::of(after, width));
    let steps = &now.steps[1..=way.len() + 1];
    let fast = too_much(steps, &before.steps, &after.steps, ROUNDED);
    let uneven = too_much(&now.jerks, &before.jerks, &after.jerks, ROUNDED * 2.0);

    // What is usual turns from that of the end into that of the start.
    let quarter = |all: usize| (all / 4).max(1);
    let last = |all: &[Vec<f32>]| all[all.len() - quarter(all.len())..].to_vec();
    let first = |all: &[Vec<f32>]| all[..quarter(all.len())].to_vec();
    let part = |at: usize| (at + 1) as f32 / (way.len() + 1) as f32;
    let (old, new) = (last(&before.sharp), first(&after.sharp));
    let soft = |block: usize| -> f32 {
        let usual =
            |film: &[Vec<f32>]| mean(&film.iter().map(|all| all[block]).collect::<Vec<_>>());
        let (old, new) = (usual(&old), usual(&new));
        let soft = now.sharp[2..way.len() + 2]
            .iter()
            .enumerate()
            .map(|(at, sharp)| {
                let usual = old + (new - old) * part(at);
                (1.0 - (sharp[block] + 1.0) / (usual + 1.0)).max(0.0)
            });
        soft.sum()
    };
    let soft = mean(&(0..old[0].len()).map(soft).collect::<Vec<_>>());

    let pace = |all: &[Vec<f32>]| mean(&all.iter().map(|all| mean(all)).collect::<Vec<_>>());
    let (old, new) = (pace(&last(&before.steps)), pace(&first(&after.steps)));
    let rests = (0..steps.len()).map(|at| {
        let near = &steps[at.saturating_sub(2)..(at + 3).min(steps.len())];
        let usual = old + (new - old) * at as f32 / way.len().max(1) as f32;
        (0.8 - (pace(near) + NOISE) / (usual + NOISE)).max(0.0) / 0.8
    });
    fast + uneven + soft + rests.sum::<f32>()
}

#[cfg(test)]
mod tests {
    use super::*;

    const WIDTH: usize = 80;

    /// Soft stripes that go to the right, one pixel in each picture. After 40 pictures they are where they were.
    fn stripes(picture: f32) -> Vec<u8> {
        let one = |at: usize| {
            let (x, y) = ((at % WIDTH) as f32, (at / WIDTH) as f32);
            let way = (x - picture) / 40.0 + y / 60.0;
            (128.0 + 90.0 * (way * std::f32::consts::TAU).sin()).round() as u8
        };
        (0..WIDTH * 60).map(one).collect()
    }

    fn film(pictures: std::ops::Range<usize>) -> Vec<Vec<u8>> {
        pictures.map(|picture| stripes(picture as f32)).collect()
    }

    fn all(film: &[Vec<u8>]) -> Vec<&[u8]> {
        film.iter().map(Vec::as_slice).collect()
    }

    #[test]
    fn knows_how_many_pictures_are_missing() {
        // The next one would be 75, but it starts again with 80.
        let (end, start) = (film(45..75), film(80..110));
        let usual = usual([&all(&end), &all(&start)], 20);
        assert_eq!(usual.len(), 20);
        assert!(usual.is_sorted());
        assert_eq!(later(&usual, apart(&end[29], &start[0])), Some(6));
        assert_eq!(later(&usual, apart(&end[29], &end[28])), Some(1));
        assert_eq!(later(&usual, 1000.0), None);
    }

    #[test]
    fn finds_better_places_but_not_all_next_to_each_other() {
        // Best is to leave out 3 of the end and 4 of the start.
        let apart = |end: usize, start: usize| (end.abs_diff(3) + start.abs_diff(4)) as f32;
        let found = places(10, 2, 4, apart);
        assert_eq!(found[..2], [(0, 0), (3, 4)]);
        assert_eq!(found.len(), 4);
        for (at, one) in found.iter().enumerate() {
            assert!(one.0 + one.1 <= 10, "{one:?}");
            for other in found[..at].iter().skip(1) {
                let far = one.0.abs_diff(other.0).max(one.1.abs_diff(other.1));
                assert!(far > 2, "{one:?} {other:?}");
            }
        }
        assert_eq!(places(0, 2, 4, apart), [(0, 0)]);
        // To leave out nothing is always worth a try, but often a bit less than that is better.
        let apart = |end: usize, start: usize| (end + start.abs_diff(2)) as f32;
        assert_eq!(places(10, 5, 2, apart), [(0, 0), (0, 2)]);
    }

    #[test]
    fn tries_what_is_hardly_different() {
        let way = |end, start, between| Choice {
            end,
            start,
            between,
        };
        let near = way(3, 0, 5).near(3);
        let expected = [way(2, 0, 5), way(3, 0, 6), way(3, 0, 4)];
        assert_eq!(near.len(), 3, "{near:?}");
        assert!(expected.iter().all(|way| near.contains(way)), "{near:?}");
        assert_eq!(way(1, 1, 0).near(9).len(), 5);
    }

    #[test]
    fn sees_what_is_wrong_with_a_way() {
        let (before, after) = (film(15..75), film(80..140));
        let seen = |way: Vec<Vec<u8>>| seen(&all(&before), &all(&way), &all(&after), WIDTH);
        let good = seen(film(75..80));
        assert!(good < 0.5, "{good}"); // 5 of 100 pictures always have more than usual
        let jump = seen(film(75..76));
        let rests = seen(vec![stripes(74.0); 30]);
        let back = seen((0..20).map(|at| stripes(75.0 - at as f32 * 1.75)).collect());
        let mixed = |at: usize| {
            let (one, other) = (stripes(74.0), stripes(94.0));
            let part = at as f32 / 20.0;
            let mix = |(one, other): (&u8, &u8)| {
                (f32::from(*one) * (1.0 - part) + f32::from(*other) * part) as u8
            };
            one.iter().zip(&other).map(mix).collect()
        };
        let mixed = seen((0..20).map(mixed).collect());
        for (what, bad) in [
            ("jump", jump),
            ("rests", rests),
            ("back", back),
            ("mixed", mixed),
        ] {
            assert!(bad > good + 1.0, "{what}: {bad}");
        }
        // A video in which nothing moves has no usual movement to compare with.
        let still = vec![stripes(0.0); 20];
        let still = super::seen(&all(&still), &all(&still), &all(&still), WIDTH);
        assert!(still.is_finite() && still < 0.1, "{still}");
        // Nobody sees that the AI rounds the numbers of some pixels in another way.
        let still = vec![stripes(0.0); 20];
        let mut rounded = still[..5].to_vec();
        for pixel in rounded
            .iter_mut()
            .flat_map(|film| film.iter_mut().step_by(3))
        {
            *pixel += 1;
        }
        let rounded = super::seen(&all(&still), &all(&rounded), &all(&still), WIDTH);
        assert!(rounded < 0.1, "{rounded}");
    }
}
