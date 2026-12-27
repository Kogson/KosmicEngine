// SPDX-License-Identifier: GPL-3.0-only

//! The colors of the desktop: what they are now, changing them, and bringing the old ones back.

use std::{collections::BTreeMap, fs, io, path::Path};

use serde::{Deserialize, Serialize};

/// Files below COSMIC's settings and what is in them. `None`: there is no such file.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Look {
    pub files: BTreeMap<String, Option<String>>,
    /// The glint's color. Its file has other settings too, and those are left alone.
    pub glint: Option<[f32; 3]>,
}

/// Only the colors of a theme. Gaps, corners, fonts and frosted glass are not ours to change.
const THEME: &[&str] = &[
    "accent",
    "accent_button",
    "accent_text",
    "background",
    "button",
    "control_tint",
    "destructive",
    "destructive_button",
    "icon_button",
    "link_button",
    "list_button",
    "name",
    "palette",
    "primary",
    "secondary",
    "shade",
    "success",
    "success_button",
    "text_button",
    "text_tint",
    "transparent_background",
    "transparent_primary",
    "transparent_secondary",
    "warning",
    "warning_button",
    "window_hint",
];
/// What COSMIC's settings make the theme from
const BUILDER: &[&str] = &[
    "accent",
    "bg_color",
    "neutral_tint",
    "primary_container_bg",
    "secondary_container_bg",
    "text_tint",
    "window_hint",
];
const OTHERS: &[&str] = &[
    "com.system76.CosmicBackground.Dark/v1/all",
    "com.system76.CosmicBackground.Dark/v1/same-on-all",
    "com.system76.CosmicBackground.Light/v1/all",
    "com.system76.CosmicBackground.Light/v1/same-on-all",
    "com.system76.CosmicPanel.Dock/v1/background",
    "com.system76.CosmicPanel.Panel/v1/background",
    "io.github.kogson.KosmicPlayer/v1/accent",
];
/// Switches between dark and light, so it comes last, when the colors are there.
const MODE: &str = "com.system76.CosmicTheme.Mode/v1/is_dark";
const GLINT: &str = "com.system76.CosmicComp/v1/glint";

/// Everything a look may change, except for the glint
fn names() -> impl Iterator<Item = String> {
    let themes = ["Dark", "Light"].into_iter().flat_map(|mode| {
        let theme = (THEME.iter()).map(move |key| theme_file(mode, "", key));
        theme.chain((BUILDER.iter()).map(move |key| theme_file(mode, ".Builder", key)))
    });
    themes.chain(OTHERS.iter().chain([&MODE]).map(|name| name.to_string()))
}

fn theme_file(mode: &str, builder: &str, key: &str) -> String {
    format!("com.system76.CosmicTheme.{mode}{builder}/v2/{key}")
}

impl Look {
    pub fn now(cosmic: &Path) -> io::Result<Self> {
        let files = names()
            .map(|name| {
                let text = read(&cosmic.join(&name))?;
                Ok((name, text))
            })
            .collect::<io::Result<_>>()?;
        let glint = read(&cosmic.join(GLINT))?.and_then(|text| {
            let (from, to) = color_in(&text)?;
            ron::from_str(&text[from..to]).ok()
        });
        Ok(Self { files, glint })
    }

    pub fn load(file: &Path) -> io::Result<Self> {
        ron::from_str(&fs::read_to_string(file)?)
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))
    }

    pub fn save(&self, file: &Path) -> io::Result<()> {
        write(file, &ron::to_string(self).map_err(io::Error::other)?)?;
        // The look from before is the only one there is. It has to be on the disk before anything changes.
        fs::File::open(file)?.sync_all()?;
        fs::File::open(file.parent().unwrap_or(Path::new(".")))?.sync_all()
    }

    pub fn apply(&self, cosmic: &Path) -> io::Result<()> {
        let glint = cosmic.join(GLINT);
        if let Some(text) = read(&glint)? {
            write(&glint, &with_color(&text, self.glint.unwrap_or([1.0; 3])))?;
        }
        let (mode, colors): (Vec<_>, Vec<_>) =
            (self.files.iter()).partition(|(name, _)| *name == MODE);
        for (name, text) in colors.into_iter().chain(mode) {
            let file = cosmic.join(name);
            match text {
                Some(text) if name.contains("/transparent_") => {
                    let now = read(&file)?.unwrap_or_default();
                    write(&file, &with_glass(text, &now))?
                }
                Some(text) => write(&file, text)?,
                None => remove(&file)?,
            }
        }
        Ok(())
    }
}

/// Saves the look from before the first wallpaper, once.
pub fn remember(cosmic: &Path, before: &Path) -> io::Result<()> {
    if before.try_exists()? {
        return Ok(());
    }
    Look::now(cosmic)?.save(before)
}

/// Brings that look back, if there is one.
pub fn bring_back(cosmic: &Path, before: &Path) -> io::Result<()> {
    if !before.try_exists()? {
        return Ok(());
    }
    match Look::load(before) {
        Err(err) if err.kind() == io::ErrorKind::InvalidData => {
            let aside = before.with_extension("damaged");
            fs::rename(before, &aside)?;
            eprintln!(
                "The look from before can't be read: {err}. It is in {} now. Pick your colors in COSMIC's settings.",
                aside.display()
            );
            Ok(())
        }
        look => {
            look?.apply(cosmic)?;
            remove(before)
        }
    }
}

fn remove(file: &Path) -> io::Result<()> {
    match fs::remove_file(file) {
        Err(err) if err.kind() != io::ErrorKind::NotFound => Err(err),
        _ => Ok(()),
    }
}

fn read(file: &Path) -> io::Result<Option<String>> {
    match fs::read_to_string(file) {
        Ok(text) => Ok(Some(text)),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    }
}

/// All at once, so nobody reads half a file. Leaves files alone that have it already.
fn write(file: &Path, text: &str) -> io::Result<()> {
    if read(file)?.as_deref() == Some(text) {
        return Ok(());
    }
    if let Some(folder) = file.parent() {
        fs::create_dir_all(folder)?;
    }
    let new = file.with_extension("kosmicengine-new");
    fs::write(&new, text)?;
    fs::rename(new, file)
}

/// Where the value of `color` is in the glint's settings
fn color_in(text: &str) -> Option<(usize, usize)> {
    let start = text.find("color:")? + "color:".len();
    let from = start + text[start..].find('(')?;
    Some((from, from + text[from..].find(')')? + 1))
}

/// How see-through frosted glass is belongs to COSMIC's settings, so it stays as it is `now`. It is the end of every
/// color: "#RRGGBBAA".
fn with_glass(text: &str, now: &str) -> String {
    let alpha = |color: &str| {
        let hex = |digits: &&str| digits.bytes().all(|digit| digit.is_ascii_hexdigit());
        color
            .get(..8)
            .filter(hex)
            .map(|color| color[6..].to_string())
    };
    let now: Vec<_> = now.split('#').map(alpha).collect();
    let mut colors: Vec<_> = text.split('#').map(str::to_string).collect();
    if colors.len() == now.len() {
        for (color, now) in colors.iter_mut().zip(now) {
            if let (Some(_), Some(now)) = (alpha(color), now) {
                color.replace_range(6..8, &now);
            }
        }
    }
    colors.join("#")
}

fn with_color(text: &str, [red, green, blue]: [f32; 3]) -> String {
    let color = format!("({red:?}, {green:?}, {blue:?})");
    match (color_in(text), text.split_once('(')) {
        (Some((from, to)), _) => format!("{}{color}{}", &text[..from], &text[to..]),
        (None, Some((start, rest))) => format!("{start}(color: {color}, {rest}"),
        (None, None) => text.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        path::PathBuf,
        sync::atomic::{AtomicU32, Ordering},
    };

    const ACCENT: &str = "com.system76.CosmicTheme.Dark/v2/accent";
    const BAR: &str = "com.system76.CosmicPanel.Panel/v1/background";
    const GAPS: &str = "com.system76.CosmicTheme.Dark/v2/gaps";
    const GLASS: &str = "com.system76.CosmicTheme.Dark/v2/transparent_primary";
    const GLINT: &str = "com.system76.CosmicComp/v1/glint";
    const LIGHT: &str = "com.system76.CosmicTheme.Light/v2/accent";
    const PLAYER: &str = "io.github.kogson.KosmicPlayer/v1/accent";

    /// Settings of a desktop, gone after the test
    struct Desktop(PathBuf);

    impl Desktop {
        fn new() -> Self {
            static COUNT: AtomicU32 = AtomicU32::new(0);
            let count = COUNT.fetch_add(1, Ordering::Relaxed);
            let folder = format!("kosmicengine-look-{}-{count}", std::process::id());
            let desktop = Self(std::env::temp_dir().join(folder));
            desktop.write(ACCENT, "blue");
            desktop.write(BAR, "ThemeDefault");
            desktop.write(GAPS, "(0, 8)");
            desktop.write(
                GLINT,
                "(\n    enabled: true,\n    color: (1.0, 1.0, 1.0),\n    length: 0.98,\n)",
            );
            desktop
        }

        fn write(&self, name: &str, text: &str) {
            let file = self.0.join(name);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, text).unwrap();
        }

        fn read(&self, name: &str) -> Option<String> {
            fs::read_to_string(self.0.join(name)).ok()
        }

        fn before(&self) -> PathBuf {
            self.0.join("before.ron")
        }

        /// Every file there is
        fn all(&self) -> BTreeMap<PathBuf, String> {
            let (mut all, mut folders) = (BTreeMap::new(), vec![self.0.clone()]);
            while let Some(folder) = folders.pop() {
                for entry in fs::read_dir(folder).unwrap() {
                    let path = entry.unwrap().path();
                    if path.is_dir() {
                        folders.push(path);
                    } else {
                        all.insert(path.clone(), fs::read_to_string(&path).unwrap());
                    }
                }
            }
            all
        }
    }

    impl Drop for Desktop {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn red() -> Look {
        let file = |name: &str, text: &str| (name.to_string(), Some(text.to_string()));
        Look {
            files: [
                file(ACCENT, "red"),
                file(BAR, "Color((0.1, 0.0, 0.0))"),
                file(LIGHT, "red"),
                file(PLAYER, "\"#FF0000\""),
            ]
            .into(),
            glint: Some([1.0, 0.0, 0.5]),
        }
    }

    #[test]
    fn brings_back_exactly_what_was_there() {
        let desktop = Desktop::new();
        let was = desktop.all();
        remember(&desktop.0, &desktop.before()).unwrap();
        red().apply(&desktop.0).unwrap();
        assert_eq!(desktop.read(ACCENT).as_deref(), Some("red"));
        assert_eq!(desktop.read(PLAYER).as_deref(), Some("\"#FF0000\""));
        bring_back(&desktop.0, &desktop.before()).unwrap();
        assert_eq!(desktop.all(), was);
    }

    #[test]
    fn before_is_only_saved_once() {
        let desktop = Desktop::new();
        remember(&desktop.0, &desktop.before()).unwrap();
        red().apply(&desktop.0).unwrap();
        remember(&desktop.0, &desktop.before()).unwrap();
        assert_eq!(desktop.read(ACCENT).as_deref(), Some("red"));
        bring_back(&desktop.0, &desktop.before()).unwrap();
        assert_eq!(desktop.read(ACCENT).as_deref(), Some("blue"));
        assert!(!desktop.before().exists());
        // Nothing to bring back is fine too.
        bring_back(&desktop.0, &desktop.before()).unwrap();
        assert_eq!(desktop.read(ACCENT).as_deref(), Some("blue"));
    }

    #[test]
    fn glint_keeps_its_other_settings() {
        let desktop = Desktop::new();
        red().apply(&desktop.0).unwrap();
        assert_eq!(
            desktop.read(GLINT).as_deref(),
            Some("(\n    enabled: true,\n    color: (1.0, 0.0, 0.5),\n    length: 0.98,\n)")
        );
        // The installer writes it like this.
        desktop.write(GLINT, "(enabled: true)");
        red().apply(&desktop.0).unwrap();
        assert_eq!(
            desktop.read(GLINT).as_deref(),
            Some("(color: (1.0, 0.0, 0.5), enabled: true)")
        );
        // Without HolyGlint there is no such file, and it stays that way.
        fs::remove_file(desktop.0.join(GLINT)).unwrap();
        red().apply(&desktop.0).unwrap();
        assert_eq!(desktop.read(GLINT), None);
    }

    #[test]
    fn gaps_changed_in_between_stay() {
        let desktop = Desktop::new();
        remember(&desktop.0, &desktop.before()).unwrap();
        red().apply(&desktop.0).unwrap();
        desktop.write(GAPS, "(0, 20)");
        bring_back(&desktop.0, &desktop.before()).unwrap();
        assert_eq!(desktop.read(GAPS).as_deref(), Some("(0, 20)"));
    }

    #[test]
    fn a_damaged_file_changes_nothing_and_is_put_aside() {
        let desktop = Desktop::new();
        fs::write(desktop.before(), "(files: {").unwrap();
        bring_back(&desktop.0, &desktop.before()).unwrap();
        assert_eq!(desktop.read(ACCENT).as_deref(), Some("blue"));
        // Otherwise it would be in the way forever.
        assert!(!desktop.before().exists());
        let aside = desktop.before().with_extension("damaged");
        assert_eq!(fs::read_to_string(aside).unwrap(), "(files: {");
    }

    #[test]
    fn how_see_through_glass_is_stays() {
        let desktop = Desktop::new();
        let glass = |color: &str, alpha: &str| {
            format!("(base: \"#{color}{alpha}\", on: \"#FFFFFFFF\", disabled: \"#{color}3A\")")
        };
        desktop.write(GLASS, &glass("0000FF", "C1"));
        remember(&desktop.0, &desktop.before()).unwrap();
        // The look was made when it was C1, too. Then someone changes it in COSMIC's settings.
        let red = Look {
            files: [(GLASS.to_string(), Some(glass("FF0000", "C1")))].into(),
            glint: None,
        };
        desktop.write(GLASS, &glass("0000FF", "75"));
        red.apply(&desktop.0).unwrap();
        assert_eq!(desktop.read(GLASS), Some(glass("FF0000", "75")));
        bring_back(&desktop.0, &desktop.before()).unwrap();
        assert_eq!(desktop.read(GLASS), Some(glass("0000FF", "75")));
        // A theme that was never changed has no such file, and one from another version may look different.
        for now in [None, Some("(base: (red: 1.0))")] {
            fs::remove_file(desktop.0.join(GLASS)).unwrap();
            if let Some(now) = now {
                desktop.write(GLASS, now);
            }
            red.apply(&desktop.0).unwrap();
            assert_eq!(desktop.read(GLASS), Some(glass("FF0000", "C1")));
        }
    }
}
