// SPDX-License-Identifier: GPL-3.0-only

//! The wallpaper service: shows a wallpaper behind the windows, and goes on to the next one when its time is over.

mod artist;
mod colors;
mod improve;
mod job;
mod loops;
mod mouse;
mod player;
mod read;
mod scene;
mod screen;
mod smooth;
mod sound;
mod talk;
mod ways;

use std::{
    collections::{BTreeMap, HashSet},
    io::Write,
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    process::Command,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use cosmic_config::{Config, ConfigSet, CosmicConfigEntry};

use gst_gl_wayland::GLDisplayWayland;
use kosmicengine::{
    CONFIG, Graphics, Missing, Settings, Wallpaper,
    background::{self, Background},
    cosmic, cosmic_shows, folder, login,
};
use player::{Begin, Player};
use screen::Screen;

/// The last change of a look is so long ago when COSMIC gets a picture with it. Someone may still move a slider.
const STILL_AFTER: Duration = Duration::from_secs(1);
/// The same for the copy with the loop fade, which takes longer to make
const COPY_AFTER: Duration = Duration::from_secs(3);
/// A window is fullscreen for so long when it gets the graphics card's memory that the wallpaper has.
const LET_GO_AFTER: Duration = Duration::from_secs(10);
const POWER: &str = "/sys/class/power_supply";
/// The same wallpaper with another look
const QUICK_FADE: Duration = Duration::from_millis(200);
/// How often to look whether the PC runs on its battery. Nobody tells us.
const LOOK_AT_BATTERY: Duration = Duration::from_secs(20);

fn main() -> Result<()> {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    match &arguments.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        [] => serve(),
        ["--restore"] => restore(),
        // Only some have a login screen that shows it.
        ["--login"] if !Path::new(login::FOLDER).is_dir() => Ok(()),
        ["--login"] => Ok(login::leave(
            read(&config()?),
            Path::new(login::FOLDER),
            &cosmic_shows(),
            login::assets(&std::env::home_dir().unwrap_or_default()).as_deref(),
        )?),
        ["--picture", file, to] => {
            let (file, to) = (Path::new(file), Path::new(to));
            if kosmicengine::is_scene(file) {
                let opening = player::photo(file, &BTreeMap::new(), to)?;
                println!("moving {opening:.1}");
            } else {
                let moving = player::picture(file, to)?;
                println!("{}", if moving { "moving" } else { "still" });
            }
            Ok(())
        }
        ["--still", id, width, height] => still(id, (width.parse()?, height.parse()?)),
        ["--seamless", file] => {
            println!("{}", read::loops(Path::new(file))?);
            Ok(())
        }
        ["--read", file] => {
            println!("{}", read::tell(Path::new(file))?);
            Ok(())
        }
        ["--loop", id, width, height] => loops::make(id, (width.parse()?, height.parse()?)),
        ["--film", gif, to] => player::film(Path::new(gif), Path::new(to)),
        ["--improve", id] => improve::make(id),
        ["--hear"] => sound::record(),
        ["--play", files @ ..] if !files.is_empty() => play(files),
        _ => bail!(
            "Usage: kosmicengine [--restore | --login | --picture FILE OUT.jpg | --still ID WIDTH HEIGHT | --seamless FILE | --read FILE | --film GIF OUT.webm | --loop ID WIDTH HEIGHT | --improve ID | --hear | --play FILE...]"
        ),
    }
}

/// Says when the next wallpaper comes.
struct Clock {
    every: Duration,
    last: Duration,
}

impl Clock {
    fn new(minutes: u32) -> Self {
        Self {
            every: minute() * minutes.max(1),
            last: Duration::ZERO,
        }
    }

    /// `awake` is how long this program runs already. Nobody wants a change in the middle of a game.
    fn due(&mut self, awake: Duration, fullscreen: bool) -> bool {
        let due = !fullscreen && self.left(awake).is_zero();
        if due {
            self.last = awake;
        }
        due
    }

    fn left(&self, awake: Duration) -> Duration {
        (self.last + self.every).saturating_sub(awake)
    }
}

/// Shorter for trying it out
fn minute() -> Duration {
    let seconds = std::env::var("KOSMICENGINE_MINUTE").ok();
    Duration::from_secs(seconds.and_then(|text| text.parse().ok()).unwrap_or(60))
}

/// Makes the next wallpaper that is not known to be broken the current one. Tells which one, if there is one.
fn go_on(
    config: &Config,
    settings: &Settings,
    id: &str,
    broken: &HashSet<String>,
) -> Result<Option<String>> {
    let Some((next, round)) = settings.next(id, broken) else {
        return Ok(None);
    };
    if settings.shuffle {
        config.set("round", round)?;
    }
    config.set("current", next.clone())?;
    Ok(Some(next))
}

/// Gives the memory of old players back to the system. The C library keeps up to 13 MB of each for later.
fn give_back() {
    #[cfg(target_env = "gnu")]
    {
        unsafe extern "C" {
            safe fn malloc_trim(keep: usize) -> i32;
        }
        malloc_trim(0);
    }
}

/// Every picture goes back and forth between threads about 30 times. With a busy processor each time was a wait, and only a
/// quarter of the pictures came. A shorter time slice gives each thread its turn sooner, not more of the processor. The
/// threads and programs that start later get it too.
fn hurry() {
    const SLICE: u64 = 100_000; // nanoseconds, the shortest that Linux takes
    let size = size_of::<libc::sched_attr>() as libc::c_uint;
    // SAFETY: it only has numbers, and that is what Linux writes there and reads. `size` is its size.
    unsafe {
        let mut how: libc::sched_attr = std::mem::zeroed();
        if libc::syscall(libc::SYS_sched_getattr, 0, &mut how, size, 0) == 0 {
            how.sched_runtime = SLICE; // before Linux 6.12 this changes nothing
            libc::syscall(libc::SYS_sched_setattr, 0, &how, 0);
        }
    }
}

/// What is behind the windows right now
struct Stage {
    // These end in this order: the players draw with the display, and that uses the connection of the screen.
    /// One for each screen
    players: Vec<Player>,
    /// When they came
    since: Instant,
    coming: Option<Coming>,
    display: GLDisplayWayland,
    screen: Screen,
    bell: UnixStream,
    ringer: UnixStream,
    /// It rang during a fade.
    rang: bool,
    graphics: Graphics,
    /// What plays instead of the video, with its loop fade in it, and where in the video it starts
    copy: Option<(PathBuf, gst::ClockTime)>,
    /// The names of copies that could not be made or played
    failed: Arc<Mutex<HashSet<String>>>,
    /// The graphics card's decoders, while the processor has to do it
    ranks: Vec<(gst::ElementFactory, gst::Rank)>,
    /// Why a scene only shows its picture
    lacks: Option<Missing>,
}

/// A scene takes seconds until it can be seen. Meanwhile everything goes on.
struct Coming {
    wallpaper: Wallpaper,
    players: Vec<Player>,
    /// How it appears
    fade: Duration,
}

impl Stage {
    fn new() -> Result<Self> {
        gst::init()?;
        let (bell, ringer) = UnixStream::pair()?;
        let screen = Screen::new()?;
        Ok(Self {
            players: Vec::new(),
            since: Instant::now(),
            coming: None,
            // SAFETY: see the order above.
            display: unsafe { player::display(screen.connection()) }?,
            screen,
            bell,
            ringer,
            rang: false,
            graphics: Graphics::default(),
            copy: None,
            failed: Arc::default(),
            ranks: Vec::new(),
            lacks: None,
        })
    }

    /// What was wanted last: it comes, or is `shown` already.
    fn newest<'a>(&'a self, shown: &'a Option<Wallpaper>) -> Option<&'a Wallpaper> {
        let coming = self.coming.as_ref().map(|coming| &coming.wallpaper);
        coming.or(shown.as_ref())
    }

    /// Its players
    fn newest_players(&self) -> &[Player] {
        (self.coming.as_ref()).map_or(&self.players, |coming| &coming.players)
    }

    /// Nothing plays any more.
    fn clear(&mut self) {
        self.coming = None;
        self.players.clear();
    }

    /// Whether this is a scene, and something that it needs is not there
    fn lacks(&mut self, wallpaper: &Wallpaper) -> bool {
        let missing = wallpaper.is_scene().then(kosmicengine::missing).flatten();
        if let Some(missing) = missing
            && self.lacks != Some(missing)
        {
            eprintln!("{} only shows its picture: {missing}", wallpaper.name);
        }
        self.lacks = missing;
        missing.is_some()
    }

    /// `from` gets the old player of each screen.
    fn start(
        &mut self,
        wallpaper: &Wallpaper,
        from: impl Fn(Option<&Player>) -> Begin,
    ) -> Result<Vec<Player>> {
        player::decode_with(self.graphics.processor, &mut self.ranks);
        self.screen.show(true)?;
        self.copy = self.copy_of(wallpaper);
        let players = self.open(wallpaper, &from);
        if players.is_err() && self.give_up(wallpaper) {
            return self.open(wallpaper, &from);
        }
        players
    }

    fn open(
        &self,
        wallpaper: &Wallpaper,
        from: &dyn Fn(Option<&Player>) -> Begin,
    ) -> Result<Vec<Player>> {
        (self.screen.surfaces()?.iter().enumerate())
            .map(|(which, target)| {
                let ringer = self.ringer.try_clone()?;
                Player::start(
                    wallpaper,
                    self.copy.as_ref(),
                    &self.graphics,
                    from(self.newest_players().get(which)),
                    target,
                    &self.display,
                    ringer,
                )
            })
            .collect()
    }

    /// What covers every screen, in pixels
    fn size(&self) -> Option<(u32, u32)> {
        let screens = self.screen.surfaces().ok()?;
        let size =
            |one: fn(&(u32, u32)) -> u32| screens.iter().map(|screen| one(&screen.size)).max();
        Some((size(|size| size.0)?, size(|size| size.1)?))
    }

    /// The copy is H.265, which takes the processor longer than two videos.
    fn copy_of(&self, wallpaper: &Wallpaper) -> Option<(PathBuf, gst::ClockTime)> {
        let size = self.size().filter(|_| !self.graphics.processor)?;
        loops::find(wallpaper, size)
    }

    /// Goes on without the copy that plays now. Tells whether there was one, then the video itself may still play.
    fn give_up(&mut self, wallpaper: &Wallpaper) -> bool {
        let Some((copy, _)) = self.copy.take() else {
            return false;
        };
        let _ = std::fs::remove_file(copy);
        let name = self.size().and_then(|size| loops::name(wallpaper, size));
        self.failed.lock().unwrap().extend(name);
        true
    }

    /// Whether its copy came, or belongs to another fade now
    fn outdated(&self, wallpaper: &Wallpaper) -> bool {
        !self.players.is_empty() && self.copy != self.copy_of(wallpaper)
    }

    /// Fades to these, over the ones that play now. Nothing new: the old ones fade away.
    fn fade_to(&mut self, new: Vec<Player>, time: Duration) -> Result<()> {
        let start = Instant::now();
        let appear = !new.is_empty();
        while (appear || !self.players.is_empty()) && start.elapsed() < time {
            let visible = start.elapsed().as_secs_f32() / time.as_secs_f32();
            if appear {
                new.iter().for_each(|player| player.fade(visible));
            } else {
                (self.players.iter()).for_each(|player| player.fade(1.0 - visible));
            }
            // What rings now is still there afterwards, because the settings are read again then.
            self.rang |= self
                .screen
                .wait(&self.bell, Some(Duration::from_millis(16)))?;
        }
        new.iter().for_each(Player::settle);
        self.players = new;
        self.since = Instant::now();
        give_back();
        Ok(())
    }

    fn failed(&self) -> bool {
        self.players.iter().any(Player::failed)
    }

    /// Tells whether the settings may have changed or a video broke.
    fn wait(&mut self, time: Option<Duration>) -> Result<bool> {
        if !std::mem::take(&mut self.rang) {
            return self.screen.wait(&self.bell, time);
        }
        Ok(true)
    }

    /// After a screen came or went, all of them get the video again. Tells whether that happened.
    fn follow_screens(&mut self, wallpaper: &Wallpaper) -> Result<bool> {
        let changed = self.screen.changed();
        if changed {
            self.clear();
            self.screen.renew()?;
            // A scene comes later, like always when nothing plays.
            if !wallpaper.is_scene() {
                self.players = self.start(wallpaper, |_| Begin::Picture)?;
                self.players.iter().for_each(Player::settle);
            }
        }
        Ok(changed)
    }
}

/// Whether all of them can be seen now. If not, this tells when to ask again.
fn ready(players: &mut [Player]) -> Result<Option<Duration>> {
    let left: Result<Vec<_>> = players.iter_mut().map(Player::ready).collect();
    Ok(left?.into_iter().flatten().min())
}

/// For trying out: plays the files one after the other, each for 3 seconds, and stays at the last.
fn play(files: &[&str]) -> Result<()> {
    let mut stage = Stage::new()?;
    let mut wallpaper = Wallpaper {
        moving: true,
        ..Wallpaper::default()
    };
    for file in files {
        wallpaper.file = file.to_string();
        let mut new = stage.start(&wallpaper, |_| Begin::Start)?;
        while let Some(time) = ready(&mut new)? {
            stage.wait(Some(time))?;
        }
        stage.fade_to(new, Duration::from_secs(1))?;
        let shown = Instant::now();
        while let Some(rest) = Duration::from_secs(3).checked_sub(shown.elapsed()) {
            stage.wait(Some(rest))?;
        }
    }
    while !stage.failed() {
        stage.wait(None)?;
        stage.follow_screens(&wallpaper)?;
    }
    Ok(())
}

fn config() -> Result<Config> {
    Ok(Config::new(CONFIG, Settings::VERSION)?)
}

/// What can't be read counts as not set.
fn read(config: &Config) -> Settings {
    (Settings::get_entry(config).unwrap_or_else(|(_, settings)| settings)).clamped()
}

/// Whether a battery of this PC is running down. Mice and headsets have one too, but that one counts as a `Device`.
fn on_battery(supplies: &Path) -> bool {
    let supplies = std::fs::read_dir(supplies).into_iter().flatten().flatten();
    supplies.into_iter().any(|supply| {
        let says = |name: &str, text: &str| {
            std::fs::read_to_string(supply.path().join(name)).is_ok_and(|now| now.trim() == text)
        };
        says("type", "Battery") && says("status", "Discharging") && !says("scope", "Device")
    })
}

/// Something fullscreen needs the PC for itself, and a battery should last.
fn rests(screen: &Screen) -> bool {
    screen.fullscreen() || on_battery(Path::new(POWER))
}

fn serve() -> Result<()> {
    if !screen::find_desktop() {
        // No error: `kosmicengine.path` starts it again when there is one.
        println!("There is no desktop to show a wallpaper on");
        return Ok(());
    }
    hurry();
    let config = config()?;
    let settings = read(&config);
    // Before anything slow, because Kosmic's themes take their colors from that picture.
    if let Some(now) = settings.shown().filter(|_| settings.on)
        && let Err(err) = login::take_back(&now.picture(), &cosmic_shows())
    {
        eprintln!("COSMIC's note about the wallpaper stays as it is: {err}");
    }
    gst::init()?;
    if !settings.graphics.processor {
        std::thread::spawn(player::load_decoders);
    }
    let mut stage = Stage::new()?;
    let ringer = stage.ringer.try_clone()?;
    ringer.set_nonblocking(true)?; // when it is full, it rings already
    let _watch = config.watch(move |_, _| {
        let _ = (&ringer).write(&[1]);
    })?;
    let before = folder().join("before.ron");

    let start = Instant::now();
    let mut settings = read(&config);
    let mut clock = Clock::new(settings.minutes);
    let mut broken = HashSet::new();
    let mut shown: Option<Wallpaper> = None;
    let mut first = true;
    let mut chosen = None; // by this program, not by a click
    let mut by_itself = false; // whether the current one was
    let mut paused = None; // not known for new players
    let mut below = Below::default();
    let mut copies = Copies::default();
    let mut fullscreen_since = None;
    loop {
        let mut failed = None;
        if stage.newest(&shown) != shown.as_ref()
            && let Some(now) = &shown
            && settings.shown() == Some(now)
        {
            // Back to the one that is still there. Both may use the same scene, and it did what the other one wanted.
            stage.coming = None;
            for player in &stage.players {
                player.change(now, &settings.graphics);
            }
        }
        if !settings.on || settings.shown().is_none() {
            stage.coming = None;
            if shown.take().is_some() || before.exists() {
                background::bring_back(&cosmic(), &before)?;
                stage.fade_to(Vec::new(), Duration::from_secs_f32(settings.graphics.fade))?;
                stage.screen.show(false)?;
            }
        } else if let Some(wanted) = settings.shown()
            && !broken.contains(&wanted.id)
            && (stage.newest(&shown) != Some(wanted)
                || stage.graphics != settings.graphics
                || stage.outdated(wanted))
        {
            let other = (stage.newest(&shown)).is_none_or(|now| now.id != wanted.id);
            match show(
                &mut stage,
                wanted,
                &mut shown,
                settings.graphics,
                &before,
                by_itself,
            ) {
                Ok(()) => {
                    paused = None;
                    if other {
                        clock.last = start.elapsed();
                    }
                }
                Err(err) => failed = Some((wanted.clone(), err)),
            }
        }
        let mut soon = None;
        if let Some(coming) = &mut stage.coming {
            match ready(&mut coming.players) {
                Ok(None) => {
                    if shown
                        .as_ref()
                        .is_none_or(|now| now.id != coming.wallpaper.id)
                    {
                        clock.last = start.elapsed();
                    }
                    arrive(&mut stage, &mut shown, &before)?;
                    paused = None;
                }
                Ok(time) => soon = time,
                Err(err) => {
                    failed = Some((coming.wallpaper.clone(), err));
                    stage.coming = None;
                }
            }
        }
        if first
            && let Some(now) = &shown
            && !(stage.players.is_empty() && now.needs_player())
        {
            first = false;
            let time = start.elapsed().as_secs_f32();
            println!("{} is there after {time:.1} s", now.name);
        }

        let fullscreen = stage.screen.fullscreen();
        let graphics = &settings.graphics;
        let pause = graphics.pause_fullscreen && fullscreen
            || graphics.pause_maximized && stage.screen.maximized()
            || graphics.pause_battery && on_battery(Path::new(POWER));
        if paused != Some(pause) {
            paused = Some(pause);
            stage.players.iter().for_each(|player| player.pause(pause));
        }
        let awake = start.elapsed();
        // shortcut: with more screens the others still show it, so there it only pauses.
        let others = stage.screen.surfaces().is_ok_and(|all| all.len() > 1);
        let mut let_go = None;
        if !(fullscreen && graphics.pause_fullscreen) || others {
            fullscreen_since = None;
        } else {
            let since = *fullscreen_since.get_or_insert(awake);
            let left = (since + LET_GO_AFTER).saturating_sub(awake);
            if stage.newest_players().is_empty() {
                // There is nothing to let go.
            } else if left.is_zero() {
                stage.clear();
                give_back();
            } else {
                let_go = Some(left);
            }
        }
        if fullscreen_since.is_none()
            && stage.newest_players().is_empty()
            && failed.is_none()
            && let Some(now) = &shown
            && now.needs_player()
            && !broken.contains(&now.id)
            && !stage.lacks(now)
            && stage
                .screen
                .surfaces()
                .is_ok_and(|screens| !screens.is_empty())
        {
            // Like after logging in: COSMIC's picture starts to move.
            match stage.start(now, |_| Begin::Picture) {
                Ok(players) if now.is_scene() => {
                    stage.coming = Some(Coming {
                        wallpaper: now.clone(),
                        players,
                        fade: QUICK_FADE,
                    });
                    continue;
                }
                Ok(players) => {
                    stage.fade_to(players, QUICK_FADE)?;
                    paused = None;
                    continue;
                }
                Err(err) => failed = Some((now.clone(), err)),
            }
        }
        if let Some((wallpaper, err)) = failed {
            eprintln!("{} is skipped: {err:#}", wallpaper.name);
            broken.insert(wallpaper.id.clone());
            chosen = go_on(&config, &settings, &wallpaper.id, &broken)?;
        }
        let on = settings.on && settings.shown().is_some();
        if on && clock.due(awake, fullscreen) {
            // What did not work may work now, for example after the PC slept.
            broken.clear();
            let now = settings.shown().map_or("", |now| &now.id);
            chosen = go_on(&config, &settings, now, &broken)?;
            if chosen.is_none() && stage.newest_players().is_empty() {
                continue;
            }
        }
        // Without this, an overdue change would make it spin until the game is over.
        let left = clock.left(awake);
        let mut time = (on && !left.is_zero()).then_some(left);
        if let Some(now) = &shown {
            let below = below.follow(now, awake, &stage);
            let copies = copies.follow(now, awake, &stage);
            for (soon, problem) in [
                (below, "COSMIC's picture stays as it was"),
                (copies, "The loop fade gets no copy"),
            ] {
                match soon {
                    Ok(soon) => time = time.into_iter().chain(soon).min(),
                    Err(err) => eprintln!("{problem}: {err:#}"),
                }
            }
        }
        time = time.into_iter().chain(let_go).chain(soon).min();
        if on && settings.graphics.pause_battery {
            time = Some(time.map_or(LOOK_AT_BATTERY, |time| time.min(LOOK_AT_BATTERY)));
        }
        if stage.wait(time)? {
            let new = read(&config);
            if new.minutes != settings.minutes {
                clock.every = minute() * new.minutes.max(1);
            }
            if new.list != settings.list
                || new.on != settings.on
                || new.graphics != settings.graphics
            {
                broken.clear();
            }
            if new.current != settings.current {
                by_itself = chosen.take().as_ref() == Some(&new.current);
                if !by_itself {
                    broken.remove(&new.current); // a click gives it another try
                }
            }
            settings = new;
        }
        if let Some(now) = &shown {
            if stage.failed() {
                // What ran for a minute is not broken. It only starts again, for example after the PC slept.
                let ran = stage.since.elapsed() > minute();
                if !ran && !stage.give_up(now) {
                    broken.insert(now.id.clone());
                    if settings.shown().is_some_and(|wanted| wanted.id == now.id) {
                        chosen = go_on(&config, &settings, &now.id, &broken)?;
                    }
                }
                stage.clear();
                shown = None;
            } else if now.needs_player() && stage.follow_screens(now)? {
                paused = None;
            }
        }
    }
}

/// Makes the picture with the look that COSMIC shows below this wallpaper. The service lets another process do that: what
/// the graphics card needs for it would stay with the service.
fn still(id: &str, screen: (u32, u32)) -> Result<()> {
    let settings = read(&config()?);
    let wallpaper = settings.list.iter().find(|wallpaper| wallpaper.id == id);
    let wallpaper = wallpaper.context("There is no such wallpaper")?;
    let Some(to) = wallpaper.still() else {
        return Ok(());
    };
    let new = to.with_extension("new");
    player::still(wallpaper, screen, &new)?;
    Ok(std::fs::rename(new, to)?)
}

/// Keeps COSMIC's picture below the wallpaper like the wallpaper: after logging in it is all there is until the video plays.
#[derive(Default)]
struct Below {
    shown: Option<PathBuf>,
    wanted: Option<PathBuf>,
    /// When it was wanted first
    since: Duration,
    asked: bool,
    /// There is only one at a time. That of a scene takes seconds.
    busy: Arc<AtomicBool>,
}

impl Below {
    /// Tells when to come back.
    fn follow(
        &mut self,
        now: &Wallpaper,
        awake: Duration,
        stage: &Stage,
    ) -> Result<Option<Duration>> {
        let (wanted, picture) = (now.still(), now.picture());
        if self.wanted != wanted {
            (self.since, self.asked) = (awake, false);
            self.wanted = wanted;
        }
        if self.wanted.as_ref().is_none_or(|wanted| *wanted == picture) {
            if self.shown.as_ref() != Some(&picture) {
                Background::of(&picture).apply(&cosmic())?;
                forget_others(&picture)?;
                self.shown = Some(picture);
            }
            return Ok(None);
        }
        let left = (self.since + STILL_AFTER).saturating_sub(awake);
        // shortcut: for the first screen. Others of another shape show a bit more or less until the video plays.
        let screen = stage.screen.surfaces()?.first().map(|target| target.size);
        if self.asked || self.busy.load(Ordering::Relaxed) {
            return Ok(None);
        }
        if !left.is_zero() {
            return Ok(Some(left));
        }
        if let Some((width, height)) = screen {
            self.asked = true;
            let mut ringer = stage.ringer.try_clone()?;
            let mut make = Command::new("/proc/self/exe");
            make.args(["--still", &now.id, &width.to_string(), &height.to_string()]);
            let mut make = make.spawn()?;
            self.busy.store(true, Ordering::Relaxed);
            let busy = self.busy.clone();
            std::thread::spawn(move || {
                let _ = make.wait();
                busy.store(false, Ordering::Relaxed);
                let _ = ringer.write(&[1]);
            });
        }
        Ok(None)
    }
}

/// Has the loop fade of the wallpaper saved in a copy. Until that is there, two players show it.
#[derive(Default)]
struct Copies {
    wanted: Option<String>,
    /// When it was wanted first
    since: Duration,
    /// There is only one at a time.
    busy: Arc<AtomicBool>,
}

impl Copies {
    /// Tells when to come back.
    fn follow(
        &mut self,
        now: &Wallpaper,
        awake: Duration,
        stage: &Stage,
    ) -> Result<Option<Duration>> {
        let plays = !stage.players.is_empty() && stage.coming.is_none();
        let Some(size) = stage.size().filter(|_| plays) else {
            return Ok(None);
        };
        let wanted = loops::name(now, size);
        if self.wanted != wanted {
            self.since = awake;
            self.wanted.clone_from(&wanted);
        }
        let failed = |name| stage.failed.lock().unwrap().contains(name);
        if stage.copy.is_some()
            || stage.graphics.processor
            || self.busy.load(Ordering::Relaxed)
            || wanted.as_ref().is_some_and(failed)
        {
            return Ok(None);
        }
        let left = (self.since + COPY_AFTER).saturating_sub(awake);
        if !left.is_zero() {
            return Ok(Some(left));
        }
        if rests(&stage.screen) {
            return Ok(Some(LOOK_AT_BATTERY));
        }
        let Some(name) = wanted else {
            let folder = Path::new(&now.file).parent();
            return folder.map_or(Ok(None), |folder| {
                loops::forget(folder, None).map(|()| None)
            });
        };
        let mut make = Command::new("/proc/self/exe");
        make.args(["--loop", &now.id, &size.0.to_string(), &size.1.to_string()]);
        let mut make = make.spawn()?;
        self.busy.store(true, Ordering::Relaxed);
        let (failed, busy) = (stage.failed.clone(), self.busy.clone());
        let mut ringer = stage.ringer.try_clone()?;
        std::thread::spawn(move || {
            if !make.wait().is_ok_and(|end| end.success()) {
                failed.lock().unwrap().insert(name);
            }
            busy.store(false, Ordering::Relaxed);
            let _ = ringer.write(&[1]);
        });
        Ok(None)
    }
}

/// Removes the pictures with the looks from before.
fn forget_others(picture: &Path) -> Result<()> {
    let Some(folder) = picture.parent() else {
        return Ok(());
    };
    for file in std::fs::read_dir(folder)?.flatten() {
        let name = file.file_name();
        let name = name.to_string_lossy();
        let ours = (name.strip_prefix("look-").and_then(|rest| rest.get(..16)))
            .is_some_and(|hash| hash.bytes().all(|letter| letter.is_ascii_hexdigit()));
        if ours && file.path() != picture {
            std::fs::remove_file(file.path())?;
        }
    }
    Ok(())
}

/// A scene only starts to come. Until then there is its picture, or with `keep` whatever plays now.
fn show(
    stage: &mut Stage,
    wallpaper: &Wallpaper,
    shown: &mut Option<Wallpaper>,
    graphics: Graphics,
    before: &Path,
    keep: bool,
) -> Result<()> {
    let old = std::mem::replace(&mut stage.graphics, graphics);
    let now = stage.newest(shown).cloned();
    let same = (now.as_ref()).filter(|now| now.id == wallpaper.id && now.file == wallpaper.file);
    if let Some(now) = same
        && now.needs_player() == wallpaper.needs_player()
        && Player::fits((&now.look, &old), (&wallpaper.look, &graphics))
        && !stage.outdated(wallpaper)
    {
        for player in stage.newest_players() {
            player.change(wallpaper, &graphics);
        }
        let coming = stage.coming.as_mut().map(|coming| &mut coming.wallpaper);
        for place in coming.into_iter().chain(shown) {
            if place.id == wallpaper.id {
                place.clone_from(wallpaper);
            }
        }
        return Ok(());
    }
    let picture = wallpaper.picture();
    ensure!(picture.is_file(), "Its picture is gone");
    let background = Background::of(&picture);
    // After logging in COSMIC shows the picture of the last wallpaper already.
    let there = now.is_none() && background.is_there(&cosmic());
    // First the video: if it does not play, the desktop stays as it is.
    let mut new = if wallpaper.needs_player() && !stage.lacks(wallpaper) {
        stage.start(wallpaper, |old| match same.and(old) {
            _ if there => Begin::Picture,
            Some(old) => Begin::Old(old),
            None => Begin::Start,
        })?
    } else {
        Vec::new()
    };
    let mut fade = Duration::from_secs_f32(graphics.fade);
    if same.is_some() || there {
        fade = QUICK_FADE;
    }
    stage.coming = None;
    if wallpaper.is_scene() && !new.is_empty() {
        let keep = (keep || same.is_some()) && !stage.players.is_empty();
        stage.coming = Some(Coming {
            wallpaper: wallpaper.clone(),
            players: std::mem::take(&mut new),
            fade: if keep { fade } else { QUICK_FADE },
        });
        if keep {
            return Ok(());
        }
    }
    background::remember(&cosmic(), before)?;
    background.apply(&cosmic())?;
    stage.fade_to(new, fade)?;
    *shown = Some(wallpaper.clone());
    let plays = wallpaper.needs_player();
    stage.screen.show(plays)?;
    if plays {
        stage.follow_screens(wallpaper)?; // what came during the fade
    }
    Ok(())
}

/// The scene that was coming can be seen now.
fn arrive(stage: &mut Stage, shown: &mut Option<Wallpaper>, before: &Path) -> Result<()> {
    if let Some(new) = stage.coming.take() {
        background::remember(&cosmic(), before)?;
        Background::of(&new.wallpaper.picture()).apply(&cosmic())?;
        stage.fade_to(new.players, new.fade)?;
        stage.follow_screens(&new.wallpaper)?;
        *shown = Some(new.wallpaper);
    }
    Ok(())
}

/// Brings back COSMIC's own wallpaper and switches ours off.
fn restore() -> Result<()> {
    // In this order a running service finds nothing left to bring back, instead of doing it at the same time.
    background::bring_back(&cosmic(), &folder().join("before.ron"))?;
    Ok(config()?.set("on", false)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MINUTE: Duration = Duration::from_secs(60);

    #[test]
    fn waits_for_the_end_of_fullscreen() {
        let mut clock = Clock::new(30);
        assert!(!clock.due(MINUTE * 29, false));
        assert!(!clock.due(MINUTE * 31, true));
        assert!(clock.due(MINUTE * 40, false));
        assert!(!clock.due(MINUTE * 69, false));
        assert!(clock.due(MINUTE * 70, false));
    }

    #[test]
    fn changes_only_once_after_a_long_wait() {
        let mut clock = Clock::new(30);
        assert!(clock.due(MINUTE * 95, false));
        assert!(!clock.due(MINUTE * 95, false));
    }

    #[test]
    fn only_the_battery_of_the_pc_counts() {
        let folder =
            std::env::temp_dir().join(format!("kosmicengine-power-{}", std::process::id()));
        let supply = |name: &str, files: &[(&str, &str)]| {
            std::fs::create_dir_all(folder.join(name)).unwrap();
            for (file, text) in files {
                std::fs::write(folder.join(name).join(file), format!("{text}\n")).unwrap();
            }
        };
        assert!(!on_battery(&folder)); // a PC without any
        let mouse = [
            ("type", "Battery"),
            ("status", "Discharging"),
            ("scope", "Device"),
        ];
        supply("mouse", &mouse);
        supply("AC", &[("type", "Mains"), ("online", "1")]);
        supply("BAT0", &[("type", "Battery"), ("status", "Charging")]);
        assert!(!on_battery(&folder));
        supply("BAT0", &[("status", "Discharging")]);
        assert!(on_battery(&folder));
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
