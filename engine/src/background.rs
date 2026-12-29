// SPDX-License-Identifier: GPL-3.0-only

//! COSMIC's own wallpaper: what it is now, changing it, and bringing the old one back.

use std::{collections::BTreeMap, fs, io, path::Path};

use serde::{Deserialize, Serialize};

/// Files below COSMIC's settings and what is in them. `None`: there is no such file.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Background {
    files: BTreeMap<String, Option<String>>,
}

/// Everything that is changed outside of our own settings
const FILES: [&str; 4] = [
    "com.system76.CosmicBackground.Dark/v1/all",
    "com.system76.CosmicBackground.Dark/v1/same-on-all",
    "com.system76.CosmicBackground.Light/v1/all",
    "com.system76.CosmicBackground.Light/v1/same-on-all",
];

impl Background {
    /// This picture on all screens. Dark and light mode both get it, because COSMIC can switch between them by itself.
    pub fn of(picture: &Path) -> Self {
        let all = format!(
            "(\n    output: \"all\",\n    source: Path({:?}),\n    filter_by_theme: true,\n    \
             rotation_frequency: 300,\n    filter_method: Lanczos,\n    scaling_mode: Zoom,\n    \
             sampling_method: Alphanumeric,\n)",
            picture.to_string_lossy()
        );
        let text = |name: &str| match name.ends_with("/all") {
            true => all.clone(),
            false => "true".into(),
        };
        let files = FILES.map(|name| (name.to_string(), Some(text(name))));
        Self {
            files: files.into(),
        }
    }

    fn now(cosmic: &Path) -> io::Result<Self> {
        let files = FILES
            .iter()
            .map(|name| Ok((name.to_string(), read(&cosmic.join(name))?)))
            .collect::<io::Result<_>>()?;
        Ok(Self { files })
    }

    /// Whether COSMIC shows this one already
    pub fn is_there(&self, cosmic: &Path) -> bool {
        Self::now(cosmic).is_ok_and(|now| now == *self)
    }

    fn load(file: &Path) -> io::Result<Self> {
        let mut background: Self = ron::from_str(&fs::read_to_string(file)?)
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
        // Older versions saved the colors of the desktop too. Those are not ours to change anymore.
        (background.files).retain(|name, _| FILES.contains(&name.as_str()));
        Ok(background)
    }

    fn save(&self, file: &Path) -> io::Result<()> {
        write(file, &ron::to_string(self).map_err(io::Error::other)?)?;
        // The wallpaper from before is the only one there is. It has to be on the disk before anything changes.
        fs::File::open(file)?.sync_all()?;
        fs::File::open(file.parent().unwrap_or(Path::new(".")))?.sync_all()
    }

    pub fn apply(&self, cosmic: &Path) -> io::Result<()> {
        for (name, text) in &self.files {
            let file = cosmic.join(name);
            match text {
                Some(text) => write(&file, text)?,
                None => remove(&file)?,
            }
        }
        Ok(())
    }
}

/// Saves the wallpaper from before our first one, once.
pub fn remember(cosmic: &Path, before: &Path) -> io::Result<()> {
    if before.try_exists()? {
        return Ok(());
    }
    Background::now(cosmic)?.save(before)
}

/// Brings that wallpaper back, if there is one.
pub fn bring_back(cosmic: &Path, before: &Path) -> io::Result<()> {
    if !before.try_exists()? {
        return Ok(());
    }
    match Background::load(before) {
        Err(err) if err.kind() == io::ErrorKind::InvalidData => {
            let aside = before.with_extension("damaged");
            fs::rename(before, &aside)?;
            eprintln!(
                "The wallpaper from before can't be read: {err}. It is in {} now. Pick yours in COSMIC's settings.",
                aside.display()
            );
            Ok(())
        }
        background => {
            background?.apply(cosmic)?;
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

pub(crate) fn read(file: &Path) -> io::Result<Option<String>> {
    match fs::read_to_string(file) {
        Ok(text) => Ok(Some(text)),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    }
}

/// All at once, so nobody reads half a file. Leaves files alone that have it already.
pub(crate) fn write(file: &Path, text: &str) -> io::Result<()> {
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        path::PathBuf,
        sync::atomic::{AtomicU32, Ordering},
    };

    const DARK: &str = "com.system76.CosmicBackground.Dark/v1/all";
    const LIGHT: &str = "com.system76.CosmicBackground.Light/v1/all";

    /// Settings of a desktop, gone after the test
    struct Desktop(PathBuf);

    impl Desktop {
        fn new() -> Self {
            static COUNT: AtomicU32 = AtomicU32::new(0);
            let count = COUNT.fetch_add(1, Ordering::Relaxed);
            let folder = format!("kosmicengine-background-{}-{count}", std::process::id());
            let desktop = Self(std::env::temp_dir().join(folder));
            desktop.write(DARK, "mine");
            for other in [
                "com.system76.CosmicTheme.Dark/v2/accent",
                "com.system76.CosmicTheme.Mode/v1/is_dark",
                "com.system76.CosmicPanel.Panel/v1/background",
                "com.system76.CosmicComp/v1/glint",
                "io.github.kogson.KosmicPlayer/v1/accent",
            ] {
                desktop.write(other, "not ours");
            }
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

    fn sea() -> Background {
        Background::of(Path::new("/a \"b\"/sea.jpg"))
    }

    #[test]
    fn changes_the_wallpaper_and_nothing_else() {
        let desktop = Desktop::new();
        let was = desktop.all();
        sea().apply(&desktop.0).unwrap();
        for mode in [DARK, LIGHT] {
            let text = desktop.read(mode).unwrap();
            assert!(
                text.contains(r#"source: Path("/a \"b\"/sea.jpg")"#),
                "{text}"
            );
        }
        let now = desktop.all();
        let mut changed = now
            .iter()
            .filter(|(file, text)| was.get(*file) != Some(text));
        assert!(changed.all(|(file, _)| file.to_str().unwrap().contains(".CosmicBackground.")));
    }

    #[test]
    fn knows_whether_it_is_there_already() {
        let desktop = Desktop::new();
        assert!(!sea().is_there(&desktop.0));
        sea().apply(&desktop.0).unwrap();
        assert!(sea().is_there(&desktop.0));
        assert!(!Background::of(Path::new("/other.jpg")).is_there(&desktop.0));
        desktop.write(LIGHT, "someone picked another one");
        assert!(!sea().is_there(&desktop.0));
    }

    #[test]
    fn brings_back_exactly_what_was_there() {
        let desktop = Desktop::new();
        let was = desktop.all();
        remember(&desktop.0, &desktop.before()).unwrap();
        sea().apply(&desktop.0).unwrap();
        assert_ne!(desktop.all(), was);
        bring_back(&desktop.0, &desktop.before()).unwrap();
        assert_eq!(desktop.all(), was);
    }

    #[test]
    fn colors_that_an_older_version_saved_stay_as_they_are_now() {
        let desktop = Desktop::new();
        let was = desktop.all();
        let before = r#"(files: {
            "com.system76.CosmicBackground.Dark/v1/all": Some("mine"),
            "com.system76.CosmicTheme.Dark/v2/accent": Some("old"),
            "com.system76.CosmicTheme.Mode/v1/is_dark": None,
        }, glint: Some((1.0, 0.0, 0.5)))"#;
        fs::write(desktop.before(), before).unwrap();
        desktop.write(DARK, "sea");
        bring_back(&desktop.0, &desktop.before()).unwrap();
        assert_eq!(desktop.all(), was);
    }

    #[test]
    fn before_is_only_saved_once() {
        let desktop = Desktop::new();
        remember(&desktop.0, &desktop.before()).unwrap();
        sea().apply(&desktop.0).unwrap();
        remember(&desktop.0, &desktop.before()).unwrap();
        bring_back(&desktop.0, &desktop.before()).unwrap();
        assert_eq!(desktop.read(DARK).as_deref(), Some("mine"));
        assert!(!desktop.before().exists());
        // Nothing to bring back is fine too.
        bring_back(&desktop.0, &desktop.before()).unwrap();
        assert_eq!(desktop.read(DARK).as_deref(), Some("mine"));
    }

    #[test]
    fn a_damaged_file_changes_nothing_and_is_put_aside() {
        let desktop = Desktop::new();
        fs::write(desktop.before(), "(files: {").unwrap();
        bring_back(&desktop.0, &desktop.before()).unwrap();
        assert_eq!(desktop.read(DARK).as_deref(), Some("mine"));
        // Otherwise it would be in the way forever.
        assert!(!desktop.before().exists());
        let aside = desktop.before().with_extension("damaged");
        assert_eq!(fs::read_to_string(aside).unwrap(), "(files: {");
    }
}
