<p align="center">
  <img src="assets/dropline.svg" width="96" alt="Dropline logo">
</p>

<h1 align="center">Dropline</h1>

Fast, local-first cross-device file drop, clipboard sync, and link/note pusher over LAN and Tailscale.

![Dropline showing three devices and a running photo backup](screenshots/devices.png)

## Features

- **Zero-cloud mutual TLS** (1.3, or 1.2 with Android 9 and older) with pinned self-signed device certificates and 6-digit SAS pairing codes
- **Dual-path discovery**: automatic mDNS (`_dropline._tcp.local.`) on LAN plus `tailscale status --json` peer probing (on port 42420 and this device's own port) with automatic LAN-first, Tailscale-fallback routing
- **Works over other VPNs** such as WireGuard and ZeroTier: pair once using the device's VPN address and Dropline remembers it
- **Chunked file streaming** with SHA-256 verification, path-traversal protection, atomic `.part` commits, and per-transfer **Save to…** folder selection (with recent folders) when auto-accept is off
- **Photo backup** from Android: press **Back up now** on the phone to copy new camera photos and videos, plus any other photo folders you choose there, to `Photos/<phone name>/<year-month>/` in the download folder, or to a separate photo folder chosen in Settings
- **Two progress bars** when several files or photos are on the way: one for the whole job and one for the current file
- **Progress notifications** while sending, receiving and backing up photos (on Windows the progress is in the tray icon tooltip)
- **Clipboard sync** for text and PNG images (`wl-paste`/`wl-copy` on Wayland, `arboard` fallback) with loop prevention, plus expandable full clipboard text and one-click Copy in Activity
- **Push URLs & notes** to paired devices (`http://` and `https://` validated)
- **System tray**: closing the window keeps Dropline receiving in the background; quit from the tray menu (GNOME needs the AppIndicator extension, otherwise closing the window quits)
- **Update notice on Windows**: asks GitHub at most once a day when you open the window, and you can turn it off in settings. On Linux your package manager does this
- **GUI + CLI + headless daemon** sharing a single binary

## Install

- **Debian / Ubuntu / Mint / Pop!_OS (APT)**:
  ```bash
  curl -fsSL https://novakr12.github.io/packages/pubkey.gpg | sudo gpg --dearmor -o /usr/share/keyrings/novakr12.gpg
  echo "deb [signed-by=/usr/share/keyrings/novakr12.gpg] https://novakr12.github.io/packages/apt stable main" | sudo tee /etc/apt/sources.list.d/novakr12.list
  sudo apt update && sudo apt install dropline
  ```
- **Arch / CachyOS / EndeavourOS / Manjaro (pacman)**:
  ```bash
  curl -fsSL https://novakr12.github.io/packages/pubkey.gpg | sudo pacman-key --add -
  sudo pacman-key --lsign-key "$(curl -fsSL https://novakr12.github.io/packages/pubkey.gpg | gpg --show-keys --with-colons | awk -F: '$1 == "fpr" { print $10; exit }')"
  printf '\n[novakr12]\nServer = https://novakr12.github.io/packages/arch/$arch\n' | sudo tee -a /etc/pacman.conf
  sudo pacman -Syu dropline
  ```
- **NixOS / Nix (Flake)**: `nix run github:novakr12/dropline` (or add `github:novakr12/dropline` as a flake input)
- **Fedora (COPR)**: `sudo dnf copr enable novakr12/dropline && sudo dnf install dropline` (see [`packaging/README.md`](packaging/README.md))
- **Direct downloads**: `.deb`, Linux `.tar.gz`, and Windows installer/portable `.zip` on [Releases](https://github.com/novakr12/dropline/releases)

## Usage

```bash
dropline                        # Launch desktop GUI
dropline --daemon               # Start in the tray, or headless without a desktop
dropline qr                     # Show pairing URI and terminal QR code
dropline peers                  # List paired and discovered peers
dropline pair <uri|host[:port]> # Pair with a device
dropline send <files...> [--to <peer>]
dropline clip [text] [--to <peer>]
dropline open <url> [--to <peer>]
dropline note <text> [--to <peer>]
```

## License

AGPL-3.0-or-later
