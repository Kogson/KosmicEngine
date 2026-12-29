# KosmicEngine

A free and open source wallpaper engine for the [COSMIC](https://system76.com/cosmic) desktop. Videos, gifs and pictures
take turns behind your windows. It only changes the wallpaper: your theme, colors and bar stay as they are.

![The window of KosmicEngine in front of a green and violet wallpaper, with four wallpapers and their options](pictures/window.png)

- **Add** videos (mp4, webm, mkv, mov, avi), gifs and pictures.
- **From Steam:** if you have Wallpaper Engine, its videos are only a click away, see below.
- **Change every** 1 minute to 4 hours, right away with "Next now", or click the one you want. Drag them into the order
  you like, or switch on "Shuffle": then they come in random order, and all of them before one comes again.
- **Enabled**: the switch below a wallpaper. Switched off, it stays in the list but is never shown. Click it to change its
  options anyway.
- **Sharp.** A 4K or 1080p video on a 1440p screen is scaled with Lanczos, like in a good photo editor.
- **No jump where a video starts again:** its end fades into its start. Videos that loop by themselves are recognized and
  stay as they are.
  A moment after you set it, the fade is saved in a copy of the video in the size of your screen, so only one video has to
  play. That needs a graphics card that can write H.265 (tried with NVIDIA), otherwise the fade is made while it plays.
- **Every wallpaper has its own look:** fit, zoom, position, speed, loop fade, mirror, brightness, contrast, gamma,
  saturation, hue, warmth, blur, sharpness, vignette, grain and hard pixels. You see it on your desktop while you drag.
- **Smoother, if you want:** an AI can draw more pictures a second into a video, see below.
- **A real loop, if you want:** the same AI can draw the pictures that are missing between the end of a video and its start.
  Nothing is there twice, like in a fade.
- **Light on your PC.** The graphics card does the work, and while something is fullscreen, like a game or a film, the
  wallpaper pauses and leaves the graphics card's memory to it. It can also pause for maximized windows and on battery,
  show fewer pictures a second, or draw in a lower resolution. A picture without effects costs nothing.
- **It goes on behind the lock screen.** For the login screen, see below.
- **There right after you log in,** with its look: until the video plays, you see the picture it starts with.
- **Your own wallpaper comes back** when you switch it off or remove it.

> [!NOTE]
> This is an early version. It only works in COSMIC, and so far it has been tested on one PC (Pop!_OS 24.04 with Nvidia
> graphics). It brings no wallpapers of its own, videos play without sound, and all screens show the same wallpaper.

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

### Wallpapers from Steam

If you have [Wallpaper Engine](https://store.steampowered.com/app/431960) in Steam, there is "From Steam" next to the "+".
It shows the videos you subscribed to in the Workshop. "Add" one, and it has everything your own files have: its own look,
shuffle, smoother copies and the login screen.

KosmicEngine needs no account for this. It only reads the folder that Steam downloads them to and changes nothing in there.
On the same drive an added one takes no extra space, and it stays when you unsubscribe in Steam. Scenes and web wallpapers
can't be shown yet, the page tells you how many of those you have.

KosmicEngine has nothing to do with the makers of Steam and Wallpaper Engine. The wallpapers belong to those who made them.

### Login screen

With "Play on the login screen", COSMIC's login screen has the wallpaper too, with its look: the one from when you logged
out. The login box waits until it plays, but never longer than 5 seconds. COSMIC's own login screen stays as it is, the
wallpaper only plays behind it.

This asks for your password, because the login screen belongs to the system. After an update, switch it off and on again.
Without the window, `sudo /usr/local/lib/kosmicengine/login-screen.sh --remove` undoes it.

### Smoother videos and real loops with an AI

An AI can draw the pictures between those of a video, as many as your screen can show. That happens once and makes a copy,
so playing it needs no AI, and you can go back to the original at any time. It is not included, because it needs a graphics
card with Vulkan and some patience: about 10 minutes for a video of 8 seconds on an RTX 4070 SUPER, longer on others.

The AI is [RIFE](https://github.com/TNTwise/rife-ncnn-vulkan). Its download has 825 MB, but only 21 MB of that stay:

```sh
curl -LO https://github.com/TNTwise/rife-ncnn-vulkan/releases/download/20250112/ubuntu.zip
unzip ubuntu.zip ubuntu/LICENSE ubuntu/rife-ncnn-vulkan 'ubuntu/rife-v4.18/*'
mv ubuntu ~/.local/share/kosmicengine/rife
rm ubuntu.zip
```

Open KosmicEngine again, and every video has a "Make smoother" button. When the copy is ready, a message tells you how many
frames a second it has now. Then there is a switch to go back to the original, and a trash can that deletes the copy.

"Create loop" below it makes a copy as well. It tries dozens of ways from the end to the start, sometimes without the first
or last moment of the video, and keeps the one that you see least. That takes 5 to 15 minutes for a short video on the same
card, and about half an hour for a minute of 4K. If you want both, make the video smoother first: a loop belongs to the
version it was made of.

To remove the AI, delete that `rife` folder. The copies you made stay.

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
| `engine` | the service that shows the wallpapers, and what it shares with the page |
| `settings` | the page, as a library that Kosmic uses too, and the window around it |
| `kosmicengine.service`, `kosmicengine.path` | start it, at login as soon as the desktop is there |
| `login-screen.sh` | the wallpaper behind the login screen |
| `install.sh`, `remove.sh`, `test-install.sh` | the installer, the way back, and the test for both with pretend build tools |
| `pack.sh` | makes the ready-made download |

Tests: `cargo test --workspace` and `./test-install.sh`. The page in Kosmic can be older or newer than the service, so the
settings have to stay readable in both directions.

## License

[GPL-3.0-only](LICENSE). KosmicEngine is not affiliated with System76.
