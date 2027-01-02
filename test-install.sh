#!/bin/bash
# Runs install.sh and remove.sh with pretend build tools in an empty home folder, with and without Kosmic.
set -eu
repo=$(dirname "$(realpath "$0")")
work=$(mktemp -d); trap 'rm -rf "$work"' EXIT
mkdir "$work/tools"
tool() { printf '#!/bin/bash\n%s\n' "$2" >"$work/tools/$1"; chmod +x "$work/tools/$1"; }
# The pretend service writes down what it is asked for.
tool cargo 'echo "cargo $*" >>"$HOME/log"; mkdir -p "$CARGO_TARGET_DIR/release"; cd "$CARGO_TARGET_DIR/release"; printf "#!/bin/sh\necho \"service \$*\" >>\"\$HOME/log\"\n" | tee kosmicengine >kosmicengine-settings; chmod +x *'
tool systemctl 'echo "systemctl $*" >>"$HOME/log"'
packages() { tool dpkg-query "case \"\$*\" in *${1:-nothing}*) exit 1;; *) printf installedinstalled;; esac"; } # packages [MISSING]
packages
unset XDG_DATA_HOME XDG_CONFIG_HOME KOSMIC BUILT
export PATH="$work/tools:$PATH"

new_home() { export HOME; HOME=$(mktemp -d -p "$work"); export CARGO_TARGET_DIR=$HOME/target; share=$HOME/.local/share; app=$share/kosmicengine; units=$HOME/.config/systemd/user; }
run() { "$@" >"$HOME/out" 2>&1 || { cat "$HOME/out"; echo "FAILED: $*"; exit 1; }; }
install() { run "$repo/install.sh" "$@"; }
remove() { run "$app/remove.sh"; }
left() { (cd "$HOME" && find .local .config -type f -o -type l | sort | tr '\n' ' '); }
entries() { (cd "$share/applications" 2>/dev/null && ls | sed 's/\.desktop$//; s/.*\.//' | LC_ALL=C sort | tr '\n' ' ') || true; }
kosmic() { mkdir -p "$share/kosmic"; printf '%s\n' "$@" >"$share/kosmic/parts"; tool_in_kosmic remove.sh; } # kosmic PARTS, without a window
tool_in_kosmic() { printf '#!/bin/sh\necho "kosmic %s $*" >>"$HOME/log"\n' "$1" >"$share/kosmic/$1"; chmod +x "$share/kosmic/$1"; }
parts() { tr '\n' ' ' <"$share/kosmic/parts"; }
is() { [ "$2" = "$3" ] || { echo "$1: got \"$2\", wanted \"$3\""; exit 1; }; }

new_home; install
is "its own app" "$(entries)$(ls "$app" | tr '\n' ' ')" "KosmicEngine kosmicengine kosmicengine-settings login-screen.sh remove.sh scene-player.sh "
is "with an icon" "$(cd "$share/icons/hicolor/scalable/apps" && ls)" "io.github.kogson.KosmicEngine.svg"
is "the entry starts it" "$(sed -n 's/^Exec=//p' "$share/applications/io.github.kogson.KosmicEngine.desktop")" "$app/kosmicengine-settings"
is "the service starts too" "$(sed -n 's/^ExecStart=//p' "$units/kosmicengine.service")" "$app/kosmicengine"
is "as soon as the desktop is there" "$(grep -c '^systemctl --user enable --now kosmicengine.path$' "$HOME/log")$(grep -c '^PathChanged=%t/wayland-1' "$units/kosmicengine.path")" "11"
systemd-analyze --user verify "$units/kosmicengine.path" 2>&1 | grep kosmicengine.path && { echo "systemd does not like the path"; exit 1; }
is "now and after every login" "$(grep -c '^systemctl --user \(enable\|restart\) kosmicengine$' "$HOME/log")" "2"
for desktop in COSMIC pop:GNOME; do
	XDG_CURRENT_DESKTOP=$desktop systemd-analyze --user condition "$(grep '^Condition' "$units/kosmicengine.service")" >/dev/null 2>&1 && echo "$desktop"
done >"$work/out" || true
is "only in COSMIC" "$(cat "$work/out")" "COSMIC"
is "the desktop stays as it is" "$(ls "$HOME/.config")$(ls "$share" | tr '\n' ' ')" "systemdapplications icons kosmicengine "

# An update keeps everything that is not a program.
minutes=$HOME/.config/cosmic/io.github.kogson.KosmicEngine/v1/minutes; video=$app/wallpapers/1/wallpaper.mp4
mkdir -p "$(dirname "$minutes")" "$(dirname "$video")"; echo 15 >"$minutes"; echo film >"$video"
install
is "an update keeps the wallpapers and the timer" "$(cat "$video" "$minutes" | tr '\n' ' ')" "film 15 "
remove
is "nothing starts it again" "$(grep -A1 'disable --now kosmicengine.path' "$HOME/log" | tail -1)" "systemctl --user disable --now kosmicengine"
is "stopped first, then the old wallpaper" "$(grep -A1 'disable --now kosmicengine' "$HOME/log" | tail -1)" "service --restore"
is "only the wallpapers and settings stay" "$(left)" ".config/cosmic/io.github.kogson.KosmicEngine/v1/minutes .local/share/kosmicengine/wallpapers/1/wallpaper.mp4 "
is "and it says where" "$(grep -c "$app/wallpapers" "$HOME/out")" "1"
new_home; install; remove
is "nothing left without wallpapers" "$(left)$(ls "$share/kosmicengine" 2>/dev/null)" ""

new_home; install; mkdir "$app/wallpapers"; touch "$app/wallpapers/before.ron" # the wallpaper from before
printf '#!/bin/sh\nexit 1\n' >"$app/kosmicengine"
if "$app/remove.sh" >"$HOME/out" 2>&1; then echo "removed without the old wallpaper"; exit 1; fi
is "and it says so" "$(grep -c 'nothing was removed' "$HOME/out")" "1"
is "a wallpaper that can't be brought back removes nothing" "$(entries)$(ls "$app" "$units" | grep -c kosmicengine)" "KosmicEngine 5"
rm "$app/kosmicengine" "$app/wallpapers/before.ron"; remove
is "removing goes on where it stopped" "$(left)" ""
new_home; install; printf '#!/bin/sh\nexit 127\n' >"$app/kosmicengine"; remove
is "without a wallpaper to lose, one that never ran can go" "$(left)" ""

new_home; packages gstreamer1.0-libav
if "$repo/install.sh" >"$work/out" 2>&1; then echo "missing video packages accepted"; exit 1; fi
is "missing video packages change nothing" "$(ls -A "$HOME")$(grep -c 'sudo apt install gstreamer1.0-libav$' "$work/out")" "1"
if "$repo/install.sh" --check >/dev/null 2>&1; then echo "the check misses packages"; exit 1; fi
packages; install --check
is "the check changes nothing" "$(ls -A "$HOME")" "out"
# Fedora and Arch have COSMIC too, but other packages.
mkdir "$work/few"; ln -s /usr/bin/* "$work/few"; rm "$work/few/dpkg-query"; mv "$work/tools/dpkg-query" "$work"
PATH="$work/tools:$work/few" install; mv "$work/dpkg-query" "$work/tools"
is "without dpkg it says what it needs" "$(entries)$(grep -c libav "$HOME/out")$(grep -c apt "$HOME/out")" "KosmicEngine 10"
new_home; tool dpkg-query 'exit 1'; install; packages # there for other reasons, and knows nothing
is "the same with an empty dpkg" "$(entries)$(grep -c libav "$HOME/out")$(grep -c apt "$HOME/out")" "KosmicEngine 10"

# What draws scenes comes later, and only for who wants it.
player() { (cd / && timeout 20 "$app/scene-player.sh") >"$HOME/out" 2>&1 && echo fine || cat "$HOME/out"; }
drawer() { (cd "$app" && ls -d scenes* 2>/dev/null; cat scenes/owe-scene 2>/dev/null; ls scenes/lib 2>/dev/null | wc -l) | tr '\n' ' '; }
internet() { tool curl "echo \"\$*\" >>\"\$HOME/log\"; while [ \"\$1\" != -o ]; do shift; done; $1"; } # internet WHAT HAPPENS, \$2 is the file
internet 'printf "$HOME" | gzip -n | tail -c +11 | head -c -8 >"$2"' # like a part of a .zip
tool sha256sum 'read -r sum file; [ ${#sum} = 64 ] && [ -s "$file" ] && [ ! -e "$HOME/wrong" ] && ! grep -qx old "$file"'
tool bwrap 'while [ "$1" != --bind ]; do shift; done; mkdir -p "$2/squashfs-root/usr/lib"; cd "$2/squashfs-root/usr/lib"; touch libunneeded.so.1; for name in $(grep -o "[a-z0-9_+-]*\.so[.0-9]*" '"$repo"'/scene-player.sh); do touch "lib$name"; done'
new_home; install
is "nobody gets the player unasked" "$(grep -c curl "$HOME/log")$(drawer)" "00 "
is "the player comes" "$(player)$(drawer)" "finescenes ${HOME}20 "
is "and can be started" "$(stat -c %a "$app/scenes/owe-scene")" "$(stat -c %a "$app/kosmicengine")"
is "from its makers, as little as possible" "$(grep -c '^-.*https://github.com/waywallen/' "$HOME/log")$(grep -c -- '-r [0-9]*-[0-9]* .*open-wallpaper-engine-0.4.3-linux-x86_64.zip' "$HOME/log")" "21"
echo old >"$app/scenes/owe-scene"; touch "$HOME/wrong"
is "a wrong one changes nothing" "$(player)$(drawer)" "The download is not the right one.scenes old 20 "
rm "$HOME/wrong"; internet 'echo "curl: (6) Could not resolve host: github.com" >&2; exit 6'
is "no internet" "$(player)$(drawer)" "The download didn't work: Could not resolve host: github.comscenes old 20 "
internet 'kill -TERM $PPID; sleep 1; echo something >"$2"'
is "interrupted" "$(player)$(drawer)" "scenes old 20 "
mkdir -p "$app/scenes.new/scenes/lib"; touch "$app/scenes.new/scenes/lib/half.so"; internet 'printf "$HOME" | gzip -n | tail -c +11 | head -c -8 >"$2"'
is "a newer one takes its place" "$(player)$(drawer)" "finescenes ${HOME}20 "
# Who closes the window meanwhile can ask again.
internet 'sleep .3; printf "$HOME" | gzip -n | tail -c +11 | head -c -8 >"$2"'; rm -r "$app/scenes" "$HOME/log"
"$app/scene-player.sh" 2>"$HOME/first" & sleep .1
is "asked twice, it comes once" "$(player)$(drawer)$(grep -c waywallen "$HOME/log")" "finescenes ${HOME}20 2"
wait "$!" || { echo "the first one: $(cat "$HOME/first")"; exit 1; }
echo old >"$app/scenes/owe-scene"; mv "$work/tools/bwrap" "$work"; tool bwrap 'echo "bwrap: No permissions to create new namespace" >&2; exit 1'
is "no lock" "$(player)$(drawer)" "The lock for scenes does not work here: No permissions to create new namespacescenes old 20 "
tool uname 'echo riscv64'
is "another processor" "$(player)$(drawer)" "There is no scene player for this kind of processor.scenes old 20 "
rm "$work/tools/uname" "$work/tools/curl" "$work/tools/sha256sum" "$work/tools/bwrap"
mkdir "$app/scenes.new"; remove
is "removing takes it along" "$(left)$(ls "$share/kosmicengine" 2>/dev/null)" ""

# With Kosmic it is a page there and not an app of its own.
new_home; KOSMIC=1 install
is "called by Kosmic" "$(entries)$(ls "$app" | tr '\n' ' ')$(ls "$share")" "kosmicengine login-screen.sh remove.sh scene-player.sh kosmicengine"
is "and builds no window" "$(grep '^cargo' "$HOME/log")" "cargo build --release --locked -p kosmicengine"
KOSMIC=1 remove
is "removed by Kosmic" "$(left)" ""

new_home; kosmic animations; tool_in_kosmic kosmic; install; install
is "it joins Kosmic, once" "$(parts)$(entries)" "animations kosmicengine "
is "and says where it is" "$(grep -c 'Open Kosmic ' "$HOME/out")" "1"
: >"$HOME/log"; remove
is "Kosmic takes it away" "$(cat "$HOME/log")" "kosmic remove.sh kosmicengine"

new_home; kosmic bar; install
is "without a window of Kosmic it has its own" "$(parts)$(entries)" "bar KosmicEngine "
tool_in_kosmic kosmic; install
is "which goes when Kosmic gets one" "$(parts)$(entries)$(ls "$app" "$share/icons/hicolor/scalable/apps" | grep -c 'settings\|svg')" "bar kosmicengine 0"

# The ready-made download needs no build tools.
new_home; mkdir "$HOME/out.d"; run "$repo/pack.sh" "$HOME/out.d"
tar x -C "$work" -f "$HOME/out.d/kosmicengine.tar.xz"
(cd "$HOME/out.d" && sha256sum --quiet -c kosmicengine.tar.xz.sha256)
tool cargo 'echo "cargo was used" >>"$HOME/log"; exit 1'
for with in "" 1; do
	new_home; (cd / && KOSMIC=$with "$work/kosmicengine/install.sh") >"$HOME/out" 2>&1 || { cat "$HOME/out"; exit 1; }
	is "download, Kosmic: $with" "$(entries)$(grep -c 'cargo was' "$HOME/log")" "$([ -n "$with" ] || echo 'KosmicEngine ')0"
done
echo ok
