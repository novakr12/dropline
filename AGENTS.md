# AGENTS.md — Dropline Desktop

Architecture map for agents working in this repository.

## Workspace layout

- `core/` — `dropline-core` library crate (all protocol + transfer logic).
- `src/` — `iced` desktop UI binary (`dropline`).
- `packaging/` — distribution metadata; version numbers must stay aligned.
- `Cargo.lock`, `Cargo.toml` — workspace manifest and locked dependency graph.

## `core/` — `dropline-core`

- **Transport**: mutual-TLS between peers (both sides present and verify certificates).
- **Pairing**: SAS-based pairing flow; short authentication string shown to both users.
- **Discovery**: LAN broadcast plus Tailscale-based peer discovery.
- **Transfers**: single-pass streamed SHA-256 hashing — data is hashed while it is
  written, never re-read from disk.
- **Staging**: incoming data lands in `.part` files and is renamed atomically on
  completion, so partial files never appear under the final name.
- **Cancellation**: in-flight transfers abort cleanly, cleaning up staged files.
- **Config**: persisted user/peer configuration lives here, not in the UI layer.

## `src/` — desktop UI (`iced`)

- `src/app/mod.rs` — application state, `iced::Application` wiring, subscriptions.
- `src/app/handlers.rs` — message/event handlers that mutate app state.
- `src/app/transfers.rs` — multi-transfer queue: scheduling, progress, cancel.
- `src/app/view.rs` — top-level layout composition.
- `src/app/view/tabs.rs` — individual tab views (transfers, peers, settings).

Data flow: `core` emits protocol/transfer events → subscriptions in `app/mod.rs` →
handlers update state → `view` renders. Keep protocol logic out of the UI.

## Invariants

1. **Version sync**: any version bump must be applied to `Cargo.lock` and
   `packaging/*` together — they must never disagree.
2. **Protocol vectors**: test vectors and wire formats must match `dropline-android`;
   a change here without a matching change there is a bug.
3. **Pre-commit**: run `make check` (`fmt` + `lint` + `test`) before every commit.
4. `--locked` builds are expected to pass; do not silently regenerate `Cargo.lock`.

## Common commands

- `make fmt` / `make lint` / `make test` / `make check` / `make run`
