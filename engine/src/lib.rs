// SPDX-License-Identifier: GPL-3.0-only

//! What the wallpaper service and its settings share.

pub mod look;

use std::path::PathBuf;

use cosmic_config::{CosmicConfigEntry, cosmic_config_derive::CosmicConfigEntry};
use serde::{Deserialize, Serialize};

pub const CONFIG: &str = "io.github.kogson.KosmicEngine";

#[derive(Debug, Clone, PartialEq, CosmicConfigEntry)]
#[version = 1]
pub struct Settings {
    pub on: bool,
    /// Until the next one comes
    pub minutes: u32,
    pub list: Vec<Wallpaper>,
    /// The `id` of the one that is shown. The app and the service both change it.
    pub current: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            on: false,
            minutes: 30,
            list: Vec::new(),
            current: String::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Wallpaper {
    /// Also the name of its folder
    pub id: String,
    pub name: String,
    /// The copy in its folder
    pub file: String,
    /// A video or an animated picture. Everything else is shown by COSMIC itself.
    pub moving: bool,
    pub color: [f32; 3],
    pub light: bool,
}

impl Settings {
    /// The one that `current` means. Nothing was chosen yet, or it is gone: the first one.
    pub fn shown(&self) -> Option<&Wallpaper> {
        let current = (self.list.iter()).find(|wallpaper| wallpaper.id == self.current);
        current.or(self.list.first())
    }

    /// The one that comes after `id`, if there is another one.
    pub fn after(&self, id: &str) -> Option<&Wallpaper> {
        let now = self.list.iter().position(|wallpaper| wallpaper.id == id);
        let next = now.map_or(0, |now| (now + 1) % self.list.len());
        self.list.get(next).filter(|_| now != Some(next))
    }
}

fn home(variable: &str, otherwise: &str) -> PathBuf {
    match std::env::var_os(variable) {
        Some(folder) if !folder.is_empty() => folder.into(),
        _ => PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(otherwise),
    }
}

/// The wallpapers, each in a folder of its own, and the look from before.
pub fn folder() -> PathBuf {
    home("XDG_DATA_HOME", ".local/share").join("kosmicengine/wallpapers")
}

/// The service, wherever the settings are open: in their own window or in Kosmic.
pub fn program() -> PathBuf {
    folder().with_file_name("kosmicengine")
}

/// COSMIC's settings
pub fn cosmic() -> PathBuf {
    home("XDG_CONFIG_HOME", ".config").join("cosmic")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(ids: &[&str]) -> Settings {
        let list = (ids.iter())
            .map(|id| Wallpaper {
                id: id.to_string(),
                name: String::new(),
                file: String::new(),
                moving: true,
                color: [0.0; 3],
                light: false,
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

    /// Kosmic's page can be older or newer than the service, and both read the same settings.
    #[test]
    fn reads_the_list_of_other_versions() {
        let old = r#"[(id: "1", name: "a", file: "/a.mp4", moving: true, color: (1.0, 1.0, 1.0), light: false)]"#;
        let new = old.replace("light: false", "light: false, sound: true");
        for text in [old, &new] {
            let list: Vec<Wallpaper> = ron::from_str(text).unwrap();
            assert_eq!((list[0].id.as_str(), list[0].moving), ("1", true));
        }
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
}
