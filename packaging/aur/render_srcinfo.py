#!/usr/bin/env python3
"""Render an Arch Linux .SRCINFO file from a PKGBUILD without requiring makepkg."""

import subprocess
import sys
from pathlib import Path

SCALARS = ("pkgdesc", "epoch", "pkgver", "pkgrel", "url", "install", "changelog")
ARRAYS = (
    "arch",
    "groups",
    "license",
    "depends",
    "makedepends",
    "checkdepends",
    "optdepends",
    "provides",
    "conflicts",
    "replaces",
    "backup",
    "options",
    "noextract",
    "source",
    "validpgpkeys",
    "md5sums",
    "sha1sums",
    "sha256sums",
    "sha384sums",
    "sha512sums",
    "b2sums",
)


def parse_pkgbuild(pkgbuild_path: Path) -> dict:
    # Source the PKGBUILD in bash and emit NUL-delimited fields so arbitrary values stay exact.
    fields_script = """
set -eo pipefail
source "$1"
emit_scalar() {
  local key="$1"
  local val="${!key:-}"
  printf 'S\\t%s\\t%s\\0' "$key" "$val"
}
emit_array() {
  local key="$1"
  if ! declare -p "$key" >/dev/null 2>&1; then
    return 0
  fi
  declare -n ref="$key"
  for item in "${ref[@]+"${ref[@]}"}"; do
    printf 'A\\t%s\\t%s\\0' "$key" "$item"
  done
}
printf 'S\\tpkgbase\\t%s\\0' "${pkgbase:-${pkgname[0]}}"
for k in pkgname; do emit_array "$k"; done
for k in pkgdesc epoch pkgver pkgrel url install changelog; do emit_scalar "$k"; done
for k in arch groups license depends makedepends checkdepends optdepends provides conflicts replaces backup options noextract source validpgpkeys md5sums sha1sums sha256sums sha384sums sha512sums b2sums; do
  emit_array "$k"
done
for a in "${arch[@]}"; do
  if [ "$a" = "any" ]; then
    continue
  fi
  for k in depends makedepends checkdepends optdepends provides conflicts replaces source md5sums sha1sums sha256sums sha384sums sha512sums b2sums; do
    emit_array "${k}_${a}"
  done
done
"""
    proc = subprocess.run(
        ["bash", "-c", fields_script, "bash", str(pkgbuild_path.resolve())],
        check=True,
        capture_output=True,
    )
    data = {"scalars": {}, "arrays": {}}
    for chunk in proc.stdout.split(b"\x00"):
        if not chunk:
            continue
        kind, key, val = chunk.decode("utf-8").split("\t", 2)
        if kind == "S":
            if val:
                data["scalars"][key] = val
        else:
            data["arrays"].setdefault(key, []).append(val)
    return data


def render_srcinfo(data: dict) -> str:
    scalars = data["scalars"]
    arrays = data["arrays"]
    pkgnames = arrays.get("pkgname", [])
    pkgbase = scalars.get("pkgbase") or (pkgnames[0] if pkgnames else "")
    lines = [f"pkgbase = {pkgbase}"]

    for key in SCALARS:
        if key in scalars:
            lines.append(f"\t{key} = {scalars[key]}")

    for key in ARRAYS:
        for item in arrays.get(key, []):
            lines.append(f"\t{key} = {item}")
        for a in arrays.get("arch", []):
            if a == "any":
                continue
            for item in arrays.get(f"{key}_{a}", []):
                lines.append(f"\t{key}_{a} = {item}")

    for name in pkgnames:
        lines.append("")
        lines.append(f"pkgname = {name}")

    return "\n".join(lines) + "\n"


def main() -> None:
    if len(sys.argv) != 2:
        sys.exit("Usage: render_srcinfo.py <path/to/PKGBUILD>")
    pkgbuild_path = Path(sys.argv[1])
    if not pkgbuild_path.is_file():
        sys.exit(f"PKGBUILD not found: {pkgbuild_path}")
    print(render_srcinfo(parse_pkgbuild(pkgbuild_path)), end="")


if __name__ == "__main__":
    main()
