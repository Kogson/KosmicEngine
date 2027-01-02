#!/bin/sh
# Removes KosmicEngine and brings the wallpaper from before back. The wallpapers and settings stay.
set -eu
data=${XDG_DATA_HOME:-$HOME/.local/share}
units=${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user
app=$data/kosmicengine
kosmic=$data/kosmic
id=io.github.kogson.KosmicEngine

# As a part of Kosmic, only Kosmic knows whether something else still needs its window. It runs this again with KOSMIC.
if [ -z "${KOSMIC:-}" ] && [ -x "$kosmic/remove.sh" ] && grep -qx kosmicengine "$kosmic/parts" 2>/dev/null; then
	exec "$kosmic/remove.sh" kosmicengine
fi

# Before everything else: if the wallpaper from before can't be brought back, nothing is removed.
systemctl --user stop kosmicengine-improve 2>/dev/null || true
systemctl --user stop kosmicengine-smooth 2>/dev/null || true # its name in older versions
systemctl --user disable --now kosmicengine.path 2>/dev/null || true # first, or it starts it again
systemctl --user disable --now kosmicengine 2>/dev/null || true
# If the program is gone, that worked already and something later failed.
if [ -e "$app/kosmicengine" ] && ! "$app/kosmicengine" --restore; then
	# Without this file it never changed anything, for example because it does not run on this system at all.
	if [ -e "$app/wallpapers/before.ron" ]; then
		echo "The wallpaper from before can't be brought back, so nothing was removed. KosmicEngine is only switched off." >&2
		exit 1
	fi
fi
rm -f "$app/kosmicengine" "$app/kosmicengine-settings" "$units/kosmicengine.service" "$units/kosmicengine.path" \
	"$data/applications/$id.desktop" "$data/icons/hicolor/scalable/apps/$id.svg"
systemctl --user daemon-reload
rm -rf "$app/rife" "$app/scenes" "$app/scenes.new"
rm -f "$app/remove.sh" "$app/login-screen.sh" "$app/scene-player.sh"
rmdir "$app/wallpapers" "$app" 2>/dev/null || true
echo "KosmicEngine is removed."
[ ! -d /usr/local/lib/kosmicengine ] || echo "For the login screen: sudo /usr/local/lib/kosmicengine/login-screen.sh --remove"
[ ! -d "$app/wallpapers" ] || echo "Your wallpapers are still in $app/wallpapers. Delete that folder if you don't need them."
