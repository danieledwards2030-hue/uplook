#!/usr/bin/env bash
# Packs an already built Uplook (cargo build --release) as a .deb.
# Usage: packaging/linux/build-deb.sh <version> <output folder>
set -euo pipefail

version="${1:?version, such as 0.1.0}"
out="${2:?output folder}"
if [[ ! "$version" =~ ^[0-9]+(\.[0-9]+)*$ ]]; then
  echo "The version must be numbers and dots, such as 0.1.0" >&2
  exit 1
fi

out="$(realpath -m "$out")"
cd "$(dirname "$0")/../.."
arch="$(dpkg --print-architecture)"
# Dated by commit, so that a newer build installs over an older one.
stamp="$(TZ=UTC git log -1 --format=%cd --date=format-local:%Y%m%d%H%M)"
full="$version+git$stamp.$(git rev-parse --short=7 HEAD)"

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
root="$work/uplook"

install -Dm755 -t "$root/usr/lib/uplook" target/release/uplook target/release/uplook-signin
strip --strip-unneeded "$root"/usr/lib/uplook/*
mkdir -p "$root/usr/bin"
ln -s ../lib/uplook/uplook "$root/usr/bin/uplook"
install -Dm644 packaging/linux/uplook.desktop "$root/usr/share/applications/uplook.desktop"
install -Dm644 LICENSE "$root/usr/share/doc/uplook/copyright"
install -Dm644 assets/icon.svg "$root/usr/share/icons/hicolor/scalable/apps/uplook.svg"
for size in 48 128 256 512; do
  folder="$root/usr/share/icons/hicolor/${size}x$size/apps"
  mkdir -p "$folder"
  rsvg-convert -w "$size" -h "$size" assets/icon.svg -o "$folder/uplook.png"
done

# The libraries the programs link to, then those the window loads while running.
mkdir "$work/debian"
printf 'Source: uplook\n\nPackage: uplook\nArchitecture: any\n' > "$work/debian/control"
linked="$(cd "$work" && dpkg-shlibdeps -O uplook/usr/lib/uplook/uplook uplook/usr/lib/uplook/uplook-signin)"
linked="${linked#shlibs:Depends=}"
loaded="ca-certificates, libegl1, libgl1, libxkbcommon0, libxkbcommon-x11-0, libwayland-client0, libwayland-egl1, libx11-6, libx11-xcb1, libxcursor1, libxi6"

mkdir "$root/DEBIAN"
cat > "$root/DEBIAN/control" <<END
Package: uplook
Version: $full
Architecture: $arch
Maintainer: Uplook <noreply@localhost>
Installed-Size: $(du -sk "$root/usr" | cut -f1)
Depends: $linked, $loaded
Recommends: libnotify-bin
Section: net
Priority: optional
Description: Unofficial monitor for your Starlink dish
 Shows live status, history, devices and settings for your own Starlink
 equipment. Not affiliated with SpaceX or Starlink.
END

chmod -R u=rwX,go=rX "$root"
mkdir -p "$out"
dpkg-deb --root-owner-group --build "$root" "$out/uplook_${version}_$arch.deb"
