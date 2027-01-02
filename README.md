# KosmicEngine

A free and open source wallpaper engine for the [COSMIC](https://system76.com/cosmic) desktop. Videos, gifs, pictures and
scenes take turns behind your windows. It only changes the wallpaper: your theme, colors and bar stay as they are.

![The window of KosmicEngine in front of a blue forest with waterfalls and a big moon, with four wallpapers and their options](pictures/window.jpg)

- **Add** videos (mp4, webm, mkv, mov, avi), gifs and pictures.
- **From Steam:** if you have Wallpaper Engine, its videos and scenes are only a click away, see below. Scenes are drawn
  live, move with your music and your mouse, and keep the options their makers gave them.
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
- **AI improve, if you want:** one click, and an AI on your own PC gives a video as many pictures a second as your screen can
  show, and a loop if it has none, see below.
- **Light on your PC.** The graphics card does the work, and while something is fullscreen, like a game or a film, the
  wallpaper pauses and leaves the graphics card's memory to it. It can also pause for maximized windows and on battery,
  show fewer pictures a second, or draw in a lower resolution. A picture without effects costs nothing.
- **It goes on behind the lock screen.** For the login screen, see below.
- **There right after you log in,** with its look: until the video plays, you see the picture it starts with.
- **Your own wallpaper comes back** when you switch it off or remove it.

> [!NOTE]
> This is an early version. It only works in COSMIC, and so far it has been tested on one PC (Pop!_OS 24.04 with Nvidia
> graphics). It brings no wallpapers of its own, videos and scenes play without sound, and all screens show the same
> wallpaper.

If you have [Kosmic](https://github.com/Kogson/Kosmic), KosmicEngine is a page in its window and not an app of its own.

## Install or update

On Pop!_OS 24.04:

```sh
sudo apt install curl gstreamer1.0-gl gstreamer1.0-plugins-good gstreamer1.0-plugins-bad gstreamer1.0-libav
curl -LO https://github.com/Kogson/KosmicEngine/releases/latest/download/kosmicengine.tar.xz
tar xf kosmicengine.tar.xz
kosmicengine/install.sh
```

Everything goes into your home folder. Then open KosmicEngine from the launcher, add wallpapers and switch it on. The files
you add are copied, so you can delete or move the originals.

COSMIC on other systems, like Fedora or Arch, has not been tried. It needs GStreamer 1.24 or newer with the plugins gl,
good, bad and libav, and for scenes also `bubblewrap` and `curl`.

### Wallpapers from Steam

If you have [Wallpaper Engine](https://store.steampowered.com/app/431960) in Steam, there is "From Steam" next to the "+".
It shows the videos and scenes you subscribed to in the Workshop. "Add" one, and it has everything your own files have: its
own look, shuffle and the login screen.

![The page "From Steam" with eight scenes and videos, and a button to add each of them](pictures/steam.jpg)

KosmicEngine needs no account for this. It only reads the folder that Steam downloads them to and changes nothing in there.
On the same drive an added one takes no extra space, and it stays when you unsubscribe in Steam. Web wallpapers can't be
shown, the page tells you how many of those you have.

**Scenes** are no videos, your graphics card draws them live:

![Four desktops, each with another scene: waterfalls at night, mountains under the milky way, an ocean with a planet, and a cat in green water](pictures/scenes.jpg)

- They show as many pictures a second as your screen, or as the "Frame limit" allows.
- The options of their makers, like the color of a clock or how much it rains, have a page of their own. You see every change
  at once.
- Some move with the music your PC plays, and some with the mouse. KosmicEngine listens only while such a scene is shown, and
  keeps nothing.
- They need a player. "Get it" on the page downloads the one of
  [waywallen](https://github.com/waywallen/open-wallpaper-engine), always the same version and checked by its checksum: 55
  MB, of which 40 MB stay. They also need Wallpaper Engine itself in Steam, because they share its files.
- Everyone can upload a scene, so each one is locked in. It sees the graphics card, the libraries and fonts of your system,
  its own two files and those that all scenes share, but not your files, the internet, your microphone or your windows.

Not there yet: clicking on something in a scene, its own sound, putting your own pictures into it, and showing the song that
is playing. Some makers use things that this player doesn't know, so now and then a detail is missing. A scene that does not
start at all is not added, and the page tells you why.

KosmicEngine has nothing to do with the makers of Steam and Wallpaper Engine. The wallpapers belong to those who made them.

### Login screen

With "Play on the login screen", COSMIC's login screen has the wallpaper too, with its look: the one from when you logged
out. The login box waits until it plays, but never longer than 5 seconds. COSMIC's own login screen stays as it is, the
wallpaper only plays behind it.

This asks for your password, because the login screen belongs to the system. After an update, switch it off and on again.
Do that too if you switched it on before you had the scene player: until then, scenes are a photo there.
Without the window, `sudo /usr/local/lib/kosmicengine/login-screen.sh --remove` undoes it.

### AI improve

An AI can make a copy of a video that is as smooth as your screen can show and has no jump where it starts again. One button
does all of it, and only what the video needs:

- **It looks for the real pictures.** Many videos claim to have 60 a second and show most of them two or three times, which
  stutters. Only those that are really different count, that is the "24" in "24 → 180 frames a second". The AI draws new ones
  between them, each at its own moment, so everything moves evenly.
- **It creates a loop** if the video has none. It tries dozens of ways from the end to the start, sometimes without the first or
  last moment of the video: some drawn by the AI, some as a soft fade in which both sides go on moving. It keeps the one that
  you see least.
- **It checks the result.** The finished copy is read once more, and the page tells you what was found in it, like
  "24 → 180 frames a second · Loop created".

Nothing leaves your PC. It happens once, so playing the copy needs no AI, and a switch brings the original back at any time.
The AI is not included, because it needs a graphics card with Vulkan and some patience: about 6 minutes for a video of 8
seconds on a 1440p screen with 180 Hz, and half an hour for a minute, with an RTX 4070 SUPER and 8 processor cores. You can
close the window meanwhile, and it rests while something is fullscreen. It needs 3 GB of free space.

The AI is [RIFE](https://github.com/TNTwise/rife-ncnn-vulkan). Its download has 825 MB, but only 21 MB of that stay:

```sh
curl -LO https://github.com/TNTwise/rife-ncnn-vulkan/releases/download/20250112/ubuntu.zip
unzip ubuntu.zip ubuntu/LICENSE ubuntu/rife-ncnn-vulkan 'ubuntu/rife-v4.18/*'
mv ubuntu ~/.local/share/kosmicengine/rife
rm ubuntu.zip
```

Open KosmicEngine again, and every video has an "Improve" button. When the copy is ready, a message tells you. To remove the
AI, delete that `rife` folder. The copies you made stay.

## Remove

```sh
~/.local/share/kosmicengine/remove.sh
```

The wallpapers you added stay in `~/.local/share/kosmicengine/wallpapers`, and your settings in
`~/.config/cosmic/io.github.kogson.KosmicEngine`.

## Build it yourself

1. Install these packages, besides the ones from above, then [Rust](https://rustup.rs):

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
| `scene-player.sh` | gets the player that draws scenes. It is a program of its own that runs locked in, and no part of KosmicEngine |
| `install.sh`, `remove.sh`, `test-install.sh` | the installer, the way back, and the test for both with pretend build tools |
| `pack.sh` | makes the ready-made download |

Tests: `cargo test --workspace` and `./test-install.sh`. The page in Kosmic can be older or newer than the service, so the
settings have to stay readable in both directions.

## The wallpapers in the pictures

They are from the Steam Workshop, belong to the people who made them, and are not part of KosmicEngine. Thank you!

| Wallpaper | By |
|---|---|
| [Waterfalls in Night Blues remix](https://steamcommunity.com/sharedfiles/filedetails/?id=3352532752) | Nemico, art by Wertus |
| [Starry sky at midnight](https://steamcommunity.com/sharedfiles/filedetails/?id=3036895455) | 上杉绘梨衣 |
| [The Ocean View](https://steamcommunity.com/sharedfiles/filedetails/?id=3154018878) | Mr.Arvore |
| [Lonely Cat](https://steamcommunity.com/sharedfiles/filedetails/?id=3299228616) | Glory SPx |
| [The Blue Hour](https://steamcommunity.com/sharedfiles/filedetails/?id=3005334833) | Blloopy |
| [Circular Star](https://steamcommunity.com/sharedfiles/filedetails/?id=3158063102) | NorthWay |
| [Ocean And Full Moon Ambience](https://steamcommunity.com/sharedfiles/filedetails/?id=2956215523) | VISUALDON and illustake |
| [Relax Ambience](https://steamcommunity.com/sharedfiles/filedetails/?id=3208739106) | Fine |

If one of them is yours and you don't want it here, [tell me](https://github.com/Kogson/KosmicEngine/issues) and it is gone.

## License

[GPL-3.0-only](LICENSE). KosmicEngine is not affiliated with System76. Scenes are drawn by the player of
[waywallen](https://github.com/waywallen) (GPL-2.0), which is downloaded from there and only if you want it.
