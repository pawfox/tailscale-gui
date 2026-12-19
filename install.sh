#!/usr/bin/env bash
# Tailscale GUI installer for Kubuntu / Ubuntu / Debian.
#
#   curl -fsSL https://raw.githubusercontent.com/pawfox/tailscale-gui/main/install.sh | bash
#   ./install.sh                     # from a source checkout (uses dist/*.deb if present)
#   ./install.sh path/to/tailscale-gui_X_amd64.deb
#   ./install.sh -y                  # answer yes to every question
#
# What it does, asking first where it matters:
#   1. installs Tailscale itself from pkgs.tailscale.com if it is missing
#   2. installs the tailscale-gui .deb with apt (pulling in its dependencies)
#   3. makes sure the tailscaled service is enabled and running
#   4. makes you Tailscale's "operator", so the GUI can change settings
#      without sudo (the same as `sudo tailscale set --operator=$USER`)
#   5. starts the tray icon, which opens the window for first-time login
set -euo pipefail

REPO="pawfox/tailscale-gui"
ASSUME_YES=0
DEB=""

for arg in "$@"; do
    case "$arg" in
        -y|--yes) ASSUME_YES=1 ;;
        -h|--help) sed -n '2,16p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
        *.deb) DEB="$arg" ;;
        *) echo "Unknown argument: $arg" >&2; exit 2 ;;
    esac
done

bold() { printf '\033[1m%s\033[0m\n' "$*"; }
info() { printf '  %s\n' "$*"; }
die()  { printf '\033[31mError:\033[0m %s\n' "$*" >&2; exit 1; }

ask() { # ask "Question" default(Y|N)
    local q="$1" def="${2:-Y}" reply
    if [[ $ASSUME_YES == 1 ]]; then return 0; fi
    local hint="[Y/n]"; [[ $def == N ]] && hint="[y/N]"
    if [[ -r /dev/tty ]]; then
        read -r -p "$q $hint " reply < /dev/tty || reply=""
    else
        reply=""
    fi
    reply="${reply:-$def}"
    [[ $reply =~ ^[Yy] ]]
}

command -v apt-get >/dev/null || die "this installer needs an apt-based system (Kubuntu, Ubuntu, Debian)."

if [[ $EUID -eq 0 ]]; then
    SUDO=""
    TARGET_USER="${SUDO_USER:-}"
else
    command -v sudo >/dev/null || die "sudo is required."
    SUDO="sudo"
    TARGET_USER="$USER"
fi

ARCH="$(dpkg --print-architecture)"
WORK="$(mktemp -d)"
chmod 755 "$WORK"
trap 'rm -rf "$WORK"' EXIT

bold "Tailscale GUI installer"

# 1. Tailscale itself.
if ! command -v tailscale >/dev/null 2>&1; then
    echo
    bold "Tailscale is not installed."
    if ask "Install it now from Tailscale's official repository (pkgs.tailscale.com)?" Y; then
        curl -fsSL https://tailscale.com/install.sh -o "$WORK/tailscale-install.sh"
        $SUDO sh "$WORK/tailscale-install.sh"
    else
        info "Skipping. Tailscale GUI needs tailscaled to do anything useful."
    fi
fi

# 2. Find or download the package.
if [[ -z $DEB ]]; then
    SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]:-$0}")" 2>/dev/null && pwd || true)"
    if [[ -n $SCRIPT_DIR ]]; then
        DEB="$(ls -t "$SCRIPT_DIR"/dist/tailscale-gui_*_"$ARCH".deb 2>/dev/null | head -n1 || true)"
    fi
fi
if [[ -z $DEB ]]; then
    echo
    bold "Downloading the latest release for $ARCH…"
    URL="$(curl -fsSL "https://api.github.com/repos/$REPO/releases/latest" \
        | grep -o "\"browser_download_url\": *\"[^\"]*_${ARCH}\.deb\"" \
        | head -n1 | sed 's/.*"\(https[^"]*\)"/\1/')"
    [[ -n $URL ]] || die "no .deb for $ARCH in the latest release. Build one with packaging/build-deb.sh."
    DEB="$WORK/$(basename "$URL")"
    curl -fL --progress-bar "$URL" -o "$DEB"
fi
[[ -f $DEB ]] || die "package not found: $DEB"
DEB="$(cd "$(dirname "$DEB")" && pwd)/$(basename "$DEB")"
cp "$DEB" "$WORK/" && DEB="$WORK/$(basename "$DEB")" && chmod 644 "$DEB"

echo
bold "Installing $(basename "$DEB")…"
$SUDO apt-get install -y "$DEB"

# 3. The tailscaled service.
if command -v systemctl >/dev/null && systemctl list-unit-files tailscaled.service >/dev/null 2>&1; then
    if ! systemctl is-active --quiet tailscaled.service || ! systemctl is-enabled --quiet tailscaled.service; then
        echo
        bold "Enabling the tailscaled service…"
        $SUDO systemctl enable --now tailscaled.service
    fi
fi

# 4. Operator access.
if command -v tailscale >/dev/null && [[ -n $TARGET_USER && $TARGET_USER != root ]]; then
    echo
    bold "Permission to manage Tailscale"
    info "Without this, the app can show your tailnet but can't connect, switch"
    info "accounts, pick exit nodes or send files without asking for a password."
    if ask "Let '$TARGET_USER' manage Tailscale without sudo?" Y; then
        if $SUDO tailscale set --operator="$TARGET_USER"; then
            info "Done."
        else
            info "Could not set the operator now (is tailscaled running?)."
            info "The app will offer a \"Grant access\" button instead."
        fi
    fi
fi

# 5. Start the tray in the current graphical session.
echo
if [[ $EUID -ne 0 && -n ${WAYLAND_DISPLAY:-}${DISPLAY:-} ]]; then
    # The tray is single-instance: a second copy just exits.
    setsid -f tailscale-gui-tray >/dev/null 2>&1 < /dev/null || true
    bold "All set!"
    info "The Tailscale icon is in your system tray, and it starts automatically when you log in."
else
    bold "All set!"
    info "Log in to your desktop session and open \"Tailscale GUI\" from the application menu."
fi
info "In Dolphin, right-click files and choose \"Send with Taildrop\"."
