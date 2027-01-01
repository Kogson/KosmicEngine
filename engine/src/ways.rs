// SPDX-License-Identifier: GPL-3.0-only

//! Finds the way from the end of a film to its start that is seen least. What is worth a try comes from small pictures.

use std::ops::Range;

use crate::{
    job::at_once,
    read::{Soft, moved},
};

/// At so many places it lets the AI draw a way from the end to the start, and at so many it tries a fade. No two of them are
/// so near to each other.
const PLACES: usize = 7;
const FADES: usize = 4;
const NEAR: usize = 5;
/// The ways are as long as so many steps of the film, and the fades so many seconds.
const STEPS: [usize; 5] = [2, 3, 4, 6, 9];
const SECONDS: [f64; 5] = [0.2, 0.33, 0.5, 0.75, 1.0];
/// At most this part of a film is left out to find a better place, and no more than so many seconds.
const LESS: f64 = 0.1;
const LONGEST: f64 = 3.0;
/// So many pictures before and after it tell what is usual.
const BESIDE: usize = 24;
/// It compares pictures in blocks of so many pixels.
const BLOCK: usize = 10;
/// Less than that is no movement.
const NOISE: f32 = 0.05;
/// So much changes in a block from one picture to the next only because its numbers are rounded.
const ROUNDED: f32 = 0.35;

/// A way to try: how many pictures of the end and of the start are left out, and how they come together
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Choice {
    pub end: usize,
    pub start: usize,
    pub kind: Kind,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    /// So many steps after the last picture comes the first one. The AI draws what is in between.
    Drawn(usize),
    /// The end and the start both go on for so many steps, and the one turns into the other.
    Fade(usize),
}

impl Choice {
    /// The pictures before it and after it
    pub fn beside<'a>(&self, end: &[&'a [u8]], start: &[&'a [u8]]) -> [Vec<&'a [u8]>; 2] {
        let both = match self.kind {
            Kind::Drawn(_) => 0,
            Kind::Fade(steps) => steps,
        };
        let some = |film: &[&'a [u8]], from: usize| -> Vec<&'a [u8]> {
            let some = film.iter().skip(from + both).take(BESIDE);
            some.copied().collect()
        };
        let mut before = some(end, self.end);
        before.reverse();
        [before, some(start, self.start)]
    }

    /// The pictures of a fade
    pub fn mixed(&self, end: &[&[u8]], start: &[&[u8]]) -> Vec<Vec<u8>> {
        let Kind::Fade(steps) = self.kind else {
            return Vec::new();
        };
        let mixed = |at: usize| {
            let (end, start) = (end[self.end + steps - at], start[self.start + at]);
            let part = smooth(at as f64 / steps as f64) as f32;
            let both = end.iter().zip(start);
            let mix = both.map(|(end, start)| {
                (f32::from(*end) * (1.0 - part) + f32::from(*start) * part).round() as u8
            });
            mix.collect()
        };
        (1..steps).map(mixed).collect()
    }
}

/// A fade begins and ends slowly.
pub fn smooth(part: f64) -> f64 {
    part * part * (3.0 - 2.0 * part)
}

/// So many pictures of a film with `all` of them are left out at most.
fn most(all: usize, rate: f64) -> usize {
    (all as f64 * LESS).min(rate * LONGEST) as usize
}

/// So many pictures of both ends `choices` wants to see.
pub fn needed(all: usize, rate: f64) -> usize {
    (most(all, rate) + rate.ceil() as usize + BESIDE).min(all)
}

/// The ways that are worth a try in a film with `all` its pictures, `rate` of them a second. `end` starts with the last one.
pub fn choices(end: &[&[u8]], start: &[&[u8]], all: usize, rate: f64) -> Vec<Choice> {
    let most = most(all, rate);
    let table = at_once(end, |one| -> Vec<f32> {
        start.iter().map(|other| apart(one, other)).collect()
    });
    let apart = |end: usize, start: usize| -> f32 {
        let row = table.get(end).and_then(|row| row.get(start));
        row.copied().unwrap_or(f32::INFINITY)
    };
    let drawn = places(most, NEAR, PLACES, apart)
        .into_iter()
        .flat_map(|(end, start)| {
            STEPS.map(|steps| Choice {
                end,
                start,
                kind: Kind::Drawn(steps),
            })
        });
    let fades = SECONDS.map(|seconds| (seconds * rate).round() as usize);
    let fades = fades
        .into_iter()
        .filter(|steps| (3..=all / 4).contains(steps));
    let fades = fades.flat_map(|steps| {
        let along = (0..=steps).step_by((steps / 4).max(1));
        // They have to look alike all the time.
        let apart = |end, start| -> f32 {
            let apart = along.clone().map(|at| apart(end + steps - at, start + at));
            apart.sum()
        };
        let places = places(most, NEAR, FADES, apart).into_iter();
        places.map(move |(end, start)| Choice {
            end,
            start,
            kind: Kind::Fade(steps),
        })
    });
    let enough = |way: &Choice| way.beside(end, start).iter().all(|film| film.len() > 2);
    drawn.chain(fades).filter(enough).collect()
}

/// How different two pictures are. A third of the pixels is enough.
fn apart(one: &[u8], other: &[u8]) -> f32 {
    let parts = one.chunks(64).zip(other.chunks(64)).step_by(3);
    let (mut all, mut pixels) = (0, 0);
    for (one, other) in parts {
        let steps = one
            .iter()
            .zip(other)
            .map(|(a, b)| u32::from(a.abs_diff(*b)));
        all += steps.sum::<u32>();
        pixels += one.len();
    }
    all as f32 / pixels as f32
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
    /// In larger blocks, because what moves goes from one into the next
    sharp: Vec<Vec<f32>>,
}

impl Feel {
    fn of(film: &[&[u8]], width: usize) -> Self {
        let height = film[0].len() / width;
        let blocks = |size: usize, value: &dyn Fn(usize) -> i32| -> Vec<f32> {
            let (across, down) = (width / size, height / size);
            let mut all = vec![0; across * down];
            for y in 0..down * size {
                for x in 0..across * size {
                    all[y / size * across + x / size] += value(y * width + x).abs();
                }
            }
            let pixels = (size * size) as f32;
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
        let steps = steps.map(|two| blocks(BLOCK, &|at| light(two[1], at) - light(two[0], at)));
        let jerks = film.windows(3).map(|three| {
            let light = |at| light(three[0], at) - 2 * light(three[1], at) + light(three[2], at);
            blocks(BLOCK, &light)
        });
        let sharp = film
            .iter()
            .map(|film| blocks(BLOCK * 4, &|at| edge(film, at)));
        Self {
            steps: steps.collect(),
            jerks: jerks.collect(),
            sharp: sharp.collect(),
        }
    }
}

/// How much more there is of something than usual, all of it together. Less than `least` nobody sees. So many blocks are in
/// a row as `across`.
fn too_much(now: &[Vec<f32>], usual: &[Vec<f32>], least: f32, across: usize) -> f32 {
    let high = |block: usize| {
        let mut usual: Vec<f32> = usual.iter().map(|blocks| blocks[block]).collect();
        usual.sort_by(f32::total_cmp);
        usual[(usual.len() - 1) * 19 / 20].max(least)
    };
    let high: Vec<f32> = (0..now[0].len()).map(high).collect();
    // What moves through a block may have been in the one beside it all the time before.
    let highest = |block: usize| {
        let (x, y) = (block % across, block / across);
        let rows = high.chunks(across).take(y + 2).skip(y.saturating_sub(1));
        let near = rows.flat_map(|row| &row[x.saturating_sub(1)..(x + 2).min(across)]);
        near.copied().fold(0.0, f32::max)
    };
    let high: Vec<f32> = (0..high.len()).map(highest).collect();
    let more = |film: &[Vec<f32>]| -> f32 {
        let more = film.iter().map(|blocks| {
            let more = blocks
                .iter()
                .zip(&high)
                .map(|(now, high)| (now - high).max(0.0));
            more.sum::<f32>() / high.len() as f32
        });
        more.sum()
    };
    // Some of it is in the film itself. Else a long way would always be worse than a short one.
    let own = more(usual) / usual.len() as f32 * now.len() as f32;
    let pace: Vec<f32> = usual.iter().map(|blocks| mean(blocks)).collect();
    (more(now) - own).max(0.0) / mean(&pace).max(NOISE)
}

/// How much one sees of a way, 0 is nothing: what changes too fast or unevenly, is soft or stands still. `before` and `after`
/// are the pictures of the film beside it, three or more.
pub fn seen(before: &[&[u8]], way: &[&[u8]], after: &[&[u8]], width: usize) -> f32 {
    let now = [&before[before.len() - 2..], way, &after[..2]].concat();
    let now = Feel::of(&now, width);
    let (old, new) = (Feel::of(before, width), Feel::of(after, width));
    let (steps, across) = (&now.steps[1..=way.len() + 1], width / BLOCK);
    let fast = too_much(steps, &[old.steps, new.steps].concat(), ROUNDED, across);
    let uneven = too_much(
        &now.jerks,
        &[old.jerks, new.jerks].concat(),
        ROUNDED * 2.0,
        across,
    );

    let softer = |sharp: &[f32], usual: &[f32]| -> f32 {
        let both = sharp.iter().zip(usual);
        let softer = both.map(|(sharp, usual)| (1.0 - (sharp + 1.0) / (usual + 1.0)).max(0.0));
        softer.sum::<f32>() / usual.len() as f32
    };
    let average = |film: &[Vec<f32>]| -> Vec<f32> {
        let block = |block: usize| film.iter().map(|all| all[block]).sum::<f32>();
        (0..film[0].len())
            .map(|at| block(at) / film.len() as f32)
            .collect()
    };
    let last = |part: usize| &old.sharp[old.sharp.len() - (old.sharp.len() / part).max(1)..];
    let first = |part: usize| &new.sharp[..(new.sharp.len() / part).max(1)];
    // What is usual turns from that of the end into that of the start.
    let (from, to) = (average(last(4)), average(first(4)));
    let soft = now.sharp[2..way.len() + 2]
        .iter()
        .enumerate()
        .map(|(at, sharp)| {
            let part = (at + 1) as f32 / (way.len() + 1) as f32;
            let usual = from
                .iter()
                .zip(&to)
                .map(|(from, to)| from + (to - from) * part);
            softer(sharp, &usual.collect::<Vec<_>>())
        });
    // And that changes in the film itself too.
    let own = |film: &[Vec<f32>]| -> f32 {
        let usual = average(film);
        film.iter().map(|sharp| softer(sharp, &usual)).sum::<f32>() / film.len() as f32
    };
    let own = (own(last(2)) + own(first(2))) / 2.0;
    let soft = (soft.sum::<f32>() - own * way.len() as f32).max(0.0);

    let rests = pace(before, way, after, width).into_iter();
    let rests = rests.map(|pace| (0.8 - pace).max(0.0) / 0.8);
    fast + uneven + soft + rests.sum::<f32>()
}

/// How fast that moves which moves most, from each picture of a way to the next: 1 is as usual.
pub fn pace(before: &[&[u8]], way: &[&[u8]], after: &[&[u8]], width: usize) -> Vec<f32> {
    let speeds = |film: &[&[u8]]| -> Vec<f32> {
        let soft = film.iter().map(|picture| Soft::new(picture, width, 0.9));
        let soft: Vec<Soft> = soft.collect();
        let speed = soft.windows(2).map(|two| {
            let moved = moved(&two[0], &two[1], BLOCK * 2);
            let mut speeds: Vec<f32> = moved.iter().map(|[x, y]| x.hypot(*y)).collect();
            speeds.sort_by(|one, two| two.total_cmp(one));
            speeds.truncate((speeds.len() / 8).max(1));
            mean(&speeds)
        });
        speed.collect()
    };
    let mut usual = [speeds(before), speeds(after)].concat();
    usual.sort_by(f32::total_cmp);
    let usual = usual[usual.len() / 2];
    let way = speeds(&[&before[before.len() - 1..], way, &after[..1]].concat());
    // Where nothing moves, nothing can stop.
    let pace = way
        .into_iter()
        .map(|speed| if usual < 0.01 { 1.0 } else { speed / usual });
    pace.collect()
}

/// How much more changes at once on a way than usual, for an eye. 0 is not more. The film beside it has to be in `pictures`
/// too, and they have to be close together, 60 a second or more: when small things jump further than their own size, others in
/// other places look as if they had moved on.
pub fn sudden(pictures: &[Vec<u8>], way: Range<usize>, rate: f64) -> f32 {
    /// An eye is slow. It sees best what changes within a time between these two, in seconds.
    const TIMES: [f64; 2] = [0.015, 0.03];
    /// So long it takes until the first picture is nothing new any more, and until the last one of the way is over.
    const BEGINS: f64 = 0.2;
    const ENDS: f64 = 0.15;
    let stays = TIMES.map(|time| (-1.0 / (rate * time)).exp() as f32);
    let first = pictures[0].iter().map(|light| [f32::from(*light); 4]);
    let mut eye: Vec<[f32; 4]> = first.collect();
    let changes = pictures.iter().map(|picture| {
        let mut all = 0.0;
        for (eye, light) in eye.iter_mut().zip(picture) {
            let light = f32::from(*light);
            eye[0] = light + (eye[0] - light) * stays[0];
            eye[1] = eye[0] + (eye[1] - eye[0]) * stays[0];
            eye[2] = light + (eye[2] - light) * stays[1];
            eye[3] = eye[2] + (eye[3] - eye[2]) * stays[1];
            all += f64::from((eye[1] - eye[3]).powi(2));
        }
        (all / picture.len() as f64).sqrt() as f32
    });
    let changes: Vec<f32> = changes.collect();
    let count = |time: f64| (time * rate) as usize;
    let end = (way.end + count(ENDS)).min(changes.len());
    let mut usual = [
        &changes[count(BEGINS).min(way.start)..way.start],
        &changes[end..],
    ]
    .concat();
    usual.sort_by(f32::total_cmp);
    let Some(high) = usual.get(usual.len() * 49 / 50) else {
        return 0.0;
    };
    let most = changes[way.start..end].iter().copied().fold(0.0, f32::max);
    (most / high.max(NOISE) - 1.0).max(0.0)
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

    const WIDE: usize = 320;

    /// Soft bright spots on a dark gray, each at its place
    fn spots(places: &[(f32, f32)], size: f32, bright: f32) -> Vec<u8> {
        let mut light = vec![60.0; WIDE * 180];
        for (x, y) in places {
            let around = |at: f32, all: usize| {
                let far = size * 4.0;
                (at - far).max(0.0) as usize..((at + far).max(0.0) as usize).min(all)
            };
            for row in around(*y, 180) {
                for at in around(*x, WIDE) {
                    let far = (at as f32 - x).powi(2) + (row as f32 - y).powi(2);
                    light[row * WIDE + at] += bright * (-far / (2.0 * size * size)).exp();
                }
            }
        }
        let light = light
            .into_iter()
            .map(|light| light.round().min(255.0) as u8);
        light.collect()
    }

    /// Small dots that drift to the right, more than half a pixel in each picture
    fn dots(picture: f32) -> Vec<u8> {
        let place = |at: usize| {
            let (x, y) = (at as f32 * 76.3 + picture * 0.6, at as f32 * 47.9);
            (x.rem_euclid(WIDE as f32), 6.0 + y.rem_euclid(168.0))
        };
        spots(&(0..60).map(place).collect::<Vec<_>>(), 2.0, 90.0)
    }

    fn mixed(one: &[u8], other: &[u8], part: f32) -> Vec<u8> {
        let mix = |(one, other): (&u8, &u8)| {
            (f32::from(*one) * (1.0 - part) + f32::from(*other) * part).round() as u8
        };
        one.iter().zip(other).map(mix).collect()
    }

    #[test]
    fn sees_dots_that_stop() {
        let film = |from: usize, to: usize| -> Vec<Vec<u8>> {
            (from..to).map(|picture| dots(picture as f32)).collect()
        };
        let (before, after) = (film(0, 24), film(28, 52));
        let seen = |way: &[Vec<u8>]| seen(&all(&before), &all(way), &all(&after), WIDE);
        let good = seen(&film(24, 28));
        // They fade away and others come, and none of them goes anywhere. In brightness that is as much as usual.
        let stop = |at: usize| mixed(&before[23], &after[0], at as f32 / 5.0);
        let stop = seen(&(1..5).map(stop).collect::<Vec<_>>());
        assert!(stop > good + 1.0, "{good} {stop}");
        let pace = |way: &[Vec<u8>]| pace(&all(&before), &all(way), &all(&after), WIDE);
        let good = pace(&film(24, 28));
        assert!(
            good.iter().all(|pace| (0.9..1.1).contains(pace)),
            "{good:?}"
        );
        // On half the time it would have to be twice as fast.
        let fast = pace(&[dots(25.5)]);
        assert!((mean(&fast) - 2.5).abs() < 0.3, "{fast:?}");
    }

    /// Calm snow. In another `fall` every flake is somewhere else.
    fn snow(fall: usize, picture: f32) -> Vec<u8> {
        let flake = |at: usize| {
            let (x, y) = (
                (at + fall * 977) as f32 * 76.3,
                at as f32 * 47.9 + picture * 0.7,
            );
            (x.rem_euclid(WIDE as f32), y.rem_euclid(180.0))
        };
        spots(&(0..150).map(flake).collect::<Vec<_>>(), 1.5, 90.0)
    }

    #[test]
    fn an_eye_sees_that_all_flakes_are_others() {
        let film = |fall: usize, from: i32, to: i32| -> Vec<Vec<u8>> {
            (from..to).map(|at| snow(fall, at as f32)).collect()
        };
        let sudden = |before: Vec<Vec<u8>>, way: Vec<Vec<u8>>, after: Vec<Vec<u8>>| {
            let on_it = before.len()..before.len() + way.len();
            sudden(&[before, way, after].concat(), on_it, 60.0)
        };
        let cut = sudden(film(0, 0, 42), vec![], film(1, 0, 42));
        assert!(cut > 0.2, "{cut}");
        // In two pictures the old ones go and the new ones come.
        let quick = [0.3, 0.7].map(|part| mixed(&snow(0, 41.0), &snow(1, 0.0), part));
        let quick = sudden(film(0, 0, 42), quick.into(), film(1, 0, 42));
        assert!(quick > cut * 0.5, "{quick} of {cut}");
        // Both fall for a third of a second.
        let fade = |at: i32| {
            let part = smooth(f64::from(at) / 20.0) as f32;
            mixed(&snow(0, (41 + at) as f32), &snow(1, (at - 20) as f32), part)
        };
        let fade = sudden(film(0, 0, 42), (1..20).map(fade).collect(), film(1, 0, 42));
        assert!(fade < cut * 0.2, "{fade} of {cut}");
        let goes_on = sudden(film(0, 0, 42), film(0, 42, 46), film(0, 46, 88));
        assert!(goes_on < cut * 0.2, "{goes_on} of {cut}");
    }

    #[test]
    fn without_anything_usual_nothing_is_sudden() {
        let film = [snow(0, 0.0), snow(1, 0.0)];
        assert_eq!(sudden(&film, 1..1, 60.0), 0.0);
        // Nothing moves, and then a few numbers are rounded in another way.
        let mut still = vec![snow(0, 0.0); 60];
        still[30]
            .iter_mut()
            .step_by(200)
            .for_each(|light| *light += 1);
        assert_eq!(sudden(&still, 30..31, 60.0), 0.0);
    }

    #[test]
    fn nobody_sees_the_true_way_however_long_it_is() {
        // It swings, so it is always somewhere else, and faster or slower than a moment ago.
        let swing = |picture: usize| {
            let at = picture as f32 / 7.0;
            spots(
                &[(160.0 + 70.0 * at.sin(), 90.0 + 30.0 * (at * 0.7).cos())],
                14.0,
                150.0,
            )
        };
        let film: Vec<_> = (0..90).map(swing).collect();
        let film = all(&film);
        let seen = |steps: usize, missing: usize| {
            let (way, after) = (
                &film[40..][..steps - 1 - missing],
                &film[39 + steps..][..24],
            );
            seen(&film[16..40], way, after, WIDE)
        };
        let good = [2, 4, 9].map(|steps| seen(steps, 0));
        // It would be twice as much without the blocks beside each one, or with what the film itself has of that.
        let mut few = good.iter().zip([0.2, 0.6, 1.8]);
        assert!(few.all(|(seen, most)| *seen < most), "{good:?}");
        let jump = [2, 4, 9].map(|steps| seen(steps, 1));
        let all = good.iter().zip(&jump);
        assert!(
            all.clone().all(|(good, jump)| jump > good),
            "{good:?} {jump:?}"
        );
    }

    #[test]
    fn only_a_glow_has_no_movement_to_miss() {
        let glow = |light: f32| vec![(100.0 + light) as u8; WIDE * 180];
        let film: Vec<_> = (0..24).map(|at| glow((at % 12) as f32)).collect();
        let pace = pace(&all(&film), &all(&film[3..6]), &all(&film), WIDE);
        assert_eq!(pace, [1.0; 4]);
    }

    #[test]
    fn a_moving_figure_is_drawn_and_not_faded() {
        let figure = |picture: f32| spots(&[(40.0 + picture * 3.0, 90.0)], 16.0, 150.0);
        let film = |from: usize, to: usize| -> Vec<Vec<u8>> {
            (from..to).map(|picture| figure(picture as f32)).collect()
        };
        // Three steps are missing between the last one and the first one.
        let (mut end, start) = (film(0, 30), film(33, 63));
        end.reverse();
        let (end, start) = (all(&end), all(&start));
        let drawn = Choice {
            end: 0,
            start: 0,
            kind: Kind::Drawn(3),
        };
        let [before, after] = drawn.beside(&end, &start);
        let drawn = seen(&before, &all(&film(31, 33)), &after, WIDE);
        let fade = Choice {
            end: 0,
            start: 0,
            kind: Kind::Fade(6),
        };
        let [before, after] = fade.beside(&end, &start);
        let fade = seen(&before, &all(&fade.mixed(&end, &start)), &after, WIDE);
        assert!(drawn + 1.0 < fade, "{drawn} {fade}");
    }

    #[test]
    fn in_a_fade_both_go_on() {
        // Each picture is as bright as its number: the end comes down from 100, and the start goes up from 200.
        let film = |from: u8, step: i8| -> Vec<Vec<u8>> {
            let light = |at: u8| from.saturating_add_signed(step * at as i8);
            (0..30).map(|at| vec![light(at); WIDE * 20]).collect()
        };
        let (end, start) = (film(100, -1), film(200, 1));
        let fade = Choice {
            end: 2,
            start: 3,
            kind: Kind::Fade(4),
        };
        // The last one of the end is 98, the first one of the start is 203. They share four steps, from 94 to 207.
        let both: Vec<u8> = (fade.mixed(&all(&end), &all(&start)).iter())
            .map(|picture| picture[0])
            .collect();
        let part = |at: f64| smooth(at / 4.0);
        let light = |at: u8| {
            let (end, start) = (94.0 + f64::from(at), 203.0 + f64::from(at));
            (end + (start - end) * part(f64::from(at))).round() as u8
        };
        assert_eq!(both, [light(1), light(2), light(3)]);
        let [before, after] = fade.beside(&all(&end), &all(&start));
        assert_eq!((before[before.len() - 1][0], after[0][0]), (94, 207));
        assert_eq!(before.len(), 24);
        assert_eq!((smooth(0.0), smooth(0.5), smooth(1.0)), (0.0, 0.5, 1.0));
    }

    #[test]
    fn fades_are_tried_where_both_look_alike() {
        // Backwards from the end and forwards from the start, as bright as these numbers. From 7 and 2 on they are the same
        // for a while. One picture alone is the same at 0 and 9 too.
        let end = |at: usize| match at {
            0 => 250,
            7..=14 => 150 - at,
            _ => 20,
        };
        let start = |at: usize| match at {
            9 => 250,
            2..=7 => 136 + at,
            _ => 90,
        };
        let film = |light: &dyn Fn(usize) -> usize| -> Vec<Vec<u8>> {
            (0..80).map(|at| vec![light(at) as u8; WIDE * 20]).collect()
        };
        let (end, start) = (film(&end), film(&start));
        let all_choices = choices(&all(&end), &all(&start), 200, 24.0);
        let fades = |steps: usize| -> Vec<(usize, usize)> {
            let fades = all_choices
                .iter()
                .filter(|way| way.kind == Kind::Fade(steps));
            fades.map(|way| (way.end, way.start)).collect()
        };
        // A fifth of a second of both: end 12 to 7 and start 2 to 7
        assert!(fades(5).contains(&(7, 2)), "{:?}", fades(5));
        for steps in [5, 8, 12, 18, 24] {
            let fades = fades(steps);
            assert_eq!((fades.len(), fades[0]), (4, (0, 0)), "{steps}");
        }
        let drawn = |steps: usize| {
            let way = |way: &&Choice| way.kind == Kind::Drawn(steps);
            all_choices.iter().filter(way).count()
        };
        assert_eq!([2, 3, 4, 6, 9].map(drawn), [7; 5]);
        let first = Choice {
            end: 0,
            start: 9,
            kind: Kind::Drawn(2),
        };
        assert!(all_choices.contains(&first));
        // Never more than a tenth of it is left out, and 3 seconds.
        assert!(all_choices.iter().all(|way| way.end + way.start <= 20));
    }

    #[test]
    fn a_short_clip_has_no_time_for_long_fades() {
        let film: Vec<_> = (0..20).map(|at| vec![at * 9; WIDE * 20]).collect();
        let mut end = film.clone();
        end.reverse();
        let short = choices(&all(&end), &all(&film), 20, 24.0);
        let fades = short.iter().filter_map(|way| match way.kind {
            Kind::Fade(steps) => Some(steps),
            Kind::Drawn(_) => None,
        });
        assert!(fades.clone().all(|steps| steps == 5), "{short:?}");
        assert!(fades.count() > 0);
        for way in &short {
            let [before, after] = way.beside(&all(&end), &all(&film));
            assert!(before.len() > 2 && after.len() > 2, "{way:?}");
        }
        // Less than that is too short for everything.
        for clip in 0..8 {
            let ways = choices(&all(&end[..clip]), &all(&film[..clip]), clip, 24.0);
            for way in ways {
                let [before, after] = way.beside(&all(&end[..clip]), &all(&film[..clip]));
                assert!(before.len() > 2 && after.len() > 2, "{clip}: {way:?}");
            }
        }
    }
}
