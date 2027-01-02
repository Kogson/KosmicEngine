// SPDX-License-Identifier: GPL-3.0-only

//! Hears what the PC plays, for scenes that move with it. Nothing of it is kept.

use std::{
    io::{self, Read},
    os::{fd::AsFd, unix::net::UnixStream},
    process::{Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::Duration,
};

use anyhow::{Context, Result};
use gst::prelude::*;
use rustix::event::{PollFd, PollFlags};

use crate::{
    scene::until,
    talk::{RATE, STEP},
};

/// Samples that a scene gets at once, for both ears together. Every next piece has [`STEP`] new ones for each ear.
const PIECE: usize = 4096 * 2;
const NEW: usize = STEP as usize * 2;
/// Nothing came for so long: the output sleeps, because nothing plays.
const SILENCE: Duration = Duration::from_millis(100);
/// So many silent pieces follow. Without them the scene would stop at the last sound.
const SILENT: usize = 10;
/// A sound server may start again, after an update for example.
const TRY_AGAIN: Duration = Duration::from_secs(10);

/// Whoever listens. It ends with this.
pub struct Sound(#[expect(dead_code)] UnixStream);

/// `heard` gets a piece 30 times a second while something plays.
pub fn listen(mut heard: impl FnMut(&[f32]) + Send + 'static) -> Result<Sound> {
    let (enough, ours) = UnixStream::pair()?;
    thread::spawn(move || {
        static TOLD: AtomicBool = AtomicBool::new(false);
        loop {
            let told = TOLD.load(Ordering::Relaxed);
            let done = program(told, &ours, &mut heard);
            if done.is_ok_and(|enough| enough) {
                return;
            }
            TOLD.store(true, Ordering::Relaxed);
            let mut enough = [PollFd::new(&ours, PollFlags::IN)];
            let waited = until(&mut enough, Some(TRY_AGAIN));
            if waited.is_err() || !enough[0].revents().is_empty() {
                return;
            }
        }
    });
    Ok(Sound(enough))
}

/// [`record`] in a program of its own: while the output sleeps, GStreamer 1.24 can't end a recording, and it would stay in
/// the list of who listens until the next sound.
fn program(quiet: bool, enough: &UnixStream, heard: &mut impl FnMut(&[f32])) -> Result<bool> {
    let mut program = Command::new("/proc/self/exe")
        .arg("--hear")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(if quiet {
            Stdio::null()
        } else {
            Stdio::inherit()
        })
        .spawn()?;
    let from = program.stdout.take().context("It has no way to talk")?;
    let done = hear(from, enough, heard);
    let _ = program.kill();
    let _ = program.wait();
    done
}

/// Until nobody wants to hear more. Without that, nothing can come anymore.
fn hear(
    mut from: impl Read + AsFd,
    enough: &UnixStream,
    heard: &mut impl FnMut(&[f32]),
) -> Result<bool> {
    let mut sound = vec![0.0; PIECE];
    let mut part = Vec::new(); // of a sample
    let mut silent = 0;
    loop {
        let mut news = [
            PollFd::new(enough, PollFlags::IN),
            PollFd::new(&from, PollFlags::IN),
        ];
        until(&mut news, (silent < SILENT).then_some(SILENCE))?;
        let [enough, more] = news.map(|one| !one.revents().is_empty());
        if enough {
            return Ok(true);
        }
        if more {
            silent = 0;
            let mut new = [0; 1 << 14];
            let count = from.read(&mut new)?;
            if count == 0 {
                return Ok(false);
            }
            part.extend(&new[..count]);
            let (samples, rest) = part.as_chunks::<4>();
            sound.extend(samples.iter().map(|sample| f32::from_le_bytes(*sample)));
            part = rest.to_vec();
        } else {
            silent += 1;
            sound.resize(PIECE + NEW, 0.0);
        }
        while sound.len() >= PIECE + NEW {
            sound.drain(..NEW);
            heard(&sound[..PIECE]);
        }
    }
}

/// Writes what the PC plays to stdout, until nobody holds stdin.
pub fn record() -> Result<()> {
    thread::spawn(|| {
        let _ = io::stdin().read(&mut [0]);
        std::process::exit(0);
    });
    gst::init()?;
    // What goes out, wherever that is now: anything else could be a microphone. Passive, or the output would never sleep, and
    // headphones without a wire would lose their battery.
    let pipeline = gst::parse::launch(&format!(
        "pulsesrc client-name=KosmicEngine device=@DEFAULT_MONITOR@ latency-time={} provide-clock=false \
         stream-properties=props,node.passive=(string)true ! audioconvert ! audioresample ! \
         audio/x-raw, format=F32LE, layout=interleaved, rate={RATE}, channels=2 ! fdsink",
        1_000_000 * u64::from(STEP) / u64::from(RATE)
    ))?;
    let bus = pipeline.bus().context("The pipeline has no bus")?;
    let _ = pipeline.set_state(gst::State::Playing); // if that fails, the reason comes too
    for message in bus.iter_timed(None) {
        if let gst::MessageView::Error(err) = message.view() {
            eprintln!("Scenes can't hear music right now: {}", err.error());
            std::process::exit(1); // at once, see `program`
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    /// What a scene gets of this sound, and whether it had enough. If not, the program with the sound ended.
    fn pieces(sound: &[f32], enough: Option<Duration>) -> (Vec<Vec<f32>>, bool) {
        let (mut program, from) = UnixStream::pair().unwrap();
        let (scene, ours) = UnixStream::pair().unwrap();
        let sound: Vec<u8> = (sound.iter())
            .flat_map(|sample| sample.to_le_bytes())
            .collect();
        let writes = thread::spawn(move || {
            for part in sound.chunks(2801) {
                let _ = program.write_all(part);
            }
            if let Some(time) = enough {
                thread::sleep(time);
                drop(scene);
                thread::sleep(SILENCE * 2);
                return None;
            }
            Some(scene)
        });
        let mut pieces = Vec::new();
        let done = hear(from, &ours, &mut |piece| pieces.push(piece.to_vec()));
        let _ = writes.join();
        (pieces, done.unwrap())
    }

    #[test]
    fn windows_overlap() {
        let sound: Vec<f32> = (1..=NEW as u16 * 4).map(f32::from).collect();
        let (pieces, enough) = pieces(&sound, None);
        assert!(!enough); // so it tries again
        assert_eq!(pieces.len(), 4);
        for (which, piece) in pieces.iter().enumerate() {
            let end = NEW * (which + 1);
            let start = end.saturating_sub(PIECE);
            assert_eq!(piece.len(), PIECE);
            let (before, heard) = piece.split_at(PIECE - (end - start));
            assert!(before.iter().all(|sample| *sample == 0.0)); // it just began to listen
            assert_eq!(heard, &sound[start..end]);
        }
    }

    #[test]
    fn music_ends_with_silence() {
        let loud = vec![0.5; NEW * 3 + 100];
        let (pieces, enough) = pieces(&loud, Some(SILENCE * (SILENT as u32 + 3)));
        assert!(enough);
        assert_eq!(pieces.len(), 3 + SILENT); // and then it sleeps
        assert!(pieces[2].contains(&0.5));
        assert!(pieces[3 + SILENT - 1].iter().all(|sample| *sample == 0.0));
    }
}
