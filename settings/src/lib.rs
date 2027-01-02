// SPDX-License-Identifier: GPL-3.0-only

//! The page for the wallpapers, in a window of its own and in Kosmic. The service `kosmicengine` shows them and follows
//! every change right away.

mod color;
mod menu;
mod picture;
mod steam;

use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    ffi::OsStr,
    fs, io,
    os::unix::fs::PermissionsExt,
    path::{Component, Path, PathBuf},
    process::Command,
    sync::{Arc, Mutex},
    thread,
    time::{Duration, SystemTime},
};

use cosmic::{
    app::Task,
    cosmic_config::{self, Config, ConfigGet, ConfigSet, CosmicConfigEntry},
    dialog::file_chooser::{self, FileFilter},
    iced::Subscription,
    widget::image::Handle,
};
use kosmicengine::{
    CONFIG, Graphics, Look, Making, Missing, Settings, Wallpaper, login,
    options::{self, Kind, Own},
    workshop,
};

pub const APP_ID: &str = CONFIG;

const MINUTES: [u32; 7] = [1, 5, 15, 30, 60, 120, 240];
/// What the page with the wallpapers from Steam can show
const KINDS: [&str; 3] = ["All", "Videos", "Scenes"];
/// What the window for picking files shows
const ENDINGS: [&str; 11] = [
    "mp4", "webm", "mkv", "mov", "m4v", "avi", "gif", "png", "jpg", "jpeg", "webp",
];
/// Where things are. Tests have their own.
struct Places<'a> {
    /// The wallpapers, each in a folder of its own
    folder: &'a Path,
    /// The service, which can also take pictures of videos
    program: &'a Path,
}

/// What can be added
#[derive(Debug, Clone)]
pub enum New {
    File(PathBuf),
    Steam(steam::Item),
}

/// Before the number of a wallpaper from Steam, in the name of its folder
const FROM_STEAM: &str = "steam-";

/// Copies the file into a folder of its own. If that fails, nothing is left of it.
fn add(new: &New, places: &Places) -> Result<Wallpaper, String> {
    let (first, name) = match new {
        New::File(file) => {
            let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
            let name = file.file_name().unwrap_or_default().to_string_lossy();
            (now.map_or(0, |now| now.as_millis()).to_string(), name)
        }
        New::Steam(video) => (format!("{FROM_STEAM}{}", video.id), (&*video.name).into()),
    };
    let (mut id, mut number) = (first.clone(), 1);
    let folder = loop {
        let folder = places.folder.join(&id);
        match fs::create_dir_all(places.folder).and_then(|()| fs::create_dir(&folder)) {
            Ok(()) => break folder,
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
                number += 1;
                id = format!("{first}-{number}");
            }
            Err(err) => return Err(format!("The wallpaper can't be saved: {err}")),
        }
    };
    fill(new, &folder, id, places).map_err(|problem| {
        let _ = fs::remove_dir_all(&folder);
        format!("“{name}” can't be used: {problem}")
    })
}

fn fill(new: &New, folder: &Path, id: String, places: &Places) -> Result<Wallpaper, String> {
    let text = |err: io::Error| err.to_string();
    let (file, name) = match new {
        New::File(file) => (file, file.file_stem().unwrap_or_default().to_string_lossy()),
        New::Steam(video) => (&video.file, (&*video.name).into()),
    };
    let ending = file.extension().unwrap_or_default().to_ascii_lowercase();
    let mut copy = folder.join("wallpaper").with_extension(&ending);
    // A second name for Steam's file takes no space and stays when Steam deletes its own. Other drives need a copy, and so
    // does the login screen when only the user can read it: that changes the rights.
    let shared = matches!(new, New::Steam(_))
        && fs::metadata(file).is_ok_and(|file| file.permissions().mode() & 0o004 != 0);
    if !shared || fs::hard_link(file, &copy).is_err() {
        fs::copy(file, &copy).map_err(text)?;
    }
    let scene = kosmicengine::is_scene(&copy);
    if scene {
        let options = "project.json";
        fs::copy(file.with_file_name(options), folder.join(options)).map_err(text)?;
    }
    if ending == "gif" {
        let video = copy.with_extension("webm");
        ask(
            places.program,
            &["--film".as_ref(), copy.as_os_str(), video.as_os_str()],
        )?;
        fs::remove_file(&copy).map_err(text)?;
        copy = video;
    }

    let picture = folder.join("picture.jpg");
    let answer = ask(
        places.program,
        &["--picture".as_ref(), copy.as_os_str(), picture.as_os_str()],
    )?;
    // And for a scene, how many seconds it opens
    let mut answer = answer.split_whitespace();
    let moving = answer.next() == Some("moving");
    let intro = answer.next().and_then(|seconds| seconds.parse().ok());
    let mut look = Look::default();
    // Without an answer, it gets the fade like most videos.
    if scene
        || moving
            && ask(places.program, &["--seamless".as_ref(), copy.as_os_str()])
                .is_ok_and(|answer| answer.trim() == "true")
    {
        look.loop_fade = 0.0;
    }
    let picture = image::open(&picture).map_err(|err| err.to_string())?;
    image::imageops::thumbnail(&picture.to_rgb8(), 320, 180)
        .save(folder.join("small.jpg"))
        .map_err(|err| err.to_string())?;
    Ok(Wallpaper {
        id,
        name: name.into(),
        file: copy.to_str().ok_or("Its folder has a strange name")?.into(),
        moving,
        look,
        intro: intro.unwrap_or_default(),
        ..Wallpaper::default()
    })
}

/// Runs the service for one task and returns what it says.
fn ask(program: &Path, task: &[&OsStr]) -> Result<String, String> {
    let answer = Command::new(program).args(task).output().map_err(|err| {
        format!("The wallpaper service does not start, run install.sh again ({err})")
    })?;
    if answer.status.success() {
        return Ok(String::from_utf8_lossy(&answer.stdout).into());
    }
    let problem = String::from_utf8_lossy(&answer.stderr);
    let problem = problem.lines().rev().find(|line| !line.trim().is_empty());
    let problem = problem.unwrap_or("It can't be played");
    Err(problem.trim_start_matches("Error: ").into())
}

fn login_script(program: &Path) -> PathBuf {
    program.with_file_name("login-screen.sh")
}

/// Sets up the login screen or undoes that, with the rights of the system. `asks` lets the user type the password.
fn set_login(asks: &Path, script: &Path, on: bool) -> Result<(), String> {
    let done = Command::new(asks)
        .arg(script)
        .args((!on).then_some("--remove"))
        .output()
        .map_err(|err| format!("Your password can't be asked for: {err}"))?;
    // They closed the question.
    if done.status.success() || done.status.code() == Some(126) {
        return Ok(());
    }
    let problem = String::from_utf8_lossy(&done.stderr);
    let problem = problem.lines().rev().find(|line| !line.trim().is_empty());
    Err(format!(
        "The login screen stays as it is: {}",
        problem.unwrap_or("that did not work")
    ))
}

/// Starts it next to the window, which can be closed then. There is only one at a time, because they have one name.
/// What systemd calls the AI's job
const JOB: &str = "kosmicengine-improve";

fn improve(id: &str) -> Result<(), String> {
    let started = Command::new("systemd-run")
        .args(["--user", "--quiet", "--collect", "--nice=19", "--unit", JOB])
        .arg("--description=Lets an AI improve a wallpaper (KosmicEngine)")
        // However it ends, its pictures don't stay in memory.
        .arg(format!(
            "--property=ExecStopPost=/bin/rm -rf {}",
            workshop().display()
        ))
        .arg(kosmicengine::program())
        .args(["--improve", id])
        .output();
    match started {
        Ok(started) if started.status.success() => Ok(()),
        Ok(started) => Err(String::from_utf8_lossy(&started.stderr).trim().into()),
        Err(err) => Err(err.to_string()),
    }
}

/// Waits until that job is over, 10 seconds at most. Before that, systemd starts no other one.
fn stopped() {
    for _ in 0..50 {
        let state = Command::new("systemctl")
            .args(["--user", "is-active", JOB])
            .output();
        let state = state.map(|state| state.stdout).unwrap_or_default();
        if matches!(state.trim_ascii(), b"inactive" | b"failed" | b"") {
            return;
        }
        thread::sleep(Duration::from_millis(200));
    }
}

/// Deletes our copy, never the original.
fn remove(id: &str, folder: &Path) -> io::Result<()> {
    let mut parts = Path::new(id).components();
    // The id comes from a settings file. An empty one would delete all of them.
    if !matches!((parts.next(), parts.next()), (Some(Component::Normal(name)), None) if name == id)
    {
        return Err(io::Error::other("it has no folder of its own"));
    }
    match fs::remove_dir_all(folder.join(id)) {
        Err(err) if err.kind() != io::ErrorKind::NotFound => Err(err),
        _ => Ok(()),
    }
}

fn not_saved(err: cosmic_config::Error) -> String {
    format!("Your changes could not be saved: {err}")
}

/// Runs work that takes a while next to the window, so the window stays quick.
fn beside<T: Send + 'static>(
    work: impl FnOnce(&Places) -> Result<T, String> + Send + 'static,
    then: impl FnOnce(Result<T, String>) -> Message + Send + 'static,
) -> Task<Message> {
    cosmic::task::future(async move {
        let done = tokio::task::spawn_blocking(move || here(work)).await;
        then(done.unwrap_or_else(|err| Err(err.to_string())))
    })
}

fn here<T>(work: impl FnOnce(&Places) -> Result<T, String>) -> Result<T, String> {
    work(&Places {
        folder: &kosmicengine::folder(),
        program: &kosmicengine::program(),
    })
}

async fn look_into_steam() -> Message {
    let find = || steam::find(&std::env::home_dir().unwrap_or_default());
    let look = move || (find(), kosmicengine::missing());
    let (found, missing) = tokio::task::spawn_blocking(look).await.unwrap_or_default();
    Message::Found(found, missing)
}

/// What the maker of this scene lets others change
fn read_options(scene: &Path) -> Vec<Own> {
    let home = std::env::home_dir().unwrap_or_default();
    let words = kosmicengine::steam::assets(&home).map(|assets| options::words(&assets));
    options::read(
        &scene.with_file_name("project.json"),
        &words.unwrap_or_default(),
    )
}

/// Gets the program that draws scenes.
fn get_player(places: &Places) -> Result<(), String> {
    ask(&places.program.with_file_name("scene-player.sh"), &[]).map(drop)
}

async fn pick() -> Message {
    let filter = ENDINGS
        .iter()
        .fold(FileFilter::new("Videos and pictures"), |filter, ending| {
            (filter.glob(&format!("*.{ending}"))).glob(&format!("*.{}", ending.to_uppercase()))
        });
    let dialog = file_chooser::open::Dialog::new()
        .title("Add wallpapers")
        .accept_label("Add")
        .filter(filter);
    match dialog.open_files().await {
        Ok(files) => {
            let files = files.urls().iter();
            Message::Picked(files.filter_map(|file| file.to_file_path().ok()).collect())
        }
        Err(file_chooser::Error::Cancelled) => Message::Picked(Vec::new()),
        Err(err) => Message::Problem(format!(
            "The window for picking files can't be opened: {err}"
        )),
    }
}

type Job = Box<dyn FnOnce(&Config) -> Result<(), String> + Send>;

/// What has to wait for the disk. That can take seconds, and the window must not stand still meanwhile.
#[derive(Clone, Default)]
struct Unsaved {
    /// The oldest one comes first.
    jobs: Arc<Mutex<VecDeque<Job>>>,
    /// Held by who works on them
    busy: Arc<Mutex<()>>,
}

impl Unsaved {
    fn is_empty(&self) -> bool {
        self.jobs.lock().unwrap().is_empty()
    }

    /// Until nothing is left, also of what someone else is working on. After a problem the rest is dropped: files must not
    /// be deleted while the list on the disk still has them.
    fn work(&self, config: &Config) -> Result<(), String> {
        let _busy = self.busy.lock().unwrap();
        loop {
            let Some(job) = self.jobs.lock().unwrap().pop_front() else {
                return Ok(());
            };
            if let Err(problem) = job(config) {
                self.jobs.lock().unwrap().clear();
                return Err(problem);
            }
        }
    }
}

#[derive(Debug, Clone)]
pub enum Message {
    On(bool),
    /// Whether the login screen has the wallpaper too. This asks for the password.
    Login(bool),
    LoginDone(Result<(), String>),
    Every(usize),
    Shuffle(bool),
    Next,
    Add,
    Picked(Vec<PathBuf>),
    /// Opens the page with the wallpapers from Steam, looks for a name there, or goes back.
    Steam(Option<String>),
    /// What Steam has, and what scenes can't be shown without
    Found(steam::Found, Option<Missing>),
    /// Which of these are on that page, see `KINDS`.
    Kind(usize),
    /// Gets the program that draws scenes.
    GetPlayer,
    GotPlayer(Result<(), String>),
    /// The picture of one from Steam, if it has any
    Preview(String, Option<Handle>),
    AddFromSteam(steam::Item),
    /// Opens the Workshop in Steam.
    Workshop,
    Added(Result<Wallpaper, String>),
    /// What a trash can wants to do, until someone says yes, or nothing anymore
    Ask(Option<Box<Message>>),
    Remove(String),
    Show(String),
    /// The options are for this disabled one now. The screen stays as it is.
    Edit(String),
    /// Whether this one is ever shown
    Enable(String, bool),
    /// All of them, by their ids
    Order(Vec<String>),
    /// The chosen wallpaper looks like this now, see `Page::chosen`.
    Look(Look),
    /// All of them get the look of the chosen one.
    LookForAll,
    /// What its maker lets others change in this scene
    Scene(String, Vec<Own>),
    /// Opens the page with that, or goes back.
    Options(bool),
    /// This one of them has this value now.
    Own(String, String),
    /// All of them are as their maker wanted them.
    OwnNormal,
    /// Where a color is picked
    ShowPicker(Option<String>),
    Color(String, color::Change),
    Graphics(Graphics),
    Save,
    Saved(Result<(), String>),
    /// Lets an AI make a copy of this wallpaper that is smoother and loops.
    Improve(String),
    StopImproving,
    /// It is over, so the next one can start.
    Stopped,
    /// Shows that copy, or the original again
    Play(bool),
    /// Deletes it.
    RemoveCopy(String),
    /// The settings on the disk did, which the service changes too.
    Changed,
    Problem(String),
}

/// The chosen wallpaper if it is a scene, and what its maker lets others change
struct Scene {
    id: String,
    all: Vec<Own>,
    /// For the colors among them
    pickers: HashMap<String, color::Picker>,
    /// The one that is open
    picker: Option<String>,
    /// Whether the page with them is
    open: bool,
}

impl Scene {
    fn new(id: String) -> Self {
        Self {
            id,
            all: Vec::new(),
            pickers: HashMap::new(),
            picker: None,
            open: false,
        }
    }

    fn take(&mut self, all: Vec<Own>) {
        let colors = all.iter().filter(|own| own.kind == Kind::Color);
        let picker = || color::Picker::new([1.0; 3]); // `follow` comes next
        self.pickers = (colors.map(|own| (own.name.clone(), picker()))).collect();
        self.all = all;
    }

    /// Lets the color fields show what is chosen.
    fn follow(&mut self, options: &BTreeMap<String, String>) {
        for own in &self.all {
            if let Some(picker) = self.pickers.get_mut(&own.name)
                && let Some(color) = options::color(own.now(options))
            {
                picker.follow(color);
            }
        }
    }
}

pub struct Page {
    /// `None` when the settings folder can't be used
    config: Option<Config>,
    unsaved: Unsaved,
    /// Someone works on it and says `Message::Saved` afterwards.
    saving: bool,
    settings: Settings,
    /// What still has to be added. The first one is being worked on.
    adding: VecDeque<New>,
    /// What Steam has
    steam: steam::Found,
    /// What scenes can't be shown without
    missing: Option<Missing>,
    /// The program that draws scenes is on its way.
    getting: bool,
    /// See `KINDS`.
    kind: usize,
    scene: Option<Scene>,
    /// What to look for on the page with the wallpapers from Steam, while that is open
    search: Option<String>,
    /// The pictures on that page, by their numbers. `None` while one is made, or if there is none.
    previews: HashMap<String, Option<Handle>>,
    /// The wallpapers whose look is not saved yet
    changed: Vec<String>,
    graphics_changed: bool,
    /// It is saved in a moment.
    save_pending: bool,
    /// Whether the login screen has the wallpaper, and `None` while that changes
    login: Option<bool>,
    problem: Option<String>,
    /// See `Message::Ask`. The wallpapers go on taking turns meanwhile.
    asking: Option<Message>,
    /// See `Message::Edit`. It only counts while that one is disabled.
    editing: Option<String>,
    /// The AI was told to stop, and that takes it a moment.
    stopping: bool,
}

impl Default for Page {
    fn default() -> Self {
        Self::new()
    }
}

impl Page {
    pub fn new() -> Self {
        let (config, problem) = match Config::new(CONFIG, Settings::VERSION) {
            Ok(config) => (Some(config), None),
            Err(err) => (None, Some(format!("Your settings can't be opened: {err}"))),
        };
        let settings = config.as_ref().map_or_else(Settings::default, |config| {
            Settings::get_entry(config).unwrap_or_else(|(_, settings)| settings)
        });
        Self {
            config,
            unsaved: Unsaved::default(),
            saving: false,
            settings,
            adding: VecDeque::new(),
            steam: steam::Found::default(),
            missing: None,
            getting: false,
            kind: 0,
            scene: None,
            search: None,
            previews: HashMap::new(),
            changed: Vec::new(),
            graphics_changed: false,
            save_pending: false,
            login: Some(login::is_set_up()),
            problem,
            asking: None,
            editing: None,
            stopping: false,
        }
    }

    fn later(&self, job: impl FnOnce(&Config) -> Result<(), String> + Send + 'static) {
        if self.config.is_some() {
            self.unsaved.jobs.lock().unwrap().push_back(Box::new(job));
        }
    }

    /// Only this one setting, because the service changes the others.
    fn save(&self, key: &'static str, value: impl serde::Serialize + Send + 'static) {
        self.later(move |config| config.set(key, value).map_err(not_saved));
    }

    /// Changes the list here and the one on the disk, which another window or the service may have changed.
    fn change_list(&mut self, change: impl Fn(&mut Vec<Wallpaper>) + Send + 'static) {
        change(&mut self.settings.list);
        let mine = self.settings.list.clone();
        self.later(move |config| {
            let list = config.get("list").map_or(mine, |mut list| {
                change(&mut list);
                list
            });
            config.set("list", list).map_err(not_saved)
        });
    }

    fn change_wallpaper(&mut self, id: String, change: impl Fn(&mut Wallpaper) + Send + 'static) {
        self.change_list(move |list| {
            let mut list = list.iter_mut();
            if let Some(wallpaper) = list.find(|wallpaper| wallpaper.id == id) {
                change(wallpaper);
            }
        });
    }

    fn wallpaper(&self, id: &str) -> Option<&Wallpaper> {
        self.settings
            .list
            .iter()
            .find(|wallpaper| wallpaper.id == id)
    }

    /// The one that the options are for: a disabled one that was clicked, or else the one that is shown
    fn chosen(&self) -> Option<&Wallpaper> {
        let editing = self.editing.as_ref().and_then(|id| self.wallpaper(id));
        editing
            .filter(|wallpaper| wallpaper.disabled)
            .or_else(|| self.settings.shown())
    }

    /// Shows its copy, or the original again.
    fn play(&mut self, id: &str, on: bool) {
        let file = self.wallpaper(id).and_then(|wallpaper| match on {
            true => wallpaper.copies().into_iter().next(),
            false => wallpaper.original(),
        });
        if let Some(file) = file.and_then(|file| file.to_str().map(String::from)) {
            self.change_wallpaper(id.into(), move |wallpaper| wallpaper.file.clone_from(&file));
        }
    }

    /// Takes over what is on the disk, apart from what will be saved in a moment.
    fn read(&mut self) {
        let Some(config) = &self.config else {
            return;
        };
        let new = Settings::get_entry(config).unwrap_or_else(|(_, settings)| settings);
        let old = std::mem::replace(&mut self.settings, new);
        // A broken one is not taken over.
        if config.get::<Vec<Wallpaper>>("list").is_err() {
            self.settings.list.clone_from(&old.list);
        }
        for wallpaper in &mut self.settings.list {
            let mine = old.list.iter().find(|mine| mine.id == wallpaper.id);
            if let Some(mine) = mine.filter(|mine| self.changed.contains(&mine.id)) {
                wallpaper.look = mine.look;
                wallpaper.options.clone_from(&mine.options);
            }
        }
        if self.graphics_changed {
            self.settings.graphics = old.graphics;
        }
    }

    /// Saves at most every 50 ms, so dragging a slider stays smooth.
    fn save_soon(&mut self) -> Task<Message> {
        if std::mem::replace(&mut self.save_pending, true) {
            return Task::none();
        }
        cosmic::task::future(async {
            tokio::time::sleep(Duration::from_millis(50)).await;
            Message::Save
        })
    }

    fn save_changes(&mut self) {
        self.save_pending = false;
        let changed = std::mem::take(&mut self.changed);
        if !changed.is_empty() {
            let mine = self.settings.list.iter();
            let mine = mine.filter(|wallpaper| changed.contains(&wallpaper.id));
            let mine: Vec<_> = mine.cloned().collect();
            self.change_list(move |list| {
                for wallpaper in list {
                    if let Some(mine) = mine.iter().find(|mine| mine.id == wallpaper.id) {
                        wallpaper.look = mine.look;
                        wallpaper.options.clone_from(&mine.options);
                    }
                }
            });
        }
        if std::mem::take(&mut self.graphics_changed) {
            self.save("graphics", self.settings.graphics);
        }
    }

    /// Without a choice the first one is shown, and that can become another one. This makes it the choice.
    fn keep_shown(&mut self) {
        if let Some(shown) = self.settings.shown().map(|shown| shown.id.clone())
            && shown != self.settings.current
        {
            self.show(shown);
        }
    }

    fn show(&mut self, id: String) {
        self.settings.current.clone_from(&id);
        self.save("current", id);
    }

    fn change_looks(&mut self, new: impl Fn(&Wallpaper) -> Option<Look>) -> Task<Message> {
        for wallpaper in &mut self.settings.list {
            if let Some(look) = new(wallpaper) {
                wallpaper.look = look;
                self.changed.push(wallpaper.id.clone());
            }
        }
        self.save_soon()
    }

    /// Changes the options of the scene that they are read from.
    fn change_options(
        &mut self,
        change: impl FnOnce(&[Own], &mut BTreeMap<String, String>),
    ) -> Task<Message> {
        let Some(scene) = &self.scene else {
            return Task::none();
        };
        let mut list = self.settings.list.iter_mut();
        if let Some(wallpaper) = list.find(|wallpaper| wallpaper.id == scene.id) {
            change(&scene.all, &mut wallpaper.options);
            self.changed.push(wallpaper.id.clone());
        }
        self.save_soon()
    }

    /// Another wallpaper may be the chosen one now, and the colors may be others.
    fn look_at_scene(&mut self) -> Task<Message> {
        let chosen = self.chosen().filter(|chosen| chosen.is_scene());
        let Some(Wallpaper {
            id, file, options, ..
        }) = chosen.cloned()
        else {
            self.scene = None;
            return Task::none();
        };
        if let Some(scene) = self.scene.as_mut().filter(|scene| scene.id == id) {
            scene.follow(&options);
            return Task::none();
        }
        self.scene = Some(Scene::new(id.clone()));
        beside(
            move |_| Ok(read_options(file.as_ref())),
            |own| Message::Scene(id, own.unwrap_or_default()),
        )
    }

    fn add_next(&self) -> Task<Message> {
        let Some(new) = self.adding.front().cloned() else {
            return Task::none();
        };
        beside(move |places| add(&new, places), Message::Added)
    }

    fn add_all(&mut self, new: impl IntoIterator<Item = New>) -> Task<Message> {
        let working = !self.adding.is_empty();
        self.adding.extend(new);
        if working {
            return Task::none();
        }
        self.add_next()
    }

    fn is_added(&self, item: &steam::Item) -> bool {
        self.settings.list.iter().any(|wallpaper| {
            let number = wallpaper.id.strip_prefix(FROM_STEAM);
            number.is_some_and(|number| number.split('-').next() == Some(&item.id))
        })
    }

    fn waits(&self, item: &steam::Item) -> bool {
        let mut waiting = self.adding.iter();
        waiting.any(|new| matches!(new, New::Steam(other) if other.id == item.id))
    }

    /// Without what it needs, a scene can't even be looked at.
    fn can_add(&self, item: &steam::Item) -> bool {
        !item.scene || self.missing.is_none()
    }

    /// Otherwise there is nothing to choose.
    fn has_both_kinds(&self) -> bool {
        let scenes = self.steam.items.iter().filter(|item| item.scene).count();
        0 < scenes && scenes < self.steam.items.len()
    }

    /// The ones from Steam of the chosen kind with this in their names
    fn named(&self, search: &str) -> impl Iterator<Item = &steam::Item> {
        let search = search.trim().to_lowercase();
        let scenes = match KINDS[self.kind] {
            "Videos" if self.has_both_kinds() => Some(false),
            "Scenes" if self.has_both_kinds() => Some(true),
            _ => None,
        };
        let items = self.steam.items.iter();
        let items = items.filter(move |item| scenes.is_none_or(|scenes| item.scene == scenes));
        items.filter(move |item| item.name.to_lowercase().contains(&search))
    }

    /// Makes the next picture for the page with the wallpapers from Steam.
    fn next_preview(&mut self) -> Task<Message> {
        let next = self.steam.items.iter().find_map(|item| {
            let file = item.preview.clone()?;
            (!self.previews.contains_key(&item.id)).then(|| (item.id.clone(), file))
        });
        let Some((id, file)) = next else {
            return Task::none();
        };
        self.previews.insert(id.clone(), None);
        beside(
            move |_| steam::preview(&file),
            |picture| Message::Preview(id, picture.ok()),
        )
    }

    pub fn update(&mut self, message: Message) -> Task<Message> {
        let task = Task::batch([self.act_on(message), self.look_at_scene()]);
        let Some(config) =
            (self.config.clone()).filter(|_| !self.saving && !self.unsaved.is_empty())
        else {
            return task;
        };
        self.saving = true;
        let unsaved = self.unsaved.clone();
        let save = cosmic::task::future(async move {
            let done = tokio::task::spawn_blocking(move || unsaved.work(&config)).await;
            Message::Saved(done.unwrap_or_else(|err| Err(err.to_string())))
        });
        Task::batch([task, save])
    }

    fn act_on(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::On(on) => {
                self.settings.on = on;
                self.save("on", on);
            }
            Message::Login(on) => {
                self.problem = None;
                self.login = None;
                return beside(
                    move |places| set_login(Path::new("pkexec"), &login_script(places.program), on),
                    Message::LoginDone,
                );
            }
            Message::LoginDone(done) => {
                self.login = Some(login::is_set_up());
                self.problem = done.err();
            }
            Message::Every(index) => {
                self.settings.minutes = MINUTES[index];
                self.save("minutes", MINUTES[index]);
            }
            Message::Shuffle(on) => {
                self.settings.shuffle = on;
                self.save("shuffle", on);
            }
            Message::Next => {
                let settings = &self.settings;
                let shown = settings.shown();
                let next = shown.and_then(|shown| settings.next(&shown.id, &HashSet::new()));
                if let Some((next, round)) = next {
                    if self.settings.shuffle {
                        self.settings.round.clone_from(&round);
                        self.save("round", round);
                    }
                    return self.act_on(Message::Show(next));
                }
            }
            Message::Show(id) => {
                self.editing = None;
                self.show(id);
            }
            Message::Edit(id) => self.editing = Some(id),
            Message::Enable(id, on) => {
                self.editing.take_if(|editing| on && *editing == id);
                self.keep_shown(); // enabling the first one must not show it instead
                self.change_wallpaper(id, move |wallpaper| wallpaper.disabled = !on);
                self.keep_shown();
            }
            Message::Order(ids) => {
                self.keep_shown(); // before the list, or the service shows the new first one
                self.change_list(move |list| {
                    let place = |id: &String| ids.iter().position(|other| other == id);
                    // One that another window just added stays at the end.
                    list.sort_by_key(|wallpaper| place(&wallpaper.id).unwrap_or(usize::MAX));
                });
            }
            Message::Look(look) => {
                if let Some(id) = self.chosen().map(|chosen| chosen.id.clone()) {
                    return self.change_looks(|wallpaper| (wallpaper.id == id).then_some(look));
                }
            }
            Message::LookForAll => {
                if let Some(look) = self.chosen().map(|chosen| chosen.look) {
                    return self.change_looks(|wallpaper| Some(look.for_video(&wallpaper.look)));
                }
            }
            Message::Scene(id, all) => {
                if let Some(scene) = self.scene.as_mut().filter(|scene| scene.id == id) {
                    scene.take(all);
                }
            }
            Message::Options(open) => {
                if let Some(scene) = &mut self.scene {
                    (scene.open, scene.picker) = (open, None);
                }
            }
            Message::Own(name, value) => {
                return self.change_options(|all, options| {
                    let Some(own) = all.iter().find(|own| own.name == name) else {
                        return;
                    };
                    if own.is_normal(&value) {
                        options.remove(&name);
                    } else {
                        options.insert(name, value);
                    }
                });
            }
            Message::OwnNormal => return self.change_options(|_, options| options.clear()),
            Message::ShowPicker(name) => {
                if let Some(scene) = &mut self.scene {
                    scene.picker = name;
                }
            }
            Message::Color(name, change) => {
                let pickers = self.scene.as_mut().map(|scene| &mut scene.pickers);
                if let Some(picker) = pickers.and_then(|pickers| pickers.get_mut(&name)) {
                    let [red, green, blue] = picker.update(change);
                    return self.act_on(Message::Own(name, format!("{red} {green} {blue}")));
                }
            }
            Message::Graphics(graphics) => {
                self.settings.graphics = graphics;
                self.graphics_changed = true;
                return self.save_soon();
            }
            // While the disk is busy they would pile up. `Saved` goes on with them.
            Message::Save if self.saving => self.save_pending = false,
            Message::Save => self.save_changes(),
            Message::Saved(done) => {
                self.saving = false;
                if let Err(problem) = done {
                    self.problem = Some(problem);
                }
                self.save_changes();
                return self.act_on(Message::Changed);
            }
            // With a double click on "Stop"
            Message::Improve(_) if self.stopping => {}
            Message::Improve(id) => {
                self.problem = None;
                self.settings.making = Some(Making {
                    id: id.clone(),
                    ..Making::default()
                });
                return beside(
                    move |_| improve(&id),
                    |started| match started {
                        Ok(()) => Message::Save,
                        Err(err) => Message::Problem(format!("The AI can't be started: {err}")),
                    },
                );
            }
            Message::StopImproving => {
                self.settings.making = None;
                self.save("making", None::<Making>);
                self.stopping = true;
                return beside(
                    |_| {
                        stopped();
                        Ok(())
                    },
                    |_: Result<(), String>| Message::Stopped,
                );
            }
            Message::Stopped => self.stopping = false,
            Message::Play(on) => {
                if let Some(id) = self.chosen().map(|chosen| chosen.id.clone()) {
                    self.play(&id, on);
                }
            }
            Message::RemoveCopy(id) => {
                self.asking = None;
                self.problem = None;
                self.play(&id, false); // first, so nobody plays a file that is gone
                match self.wallpaper(&id) {
                    Some(wallpaper) if wallpaper.is_copy() => {
                        self.problem = Some("The copy stays, because the original is gone".into());
                    }
                    Some(wallpaper) => {
                        let copies = wallpaper.copies();
                        self.later(move |_| {
                            (copies.iter().try_for_each(fs::remove_file))
                                .map_err(|err| format!("The copy can't be deleted: {err}"))
                        });
                    }
                    None => {}
                }
            }
            Message::Add => {
                self.problem = None;
                return cosmic::task::future(pick());
            }
            Message::Picked(files) => {
                return self.add_all(files.into_iter().map(New::File));
            }
            Message::Steam(search) => {
                let opens = self.search.is_none() && search.is_some();
                self.search = search;
                if opens {
                    return cosmic::task::future(look_into_steam());
                }
            }
            Message::Kind(kind) => self.kind = kind,
            Message::GetPlayer => {
                self.problem = None;
                self.getting = true;
                return beside(get_player, Message::GotPlayer);
            }
            Message::GotPlayer(done) => {
                self.getting = false;
                self.problem = done.err();
                if self.problem.is_none() {
                    // After any change of the settings the service looks if it can show a scene now.
                    self.save("current", self.settings.current.clone());
                }
                return cosmic::task::future(look_into_steam());
            }
            Message::Found(found, missing) => {
                self.steam = found;
                self.missing = missing;
                if self.search.is_some() {
                    return self.next_preview();
                }
            }
            Message::Preview(id, picture) => {
                self.previews.insert(id, picture);
                return self.next_preview();
            }
            Message::AddFromSteam(item) => {
                if !self.is_added(&item) && !self.waits(&item) {
                    self.problem = None;
                    return self.add_all([New::Steam(item)]);
                }
            }
            Message::Workshop => match Command::new("xdg-open").arg(steam::WORKSHOP).spawn() {
                // It can run as long as Steam does, and closing the window must not wait for it.
                Ok(mut opens) => drop(thread::spawn(move || opens.wait())),
                Err(err) => self.problem = Some(format!("Steam can't be opened: {err}")),
            },
            Message::Added(added) => {
                self.adding.pop_front();
                match added {
                    Ok(wallpaper) => {
                        self.change_list(move |list| list.push(wallpaper.clone()));
                    }
                    Err(problem) => self.problem = Some(problem),
                }
                return self.add_next();
            }
            Message::Ask(what) => self.asking = what.map(|what| *what),
            Message::Remove(id) => {
                self.asking = None;
                let making = self.settings.making.as_ref();
                let stop = making.is_some_and(|making| making.id == id);
                let gone = id.clone();
                self.change_list(move |list| list.retain(|wallpaper| wallpaper.id != gone));
                self.later(move |_| {
                    remove(&id, &kosmicengine::folder())
                        .map_err(|err| format!("The wallpaper can't be deleted: {err}"))
                });
                if stop {
                    return self.act_on(Message::StopImproving);
                }
            }
            // What waits for the disk is newer than what is there. `Saved` comes back to it.
            Message::Changed if self.saving || !self.unsaved.is_empty() => {}
            Message::Changed => self.read(),
            Message::Problem(problem) => {
                self.problem = Some(problem);
                // What never started does not go on either.
                self.settings.making.take_if(|making| making.process == 0);
            }
        }
        Task::none()
    }

    pub fn subscription(&self) -> Subscription<Message> {
        Subscription::batch([
            cosmic_config::config_subscription(CONFIG, CONFIG.into(), Settings::VERSION)
                .map(|_: cosmic_config::Update<Settings>| Message::Changed),
            // Once, for the button that opens its page
            Subscription::run(|| cosmic::iced::futures::stream::once(look_into_steam())),
        ])
    }

    /// Call this before the window closes.
    pub fn close(&mut self) {
        self.save_changes();
        if let Some(config) = &self.config {
            let _ = self.unsaved.work(config); // there is no window anymore that could tell a problem
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::MetadataExt, path::PathBuf};

    struct Test(PathBuf);

    impl Test {
        /// `program` is a shell script that plays the service.
        fn new(name: &str, program: &str) -> Self {
            let folder = format!("kosmic-page-{}-{name}", std::process::id());
            let test = Self(std::env::temp_dir().join(folder));
            fs::create_dir_all(test.0.join("wallpapers")).unwrap();
            let file = test.0.join("program");
            fs::write(&file, format!("#!/bin/sh\n{program}\n")).unwrap();
            fs::set_permissions(&file, fs::Permissions::from_mode(0o755)).unwrap();
            image::RgbImage::from_pixel(640, 360, image::Rgb([200, 20, 20]))
                .save(test.0.join("red.jpg"))
                .unwrap();
            fs::write(test.0.join("My video.mp4"), "a video").unwrap();
            fs::write(test.0.join("fun.gif"), "a gif").unwrap();
            test
        }

        fn add(&self, file: &str) -> Result<Wallpaper, String> {
            self.add_new(&New::File(self.0.join(file)))
        }

        fn add_new(&self, new: &New) -> Result<Wallpaper, String> {
            let places = Places {
                folder: &self.0.join("wallpapers"),
                program: &self.0.join("program"),
            };
            add(new, &places)
        }

        fn wallpapers(&self) -> usize {
            fs::read_dir(self.0.join("wallpapers")).unwrap().count()
        }
    }

    impl Drop for Test {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// A window with the settings in this folder.
    fn window(folder: &Path) -> Page {
        let config = cosmic_config::Config::with_custom_path(CONFIG, 1, folder.into()).unwrap();
        Page {
            settings: Settings::get_entry(&config).unwrap_or_else(|(_, settings)| settings),
            config: Some(config),
            ..Page::new()
        }
    }

    impl Page {
        /// With a disk that is quick. The one of `update` never gets ready.
        fn act(&mut self, message: Message) {
            let _ = self.update(message);
            self.finish();
        }

        fn finish(&mut self) {
            while self.saving {
                let done = self.unsaved.work(self.config.as_ref().unwrap());
                let _ = self.update(Message::Saved(done));
            }
        }
    }

    fn wallpaper(id: &str) -> Message {
        Message::Added(Ok(Wallpaper {
            id: id.into(),
            name: id.into(),
            moving: true,
            ..Wallpaper::default()
        }))
    }

    fn ids(page: &Page) -> Vec<&str> {
        let list = page.settings.list.iter();
        list.map(|wallpaper| wallpaper.id.as_str()).collect()
    }

    #[test]
    fn two_windows_keep_each_others_wallpapers() {
        let test = Test::new("two", "");
        let (mut one, mut two) = (window(&test.0), window(&test.0));
        one.act(wallpaper("test-1"));
        two.act(wallpaper("test-2")); // before it heard of the first one
        assert_eq!(ids(&two), ["test-1", "test-2"]);
        one.act(Message::Remove("test-1".into()));
        assert_eq!(ids(&one), ["test-2"]);
        two.act(Message::Changed);
        assert_eq!(ids(&two), ["test-2"]);
        assert_eq!(ids(&window(&test.0)), ["test-2"]);
    }

    #[test]
    fn wallpapers_can_be_dragged_into_another_order() {
        let test = Test::new("order", "");
        let mut one = window(&test.0);
        for id in ["sea", "sky", "sun"] {
            one.act(wallpaper(id));
        }
        let mut two = window(&test.0);
        two.act(wallpaper("moon")); // the first window does not know it yet
        let order = ["sun", "sea", "sky"].map(String::from);
        one.act(Message::Order(order.into()));
        assert_eq!(ids(&one), ["sun", "sea", "sky", "moon"]);
        assert_eq!(ids(&window(&test.0)), ids(&one));
        // Without a choice the first one is shown, and that would be another one now.
        assert_eq!(window(&test.0).settings.shown().unwrap().id, "sea");
    }

    #[test]
    fn a_wallpaper_can_be_disabled_without_removing_it() {
        let test = Test::new("disabled", "");
        let mut page = window(&test.0);
        for id in ["sea", "sky", "sun"] {
            page.act(wallpaper(id));
        }
        let saved = || window(&test.0).settings;
        page.act(Message::Enable("sky".into(), false));
        assert_eq!(ids(&page), ["sea", "sky", "sun"]);
        assert!(saved().list[1].disabled);
        assert_eq!(saved().shown().unwrap().id, "sea");
        page.act(Message::Enable("sea".into(), false));
        assert_eq!(saved().shown().unwrap().id, "sun");
        // What is on the screen stays there.
        page.act(Message::Enable("sea".into(), true));
        assert_eq!(saved().shown().unwrap().id, "sun");
        page.act(Message::Enable("sea".into(), false));
        page.act(Message::Enable("sun".into(), false));
        assert_eq!(saved().shown(), None);
        page.act(Message::Enable("sky".into(), true));
        assert_eq!(saved().shown().unwrap().id, "sky");
    }

    #[test]
    fn a_disabled_one_can_be_changed_without_showing_it() {
        let test = Test::new("edit", "");
        let mut page = window(&test.0);
        for id in ["sea", "sky", "sun"] {
            page.act(wallpaper(id));
        }
        let saved = || window(&test.0).settings;
        let chosen = |page: &Page| page.chosen().map(|chosen| chosen.id.clone());
        let gray = Look {
            saturation: 0.0,
            ..Look::default()
        };
        page.act(Message::Enable("sky".into(), false));
        assert_eq!(chosen(&page).as_deref(), Some("sea"));
        page.act(Message::Edit("sky".into()));
        assert_eq!(chosen(&page).as_deref(), Some("sky"));
        page.act(Message::Look(gray));
        page.act(Message::Save);
        let now = saved();
        assert_eq!(now.shown().unwrap().id, "sea");
        assert_eq!(now.list[1].look, gray);
        assert_eq!(now.list[0].look, Look::default());
        // What happens to the others changes nothing.
        page.act(Message::Enable("sea".into(), false));
        assert_eq!(saved().shown().unwrap().id, "sun");
        assert_eq!(chosen(&page).as_deref(), Some("sky"));
        page.act(Message::Show("sun".into()));
        assert_eq!(chosen(&page).as_deref(), Some("sun"));
        // Enabled, it is one of many again, also when it is disabled later.
        page.act(Message::Edit("sky".into()));
        page.act(Message::Enable("sky".into(), true));
        page.act(Message::Enable("sky".into(), false));
        assert_eq!(chosen(&page).as_deref(), Some("sun"));
        page.act(Message::Edit("sky".into()));
        page.act(Message::Remove("sky".into()));
        assert_eq!(chosen(&page).as_deref(), Some("sun"));
        // Without any that is shown there is still this one.
        page.act(Message::Enable("sun".into(), false));
        assert_eq!(chosen(&page), None);
        page.act(Message::Edit("sun".into()));
        assert_eq!(chosen(&page).as_deref(), Some("sun"));
    }

    #[test]
    fn all_windows_shuffle_in_the_same_round() {
        let test = Test::new("shuffle", "");
        let mut page = window(&test.0);
        for id in ["sea", "sky", "sun"] {
            page.act(wallpaper(id));
        }
        page.act(Message::Shuffle(true));
        let mut seen = vec![String::from("sea")];
        for _ in 0..2 {
            let mut page = window(&test.0);
            page.act(Message::Next);
            seen.push(window(&test.0).settings.current);
        }
        seen.sort();
        assert_eq!(seen, ["sea", "sky", "sun"]);
    }

    #[test]
    fn the_window_goes_on_while_the_disk_is_busy() {
        let test = Test::new("busy", "");
        let mut one = window(&test.0);
        for id in ["sea", "sky", "sun"] {
            one.act(wallpaper(id));
        }
        let mut two = window(&test.0);
        let gray = Look {
            saturation: 0.0,
            ..Look::default()
        };
        let _ = one.update(Message::Enable("sun".into(), false));
        let _ = one.update(Message::On(true));
        let _ = one.update(Message::Look(gray));
        let _ = one.update(Message::Save);
        two.act(Message::Remove("sky".into()));
        let _ = one.update(Message::Changed); // by the other window, and the disk does not know ours yet
        assert!(one.settings.on && one.settings.list[2].disabled);
        assert_eq!(one.settings.list[0].look, gray);
        assert!(!window(&test.0).settings.on);
        one.finish();
        let saved = window(&test.0).settings;
        assert_eq!(saved, one.settings);
        assert!(saved.on && saved.list[1].disabled);
        assert_eq!(saved.list[0].look, gray);
        assert_eq!(ids(&one), ["sea", "sun"]);
    }

    #[test]
    fn closing_saves_what_is_left() {
        let test = Test::new("close", "");
        let mut page = window(&test.0);
        let _ = page.update(wallpaper("sea"));
        let _ = page.update(Message::On(true));
        page.close();
        assert_eq!(window(&test.0).settings, page.settings);
        assert_eq!(ids(&page), ["sea"]);
    }

    #[test]
    fn a_look_that_is_not_saved_yet_stays() {
        let test = Test::new("look", "");
        let blur = Look {
            blur: 0.5,
            ..Look::default()
        };
        let mut one = window(&test.0);
        one.act(wallpaper("test-1"));
        one.act(wallpaper("test-2"));
        let mut two = window(&test.0);
        one.act(Message::Look(blur)); // of the first one, because nothing was chosen yet
        two.act(Message::Remove("test-2".into()));
        one.act(Message::Changed);
        assert_eq!(ids(&one), ["test-1"]);
        assert_eq!(one.settings.list[0].look, blur);
        one.close();
        two.act(Message::Changed);
        assert_eq!(two.settings.list[0].look, blur);
        assert_eq!(ids(&two), ["test-1"]);
    }

    #[test]
    fn a_look_belongs_to_one_wallpaper_or_to_all() {
        let mut page = page(&["one", "two", "three"]);
        let gray = Look {
            saturation: 0.0,
            ..Look::default()
        };
        let grays = |page: &Page| {
            let list = page.settings.list.iter();
            list.map(|w| w.look == gray).collect::<Vec<_>>()
        };
        page.act(Message::Show("two".into()));
        page.act(Message::Look(gray));
        assert_eq!(grays(&page), [false, true, false]);
        page.settings.list[2].look.loop_fade = 0.0;
        page.act(Message::LookForAll);
        // Whether a video needs a loop fade has nothing to do with the others.
        assert_eq!(page.settings.list[2].look.loop_fade, 0.0);
        page.settings.list[2].look.loop_fade = gray.loop_fade;
        assert_eq!(grays(&page), [true; 3]);
    }

    /// A wallpaper with these files that plays the first one of them
    fn with_files(test: &Test, id: &str, files: &[&str]) -> Wallpaper {
        let folder = test.0.join("wallpapers").join(id);
        fs::create_dir_all(&folder).unwrap();
        for file in files {
            fs::write(folder.join(file), "").unwrap();
        }
        Wallpaper {
            id: id.into(),
            file: folder.join(files[0]).to_str().unwrap().into(),
            ..Wallpaper::default()
        }
    }

    fn plays(wallpaper: &Wallpaper) -> &str {
        let file = Path::new(&wallpaper.file).file_name();
        file.unwrap().to_str().unwrap()
    }

    #[test]
    fn the_improved_copy_can_be_switched_off_and_on() {
        let test = Test::new("switch", "");
        let mut page = window(&test.0);
        let files = ["smooth.mp4", "wallpaper.webm", "picture.jpg"];
        for id in ["sky", "sea"] {
            page.act(Message::Added(Ok(with_files(&test, id, &files))));
        }
        page.act(Message::Play(false)); // the first one, because nothing was chosen yet
        assert_eq!(plays(&page.settings.list[0]), "wallpaper.webm");
        page.act(Message::Play(true));
        assert_eq!(plays(&page.settings.list[0]), "smooth.mp4");
        // The best one of them
        fs::write(page.settings.list[0].improved(), "").unwrap();
        page.act(Message::Play(false));
        page.act(Message::Play(true));
        assert_eq!(plays(&page.settings.list[0]), "improved-around.mp4");
        assert_eq!(plays(&page.settings.list[1]), "smooth.mp4");
        assert_eq!(window(&test.0).settings.list, page.settings.list);
    }

    #[test]
    fn all_copies_can_be_deleted() {
        let test = Test::new("delete-copy", "");
        let mut page = window(&test.0);
        let files = [
            "improved-around.mp4",
            "smooth.mp4",
            "wallpaper-around.mp4",
            "wallpaper.webm",
        ];
        page.act(Message::Added(Ok(with_files(&test, "one", &files))));
        let of = |name: &str| test.0.join("wallpapers/one").join(name);
        page.act(Message::RemoveCopy("one".into()));
        assert_eq!(plays(&page.settings.list[0]), "wallpaper.webm");
        assert!(of("wallpaper.webm").exists());
        assert!(!files[..3].iter().any(|file| of(file).exists()));
        assert_eq!(page.problem, None);
        // Without the original it is the only one there is.
        fs::rename(of("wallpaper.webm"), of("smooth.mp4")).unwrap();
        page.act(Message::Play(true));
        page.act(Message::RemoveCopy("one".into()));
        assert!(of("smooth.mp4").exists() && page.settings.list[0].is_copy());
        assert!(page.problem.is_some());
        // It stays as well if the list can't be saved, because that still has it.
        fs::write(of("wallpaper.webm"), "").unwrap();
        let settings = page.config.as_ref().unwrap().user_path().unwrap();
        let allow = |mode| fs::set_permissions(settings, fs::Permissions::from_mode(mode)).unwrap();
        allow(0o555);
        let mut page = window(&test.0);
        page.act(Message::RemoveCopy("one".into()));
        allow(0o755);
        assert!(of("smooth.mp4").exists());
        assert!(page.problem.unwrap().contains("could not be saved"));
    }

    #[test]
    fn a_trash_can_asks_and_means_the_one_it_was_clicked_for() {
        let test = Test::new("trash", "");
        let mut page = window(&test.0);
        for id in ["one", "two"] {
            let wallpaper = with_files(&test, id, &["smooth.mp4", "wallpaper.webm"]);
            page.act(Message::Added(Ok(wallpaper)));
        }
        let copy = |id: &str| test.0.join("wallpapers").join(id).join("smooth.mp4");
        let ask = |message| Message::Ask(Some(Box::new(message)));
        page.act(ask(Message::RemoveCopy("one".into())));
        assert!(copy("one").exists());
        page.act(Message::Show("two".into())); // the service shows the next one meanwhile
        let yes = page.asking.clone().unwrap();
        page.act(yes);
        assert!(!copy("one").exists() && copy("two").exists());
        assert!(!page.settings.list[0].is_copy() && page.settings.list[1].is_copy());
        assert!(page.asking.is_none());
        page.act(ask(Message::Remove("one".into())));
        assert_eq!(ids(&page), ["one", "two"]);
        page.act(Message::Ask(None));
        assert!(page.asking.is_none());
        page.act(ask(Message::Remove("one".into())));
        page.act(Message::Remove("one".into()));
        assert_eq!(ids(&page), ["two"]);
        assert!(page.asking.is_none());
    }

    #[test]
    fn a_deleted_wallpaper_needs_no_ai() {
        let test = Test::new("deleted", "");
        let mut page = window(&test.0);
        for id in ["one", "two"] {
            page.act(wallpaper(id));
        }
        let making = Making {
            id: "one".into(),
            process: 1,
            ..Making::default()
        };
        page.save("making", Some(making.clone())); // as the job does it
        page.finish();
        page.act(Message::Changed);
        page.act(Message::Remove("two".into()));
        assert_eq!(window(&test.0).settings.making, Some(making));
        page.act(Message::Remove("one".into()));
        assert_eq!(page.settings.making, None);
        assert_eq!(window(&test.0).settings.making, None);
    }

    #[test]
    fn what_cant_start_is_not_shown_as_running() {
        let mut page = page(&["one"]);
        page.act(Message::Improve("one".into()));
        assert_eq!(page.settings.making.as_ref().unwrap().id, "one");
        page.act(Message::Problem("no systemd".into()));
        assert_eq!(page.settings.making, None);
    }

    #[test]
    fn a_double_click_on_stop_does_not_start_it_again() {
        let mut page = page(&["one"]);
        page.act(Message::Improve("one".into()));
        page.act(Message::StopImproving);
        page.act(Message::Improve("one".into())); // now this button is at the same place
        assert_eq!(page.settings.making, None);
        page.act(Message::Stopped);
        page.act(Message::Improve("one".into()));
        assert!(page.settings.making.is_some());
    }

    #[test]
    fn graphics_are_saved_and_followed() {
        let test = Test::new("graphics", "");
        let (mut one, mut two) = (window(&test.0), window(&test.0));
        let slow = Graphics {
            fps: 30,
            ..Graphics::default()
        };
        one.act(Message::Graphics(slow));
        one.act(Message::Changed); // something else changed before it is saved
        assert_eq!(one.settings.graphics, slow);
        one.act(Message::Save);
        two.act(Message::Changed);
        assert_eq!(two.settings.graphics, slow);
    }

    #[test]
    fn a_list_that_cant_be_read_is_not_taken_over() {
        let test = Test::new("unreadable", "");
        let mut one = window(&test.0);
        one.act(wallpaper("test-1"));
        let list = test.0.join(format!("cosmic/{CONFIG}/v1/list"));
        fs::write(&list, "broken").unwrap();
        one.act(Message::Changed);
        one.act(wallpaper("test-2"));
        assert_eq!(ids(&window(&test.0)), ["test-1", "test-2"]);
    }

    #[test]
    fn a_broken_file_leaves_nothing_behind() {
        let test = Test::new("broken", "echo 'Error: This is not a video' >&2; exit 1");
        let problem = test.add("My video.mp4").unwrap_err();
        assert!(problem.contains("My video.mp4"), "{problem}");
        assert!(problem.ends_with("This is not a video"), "{problem}");
        assert!(test.add("fun.gif").is_err());
        assert!(test.add("missing.mp4").is_err());
        assert_eq!(test.wallpapers(), 0);
        assert!(test.0.join("My video.mp4").exists());
    }

    #[test]
    fn the_login_screen_changes_only_with_the_password() {
        let test = Test::new(
            "login",
            r#"echo "$@" >>"$(dirname "$0")/asked"; read -r code <"$(dirname "$0")/code"; echo "No wonder" >&2; exit $code"#,
        );
        let set = |code: &str, on| {
            fs::write(test.0.join("code"), format!("{code}\n")).unwrap();
            set_login(&test.0.join("program"), Path::new("/login-screen.sh"), on)
        };
        assert_eq!(set("0", true), Ok(()));
        assert_eq!(set("126", false), Ok(())); // closed
        assert!(set("127", true).unwrap_err().ends_with("No wonder"));
        let asked = fs::read_to_string(test.0.join("asked")).unwrap();
        assert_eq!(
            asked,
            "/login-screen.sh\n/login-screen.sh --remove\n/login-screen.sh\n"
        );
    }

    #[test]
    fn says_when_the_service_is_missing() {
        let test = Test::new("missing", "");
        fs::remove_file(test.0.join("program")).unwrap();
        let problem = test.add("My video.mp4").unwrap_err();
        assert!(problem.contains("install.sh"), "{problem}");
        assert_eq!(test.wallpapers(), 0);
    }

    #[test]
    fn a_good_file_gets_a_folder_with_everything() {
        let test = Test::new(
            "good",
            r#"[ "$1" = --picture ] && cp "$(dirname "$0")/red.jpg" "$3" && echo moving"#,
        );
        let wallpaper = test.add("My video.mp4").unwrap();
        assert_eq!(wallpaper.name, "My video");
        assert!(wallpaper.moving);
        assert_eq!(fs::read_to_string(&wallpaper.file).unwrap(), "a video");
        let folder = test.0.join("wallpapers").join(&wallpaper.id);
        assert!(Path::new(&wallpaper.file).starts_with(&folder));
        assert_eq!(wallpaper.picture(), folder.join("picture.jpg"));
        assert!(wallpaper.picture().exists());
        assert!(folder.join("small.jpg").exists());

        // The same file again is another wallpaper.
        assert_ne!(test.add("My video.mp4").unwrap().id, wallpaper.id);
        assert_eq!(test.wallpapers(), 2);
    }

    #[test]
    fn a_video_that_loops_by_itself_gets_no_fade() {
        let fade = |name: &str, answer: &str| {
            let program = format!(
                r#"case "$1" in
                    --picture) cp "$(dirname "$0")/red.jpg" "$3"; echo moving;;
                    --seamless) {answer};;
                esac"#
            );
            let test = Test::new(name, &program);
            test.add("My video.mp4").unwrap().look.loop_fade
        };
        assert_eq!(fade("loops", "echo true"), 0.0);
        assert_eq!(fade("jumps", "echo false"), Look::default().loop_fade);
        assert_eq!(fade("old-service", "exit 1"), Look::default().loop_fade);
    }

    fn steam(number: &str, name: &str, file: &Path) -> steam::Item {
        steam::Item {
            id: number.into(),
            name: name.into(),
            file: file.into(),
            preview: None,
            scene: kosmicengine::is_scene(file),
        }
    }

    /// A scene as Steam has it
    fn scene(test: &Test) -> New {
        let folder = test.0.join("steam");
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("gifscene.pkg"), "a scene").unwrap();
        fs::write(folder.join("project.json"), "its options").unwrap();
        New::Steam(steam("7", "Snow", &folder.join("gifscene.pkg")))
    }

    #[test]
    fn a_scene_comes_with_its_options_and_how_long_it_opens() {
        let test = Test::new(
            "scene",
            r#"[ "$1" = --picture ] && [ -e "$(dirname "$2")/project.json" ] || echo no >"$(dirname "$0")/asked"
            cp "$(dirname "$0")/red.jpg" "$3" && echo moving 10.7"#,
        );
        let wallpaper = test.add_new(&scene(&test)).unwrap();
        assert_eq!((&*wallpaper.id, &*wallpaper.name), ("steam-7", "Snow"));
        assert!(wallpaper.is_scene() && wallpaper.moving);
        assert_eq!((wallpaper.intro, wallpaper.look.loop_fade), (10.7, 0.0));
        let file = Path::new(&wallpaper.file);
        assert_eq!(fs::read_to_string(file).unwrap(), "a scene");
        let options = fs::read_to_string(file.with_file_name("project.json"));
        assert_eq!(options.unwrap(), "its options");
        assert!(wallpaper.picture().ends_with("picture.jpg") && wallpaper.picture().exists());
        assert!(!test.0.join("asked").exists()); // it has no end that could go into its start
    }

    #[test]
    fn a_scene_that_does_not_start_is_not_added() {
        let test = Test::new(
            "scene-broken",
            "echo 'Error: It does not start' >&2; exit 1",
        );
        let problem = test.add_new(&scene(&test)).unwrap_err();
        assert_eq!(problem, "“Snow” can't be used: It does not start");
        assert_eq!(test.wallpapers(), 0);
    }

    #[test]
    fn scenes_wait_for_their_player() {
        let mut page = page(&[]);
        let (video, scene) = (
            steam("1", "sea", Path::new("a.mp4")),
            steam("2", "sky", Path::new("a.pkg")),
        );
        let found = steam::Found {
            items: vec![video.clone(), scene.clone()],
            webs: 0,
        };
        page.act(Message::Found(found.clone(), Some(Missing::Player)));
        assert!(page.can_add(&video) && !page.can_add(&scene));
        page.act(Message::GetPlayer);
        assert!(page.getting);
        page.act(Message::GotPlayer(Err("No internet".into())));
        assert!(!page.getting && page.problem.as_deref() == Some("No internet"));
        assert!(!page.can_add(&scene));
        page.act(Message::GetPlayer);
        assert_eq!(page.problem, None);
        page.act(Message::GotPlayer(Ok(())));
        page.act(Message::Found(found, None));
        assert!(!page.getting && page.can_add(&scene));
    }

    /// It looks again after every change of the settings.
    #[test]
    fn the_service_hears_that_the_player_is_there() {
        let test = Test::new("heard", "");
        let mut page = window(&test.0);
        let current = test.0.join(format!("cosmic/{CONFIG}/v1/current"));
        page.act(Message::GotPlayer(Err("No internet".into())));
        assert!(!current.exists());
        page.act(Message::GotPlayer(Ok(())));
        assert!(current.exists());
    }

    /// What its maker lets others change
    fn own() -> Vec<Own> {
        let file =
            std::env::temp_dir().join(format!("kosmic-page-own-{:?}.json", thread::current().id()));
        let about = r#"{"general": {"properties": {
            "clock": {"order": 1, "text": "Clock", "type": "bool", "value": false},
            "size": {"condition": "clock.value == true", "max": 1, "min": 0, "order": 2, "step": 0.1, "text": "Size", "type": "slider", "value": 0.5},
            "paint": {"order": 3, "text": "Paint", "type": "color", "value": "1 0 0"}}}}"#;
        fs::write(&file, about).unwrap();
        let own = options::read(&file, &HashMap::new());
        fs::remove_file(file).unwrap();
        own
    }

    /// A page where a scene with these is shown, and another one in the list
    fn with_options(test: &Test) -> Page {
        let mut page = window(&test.0);
        for id in ["rain", "other"] {
            let mut scene = with_files(test, id, &["wallpaper.pkg"]);
            scene.moving = true;
            page.act(Message::Added(Ok(scene)));
        }
        page.act(Message::Scene("rain".into(), own()));
        page
    }

    /// What is different in this scene, on the disk
    fn saved(test: &Test, id: &str) -> Vec<(String, String)> {
        let page = window(&test.0);
        page.wallpaper(id)
            .unwrap()
            .options
            .clone()
            .into_iter()
            .collect()
    }

    #[test]
    fn options_of_a_scene_are_saved_if_they_differ() {
        let test = Test::new("own", "");
        let mut page = with_options(&test);
        let change = |name: &str, value: &str| Message::Own(name.into(), value.into());
        let pair = |name: &str, value: &str| (name.to_string(), value.to_string());
        page.act(change("clock", "true"));
        page.act(change("size", "0.7"));
        assert!(page.save_pending && saved(&test, "rain").is_empty()); // in a moment
        page.act(Message::Save);
        assert_eq!(
            saved(&test, "rain"),
            [pair("clock", "true"), pair("size", "0.7")]
        );
        assert!(saved(&test, "other").is_empty());
        page.act(change("size", "0.50"));
        page.act(change("nobody", "1")); // has no such thing
        page.act(Message::Save);
        assert_eq!(saved(&test, "rain"), [pair("clock", "true")]);
        page.act(Message::OwnNormal);
        page.act(Message::Save);
        assert!(saved(&test, "rain").is_empty());
    }

    #[test]
    fn a_look_and_options_change_together() {
        let test = Test::new("own-look", "");
        let mut page = with_options(&test);
        let gray = Look {
            saturation: 0.0,
            ..Look::default()
        };
        page.act(Message::Own("clock".into(), "true".into()));
        page.act(Message::Look(gray));
        page.act(Message::Changed); // from someone else, before this is saved
        page.act(Message::Save);
        assert_eq!(saved(&test, "rain").len(), 1);
        assert_eq!(window(&test.0).settings.list[0].look, gray);
    }

    #[test]
    fn what_matters_now_can_be_changed() {
        let test = Test::new("own-shown", "");
        let mut page = with_options(&test);
        let names = |page: &Page| {
            let scene = page.scene.as_ref().unwrap();
            let shown = options::shown(&scene.all, &page.chosen().unwrap().options);
            shown
                .into_iter()
                .map(|own| own.name.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(names(&page), ["clock", "paint"]);
        page.act(Message::Own("clock".into(), "true".into()));
        assert_eq!(names(&page), ["clock", "size", "paint"]);
    }

    #[test]
    fn a_picked_color_is_an_option() {
        let test = Test::new("own-color", "");
        let mut page = with_options(&test);
        let typed = |which, text: &str| {
            Message::Color("paint".into(), color::Change::Typed(which, text.into()))
        };
        page.act(Message::ShowPicker(Some("paint".into())));
        page.act(typed(2, "51"));
        page.act(Message::Save);
        assert_eq!(
            saved(&test, "rain"),
            [("paint".to_string(), "1 0 0.2".to_string())]
        );
        page.act(typed(2, "0"));
        page.act(Message::Save);
        assert!(saved(&test, "rain").is_empty());
    }

    #[test]
    fn options_belong_to_the_scene_that_is_chosen() {
        let test = Test::new("own-other", "");
        let mut page = with_options(&test);
        let open = |page: &Page| page.scene.as_ref().is_some_and(|scene| scene.open);
        page.act(Message::Options(true));
        assert!(open(&page));
        page.act(Message::Options(false));
        assert!(!open(&page));
        page.act(Message::Options(true));
        // The timer went on.
        page.act(Message::Show("other".into()));
        assert!(!open(&page) && page.scene.as_ref().unwrap().id == "other");
        // What was read for the first one comes too late.
        page.act(Message::Scene("rain".into(), own()));
        assert!(page.scene.as_ref().unwrap().all.is_empty());
        page.act(Message::Own("clock".into(), "true".into()));
        page.act(Message::Save);
        assert!(saved(&test, "rain").is_empty() && saved(&test, "other").is_empty());
        page.act(Message::Remove("other".into()));
        page.act(Message::Remove("rain".into()));
        assert!(page.scene.is_none());
        page.act(Message::Own("clock".into(), "true".into())); // from a page that is just closing
        page.act(Message::OwnNormal);
        assert!(ids(&page).is_empty());
    }

    #[test]
    fn a_script_gets_the_player() {
        let test = Test::new("player", "");
        let get = |script: &str| {
            let file = test.0.join("scene-player.sh");
            fs::write(&file, format!("#!/bin/sh\n{script}\n")).unwrap();
            fs::set_permissions(&file, fs::Permissions::from_mode(0o755)).unwrap();
            let (folder, program) = (&test.0.join("wallpapers"), &test.0.join("program"));
            get_player(&Places { folder, program })
        };
        assert_eq!(get("exit 0"), Ok(()));
        let problem = "echo 'The download is not the right one.' >&2; exit 1";
        assert_eq!(
            get(problem).unwrap_err(),
            "The download is not the right one."
        );
    }

    #[test]
    fn videos_and_scenes_can_be_told_apart() {
        let mut page = page(&[]);
        let (video, scene) = (
            steam("1", "sea", Path::new("a.mp4")),
            steam("2", "sky", Path::new("a.pkg")),
        );
        let names = |page: &Page| {
            page.named("s")
                .map(|item| item.name.clone())
                .collect::<Vec<_>>()
        };
        let found = |items: Vec<steam::Item>| Message::Found(steam::Found { items, webs: 0 }, None);
        page.act(found(vec![video.clone(), scene]));
        assert!(page.has_both_kinds());
        for (kind, all) in [(0, vec!["sea", "sky"]), (1, vec!["sea"]), (2, vec!["sky"])] {
            page.act(Message::Kind(kind));
            assert_eq!(names(&page), all, "{}", KINDS[kind]);
        }
        // With only one kind there is nothing to choose, and nothing hidden.
        page.act(found(vec![video]));
        assert!(!page.has_both_kinds());
        assert_eq!(names(&page), ["sea"]);
    }

    #[test]
    fn one_from_steam_takes_no_space_and_leaves_the_file_alone() {
        let test = Test::new(
            "steam",
            r#"[ "$1" = --picture ] && cp "$(dirname "$0")/red.jpg" "$3" && echo moving"#,
        );
        let file = test.0.join("My video.mp4");
        let new = New::Steam(steam("123", "Ocean: 4K/60", &file));
        let inode = |file: &Path| fs::metadata(file).unwrap().ino();
        let wallpaper = test.add_new(&new).unwrap();
        assert_eq!(
            (&*wallpaper.id, &*wallpaper.name),
            ("steam-123", "Ocean: 4K/60")
        );
        assert_eq!(inode(Path::new(&wallpaper.file)), inode(&file));
        // An old folder that is still there is not in the way.
        assert_eq!(test.add_new(&new).unwrap().id, "steam-123-2");
        remove("steam-123", &test.0.join("wallpapers")).unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "a video");
        // The user may still change a file of their own, so that is copied.
        let mine = test.add("My video.mp4").unwrap();
        assert_ne!(inode(Path::new(&mine.file)), inode(&file));
    }

    #[test]
    fn one_from_steam_on_another_drive_is_copied() {
        let test = Test::new(
            "drive",
            r#"[ "$1" = --picture ] && cp "$(dirname "$0")/red.jpg" "$3" && echo moving"#,
        );
        let drive = PathBuf::from(format!("/dev/shm/kosmic-page-{}.mp4", std::process::id()));
        fs::write(&drive, "a video").unwrap();
        assert!(fs::hard_link(&drive, test.0.join("link")).is_err());
        let wallpaper = test.add_new(&New::Steam(steam("1", "Ocean", &drive)));
        fs::remove_file(&drive).unwrap();
        assert_eq!(
            fs::read_to_string(wallpaper.unwrap().file).unwrap(),
            "a video"
        );
    }

    #[test]
    fn a_private_one_from_steam_is_copied() {
        let test = Test::new(
            "private",
            r#"[ "$1" = --picture ] && cp "$(dirname "$0")/red.jpg" "$3" && echo moving"#,
        );
        let file = test.0.join("My video.mp4");
        fs::set_permissions(&file, fs::Permissions::from_mode(0o700)).unwrap();
        let wallpaper = test.add_new(&New::Steam(steam("1", "Ocean", &file)));
        assert_eq!(fs::metadata(&file).unwrap().nlink(), 1);
        assert!(Path::new(&wallpaper.unwrap().file).exists());
    }

    #[test]
    fn a_broken_one_from_steam_is_told_by_its_name() {
        let test = Test::new("steam-broken", "echo 'Error: Not a video' >&2; exit 1");
        let video = steam("1", "Ocean", &test.0.join("My video.mp4"));
        let problem = test.add_new(&New::Steam(video)).unwrap_err();
        assert_eq!(problem, "“Ocean” can't be used: Not a video");
        assert_eq!(test.wallpapers(), 0);
        assert!(test.0.join("My video.mp4").exists());
    }

    #[test]
    fn several_from_steam_wait_in_line_and_can_come_again() {
        let mut page = page(&["other", "steam-22"]);
        let [one, two] = ["1", "2"].map(|id| steam(id, id, Path::new("a.mp4")));
        assert!(!page.is_added(&two) && !page.waits(&two)); // 22 is another one
        for video in [&one, &two, &two] {
            page.act(Message::AddFromSteam(video.clone()));
        }
        assert_eq!(page.adding.len(), 2);
        assert!(page.waits(&one) && page.waits(&two));
        page.act(wallpaper("steam-1"));
        assert!(page.is_added(&one) && !page.waits(&one) && page.waits(&two));
        page.act(wallpaper("steam-2-3"));
        assert!(page.is_added(&two) && page.adding.is_empty());
        page.act(Message::AddFromSteam(two.clone()));
        assert!(page.adding.is_empty());
        page.act(Message::Remove("steam-1".into()));
        assert!(!page.is_added(&one) && page.is_added(&two));
        page.act(Message::AddFromSteam(one.clone()));
        assert!(page.waits(&one));
    }

    #[test]
    fn the_page_for_steam_opens_and_finds_by_name() {
        let mut page = page(&[]);
        let videos = ["Ocean", "星空 at Night", "Night City"];
        let found = steam::Found {
            items: videos.map(|name| steam(name, name, Path::new(""))).into(),
            ..Default::default()
        };
        page.act(Message::Found(found, None));
        assert_eq!(page.search, None);
        page.act(Message::Steam(Some(String::new())));
        assert_eq!(page.search.as_deref(), Some(""));
        let names = |search: &str| -> Vec<_> {
            let found = page.named(search);
            found.map(|video| video.name.as_str()).collect()
        };
        assert_eq!(names(""), videos);
        assert_eq!(names(" night "), ["星空 at Night", "Night City"]);
        assert_eq!(names("星"), ["星空 at Night"]);
        assert_eq!(names("forest"), [""; 0]);
        page.act(Message::Steam(None));
        assert_eq!(page.search, None);
    }

    #[test]
    fn every_preview_is_made_once() {
        let mut page = page(&[]);
        let mut videos = ["1", "2", "3"].map(|id| steam(id, id, Path::new("")));
        videos[0].preview = Some("1.gif".into());
        videos[2].preview = Some("3.gif".into());
        let found = steam::Found {
            items: videos.into(),
            ..Default::default()
        };
        // Only the page needs them.
        page.act(Message::Found(found.clone(), None));
        assert!(page.previews.is_empty());
        page.act(Message::Steam(Some(String::new())));
        page.act(Message::Found(found.clone(), None));
        let made = |page: &Page| {
            let mut made: Vec<_> = page.previews.keys().cloned().collect();
            made.sort();
            made
        };
        assert_eq!(made(&page), ["1"]);
        let handle = Handle::from_rgba(1, 1, vec![0; 4]);
        page.act(Message::Preview("1".into(), Some(handle)));
        assert_eq!(made(&page), ["1", "3"]);
        page.act(Message::Preview("3".into(), None));
        page.act(Message::Found(found, None));
        assert!(page.previews["1"].is_some() && page.previews["3"].is_none());
        assert_eq!(made(&page), ["1", "3"]);
    }

    #[test]
    fn a_picture_is_shown_as_it_is() {
        let test = Test::new("still", r#"cp "$2" "$3" && echo still"#);
        let wallpaper = test.add("red.jpg").unwrap();
        assert!(!wallpaper.moving);
        assert_eq!(wallpaper.picture(), Path::new(&wallpaper.file));
    }

    #[test]
    fn a_gif_is_replaced_by_its_video() {
        let test = Test::new(
            "gif",
            r#"case "$1" in
                --film) echo "a video" > "$3";;
                --picture) cp "$(dirname "$0")/red.jpg" "$3"; echo moving;;
            esac"#,
        );
        let wallpaper = test.add("fun.gif").unwrap();
        assert!(wallpaper.file.ends_with(".webm"));
        assert_eq!(fs::read_to_string(&wallpaper.file).unwrap(), "a video\n");
        let folder = test.0.join("wallpapers").join(&wallpaper.id);
        let gif = |entry: fs::DirEntry| entry.path().extension().is_some_and(|end| end == "gif");
        assert!(
            !fs::read_dir(folder)
                .unwrap()
                .any(|entry| gif(entry.unwrap()))
        );
        assert_eq!(wallpaper.name, "fun");
    }

    /// A page with these wallpapers, which saves nothing
    fn page(ids: &[&str]) -> Page {
        let wallpaper = |id: &&str| Wallpaper {
            id: id.to_string(),
            moving: true,
            ..Wallpaper::default()
        };
        Page {
            config: None,
            settings: Settings {
                list: ids.iter().map(wallpaper).collect(),
                ..Settings::default()
            },
            ..Page::new()
        }
    }

    #[test]
    fn next_goes_on_from_the_one_that_is_shown() {
        let mut page = page(&["one", "two", "three"]);
        for next in ["two", "three", "one"] {
            page.act(Message::Next);
            assert_eq!(page.settings.current, next);
        }
    }

    #[test]
    fn remove_stays_in_its_own_folder() {
        let test = Test::new("remove", "");
        let folder = test.0.join("wallpapers");
        fs::create_dir_all(folder.join("one")).unwrap();
        fs::create_dir_all(folder.join("two")).unwrap();
        for id in [
            "",
            ".",
            "..",
            "../wallpapers",
            "one/..",
            "/",
            test.0.to_str().unwrap(),
        ] {
            assert!(remove(id, &folder).is_err(), "{id}");
        }
        assert_eq!(test.wallpapers(), 2);
        remove("one", &folder).unwrap();
        assert_eq!(test.wallpapers(), 1);
        remove("one", &folder).unwrap(); // gone already
    }
}
