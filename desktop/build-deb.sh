#!/bin/sh
set -eu
cd "$(dirname "$0")/.."
root=$PWD
out=$root/runs/desktop
mkdir -p "$out"
stage=$(mktemp -d "$out/package.XXXXXX")
trap 'rm -rf "$stage"' EXIT
app=$stage/usr/lib/chua-desktop
mkdir -p "$app/web" "$stage/DEBIAN" "$stage/usr/share/applications"

CARGO_PROFILE_RELEASE_STRIP=symbols cargo build --locked --release --bin chua --target-dir target
(cd web && npm ci --ignore-scripts --no-bin-links --no-audit && npm run build)
install -m 755 target/release/chua "$app/chua"
patchelf --remove-rpath "$app/chua"
install -m 755 desktop/chua_desktop.py "$app/"
install -m 644 desktop/viewer.py "$app/"
cp -r web/dist/. "$app/web/"
install -m 644 desktop/chua.desktop "$stage/usr/share/applications/"

version=$(sed -n '/^version = /{s/^version = "\([^"]*\)"/\1/p;q;}' Cargo.toml)
arch=$(dpkg --print-architecture)
cat > "$stage/DEBIAN/control" <<EOF
Package: chua-desktop
Version: $version
Architecture: $arch
Maintainer: Chua maintainers <maintainers@localhost>
Depends: python3 (>= 3.11), python3-gi, gir1.2-gtk-3.0, gir1.2-webkit2-4.1, ca-certificates, libc6 (>= 2.28), libgcc-s1, libstdc++6
Section: science
Priority: optional
Installed-Size: $(du -sk "$stage/usr" | cut -f1)
Description: Acquire and explore local climate and hydrology collections
 Desktop interface to Chua's native provider API and NetCDF collection explorer.
EOF
chmod 755 "$stage" "$stage/DEBIAN"
find "$stage/usr" -type d -exec chmod 755 {} +
find "$app/web" -type f -exec chmod 644 {} +
dpkg-deb --root-owner-group -Zxz -z6 --build "$stage" "$stage.deb"
mv "$stage.deb" "$out/chua-desktop_${version}_${arch}.deb"
