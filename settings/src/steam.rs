// SPDX-License-Identifier: GPL-3.0-only

//! The wallpapers that Steam downloaded for Wallpaper Engine. Nothing here changes Steam's files.

use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
};

use cosmic::widget::image::Handle;
use kosmicengine::steam;

/// In each of Steam's libraries. Every wallpaper has a folder in there, with its number as the name.
const WALLPAPERS: &str = "steamapps/workshop/content/431960";
/// Opens the Workshop in Steam, without the kinds that can't be shown. Who asks for two kinds there gets none.
pub const WORKSHOP: &str = "steam://openurl/https://steamcommunity.com/workshop/browse/?appid=431960&requiredtags%5B%5D=Wallpaper&excludedtags%5B%5D=Web&excludedtags%5B%5D=Application";
/// The width and height of a preview. Wallpaper Engine makes them square.
const PREVIEW: u32 = 192;

#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    /// Its number in the Workshop
    pub id: String,
    pub name: String,
    pub file: PathBuf,
    pub preview: Option<PathBuf>,
    /// Drawn live, or a video
    pub scene: bool,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Found {
    pub items: Vec<Item>,
    /// How many there are of these, which can't be shown
    pub webs: usize,
}

/// All wallpapers of Wallpaper Engine that Steam has on this PC
pub fn find(home: &Path) -> Found {
    let mut found = Found::default();
    let mut seen = HashSet::new();
    let folders = steam::libraries(home);
    let folders = folders.flat_map(|library| fs::read_dir(library.join(WALLPAPERS)));
    for folder in folders.flatten().flatten() {
        let Ok(id) = folder.file_name().into_string() else {
            continue;
        };
        // The same folder can come up twice, because there is more than one way to it.
        if id.bytes().all(|byte| byte.is_ascii_digit())
            && !seen.contains(&id)
            && read(&folder.path(), &id, &mut found).is_some()
        {
            seen.insert(id);
        }
    }
    (found.items).sort_by_cached_key(|item| (item.name.to_lowercase(), item.id.clone()));
    found
}

/// `None` if it is nothing we know. Strangers wrote what is in there.
fn read(folder: &Path, id: &str, found: &mut Found) -> Option<()> {
    let about = steam::json(&folder.join("project.json"))?;
    let scene = match about["type"].as_str()?.to_ascii_lowercase().as_str() {
        "scene" => true,
        "video" => false,
        "web" => {
            found.webs += 1;
            return Some(());
        }
        _ => return None,
    };
    let folder = folder.canonicalize().ok()?;
    // Only a file in its own folder, also after following links
    let own = |name: &Path| {
        let file = folder.join(name).canonicalize().ok()?;
        (file.starts_with(&folder) && file.is_file()).then_some(file)
    };
    let mut file = PathBuf::from(about["file"].as_str()?);
    if scene {
        file.set_extension("pkg"); // it names what is in its package
        own("project.json".as_ref())?; // which comes along
    }
    let title = about["title"].as_str().unwrap_or_default();
    let title: String = title.chars().take(128).collect();
    let words: Vec<_> = title.split_whitespace().collect();
    found.items.push(Item {
        id: id.into(),
        name: if words.is_empty() {
            id.into()
        } else {
            words.join(" ")
        },
        file: own(&file)?,
        preview: (about["preview"].as_str()).and_then(|name| own(name.as_ref())),
        scene,
    });
    Some(())
}

/// Its picture, or the first one if it moves
pub fn preview(file: &Path) -> Result<Handle, String> {
    let picture = image::ImageReader::open(file)
        .and_then(image::ImageReader::with_guessed_format)
        .map_err(|err| err.to_string())?;
    let picture = picture.decode().map_err(|err| err.to_string())?;
    let filter = image::imageops::FilterType::Triangle;
    let small = picture.resize_to_fill(PREVIEW, PREVIEW, filter).to_rgba8();
    Ok(Handle::from_rgba(PREVIEW, PREVIEW, small.into_raw()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::symlink};

    /// A home folder with a Steam in it
    struct Home(PathBuf);

    impl Home {
        fn new(name: &str) -> Self {
            let folder = format!("kosmic-steam-{}-{name}", std::process::id());
            let home = Self(std::env::temp_dir().join(folder));
            fs::create_dir_all(home.0.join(STEAM)).unwrap();
            home
        }

        /// The folder of a wallpaper with a video in it, in Steam's own library or another one
        fn wallpaper(&self, library: &str, number: &str, json: &str) -> PathBuf {
            let folder = self.0.join(library).join(WALLPAPERS).join(number);
            fs::create_dir_all(&folder).unwrap();
            fs::write(folder.join("project.json"), json).unwrap();
            fs::write(folder.join("a.mp4"), "a video").unwrap();
            folder
        }

        fn names(&self) -> Vec<String> {
            let items = find(&self.0).items.into_iter();
            items.map(|item| item.name).collect()
        }
    }

    impl Drop for Home {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    const STEAM: &str = ".local/share/Steam";

    fn video(title: &str) -> String {
        format!(r#"{{"type": "video", "title": "{title}", "file": "a.mp4"}}"#)
    }

    #[test]
    fn without_steam_there_is_nothing() {
        assert_eq!(find(Path::new("/missing")), Found::default());
        assert_eq!(find(&Home::new("empty").0), Found::default());
    }

    #[test]
    fn finds_a_video_with_its_name_and_preview() {
        let home = Home::new("one");
        let json = r#"{"type": "video", "title": "Ocean", "file": "a.mp4", "preview": "p.gif"}"#;
        let folder = home.wallpaper(STEAM, "123", json);
        fs::write(folder.join("p.gif"), "").unwrap();
        let folder = folder.canonicalize().unwrap();
        assert_eq!(
            find(&home.0).items,
            [Item {
                id: "123".into(),
                name: "Ocean".into(),
                file: folder.join("a.mp4"),
                preview: Some(folder.join("p.gif")),
                scene: false,
            }]
        );
    }

    #[test]
    fn finds_a_scene_in_its_package() {
        let home = Home::new("scenes");
        for (number, file) in [("1", "scene"), ("2", "gifscene")] {
            let json =
                format!(r#"{{"type": "Scene", "title": "{number}", "file": "{file}.json"}}"#);
            let folder = home.wallpaper(STEAM, number, &json);
            assert_eq!(home.names().len(), number.parse::<usize>().unwrap() - 1); // nothing to show
            fs::write(folder.join(file).with_extension("pkg"), "").unwrap();
        }
        let items = find(&home.0).items;
        assert!(items.iter().all(|item| item.scene));
        let files = items.iter().map(|item| item.file.file_name().unwrap());
        assert_eq!(files.collect::<Vec<_>>(), ["scene.pkg", "gifscene.pkg"]);
    }

    #[test]
    fn looks_into_every_library_and_counts_nothing_twice() {
        let home = Home::new("libraries");
        let path = |name: &str| home.0.join(name).to_str().unwrap().to_string();
        let libraries = format!(
            "\"libraryfolders\"\n{{\n\t\"0\"\n\t{{\n\t\t\"path\"\t\t\"{}\"\n\t}}\n\t\"1\"\n\t{{\n\t\t\"path\"\t\t\"{}\"\n\t\t\"label\"\t\t\"path\"\n\t}}\n\t\"2\"\n\t{{\n\t\t\"path\"\t\t\"{}\"\n\t}}\n}}\n",
            path(STEAM),
            path("Games drive"),
            path("not there")
        );
        home.wallpaper(STEAM, "1", &video("sky"));
        home.wallpaper("Games drive", "2", &video("Moon"));
        fs::write(
            home.0.join(STEAM).join("steamapps/libraryfolders.vdf"),
            libraries,
        )
        .unwrap();
        // Debian's Steam has another folder, and this leads to it.
        fs::create_dir(home.0.join(".steam")).unwrap();
        symlink(home.0.join(STEAM), home.0.join(".steam/steam")).unwrap();
        assert_eq!(home.names(), ["Moon", "sky"]);
        // The rest of one that was moved does not hide the real one.
        fs::write(
            home.0.join(STEAM).join(WALLPAPERS).join("1/project.json"),
            "",
        )
        .unwrap();
        home.wallpaper("Games drive", "1", &video("sky"));
        assert_eq!(home.names(), ["Moon", "sky"]);
    }

    #[test]
    fn finds_steam_from_flatpak_and_snap() {
        for steam in [
            ".steam/steam",
            ".var/app/com.valvesoftware.Steam/.local/share/Steam",
            "snap/steam/common/.local/share/Steam",
        ] {
            let home = Home::new("others");
            home.wallpaper(steam, "1", &video("sky"));
            assert_eq!(home.names(), ["sky"], "{steam}");
        }
    }

    #[test]
    fn counts_what_cant_be_shown_and_skips_what_cant_be_read() {
        let home = Home::new("kinds");
        home.wallpaper(STEAM, "1", r#"{"type": "Scene", "file": "scene.json"}"#); // without one
        home.wallpaper(STEAM, "2", r#"{"type": "scene"}"#);
        home.wallpaper(STEAM, "3", r#"{"type": "WEB"}"#);
        home.wallpaper(STEAM, "4", &video("sky").replace("video", "Video"));
        home.wallpaper(STEAM, "5", r#"{"type": "video", "title": "#);
        home.wallpaper(STEAM, "6", r#"["video"]"#);
        home.wallpaper(STEAM, "7", r#"{"type": "application"}"#);
        home.wallpaper(STEAM, "not a number", &video("other"));
        fs::write(home.0.join(STEAM).join(WALLPAPERS).join("8"), "").unwrap();
        let found = find(&home.0);
        assert_eq!((found.items.len(), found.webs), (1, 1));
    }

    #[test]
    fn a_name_is_one_line_and_never_empty() {
        let home = Home::new("names");
        home.wallpaper(STEAM, "1", &video(r"星空 \n\t at night "));
        home.wallpaper(STEAM, "2", &video(" "));
        home.wallpaper(STEAM, "3", r#"{"type": "video", "file": "a.mp4"}"#);
        home.wallpaper(STEAM, "4", &video(&"x".repeat(5000)));
        let names = home.names();
        assert_eq!(names[..2], ["2", "3"]);
        assert_eq!(names[2].len(), 128);
        assert_eq!(names[3], "星空 at night");
    }

    /// Strangers write these files.
    #[test]
    fn takes_only_files_of_the_wallpaper_itself() {
        let home = Home::new("outside");
        let secret = home.0.join("secret.mp4");
        fs::write(&secret, "").unwrap();
        home.wallpaper(STEAM, "2", r#"{"type": "scene"}"#);
        let up = "../".repeat(20) + secret.to_str().unwrap();
        for file in [
            secret.to_str().unwrap(),
            &up,
            "link.mp4",
            "missing.mp4",
            "",
            ".",
            "../2/a.mp4",
        ] {
            let json = format!(r#"{{"type": "video", "title": "bad", "file": "{file}"}}"#);
            let folder = home.wallpaper(STEAM, "1", &json);
            let _ = symlink(&secret, folder.join("link.mp4"));
            assert_eq!(home.names(), Vec::<String>::new(), "{file}");
            // Without a preview of its own it is still a video.
            let json = format!(
                r#"{{"type": "video", "title": "good", "file": "a.mp4", "preview": "{file}"}}"#
            );
            home.wallpaper(STEAM, "1", &json);
            let items = find(&home.0).items;
            assert_eq!((items.len(), &items[0].preview), (1, &None), "{file}");
        }
        // The same goes for both files of a scene.
        for (bad, good) in [("scene.pkg", "project.json"), ("project.json", "scene.pkg")] {
            let json = r#"{"type": "scene", "title": "scene", "file": "scene.json"}"#;
            let folder = home.wallpaper(STEAM, "3", json);
            fs::write(folder.join("scene.pkg"), "").unwrap();
            assert_eq!(home.names(), ["good", "scene"], "{good}");
            fs::write(&secret, json).unwrap();
            fs::remove_file(folder.join(bad)).unwrap();
            symlink(&secret, folder.join(bad)).unwrap();
            assert_eq!(home.names(), ["good"], "{bad}");
            fs::remove_dir_all(folder).unwrap();
        }
    }

    #[test]
    fn previews_are_small_squares_whatever_their_name_says() {
        let home = Home::new("previews");
        let wide = image::RgbImage::from_pixel(640, 360, image::Rgb([200, 20, 20]));
        for (name, format) in [
            ("a.gif", image::ImageFormat::Gif),
            ("a.jpg", image::ImageFormat::Jpeg),
            ("really a png.gif", image::ImageFormat::Png),
        ] {
            let file = home.0.join(name);
            wide.save_with_format(&file, format).unwrap();
            let Ok(Handle::Rgba {
                width,
                height,
                pixels,
                ..
            }) = preview(&file)
            else {
                panic!("{name}");
            };
            assert_eq!((width, height), (192, 192), "{name}");
            assert!(pixels[0].abs_diff(200) < 9 && pixels[3] == 255, "{name}");
        }
        fs::write(home.0.join("broken.gif"), "GIF89a").unwrap();
        assert!(preview(&home.0.join("broken.gif")).is_err());
        assert!(preview(&home.0.join("missing.gif")).is_err());
    }
}
