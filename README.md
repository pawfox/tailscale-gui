# Tailscale GUI

A fast, native Tailscale client for KDE Plasma, written in Rust.

It talks to `tailscaled` directly over its local API, the same way the
`tailscale` command does, and covers most of what you'd use the CLI for:
devices, exit nodes, subnet routes, DNS, SSH, several accounts, and
**Taildrop** file sharing with a **Dolphin "Send with Taildrop" menu**.

<p align="center">
  <img src="docs/screenshots/devices.png" width="720" alt="Devices page">
</p>

<table>
  <tr>
    <td><img src="docs/screenshots/exit-node.png" alt="Exit node page"></td>
    <td><img src="docs/screenshots/accounts.png" alt="Accounts page"></td>
  </tr>
  <tr>
    <td><img src="docs/screenshots/taildrop.png" alt="Taildrop page"></td>
    <td><img src="docs/screenshots/send.png" alt="Send with Taildrop window" width="360"></td>
  </tr>
</table>

<sub>Screenshots use a fictional tailnet served by <code>tools/mock-tailscaled.py</code>.</sub>

## Install (Kubuntu / Ubuntu / Debian)

One command. It asks before installing Tailscale or changing permissions:

```bash
curl -fsSL https://raw.githubusercontent.com/pawfox/tailscale-gui/main/install.sh | bash
```

Or install the package yourself from the
[latest release](https://github.com/pawfox/tailscale-gui/releases/latest):

```bash
sudo apt install ./tailscale-gui_*_amd64.deb
sudo tailscale set --operator=$USER   # let your user manage Tailscale without sudo
tailscale-gui-tray &                  # or log out and back in
```

The installer:

1. installs Tailscale from `pkgs.tailscale.com` if it's missing,
2. installs the `.deb` with apt (pulling in its Qt 6 dependencies),
3. enables the `tailscaled` service,
4. makes your user Tailscale's *operator* (`tailscale set --operator=$USER`), so
   connecting, switching accounts and sending files don't need a password,
5. starts the tray icon, which opens the window once so you can log in.

If you skip step 4, the app works read-only and shows a **Grant access…**
button that does the same thing through a Plasma password prompt (`pkexec`).

## Features

**Tray icon** (a separate 5 MB daemon using under 10 MB of RAM, with no GUI toolkit loaded)
- Status icon for connected, disconnected, using an exit node, and needs attention.
  It follows the Plasma color scheme.
- Left-click opens the window, middle-click connects or disconnects.
- Menu with this device's and every peer's IPv4, IPv6 and MagicDNS name (click to copy),
  per-device *Send files…* and *Use as exit node*.
- Exit node picker: none, automatic (shows the current best choice), your own exit
  nodes, and Mullvad locations grouped by country. *Allow local network access* toggle.
- Account switcher with *Add another account…*.
- Quick settings: Tailscale DNS, subnet routes, shields up, Tailscale SSH.
- Notifications for connect, disconnect, login needed, exit node changes and offline
  exit nodes, available Tailscale updates, and received files.

**Window**
- **Devices**: search by name, IP, OS, tag or owner. Details for each device: addresses,
  owner, tags, connection path (direct or DERP relay), traffic, subnet routes, location,
  key expiry. Ping it the way `tailscale ping` does, retrying until a direct path is
  found. Send files, or use it as an exit node.
- **Drag and drop**: select a device and drop files or folders from Dolphin onto it to
  send them right away, with progress and a Cancel button. The originals are always
  copied, never moved.
- **Exit node**: filterable list with the suggested node marked, automatic mode,
  LAN access, and *offer this device as an exit node*.
- **Taildrop**: send files and folders, choose where received files go, receive
  automatically or review them first, and see transfer history with *Open* and
  *Show in folder*.
- **Accounts**: every tailnet this device is logged into. Switch, remove, log out,
  re-authenticate, or add another account with a custom login server (Headscale)
  and an optional auth key.
- **Settings**: MagicDNS, accept routes, shields up, device name, advertised subnet
  routes, exit node, Tailscale SSH, web interface, auto-update, SNAT, stateful
  filtering, netfilter mode. App options: autostart, tray, notifications, Dolphin
  menu, disconnect on quit.
- **Tools**: `netcheck`, DNS status, and bug report (the ID is copied to the clipboard).
- Health warnings and update notices from `tailscaled` appear as banners.

**Taildrop and Dolphin**
- Drag files from Dolphin onto a device in the window, or use the **Send files…** button.
- Right-click any files or folders in Dolphin and choose **Send with Taildrop**, then
  pick a device directly. The submenu lists the devices that can receive files right
  now and is kept current by the tray. *Choose device…* opens a picker.
- Sending from Dolphin shows progress in Plasma's notification area, with a cancel
  button, like a normal copy job.
- Folders are sent as `.tar` archives. Received files never overwrite existing ones
  (`name (1).ext`), and unsafe names are sanitized.
- Scripting: `tailscale-gui send --to <device|IP|node-id> FILES…`

## Fixes for problems found in Trayscale

This is a new implementation, not a port. It was written with these known
Trayscale problems in mind:

| Problem | Here |
|---|---|
| Breaks on newer Tailscale versions: `watch-ipn-bus` returns 400 because of obsolete flags | Only sends current flags, and falls back to a minimal set when the daemon rejects them |
| The profile dropdown switches tailnets on its own while refreshing | The account selection only acts on a real user choice for a *different* profile. Refreshes never trigger a switch |
| Turning the exit node on or off erases advertised subnet routes (and the reverse) | Routes and exit-node advertisement are always written together |
| UI freezes while the daemon is slow | All daemon calls run off the UI thread, with timeouts. Updates are coalesced |
| Login browser doesn't open when the window is closed | The tray handles login too. Only the process that started the login opens the browser |
| Received files pile up until saved by hand | Automatic receiving into a folder you choose (or review first, if you prefer) |
| Hidden `funnel-ingress-node` shows up as a device | Filtered out |
| No exit-node toggle in the tray, no tray icon for exit-node mode, disconnects on quit | Exit node submenu, a separate icon, and quitting leaves Tailscale running (optional) |
| Can't send folders | Sent as tar archives, streamed without temp files |
| Icon spacing and colors on KDE | Native SVG status icons using Plasma's color scheme |

## Usage notes

- **Autostart**: the package installs `/etc/xdg/autostart/io.github.pawfox.TailscaleGui.Tray.desktop`.
  Turn it off in *Settings → Application*.
- **Config**: `~/.config/tailscale-gui/config.json`. **Transfer history**: `~/.local/share/tailscale-gui/history.json`.
- **Logs**: run with `TSG_LOG=debug tailscale-gui` (or `tailscale-gui-tray`).
- **Daemon socket**: `/var/run/tailscale/tailscaled.sock`, or set `TS_SOCKET`.
- **Other desktops**: the tray uses StatusNotifierItem and works on any desktop that
  supports it. The Dolphin menu and job progress are KDE-specific, and everything
  else falls back to standard freedesktop APIs.

## Building from source

Needs Rust 1.88+, a C++ compiler and Qt 6 development files:

```bash
sudo apt install build-essential pkg-config qt6-base-dev qt6-base-dev-tools libfontconfig-dev dpkg-dev
cargo build --release
packaging/build-deb.sh          # → dist/tailscale-gui_<version>_<arch>.deb
```

To work on the UI without a real tailnet:

```bash
python3 tools/mock-tailscaled.py /tmp/mock.sock &
TS_SOCKET=/tmp/mock.sock cargo run -p tailscale-gui
```

### Layout

| Crate | What it is |
|---|---|
| `crates/localapi` (`ts-localapi`) | Async client for tailscaled's LocalAPI (hyper over the unix socket), with typed models and the IPN bus watcher |
| `crates/desktop` (`tsg-desktop`) | Shared desktop integration: state watcher, Taildrop send and receive, notifications, KDE job progress, clipboard, file portal, Dolphin service menu, autostart |
| `crates/tray` | `tailscale-gui-tray`, the StatusNotifierItem tray daemon (ksni + zbus) |
| `crates/gui` | `tailscale-gui`, the window ([Slint](https://slint.dev) with the Qt backend, so it uses your Breeze style) and the `send` command |

## Uninstall

```bash
sudo apt remove tailscale-gui
```

Tailscale itself is left alone. To remove your settings too:
`rm -r ~/.config/tailscale-gui ~/.local/share/tailscale-gui ~/.local/share/kio/servicemenus/tailscale-gui-taildrop.desktop`.

## License

MIT. This is an unofficial client and isn't affiliated with or endorsed by
Tailscale Inc. "Tailscale" is a trademark of Tailscale Inc.
