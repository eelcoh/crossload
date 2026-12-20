# Crossload punk-lang TUI (PR 1)

Incremental port of Crossload's terminal interface to
[punk-lang](https://github.com/eelcoh/punk) (`platform "tui"`, ADR 0027 & ADR 0028).

## What is in PR 1

- **Read-only catalog screen** (`ui/src/Main.punk`):
  - `Element.indexedTable` + `Element.scrollbarY` + `Element.inView` with pinned header (`Mark`, `L K C`, `Title`, `Author`, `Size`).
  - `Local` / `Kobo` / `CrossPoint` location status pills, selected-book detail panel, key hints bar, and braille spinner while scanning.
  - Navigation (`↑`/`↓`/`j`/`k`, `Home`/`End`, `PgUp`/`PgDn`), sorting (`s` cycles title → author → series keeping selected book), marking (`Space`, `a`), and search (`/` with `Input.text`, `author:`/`title:`/`series:` prefixes, `Ctrl+U` clear, `Esc`/`Enter` keep query).
  - Overlays via `Element.inFront`: `Filter` (`f`/`F`, `1`–`6`, arrows + `Enter`), `Help` (`?`, scrollable), and `Copied lately` history (`h`). Global shortcuts are guarded while an overlay is open.
- **Minimal-capability host contract** (`ui/punk.toml`, `ui/src/capabilities.json`):
  - Only `clock = true` (for the scan spinner). Zero direct file or network access.
  - Read-only host commands: `catalog.refresh`, `catalog.page` (paged, bounded below 48 KiB, opaque IDs `b0`, `b1`, …), and `history.read` (newest first, bounded below 48 KiB).
- **Standalone adapter & sim suite** (`ui/host/`):
  - Implements `crossload_ui::Commands` over `crossload::books::Library` and `crossload::history::Record` without mutating books, cache, or devices.
  - Kept outside the root Cargo workspace while `eelcoh/punk` `v0.1.10` (`Element.table` + overlays) is unreleased, so default `crossload` CI stays green and self-contained without needing `../punk`.

## Building and testing locally

Requires a sibling checkout of `eelcoh/punk` (`main` at `e470c0a` or newer, built with `zig build`):

```sh
export PUNK="$PWD/../punk/zig-out/bin/punk"
export PUNK_VERSION_PIN="$("$PUNK" --version | head -n 1)"

"$PUNK" fmt ui/src/Main.punk
"$PUNK" check --json ui/src/Main.punk
cargo test --manifest-path ui/host/Cargo.toml
```

Once `punk-lang` `v0.1.10` is released and `punk-tui` is pinned/vendored, `ui/host` folds behind an optional `punk-ui` feature flag in `run-crossload` while porting the remaining dialogs (copy destinations + convert confirm, copies list + delete confirm, settings + restart, and metadata edit).
