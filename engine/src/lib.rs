// SPDX-License-Identifier: GPL-3.0-only

//! What the wallpaper service and its settings share.

pub mod background;
pub mod login;
pub mod options;
pub mod steam;

use std::{
    collections::{BTreeMap, HashSet},
    ffi::OsStr,
    fmt,
    hash::{BuildHasher, DefaultHasher, Hash, Hasher, RandomState},
    ops::RangeInclusive,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

use cosmic_config::{CosmicConfigEntry, cosmic_config_derive::CosmicConfigEntry};
use serde::{Deserialize, Serialize};

pub const CONFIG: &str = "io.github.kogson.KosmicEngine";

/// What COSMIC can show itself. Of everything else it gets the picture that the service took.
const PICTURES: [&str; 4] = ["png", "jpg", "jpeg", "webp"];

#[derive(Debug, Clone, PartialEq, CosmicConfigEntry)]
#[version = 1]
pub struct Settings {
    pub on: bool,
    /// Until the next one comes
    pub minutes: u32,
    pub list: Vec<Wallpaper>,
    /// The `id` of the one that is shown. The app and the service both change it.
    pub current: String,
    /// A random one comes next, but one that was already there only after all others.
    pub shuffle: bool,
    /// The ids of those that were already there, while they are shuffled
    pub round: Vec<String>,
    pub graphics: Graphics,
    /// What `--improve` does right now, or how it ended
    pub making: Option<Making>,
}

/// The wallpaper that gets a copy from the AI right now, or did not get it
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Making {
    /// Of the wallpaper
    pub id: String,
    /// From 0 to 1
    pub done: f32,
    /// How many minutes it still takes, once that is known
    pub left: Option<u32>,
    /// See `Wallpaper`, once that is known
    pub frames: Option<(f32, f32)>,
    /// The number of the program that does it
    pub process: u32,
    pub problem: Option<String>,
    /// It ended without a copy, because there was nothing to improve.
    pub note: Option<String>,
}

impl Making {
    /// It may have ended without a word, for example with the PC.
    pub fn goes_on(&self) -> bool {
        let name = std::fs::read_to_string(format!("/proc/{}/comm", self.process));
        self.problem.is_none()
            && self.note.is_none()
            && name.is_ok_and(|name| name.trim() == "kosmicengine")
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            on: false,
            minutes: 30,
            list: Vec::new(),
            current: String::new(),
            shuffle: false,
            round: Vec::new(),
            graphics: Graphics::default(),
            making: None,
        }
    }
}

/// What counts for all wallpapers
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Graphics {
    /// The most pictures in a second. `MOST_FPS` is no limit.
    pub fps: u32,
    /// How many of the screen's pixels are drawn in each direction
    pub resolution: f32,
    /// How many seconds one wallpaper fades into the next
    pub fade: f32,
    /// Decode with the processor and not with the graphics card
    pub processor: bool,
    pub pause_fullscreen: bool,
    pub pause_maximized: bool,
    pub pause_battery: bool,
}

impl Default for Graphics {
    fn default() -> Self {
        Self {
            fps: Self::MOST_FPS,
            resolution: 1.0,
            fade: 1.0,
            processor: false,
            pause_fullscreen: true,
            pause_maximized: false,
            pause_battery: false,
        }
    }
}

impl Graphics {
    pub const MOST_FPS: u32 = 120;
    pub const FPS: RangeInclusive<u32> = 5..=Self::MOST_FPS;
    pub const RESOLUTION: RangeInclusive<f32> = 0.25..=1.0;
    pub const FADE: RangeInclusive<f32> = 0.0..=5.0;

    fn clamped(self) -> Self {
        Self {
            fps: self.fps.clamp(*Self::FPS.start(), *Self::FPS.end()),
            resolution: within(self.resolution, Self::RESOLUTION),
            fade: within(self.fade, Self::FADE),
            ..self
        }
    }
}

/// How a wallpaper fills the screen
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub enum Fit {
    /// Without gaps, the rest is cut off
    #[default]
    Fill,
    /// All of it, with black next to it
    Whole,
    Stretch,
}

/// How one wallpaper is shown. The default changes nothing.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Look {
    pub fit: Fit,
    pub zoom: f32,
    /// Which part is seen: 0 is the left and the upper edge, 1 the right and the lower one
    pub x: f32,
    pub y: f32,
    pub mirror: bool,
    /// Hard edges between the pixels, for pixel art
    pub pixelated: bool,
    pub speed: f32,
    /// How many seconds the end of a video fades into its start
    pub loop_fade: f32,
    pub brightness: f32,
    pub contrast: f32,
    pub gamma: f32,
    pub saturation: f32,
    /// In turns around the color wheel
    pub hue: f32,
    /// Below 0 is colder
    pub warmth: f32,
    pub blur: f32,
    pub sharpness: f32,
    pub vignette: f32,
    pub grain: f32,
}

impl Default for Look {
    fn default() -> Self {
        Self {
            fit: Fit::Fill,
            zoom: 1.0,
            x: 0.5,
            y: 0.5,
            mirror: false,
            pixelated: false,
            speed: 1.0,
            loop_fade: 1.0,
            brightness: 1.0,
            contrast: 1.0,
            gamma: 1.0,
            saturation: 1.0,
            hue: 0.0,
            warmth: 0.0,
            blur: 0.0,
            sharpness: 0.0,
            vignette: 0.0,
            grain: 0.0,
        }
    }
}

impl Look {
    /// From nothing to everything
    pub const PART: RangeInclusive<f32> = 0.0..=1.0;
    pub const ZOOM: RangeInclusive<f32> = 1.0..=4.0;
    pub const SPEED: RangeInclusive<f32> = 0.25..=2.0;
    pub const LOOP_FADE: RangeInclusive<f32> = 0.0..=3.0;
    /// Brightness, contrast and saturation
    pub const COLOR: RangeInclusive<f32> = 0.0..=2.0;
    pub const GAMMA: RangeInclusive<f32> = 0.5..=2.0;
    pub const WARMTH: RangeInclusive<f32> = -1.0..=1.0;

    /// This look for another video. How that one starts again stays as it is.
    pub fn for_video(self, other: &Self) -> Self {
        Self {
            loop_fade: other.loop_fade,
            ..self
        }
    }

    fn clamped(self) -> Self {
        Self {
            zoom: within(self.zoom, Self::ZOOM),
            x: within(self.x, Self::PART),
            y: within(self.y, Self::PART),
            speed: within(self.speed, Self::SPEED),
            loop_fade: within(self.loop_fade, Self::LOOP_FADE),
            brightness: within(self.brightness, Self::COLOR),
            contrast: within(self.contrast, Self::COLOR),
            gamma: within(self.gamma, Self::GAMMA),
            saturation: within(self.saturation, Self::COLOR),
            hue: within(self.hue, Self::PART),
            warmth: within(self.warmth, Self::WARMTH),
            blur: within(self.blur, Self::PART),
            sharpness: within(self.sharpness, Self::PART),
            vignette: within(self.vignette, Self::PART),
            grain: within(self.grain, Self::PART),
            ..self
        }
    }
}

/// Also for what is not a number at all
fn within(value: f32, range: RangeInclusive<f32>) -> f32 {
    value.max(*range.start()).min(*range.end())
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Wallpaper {
    /// Also the name of its folder
    pub id: String,
    pub name: String,
    /// The copy in its folder
    pub file: String,
    /// A video or an animated picture. Everything else is shown by COSMIC itself.
    pub moving: bool,
    /// This and `light` were for themes. Nothing uses them, but older versions can't read a list without them.
    pub color: [f32; 3],
    pub light: bool,
    #[serde(default)]
    pub look: Look,
    /// It stays in the list, but it is never shown.
    #[serde(default)]
    pub disabled: bool,
    /// How many pictures a second were really filmed, and how many the smoother copy has
    #[serde(default)]
    pub frames: Option<(f32, f32)>,
    /// How its improved copy came to its loop, in words
    #[serde(default)]
    pub looped: String,
    /// How many seconds a scene opens, often from black, until it looks as it stays
    #[serde(default)]
    pub intro: f32,
    /// What is different from the scene's own options, by their names. See [`options::Own`].
    #[serde(default)]
    pub options: BTreeMap<String, String>,
}

pub fn is_scene(file: &Path) -> bool {
    file.extension() == Some("pkg".as_ref())
}

/// Whether the end of this copy goes over into its start
pub fn is_around(file: &Path) -> bool {
    file.to_string_lossy().ends_with("-around.mp4")
}

pub fn frames((from, to): (f32, f32)) -> String {
    let (from, to) = (format!("{from:.0}"), format!("{to:.0}"));
    if from == to {
        format!("{to} frames a second")
    } else {
        format!("{from} → {to} frames a second")
    }
}

/// The copies that the AI made, the best one first. Only the first one comes from this version.
const COPIES: [&str; 4] = [
    "improved-around.mp4",
    "smooth-around.mp4",
    "smooth.mp4",
    "wallpaper-around.mp4",
];

impl Wallpaper {
    pub const INTRO: RangeInclusive<f32> = 0.0..=30.0;

    /// Where its improved copy belongs, next to the original
    pub fn improved(&self) -> PathBuf {
        Path::new(&self.file).with_file_name(COPIES[0])
    }

    /// The copies that are there, the best one first
    pub fn copies(&self) -> Vec<PathBuf> {
        let copies = COPIES.map(|name| Path::new(&self.file).with_file_name(name));
        copies.into_iter().filter(|copy| copy.exists()).collect()
    }

    /// What the AI made better in its copy
    pub fn improvement(&self) -> String {
        let frames = self.frames.map(frames);
        let looped = Some(self.looped.clone()).filter(|looped| !looped.is_empty());
        let all: Vec<String> = [frames, looped].into_iter().flatten().collect();
        all.join(" · ")
    }

    /// Whether it plays one of them
    pub fn is_copy(&self) -> bool {
        let name = Path::new(&self.file).file_name();
        COPIES.iter().any(|copy| name == Some(copy.as_ref()))
    }

    pub fn is_around(&self) -> bool {
        is_around(Path::new(&self.file))
    }

    /// Whether another program draws it all the time. It has no end, and the file is no video.
    pub fn is_scene(&self) -> bool {
        is_scene(Path::new(&self.file))
    }

    /// The file that was added
    pub fn original(&self) -> Option<PathBuf> {
        let folder = Path::new(&self.file).parent()?;
        let files = std::fs::read_dir(folder).ok()?.flatten();
        (files.map(|file| file.path())).find(|file| file.file_stem() == Some("wallpaper".as_ref()))
    }

    /// A picture that is shown as it is needs no player: COSMIC does that already, for nothing.
    pub fn needs_player(&self) -> bool {
        self.moving || self.still().is_some()
    }

    /// Where the picture with this look belongs. `None` if the look changes nothing in a picture.
    pub fn still(&self) -> Option<PathBuf> {
        let normal = Look::default();
        let look = Look {
            speed: normal.speed,
            loop_fade: normal.loop_fade,
            ..self.look
        };
        let file = Path::new(&self.file);
        // COSMIC only notices another picture if it has another name.
        let mut hash = DefaultHasher::new();
        (file.file_name(), format!("{look:?}")).hash(&mut hash);
        let options = self.is_scene() && !self.options.is_empty();
        if options {
            self.options.hash(&mut hash);
        }
        let name = format!("look-{:016x}.jpg", hash.finish());
        (look != normal || options).then(|| file.with_file_name(name))
    }

    /// What COSMIC shows: below a video, and instead of one when it is a picture. With its look, once that is made.
    pub fn picture(&self) -> PathBuf {
        if let Some(still) = self.still().filter(|still| still.is_file()) {
            return still;
        }
        let file = Path::new(&self.file);
        let ending = file.extension().unwrap_or_default();
        if !self.moving && PICTURES.iter().any(|picture| ending == *picture) {
            file.into()
        } else {
            file.with_file_name("picture.jpg")
        }
    }
}

impl Settings {
    /// The settings are files that anyone can write into, and the player can't handle every number.
    pub fn clamped(mut self) -> Self {
        self.graphics = self.graphics.clamped();
        for wallpaper in &mut self.list {
            wallpaper.look = wallpaper.look.clamped();
            wallpaper.intro = within(wallpaper.intro, Wallpaper::INTRO);
            if wallpaper.is_around() || wallpaper.is_scene() {
                wallpaper.look.loop_fade = 0.0;
            }
        }
        self
    }

    /// The one that `current` means. Nothing was chosen yet, or it is gone: the first one. It is disabled: the next one.
    pub fn shown(&self) -> Option<&Wallpaper> {
        let mut enabled = self.list.iter().filter(|wallpaper| !wallpaper.disabled);
        let current = enabled.find(|wallpaper| wallpaper.id == self.current);
        current.or_else(|| self.after(&self.current))
    }

    /// The one that comes after `id` in the list, if there is another one that is not disabled.
    pub fn after(&self, id: &str) -> Option<&Wallpaper> {
        self.others(id).next()
    }

    /// All that are not disabled, from the one after `id` around the list
    fn others<'a>(&'a self, id: &str) -> impl Iterator<Item = &'a Wallpaper> {
        let now = self.list.iter().position(|wallpaper| wallpaper.id == id);
        let (before, rest) = self.list.split_at(now.map_or(0, |now| now + 1));
        let others = rest.iter().chain(before);
        others.filter(move |wallpaper| !wallpaper.disabled && wallpaper.id != id)
    }

    /// The id of the one whose turn it is after `id`, and the `round` with it. `None` if no other one works.
    pub fn next(&self, id: &str, broken: &HashSet<String>) -> Option<(String, Vec<String>)> {
        let others = self.others(id).map(|wallpaper| &wallpaper.id);
        let mut others = others.filter(|other| !broken.contains(*other));
        if !self.shuffle {
            return Some((others.next()?.clone(), Vec::new()));
        }
        let others: Vec<_> = others.collect();
        let mut round = self.round.clone();
        if !round.iter().any(|other| other == id) {
            round.push(id.into()); // it was clicked
        }
        let mut fresh = others.clone();
        fresh.retain(|other| !round.contains(other));
        if fresh.is_empty() {
            round.clear();
            fresh = others;
        }
        let random = RandomState::new().hash_one(()) as usize; // the standard library has nothing else that is random
        let next = *fresh.get(random % fresh.len().max(1))?;
        round.push(next.clone());
        Some((next.clone(), round))
    }
}

fn home(variable: &str, otherwise: &str) -> PathBuf {
    match std::env::var_os(variable) {
        Some(folder) if !folder.is_empty() => folder.into(),
        _ => PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(otherwise),
    }
}

/// The wallpapers, each in a folder of its own, and COSMIC's own from before.
pub fn folder() -> PathBuf {
    home("XDG_DATA_HOME", ".local/share").join("kosmicengine/wallpapers")
}

/// The service, wherever the settings are open: in their own window or in Kosmic.
pub fn program() -> PathBuf {
    folder().with_file_name("kosmicengine")
}

/// The AI that draws pictures in between. Not everyone has it.
pub fn artist() -> PathBuf {
    folder().with_file_name("rife")
}

/// The program that draws scenes, and what it needs. Who wants scenes gets it with `scene-player.sh`.
pub fn scenes() -> PathBuf {
    folder().with_file_name("scenes")
}

/// What no scene can be shown without, and is not there
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Missing {
    /// Wallpaper Engine, because scenes use its files
    Engine,
    /// `bwrap`, which locks scenes in
    Lock,
    /// The program that draws them
    Player,
}

impl fmt::Display for Missing {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(match self {
            Self::Engine => "Install Wallpaper Engine in Steam, scenes need its files",
            Self::Lock => "Install bubblewrap, it locks scenes in",
            Self::Player => "Scenes need a player",
        })
    }
}

pub fn missing() -> Option<Missing> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    lacks(&home("HOME", ""), &path, &scenes())
}

fn lacks(home: &Path, path: &OsStr, scenes: &Path) -> Option<Missing> {
    if steam::assets(home).is_none() {
        Some(Missing::Engine)
    } else if !std::env::split_paths(path).any(|folder| folder.join("bwrap").is_file()) {
        Some(Missing::Lock)
    } else if !scenes.join("owe-scene").is_file() {
        Some(Missing::Player)
    } else {
        None
    }
}

/// Where it puts its pictures while it works, if there is enough memory for them
pub fn workshop() -> PathBuf {
    let user = std::fs::metadata("/proc/self").map_or(0, |this| this.uid());
    format!("/dev/shm/kosmicengine-{user}").into()
}

/// COSMIC's settings
pub fn cosmic() -> PathBuf {
    home("XDG_CONFIG_HOME", ".config").join("cosmic")
}

/// Where COSMIC's own wallpaper program says what it shows
pub fn cosmic_shows() -> PathBuf {
    home("XDG_STATE_HOME", ".local/state")
        .join("cosmic/com.system76.CosmicBackground/v1/wallpapers")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(ids: &[&str]) -> Settings {
        let list = (ids.iter())
            .map(|id| Wallpaper {
                id: id.to_string(),
                moving: true,
                ..Wallpaper::default()
            })
            .collect();
        Settings {
            list,
            ..Settings::default()
        }
    }

    #[test]
    fn the_program_is_next_to_the_wallpapers() {
        assert_eq!(program().parent(), folder().parent());
        assert!(program().ends_with("kosmicengine/kosmicengine"));
    }

    #[test]
    fn the_copies_of_all_versions_are_known() {
        let folder =
            std::env::temp_dir().join(format!("kosmicengine-copies-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let of = |name: &str| Wallpaper {
            file: folder.join(name).to_str().unwrap().into(),
            ..Wallpaper::default()
        };
        let original = of("wallpaper.webm");
        for other in ["wallpaper.webm", "picture.jpg", "loop-1-0.mp4"] {
            std::fs::write(folder.join(other), "").unwrap();
        }
        assert!(original.copies().is_empty());
        assert!(!original.is_copy());
        let mut there = Vec::new();
        for name in COPIES.iter().rev() {
            std::fs::write(folder.join(name), "").unwrap();
            there.insert(0, folder.join(name));
            assert_eq!(original.copies(), there);
            let copy = of(name);
            assert_eq!(copy.copies(), there);
            assert!(copy.is_copy(), "{name}");
            assert_eq!(copy.original(), Some(folder.join("wallpaper.webm")));
            assert_eq!(copy.improved(), folder.join("improved-around.mp4"));
        }
        assert!(is_around(&original.improved()));
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn tells_what_the_ai_made_better() {
        let mut wallpaper = Wallpaper::default();
        assert_eq!(wallpaper.improvement(), "");
        wallpaper.frames = Some((24.0, 180.0));
        assert_eq!(wallpaper.improvement(), "24 → 180 frames a second"); // by an older version
        wallpaper.looped = "Loop created".into();
        let both = "24 → 180 frames a second · Loop created";
        assert_eq!(wallpaper.improvement(), both);
    }

    #[test]
    fn the_same_number_is_told_once() {
        assert_eq!(frames((59.94, 60.0)), "60 frames a second");
        assert_eq!(frames((23.976, 179.82)), "24 → 180 frames a second");
    }

    #[test]
    fn what_goes_around_needs_no_fade() {
        let mut settings = settings(&["one", "two"]);
        settings.list[0].file = "/a/smooth.mp4".into();
        settings.list[1].file = "/a/smooth-around.mp4".into();
        let fades = settings
            .clamped()
            .list
            .into_iter()
            .map(|one| one.look.loop_fade);
        assert_eq!(fades.collect::<Vec<_>>(), [Look::default().loop_fade, 0.0]);
    }

    #[test]
    fn a_scene_has_no_end() {
        let mut settings = settings(&["one", "two"]);
        settings.list[0].file = "/a/wallpaper.pkg".into();
        settings.list[0].intro = 99.0;
        assert!(settings.list[0].is_scene() && !settings.list[1].is_scene());
        let list = settings.clamped().list;
        let scene = &list[0];
        assert!(scene.needs_player() && !scene.is_copy());
        assert_eq!((scene.look.loop_fade, scene.intro), (0.0, 30.0));
        assert_eq!(scene.picture(), Path::new("/a/picture.jpg"));
    }

    #[test]
    fn says_what_a_scene_needs() {
        let home = std::env::temp_dir().join(format!("kosmicengine-lacks-{}", std::process::id()));
        let (bin, scenes) = (home.join("bin"), home.join("scenes"));
        let assets = home.join(".steam/steam/steamapps/common/wallpaper_engine/assets");
        let path = std::env::join_paths([Path::new("/missing"), &bin]).unwrap();
        let lacks = || lacks(&home, &path, &scenes);
        assert_eq!(lacks(), Some(Missing::Engine));
        std::fs::create_dir_all(assets).unwrap();
        assert_eq!(lacks(), Some(Missing::Lock));
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(bin.join("bwrap"), "").unwrap();
        assert_eq!(lacks(), Some(Missing::Player));
        std::fs::create_dir_all(&scenes).unwrap();
        std::fs::write(scenes.join("owe-scene"), "").unwrap();
        assert_eq!(lacks(), None);
        std::fs::remove_dir_all(home).unwrap();
    }

    /// Kosmic's page can be older or newer than the service, and both read the same settings.
    #[test]
    fn reads_the_list_of_other_versions() {
        let old = r#"[(id: "1", name: "a", file: "/a.mp4", moving: true, color: (1.0, 1.0, 1.0), light: false)]"#;
        let new = old.replace("light: false", "light: false, sound: true");
        for text in [old, &new] {
            let list: Vec<Wallpaper> = ron::from_str(text).unwrap();
            assert_eq!((list[0].id.as_str(), list[0].moving), ("1", true));
            assert_eq!(list[0].look, Look::default());
            assert_eq!(list[0].looped, "");
            assert_eq!((list[0].intro, list[0].options.len()), (0.0, 0));
        }
        let old = r#"(id: "1", done: 0.5, left: None, frames: None, process: 7, problem: None, around: true)"#;
        let making: Making = ron::from_str(old).unwrap();
        assert_eq!((making.process, making.note), (7, None));
        let look: Look = ron::from_str("(blur: 0.5, later: 1)").unwrap();
        assert_eq!((look.blur, look.zoom), (0.5, 1.0));
        let graphics: Graphics = ron::from_str("(fps: 30)").unwrap();
        assert_eq!((graphics.fps, graphics.pause_fullscreen), (30, true));
    }

    #[test]
    fn strange_numbers_are_put_right() {
        let mut strange = settings(&["1"]);
        strange.list[0].look = ron::from_str("(speed: 0.0, zoom: NaN, hue: inf)").unwrap();
        strange.graphics = ron::from_str("(fps: 0, resolution: -1.0, fade: 1e30)").unwrap();
        let settings = strange.clamped();
        let look = settings.list[0].look;
        assert_eq!((look.speed, look.zoom, look.hue), (0.25, 1.0, 1.0));
        let graphics = settings.graphics;
        assert_eq!(
            (graphics.fps, graphics.resolution, graphics.fade),
            (5, 0.25, 5.0)
        );
    }

    #[test]
    fn only_changed_pictures_need_a_player() {
        let mut wallpaper = settings(&["1"]).list.remove(0);
        assert!(wallpaper.needs_player());
        wallpaper.moving = false;
        (wallpaper.look.speed, wallpaper.look.loop_fade) = (2.0, 0.0); // mean nothing for a picture
        assert!(!wallpaper.needs_player());
        wallpaper.look.vignette = 0.1;
        assert!(wallpaper.needs_player());
    }

    #[test]
    fn every_look_has_a_picture_of_its_own() {
        let folder = std::env::temp_dir().join(format!("kosmicengine-look-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let mut wallpaper = settings(&["1"]).list.remove(0);
        wallpaper.file = folder.join("wallpaper.mp4").to_string_lossy().into();
        (wallpaper.look.speed, wallpaper.look.loop_fade) = (0.5, 0.0); // nobody sees these in a picture
        assert_eq!(wallpaper.still(), None);
        wallpaper.look.hue = 0.3;
        let green = wallpaper.still().unwrap();
        assert_eq!(green.parent(), Some(&*folder));
        assert_eq!(wallpaper.picture(), folder.join("picture.jpg")); // until it is made
        std::fs::write(&green, "").unwrap();
        assert_eq!(wallpaper.picture(), green);
        wallpaper.look.speed = 2.0;
        assert_eq!(wallpaper.picture(), green);
        wallpaper.look.hue = 0.6;
        assert_ne!(wallpaper.still(), Some(green));
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn still_names_follow_the_options() {
        let mut scene = settings(&["1"]).list.remove(0);
        (scene.file, scene.moving) = ("/1/wallpaper.pkg".into(), true);
        assert_eq!(scene.still(), None);
        scene.options.insert("snow".into(), "false".into());
        let without = scene.still().unwrap();
        assert_eq!(without.parent(), Some(Path::new("/1")));
        scene.options.insert("snow".into(), "true".into());
        assert_ne!(scene.still().unwrap(), without);
        scene.file = "/1/wallpaper.mp4".into(); // there they mean nothing
        assert_eq!(scene.still(), None);
    }

    #[test]
    fn cosmic_gets_a_picture_it_can_show() {
        let picture = |file: &str, moving| {
            let mut wallpaper = settings(&["1"]).list.remove(0);
            (wallpaper.file, wallpaper.moving) = (file.into(), moving);
            wallpaper.picture()
        };
        assert_eq!(
            picture("/1/wallpaper.png", false),
            Path::new("/1/wallpaper.png")
        );
        assert_eq!(
            picture("/1/wallpaper.webp", true),
            Path::new("/1/picture.jpg")
        );
        assert_eq!(
            picture("/1/wallpaper.mp4", true),
            Path::new("/1/picture.jpg")
        );
        assert_eq!(
            picture("/1/wallpaper.webm", false),
            Path::new("/1/picture.jpg")
        );
    }

    #[test]
    fn without_a_choice_the_first_one_is_shown() {
        let mut settings = settings(&["red", "white"]);
        let shown = |settings: &Settings| settings.shown().map(|wallpaper| wallpaper.id.clone());
        assert_eq!(shown(&settings).as_deref(), Some("red"));
        settings.current = "white".into();
        assert_eq!(shown(&settings).as_deref(), Some("white"));
        settings.current = "removed".into();
        assert_eq!(shown(&settings).as_deref(), Some("red"));
        settings.list.clear();
        assert_eq!(shown(&settings), None);
    }

    #[test]
    fn goes_around_the_list() {
        let next = |ids: &[&str], id: &str| settings(ids).after(id).map(|next| next.id.clone());
        assert_eq!(
            next(&["red", "white", "blue"], "red").as_deref(),
            Some("white")
        );
        assert_eq!(
            next(&["red", "white", "blue"], "blue").as_deref(),
            Some("red")
        );
        assert_eq!(
            next(&["red", "white", "blue"], "gone").as_deref(),
            Some("red")
        );
        assert_eq!(next(&["red"], "").as_deref(), Some("red"));
        assert_eq!(next(&["red"], "red"), None);
        assert_eq!(next(&[], "red"), None);
    }

    #[test]
    fn tells_how_many_frames_there_are() {
        // films in America run a thousandth slower
        assert_eq!(frames((23.976, 179.82)), "24 → 180 frames a second");
    }

    #[test]
    fn a_disabled_one_is_never_shown() {
        let mut settings = settings(&["red", "white", "blue"]);
        let id = |wallpaper: Option<&Wallpaper>| wallpaper.map(|wallpaper| wallpaper.id.clone());
        settings.list[0].disabled = true;
        assert_eq!(id(settings.shown()).as_deref(), Some("white")); // nothing was chosen
        assert_eq!(id(settings.after("blue")).as_deref(), Some("white"));
        settings.current = "white".into();
        settings.list[1].disabled = true;
        assert_eq!(id(settings.shown()).as_deref(), Some("blue")); // the next one, not the first
        assert_eq!(settings.after("blue"), None); // there is no other one
        settings.list[2].disabled = true;
        assert_eq!(settings.shown(), None);
        assert_eq!(settings.after("red"), None);
    }

    #[test]
    fn skips_broken_ones_and_gives_up_when_all_are() {
        let settings = settings(&["red", "white", "blue"]);
        let next = |id: &str, broken: &[&str]| {
            let broken = broken.iter().map(|id| id.to_string()).collect();
            settings.next(id, &broken).map(|(next, _)| next)
        };
        assert_eq!(next("red", &[]).as_deref(), Some("white"));
        assert_eq!(next("blue", &[]).as_deref(), Some("red"));
        assert_eq!(next("red", &["white"]).as_deref(), Some("blue"));
        assert_eq!(next("red", &["white", "blue"]), None);
        assert_eq!(next("red", &["red", "white", "blue"]), None);
    }

    #[test]
    fn shuffled_ones_all_come_before_one_comes_again() {
        let mut settings = settings(&["a", "b", "c", "d", "off", "broken"]);
        settings.shuffle = true;
        settings.list[4].disabled = true;
        let broken = HashSet::from(["broken".into()]);
        let mut seen = vec![String::from("a")];
        while seen.len() < 40 {
            let (next, round) = settings.next(seen.last().unwrap(), &broken).unwrap();
            settings.round = round;
            seen.push(next);
        }
        for round in seen.chunks(4) {
            let mut round = round.to_vec();
            round.sort();
            assert_eq!(round, ["a", "b", "c", "d"], "{seen:?}");
        }
        assert!(seen.windows(2).all(|two| two[0] != two[1]), "{seen:?}");
        let first = &seen[..4];
        assert!(seen.chunks(4).any(|round| round != first), "{seen:?}");
    }

    #[test]
    fn a_shuffled_one_that_was_clicked_had_its_turn() {
        let mut settings = settings(&["a", "b", "c", "d"]);
        settings.shuffle = true;
        settings.round = ["a", "c"].map(String::from).into();
        let next = settings.next("b", &HashSet::new());
        assert_eq!(next.map(|(next, _)| next).as_deref(), Some("d"));
    }

    #[test]
    fn shuffling_needs_two() {
        let next = |ids: &[&str]| {
            let mut settings = settings(ids);
            settings.shuffle = true;
            settings.round = ids.iter().map(|id| id.to_string()).collect();
            settings.next("a", &HashSet::new()).map(|(next, _)| next)
        };
        assert_eq!(next(&["a", "b"]).as_deref(), Some("b"));
        assert_eq!(next(&["a"]), None);
    }
}
