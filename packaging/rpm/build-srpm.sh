#!/usr/bin/env bash
set -euo pipefail

# Build a Fedora SRPM with vendored crates for offline Mock/COPR builds.
# Usage: bash packaging/rpm/build-srpm.sh <spec-path> <outdir> [--skip-vendor]

if [ "$#" -lt 2 ] || [ "$#" -gt 3 ]; then
  echo "Usage: $0 <spec-path> <outdir> [--skip-vendor]" >&2
  exit 2
fi

spec_path="$1"
outdir="$2"
skip_vendor="${3:-}"
if [ -n "$skip_vendor" ] && [ "$skip_vendor" != "--skip-vendor" ]; then
  echo "Unknown flag: $skip_vendor" >&2
  exit 2
fi

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo_root="$(cd "$script_dir/../.." && pwd)"
spec_abs="$(cd "$(dirname "$spec_path")" && pwd)/$(basename "$spec_path")"

pkg_name="dropline"
manifest="$repo_root/Cargo.toml"
version="$(python3 -c 'import sys, tomllib; d = tomllib.load(open(sys.argv[1], "rb")); v = d.get("package", {}).get("version"); print(v if isinstance(v, str) else d["workspace"]["package"]["version"])' "$manifest")"
archive_base="${pkg_name}-${version}"

workdir="$(mktemp -d)"
trap 'rm -rf "$workdir"' EXIT
mkdir -p "$outdir"

# Stamp the spec Version in a temp copy so it always matches Cargo.toml.
spec_copy="$workdir/$(basename "$spec_abs")"
sed -E "s|^Version:.*|Version:        ${version}|" "$spec_abs" > "$spec_copy"

# Create Source0 cleanly without touching target/ or vendoring into the repo.
if git -C "$repo_root" rev-parse --is-inside-work-tree >/dev/null 2>&1; then
  git -C "$repo_root" archive --format=tar --prefix="${archive_base}/" HEAD | gzip > "$workdir/${archive_base}.tar.gz"
else
  tar -C "$repo_root" \
    --exclude=.git \
    --exclude=target \
    --exclude=dist \
    --exclude=cargo-vendor \
    --transform="s,^\.,${archive_base}," \
    -czf "$workdir/${archive_base}.tar.gz" .
fi

if [ "$skip_vendor" = "--skip-vendor" ]; then
  mkdir -p "$workdir/cargo-vendor"
else
  (
    cd "$repo_root"
    cargo vendor --locked --versioned-dirs "$workdir/cargo-vendor" >/dev/null
  )
fi

tar -C "$workdir" --zstd -cf "$workdir/${archive_base}-vendor.tar.zst" cargo-vendor

rpmbuild -bs \
  --define "_sourcedir $workdir" \
  --define "_srcrpmdir $outdir" \
  "$spec_copy"
