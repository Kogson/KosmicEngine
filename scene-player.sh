#!/bin/sh
# Gets the program that draws scenes from Steam: the player of waywallen (GPL-2.0), from https://github.com/waywallen
# KosmicEngine runs it locked in, and nothing of it is part of KosmicEngine. One line says what went wrong.
set -eu
to=${XDG_DATA_HOME:-$HOME/.local/share}/kosmicengine/scenes
new=$to.new
fail() {
	echo "$1" >&2
	exit 1
}

# `part`: these bytes of a big archive are the packed player. Nothing else of it is needed.
processor=$(uname -m)
case $processor in
x86_64)
	part=9898-6725896
	player=cf93c0421e20426ba4134fc0dacea6b7cbd71a74d6a3691f06457d3def2d1f52
	libraries=576984f081dec9b990110c6f577ab4a6b0e2835ed4058cc7cd25f474f8c37338
	;;
aarch64)
	part=3214-6230648
	player=a6c9e7f8791aee4294c626a851013876cb670cebd51a2ae3ac1b0c4163f644b8
	libraries=491029128b28c9ca39174d2c15959846a82e3edbce15238c23cc935987eca7bd
	;;
*) fail "There is no scene player for this kind of processor." ;;
esac
command -v curl >/dev/null || fail "Install curl, it gets the scene player."
command -v bwrap >/dev/null || fail "Install bubblewrap, it locks scenes in."

get() { # FILE ADDRESS, and more for curl
	file=$new/$1 from=https://github.com/waywallen/$2
	shift 2
	why=$(curl "$@" -fsSL --connect-timeout 20 --speed-time 30 -o "$file" "$from" 2>&1) ||
		fail "The download didn't work: $(echo "$why" | sed 's/^curl: ([0-9]*) //')"
}
is() { echo "$1  $2" | sha256sum -c --status; }

# Who closes the window meanwhile and asks again waits for the first one.
mkdir -p "${to%/*}"
exec 9<"${to%/*}"
flock 9
if is "$player" "$to/owe-scene" 2>/dev/null; then exit; fi
rm -rf "$new"
trap 'rm -rf "$new"' EXIT
trap 'exit 1' HUP INT TERM
mkdir -p "$new/scenes/lib" "$new/out"
get packed "open-wallpaper-engine/releases/download/v0.4.3/open-wallpaper-engine-0.4.3-linux-$processor.zip" -r "$part"
get waywallen "waywallen/releases/download/v0.7.2/waywallen-0.7.2-$processor.AppImage"
# It only lacks the first and last bytes of a .gz. That it ends too early doesn't matter, the checksum knows better.
{ printf '\037\213\010\0\0\0\0\0\0\0' && cat "$new/packed"; } | gzip -dc >"$new/scenes/owe-scene" 2>/dev/null || true
is "$player" "$new/scenes/owe-scene" && is "$libraries" "$new/waywallen" || fail "The download is not the right one."

# This one unpacks itself, so it has to run. In there it sees nothing else.
chmod 755 "$new/waywallen" "$new/scenes/owe-scene"
why=$(bwrap --unshare-all --die-with-parent --new-session --clearenv --proc /proc --dev /dev \
	--ro-bind "$new/waywallen" /waywallen --bind "$new/out" /out --chdir /out \
	/waywallen --appimage-extract 'usr/lib/*' 2>&1 >/dev/null) ||
	fail "The lock for scenes does not work here: $(echo "$why" | tail -n 1 | sed 's/^bwrap: //')"
# The player needs these. It finds the others on every system with a desktop.
for name in avcodec.so.61 avformat.so.61 avutil.so.59 brotlicommon.so.1 brotlidec.so.1 brotlienc.so.1 bz2.so.1.0 dav1d.so.7 \
	hwy.so.1 iconv.so.2 jxl.so.0.13 jxl_cms.so.0.13 jxl_threads.so.0.13 lz4.so.1 stdc++.so.6 swresample.so.5 swscale.so.8 \
	va-drm.so.2 va.so.2 waywallen-bridge.so; do
	mv "$new/out/squashfs-root/usr/lib/lib$name" "$new/scenes/lib"
done
rm -rf "$to"
mv "$new/scenes" "$to"
