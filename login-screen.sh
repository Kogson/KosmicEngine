#!/bin/sh
# Shows the wallpaper behind COSMIC's login screen too. The switch in the window runs this with pkexec.
# By hand: sudo ./login-screen.sh, and to undo it: sudo ./login-screen.sh --remove
set -eu
lib=/usr/local/lib/kosmicengine
start=/usr/local/bin/cosmic-greeter-start
left=/var/lib/kosmicengine

user=${SUDO_USER:-${PKEXEC_UID:+$(id -nu "$PKEXEC_UID")}}
[ "$(id -u)" = 0 ] && [ -n "$user" ] || {
	echo "This changes the login screen, so it needs sudo: sudo $0 $*" >&2
	exit 1
}
if [ "${1:-}" = --remove ]; then
	rm -f "$start" # First, because it needs the rest.
	rm -rf "$lib" "$left"
	echo "The login screen is as it was before."
	exit
fi
grep -q '^exec cosmic-comp cosmic-greeter' /usr/bin/cosmic-greeter-start 2>/dev/null || {
	echo "COSMIC's login screen starts in another way here, so nothing was changed." >&2
	exit 1
}
home=$(getent passwd "$user" | cut -d: -f6)

# The programs belong to root: nobody else may decide what runs where passwords are typed.
install -d "$lib" "${start%/*}"
install -m755 "${BUILT:-$home/.local/share/kosmicengine}/kosmicengine" "$lib"
# What draws scenes, if it is there. Without it they are a photo.
rm -rf "$lib/scenes"
[ ! -d "$home/.local/share/kosmicengine/scenes" ] || cp -rL "$home/.local/share/kosmicengine/scenes" "$lib"
[ "$0" -ef "$lib/login-screen.sh" ] || install -m755 "$0" "$lib/login-screen.sh"
# One clear pixel
echo iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAAC0lEQVR42mNgAAIAAAUAAen63NgAAAAASUVORK5CYII= | base64 -d >"$lib/clear.png"
cat >"$lib/login" <<'END'
#!/bin/sh
# Runs as the user of the login screen: COSMIC's own login screen, with the wallpaper behind it.
left=/var/lib/kosmicengine
own=$XDG_RUNTIME_DIR/kosmicengine
ours() { env XDG_CONFIG_HOME="$own" XDG_DATA_HOME="$own" XDG_STATE_HOME="$own" MALLOC_ARENA_MAX=2 "$@"; }
if [ -d $left/cosmic ] && rm -rf "$own" && mkdir -p "$own/kosmicengine" && cp -r $left/cosmic "$own"; then
	ln -s /usr/local/lib/kosmicengine/scenes "$own/kosmicengine"
	# The picture, like on the desktop: a photo is nothing else, and everything that plays comes over it.
	ours cosmic-bg &
	# With a TRIGGER_UNIT it waits for that one. The files that scenes share are in $left like in a home folder.
	ours TRIGGER_UNIT=login XDG_CACHE_HOME="$HOME/.cache" HOME=$left \
		/usr/local/lib/kosmicengine/kosmicengine >"$own/says" 2>&1 &
	# The login box comes when the wallpaper is there, and after 5 seconds in any case.
	tries=50
	until grep -qE 'is there after|is skipped|only shows' "$own/says" || [ $tries = 0 ]; do
		tries=$((tries - 1))
		sleep .1
	done
	grep -E 'is there after|is skipped|only shows|rror' "$own/says" | systemd-cat -t kosmicengine
fi
exec cosmic-greeter
END
chmod 755 "$lib/login"
# Only that user and the login screen can look in here.
install -d -m750 "$left"
chown "$user:cosmic-greeter" "$left"

# Last, because from now on it counts. It is found before COSMIC's own one, and without it everything is as before.
cat >"$start.new" <<'END'
#!/bin/sh
# From KosmicEngine: COSMIC's own start of the login screen, with the wallpaper behind it. To undo it:
# sudo /usr/local/lib/kosmicengine/login-screen.sh --remove
login=/usr/local/lib/kosmicengine/login
[ -x $login ] || exec /usr/bin/cosmic-greeter-start
exec sh -c "$(sed "s|^exec cosmic-comp cosmic-greeter|exec cosmic-comp $login|" /usr/bin/cosmic-greeter-start)"
END
chmod 755 "$start.new"
mv "$start.new" "$start"
echo "Done. You see it after logging out or restarting. To undo it: sudo $lib/login-screen.sh --remove"
