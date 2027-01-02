#!/bin/sh
# Builds everything and makes the download for people without Rust: pack.sh FOLDER puts kosmicengine.tar.xz there.
set -eu
to=$(realpath "$1")
cd "$(dirname "$(realpath "$0")")"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
pack=$work/kosmicengine
mkdir -p "$pack/ready"

# Programs remember the folders they were built in. Nobody has to know the ones of this PC.
export RUSTFLAGS="${RUSTFLAGS:-} --remap-path-prefix=$HOME=/build"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$PWD/target}/download"
cargo build --release --locked -p kosmicengine
cargo build --release --locked -p kosmicengine-settings
install -m755 -t "$pack/ready" "$CARGO_TARGET_DIR/release/kosmicengine" "$CARGO_TARGET_DIR/release/kosmicengine-settings"
if grep -laF "$HOME" "$pack"/ready/*; then
	echo "These programs still contain the path of your home folder." >&2
	exit 1
fi

cp LICENSE README.md install.sh remove.sh login-screen.sh scene-player.sh ./*.service ./*.path ./*.desktop ./*.svg "$pack"
echo "KosmicEngine: https://github.com/Kogson/KosmicEngine at commit $(git rev-parse HEAD)" >"$pack/SOURCE"
tar cJf "$to/kosmicengine.tar.xz" -C "$work" kosmicengine
(cd "$to" && sha256sum kosmicengine.tar.xz >kosmicengine.tar.xz.sha256 && ls -l kosmicengine.tar.xz)
