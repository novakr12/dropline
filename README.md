# Dropline

Fast, local-first cross-device file drop, clipboard sync, and link/note pusher over LAN and Tailscale.

## Features

- **Zero-cloud mutual TLS** (1.3, or 1.2 with Android 9 and older) with pinned self-signed device certificates and 6-digit SAS pairing codes
- **Dual-path discovery**: automatic mDNS (`_dropline._tcp.local.`) on LAN plus `tailscale status --json` peer probing with automatic LAN-first, Tailscale-fallback routing
- **Works over other VPNs** such as WireGuard and ZeroTier: pair once using the device's VPN address and Dropline remembers it
- **Chunked file streaming** with SHA-256 verification, path-traversal protection, and atomic `.part` commits
- **Photo backup** from Android: press **Back up now** on the phone to copy new camera photos and videos, plus any other photo folders you choose there, to `Photos/<phone name>/<year-month>/` in the download folder, or to a separate photo folder chosen in Settings
- **Progress notifications** while sending, receiving and backing up photos (on Windows the progress is in the tray icon tooltip)
- **Clipboard sync** for text and PNG images (`wl-paste`/`wl-copy` on Wayland, `arboard` fallback) with loop prevention
- **Push URLs & notes** to paired devices (`http://` and `https://` validated)
- **System tray**: closing the window keeps Dropline receiving in the background; quit from the tray menu (GNOME needs the AppIndicator extension, otherwise closing the window quits)
- **GUI + CLI + headless daemon** sharing a single binary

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
