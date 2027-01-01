// SPDX-License-Identifier: GPL-3.0-only

//! A long job beside the wallpaper. It tells how far it is, rests while something else needs the PC, and ends when nobody wants
//! it any more. The window can be closed meanwhile, it follows over the settings.

use std::{
    fmt,
    os::unix::net::UnixStream,
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use cosmic_config::{Config, ConfigGet, ConfigSet};
use kosmicengine::{Making, Wallpaper};
use rustix::process::{Pid, Signal, kill_process};

use crate::screen::Screen;

/// How often it looks whether it should go on
pub const STEP: Duration = Duration::from_millis(500);

/// Nobody wants it any more. That is no problem that someone has to hear of.
#[derive(Debug)]
pub struct Stopped;

impl fmt::Display for Stopped {
    fn fmt(&self, to: &mut fmt::Formatter) -> fmt::Result {
        to.write_str("It was stopped")
    }
}

impl std::error::Error for Stopped {}

pub struct Job {
    pub config: Config,
    /// Of the wallpaper
    pub id: String,
    pub screen: Screen,
    /// Nobody rings it, but the screen wants to have one.
    bell: (UnixStream, UnixStream),
    /// From 0 to 1
    done: f64,
    /// See `Making`
    pub frames: Option<(f32, f32)>,
    /// For how long already, without pauses
    pub worked: Duration,
    /// Until when that is counted
    last: Instant,
    told: Option<Making>,
    /// These programs rest when it does.
    pub helpers: Vec<Pid>,
}

impl Job {
    pub fn new(id: &str) -> Result<Self> {
        let config = crate::config()?;
        let now = config.get::<Option<Making>>("making").ok().flatten();
        ensure!(
            !now.is_some_and(|now| now.goes_on() && now.process != std::process::id()),
            "The AI works on another wallpaper right now"
        );
        let mut job = Self {
            config,
            id: id.into(),
            screen: Screen::new()?,
            bell: UnixStream::pair()?,
            done: 0.0,
            frames: None,
            worked: Duration::ZERO,
            last: Instant::now(),
            told: None,
            helpers: Vec::new(),
        };
        job.tell(None)?;
        Ok(job)
    }

    /// Says how far it is, if that is news.
    pub fn tell(&mut self, problem: Option<String>) -> Result<()> {
        let left = self.worked.as_secs_f64() * (1.0 - self.done) / self.done / 60.0;
        let new = Making {
            id: self.id.clone(),
            done: (self.done * 100.0).floor() as f32 / 100.0,
            left: (self.worked > Duration::from_secs(20) && left.is_finite())
                .then_some(left.ceil() as u32),
            frames: self.frames,
            process: std::process::id(),
            problem,
            ..Making::default()
        };
        if self.told.as_ref() != Some(&new) {
            self.config.set("making", Some(&new))?;
            self.told = Some(new);
        }
        Ok(())
    }

    /// It is ready, or there is a reason why there was nothing to do.
    pub fn end(&self, note: Option<String>) -> Result<()> {
        let end = note.map(|note| Making {
            id: self.id.clone(),
            process: std::process::id(),
            note: Some(note),
            ..Making::default()
        });
        Ok(self.config.set("making", end)?)
    }

    /// The window takes the job out of the settings to stop it. Without its wallpaper there is nothing to do either.
    fn wanted(&self) -> bool {
        let making = self.config.get::<Option<Making>>("making");
        making.is_ok_and(|now| now.is_some_and(|now| now.process == std::process::id()))
            && self.wallpaper().is_ok()
    }

    pub fn wallpaper(&self) -> Result<Wallpaper> {
        let list = self.config.get::<Vec<Wallpaper>>("list")?;
        (list.into_iter().find(|wallpaper| wallpaper.id == self.id))
            .context("There is no such wallpaper")
    }

    pub fn done(&self) -> f64 {
        self.done
    }

    /// To be asked again and again. Says how far it is, and waits as long as it should rest.
    pub fn go_on(&mut self, done: f64) -> Result<()> {
        if self.last.elapsed() < STEP {
            return Ok(());
        }
        self.wait(done, Duration::ZERO)
    }

    /// The same, but it waits for so long in any case.
    pub fn wait(&mut self, done: f64, mut time: Duration) -> Result<()> {
        self.done = done;
        let mut rests = false;
        loop {
            self.screen.wait(&self.bell.0, Some(time))?;
            if !rests {
                self.worked += self.last.elapsed();
            }
            self.last = Instant::now();
            if !self.wanted() {
                bail!(Stopped);
            }
            self.tell(None)?;
            let now = crate::rests(&self.screen);
            if now != rests {
                let signal = if now { Signal::STOP } else { Signal::CONT };
                for helper in &self.helpers {
                    kill_process(*helper, signal)?;
                }
            }
            if !now {
                return Ok(());
            }
            rests = now;
            time = STEP;
        }
    }
}

/// Does the same with all of them, on all processors at once.
pub fn at_once<T: Sync, R: Send>(all: &[T], work: impl Fn(&T) -> R + Sync) -> Vec<R> {
    let threads = thread::available_parallelism().map_or(4, usize::from);
    let some = all.len().div_ceil(threads).max(1);
    thread::scope(|scope| {
        let work = &work;
        let parts: Vec<_> = (all.chunks(some))
            .map(|some| scope.spawn(move || some.iter().map(work).collect::<Vec<R>>()))
            .collect();
        let end = |part: thread::ScopedJoinHandle<Vec<R>>| match part.join() {
            Ok(done) => done,
            Err(panic) => std::panic::resume_unwind(panic),
        };
        parts.into_iter().flat_map(end).collect()
    })
}
