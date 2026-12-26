#!/usr/bin/env bash
set -euo pipefail

# Build a Debian/Ubuntu .deb package for dropline.
# Usage: bash packaging/deb/build-deb.sh <version> [build-dir] [out-dir] [--stage-dir <dir>]

if [ "$#" -lt 1 ]; then
  echo "Usage: $0 <version> [build-dir] [out-dir] [--stage-dir <dir>]" >&2
  exit 2
fi

version="${1#v}"
shift

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo_root="$(cd "$script_dir/../.." && pwd)"

build_dir="$repo_root/target/release"
out_dir="$repo_root/dist/linux"
stage_only_dir=""

positional=()
while [ "$#" -gt 0 ]; do
  case "$1" in
    --stage-dir)
      [ "$#" -ge 2 ] || { echo "--stage-dir requires an argument" >&2; exit 2; }
      stage_only_dir="$2"
      shift 2
      ;;
    *)
      positional+=("$1")
      shift
      ;;
  esac
done

if [ "${#positional[@]}" -ge 1 ]; then
  build_dir="${positional[0]}"
fi
if [ "${#positional[@]}" -ge 2 ]; then
  out_dir="${positional[1]}"
fi

deb_arch() {
  if command -v dpkg >/dev/null 2>&1; then
    dpkg --print-architecture
    return
  fi
  case "$(uname -m)" in
    x86_64) echo "amd64" ;;
    aarch64) echo "arm64" ;;
    *) uname -m ;;
  esac
}

arch="$(deb_arch)"

if [ -n "$stage_only_dir" ]; then
  stage_dir="$stage_only_dir"
  rm -rf "$stage_dir"
  mkdir -p "$stage_dir"
else
  stage_dir="$(mktemp -d)"
  trap 'rm -rf "$stage_dir"' EXIT
fi

bash "$repo_root/packaging/linux/stage-files.sh" "$build_dir" "$stage_dir"

install -d "$stage_dir/DEBIAN"
installed_size="$(du -sk "$stage_dir" | awk '{print $1}')"

cat > "$stage_dir/DEBIAN/control" <<EOF
Package: dropline
Version: ${version}
Section: net
Priority: optional
Architecture: ${arch}
Maintainer: novakr12 <novakr12@users.noreply.github.com>
Homepage: https://github.com/novakr12/dropline
Installed-Size: ${installed_size}
Depends: libc6, libgcc-s1, libx11-6, libx11-xcb1, libxcursor1, libxi6, libxkbcommon0, libxkbcommon-x11-0, libwayland-client0, hicolor-icon-theme
Recommends: wl-clipboard, xdg-utils, libnotify-bin, curl
Description: Local-first LAN and Tailscale file drop and clipboard sync
 Lightweight native Rust cross-device transfer tool rendered on the CPU with
 iced and tiny-skia. Shares files, clipboard text and PNG images, links, and
 notes over mutual-TLS 1.3 with pinned device certificates, 6-digit SAS
 pairing, mDNS discovery, and Tailscale fallback.
EOF
chmod 0644 "$stage_dir/DEBIAN/control"

for hook in postinst postrm; do
  cat > "$stage_dir/DEBIAN/$hook" <<'EOF'
#!/bin/sh
set -e
if command -v update-desktop-database >/dev/null 2>&1; then
  update-desktop-database -q /usr/share/applications || true
fi
if command -v gtk-update-icon-cache >/dev/null 2>&1; then
  gtk-update-icon-cache -q -t -f /usr/share/icons/hicolor || true
fi
exit 0
EOF
  chmod 0755 "$stage_dir/DEBIAN/$hook"
done

if [ -n "$stage_only_dir" ]; then
  echo "Staged .deb tree at $stage_dir"
  exit 0
fi

command -v dpkg-deb >/dev/null 2>&1 || {
  echo "dpkg-deb not found; pass --stage-dir <dir> to inspect staging without packing" >&2
  exit 1
}

mkdir -p "$out_dir"
out_file="$out_dir/dropline_${version}_${arch}.deb"
dpkg-deb --root-owner-group --build "$stage_dir" "$out_file"
echo "Built $out_file"
