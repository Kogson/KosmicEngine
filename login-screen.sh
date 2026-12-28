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
[ "$0" -ef "$lib/login-screen.sh" ] || install -m755 "$0" "$lib/login-screen.sh"
# One clear pixel
echo iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAAC0lEQVR42mNgAAIAAAUAAen63NgAAAAASUVORK5CYII= | base64 -d >"$lib/clear.png"
cat >"$lib/login" <<'END'
#!/bin/sh
# Runs as the user of the login screen: COSMIC's own login screen, with the wallpaper behind it.
left=/var/lib/kosmicengine/cosmic
own=$XDG_RUNTIME_DIR/kosmicengine
ours() { XDG_CONFIG_HOME="$own" XDG_DATA_HOME="$own" XDG_STATE_HOME="$own" MALLOC_ARENA_MAX=2 "$@"; }
if [ -d $left ] && rm -rf "$own" && mkdir "$own" && cp -r $left "$own"; then
	ours /usr/local/lib/kosmicengine/kosmicengine >"$own/says" 2>&1 &
	# The login box comes when the video is there, and after 5 seconds in any case.
	tries=50
	until grep -q 'is there after' "$own/says"; do
		tries=$((tries - 1))
		if [ $tries = 0 ] || grep -q 'is skipped' "$own/says"; then
			ours cosmic-bg & # its picture instead
			break
		fi
		sleep .1
	done
	grep -E 'is there after|is skipped|rror' "$own/says" | systemd-cat -t kosmicengine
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
