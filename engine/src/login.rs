// SPDX-License-Identifier: GPL-3.0-only

//! The wallpaper behind COSMIC's login screen, for those who ran `login-screen.sh`.

use std::{
    collections::BTreeMap,
    fs, io,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};

use cosmic_config::{Config, CosmicConfigEntry};
use serde::{Deserialize, Serialize};

use crate::{
    CONFIG, Look, Settings, Wallpaper,
    background::{self, Background},
};

/// The user of the login screen can't read anything in the home folder.
pub const FOLDER: &str = "/var/lib/kosmicengine";
const CLEAR: &str = "/usr/local/lib/kosmicengine/clear.png";

/// Whether `login-screen.sh` did its work
pub fn is_set_up() -> bool {
    Path::new("/usr/local/bin/cosmic-greeter-start").exists()
}

/// What COSMIC says it shows on a screen
#[derive(Serialize, Deserialize)]
enum Shown {
    Path(PathBuf),
}

/// Leaves the wallpaper in `folder` for the next login. COSMIC's login screen paints the picture from `state` over
/// everything, so that becomes a clear one. After logging in, COSMIC puts its own there again.
pub fn leave(mut settings: Settings, folder: &Path, state: &Path) -> io::Result<()> {
    let (files, cosmic) = (folder.join("files"), folder.join("cosmic"));
    for old in [&files, &cosmic] {
        match fs::remove_dir_all(old) {
            Err(err) if err.kind() != io::ErrorKind::NotFound => return Err(err),
            _ => {}
        }
    }
    // Without them, the login screen is COSMIC's own.
    let Some(mut wallpaper) = settings.shown().filter(|_| settings.on).cloned() else {
        return Ok(());
    };
    fs::create_dir(&files)?;
    // There is nothing there that could draw a scene, only its picture. That has its look already.
    if wallpaper.is_scene() {
        wallpaper = Wallpaper {
            file: wallpaper.picture().to_string_lossy().into(),
            moving: false,
            look: Look::default(),
            intro: 0.0,
            options: BTreeMap::new(),
            ..wallpaper
        };
    }
    let file = PathBuf::from(&wallpaper.file);
    let there = |file: &Path| files.join(file.file_name().unwrap_or_default());
    // The login screen has its own copy of the service. An older one only knows the picture from the file.
    let plain = file.with_file_name("picture.jpg");
    let plain = plain.is_file().then_some(plain);
    for file in [&file, &wallpaper.picture()].into_iter().chain(&plain) {
        // A second name for the same file is there at once and takes no space.
        if !there(file).exists() {
            fs::hard_link(file, there(file)).or_else(|_| fs::copy(file, there(file)).map(drop))?;
            // Only if it has to be, because the file can be Steam's as well.
            if fs::metadata(there(file))?.permissions().mode() & 0o004 == 0 {
                fs::set_permissions(there(file), fs::Permissions::from_mode(0o644))?;
            }
        }
    }
    wallpaper.file = there(&file).to_string_lossy().into();
    Background::of(&wallpaper.picture()).apply(&cosmic)?;
    settings.list = vec![wallpaper];
    settings.making = None;
    Config::with_custom_path(CONFIG, Settings::VERSION, folder.into())
        .and_then(|config| settings.write_entry(&config))
        .map_err(io::Error::other)?;

    let screens: Vec<(String, Shown)> =
        ron::from_str(&fs::read_to_string(state)?).map_err(io::Error::other)?;
    let clear = (screens.into_iter()).map(|(screen, _)| (screen, Shown::Path(CLEAR.into())));
    let clear = ron::to_string(&clear.collect::<Vec<_>>()).map_err(io::Error::other)?;
    background::write(state, &clear)
}

/// Puts the picture there again after a restart in the same session. COSMIC only does that for a new one, and until then
/// everything that asks what is on the screen gets the clear one.
pub fn take_back(picture: &Path, state: &Path) -> io::Result<()> {
    let Some(shows) = background::read(state)? else {
        return Ok(());
    };
    let picture = format!("{:?}", picture.to_string_lossy());
    background::write(state, &shows.replace(&format!("{CLEAR:?}"), &picture))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leaves_the_wallpaper_and_a_clear_picture() {
        let home = std::env::temp_dir().join(format!("kosmicengine-login-{}", std::process::id()));
        let (folder, state) = (home.join("login"), home.join("wallpapers"));
        fs::create_dir_all(&folder).unwrap();
        for file in ["sea.mp4", "picture.jpg"] {
            fs::write(home.join(file), file).unwrap();
            fs::set_permissions(home.join(file), fs::Permissions::from_mode(0o600)).unwrap();
        }
        let before = r#"[("DP-1",Path("/sea.jpg")),("DP-2",Path("/sea.jpg"))]"#;
        fs::write(&state, before).unwrap();
        let mut settings = Settings {
            on: true,
            list: vec![Wallpaper {
                id: "sea".into(),
                moving: true,
                file: home.join("sea.mp4").to_string_lossy().into(),
                ..Wallpaper::default()
            }],
            ..Settings::default()
        };
        let left = || {
            let config = Config::with_custom_path(CONFIG, Settings::VERSION, folder.clone());
            Settings::get_entry(&config.unwrap()).unwrap_or_else(|(_, settings)| settings)
        };
        let read = |file: &Path| fs::read_to_string(file).unwrap();

        leave(settings.clone(), &folder, &state).unwrap();
        let file = folder.join("files/sea.mp4");
        assert_eq!(Path::new(&left().shown().unwrap().file), file);
        assert_eq!(read(&file), "sea.mp4");
        assert_eq!(read(&left().shown().unwrap().picture()), "picture.jpg");
        assert_eq!(
            fs::metadata(&file).unwrap().permissions().mode() & 0o777,
            0o644
        );
        assert_eq!(read(&state), before.replace("/sea.jpg", CLEAR));

        // The service starts again in the same session.
        take_back(Path::new("/sea.jpg"), &state).unwrap();
        assert_eq!(read(&state), before);
        // What COSMIC wrote stays, and there may be nothing at all.
        take_back(Path::new("/lake.jpg"), &state).unwrap();
        assert_eq!(read(&state), before);
        take_back(Path::new("/lake.jpg"), &home.join("nothing")).unwrap();
        assert!(!home.join("nothing").exists());

        // With a look there is another picture. An older login screen only knows the first one.
        settings.list[0].look.hue = 0.5;
        let still = settings.list[0].still().unwrap();
        fs::write(&still, "green").unwrap();
        leave(settings.clone(), &folder, &state).unwrap();
        assert_eq!(read(&left().shown().unwrap().picture()), "green");
        assert_eq!(read(&folder.join("files/picture.jpg")), "picture.jpg");

        // Switched off, COSMIC's own picture stays, and nothing of ours does.
        fs::write(&state, before).unwrap();
        settings.on = false;
        leave(settings.clone(), &folder, &state).unwrap();
        assert!(!folder.join("cosmic").exists() && !file.exists());
        assert_eq!(read(&state), before);

        // Without its file, too.
        settings.on = true;
        fs::remove_file(home.join("sea.mp4")).unwrap();
        assert!(leave(settings, &folder, &state).is_err());
        assert_eq!(read(&state), before);
        fs::remove_dir_all(&home).unwrap();
    }

    /// The login screen has no Steam, and its copy of the service may not know scenes.
    #[test]
    fn a_scene_is_only_a_picture_there() {
        let home = std::env::temp_dir().join(format!("kosmicengine-scene-{}", std::process::id()));
        let (folder, state) = (home.join("login"), home.join("state"));
        fs::create_dir_all(&folder).unwrap();
        fs::write(&state, "[]").unwrap();
        for file in ["wallpaper.pkg", "picture.jpg"] {
            fs::write(home.join(file), file).unwrap();
        }
        let mut scene = Wallpaper {
            file: home.join("wallpaper.pkg").to_str().unwrap().into(),
            moving: true,
            intro: 5.0,
            options: [("clock".into(), "false".into())].into(),
            ..Wallpaper::default()
        };
        let left = |scene: &Wallpaper| {
            let settings = Settings {
                on: true,
                list: vec![scene.clone()],
                ..Settings::default()
            };
            leave(settings, &folder, &state).unwrap();
            let config = Config::with_custom_path(CONFIG, Settings::VERSION, folder.clone());
            let settings = Settings::get_entry(&config.unwrap()).unwrap_or_else(|(_, left)| left);
            let files = fs::read_dir(folder.join("files")).unwrap().count();
            let now = settings.list[0].clone();
            (fs::read_to_string(now.picture()).unwrap(), files, now)
        };
        let (shows, files, now) = left(&scene);
        assert_eq!((shows.as_str(), files), ("picture.jpg", 1));
        assert!(!now.needs_player() && now.options.is_empty());
        // Its look is in the picture already.
        scene.look.hue = 0.5;
        fs::write(scene.still().unwrap(), "green").unwrap();
        let (shows, _, now) = left(&scene);
        assert_eq!((shows.as_str(), now.needs_player()), ("green", false));
        fs::remove_dir_all(home).unwrap();
    }

    /// It can be Steam's as well.
    #[test]
    fn a_file_that_everyone_can_read_keeps_its_rights() {
        let home = std::env::temp_dir().join(format!("kosmicengine-rights-{}", std::process::id()));
        let (folder, state, file) = (home.join("login"), home.join("state"), home.join("a.mp4"));
        fs::create_dir_all(&folder).unwrap();
        fs::write(&state, "[]").unwrap();
        fs::write(&file, "").unwrap();
        fs::write(home.join("picture.jpg"), "").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o775)).unwrap();
        let wallpaper = Wallpaper {
            file: file.to_str().unwrap().into(),
            moving: true,
            ..Wallpaper::default()
        };
        let settings = Settings {
            on: true,
            list: vec![wallpaper],
            ..Settings::default()
        };
        let done = leave(settings, &folder, &state);
        let mode = fs::metadata(&file).unwrap().permissions().mode() & 0o777;
        let there = folder.join("files/a.mp4").exists();
        fs::remove_dir_all(&home).unwrap();
        done.unwrap();
        assert_eq!((mode, there), (0o775, true));
    }
}
