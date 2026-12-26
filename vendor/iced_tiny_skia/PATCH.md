# Vendored patch: `iced_tiny_skia`

This directory is a vendored copy of the upstream [`iced_tiny_skia`](https://crates.io/crates/iced_tiny_skia)
crate, wired into the workspace with the `[patch.crates-io]` table in the root `Cargo.toml`:

```toml
[patch.crates-io]
iced_tiny_skia = { path = "vendor/iced_tiny_skia" }
```

- **Upstream crate**: `iced_tiny_skia 0.14.1` (from the [`iced` 0.14 series](https://github.com/iced-rs/iced))
- **Crate contents**: unmodified upstream sources. `Cargo.toml` is the manifest Cargo normalized from
  crates.io (kept as published so `--locked`/`--offline` builds stay reproducible) and
  `Cargo.toml.orig` is the original upstream manifest.
- **Local delta**: exactly one patch, described below.

## The patch: `merge_large` damage-rect coalescing

File: `src/window/compositor.rs`, in the free function `present` (the tiny-skia render/pre-present
path used when Soundscape Native falls back to CPU rendering).

Upstream groups the damage rectangles returned by `damage::diff` / `damage::group`, but a repaint
that touches much of the window (theme switch, full-window redraw, resize, large image/video-like
frames) can still arrive as many overlapping rectangles. Rasterizing many of them separately costs
more than a single full-size blit, so the grouped damage is passed through a new private helper
that collapses the whole list into one union rectangle when the damaged area exceeds 35% of the
window area:

```rust
fn merge_large(damage: Vec<Rectangle>, window: Size) -> Vec<Rectangle> {
    let area: f32 = damage.iter().map(|r| r.width * r.height).sum();
    match damage.split_first() {
        Some((first, rest)) if !rest.is_empty() && area > window.width * window.height * 0.35 => {
            vec![rest.iter().fold(*first, |all, r| all.union(r))]
        }
        _ => damage,
    }
}
```

That is the whole functional change (9 lines). The call site in `present` becomes:

```rust
let damage = merge_large(
    damage::group(damage, Rectangle::with_size(viewport.logical_size())),
    viewport.logical_size(),
);
```

A unit test in the `tests` module of the same file,
`merges_only_repaints_that_cover_much_of_the_window`, pins the behaviour: small repaints are
returned untouched, and repaints covering more than 35% of the window collapse into a single union
rectangle.

`merge_large` is private, so the crate's public API is unchanged — nothing else in the workspace
needs to know about the patch.

## Why it is vendored in-tree

- **Offline builds**: the Flatpak manifest (`flatpak/io.github.novakr12.SoundscapeNative.yml`), the
  COPR SRPM build (`.copr/Makefile` → `cargo-vendor/`) and the AUR `soundscape-native` PKGBUILD all
  build from this repository with `--offline --locked`, so the patch has to travel with the source
  tree rather than being applied at package-build time.
- **No forked crates.io entry**: `[patch.crates-io]` keeps the dependency graph on stock
  `iced_tiny_skia 0.14.1`, so `Cargo.lock` needs no new dependency and CI can assert the patch is in
  use (`cargo tree -p soundscape-native -i iced_tiny_skia --locked --depth 0`).
- **Shared with Dropline**: this tree must stay **byte-identical** to `dropline/vendor/iced_tiny_skia`
  in the Dropline repository. Apply any change to both copies at the same time.

## Rebasing on a new `iced` release

When bumping `iced` (in `native-ui/Cargo.toml`), re-vendor the matching `iced_tiny_skia` and re-apply
the 9-line patch:

1. Find the `iced_tiny_skia` version that matches the new `iced` release:

   ```bash
   cargo update -p iced -p iced_tiny_skia
   cargo tree -p soundscape-native -i iced_tiny_skia --locked --depth 0
   ```

2. Note the new version, then pull pristine sources from crates.io into a scratch directory:

   ```bash
   version="$(cargo metadata --format-version 1 \
     | python3 -c 'import json,sys; print(next(p["version"] for p in json.load(sys.stdin)["packages"] if p["name"] == "iced_tiny_skia"))')"
   tmp="$(mktemp -d)"
   curl -LsSf "https://static.crates.io/crates/iced_tiny_skia/iced_tiny_skia-${version}.crate" \
     | tar -xz -C "$tmp"
   ```

   (Any equivalent download of `iced_tiny_skia-<version>.crate` works; it contains `Cargo.toml`
   (normalized), `Cargo.toml.orig` and `src/`.)

3. Replace the vendored sources with the pristine ones, keeping `PATCH.md`:

   ```bash
   rm -rf vendor/iced_tiny_skia/src vendor/iced_tiny_skia/Cargo.toml vendor/iced_tiny_skia/Cargo.toml.orig
   cp -r "$tmp/iced_tiny_skia-${version}/src" vendor/iced_tiny_skia/src
   cp "$tmp/iced_tiny_skia-${version}/Cargo.toml" "$tmp/iced_tiny_skia-${version}/Cargo.toml.orig" vendor/iced_tiny_skia/
   ```

4. Re-apply the patch in `vendor/iced_tiny_skia/src/window/compositor.rs`:

   - In the free function `present`, where upstream computes

     ```rust
     let damage = damage::group(damage, Rectangle::with_size(viewport.logical_size()));
     ```

     wrap it as `merge_large(damage::group(...), viewport.logical_size())` exactly as shown above.
     If upstream renamed or moved that call site (or already coalesces large repaints upstream),
     adapt or drop the patch accordingly and update this file.
   - Append the `merge_large` helper (9 lines, verbatim from above) next to the other free functions.
   - Copy the `merges_only_repaints_that_cover_much_of_the_window` unit test into the file's
     `#[cfg(test)] mod tests` block (create the module if upstream has none).
   - Make sure `Rectangle` is imported (upstream's `use crate::core::{Color, Rectangle, Size};` in
     that file already covers it).

5. Verify, then update the version references in this document:

   ```bash
   cargo fmt --all --check
   cargo clippy --workspace --all-targets --locked --release -- -D warnings
   cargo tree -p soundscape-native -i iced_tiny_skia --locked --depth 0 | grep -q vendor/iced_tiny_skia
   cargo test --workspace --locked --release
   ```

   The workspace is already guarded by CI: `.github/workflows/ci.yml` asserts that the patched
   `vendor/iced_tiny_skia` is the crate in the dependency tree. The vendored crate is excluded from
   the workspace (`exclude = ["vendor"]` in the root `Cargo.toml`), so its own unit tests are not
   picked up by `cargo test --workspace`; run them directly to check the `merge_large` test:

   ```bash
   cargo test -p iced_tiny_skia --release \
     || cargo test --manifest-path vendor/iced_tiny_skia/Cargo.toml --release
   ```

6. Mirror the identical files into `dropline/vendor/iced_tiny_skia`, so both trees remain
   byte-identical, and commit both together with the `iced` bump.

Notes:

- The vendored crate denies `unsafe_code`, `missing_docs`, `unused_results` and a strict clippy set
  in its own `Cargo.toml` `[lints]`; keep the patch free of `unsafe`, avoid discarding values, and
  keep the vendored files rustfmt-formatted (`rustfmt --edition 2024` on the touched file) so the
  patch stays reviewable against upstream.
- Do not edit `Cargo.toml` (the normalized manifest) by hand — replace it with the pristine file
  from the new `.crate` archive so it keeps matching what Cargo would generate.
