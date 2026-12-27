# KosmicEngine

A free and open source wallpaper engine for the [COSMIC](https://system76.com/cosmic) desktop. Videos, gifs and pictures
take turns behind your windows, and each one brings a theme in its colors: windows, bar, buttons and outlines change with
the wallpaper.

- **Add** videos (mp4, webm, mkv, mov, avi), gifs and pictures. The theme is made from the colors of the wallpaper. You can
  pick another main color, or light instead of dark.
- **Change every** 1 minute to 4 hours, or right away with "Next now".
- **Light on your PC.** The graphics card does the work, and while something is fullscreen, like a game or a film, the
  wallpaper pauses.
- **Your own look comes back** when you switch it off or remove it.

> [!NOTE]
> This is an early version. It only works in COSMIC, and so far it has been tested on one PC (Pop!_OS 24.04 with Nvidia
> graphics). It brings no wallpapers of its own.

If you have [Kosmic](https://github.com/Kogson/Kosmic), KosmicEngine is a page in its window and not an app of its own.

## Install or update

On Pop!_OS 24.04:

```sh
sudo apt install gstreamer1.0-gl gstreamer1.0-plugins-good gstreamer1.0-plugins-bad gstreamer1.0-libav
curl -LO https://github.com/Kogson/KosmicEngine/releases/latest/download/kosmicengine.tar.xz
tar xf kosmicengine.tar.xz
kosmicengine/install.sh
```

Everything goes into your home folder. Then open KosmicEngine from the launcher, add wallpapers and switch it on. The files
you add are copied, so you can delete or move the originals.

COSMIC on other systems, like Fedora or Arch, has not been tried. It needs GStreamer 1.24 or newer with the plugins gl,
good, bad and libav.

## Remove

```sh
~/.local/share/kosmicengine/remove.sh
```

The wallpapers you added stay in `~/.local/share/kosmicengine/wallpapers`, and your settings in
`~/.config/cosmic/io.github.kogson.KosmicEngine`.

## Build it yourself

1. Install [Rust](https://rustup.rs) and these packages, besides the ones from above:

   ```sh
   sudo apt install git build-essential pkg-config libxkbcommon-dev libwayland-dev libgstreamer1.0-dev libgstreamer-plugins-base1.0-dev
   ```

2. Get the source and install it. The first build takes a while.

   ```sh
   git clone https://github.com/Kogson/KosmicEngine
   KosmicEngine/install.sh
   ```

## For developers

| Where | What |
|---|---|
| `engine` | the service that shows the wallpapers and changes the colors of the desktop, and what it shares with the page |
| `settings` | the page and the themes it makes, as a library that Kosmic uses too, and the window around it |
| `install.sh`, `remove.sh`, `test-install.sh` | the installer, the way back, and the test for both with pretend build tools |
| `pack.sh` | makes the ready-made download |

Tests: `cargo test --workspace` and `./test-install.sh`. The page in Kosmic can be older or newer than the service, so the
settings have to stay readable in both directions.

## License

[GPL-3.0-only](LICENSE). KosmicEngine is not affiliated with System76.
