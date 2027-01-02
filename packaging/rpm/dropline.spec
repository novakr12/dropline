%global debug_package %{nil}
%global _lto_cflags %{nil}

Name:           dropline
Version:        0.1.25
Release:        1%{?dist}
Summary:        Local-first LAN and Tailscale file drop and clipboard sync

License:        AGPL-3.0-or-later
URL:            https://github.com/novakr12/dropline
Source0:        %{name}-%{version}.tar.gz
Source1:        %{name}-%{version}-vendor.tar.zst

ExclusiveArch:  x86_64 aarch64

BuildRequires:  cargo
BuildRequires:  rust
BuildRequires:  gcc
BuildRequires:  desktop-file-utils
BuildRequires:  systemd-rpm-macros
BuildRequires:  zstd

Requires:       hicolor-icon-theme
Requires:       libX11
Requires:       libX11-xcb
Requires:       libXcursor
Requires:       libXi
Requires:       libxkbcommon
Requires:       libxkbcommon-x11
Requires:       libwayland-client
Recommends:     wl-clipboard
Recommends:     xdg-utils
Recommends:     libnotify
Recommends:     curl

%description
Dropline is a lightweight, local-first cross-device tool built in Rust with
iced and tiny-skia. Share files, clipboard text and PNG images, links, and
notes over LAN or Tailscale using mutual-TLS 1.3 with pinned device
certificates and 6-digit SAS pairing codes.

%prep
%autosetup -n %{name}-%{version}
rm -rf ../cargo-vendor ../cargo-home
tar --zstd -xf %{SOURCE1} -C ..
mkdir -p ../cargo-home
cat > ../cargo-home/config.toml << EOF
[source.crates-io]
replace-with = "vendored-sources"

[source.vendored-sources]
directory = "$(cd ../cargo-vendor && pwd)"
EOF

%build
unset CFLAGS CXXFLAGS LDFLAGS
export CARGO_HOME="$(cd ../cargo-home && pwd)"
export CARGO_NET_OFFLINE=true
cargo build --release --locked --offline

%install
install -Dm755 target/release/dropline \
  %{buildroot}%{_bindir}/dropline
install -Dm644 packaging/linux/io.github.novakr12.Dropline.desktop \
  %{buildroot}%{_datadir}/applications/io.github.novakr12.Dropline.desktop
install -Dm644 packaging/linux/io.github.novakr12.Dropline.metainfo.xml \
  %{buildroot}%{_datadir}/metainfo/io.github.novakr12.Dropline.metainfo.xml
install -Dm644 packaging/linux/dropline.service \
  %{buildroot}%{_userunitdir}/dropline.service
install -Dm644 packaging/linux/dropline-headless.service \
  %{buildroot}%{_userunitdir}/dropline-headless.service
install -Dm644 assets/dropline.svg \
  %{buildroot}%{_datadir}/icons/hicolor/scalable/apps/io.github.novakr12.Dropline.svg

%check
desktop-file-validate \
  %{buildroot}%{_datadir}/applications/io.github.novakr12.Dropline.desktop

%files
%license LICENSE
%doc README.md
%{_bindir}/dropline
%{_datadir}/applications/io.github.novakr12.Dropline.desktop
%{_datadir}/metainfo/io.github.novakr12.Dropline.metainfo.xml
%{_userunitdir}/dropline.service
%{_userunitdir}/dropline-headless.service
%{_datadir}/icons/hicolor/scalable/apps/io.github.novakr12.Dropline.svg

%changelog
* Sat Jan 02 2027 novakr12 <novakr12@users.noreply.github.com> - 0.1.25-1
- Bug fixes and hardening across transfers, clipboard sync, peer discovery, and packaging

* Tue Dec 29 2026 novakr12 <novakr12@users.noreply.github.com> - 0.1.24-1
- Queued transfers continue after one fails

* Tue Dec 29 2026 novakr12 <novakr12@users.noreply.github.com> - 0.1.23-1
- Bug fixes and small improvements

* Mon Dec 28 2026 novakr12 <novakr12@users.noreply.github.com> - 0.1.22-1
- Add cancel transfer, transfer speed/ETA, Send folder button, and recent Save to folders

* Mon Dec 28 2026 novakr12 <novakr12@users.noreply.github.com> - 0.1.21-1
- Add per-transfer Save to folder option

* Sun Dec 27 2026 novakr12 <novakr12@users.noreply.github.com> - 0.1.20-1
- Pairing always asks on the other device too, so pairing again works when only one side still remembers the other
- When pairing fails, the app shows the reason the other device gave, and cancelling on one device closes the request on the other
- At most four requests can wait for an answer, one for each device, so nobody can flood you with them
- Files with names that Windows cannot store, such as CON or NUL, are refused

* Sat Dec 26 2026 novakr12 <novakr12@users.noreply.github.com> - 0.1.19-1
- Hash and send each file in a single pass, with one connection and one read from disk, and stay compatible with older versions of Dropline

* Sat Dec 26 2026 novakr12 <novakr12@users.noreply.github.com> - 0.1.18-1
- Switches, theme and color in Settings apply at once, without pressing Save

* Sat Dec 26 2026 novakr12 <novakr12@users.noreply.github.com> - 0.1.17-1
- A pairing address you typed comes back when pairing fails
- Commands with an empty device name after --to stop with an error instead of picking a device
- Packages now list every window library the app needs, so it also starts on a minimal system

* Fri Dec 25 2026 novakr12 <novakr12@users.noreply.github.com> - 0.1.16-1
- Show the first words of copied text that starts with blank lines

* Fri Dec 25 2026 novakr12 <novakr12@users.noreply.github.com> - 0.1.15-1
- Show one progress bar for the whole job and one for the current file
- Tell Windows users when a new version is out

* Fri Dec 25 2026 novakr12 <novakr12@users.noreply.github.com> - 0.1.14-1
- Show the progress of sending, receiving and photo backup in notifications
- Show notifications on Windows too

* Fri Dec 25 2026 novakr12 <novakr12@users.noreply.github.com> - 0.1.13-1
- Open a received file or its folder from the notification, the finished transfer or the Activity tab
- On Windows, never save received files into Dropline's own folder

* Thu Dec 24 2026 novakr12 <novakr12@users.noreply.github.com> - 0.1.12-1
- Backed up photos are confirmed only once they are safely on disk
- On GNOME, clipboard sync no longer takes the keyboard focus
- Sending the same clipboard text again works, and old text no longer replaces newer text
- Files with a colon in the name can be sent
- Only your own devices are selected automatically
- Changing the port no longer breaks new pairings

* Wed Dec 23 2026 novakr12 <novakr12@users.noreply.github.com> - 0.1.11-1
- Add a button that checks for new versions
- Fix a freeze when a new device is found while the device list reloads
- Keep typed notes and links when sending fails

* Wed Dec 23 2026 novakr12 <novakr12@users.noreply.github.com> - 0.1.10-1
- Check that the other device is reachable before reading the files
- Send the clipboard to all devices at the same time

* Wed Dec 23 2026 novakr12 <novakr12@users.noreply.github.com> - 0.1.9-1
- Open only one file picker, and stop opening another after it is closed

* Tue Dec 22 2026 novakr12 <novakr12@users.noreply.github.com> - 0.1.8-1
- Receive photo backups from Dropline for Android
- Add a setting for the photo backup folder

* Tue Dec 22 2026 novakr12 <novakr12@users.noreply.github.com> - 0.1.7-1
- Add a tray icon and keep receiving after the window is closed
- Open the running copy instead of showing an error
- Keep devices reachable over VPNs such as WireGuard and ZeroTier
- Stop lag when switching tabs quickly and keep saved files private to the user

* Tue Dec 22 2026 novakr12 <novakr12@users.noreply.github.com> - 0.1.6-1
- Fix files being overwritten or mixed up when several devices send at once
- Show why a transfer failed, clean up unfinished files, back up damaged settings

* Tue Dec 22 2026 novakr12 <novakr12@users.noreply.github.com> - 0.1.5-1
- Use fewer resources in the background with less frequent device discovery and fewer worker threads

* Tue Dec 22 2026 novakr12 <novakr12@users.noreply.github.com> - 0.1.4-1
- Harden pairing with committed codes confirmed on both sides, respect password-manager entries on X11, support larger file lists, and keep stalled devices from blocking clipboard sync

* Mon Dec 21 2026 novakr12 <novakr12@users.noreply.github.com> - 0.1.3-1
- Skip sensitive clipboard items, add freshness/duplicate guards, cap auto-sync images, and ignore VPN/virtual interfaces for LAN IP detection

* Mon Dec 21 2026 novakr12 <novakr12@users.noreply.github.com> - 0.1.2-1
- Show live outgoing pairing progress banner with SAS verification code and disable pair buttons while pairing

* Mon Dec 21 2026 novakr12 <novakr12@users.noreply.github.com> - 0.1.1-1
- Batch multi-file drag-and-drop events into a single transfer

* Mon Dec 21 2026 novakr12 <novakr12@users.noreply.github.com> - 0.1.0-1
- Initial release of Dropline
