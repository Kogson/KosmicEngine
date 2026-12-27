// SPDX-License-Identifier: GPL-3.0-only

//! Makes a theme from the colors of a wallpaper.

use std::{
    f32::consts::TAU,
    fs, io,
    path::{Path, PathBuf},
    time::SystemTime,
};

use cosmic::{
    cosmic_config::{Config, ConfigGet, ConfigSet, CosmicConfigEntry},
    cosmic_theme::{
        Container, DARK_PALETTE, LIGHT_PALETTE, Theme, ThemeBuilder,
        palette::{
            FromColor, IntoColor, IsWithinBounds, Oklab, Oklch, Srgb, Srgba,
            convert::FromColorUnclamped,
        },
    },
};
use image::RgbImage;
use kosmicengine::look::Look;

/// The colors of a picture are sorted into this many hues.
const HUES: usize = 24;
/// The average strength of the colors below which a picture counts as black and white
const GRAY: f32 = 0.02;

/// The strongest color of a picture, or a light gray with its tint if it has none
pub fn main_color(picture: &RgbImage) -> [f32; 3] {
    let small = image::imageops::thumbnail(picture, 64, 36);
    // The sum of the colors, and how much they count
    let mut hues = [(Oklab::new(0.0, 0.0, 0.0), 0.0); HUES];
    let mut all = Oklab::new(0.0, 0.0, 0.0);
    for pixel in small.pixels() {
        let color: Oklab = Srgb::from(pixel.0).into_format::<f32>().into_color();
        let chroma = color.a.hypot(color.b);
        let hue = color.b.atan2(color.a).rem_euclid(TAU) / TAU;
        let (sum, weight) = &mut hues[(hue * HUES as f32) as usize % HUES];
        *sum += color * chroma;
        *weight += chroma;
        all += color;
    }
    let count = small.pixels().len() as f32;
    let strength = hues.iter().map(|(_, weight)| weight).sum::<f32>() / count;
    let color = if strength < GRAY {
        Oklab::new(0.85, all.a / count, all.b / count)
    } else {
        let strongest = hues.iter().max_by(|one, other| one.1.total_cmp(&other.1));
        strongest.map_or(all / count, |(sum, weight)| *sum / *weight)
    };
    Srgb::from_color(color).into()
}

/// The desktop in one color. Spacing, corners, fonts and frosted glass stay as they are.
///
/// Both modes get it, so it also fits when COSMIC goes from dark to light in the morning.
pub fn look(color: [f32; 3], light: bool, picture: &Path, cosmic: &Path) -> io::Result<Look> {
    let color: Oklch = Srgb::from(color).into_color();
    // COSMIC writes its settings itself, but not into the ones that are in use.
    let work = Work::new()?;
    let mut others = Look {
        glint: Some(tone(color, 0.80, 0.13).into()),
        ..Look::default()
    };
    let mut add = |name: String, text: String| others.files.insert(name, Some(text));

    for (mode, is_light) in [("Dark", false), ("Light", true)] {
        let window = theme(color, mode, is_light, cosmic, &work.0)?;
        if is_light == light {
            for bar in ["Panel", "Dock"] {
                let name = format!("com.system76.CosmicPanel.{bar}/v1/background");
                if fs::read_to_string(cosmic.join(&name)).is_ok_and(|now| now.contains("Color(")) {
                    let Srgb {
                        red, green, blue, ..
                    } = window;
                    add(name, format!("Color(({red:.4}, {green:.4}, {blue:.4}))"));
                }
            }
        }
        let wallpaper = format!("com.system76.CosmicBackground.{mode}/v1");
        add(format!("{wallpaper}/same-on-all"), "true".into());
        add(
            format!("{wallpaper}/all"),
            format!(
                "(\n    output: \"all\",\n    source: Path({:?}),\n    filter_by_theme: true,\n    \
                 rotation_frequency: 300,\n    filter_method: Lanczos,\n    scaling_mode: Zoom,\n    \
                 sampling_method: Alphanumeric,\n)",
                picture.to_string_lossy()
            ),
        );
    }
    add(
        "com.system76.CosmicTheme.Mode/v1/is_dark".into(),
        (!light).to_string(),
    );
    // Its popup is always dark.
    let accent = tone(color, 0.80, 0.13).into_format::<u8>();
    add(
        "io.github.kogson.KosmicPlayer/v1/accent".into(),
        format!("\"#{accent:X}\""),
    );

    let mut look = Look::now(&work.0.join("cosmic"))?;
    look.files.retain(|_, text| text.is_some());
    look.files.extend(others.files);
    look.glint = others.glint;
    Ok(look)
}

/// Makes the theme for one mode in the folder `work`, and returns the color of its windows.
fn theme(color: Oklch, mode: &str, light: bool, cosmic: &Path, work: &Path) -> io::Result<Srgb> {
    let name = format!("com.system76.CosmicTheme.{mode}");
    let names = [name.clone(), format!("{name}.Builder")];
    for name in &names {
        let folder = format!("{name}/v{}", Theme::VERSION);
        let to = work.join("cosmic").join(&folder);
        fs::create_dir_all(&to)?;
        let Ok(files) = fs::read_dir(cosmic.join(&folder)) else {
            continue; // never changed
        };
        for file in files {
            let file = file?;
            fs::copy(file.path(), to.join(file.file_name()))?;
        }
    }
    let [config, from] = names
        .map(|name| Config::with_custom_path(&name, Theme::VERSION, work.to_path_buf()))
        .map(|config| config.map_err(io::Error::other));
    let (config, from) = (config?, from?);

    // What was never changed is not an error.
    let (Ok(mut builder) | Err((_, mut builder))) = ThemeBuilder::get_entry(&from);
    if builder.palette.is_dark() == light {
        builder.palette = if light {
            LIGHT_PALETTE.clone()
        } else {
            DARK_PALETTE.clone()
        };
    }
    // Lines that someone gave a color of their own. COSMIC makes them from the window's color.
    let plain = builder.clone().build();
    let lines = [
        ("background", plain.background(false)),
        ("primary", plain.primary(false)),
        ("secondary", plain.secondary(false)),
        ("transparent_background", plain.background(true)),
        ("transparent_primary", plain.primary(true)),
        ("transparent_secondary", plain.secondary(true)),
    ]
    .into_iter()
    .filter(|(name, plain)| {
        (config.get::<Container>(name)).is_ok_and(|now| !alike(now.divider, plain.divider))
    })
    .map(|(name, _)| name)
    .collect::<Vec<_>>();

    let (accent, window, text, outline) = if light {
        ((0.46, 0.15), (0.96, 0.015), 0.22, (0.55, 0.17))
    } else {
        ((0.80, 0.13), (0.16, 0.03), 0.93, (0.70, 0.17))
    };
    let window = tone(color, window.0, window.1);
    let outline = tone(color, outline.0, outline.1);
    builder.accent = Some(tone(color, accent.0, accent.1));
    builder.bg_color = Some(window.into());
    // COSMIC makes these two from the window's color then.
    builder.primary_container_bg = None;
    builder.secondary_container_bg = None;
    builder.neutral_tint = Some(tone(color, 0.30, 0.03));
    builder.text_tint = Some(tone(color, text, 0.02));
    builder.window_hint = Some(outline);

    builder.write_entry(&from).map_err(io::Error::other)?;
    (builder.build().write_entry(&config)).map_err(io::Error::other)?;
    for name in lines {
        let mut container: Container = config.get(name).map_err(io::Error::other)?;
        container.divider = outline.into();
        config.set(name, container).map_err(io::Error::other)?;
    }
    Ok(window)
}

/// The same hue with another lightness, and as strong as a screen can show it, but not stronger than `most`
fn tone(color: Oklch, lightness: f32, most: f32) -> Srgb {
    let mut tone = Oklch::new(lightness, color.chroma.min(most), color.hue);
    while tone.chroma > 0.001 && !Srgb::from_color_unclamped(tone).is_within_bounds() {
        tone.chroma *= 0.95;
    }
    Srgb::from_color(tone)
}

/// Another version of COSMIC may calculate a little differently.
fn alike(one: Srgba, other: Srgba) -> bool {
    [
        (one.red, other.red),
        (one.green, other.green),
        (one.blue, other.blue),
    ]
    .iter()
    .all(|(one, other)| (one - other).abs() < 0.1)
}

/// A folder that is gone afterwards
struct Work(PathBuf);

impl Work {
    fn new() -> io::Result<Self> {
        let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
        let name = format!(
            "kosmic-{}-{}",
            std::process::id(),
            now.map_or(0, |now| now.as_nanos())
        );
        let folder = std::env::temp_dir().join(name);
        fs::create_dir(&folder)?;
        Ok(Self(folder))
    }
}

impl Drop for Work {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cosmic::{
        cosmic_config::{Config, ConfigGet, ConfigSet, CosmicConfigEntry},
        cosmic_theme::{
            Container, Theme, ThemeBuilder,
            palette::{IntoColor, Oklch, Srgb, Srgba, color_difference::Wcag21RelativeContrast},
        },
    };
    use std::{fs, path::PathBuf};

    const BAR: &str = "com.system76.CosmicPanel.Panel/v1/background";

    /// COSMIC's settings, gone after the test
    struct Desktop(PathBuf);

    impl Desktop {
        fn new(name: &str) -> Self {
            let folder = format!("kosmic-colors-{}-{name}", std::process::id());
            let desktop = Self(std::env::temp_dir().join(folder));
            fs::create_dir_all(desktop.cosmic()).unwrap();
            desktop
        }

        fn cosmic(&self) -> PathBuf {
            self.0.join("cosmic")
        }

        fn write(&self, name: &str, text: &str) {
            let file = self.cosmic().join(name);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, text).unwrap();
        }

        fn look(&self, color: [f32; 3], light: bool) -> Look {
            look(color, light, Path::new("/a \"b\".jpg"), &self.cosmic()).unwrap()
        }

        /// The theme that is seen after this look was applied
        fn theme(&self, look: &Look, light: bool) -> Theme {
            look.apply(&self.cosmic()).unwrap();
            let name = if light { "Light" } else { "Dark" };
            let name = format!("com.system76.CosmicTheme.{name}");
            // What is missing is not a color.
            Theme::get_entry(&self.config(&name)).unwrap_or_else(|(_, theme)| theme)
        }

        fn config(&self, name: &str) -> Config {
            Config::with_custom_path(name, Theme::VERSION, self.0.clone()).unwrap()
        }
    }

    impl Drop for Desktop {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn picture(color: [u8; 3]) -> RgbImage {
        RgbImage::from_pixel(200, 100, image::Rgb(color))
    }

    fn oklch(color: Srgb) -> Oklch {
        color.into_color()
    }

    #[test]
    fn the_accent_has_the_color_of_the_picture() {
        let desktop = Desktop::new("accent");
        let accent = |picture: &RgbImage, light| {
            let look = desktop.look(main_color(picture), light);
            oklch(desktop.theme(&look, light).accent.base.color)
        };
        for light in [false, true] {
            let red = accent(&picture([200, 20, 20]), light);
            assert!((red.hue.into_degrees() - 27.0).abs() < 8.0, "{red:?}");
            assert!(red.chroma > 0.1, "{red:?}");
            let blue = accent(&picture([20, 40, 200]), light);
            assert!((blue.hue.into_degrees() + 95.0).abs() < 8.0, "{blue:?}");
            assert!(blue.chroma > 0.08, "{blue:?}");
            let white = accent(&picture([255, 255, 255]), light);
            assert!(white.chroma < 0.005, "{white:?}");
        }
    }

    #[test]
    fn a_small_strong_color_wins_over_a_big_gray_one() {
        let mut picture = picture([60, 60, 62]);
        for (x, _, pixel) in picture.enumerate_pixels_mut() {
            if x < 50 {
                *pixel = image::Rgb([220, 40, 150]);
            }
        }
        let color = oklch(main_color(&picture).into());
        let pink = oklch(Srgb::new(220_u8, 40, 150).into_format());
        assert!((color.hue.into_degrees() - pink.hue.into_degrees()).abs() < 3.0);
        assert!(color.chroma > pink.chroma * 0.9);
    }

    #[test]
    fn text_can_always_be_read() {
        let desktop = Desktop::new("text");
        for color in [
            [0, 0, 0],
            [255, 255, 255],
            [128, 128, 128],
            [255, 0, 0],
            [255, 255, 0],
            [0, 255, 0],
            [0, 0, 255],
        ] {
            for light in [false, true] {
                let look = desktop.look(main_color(&picture(color)), light);
                let theme = desktop.theme(&look, light);
                for (what, text, below) in [
                    (
                        "window",
                        theme.background(false).on,
                        theme.background(false).base,
                    ),
                    ("list", theme.primary(false).on, theme.primary(false).base),
                    (
                        "sidebar",
                        theme.secondary(false).on,
                        theme.secondary(false).base,
                    ),
                    (
                        "card",
                        theme.background(false).component.on,
                        theme.background(false).component.base,
                    ),
                    ("on accent", theme.background(false).base, theme.accent.base),
                    ("button", theme.accent_button.on, theme.accent_button.base),
                    (
                        "link",
                        theme.accent_text_color(),
                        theme.background(false).base,
                    ),
                    (
                        "link on a card",
                        theme.accent_text_color(),
                        theme.background(false).component.base,
                    ),
                    (
                        "link in a list",
                        theme.accent_text_color(),
                        theme.primary(false).component.base,
                    ),
                ] {
                    let contrast = text.color.relative_contrast(below.color);
                    assert!(
                        contrast >= 4.5,
                        "{what} {color:?} light {light}: {contrast}"
                    );
                }
                assert_eq!(oklch(theme.background(false).base.color).l > 0.5, light);
            }
        }
    }

    #[test]
    fn only_a_bar_with_a_color_of_its_own_changes() {
        let desktop = Desktop::new("bar");
        desktop.write(BAR, "ThemeDefault");
        assert_eq!(desktop.look([1.0, 0.0, 0.0], false).files.get(BAR), None);

        desktop.write(BAR, "Color((0.0392, 0.0549, 0.102))");
        let look = desktop.look([1.0, 0.0, 0.0], false);
        let window = desktop.theme(&look, false).background(false).base;
        let text = look.files[BAR].as_deref().unwrap();
        let numbers = text
            .strip_prefix("Color((")
            .unwrap()
            .strip_suffix("))")
            .unwrap();
        let bar: Vec<f32> = (numbers.split(", "))
            .map(|number| number.parse().unwrap())
            .collect();
        for (bar, window) in bar.iter().zip([window.red, window.green, window.blue]) {
            assert!((bar - window).abs() < 0.005, "{text} {window}");
        }
    }

    #[test]
    fn only_lines_with_a_color_of_their_own_change() {
        let desktop = Desktop::new("lines");
        let config = desktop.config("com.system76.CosmicTheme.Dark");
        let line = |name: &str| config.get::<Container>(name).unwrap().divider;
        let near = |one: Srgba, other: Srgb| {
            let far = |one: f32, other: f32| (one - other).abs() > 0.005;
            !(far(one.red, other.red) || far(one.green, other.green) || far(one.blue, other.blue))
        };

        // As COSMIC makes them, twice, because the second look starts from the first
        for color in [[0.2, 0.4, 1.0], [1.0, 0.0, 0.0]] {
            let theme = desktop.theme(&desktop.look(color, false), false);
            assert!(!near(line("background"), theme.window_hint.unwrap()));
        }

        let mut by_hand = config.get::<Container>("background").unwrap();
        by_hand.divider = Srgba::new(0.3, 0.65, 1.0, 1.0);
        config.set("background", by_hand).unwrap();
        for color in [[1.0, 0.0, 0.0], [0.2, 0.4, 1.0]] {
            let theme = desktop.theme(&desktop.look(color, false), false);
            assert!(near(line("background"), theme.window_hint.unwrap()));
            assert!(!near(line("primary"), theme.window_hint.unwrap()));
        }
    }

    #[test]
    fn both_modes_get_the_colors_and_nothing_is_written() {
        let desktop = Desktop::new("modes");
        let look = desktop.look([1.0, 0.0, 0.0], true);
        assert_eq!(fs::read_dir(desktop.cosmic()).unwrap().count(), 0);
        let mode = "com.system76.CosmicTheme.Mode/v1/is_dark";
        assert_eq!(look.files[mode].as_deref(), Some("false"));
        for light in [false, true] {
            let theme = desktop.theme(&look, light);
            assert_eq!(oklch(theme.background(false).base.color).l > 0.5, light);
            assert!(oklch(theme.accent.base.color).chroma > 0.1);
            let name = if light { "Light" } else { "Dark" };
            let wallpaper = format!("com.system76.CosmicBackground.{name}/v1/all");
            let wallpaper = look.files[&wallpaper].as_deref().unwrap();
            assert!(
                wallpaper.contains(r#"source: Path("/a \"b\".jpg")"#),
                "{wallpaper}"
            );
        }
        let config = desktop.config("com.system76.CosmicTheme.Dark.Builder");
        let (Ok(builder) | Err((_, builder))) = ThemeBuilder::get_entry(&config);
        assert!(oklch(builder.accent.unwrap()).chroma > 0.1);
    }
}
