#!/usr/bin/env bash
set -euo pipefail

# Shared staging helper used by Debian (.deb) and Linux binary tarball builders.
# Usage: bash packaging/linux/stage-files.sh <build-dir> <stage-root>

if [ "$#" -ne 2 ]; then
  echo "Usage: $0 <build-dir> <stage-root>" >&2
  exit 2
fi

build_dir="$1"
stage_root="$2"

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo_root="$(cd "$script_dir/../.." && pwd)"

bin="$build_dir/dropline"
[ -f "$bin" ] || { echo "Missing release binary: $bin" >&2; exit 1; }

install -Dm755 "$bin" "$stage_root/usr/bin/dropline"
install -Dm644 "$repo_root/packaging/linux/io.github.novakr12.Dropline.desktop" \
  "$stage_root/usr/share/applications/io.github.novakr12.Dropline.desktop"
install -Dm644 "$repo_root/packaging/linux/io.github.novakr12.Dropline.metainfo.xml" \
  "$stage_root/usr/share/metainfo/io.github.novakr12.Dropline.metainfo.xml"
install -Dm644 "$repo_root/packaging/linux/dropline.service" \
  "$stage_root/usr/lib/systemd/user/dropline.service"
install -Dm644 "$repo_root/packaging/linux/dropline-headless.service" \
  "$stage_root/usr/lib/systemd/user/dropline-headless.service"
install -Dm644 "$repo_root/assets/dropline.svg" \
  "$stage_root/usr/share/icons/hicolor/scalable/apps/io.github.novakr12.Dropline.svg"

doc_dir="$stage_root/usr/share/doc/dropline"
install -d "$doc_dir"
{
  printf 'Format: https://www.debian.org/doc/packaging-manuals/copyright-format/1.0/\n'
  printf 'Upstream-Name: dropline\n'
  printf 'Source: https://github.com/novakr12/dropline\n\n'
  printf 'Files: *\n'
  printf 'Copyright: novakr12\n'
  printf 'License: AGPL-3.0-or-later\n\n'
  cat "$repo_root/LICENSE"
} > "$doc_dir/copyright"
chmod 0644 "$doc_dir/copyright"
