#!/bin/sh
# Installs or updates KosmicEngine for the current user. Wallpapers and settings stay.
set -eu
cd "$(dirname "$(realpath "$0")")"
data=${XDG_DATA_HOME:-$HOME/.local/share}
units=${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user
app=$data/kosmicengine
kosmic=$data/kosmic
id=io.github.kogson.KosmicEngine
# The download for people without Rust has all programs in here.
[ ! -d ready ] || export BUILT="$PWD/ready"

# Other systems can have dpkg too, but it knows nothing there, not even itself.
if dpkg-query -W dpkg >/dev/null 2>&1; then
	missing=
	for package in gstreamer1.0-gl gstreamer1.0-plugins-good gstreamer1.0-plugins-bad gstreamer1.0-libav; do
		case $(dpkg-query -W -f '${db:Status-Status}' "$package" 2>/dev/null) in
		installed*) ;;
		*) missing="$missing $package" ;;
		esac
	done
	[ -z "$missing" ] || {
		echo "KosmicEngine needs some packages first:" >&2
		echo "  sudo apt install$missing" >&2
		exit 1
	}
else
	echo "To play videos, KosmicEngine needs GStreamer 1.24 or newer with these plugins: gl, good, bad and libav."
fi
[ "${1:-}" != --check ] || exit 0 # Kosmic asks before it changes anything

# Kosmic has the same page in its own window, so there is only one app. KOSMIC: its installer is running this.
if [ -n "${KOSMIC:-}" ] || [ -x "$kosmic/kosmic" ]; then own_window=false; else own_window=true; fi

if [ -z "${BUILT:-}" ]; then
	command -v cargo >/dev/null || {
		echo "This is the source code, which has to be built with Rust from https://rustup.rs" >&2
		echo "There is also a ready-made download, see https://github.com/Kogson/KosmicEngine" >&2
		exit 1
	}
	# On its own, because the window needs less of it.
	cargo build --release --locked -p kosmicengine
	if $own_window; then cargo build --release --locked -p kosmicengine-settings; fi
fi
built=${BUILT:-${CARGO_TARGET_DIR:-target}/release}

mkdir -p "$app" "$units"
install -m755 "$built/kosmicengine" remove.sh login-screen.sh scene-player.sh "$app"
if $own_window; then
	mkdir -p "$data/applications"
	install -m755 "$built/kosmicengine-settings" "$app"
	sed "s|@DIR@|$app|" "$id.desktop" >"$data/applications/$id.desktop"
	install -Dm644 -t "$data/icons/hicolor/scalable/apps" "$id.svg"
else
	rm -f "$app/kosmicengine-settings" "$data/applications/$id.desktop" "$data/icons/hicolor/scalable/apps/$id.svg"
	[ -n "${KOSMIC:-}" ] || grep -qx kosmicengine "$kosmic/parts" || echo kosmicengine >>"$kosmic/parts"
fi
sed "s|@DIR@|$app|" kosmicengine.service >"$units/kosmicengine.service"
cp kosmicengine.path "$units/kosmicengine.path"
systemctl --user daemon-reload
systemctl --user enable kosmicengine
systemctl --user restart kosmicengine
systemctl --user enable --now kosmicengine.path

[ -z "${KOSMIC:-}" ] || exit 0
echo
echo "Installed. Open $(if $own_window; then echo KosmicEngine; else echo Kosmic; fi) from the launcher to add wallpapers."
echo "To remove it: $app/remove.sh"
[ ! -d /usr/local/lib/kosmicengine ] || echo "To update the login screen too, switch it off and on again."
