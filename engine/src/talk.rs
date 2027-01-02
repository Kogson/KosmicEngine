// SPDX-License-Identifier: GPL-3.0-only

//! How waywallen's player for scenes talks: version 3 of its `waywallen_ipc`. We are the side it calls the daemon.
//! It works with files of strangers, so nothing that it says is taken for granted.

use std::{
    collections::HashMap,
    io::{IoSliceMut, Read, Write},
    iter,
    mem::MaybeUninit,
    os::{fd::OwnedFd, unix::net::UnixStream},
};

use anyhow::{Context, Result, ensure};
use rustix::{
    fs::{SeekFrom, seek},
    net::{RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, recvmsg},
};

/// Pixels of a side of its pictures. Its own limit is about half of that.
const LARGEST: u32 = 16384;
/// How many pictures it may draw in turns. We ask for 4.
const MOST: usize = 8;
/// Letters of what it says about a problem
const LONGEST: usize = 200;

/// How a picture lies in the memory of the graphics card, in the words of Linux
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Format {
    pub fourcc: u32,
    pub modifier: u64,
    pub planes: u32,
}

/// The pictures that it draws in turns
#[derive(Debug)]
pub struct Pictures {
    pub format: Format,
    pub size: (u32, u32),
    pub each: Vec<Picture>,
}

#[derive(Debug)]
pub struct Picture {
    pub file: OwnedFd,
    pub stride: u32,
    pub offset: u32,
    pub size: u64,
}

/// How large the scene was made, and how large it can get at most
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Canvas {
    pub revision: u64,
    pub size: (u32, u32),
    pub most: (u32, u32),
}

/// What it says
#[derive(Debug)]
pub enum Said {
    /// It runs on this graphics card, by its numbers.
    Ready(u32, u32),
    /// What pictures are given back with
    Timeline(OwnedFd),
    /// It can draw in these.
    Formats(Vec<Format>),
    Canvas(Canvas),
    /// What it wants to hear about: `audio`, `pointer`
    Wants {
        revision: u64,
        kinds: Vec<String>,
    },
    Pictures(Pictures),
    /// One of them is new as soon as the fence is ready. It is given back with the point.
    New {
        which: usize,
        point: u64,
        fence: OwnedFd,
    },
    /// It can't draw with this size and format, but maybe with others.
    Refused(String),
    No(String),
    Other,
}

/// What we say
#[allow(dead_code)] // until it hears of changes, the mouse and music
pub enum Say<'a> {
    /// The first one. `own` are the scene's own options as JSON.
    Init {
        settings: &'a [(&'a str, &'a str)],
        own: &'a str,
    },
    Change(&'a [(&'a str, &'a str)]),
    Play,
    Pause,
    /// In pixels of its pictures
    Mouse((f32, f32)),
    /// It will hear about what it wants.
    Heard {
        revision: u64,
        kinds: &'a [String],
    },
    /// Each one needs a larger revision than the one before.
    Size {
        revision: u64,
        canvas: u64,
        size: (u32, u32),
        format: Format,
    },
    /// The latest sound, left and right in turns. The first one has the number 1.
    Music {
        revision: u64,
        number: u64,
        sound: &'a [f32],
    },
}

/// Samples of music a second, for each ear
pub const RATE: u32 = 48000;
/// So many samples later the next piece of it starts.
pub const STEP: u32 = 1600;

/// Waits for what it says next. It ends with an error when the player is gone or sends nonsense.
pub fn listen(from: &UnixStream) -> Result<Said> {
    let mut from = from;
    let mut head = [0; 4];
    let mut room = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(16))];
    let mut extra = RecvAncillaryBuffer::new(&mut room);
    let mut parts = [IoSliceMut::new(&mut head)];
    let got = recvmsg(from, &mut parts, &mut extra, RecvFlags::CMSG_CLOEXEC)?.bytes;
    let files = extra.drain().filter_map(|extra| match extra {
        RecvAncillaryMessage::ScmRights(files) => Some(files),
        _ => None,
    });
    let files = files.flatten().collect();
    ensure!(got == head.len(), "The scene's player is gone");
    let [code, length] = [[head[0], head[1]], [head[2], head[3]]].map(u16::from_le_bytes);
    let length = usize::from(length).checked_sub(head.len());
    let mut body = vec![0; length.context("The scene's player sends nonsense")?];
    from.read_exact(&mut body)?;
    understand(code, &body, files)
        .with_context(|| format!("The scene's player sends nonsense ({code})"))
}

fn understand(code: u16, body: &[u8], files: Vec<OwnedFd>) -> Result<Said> {
    let mut body = Body(body);
    let only = |files: Vec<OwnedFd>| {
        let [file] = <[_; 1]>::try_from(files)
            .ok()
            .context("one file belongs to it")?;
        anyhow::Ok(file)
    };
    let said = match code {
        1 => Said::Ready(body.number()?, body.number()?),
        2 => {
            let (_generation, _flags) = (body.long()?, body.number()?);
            let count = body.number()? as usize;
            let format = body.format()?;
            let size = (body.number()?, body.number()?);
            let (strides, offsets) = (body.list(Body::number)?, body.list(Body::number)?);
            let sizes = body.list(Body::long)?;
            ensure!(
                (1..=MOST).contains(&count) && format.planes == 1,
                "strange pictures"
            );
            ensure!(
                [strides.len(), offsets.len(), sizes.len(), files.len()] == [count; 4],
                "not all of them"
            );
            let sides = 1..=LARGEST;
            ensure!(
                sides.contains(&size.0) && sides.contains(&size.1),
                "a strange size"
            );
            let each = files.into_iter().zip(strides).zip(offsets).zip(sizes);
            let each = each.map(|(((file, stride), offset), length)| {
                let needed = u64::from(offset) + u64::from(stride) * u64::from(size.1);
                let there = seek(&file, SeekFrom::End(0))?;
                // All formats that we know have at least 4 bytes a pixel.
                ensure!(
                    stride / 4 >= size.0 && needed <= length && length <= there,
                    "too small"
                );
                Ok(Picture {
                    file,
                    stride,
                    offset,
                    size: length,
                })
            });
            Said::Pictures(Pictures {
                format,
                size,
                each: each.collect::<Result<_>>()?,
            })
        }
        3 => {
            let (which, _number, _time) = (body.number()? as usize, body.long()?, body.long()?);
            Said::New {
                which,
                point: body.long()?,
                fence: only(files)?,
            }
        }
        4 => Said::No(body.reason()?),
        5 => Said::Timeline(only(files)?),
        6 => {
            let (codes, counts) = (body.list(Body::number)?, body.list(Body::number)?);
            let (modifiers, planes) = (body.list(Body::long)?, body.list(Body::number)?);
            body.0 = &[]; // about its graphics card, which is ours
            let all: u64 = counts.iter().map(|count| u64::from(*count)).sum();
            ensure!(
                codes.len() == counts.len()
                    && [all, planes.len() as u64] == [modifiers.len() as u64; 2],
                "strange formats"
            );
            let codes = codes.into_iter().zip(counts);
            let codes = codes.flat_map(|(code, count)| iter::repeat_n(code, count as usize));
            let formats = codes.zip(modifiers).zip(planes);
            let formats = formats.map(|((fourcc, modifier), planes)| Format {
                fourcc,
                modifier,
                planes,
            });
            Said::Formats(formats.collect())
        }
        7 => {
            let (_format, _kind) = (body.format()?, body.number()?);
            Said::Refused(body.reason()?)
        }
        8 => {
            let _versions = (body.long()?, body.long()?);
            Said::No(body.reason()?)
        }
        10 => Said::Wants {
            revision: body.long()?,
            kinds: body.list(Body::text)?,
        },
        11 => {
            let about = body.only_field()?;
            let number = |name| about(name)?.number();
            Said::Canvas(Canvas {
                revision: about(1)?.long()?,
                size: (number(2)?.max(1), number(3)?.max(1)),
                most: (number(7)?.max(1), number(8)?.max(1)),
            })
        }
        12 => {
            let about = body.only_field()?;
            match about(2)?.number()? {
                0 => Said::Other,
                _ => Said::Refused(about(6)?.reason()?),
            }
        }
        _ => return Ok(Said::Other),
    };
    ensure!(body.0.is_empty(), "something is left over");
    Ok(said)
}

/// What is still to be read of a message
#[derive(Clone, Copy)]
struct Body<'a>(&'a [u8]);

impl<'a> Body<'a> {
    fn take(&mut self, count: usize) -> Result<&'a [u8]> {
        let (taken, rest) = self
            .0
            .split_at_checked(count)
            .context("it ends too early")?;
        self.0 = rest;
        Ok(taken)
    }

    fn number(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into()?))
    }

    fn long(&mut self) -> Result<u64> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into()?))
    }

    fn text(&mut self) -> Result<String> {
        let length = self.number()? as usize;
        let text = self.take(length.next_multiple_of(4))?;
        let text = &text[..length.checked_sub(1).context("a text without an end")?];
        Ok(String::from_utf8_lossy(text).into())
    }

    /// A text that someone will read
    fn reason(&mut self) -> Result<String> {
        let text = self.text()?;
        let line = text.lines().next().unwrap_or_default();
        Ok(line.chars().take(LONGEST).collect())
    }

    /// A wrong count ends with the message.
    fn list<T>(&mut self, each: impl Fn(&mut Self) -> Result<T>) -> Result<Vec<T>> {
        let count = self.number()?;
        (0..count).map(|_| each(self)).collect()
    }

    fn format(&mut self) -> Result<Format> {
        Ok(Format {
            fourcc: self.number()?,
            modifier: self.long()?,
            planes: self.number()?,
        })
    }

    /// Newer messages have a number as the name of each value.
    fn fields(&mut self) -> Result<HashMap<u32, Body<'a>>> {
        ensure!(self.number()? == 1, "an unknown version");
        let length = self.number()? as usize;
        let mut all = Body(self.take(length)?);
        let mut fields = HashMap::new();
        while !all.0.is_empty() {
            let (name, _kind, length) = (all.number()?, all.number()?, all.number()?);
            fields.insert(name, Body(all.take(length as usize)?));
        }
        Ok(fields)
    }

    /// Finds the values in the only one that the message has.
    fn only_field(&mut self) -> Result<impl Fn(u32) -> Result<Body<'a>> + use<'a>> {
        let mut only = *self.fields()?.get(&1).context("it is empty")?;
        let fields = only.fields()?;
        Ok(move |name| fields.get(&name).copied().context("something is missing"))
    }
}

/// An error means that the player is gone or doesn't listen anymore.
pub fn say(to: &UnixStream, what: &Say) -> Result<()> {
    let mut to = to;
    Ok(to.write_all(&what.bytes()?)?)
}

impl Say<'_> {
    fn bytes(&self) -> Result<Vec<u8>> {
        let mut all = vec![0; 4];
        let code: u16 = match *self {
            Self::Init { settings, own } => {
                put(&mut all, &[3, 10]); // the versions of its words, and of how it is started
                put_pairs(&mut all, settings);
                put_text(&mut all, own);
                1
            }
            Self::Change(settings) => {
                put_pairs(&mut all, settings);
                2
            }
            // It could fade its sound, which is off.
            Self::Play => {
                put(&mut all, &[0]);
                3
            }
            Self::Pause => {
                put(&mut all, &[0]);
                4
            }
            Self::Mouse((x, y)) => {
                put(&mut all, &[x.to_bits(), y.to_bits(), 0, 0, 0]);
                5
            }
            Self::Heard { revision, kinds } => {
                put(&mut all, &halves(revision));
                put(&mut all, &[0, kinds.len() as u32]);
                for kind in kinds {
                    put_text(&mut all, kind);
                }
                put_text(&mut all, "");
                13
            }
            Self::Music {
                revision,
                number,
                sound,
            } => {
                let count = sound.len() as u32;
                let end = (number - 1) * u64::from(STEP) + u64::from(count / 2);
                let time = end * 1_000_000_000 / u64::from(RATE);
                for long in [revision, 1, number, time, end] {
                    put(&mut all, &halves(long));
                }
                put(&mut all, &[RATE, 2, count / 2, 0, count]);
                all.extend(sound.iter().flat_map(|sample| sample.to_le_bytes()));
                14
            }
            Self::Size {
                revision,
                canvas,
                size,
                format,
            } => {
                const NUMBER: u32 = 2;
                const LONG: u32 = 4;
                const FIELDS: u32 = 11;
                const CHOICE: u32 = 12;
                let fields = fields(&[
                    (LONG, &halves(revision)),
                    (LONG, &halves(canvas)),
                    (NUMBER, &[size.0]),
                    (NUMBER, &[size.1]),
                    (NUMBER, &[format.fourcc]),
                    (LONG, &halves(format.modifier)),
                    (NUMBER, &[format.planes]),
                    (NUMBER, &[4]),            // it gets them back with a timeline
                    (NUMBER, &[1 | 32 | 128]), // sRGB, in full range, alpha is in the colors already
                    (NUMBER, &[1]),            // in the memory of the graphics card
                    (NUMBER, &[4]),            // so many pictures
                    (CHOICE, &[0]),
                    (CHOICE, &[0]),
                ]);
                put(&mut all, &self::fields(&[(FIELDS, &fields)]));
                17
            }
        };
        let length = u16::try_from(all.len()).context("The scene's options are too long")?;
        all[..2].copy_from_slice(&code.to_le_bytes());
        all[2..4].copy_from_slice(&length.to_le_bytes());
        Ok(all)
    }
}

fn put(to: &mut Vec<u8>, numbers: &[u32]) {
    to.extend(numbers.iter().flat_map(|number| number.to_le_bytes()));
}

fn halves(long: u64) -> [u32; 2] {
    [long as u32, (long >> 32) as u32]
}

fn put_text(to: &mut Vec<u8>, text: &str) {
    put(to, &[text.len() as u32 + 1]);
    to.extend(text.as_bytes());
    to.push(0);
    to.resize(to.len().next_multiple_of(4), 0);
}

fn put_pairs(to: &mut Vec<u8>, pairs: &[(&str, &str)]) {
    put(to, &[pairs.len() as u32]);
    for text in pairs.iter().flat_map(|(name, value)| [name, value]) {
        put_text(to, text);
    }
}

/// Values with their kinds. Their names are 1, 2, 3 and so on.
fn fields(values: &[(u32, &[u32])]) -> Vec<u32> {
    let mut all = Vec::new();
    for (name, (kind, value)) in (1..).zip(values) {
        all.extend([name, *kind, 4 * value.len() as u32]);
        all.extend(*value);
    }
    [&[1, 4 * all.len() as u32], &all[..]].concat()
}

/// How large the scene's pictures have to be to cover the screen. Both sides of its canvas get the same scale, and are
/// rounded up after that. The player refuses anything else.
pub fn cover(canvas: (u32, u32), screen: (u32, u32), most: (u32, u32)) -> (u32, u32) {
    let wide = |(width, height): (u32, u32)| (u64::from(width), u64::from(height));
    let (canvas, screen, most) = (wide(canvas), wide(screen), wide(most));
    let (mut up, mut down) = (screen.0, canvas.0);
    if screen.1 * down > up * canvas.1 {
        (up, down) = (screen.1, canvas.1);
    }
    for (side, most) in [(canvas.0, most.0), (canvas.1, most.1)] {
        if side * up > most * down {
            (up, down) = (most, side);
        }
    }
    let size = |side: u64| (side * up).div_ceil(down) as u32;
    (size(canvas.0), size(canvas.1))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::IoSlice,
        mem::MaybeUninit,
        os::fd::{AsFd, BorrowedFd},
    };

    use rustix::{
        fs::{MemfdFlags, ftruncate, memfd_create},
        net::{SendAncillaryBuffer, SendAncillaryMessage, SendFlags, sendmsg},
    };

    fn hex(text: &str) -> Vec<u8> {
        let digits = text.as_bytes().chunks(2);
        digits
            .map(|two| u8::from_str_radix(str::from_utf8(two).unwrap(), 16).unwrap())
            .collect()
    }

    fn file(size: u64) -> OwnedFd {
        let file = memfd_create("kosmicengine", MemfdFlags::CLOEXEC).unwrap();
        ftruncate(&file, size).unwrap();
        file
    }

    /// What we understand when the player sends this
    fn heard(code: u16, body: &[u8], files: &[OwnedFd]) -> Result<Said> {
        let (us, player) = UnixStream::pair().unwrap();
        let length = u16::try_from(body.len() + 4).unwrap();
        let all = [&code.to_le_bytes()[..], &length.to_le_bytes(), body].concat();
        let files: Vec<BorrowedFd> = files.iter().map(AsFd::as_fd).collect();
        let mut room = [MaybeUninit::uninit(); 512];
        let mut extra = SendAncillaryBuffer::new(&mut room);
        if !files.is_empty() {
            assert!(extra.push(SendAncillaryMessage::ScmRights(&files)));
        }
        sendmsg(
            &player,
            &[IoSlice::new(&all)],
            &mut extra,
            SendFlags::empty(),
        )
        .unwrap();
        drop(player);
        listen(&us)
    }

    // Recorded from the real player

    const READY: &str = "e200000080000000";
    const CANVAS: &str = "01000000b8000000010000000b000000ac00000001000000a40000000100000004000000080000000100000000000000020000000200000004000000000f000003000000020000000400000070080000040000000200000004000000020000000500000002000000040000000100000006000000020000000400000001000000070000000200000004000000001e0000080000000200000004000000e0100000090000000200000004000000010000000a000000020000000400000001000000";
    const WANTS: &str = "02000000000000000300000006000000617564696f000000090000006d707269732d76320000000008000000706f696e74657200";
    const PICTURES: &str = "0100000000000000000000000400000041423234156060000000000301000000000a0000a005000004000000002800000028000000280000002800000400000000000000000000000000000000000000040000000000f000000000000000f000000000000000f000000000000000f00000000000";
    const DONE: &str = "0100000080000000010000000b00000074000000010000006c000000010000000400000008000000010000000000000002000000020000000400000000000000030000000200000004000000000a0000040000000200000004000000a005000005000000040000000800000001000000000000000600000008000000080000000100000000000000";
    const NEW: &str = "01000000020000000000000035386425435700000200000000000000";

    #[test]
    fn understands_the_player() {
        let text = |text: &str| format!("{:?}", heard(1, &hex(text), &[]).unwrap());
        assert_eq!(text(READY), "Ready(226, 128)");
        let Said::Canvas(canvas) = heard(11, &hex(CANVAS), &[]).unwrap() else {
            panic!("no canvas");
        };
        let real = Canvas {
            revision: 1,
            size: (3840, 2160),
            most: (7680, 4320),
        };
        assert_eq!(canvas, real);
        let Said::Wants { revision, kinds } = heard(10, &hex(WANTS), &[]).unwrap() else {
            panic!("no wishes");
        };
        assert_eq!(revision, 2);
        assert_eq!(kinds, ["audio", "mpris-v2", "pointer"]);
        let Said::New { which, point, .. } = heard(3, &hex(NEW), &[file(0)]).unwrap() else {
            panic!("no picture");
        };
        assert_eq!((which, point), (1, 2));
        assert!(matches!(heard(5, &[], &[file(0)]), Ok(Said::Timeline(_))));
        assert!(matches!(heard(12, &hex(DONE), &[]), Ok(Said::Other)));
        // Its background color, and something new
        assert!(matches!(
            heard(9, &hex("0100000000000000"), &[]),
            Ok(Said::Other)
        ));
        assert!(matches!(heard(99, b"what?", &[file(0)]), Ok(Said::Other)));
    }

    #[test]
    fn takes_its_pictures() {
        let files = [(); 4].map(|()| file(16_777_216)); // the real ones were larger than promised too
        let Said::Pictures(all) = heard(2, &hex(PICTURES), &files).unwrap() else {
            panic!("no pictures");
        };
        let format = Format {
            fourcc: u32::from_le_bytes(*b"AB24"),
            modifier: 0x0300_0000_0060_6015,
            planes: 1,
        };
        assert_eq!((all.format, all.size), (format, (2560, 1440)));
        let each = all
            .each
            .iter()
            .map(|one| (one.stride, one.offset, one.size));
        assert_eq!(each.collect::<Vec<_>>(), [(10240, 0, 15_728_640); 4]);
    }

    #[test]
    fn knows_its_formats() {
        let (ab, xb) = (u32::from_le_bytes(*b"AB24"), u32::from_le_bytes(*b"XB24"));
        let list = |list: &[u32]| {
            let count = [u32::try_from(list.len()).unwrap()];
            let all = count.iter().chain(list);
            all.flat_map(|number| number.to_le_bytes())
                .collect::<Vec<_>>()
        };
        let formats = |codes: &[u32], counts: &[u32]| {
            let mut body = [list(codes), list(counts), 3u32.to_le_bytes().into()].concat();
            body.extend([7u64, 0, 8].iter().flat_map(|number| number.to_le_bytes()));
            body.extend(list(&[1, 1, 2]));
            body.extend([0; 40]); // which card it is, and so on
            heard(6, &body, &[])
        };
        let Said::Formats(all) = formats(&[ab, xb], &[2, 1]).unwrap() else {
            panic!("no formats");
        };
        let format = |fourcc, modifier, planes| Format {
            fourcc,
            modifier,
            planes,
        };
        assert_eq!(all, [format(ab, 7, 1), format(ab, 0, 1), format(xb, 8, 2)]);
        assert!(formats(&[ab, xb], &[2, 2]).is_err());
        assert!(formats(&[ab, xb], &[3]).is_err());
        assert!(formats(&[ab], &[u32::MAX]).is_err());
    }

    #[test]
    fn says_why_not() {
        let text = |text: &str| {
            let mut all = u32::try_from(text.len() + 1)
                .unwrap()
                .to_le_bytes()
                .to_vec();
            all.extend(text.as_bytes());
            all.resize(all.len() + 4 - text.len() % 4, 0);
            all
        };
        let why = |code: u16, body: &[u8]| match heard(code, body, &[]) {
            Ok(Said::No(why)) => why,
            Ok(Said::Refused(why)) => format!("refused: {why}"),
            other => format!("{other:?}"),
        };
        assert_eq!(why(4, &text("no card")), "no card");
        // Which versions it knows
        assert_eq!(
            why(8, &[&[0; 16], &text("too old")[..]].concat()),
            "too old"
        );
        // Which format it was, and what went wrong with it
        assert_eq!(
            why(7, &[&[0; 20], &text("too new")[..]].concat()),
            "refused: too new"
        );
        assert_eq!(
            why(4, &text(&format!("{}\nmore", "é".repeat(5000))))
                .chars()
                .count(),
            200
        );
        let mut not_done = hex(DONE);
        let status = 4 + 4 + 12 + 8 + 20 + 12;
        assert_eq!(
            not_done[status - 12..status],
            hex("020000000200000004000000")
        );
        not_done[status] = 3;
        assert_eq!(why(12, &not_done), "refused: ");
    }

    /// The real messages with one thing changed
    #[test]
    fn nonsense_is_an_error() {
        let files = |count: usize| (0..count).map(|_| file(16_777_216)).collect::<Vec<_>>();
        for (code, body, count) in [
            (1, READY, 0),
            (2, PICTURES, 4),
            (3, NEW, 1),
            (10, WANTS, 0),
            (11, CANVAS, 0),
            (12, DONE, 0),
        ] {
            let body = hex(body);
            assert!(heard(code, &body, &files(count)).is_ok(), "{code}");
            for length in 0..body.len() {
                let said = heard(code, &body[..length], &files(count));
                assert!(said.is_err(), "{code}, {length} bytes");
            }
            let longer = [&body[..], &[0; 4]].concat();
            assert!(heard(code, &longer, &files(count)).is_err(), "{code}");
        }
        assert!(heard(3, &hex(NEW), &[]).is_err());
        assert!(heard(3, &hex(NEW), &files(2)).is_err());
        assert!(heard(5, &[], &[]).is_err());
        assert!(heard(2, &hex(PICTURES), &files(3)).is_err());
        assert!(heard(2, &hex(PICTURES), &files(5)).is_err());
        assert!(heard(2, &hex(PICTURES), &files(20)).is_err());

        let pictures = |at: usize, number: u32| {
            let mut body = hex(PICTURES);
            body[at..at + 4].copy_from_slice(&number.to_le_bytes());
            heard(2, &body, &files(4))
        };
        let (count, planes, width, height) = (12, 28, 32, 36);
        let (stride, offset, size) = (44, 64, 84);
        assert!(pictures(stride, 10240).is_ok() && pictures(size, 15_728_640).is_ok());
        for (at, number) in [
            (count, 0),
            (count, 3),
            (count, u32::MAX),
            (planes, 2),
            (width, 0),
            (height, 0),
            (width, 2561), // more than a line has
            (height, 1537),
            (height, u32::MAX),
            (stride, 0),
            (stride, u32::MAX),
            (stride - 4, u32::MAX),
            (offset, 983_041 + 1024 * 10240),
            (size, 0),
            (size, 16_777_217), // more than the file has
            (size + 4, 1),
        ] {
            assert!(pictures(at, number).is_err(), "{number} at {at}");
        }
    }

    #[test]
    fn notices_that_it_is_gone() {
        let (us, player) = UnixStream::pair().unwrap();
        drop(player);
        assert!(listen(&us).is_err());
        let (us, player) = UnixStream::pair().unwrap();
        sendmsg(
            &player,
            &[IoSlice::new(&[1, 0, 3, 0])], // shorter than its own head
            &mut SendAncillaryBuffer::default(),
            SendFlags::empty(),
        )
        .unwrap();
        assert!(listen(&us).is_err());
    }

    /// These bytes are from a trial in Python, which the player understood.
    #[test]
    fn is_understood_by_the_player() {
        let format = Format {
            fourcc: u32::from_le_bytes(*b"AB24"),
            modifier: 0x0300_0000_0060_6015,
            planes: 1,
        };
        let kinds = ["pointer".to_string(), "audio".into()];
        for (say, bytes) in [
            (
                Say::Init {
                    settings: &[("fps", "60"), ("a", "ź")],
                    own: r#"{"b":1}"#,
                },
                "01003c00030000000a0000000200000004000000667073000300000036300000020000006100000003000000c5ba0000080000007b2262223a317d00",
            ),
            (
                Say::Change(&[("clock", "true")]),
                "020020000100000006000000636c6f636b000000050000007472756500000000",
            ),
            (Say::Play, "0300080000000000"),
            (Say::Pause, "0400080000000000"),
            (
                Say::Mouse((12.5, -1.0)),
                "0500180000004841000080bf000000000000000000000000",
            ),
            (
                Say::Heard {
                    revision: 7,
                    kinds: &kinds,
                },
                "0d0034000700000000000000000000000200000008000000706f696e7465720006000000617564696f0000000100000000000000",
            ),
            (
                Say::Size {
                    revision: 2,
                    canvas: 1,
                    size: (3440, 1935),
                    format,
                },
                "1100fc0001000000f0000000010000000b000000e400000001000000dc00000001000000040000000800000002000000000000000200000004000000080000000100000000000000030000000200000004000000700d00000400000002000000040000008f0700000500000002000000040000004142323406000000040000000800000015606000000000030700000002000000040000000100000008000000020000000400000004000000090000000200000004000000a10000000a0000000200000004000000010000000b0000000200000004000000040000000c0000000c00000004000000000000000d0000000c0000000400000000000000",
            ),
        ] {
            let (us, player) = UnixStream::pair().unwrap();
            super::say(&us, &say).unwrap();
            drop(us);
            let mut said = Vec::new();
            std::io::Read::read_to_end(&mut { player }, &mut said).unwrap();
            assert_eq!(said, hex(bytes));
        }
        let music = Say::Music {
            revision: 7,
            number: 3,
            sound: &[0.5, -0.5, 0.0, 1.0],
        };
        let bytes = music.bytes().unwrap();
        let end = 2 * 1600 + 2u64; // where the last of these samples is, counted from the start
        assert_eq!(bytes[..4], [14, 0, 80, 0]);
        assert_eq!(
            bytes[4..28],
            hex("070000000000000001000000000000000300000000000000")
        );
        assert_eq!(bytes[36..44], end.to_le_bytes());
        assert_eq!(
            bytes[44..],
            hex("80bb0000020000000200000000000000040000000000003f000000bf000000000000803f")
        );
    }

    #[test]
    fn nothing_is_too_long() {
        let long = "a".repeat(70_000);
        assert!(Say::Change(&[("text", &long)]).bytes().is_err());
    }

    #[test]
    fn covers_the_screen() {
        let most = (7680, 4320);
        for (canvas, screen, size) in [
            ((3840, 2160), (2560, 1440), (2560, 1440)),
            ((3840, 2160), (3440, 1440), (3440, 1935)),
            ((3440, 1440), (2560, 1440), (3440, 1440)),
            ((1920, 1080), (2560, 1440), (2560, 1440)),
            ((1000, 999), (1366, 768), (1366, 1365)), // rounded up
            ((3840, 2160), (15360, 1000), (7680, 4320)),
        ] {
            assert_eq!(
                cover(canvas, screen, most),
                size,
                "{canvas:?} on {screen:?}"
            );
        }
        let most = (4320, 7680);
        assert_eq!(cover((1080, 1920), (2560, 1440), most), (2560, 4552));
        assert_eq!(cover((1, 60000), (2560, 1440), most), (1, 7680));
        let huge = (u32::MAX, u32::MAX);
        assert_eq!(cover(huge, huge, huge), huge);
    }
}
