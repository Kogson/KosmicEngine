// SPDX-License-Identifier: GPL-3.0-only

//! Where Steam keeps its games and what belongs to them. Nothing here changes Steam's files.

use std::{
    fs, iter,
    path::{Path, PathBuf},
};

use serde_json::Value;

/// Where Steam can be in the home folder: installed as usual, from Flatpak or as a Snap
const STEAM: [&str; 5] = [
    ".steam/steam",
    ".local/share/Steam",
    ".var/app/com.valvesoftware.Steam/.local/share/Steam",
    ".var/app/com.valvesoftware.Steam/data/Steam",
    "snap/steam/common/.local/share/Steam",
];
/// What every scene takes pictures, letters and shaders from
const ASSETS: &str = "steamapps/common/wallpaper_engine/assets";
/// Strangers write these files. The largest one of 20 had 230 kB.
const LARGEST: u64 = 4 << 20;

/// Steam's own folders, and the ones on other drives. The same one can come up twice, because there is more than one way
/// to it.
pub fn libraries(home: &Path) -> impl Iterator<Item = PathBuf> {
    STEAM.iter().flat_map(|steam| {
        let steam = home.join(steam);
        let list =
            fs::read_to_string(steam.join("steamapps/libraryfolders.vdf")).unwrap_or_default();
        let others = list.lines().filter_map(|line| {
            // "path"    "/media/games"
            let mut words = line.split('"').skip(1).step_by(2);
            (words.next() == Some("path")).then(|| words.next().map(PathBuf::from))?
        });
        iter::once(steam).chain(others.collect::<Vec<_>>())
    })
}

/// The shared files of Wallpaper Engine, if it is installed
pub fn assets(home: &Path) -> Option<PathBuf> {
    libraries(home)
        .map(|library| library.join(ASSETS))
        .find(|assets| assets.is_dir())
}

/// Where they are in a home folder with Steam as usual
pub fn usual(home: &Path) -> PathBuf {
    home.join(STEAM[0]).join(ASSETS)
}

/// What one of these files says
pub fn json(file: &Path) -> Option<Value> {
    if fs::metadata(file).ok()?.len() > LARGEST {
        return None;
    }
    let text = fs::read(file).ok()?;
    // Some editors on Windows put this in front.
    serde_json::from_slice(text.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&text)).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn home(name: &str) -> PathBuf {
        let home = format!("kosmicengine-steam-{}-{name}", std::process::id());
        let home = std::env::temp_dir().join(home);
        let _ = fs::remove_dir_all(&home);
        home
    }

    #[test]
    fn finds_the_shared_files_in_every_library() {
        let home = home("assets");
        let (steam, games) = (home.join(".local/share/Steam"), home.join("Games drive"));
        fs::create_dir_all(steam.join("steamapps")).unwrap();
        assert_eq!(assets(&home), None);
        let list = format!("\t\t\"path\"\t\t\"{}\"\n", games.to_str().unwrap());
        fs::write(steam.join("steamapps/libraryfolders.vdf"), list).unwrap();
        fs::create_dir_all(games.join(ASSETS)).unwrap();
        assert_eq!(assets(&home), Some(games.join(ASSETS)));
        fs::create_dir_all(steam.join(ASSETS)).unwrap();
        assert_eq!(assets(&home), Some(steam.join(ASSETS)));
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn reads_files_as_windows_writes_them_but_no_huge_ones() {
        let home = home("json");
        fs::create_dir_all(&home).unwrap();
        let file = home.join("project.json");
        let says = |text: &str| {
            fs::write(&file, text).unwrap();
            json(&file)
        };
        assert_eq!(says(r#"{"a": 1}"#).unwrap()["a"], 1);
        assert_eq!(says("\u{feff}{\"a\": 1}").unwrap()["a"], 1);
        assert_eq!(says("{"), None);
        assert_eq!(says(&format!("[{}]", " ".repeat(5 << 20))), None);
        fs::remove_dir_all(&home).unwrap();
        assert_eq!(json(&file), None);
    }
}
