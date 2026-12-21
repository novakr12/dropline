#!/usr/bin/env bash
set -euo pipefail

# Bump PKGBUILD version/sha256, regenerate .SRCINFO, and optionally push to AUR.
# Usage: bash packaging/aur/update-aur.sh <version> [--sha256 <hash>] [--push]

if [ "$#" -lt 1 ]; then
  echo "Usage: $0 <version> [--sha256 <hash>] [--push]" >&2
  exit 2
fi

version="${1#v}"
shift

sha256_override=""
do_push=0
while [ "$#" -gt 0 ]; do
  case "$1" in
    --sha256)
      [ "$#" -ge 2 ] || { echo "--sha256 requires a value" >&2; exit 2; }
      sha256_override="$2"
      shift 2
      ;;
    --push)
      do_push=1
      shift
      ;;
    *)
      echo "Unknown option: $1" >&2
      exit 2
      ;;
  esac
done

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
aur_pkg="dropline"
tag="v${version}"
source_url="https://github.com/novakr12/dropline/archive/refs/tags/${tag}.tar.gz"

pkg_dir="$script_dir/$aur_pkg"
pkgbuild="$pkg_dir/PKGBUILD"
srcinfo="$pkg_dir/.SRCINFO"

if [ -n "$sha256_override" ]; then
  checksum="$sha256_override"
else
  tmp_tar="$(mktemp)"
  curl -fSL "$source_url" -o "$tmp_tar"
  checksum="$(sha256sum "$tmp_tar" | awk '{print $1}')"
  rm -f "$tmp_tar"
fi

python3 - "$pkgbuild" "$version" "$checksum" <<'PY'
import re
import sys
from pathlib import Path

path = Path(sys.argv[1])
version = sys.argv[2]
checksum = sys.argv[3]

text = path.read_text()
text, n1 = re.subn(r'^pkgver=.*$', f'pkgver={version}', text, count=1, flags=re.MULTILINE)
text, n2 = re.subn(r'^pkgrel=.*$', 'pkgrel=1', text, count=1, flags=re.MULTILINE)
text, n3 = re.subn(r"^sha256sums=\([^)]*\)", f"sha256sums=('{checksum}')", text, count=1, flags=re.MULTILINE)
if n1 != 1 or n2 != 1 or n3 != 1:
    raise SystemExit(f"Failed to update {path}: matches=({n1}, {n2}, {n3})")
path.write_text(text)
PY

if command -v makepkg >/dev/null 2>&1; then
  (cd "$pkg_dir" && makepkg --printsrcinfo > "$srcinfo")
else
  python3 "$script_dir/render_srcinfo.py" "$pkgbuild" > "$srcinfo"
fi

echo "Updated $pkgbuild and $srcinfo (pkgver=$version)"

if [ "$do_push" -eq 1 ]; then
  aur_work="$(mktemp -d)"
  trap 'rm -rf "$aur_work"' EXIT
  git clone "ssh://aur@aur.archlinux.org/${aur_pkg}.git" "$aur_work/repo"
  cp "$pkgbuild" "$srcinfo" "$aur_work/repo/"
  cd "$aur_work/repo"
  if [ -n "$(git status --porcelain)" ]; then
    git add PKGBUILD .SRCINFO
    git commit -m "Update ${aur_pkg} to ${version}"
    git push origin master
  else
    echo "AUR repository already up to date at ${version}"
  fi
fi
