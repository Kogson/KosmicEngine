// SPDX-License-Identifier: GPL-3.0-only

//! Shows scenes of Wallpaper Engine. A program by waywallen draws them, next to ours and as it comes. Strangers made the
//! scene, with programs for the graphics card and scripts in it, so the player is locked in: it gets the graphics card, this
//! one scene, and a socket to talk with us. Its pictures stay on the graphics card all the way.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, VecDeque},
    fs::{self, File},
    io::{self, Read},
    net::Shutdown,
    os::{
        fd::{AsFd, AsRawFd, OwnedFd},
        unix::net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
    process::{Child, ChildStderr, Command, Stdio},
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicU32, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use anyhow::{Context, Error, Result, anyhow, bail, ensure};
use gst::{glib::WeakRef, prelude::*};
use gst_allocators::prelude::*;
use gst_app::AppSrc;
use gst_video::{VideoFormat, VideoFrameFlags, VideoMeta};
use kosmicengine::{Look, options, scenes, steam};
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use serde_json::{Map, Value};

use crate::{
    mouse::{self, Mouse},
    player::on_picture,
    sound::{self, Sound},
    talk::{self, Canvas, Format, Said, Say},
};

/// Whoever doesn't listen or draw for so long is broken.
const PATIENCE: Duration = Duration::from_secs(1);
/// A scene that plays and has no new picture for so long hangs. Its player says nothing if the graphics card fails.
const STUCK: Duration = Duration::from_secs(10);
/// So many newer pictures have to be there before one is given back. Until then it may still be drawn.
const KEPT: usize = 2;
/// Bytes of its log. The reason is at the end.
const LOG: usize = 4096;
/// What the player calls the speed, in percent
const SPEED: &str = "waywallen.playback_speed";
/// Its other settings. Everything else that changes is an option of the scene.
const THEIRS: [&str; 4] = ["fps", "volume", "enable_audio", "test_pattern"];
/// It has opened if it is nearly as bright for so many seconds.
const CALM: f32 = 4.0;
const NEARLY: f32 = 0.9;
/// Nobody sees a brightness below that.
const BLACK: f32 = 2.0;
/// No opening is longer.
const LONGEST: f32 = *kosmicengine::Wallpaper::INTRO.end();
/// So long a scene that rests draws after a change. Some of them react slowly.
const MOMENT: Duration = Duration::from_secs(1);

/// How someone wants to see it
#[derive(Debug, Clone, PartialEq)]
pub struct Wish {
    /// The pixels that it has to cover
    pub size: (u32, u32),
    /// Pictures a second
    pub rate: u32,
    pub look: Look,
    /// Who shows it. Without a screen nobody sees it, so it hears no music and no mouse.
    pub screen: Option<String>,
    /// What is different from its own options
    pub options: BTreeMap<String, String>,
}

/// A scene on one screen. Its player ends with it.
pub struct Scene {
    player: Child,
    state: Arc<Mutex<State>>,
    /// Both go to the thread that talks with the player.
    start: Mutex<Option<(Door, Log)>>,
}

impl Scene {
    /// Starts the player. The thread that does it has to stay, because the player ends with it.
    pub fn new(file: &Path, wish: Wish) -> Result<Self> {
        if let Some(missing) = kosmicengine::missing() {
            bail!("{missing}");
        }
        let assets = steam::assets(&std::env::home_dir().unwrap_or_default());
        let assets = assets.context("Its shared files are gone")?;
        Self::start(&scenes(), &assets, &std::path::absolute(file)?, wish)
    }

    fn start(player: &Path, assets: &Path, file: &Path, wish: Wish) -> Result<Self> {
        let door = Door::new()?;
        let mut player = lock(player, assets, file, &door.path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .context("The scene can't be locked in")?;
        let from = player.stderr.take().context("It has no log")?;
        let log = Log {
            from,
            end: Vec::new(),
        };
        let state = State::new(wish, file.with_file_name("project.json"));
        Ok(Self {
            player,
            state: Arc::new_cyclic(|me| {
                let me = me.clone();
                Mutex::new(State { me, ..state })
            }),
            start: Mutex::new(Some((door, log))),
        })
    }

    /// The start of a film. All pictures go there from now on, the last one at once.
    pub fn feed(&self) -> AppSrc {
        let film = AppSrc::builder()
            .format(gst::Format::Time)
            .max_buffers(1)
            .leaky_type(gst_app::AppLeakyType::Downstream)
            .build();
        let mut state = self.state.lock().unwrap();
        if let Some(picture) = &state.picture {
            let _ = film.push_sample(picture);
        }
        state.films.push(film.downgrade());
        film
    }

    /// Starts to talk with the player. The film has to be READY: then it knows what it can show, and hears of problems.
    /// Once the scene is gone this thread gives its pictures back. Whoever ends the program has to wait for that.
    pub fn begin(&self) -> Option<JoinHandle<()>> {
        let (door, mut log) = self.start.lock().unwrap().take()?;
        let state = self.state.clone();
        Some(thread::spawn(move || {
            let Err(err) = listen(&state, door, &mut log);
            let mut state = state.lock().unwrap();
            state.ended = true;
            state.attend();
            for film in state.films() {
                gst::element_error!(film, gst::ResourceError::Read, ("{err:#}"));
            }
        }))
    }

    /// It only hears about what is different.
    pub fn change(&self, wish: Wish) {
        self.state.lock().unwrap().change(wish);
    }

    /// Its last picture stays.
    pub fn pause(&self, on: bool) {
        self.state.lock().unwrap().pause(on);
    }

    /// Shows the last picture once more if it rests, for a film that fades.
    pub fn again(&self) {
        self.state.lock().unwrap().again();
    }

    /// Whether its player is gone. A film that came after that doesn't hear about it.
    pub fn ended(&self) -> bool {
        self.state.lock().unwrap().ended
    }

    /// How long ago its first picture came
    pub fn running(&self) -> Option<Duration> {
        let first = self.state.lock().unwrap().first;
        first.map(|first| first.elapsed())
    }
}

impl Drop for Scene {
    fn drop(&mut self) {
        let _ = self.player.kill();
        let _ = self.player.wait();
    }
}

/// What everyone who wants something from the player shares
struct State {
    wish: Wish,
    /// The file with its own options
    project: PathBuf,
    /// Once it is there
    player: Option<UnixStream>,
    paused: bool,
    /// While it rests, it draws until then, so that a change can be seen.
    until: Option<Instant>,
    ended: bool,
    canvas: Option<Canvas>,
    /// Those that both know. If the first one doesn't work, it is the turn of the next one.
    formats: VecDeque<Format>,
    /// How often we asked for a size
    asked: u64,
    /// There are two while one fades to the other.
    films: Vec<WeakRef<AppSrc>>,
    picture: Option<gst::Sample>,
    /// How large it draws
    drawn: Option<(u32, u32)>,
    /// When the first picture came
    first: Option<Instant>,
    /// When the last one came, or when it had to go on
    drew: Instant,
    /// What it wants to hear about, and the number of that wish
    wants: (u64, Vec<String>),
    /// So many pieces of music it got.
    heard: u64,
    sound: Option<Sound>,
    mouse: Option<Mouse>,
    /// For those two
    me: Weak<Mutex<Self>>,
}

impl State {
    fn new(wish: Wish, project: PathBuf) -> Self {
        Self {
            wish,
            project,
            player: None,
            paused: false,
            until: None,
            ended: false,
            canvas: None,
            formats: VecDeque::new(),
            asked: 0,
            films: Vec::new(),
            picture: None,
            drawn: None,
            first: None,
            drew: Instant::now(),
            wants: (0, Vec::new()),
            heard: 0,
            sound: None,
            mouse: None,
            me: Weak::new(),
        }
    }

    fn change(&mut self, wish: Wish) {
        let old = std::mem::replace(&mut self.wish, wish);
        if self.player.is_none() {
            return; // it hears everything with the first words
        }
        let own = |name: &str| {
            let mut all = options::read(&self.project, &HashMap::new()).into_iter();
            Some(all.find(|own| own.name == name)?.value)
        };
        let news = news(&old, &self.wish, own);
        let news: Vec<_> = (news.iter())
            .map(|(name, value)| (name.as_str(), value.as_str()))
            .collect();
        let other_size = old.size != self.wish.size;
        if !news.is_empty() {
            self.say(&Say::Change(&news));
        }
        if other_size {
            self.ask();
        }
        if self.paused && (other_size || !news.is_empty()) {
            self.play();
        }
        self.again(); // its film may have another look now
    }

    /// For a film that has to draw while the scene rests
    fn again(&mut self) {
        if let Some(picture) = self.picture.clone().filter(|_| self.paused) {
            self.send(&picture);
        }
    }

    fn pause(&mut self, on: bool) {
        if std::mem::replace(&mut self.paused, on) != on {
            self.until = None;
            self.drew = Instant::now();
            self.say(if on { &Say::Pause } else { &Say::Play });
            self.attend();
        }
    }

    /// If it rests, this is only for a moment.
    fn play(&mut self) {
        let until = self.paused.then(|| Instant::now() + MOMENT);
        if std::mem::replace(&mut self.until, until).is_none() {
            self.drew = Instant::now();
            self.say(&Say::Play);
        }
    }

    /// Whether nothing comes although it should draw
    fn hangs(&self) -> bool {
        let rests = self.paused && self.until.is_none();
        self.first.is_some() && !rests && self.drew.elapsed() > STUCK
    }

    /// Whether it hears about that now. Only one that plays where someone sees it does.
    fn attends(&self, kind: &str) -> bool {
        let seen = !self.paused && !self.ended && self.drawn.is_some();
        seen && self.wish.screen.is_some() && self.wants.1.iter().any(|one| one == kind)
    }

    /// Begins to listen and to follow the mouse, or ends it.
    fn attend(&mut self) {
        let me = self.me.clone();
        if !self.attends("audio") {
            self.sound = None;
        } else if self.sound.is_none() {
            let heard = move |sound: &[f32]| {
                if let Some(state) = me.upgrade() {
                    state.lock().unwrap().hear(sound);
                }
            };
            self.sound = sound::listen(heard).ok();
        }
        let me = self.me.clone();
        let screen = self.wish.screen.clone().filter(|_| self.attends("pointer"));
        if screen.is_none() {
            self.mouse = None;
        } else if self.mouse.is_none() {
            self.mouse = screen.and_then(|screen| {
                let moved = move |place| {
                    if let Some(state) = me.upgrade() {
                        state.lock().unwrap().point(place);
                    }
                };
                mouse::follow(screen, moved).ok()
            });
        }
    }

    fn hear(&mut self, sound: &[f32]) {
        self.heard += 1;
        self.mention(&Say::Music {
            revision: self.wants.0,
            number: self.heard,
            sound,
        });
    }

    /// `place` is on the screen, from 0 to 1.
    fn point(&mut self, place: Option<(f32, f32)>) {
        let Some(size) = self.drawn else { return };
        let place =
            place.and_then(|place| on_picture(place, size, self.wish.size, &self.wish.look));
        let pixels = place.map(|(x, y)| (x * size.0 as f32, y * size.1 as f32));
        self.mention(&Say::Mouse(pixels.unwrap_or((-1.0, -1.0)))); // that means it left
    }

    /// Says something that is old in a moment, if the player listens right now.
    fn mention(&self, what: &Say) {
        let Some(player) = &self.player else { return };
        let mut listens = [PollFd::new(player, PollFlags::OUT)];
        let now = until(&mut listens, Some(Duration::ZERO));
        if now.is_ok() && listens[0].revents().contains(PollFlags::OUT) {
            self.say(what);
        }
    }

    fn films(&self) -> Vec<AppSrc> {
        self.films.iter().filter_map(WeakRef::upgrade).collect()
    }

    /// The first words
    fn greet(&mut self, player: UnixStream) {
        let wish = &self.wish;
        let options = wish.options.iter();
        let options = options.map(|(name, value)| (name.clone(), Value::from(value.as_str())));
        let mut own: Map<_, _> = options.collect();
        own.insert(SPEED.into(), percent(wish.look.speed).into());
        let own = Value::Object(own).to_string();
        let rate = wish.rate.to_string();
        self.player = Some(player);
        self.say(&Say::Init {
            settings: &[
                ("fps", &rate),
                ("resolution", "-2"), // we ask for it
                ("volume", "0"),
                ("enable_audio", "false"),
            ],
            own: &own,
        });
    }

    /// A player that doesn't listen is broken. Without its socket the one who talks with it notices that too.
    fn say(&self, what: &Say) {
        if let Some(player) = &self.player
            && let Err(err) = talk::say(player, what)
        {
            eprintln!("The scene's player does not listen: {err:#}");
            let _ = player.shutdown(Shutdown::Both);
        }
    }

    /// Asks for pictures that are as large as the screen, as soon as it is known what there can be.
    fn ask(&mut self) {
        if let (Some(canvas), Some(format)) = (self.canvas, self.formats.front()) {
            self.asked += 1;
            self.say(&Say::Size {
                revision: self.asked,
                canvas: canvas.revision,
                size: talk::cover(canvas.size, self.wish.size, canvas.most),
                format: *format,
            });
        }
    }

    fn show(&mut self, picture: gst::Sample) {
        self.drew = Instant::now();
        self.first.get_or_insert(self.drew);
        self.send(&picture);
        self.picture = Some(picture);
        if self.until.is_some_and(|until| until <= Instant::now()) {
            self.until = None;
            self.say(&Say::Pause);
        }
    }

    fn send(&mut self, picture: &gst::Sample) {
        self.films.retain(|film| {
            let film = film.upgrade();
            let _ = film.as_ref().map(|film| film.push_sample(picture)); // it may end just now
            film.is_some()
        });
    }
}

/// The pictures that the player draws into, and how to show them
struct Album {
    caps: gst::Caps,
    size: (u32, u32),
    /// Each with the start of its first line, and how far it is to the next one
    pictures: Vec<(gst::Memory, usize, i32)>,
}

impl Album {
    fn new(all: talk::Pictures) -> Result<Self> {
        let maker = gst_allocators::DmaBufAllocator::new();
        let pictures = all.each.into_iter().map(|one| {
            // SAFETY: the file is its own and as large as that. `listen` looked.
            let memory = unsafe { maker.alloc_dmabuf(one.file, usize::try_from(one.size)?) }?;
            Ok((memory, one.offset as usize, i32::try_from(one.stride)?))
        });
        Ok(Self {
            caps: caps(all.format, all.size),
            size: all.size,
            pictures: pictures.collect::<Result<_>>()?,
        })
    }

    fn take(&self, which: usize, time: Duration) -> Result<gst::Sample> {
        let picture = self
            .pictures
            .get(which)
            .context("There is no such picture")?;
        let (memory, offset, stride) = picture;
        let mut buffer = gst::Buffer::new();
        let new = buffer.get_mut().context("It is new")?;
        new.append_memory(memory.clone());
        VideoMeta::add_full(
            new,
            VideoFrameFlags::empty(),
            VideoFormat::DmaDrm,
            self.size.0,
            self.size.1,
            &[*offset],
            &[*stride],
        )?;
        new.set_pts(gst::ClockTime::try_from(time)?);
        Ok(gst::Sample::builder()
            .buffer(&buffer)
            .caps(&self.caps)
            .build())
    }
}

/// Talks with the player until something is wrong.
fn listen(state: &Mutex<State>, door: Door, log: &mut Log) -> Result<std::convert::Infallible> {
    while !log.wait(&door.socket)? {}
    let (player, _) = door.socket.accept()?;
    drop(door);
    player.set_write_timeout(Some(PATIENCE))?;
    state.lock().unwrap().greet(player.try_clone()?);

    let start = Instant::now();
    let (mut card, mut timeline, mut album) = (None, None, None);
    let mut shown = VecDeque::new();
    loop {
        while !log.wait(&player)? {
            ensure!(!state.lock().unwrap().hangs(), "The scene's player hangs");
        }
        let said = talk::listen(&player).map_err(|err| log.rest().unwrap_or(err))?;
        match said {
            Said::Ready(major, minor) => card = Some(open(major, minor)?),
            Said::Timeline(list) => {
                let card = card.take().context("Its graphics card is not known")?;
                timeline = Some(Timeline::new(card, &list)?);
            }
            Said::Formats(theirs) => {
                let films = state.lock().unwrap().films();
                let pad = films.first().and_then(|film| film.static_pad("src"));
                let ours = pad.context("Nobody wants to see it")?.peer_query_caps(None);
                let mut state = state.lock().unwrap();
                state.formats = both(&theirs, &ours).into();
                let some = !state.formats.is_empty();
                ensure!(
                    some,
                    "This graphics card can't show what the scene's player draws"
                );
                state.ask();
            }
            Said::Canvas(canvas) => {
                let mut state = state.lock().unwrap();
                state.canvas = Some(canvas);
                state.ask();
                state.play();
            }
            Said::Wants { revision, kinds } => {
                let mut state = state.lock().unwrap();
                state.say(&Say::Heard {
                    revision,
                    kinds: &kinds,
                });
                state.wants = (revision, kinds);
                state.attend();
            }
            Said::Pictures(all) => {
                let asked = state.lock().unwrap().formats.front() == Some(&all.format);
                ensure!(asked, "The scene's player draws something else");
                // All of the old ones are free then: it draws into the new ones.
                if let (Some(timeline), Some(last)) = (&timeline, shown.back()) {
                    timeline.give_back(*last)?;
                }
                shown.clear();
                let size = all.size;
                album = Some(Album::new(all)?);
                let mut state = state.lock().unwrap();
                state.drawn = Some(size);
                state.attend();
            }
            Said::New {
                which,
                point,
                fence,
            } => {
                let (Some(timeline), Some(album)) = (&timeline, &album) else {
                    bail!("The scene's player has no pictures yet");
                };
                // Until the graphics card has drawn it
                until(&mut [PollFd::new(&fence, PollFlags::IN)], Some(PATIENCE))?;
                let picture = album.take(which, start.elapsed())?;
                state.lock().unwrap().show(picture);
                shown.push_back(point);
                if shown.len() > KEPT {
                    timeline.give_back(shown.pop_front().context("It was there")?)?;
                }
            }
            Said::Refused(why) => {
                let mut state = state.lock().unwrap();
                if state.picture.is_some() {
                    eprintln!("The scene stays as large as it was: {why}");
                } else {
                    state.formats.pop_front();
                    ensure!(!state.formats.is_empty(), "The scene can't be drawn: {why}");
                    state.ask();
                }
            }
            Said::No(why) => bail!("The scene can't be drawn: {why}"),
            Said::Other => {}
        }
    }
}

/// How many seconds a scene takes to open, from black for example. `seen` is when it was how bright (0 to 255), since its
/// first picture. Without an answer someone has to go on looking.
pub fn opening(seen: &[(f32, f32)]) -> Option<f32> {
    let now = seen.last()?.0;
    let last = |seconds: f32| {
        let recent = seen.iter().filter(move |(time, _)| now - time <= seconds);
        recent.map(|(_, bright)| *bright)
    };
    // From when on it was always nearly as bright as now
    let bright = last(CALM).fold(0.0, f32::max);
    let darker = |(_, before): &(f32, f32)| *before < bright * NEARLY;
    let end = match seen.iter().rposition(darker) {
        Some(last) => seen.get(last + 1).map_or(now, |one| one.0),
        None => 0.0,
    };
    if bright > BLACK && now - end >= CALM {
        return Some(end);
    }
    // It is never calm. Then it has opened when it is as bright for the first time as it is at least later.
    let least = last(LONGEST / 2.0).fold(f32::MAX, f32::min);
    let first = seen
        .iter()
        .position(|(_, bright)| *bright >= least * NEARLY)?;
    (now >= LONGEST).then(|| if first > 0 { seen[first].0 } else { 0.0 })
}

/// The socket that the player gets. Only one comes in, then it is gone.
struct Door {
    socket: UnixListener,
    path: PathBuf,
}

impl Door {
    fn new() -> Result<Self> {
        static COUNT: AtomicU32 = AtomicU32::new(0);
        let count = COUNT.fetch_add(1, Ordering::Relaxed);
        let folder = std::env::var_os("XDG_RUNTIME_DIR").context("There is no session")?;
        let name = format!("kosmicengine-scene-{}-{count}", std::process::id());
        let path = Path::new(&folder).join(name);
        let _ = fs::remove_file(&path); // from someone who had our number before
        let socket = UnixListener::bind(&path).context("There is no room for its socket")?;
        Ok(Self { socket, path })
    }
}

impl Drop for Door {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// What the player writes to its terminal. If nobody read that, it would wait at some point.
struct Log {
    from: ChildStderr,
    end: Vec<u8>,
}

impl Log {
    /// Tells whether the player still runs.
    fn read(&mut self) -> bool {
        let mut new = [0; LOG];
        let Ok(count @ 1..) = self.from.read(&mut new) else {
            return false;
        };
        self.end.extend(&new[..count]);
        self.end.drain(..self.end.len().saturating_sub(LOG));
        true
    }

    /// Tells whether `news` has some, or that nothing happened for some time. If the player ends, this says why.
    fn wait(&mut self, news: impl AsFd) -> Result<bool> {
        loop {
            let mut both = [
                PollFd::new(&news, PollFlags::IN),
                PollFd::new(&self.from, PollFlags::IN),
            ];
            until(&mut both, Some(STUCK))?;
            let [news, more] = both.map(|one| !one.revents().is_empty());
            if news || !more {
                return Ok(news);
            }
            if !self.read() {
                return Err(self.ended());
            }
            if let Some(why) = refusal(&String::from_utf8_lossy(&self.end)) {
                bail!("The scene's player can't load it: {why}");
            }
        }
    }

    /// Why it is gone, if it is
    fn rest(&mut self) -> Option<Error> {
        let start = Instant::now();
        while let Some(left) = PATIENCE.checked_sub(start.elapsed()) {
            let mut more = [PollFd::new(&self.from, PollFlags::IN)];
            until(&mut more, Some(left)).ok()?;
            if !more[0].revents().is_empty() && !self.read() {
                return Some(self.ended());
            }
        }
        None
    }

    fn ended(&self) -> Error {
        match reason(&String::from_utf8_lossy(&self.end)) {
            Some(why) => anyhow!("The scene's player ended: {why}"),
            None => anyhow!("The scene's player ended"),
        }
    }
}

/// What it wrote last if that was about a problem
fn reason(log: &str) -> Option<String> {
    // [2027-01-02T01:50:53Z ERROR] no such file
    let mut lines = log.lines().rev().filter(|line| !line.trim().is_empty());
    let error = (lines.clone()).find_map(|line| Some(line.split_once("ERROR]")?.1));
    // Or someone else wrote it, like the lock.
    let why = error.or_else(|| lines.next().filter(|line| !line.starts_with('[')))?;
    Some(readable(why))
}

/// Why it can't load the scene. It runs on without one.
fn refusal(log: &str) -> Option<String> {
    let (_, why) = log.split_once("ERROR] scene load failed: ")?;
    let (why, _) = why.split_once('\n')?; // else the rest is still to come
    Some(readable(why))
}

fn readable(text: &str) -> String {
    let letters = text.trim().chars().filter(|letter| !letter.is_control());
    letters.take(200).collect()
}

/// Waits for news, or until this time is over.
pub fn until(news: &mut [PollFd], time: Option<Duration>) -> Result<()> {
    let time = time.map(|time| Timespec {
        tv_sec: time.as_secs() as i64,
        tv_nsec: time.subsec_nanos().into(),
    });
    match poll(news, time.as_ref()) {
        Ok(_) | Err(rustix::io::Errno::INTR) => Ok(()),
        Err(err) => Err(err.into()),
    }
}

/// The graphics card with these numbers
fn open(major: u32, minor: u32) -> Result<File> {
    const CARDS: u32 = 226;
    ensure!(major == CARDS, "The scene's player has no graphics card");
    let card = format!("/dev/char/{major}:{minor}");
    let card = File::options().read(true).write(true).open(card);
    card.context("The graphics card can't be opened")
}

/// A list in the driver of the graphics card that both sides know. Each picture has a number on it, and is free for the
/// player again when the list got that far.
struct Timeline {
    card: File,
    list: u32,
}

impl Timeline {
    fn new(card: File, list: &OwnedFd) -> Result<Self> {
        /// `struct drm_syncobj_handle`
        #[repr(C)]
        struct Handle {
            handle: u32,
            flags: u32,
            fd: i32,
            pad: u32,
            point: u64,
        }
        const FD_TO_HANDLE: u32 = 0xC018_64C2; // DRM_IOCTL_SYNCOBJ_FD_TO_HANDLE
        let mut ask = Handle {
            handle: 0,
            flags: 0,
            fd: list.as_raw_fd(),
            pad: 0,
            point: 0,
        };
        // SAFETY: that is how Linux defines it. It only writes into `ask`.
        let done = unsafe { libc::ioctl(card.as_raw_fd(), FD_TO_HANDLE as _, &raw mut ask) };
        ensure!(
            done == 0,
            "Its list is not one: {}",
            io::Error::last_os_error()
        );
        Ok(Self {
            card,
            list: ask.handle,
        })
    }

    /// This picture, and all before it
    fn give_back(&self, point: u64) -> Result<()> {
        /// `struct drm_syncobj_timeline_array`
        #[repr(C)]
        struct Points {
            handles: u64,
            points: u64,
            count: u32,
            flags: u32,
        }
        const SIGNAL: u32 = 0xC018_64CD; // DRM_IOCTL_SYNCOBJ_TIMELINE_SIGNAL
        let mut ask = Points {
            handles: &raw const self.list as u64,
            points: &raw const point as u64,
            count: 1,
            flags: 0,
        };
        // SAFETY: that is how Linux defines it. It reads one number from each address.
        let done = unsafe { libc::ioctl(self.card.as_raw_fd(), SIGNAL as _, &raw mut ask) };
        ensure!(
            done == 0,
            "A picture can't be given back: {}",
            io::Error::last_os_error()
        );
        Ok(())
    }
}

/// Nothing else is there for a scene and its player: no internet, no files of the user, no sound and no desktop.
/// `player` is the folder with the program and its libraries.
fn lock(player: &Path, assets: &Path, scene: &Path, socket: &Path) -> Command {
    let project = scene.with_file_name("project.json");
    // The player looks in the package for a file that is called like the package. Gifs have another one.
    let about = steam::json(&project).unwrap_or_default();
    let name = (about["file"].as_str()).and_then(|file| Path::new(file).file_stem()?.to_str());
    let package = format!("/scene/{}.pkg", name.unwrap_or("scene"));
    let mut lock = Command::new("bwrap");
    lock.args([
        "--unshare-all",
        "--die-with-parent",
        "--new-session",
        "--clearenv",
    ]);
    lock.args(["--ro-bind", "/usr", "/usr"]);
    for folder in ["bin", "lib", "lib64"] {
        lock.args(["--symlink", &format!("usr/{folder}"), &format!("/{folder}")]);
    }
    // What the drivers, fonts and clocks need. Not every system has all of them.
    for name in [
        "alternatives",
        "fonts",
        "ld.so.cache",
        "localtime",
        "vulkan",
    ] {
        let file = format!("/etc/{name}");
        lock.args(["--ro-bind-try", &file, &file]);
    }
    lock.args(["--ro-bind", "/sys", "/sys", "--proc", "/proc"]);
    lock.args(["--dev", "/dev", "--tmpfs", "/tmp"]);
    for device in fs::read_dir("/dev").into_iter().flatten().flatten() {
        let name = device.file_name();
        if name == "dri" || name.to_string_lossy().starts_with("nvidia") {
            lock.arg("--dev-bind").args([device.path(), device.path()]);
        }
    }
    for (from, to) in [
        (player, "/player"),
        (assets, "/assets"),
        (scene, package.as_str()),
        (&project, "/scene/project.json"),
        (socket, "/talk"),
    ] {
        lock.arg("--ro-bind").arg(from).arg(to);
    }
    lock.args(["--remount-ro", "/"]);
    for (name, value) in [
        ("HOME", "/tmp"),
        ("LANG", "C.UTF-8"),
        ("LD_LIBRARY_PATH", "/player/lib"),
    ] {
        lock.args(["--setenv", name, value]);
    }
    lock.args(["/player/owe-scene", "--ipc", "/talk"]);
    lock.args(["--path", &package, "--assets", "/assets"]);
    lock
}

/// Those that we can take as well, the best ones first
fn both(theirs: &[Format], ours: &gst::Caps) -> Vec<Format> {
    let fits =
        |format: &&Format| format.planes == 1 && ours.can_intersect(&caps(**format, (16, 16)));
    let mut both: Vec<_> = theirs.iter().filter(fits).copied().collect();
    both.sort_by_key(|format| format.modifier == 0); // graphics cards are slow with plain lines
    both
}

/// What GStreamer calls such pictures
fn caps(format: Format, (width, height): (u32, u32)) -> gst::Caps {
    let mut name = String::from_utf8_lossy(&format.fourcc.to_le_bytes()).into_owned();
    if format.modifier != 0 {
        name += &format!(":0x{:016x}", format.modifier);
    }
    gst::Caps::builder("video/x-raw")
        .features(["memory:DMABuf"])
        .field("format", "DMA_DRM")
        .field("drm-format", name)
        .field("width", width as i32)
        .field("height", height as i32)
        .field("framerate", gst::Fraction::new(0, 1)) // they come when they come
        .build()
}

/// What the player has to hear about. An option that is gone gets its `own` value back.
fn news(old: &Wish, new: &Wish, own: impl Fn(&str) -> Option<String>) -> Vec<(String, String)> {
    let mut news = Vec::new();
    if old.rate != new.rate {
        news.push(("fps".into(), new.rate.to_string()));
    }
    if old.look.speed != new.look.speed {
        news.push((SPEED.into(), percent(new.look.speed).to_string()));
    }
    let names: BTreeSet<_> = old.options.keys().chain(new.options.keys()).collect();
    for name in names {
        let now = new.options.get(name);
        // shortcut: an option with the name of one of the player's settings only changes when the scene starts again.
        let players = THEIRS.contains(&name.as_str()) || name.starts_with("waywallen.");
        if !players
            && now != old.options.get(name)
            && let Some(value) = now.cloned().or_else(|| own(name))
        {
            news.push((name.clone(), value));
        }
    }
    news
}

fn percent(speed: f32) -> u32 {
    ((speed * 100.0).round() as u32).clamp(10, 400)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// All that a lock needs, with a script in the place of the player
    struct Place(PathBuf);

    impl Place {
        /// Where `bwrap` can't run there is none. No scene starts there either.
        fn new(name: &str, script: &str) -> Option<Self> {
            let mut try_it = Command::new("bwrap");
            let can = try_it.args(["--ro-bind", "/", "/", "true"]).status();
            can.ok().filter(|end| end.success())?;
            std::env::var_os("XDG_RUNTIME_DIR")?;
            let name = format!("kosmicengine-{name}-{}", std::process::id());
            let place = Self(std::env::temp_dir().join(name));
            for folder in ["player/lib", "assets", "steam"] {
                fs::create_dir_all(place.0.join(folder)).unwrap();
            }
            for file in ["scene.pkg", "project.json", "preview.jpg"] {
                fs::write(place.0.join("steam").join(file), file).unwrap();
            }
            fs::write(place.0.join("assets/shared"), "").unwrap();
            let player = place.0.join("player/owe-scene");
            fs::write(&player, script).unwrap();
            fs::set_permissions(player, fs::Permissions::from_mode(0o755)).unwrap();
            Some(place)
        }

        /// The player, the shared files and the scene
        fn all(&self) -> [PathBuf; 3] {
            ["player", "assets", "steam/scene.pkg"].map(|name| self.0.join(name))
        }
    }

    impl Drop for Place {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// The player looks in the package for what is called like the package.
    #[test]
    fn a_gif_keeps_its_name_in_the_lock() {
        let folder =
            std::env::temp_dir().join(format!("kosmicengine-package-{}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        for (file, name) in [
            (r#""gifscene.json""#, "gifscene"),
            (r#""scene.json""#, "scene"),
            (r#""../../etc/..""#, "scene"),
            (r#""a/b.json""#, "b"),
            (r#""""#, "scene"),
            ("7", "scene"),
        ] {
            fs::write(
                folder.join("project.json"),
                format!(r#"{{"file": {file}}}"#),
            )
            .unwrap();
            let lock = lock(
                Path::new("/p"),
                Path::new("/a"),
                &folder.join("wallpaper.pkg"),
                Path::new("/s"),
            );
            let words = lock.get_args().filter_map(|word| word.to_str());
            let named = words.filter(|word| word.ends_with(".pkg") && word.starts_with("/scene/"));
            let name = format!("/scene/{name}.pkg");
            assert_eq!(named.collect::<Vec<_>>(), [&name, &name], "{file}");
        }
        fs::remove_dir_all(folder).unwrap();
    }

    /// Looks at a scene that was so bright, twice a second, until it is known.
    fn opens(curve: &[f32]) -> Option<f32> {
        let seen: Vec<_> = (curve.iter().enumerate())
            .map(|(which, bright)| (which as f32 / 2.0, *bright))
            .collect();
        (1..=seen.len()).find_map(|so_far| opening(&seen[..so_far]))
    }

    /// As measured
    #[test]
    fn an_opening_from_black_ends_when_it_is_bright() {
        let slow = [
            0., 2., 4., 6., 9., 12., 16., 21., 25., 30., 35., 41., 46., 51., 56., 61., 65., 69.,
            73., 76., 79., 82., 84., 86., 87., 89., 90., 91., 91., 91., 91., 91., 91., 91., 91.,
            91.,
        ];
        assert_eq!(opens(&slow), Some(10.5));
        let dark = [0.; 10];
        let moving = [
            13., 25., 26., 26., 26., 25., 26., 26., 27., 26., 26., 27., 27., 26.,
        ];
        assert_eq!(opens(&[&dark[..], &moving].concat()), Some(5.5));
        let sudden = [8., 24., 24., 24., 24., 24., 24., 24., 24., 24., 24.];
        assert_eq!(opens(&[&dark[..], &sudden].concat()), Some(5.5));
        let night = [
            0., 0., 0., 0., 0., 1., 4., 9., 13., 16., 16., 16., 16., 16., 15., 15., 15., 15., 15.,
        ];
        assert_eq!(opens(&night), Some(4.5));
    }

    #[test]
    fn no_opening() {
        assert_eq!(opens(&[149.; 9]), Some(0.0));
        assert_eq!(opens(&[149.; 8]), None); // it may still change
        let darker = [70., 58., 46., 45., 44., 44., 44., 43., 43., 42., 42.];
        assert_eq!(opens(&darker), Some(0.0));
    }

    #[test]
    fn lightning_does_not_count() {
        let flashes = |curve: &[f32]| opens(&curve.repeat(20));
        assert_eq!(
            flashes(&[
                20., 20., 20., 20., 200., 20., 20., 20., 20., 20., 20., 20., 20., 20., 20.
            ]),
            Some(0.0)
        );
        assert_eq!(flashes(&[20., 20., 20., 20., 200.]), Some(0.0)); // never calm
        let early = [
            0., 0., 200., 0., 0., 0., 20., 20., 20., 20., 20., 20., 20., 20., 20.,
        ];
        assert_eq!(opens(&early), Some(3.0));
    }

    #[test]
    fn a_dark_scene_is_no_endless_opening() {
        assert_eq!(opens(&[1.0; 60]), None);
        assert_eq!(opens(&[1.0; 61]), Some(0.0));
        let blinks = [[0.0, 100.0]; 31];
        assert_eq!(opens(blinks.as_flattened()), Some(0.0));
    }

    /// The script tells what it sees.
    #[test]
    fn the_lock_shows_nothing_else() {
        let script = r#"#!/bin/sh
            cd /
            echo root: *
            echo scene: $(ls -A /scene) $(cat /scene/scene.pkg)
            echo assets: $(ls -A /assets)
            echo others: $(ls -A /home /root /run /var /mnt /media /opt /srv /boot 2>/dev/null)
            echo own: $(ls -A /tmp) $HOME
            echo etc: $(ls -A /etc)
            echo sockets: $(find /dev /etc /proc/self /scene /talk /tmp -type s 2>/dev/null)
            echo network: $(tail -n +3 /proc/net/dev | cut -d: -f1)
            echo programs: $(ls /proc | grep -c '^[0-9]')
            echo words: $(env | grep -v '^PWD\|^SHLVL\|^_=\|^OLDPWD' | cut -d= -f1 | sort)
            echo asked: "$@"
            echo writes: $(for to in /scene/new /assets/new /usr/new /player/new; do touch $to 2>/dev/null && echo $to; done)
            echo devices: $(ls /dev | grep -v '^nvidia\|^dri$\|^console$')
        "#;
        let Some(place) = Place::new("lock", script) else {
            return;
        };
        let [player, assets, scene] = place.all();
        let socket = place.0.join("socket");
        let _listens = UnixListener::bind(&socket).unwrap();
        let answer = lock(&player, &assets, &scene, &socket).output().unwrap();
        let [says, problem] =
            [answer.stdout, answer.stderr].map(|all| String::from_utf8(all).unwrap());
        let about = |what: &str| {
            let line = says
                .lines()
                .find_map(|line| line.strip_prefix(&format!("{what}:")));
            line.unwrap_or_else(|| panic!("{says}{problem}"))
                .trim()
                .to_string()
        };
        assert_eq!(
            about("root"),
            "assets bin dev etc lib lib64 player proc scene sys talk tmp usr"
        );
        assert_eq!(about("scene"), "project.json scene.pkg scene.pkg");
        assert_eq!(about("assets"), "shared");
        assert_eq!(about("others"), "");
        assert_eq!(about("own"), "/tmp");
        for file in about("etc").split(' ') {
            assert!(
                [
                    "alternatives",
                    "fonts",
                    "ld.so.cache",
                    "localtime",
                    "vulkan"
                ]
                .contains(&file),
                "{file}"
            );
        }
        assert_eq!(about("sockets"), "/talk");
        assert_eq!(about("network"), "lo");
        assert!(about("programs").parse::<u32>().unwrap() < 10);
        assert_eq!(about("words"), "HOME LANG LD_LIBRARY_PATH");
        assert_eq!(
            about("asked"),
            "--ipc /talk --path /scene/scene.pkg --assets /assets"
        );
        assert_eq!(about("writes"), "");
        assert_eq!(
            about("devices"),
            "core fd full null ptmx pts random shm stderr stdin stdout tty urandom zero"
        );
    }

    /// What those who show the scene hear if the player does this
    fn trouble(name: &str, script: &str) -> Option<String> {
        gst::init().unwrap();
        let place = Place::new(name, &format!("#!/bin/sh\n{script}\n"))?;
        let [player, assets, file] = place.all();
        let scene = Scene::start(&player, &assets, &file, wish(&[])).unwrap();
        let (pipeline, film) = (gst::Pipeline::new(), scene.feed());
        let sink = gst::ElementFactory::make("fakesink").build().unwrap();
        pipeline.add_many([film.upcast_ref(), &sink]).unwrap();
        film.link(&sink).unwrap();
        pipeline.set_state(gst::State::Ready).unwrap();
        scene.begin();
        let time = gst::ClockTime::from_seconds(10);
        let bus = pipeline.bus().unwrap();
        let news = bus.timed_pop_filtered(time, &[gst::MessageType::Error]);
        pipeline.set_state(gst::State::Null).unwrap();
        assert!(scene.running().is_none());
        let news = news.expect("nobody heard of it");
        let gst::MessageView::Error(err) = news.view() else {
            unreachable!();
        };
        Some(err.error().to_string())
    }

    #[test]
    fn a_player_that_ends_says_why() {
        if let Some(why) = trouble("ends", "echo '[now ERROR] no such scene' >&2") {
            assert_eq!(why, "The scene's player ended: no such scene");
        }
    }

    /// It runs on, without a picture.
    #[test]
    fn a_broken_scene_is_told_at_once() {
        let script = "printf '[now ERROR] scene load fai' >&2; sleep .2; echo 'led: no such scene' >&2; exec sleep 60";
        if let Some(why) = trouble("broken", script) {
            assert_eq!(why, "The scene's player can't load it: no such scene");
        }
    }

    fn wish(options: &[(&str, &str)]) -> Wish {
        let text = |(name, value): &(&str, &str)| (name.to_string(), value.to_string());
        Wish {
            size: (1920, 1080),
            rate: 60,
            look: Look::default(),
            screen: Some("DP-1".into()),
            options: options.iter().map(text).collect(),
        }
    }

    #[test]
    fn only_what_is_different_is_said() {
        let old = wish(&[("rain", "1"), ("color", "1 0 0")]);
        let none = |_: &str| panic!("nothing went back to normal");
        assert!(news(&old, &old, none).is_empty());
        let size = (2560, 1440); // it is asked for in another way
        assert!(
            news(
                &old,
                &Wish {
                    size,
                    ..old.clone()
                },
                none
            )
            .is_empty()
        );
        let speed = 1.5;
        let new = Wish {
            rate: 30,
            look: Look { speed, ..old.look },
            ..wish(&[("rain", "1"), ("color", "0 1 0"), ("snow", "0")])
        };
        let text = |name: &str, value: &str| (name.to_string(), value.to_string());
        let said = [
            text("fps", "30"),
            text("waywallen.playback_speed", "150"),
            text("color", "0 1 0"),
            text("snow", "0"),
        ];
        assert_eq!(news(&old, &new, none), said);
    }

    #[test]
    fn back_to_normal_is_said_too() {
        let own = |name: &str| (name == "rain").then(|| "0.5".to_string());
        let (old, new) = (wish(&[("rain", "1"), ("gone", "1")]), wish(&[]));
        let said = [("rain".to_string(), "0.5".to_string())];
        assert_eq!(news(&old, &new, own), said);
    }

    /// The player would take these for settings of its own.
    #[test]
    fn a_scene_can_not_change_the_player() {
        let names = [
            "volume",
            "fps",
            "enable_audio",
            "test_pattern",
            "waywallen.x",
        ];
        let new = wish(&names.map(|name| (name, "1")));
        assert!(news(&wish(&[]), &new, |_| None).is_empty());
    }

    /// The kinds and the words of all messages so far
    fn messages(mut from: &UnixStream) -> Vec<(u16, Vec<u8>)> {
        from.set_nonblocking(true).unwrap();
        let (mut all, mut messages) = (Vec::new(), Vec::new());
        let _ = from.read_to_end(&mut all);
        let mut rest = &all[..];
        while let [a, b, c, d, ..] = *rest {
            let (one, next) = rest.split_at(usize::from(u16::from_le_bytes([c, d])));
            messages.push((u16::from_le_bytes([a, b]), one[4..].to_vec()));
            rest = next;
        }
        messages
    }

    fn heard(from: &UnixStream) -> Vec<u16> {
        messages(from).into_iter().map(|(kind, _)| kind).collect()
    }

    /// One that wants these, and has a picture as large as the screen
    fn curious(kinds: &[&str]) -> (State, UnixStream) {
        let (ours, player) = UnixStream::pair().unwrap();
        let mut state = State::new(wish(&[]), PathBuf::new());
        state.player = Some(ours);
        state.drawn = Some(state.wish.size);
        state.wants = (7, kinds.iter().map(|kind| kind.to_string()).collect());
        (state, player)
    }

    #[test]
    fn it_hears_and_sees_only_while_it_is_seen() {
        let (mut state, _player) = curious(&["pointer", "audio"]);
        let attends = |state: &State| ["audio", "pointer"].map(|kind| state.attends(kind));
        assert_eq!(attends(&state), [true; 2]);
        state.paused = true;
        assert_eq!(attends(&state), [false; 2]);
        state.paused = false;
        state.ended = true;
        assert_eq!(attends(&state), [false; 2]);
        state.ended = false;
        let screen = state.wish.screen.take(); // for a photo
        assert_eq!(attends(&state), [false; 2]);
        state.wish.screen = screen;
        state.drawn = None; // it can't say yet where on the picture that is
        assert_eq!(attends(&state), [false; 2]);
        assert_eq!(attends(&curious(&["mpris-v2", "pointer"]).0), [false, true]);
    }

    #[test]
    fn the_mouse_goes_in_pixels_of_the_picture() {
        let (mut state, player) = curious(&["pointer"]);
        state.drawn = Some((3840, 2160)); // twice as large as the screen
        state.point(Some((0.25, 1.0)));
        state.point(None);
        let places = messages(&player).into_iter().map(|(kind, words)| {
            let number = |at: usize| f32::from_le_bytes(words[at..at + 4].try_into().unwrap());
            (kind, number(0), number(4))
        });
        let all: Vec<_> = places.collect();
        assert_eq!(all, [(5, 960.0, 2160.0), (5, -1.0, -1.0)]);
    }

    /// The player may have something better to do. Then it gets the next piece.
    #[test]
    fn music_waits_for_nobody() {
        let (mut state, player) = curious(&["audio"]);
        let sound = [0.5; 8192];
        let start = Instant::now();
        (0..100).for_each(|_| state.hear(&sound));
        assert!(start.elapsed() < PATIENCE / 2);
        let long =
            |words: &[u8], at: usize| u64::from_le_bytes(words[at..at + 8].try_into().unwrap());
        let numbers = |all: Vec<(u16, Vec<u8>)>| -> Vec<u64> {
            (all.iter())
                .map(|(kind, words)| {
                    assert_eq!((*kind, long(words, 0)), (14, 7));
                    long(words, 16)
                })
                .collect()
        };
        let first = numbers(messages(&player));
        assert!(first.len() > 1 && first.len() < 100, "{}", first.len());
        assert!(first.is_sorted_by(|one, next| one < next));
        state.hear(&sound);
        assert_eq!(numbers(messages(&player)), [101]); // and it still listens
    }

    #[test]
    fn a_change_is_drawn_while_it_rests() {
        const NOTHING: [u16; 0] = [];
        const INIT: u16 = 1;
        const CHANGE: u16 = 2;
        const PLAY: u16 = 3;
        const PAUSE: u16 = 4;
        const SIZE: u16 = 17;
        gst::init().unwrap();
        let picture = || gst::Sample::builder().build();
        let (ours, player) = UnixStream::pair().unwrap();
        let mut state = State::new(wish(&[]), PathBuf::new());
        state.change(wish(&[("rain", "1")])); // before it is there
        state.greet(ours);
        assert_eq!(heard(&player), [INIT]);
        state.formats.push_back(Format {
            fourcc: 1,
            modifier: 0,
            planes: 1,
        });
        state.canvas = Some(Canvas {
            revision: 1,
            size: (1920, 1080),
            most: (3840, 2160),
        });
        state.ask();
        state.pause(false);
        assert_eq!(heard(&player), [SIZE]); // it plays already
        state.show(picture());

        state.pause(true);
        assert_eq!(heard(&player), [PAUSE]);
        state.pause(true);
        state.change(wish(&[("rain", "1")]));
        assert_eq!(heard(&player), NOTHING);

        state.change(wish(&[("rain", "0")]));
        state.change(wish(&[("rain", "1")]));
        assert_eq!(heard(&player), [CHANGE, PLAY, CHANGE]);
        state.show(picture());
        assert_eq!(heard(&player), NOTHING); // not for long enough
        state.until = Some(Instant::now());
        state.show(picture());
        state.show(picture());
        assert_eq!(heard(&player), [PAUSE]);

        let size = (1280, 720);
        state.change(Wish {
            size,
            ..wish(&[("rain", "1")])
        });
        assert_eq!(heard(&player), [SIZE, PLAY]);
        state.pause(false);
        state.show(picture());
        assert_eq!(heard(&player), [PLAY]);
    }

    /// After the PC slept, for example. It draws all the time while it plays, and says nothing if it can't anymore.
    #[test]
    fn a_player_that_hangs_is_noticed() {
        gst::init().unwrap();
        let picture = || gst::Sample::builder().build();
        let mut state = State::new(wish(&[]), PathBuf::new());
        let long_ago = Instant::now().checked_sub(STUCK * 2).unwrap();
        state.drew = long_ago;
        assert!(!state.hangs()); // the first picture may take longer
        state.show(picture());
        assert!(!state.hangs());
        state.drew = long_ago;
        assert!(state.hangs());
        state.pause(true);
        state.drew = long_ago;
        assert!(!state.hangs());
        state.change(wish(&[("rain", "1")]));
        state.play(); // for a moment
        assert!(!state.hangs());
        state.drew = long_ago;
        assert!(state.hangs());
        state.pause(false);
        assert!(!state.hangs()); // it only starts again
    }

    /// It fades, or has another look.
    #[test]
    fn a_film_can_draw_while_its_scene_rests() {
        gst::init().unwrap();
        let film = AppSrc::builder().build();
        let picture = gst::Sample::builder().buffer(&gst::Buffer::new()).build();
        let mut state = State::new(wish(&[]), PathBuf::new());
        state.films.push(film.downgrade());
        state.again(); // there is none yet
        state.show(picture);
        state.again(); // the next one comes by itself
        assert_eq!(film.current_level_buffers(), 1);
        state.pause(true);
        state.again();
        assert_eq!(film.current_level_buffers(), 2);
    }

    #[test]
    fn picks_a_format_both_know() {
        gst::init().unwrap();
        let code = |name: &[u8; 4]| u32::from_le_bytes(*name);
        let format = |name, modifier, planes| Format {
            fourcc: code(name),
            modifier,
            planes,
        };
        let ours = "video/x-raw(memory:DMABuf), format=DMA_DRM, \
            drm-format={AB24, XB24, AB24:0x0300000000606015, AB24:0x0300000000606014}";
        let ours = ours.parse::<gst::Caps>().unwrap();
        let (flat, other) = (format(b"AB24", 0, 1), format(b"XB24", 0, 1));
        let tiled = format(b"AB24", 0x0300_0000_0060_6014, 1);
        let theirs = [
            format(b"AB24", 7, 1),                     // not ours
            format(b"AB24", 0x0300_0000_0060_6015, 2), // in two parts
            flat,
            tiled,
            other,
        ];
        assert_eq!(both(&theirs, &ours), [tiled, flat, other]);
        assert_eq!(both(&theirs[..2], &ours), []);
        assert_eq!(both(&theirs, &gst::Caps::new_empty()), []);
    }

    #[test]
    fn says_why_it_ended() {
        let info = "[2027-01-02T01:50:53Z INFO ] vulkan device: NVIDIA GeForce RTX 4070 SUPER\n";
        assert_eq!(reason(info), None);
        assert_eq!(reason(""), None);
        let error = format!("{info}[2027-01-02T01:50:53Z ERROR] no such file\n{info}\n");
        assert_eq!(reason(&error).unwrap(), "no such file");
        let lock = "bwrap: Can't find source path /missing: No such file or directory\n";
        assert_eq!(reason(lock).unwrap(), lock.trim());
        let strange = "\u{1b}[31mred\u{7}\n";
        assert!(!reason(strange).unwrap().contains(['\u{1b}', '\u{7}']));
        assert!(reason(&"long ".repeat(1000)).unwrap().len() < 300);
    }
}
