#!/usr/bin/env bash
set -euo pipefail

# Package prebuilt Linux binary and desktop assets into a release .tar.gz.
# Usage: bash packaging/linux/build-tarball.sh <version> [build-dir] [out-dir]

if [ "$#" -lt 1 ] || [ "$#" -gt 3 ]; then
  echo "Usage: $0 <version> [build-dir] [out-dir]" >&2
  exit 2
fi

version="${1#v}"
script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo_root="$(cd "$script_dir/../.." && pwd)"

build_dir="${2:-$repo_root/target/release}"
out_dir="${3:-$repo_root/dist/linux}"
arch="$(uname -m)"

bundle_name="dropline-${version}-${arch}-linux"
workdir="$(mktemp -d)"
trap 'rm -rf "$workdir"' EXIT

stage_dir="$workdir/$bundle_name"
mkdir -p "$stage_dir"
bash "$repo_root/packaging/linux/stage-files.sh" "$build_dir" "$stage_dir"
install -Dm644 "$repo_root/LICENSE" "$stage_dir/LICENSE"
install -Dm644 "$repo_root/README.md" "$stage_dir/README.md"

mkdir -p "$out_dir"
out_file="$out_dir/${bundle_name}.tar.gz"
tar -C "$workdir" -czf "$out_file" "$bundle_name"
echo "Built $out_file"
