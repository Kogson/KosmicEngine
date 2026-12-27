// SPDX-License-Identifier: GPL-3.0-only

//! The page for the wallpapers, in a window of its own and in Kosmic. The service `kosmicengine` shows them and follows
//! every change right away.

mod colors;

use std::{
    collections::VecDeque,
    ffi::OsStr,
    fs, io,
    path::{Component, Path, PathBuf},
    process::Command,
    time::{Duration, SystemTime},
};

use cosmic::{
    Element,
    app::Task,
    cosmic_config::{self, ConfigGet, ConfigSet, CosmicConfigEntry},
    dialog::file_chooser::{self, FileFilter},
    iced::{Alignment, Color, ContentFit, Length, Subscription},
    widget::{
        self, JustifyContent,
        color_picker::{ColorPickerModel, ColorPickerUpdate, color_button},
        settings,
    },
};
use kosmicengine::{CONFIG, Settings, Wallpaper};

pub const APP_ID: &str = CONFIG;

const MINUTES: [u32; 7] = [1, 5, 15, 30, 60, 120, 240];
const MINUTE_NAMES: [&str; 7] = [
    "1 minute",
    "5 minutes",
    "15 minutes",
    "30 minutes",
    "1 hour",
    "2 hours",
    "4 hours",
];
/// What the window for picking files shows
const ENDINGS: [&str; 11] = [
    "mp4", "webm", "mkv", "mov", "m4v", "avi", "gif", "png", "jpg", "jpeg", "webp",
];
/// What COSMIC can show itself. Of everything else it gets the picture that the service took.
const PICTURES: [&str; 4] = ["png", "jpg", "jpeg", "webp"];

/// Where things are. Tests have their own.
struct Places<'a> {
    /// The wallpapers, each in a folder of its own
    folder: &'a Path,
    cosmic: &'a Path,
    /// The service, which can also take pictures of videos
    program: &'a Path,
}

/// Copies the file into a folder of its own and makes its theme. If that fails, nothing is left of it.
fn add(file: &Path, places: &Places) -> Result<Wallpaper, String> {
    let mut id = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |now| now.as_millis());
    let folder = loop {
        let folder = places.folder.join(id.to_string());
        match fs::create_dir_all(places.folder).and_then(|()| fs::create_dir(&folder)) {
            Ok(()) => break folder,
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => id += 1,
            Err(err) => return Err(format!("The wallpaper can't be saved: {err}")),
        }
    };
    let name = file.file_name().unwrap_or_default().to_string_lossy();
    fill(file, &folder, id.to_string(), places).map_err(|problem| {
        let _ = fs::remove_dir_all(&folder);
        format!("“{name}” can't be used: {problem}")
    })
}

fn fill(file: &Path, folder: &Path, id: String, places: &Places) -> Result<Wallpaper, String> {
    let text = |err: io::Error| err.to_string();
    let ending = file.extension().unwrap_or_default().to_ascii_lowercase();
    let mut copy = folder.join("wallpaper").with_extension(&ending);
    fs::copy(file, &copy).map_err(text)?;
    if ending == "gif" {
        let video = copy.with_extension("webm");
        ask(
            places.program,
            ["--film".as_ref(), copy.as_os_str(), video.as_os_str()],
        )?;
        fs::remove_file(&copy).map_err(text)?;
        copy = video;
    }

    let picture = folder.join("picture.jpg");
    let answer = ask(
        places.program,
        ["--picture".as_ref(), copy.as_os_str(), picture.as_os_str()],
    )?;
    let colors = image::open(&picture)
        .map_err(|err| err.to_string())?
        .to_rgb8();
    image::imageops::thumbnail(&colors, 320, 180)
        .save(folder.join("small.jpg"))
        .map_err(|err| err.to_string())?;
    let wallpaper = Wallpaper {
        id,
        name: file
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .into(),
        file: copy.to_str().ok_or("Its folder has a strange name")?.into(),
        moving: answer.trim() == "moving",
        color: colors::main_color(&colors),
        light: false,
    };
    make_look(&wallpaper, places).map_err(text)?;
    Ok(wallpaper)
}

fn make_look(wallpaper: &Wallpaper, places: &Places) -> io::Result<()> {
    let folder = places.folder.join(&wallpaper.id);
    let file = Path::new(&wallpaper.file);
    let ending = file.extension().unwrap_or_default();
    let picture = if !wallpaper.moving && PICTURES.iter().any(|picture| ending == *picture) {
        file.to_path_buf()
    } else {
        folder.join("picture.jpg")
    };
    colors::look(wallpaper.color, wallpaper.light, &picture, places.cosmic)?
        .save(&folder.join("look.ron"))
}

fn make_looks(wallpapers: &[Wallpaper], places: &Places) -> Result<(), String> {
    (wallpapers.iter())
        .try_for_each(|wallpaper| make_look(wallpaper, places))
        .map_err(|err| format!("The theme can't be made: {err}"))
}

/// Runs the service for one task and returns what it says.
fn ask(program: &Path, task: [&OsStr; 3]) -> Result<String, String> {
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
        cosmic: &kosmicengine::cosmic(),
        program: &kosmicengine::program(),
    })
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

#[derive(Debug, Clone)]
pub enum Message {
    On(bool),
    Every(usize),
    Next,
    Add,
    Picked(Vec<PathBuf>),
    Added(Result<Wallpaper, String>),
    Remove(String),
    ShowPicker(Option<String>),
    Picker(ColorPickerUpdate),
    Light(String, bool),
    /// The color stayed the same for a moment.
    MakeLook(u32),
    LookMade(u32, Result<(), String>),
    /// The settings on the disk, which the service changes too
    Settings(Settings),
    Problem(String),
}

pub struct Page {
    /// `None` when the settings folder can't be used
    config: Option<cosmic_config::Config>,
    settings: Settings,
    /// Files that still have to be added. The first one is being worked on.
    adding: VecDeque<PathBuf>,
    /// The wallpaper whose color is being picked
    picking: Option<(String, ColorPickerModel)>,
    /// The wallpapers that need a new look, and how many changes there were
    changed: Vec<String>,
    changes: u32,
    problem: Option<String>,
}

impl Default for Page {
    fn default() -> Self {
        Self::new()
    }
}

impl Page {
    pub fn new() -> Self {
        let (config, problem) = match cosmic_config::Config::new(CONFIG, Settings::VERSION) {
            Ok(config) => (Some(config), None),
            Err(err) => (None, Some(format!("Your settings can't be opened: {err}"))),
        };
        let settings = config.as_ref().map_or_else(Settings::default, |config| {
            Settings::get_entry(config).unwrap_or_else(|(_, settings)| settings)
        });
        Self {
            config,
            settings,
            adding: VecDeque::new(),
            picking: None,
            changed: Vec::new(),
            changes: 0,
            problem,
        }
    }

    /// Only this one setting, because the service changes the others.
    fn save<T: serde::Serialize>(&mut self, key: &str, value: T) {
        if let Some(config) = &self.config
            && let Err(err) = config.set(key, value)
        {
            self.problem = Some(format!("Your changes could not be saved: {err}"));
        }
    }

    /// Takes over the list on the disk, which another window may have changed. Only what is not saved yet stays.
    fn read_list(&mut self) {
        let Some(Ok(mut list)) = (self.config.as_ref()).map(|c| c.get::<Vec<Wallpaper>>("list"))
        else {
            return;
        };
        for wallpaper in &mut list {
            if let Some(changed) = self.changed().find(|mine| mine.id == wallpaper.id) {
                wallpaper.clone_from(changed);
            }
        }
        self.settings.list = list;
    }

    /// The wallpapers whose look does not fit anymore
    fn changed(&self) -> impl Iterator<Item = &Wallpaper> {
        (self.settings.list.iter()).filter(|wallpaper| self.changed.contains(&wallpaper.id))
    }

    fn add_next(&self) -> Task<Message> {
        let Some(file) = self.adding.front().cloned() else {
            return Task::none();
        };
        beside(move |places| add(&file, places), Message::Added)
    }

    /// Makes the look again once nothing changed for a moment, because the wallpaper starts again with it.
    fn change(
        &mut self,
        id: &str,
        wait: Duration,
        change: impl FnOnce(&mut Wallpaper),
    ) -> Task<Message> {
        let list = &mut self.settings.list;
        let Some(wallpaper) = list.iter_mut().find(|wallpaper| wallpaper.id == id) else {
            return Task::none();
        };
        change(wallpaper);
        self.changed.push(id.into());
        self.changes += 1;
        let change = self.changes;
        cosmic::task::future(async move {
            tokio::time::sleep(wait).await;
            Message::MakeLook(change)
        })
    }

    pub fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::On(on) => {
                self.settings.on = on;
                self.save("on", on);
            }
            Message::Every(index) => {
                self.settings.minutes = MINUTES[index];
                self.save("minutes", MINUTES[index]);
            }
            Message::Next => {
                let settings = &self.settings;
                let next = settings.shown().and_then(|shown| settings.after(&shown.id));
                if let Some(next) = next.map(|next| next.id.clone()) {
                    self.settings.current.clone_from(&next);
                    self.save("current", next);
                }
            }
            Message::Add => {
                self.problem = None;
                return cosmic::task::future(pick());
            }
            Message::Picked(files) => {
                let working = !self.adding.is_empty();
                self.adding.extend(files);
                if !working {
                    return self.add_next();
                }
            }
            Message::Added(added) => {
                self.adding.pop_front();
                match added {
                    Ok(wallpaper) => {
                        self.read_list();
                        self.settings.list.push(wallpaper);
                        self.save("list", self.settings.list.clone());
                    }
                    Err(problem) => self.problem = Some(problem),
                }
                return self.add_next();
            }
            Message::Remove(id) => {
                self.read_list();
                self.settings.list.retain(|wallpaper| wallpaper.id != id);
                self.save("list", self.settings.list.clone());
                if let Err(err) = remove(&id, &kosmicengine::folder()) {
                    self.problem = Some(format!("The wallpaper can't be deleted: {err}"));
                }
            }
            Message::ShowPicker(id) => {
                let list = &self.settings.list;
                self.picking = id.and_then(|id| {
                    let wallpaper = list.iter().find(|wallpaper| wallpaper.id == id)?;
                    let color = Color::from(wallpaper.color);
                    Some((id, ColorPickerModel::new("Hex", "RGB", None, Some(color))))
                });
            }
            Message::Picker(update) => {
                let Some((id, picker)) = &mut self.picking else {
                    return Task::none();
                };
                let live = match &update {
                    ColorPickerUpdate::ActiveColor(hsv) => Some(Color::from(
                        <cosmic::cosmic_theme::palette::Srgb as cosmic::cosmic_theme::palette::FromColor<_>>::from_color(*hsv),
                    )),
                    _ => None,
                };
                let task = picker.update(update);
                // typed colors only count once they are confirmed
                let Some(color) = live.or(picker.get_applied_color()) else {
                    return task;
                };
                let id = id.clone();
                let color = [color.r, color.g, color.b];
                let old = self
                    .settings
                    .list
                    .iter()
                    .find(|wallpaper| wallpaper.id == id);
                if old.is_none_or(|old| old.color == color) {
                    return task;
                }
                let change = self.change(&id, Duration::from_millis(500), |wallpaper| {
                    wallpaper.color = color;
                });
                return Task::batch([task, change]);
            }
            Message::Light(id, light) => {
                return self.change(&id, Duration::ZERO, |wallpaper| wallpaper.light = light);
            }
            Message::MakeLook(change) if change == self.changes => {
                let wallpapers = self.changed().cloned().collect::<Vec<_>>();
                return beside(
                    move |places| make_looks(&wallpapers, places),
                    move |made| Message::LookMade(change, made),
                );
            }
            Message::LookMade(change, made) if change == self.changes => {
                self.read_list();
                self.changed.clear();
                match made {
                    Ok(()) => self.save("list", self.settings.list.clone()),
                    Err(problem) => self.problem = Some(problem),
                }
            }
            // There was another change since then, which makes them all again.
            Message::MakeLook(_) | Message::LookMade(..) => {}
            Message::Settings(settings) => {
                let list = std::mem::take(&mut self.settings.list);
                self.settings = Settings { list, ..settings };
                self.read_list();
            }
            Message::Problem(problem) => self.problem = Some(problem),
        }
        Task::none()
    }

    pub fn subscription(&self) -> Subscription<Message> {
        cosmic_config::config_subscription(CONFIG, CONFIG.into(), Settings::VERSION)
            .map(|update| Message::Settings(update.config))
    }

    /// Call this before the window closes.
    pub fn close(&mut self) {
        self.read_list();
        let wallpapers = self.changed().cloned().collect::<Vec<_>>();
        if !wallpapers.is_empty() && here(|places| make_looks(&wallpapers, places)).is_ok() {
            self.save("list", self.settings.list.clone());
        }
    }

    pub fn view(&self) -> Element<'_, Message> {
        let space = cosmic::theme::spacing();
        let Settings {
            on, minutes, list, ..
        } = &self.settings;

        let change = settings::section()
            .add(
                settings::item::builder("Change the wallpaper and its theme")
                    .description("Switched off, your own look comes back")
                    .toggler(*on, Message::On),
            )
            .add(settings::item(
                "Change every",
                widget::dropdown(
                    MINUTE_NAMES.to_vec(),
                    MINUTES.iter().position(|minute| minute == minutes),
                    Message::Every,
                ),
            ))
            .add(settings::item(
                "Next wallpaper",
                widget::button::standard("Next now")
                    .on_press_maybe((*on && list.len() > 1).then_some(Message::Next)),
            ));

        let shown = self.settings.shown();
        let mut wallpapers = settings::section().title("Wallpapers");
        for wallpaper in list {
            let is_shown = *on && shown.is_some_and(|shown| shown.id == wallpaper.id);
            wallpapers = wallpapers.add(self.card(wallpaper, is_shown));
            if let Some((id, picker)) = &self.picking
                && *id == wallpaper.id
            {
                wallpapers = wallpapers.add(
                    widget::container(picker.builder(Message::Picker).build(
                        "Recent colors",
                        "Copy",
                        "Copied",
                    ))
                    .center_x(Length::Fill),
                );
            }
        }
        let add = match self.adding.len() {
            0 if list.is_empty() => {
                "Videos, gifs and pictures. Each gets a theme in its colors.".into()
            }
            0 => String::new(),
            1 => "Adding a wallpaper…".into(),
            count => format!("Adding {count} wallpapers…"),
        };
        wallpapers = wallpapers.add(
            widget::row::with_capacity(2)
                .push(widget::text::body(add).width(Length::Fill))
                .push(
                    widget::button::suggested("Add")
                        .on_press_maybe(self.adding.is_empty().then_some(Message::Add)),
                )
                .align_y(Alignment::Center)
                .spacing(space.space_xs),
        );

        let mut page = Vec::with_capacity(3);
        if let Some(problem) = &self.problem {
            page.push(widget::warning(problem.as_str()).into());
        }
        page.extend([change.into(), wallpapers.into()]);
        widget::scrollable(
            widget::container(settings::view_column(page)).padding([0, space.space_m]),
        )
        .height(Length::Fill)
        .into()
    }

    fn card<'a>(&'a self, wallpaper: &'a Wallpaper, is_shown: bool) -> Element<'a, Message> {
        let space = cosmic::theme::spacing();
        let id = &wallpaper.id;
        let small = kosmicengine::folder().join(id).join("small.jpg");
        let picks = self
            .picking
            .as_ref()
            .is_some_and(|(picking, _)| picking == id);
        let look = widget::row::with_capacity(3)
            .push(
                color_button(
                    Some(Message::ShowPicker((!picks).then(|| id.clone()))),
                    Some(Color::from(wallpaper.color)),
                    Length::FillPortion(12),
                )
                .width(Length::Fixed(48.0)),
            )
            .push(widget::text::body("Light"))
            .push(
                widget::toggler(wallpaper.light)
                    .on_toggle(move |light| Message::Light(id.clone(), light)),
            )
            .align_y(Alignment::Center)
            .spacing(space.space_xxs);
        let remove = widget::button::icon(widget::icon::from_name("edit-delete-symbolic"))
            .tooltip("Remove")
            .on_press(Message::Remove(id.clone()));
        // In a narrow window the button goes below.
        let controls = widget::flex_row(vec![look.into(), remove.into()])
            .justify_content(JustifyContent::SPACE_BETWEEN)
            .align_items(Alignment::Center)
            .width(Length::Fill);
        let mut text = widget::column::with_capacity(3)
            .push(widget::text::heading(&wallpaper.name))
            .spacing(space.space_xxs);
        if is_shown {
            text = text.push(widget::text::caption("Shown now"));
        }
        widget::row::with_capacity(2)
            .push(
                widget::image(small)
                    .content_fit(ContentFit::Cover)
                    .width(Length::Fixed(128.0))
                    .height(Length::Fixed(72.0)),
            )
            .push(text.push(controls).width(Length::Fill))
            .align_y(Alignment::Center)
            .spacing(space.space_s)
            .into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kosmicengine::look::Look;
    use std::{fs, os::unix::fs::PermissionsExt, path::PathBuf};

    struct Test(PathBuf);

    impl Test {
        /// `program` is a shell script that plays the service.
        fn new(name: &str, program: &str) -> Self {
            let folder = format!("kosmic-page-{}-{name}", std::process::id());
            let test = Self(std::env::temp_dir().join(folder));
            fs::create_dir_all(test.0.join("wallpapers")).unwrap();
            fs::create_dir_all(test.0.join("cosmic")).unwrap();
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
            let places = Places {
                folder: &self.0.join("wallpapers"),
                cosmic: &self.0.join("cosmic"),
                program: &self.0.join("program"),
            };
            add(&self.0.join(file), &places)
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

    /// What happens when the settings on the disk changed.
    fn follow(page: &mut Page) {
        let settings = Settings::get_entry(page.config.as_ref().unwrap());
        let settings = settings.unwrap_or_else(|(_, settings)| settings);
        let _ = page.update(Message::Settings(settings));
    }

    fn wallpaper(id: &str) -> Message {
        Message::Added(Ok(Wallpaper {
            id: id.into(),
            name: id.into(),
            file: String::new(),
            moving: true,
            color: [0.0; 3],
            light: false,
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
        let _ = one.update(wallpaper("test-1"));
        let _ = two.update(wallpaper("test-2")); // before it heard of the first one
        assert_eq!(ids(&two), ["test-1", "test-2"]);
        let _ = one.update(Message::Remove("test-1".into()));
        assert_eq!(ids(&one), ["test-2"]);
        follow(&mut two);
        assert_eq!(ids(&two), ["test-2"]);
        assert_eq!(ids(&window(&test.0)), ["test-2"]);
    }

    #[test]
    fn a_color_that_is_not_saved_yet_stays() {
        let test = Test::new("color", "");
        let mut one = window(&test.0);
        let _ = one.update(wallpaper("test-1"));
        let _ = one.update(wallpaper("test-2"));
        let mut two = window(&test.0);
        let _ = one.update(Message::Light("test-1".into(), true));
        let _ = two.update(Message::Remove("test-2".into()));
        follow(&mut one);
        assert_eq!(ids(&one), ["test-1"]);
        assert!(one.settings.list[0].light);
        let _ = one.update(Message::LookMade(one.changes, Ok(())));
        follow(&mut two);
        assert!(two.settings.list[0].light);
        assert_eq!(ids(&two), ["test-1"]);
    }

    #[test]
    fn a_list_that_cant_be_read_is_not_taken_over() {
        let test = Test::new("unreadable", "");
        let mut one = window(&test.0);
        let _ = one.update(wallpaper("test-1"));
        let list = test.0.join(format!("cosmic/{CONFIG}/v1/list"));
        fs::write(&list, "broken").unwrap();
        follow(&mut one);
        let _ = one.update(wallpaper("test-2"));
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
        assert!(wallpaper.moving && !wallpaper.light);
        assert!(wallpaper.color[0] > 0.6 && wallpaper.color[2] < 0.3);
        assert_eq!(fs::read_to_string(&wallpaper.file).unwrap(), "a video");
        let folder = test.0.join("wallpapers").join(&wallpaper.id);
        assert!(Path::new(&wallpaper.file).starts_with(&folder));
        let look = Look::load(&folder.join("look.ron")).unwrap();
        let shown = &look.files["com.system76.CosmicBackground.Dark/v1/all"];
        let picture = folder.join("picture.jpg");
        assert!(
            shown
                .as_deref()
                .unwrap()
                .contains(picture.to_str().unwrap())
        );
        assert!(folder.join("small.jpg").exists());

        // The same file again is another wallpaper.
        assert_ne!(test.add("My video.mp4").unwrap().id, wallpaper.id);
        assert_eq!(test.wallpapers(), 2);
    }

    #[test]
    fn a_picture_is_shown_as_it_is() {
        let test = Test::new("still", r#"cp "$2" "$3" && echo still"#);
        let wallpaper = test.add("red.jpg").unwrap();
        assert!(!wallpaper.moving);
        let folder = test.0.join("wallpapers").join(&wallpaper.id);
        let look = Look::load(&folder.join("look.ron")).unwrap();
        let shown = &look.files["com.system76.CosmicBackground.Dark/v1/all"];
        assert!(shown.as_deref().unwrap().contains(&wallpaper.file));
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
            name: String::new(),
            file: String::new(),
            moving: true,
            color: [0.0; 3],
            light: false,
        };
        Page {
            config: None,
            settings: Settings {
                list: ids.iter().map(wallpaper).collect(),
                ..Settings::default()
            },
            adding: VecDeque::new(),
            picking: None,
            changed: Vec::new(),
            changes: 0,
            problem: None,
        }
    }

    #[test]
    fn next_goes_on_from_the_one_that_is_shown() {
        let mut page = page(&["one", "two", "three"]);
        for next in ["two", "three", "one"] {
            let _ = page.update(Message::Next);
            assert_eq!(page.settings.current, next);
        }
    }

    #[test]
    fn quick_changes_are_all_made() {
        let mut page = page(&["one", "two"]);
        let _ = page.update(Message::Light("one".into(), true));
        let _ = page.update(Message::Light("two".into(), true));
        let waiting = |page: &Page| page.changed().map(|w| w.id.clone()).collect::<Vec<_>>();
        assert_eq!(waiting(&page), ["one", "two"]);
        // Made before the second change
        let _ = page.update(Message::LookMade(1, Ok(())));
        assert_eq!(waiting(&page), ["one", "two"]);
        let _ = page.update(Message::LookMade(2, Ok(())));
        assert!(waiting(&page).is_empty());
        assert!(page.settings.list.iter().all(|wallpaper| wallpaper.light));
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
            "../cosmic",
            "one/..",
            "/",
            test.0.to_str().unwrap(),
        ] {
            assert!(remove(id, &folder).is_err(), "{id}");
        }
        assert_eq!(test.wallpapers(), 2);
        assert!(test.0.join("cosmic").exists());
        remove("one", &folder).unwrap();
        assert_eq!(test.wallpapers(), 1);
        remove("one", &folder).unwrap(); // gone already
    }
}
