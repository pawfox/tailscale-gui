#!/usr/bin/env bash
# Build a .deb for Kubuntu / Debian from this source tree.
#
#   packaging/build-deb.sh            # builds dist/tailscale-gui_<version>_<arch>.deb
#
# Needs: cargo, a C++ compiler, Qt 6 development files (qt6-base-dev),
# dpkg-dev (dpkg-shlibdeps) and fakeroot-free dpkg-deb (--root-owner-group).
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

VERSION="$(sed -n '/^\[workspace.package\]/,/^\[/{s/^version *= *"\(.*\)"/\1/p}' Cargo.toml)"
ARCH="$(dpkg --print-architecture)"
PKG="tailscale-gui"
MAINTAINER="pawfox <pawfox@users.noreply.github.com>"
: "${QMAKE:=$(command -v qmake6 || command -v qmake || true)}"
export QMAKE

if [[ "${SKIP_BUILD:-0}" != 1 ]]; then
    cargo build --release --locked -p tailscale-gui -p tailscale-gui-tray
fi

STAGE="$ROOT/target/deb/${PKG}_${VERSION}_${ARCH}"
rm -rf "${STAGE:?}"
mkdir -p "$STAGE/DEBIAN" "$ROOT/dist"

install -Dm755 target/release/tailscale-gui        "$STAGE/usr/bin/tailscale-gui"
install -Dm755 target/release/tailscale-gui-tray   "$STAGE/usr/bin/tailscale-gui-tray"
install -Dm644 data/io.github.pawfox.TailscaleGui.desktop \
    "$STAGE/usr/share/applications/io.github.pawfox.TailscaleGui.desktop"
install -Dm644 data/io.github.pawfox.TailscaleGui.metainfo.xml \
    "$STAGE/usr/share/metainfo/io.github.pawfox.TailscaleGui.metainfo.xml"
install -Dm644 data/io.github.pawfox.TailscaleGui.Tray.desktop \
    "$STAGE/etc/xdg/autostart/io.github.pawfox.TailscaleGui.Tray.desktop"
install -Dm644 data/tailscale-gui-taildrop.desktop \
    "$STAGE/usr/share/kio/servicemenus/tailscale-gui-taildrop.desktop"
while IFS= read -r -d '' f; do
    install -Dm644 "$f" "$STAGE/usr/share/icons/${f#data/icons/}"
done < <(find data/icons -type f -name '*.svg' -print0)
install -Dm644 packaging/copyright "$STAGE/usr/share/doc/$PKG/copyright"
install -Dm644 README.md "$STAGE/usr/share/doc/$PKG/README.md"
gzip -9nc packaging/changelog > "$STAGE/usr/share/doc/$PKG/changelog.gz"
for man in tailscale-gui tailscale-gui-tray; do
    mkdir -p "$STAGE/usr/share/man/man1"
    gzip -9nc "packaging/$man.1" > "$STAGE/usr/share/man/man1/$man.1.gz"
done
chmod 644 "$STAGE/usr/share/doc/$PKG/changelog.gz" "$STAGE"/usr/share/man/man1/*.gz
strip --strip-unneeded "$STAGE/usr/bin/"* 2>/dev/null || true

# Shared library dependencies (dpkg-shlibdeps insists on a debian/control).
SHLIBS_DIR="$(mktemp -d)"
trap 'rm -rf "$SHLIBS_DIR"' EXIT
mkdir -p "$SHLIBS_DIR/debian"
printf 'Source: %s\n\nPackage: %s\nArchitecture: any\n' "$PKG" "$PKG" > "$SHLIBS_DIR/debian/control"
DEPENDS="$(cd "$SHLIBS_DIR" && dpkg-shlibdeps -O "$STAGE/usr/bin/tailscale-gui" "$STAGE/usr/bin/tailscale-gui-tray" \
    | sed -n 's/^shlibs:Depends=//p')"
# Qt's libraries were renamed for the 64-bit time_t transition (libqt6gui6 ->
# libqt6gui6t64 in Ubuntu 24.04) and some were renamed back later without a
# Provides. Accept either name so one package installs on all of them.
qt_alternatives() {
    local dep out=() base ver parts
    IFS=',' read -ra parts <<< "$1"
    for dep in "${parts[@]}"; do
        dep="${dep# }"
        if [[ $dep =~ ^libqt6([a-z]+)6(t64)?( \(.*\))?$ ]]; then
            base="libqt6${BASH_REMATCH[1]}6"
            ver="${BASH_REMATCH[3]}"
            dep="${base}${ver} | ${base}t64${ver}"
        fi
        out+=("$dep")
    done
    local IFS=$'\n'
    printf '%s' "${out[*]}" | paste -sd, | sed 's/,/, /g'
}
DEPENDS="$(qt_alternatives "$DEPENDS")"
# Qt picks its platform plugin and style at run time; make sure Plasma's are there.
DEPENDS="$DEPENDS, qt6-qpa-plugins, dbus-user-session | dbus-x11"

INSTALLED_SIZE="$(du -sk --exclude=DEBIAN "$STAGE" | cut -f1)"
cat > "$STAGE/DEBIAN/control" <<CONTROL
Package: $PKG
Version: $VERSION
Architecture: $ARCH
Maintainer: $MAINTAINER
Installed-Size: $INSTALLED_SIZE
Depends: $DEPENDS
Recommends: tailscale, pkexec | policykit-1, xdg-desktop-portal-kde | xdg-desktop-portal, kde-style-breeze
Suggests: dolphin
Section: net
Priority: optional
Homepage: https://github.com/pawfox/tailscale-gui
Description: native Tailscale client for KDE Plasma
 A fast tray icon and window for Tailscale, written in Rust. It talks to
 tailscaled directly and covers what you normally do with the tailscale CLI:
 connect, devices and their addresses, ping, exit nodes (automatic and
 Mullvad), subnet routes, DNS, SSH and other preferences.
 .
 It also adds account switching between tailnets (including Headscale),
 Taildrop file sharing with automatic receiving, a "Send with Taildrop"
 submenu in Dolphin listing your devices, and transfer progress in Plasma's
 notification area.
CONTROL

echo "/etc/xdg/autostart/io.github.pawfox.TailscaleGui.Tray.desktop" > "$STAGE/DEBIAN/conffiles"

cat > "$STAGE/DEBIAN/postinst" <<'POSTINST'
#!/bin/sh
set -e
if [ "$1" = "configure" ]; then
    command -v gtk-update-icon-cache >/dev/null 2>&1 && gtk-update-icon-cache -qtf /usr/share/icons/hicolor || true
    command -v update-desktop-database >/dev/null 2>&1 && update-desktop-database -q /usr/share/applications || true
fi
exit 0
POSTINST
cat > "$STAGE/DEBIAN/postrm" <<'POSTRM'
#!/bin/sh
set -e
if [ "$1" = "remove" ] || [ "$1" = "purge" ]; then
    command -v gtk-update-icon-cache >/dev/null 2>&1 && gtk-update-icon-cache -qtf /usr/share/icons/hicolor || true
    command -v update-desktop-database >/dev/null 2>&1 && update-desktop-database -q /usr/share/applications || true
fi
exit 0
POSTRM
chmod 755 "$STAGE/DEBIAN/postinst" "$STAGE/DEBIAN/postrm"

find "$STAGE" -type d -exec chmod 755 {} +
(cd "$STAGE" && find . -path ./DEBIAN -prune -o -type f -printf '%P\0' | sort -z | xargs -0 md5sum) > "$STAGE/DEBIAN/md5sums"

OUT="$ROOT/dist/${PKG}_${VERSION}_${ARCH}.deb"
dpkg-deb --root-owner-group -Zxz --build "$STAGE" "$OUT" >/dev/null
echo "$OUT"
