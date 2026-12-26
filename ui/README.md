# Crossload punk-lang TUI

Crossload's terminal interface, written in
[punk-lang](https://github.com/eelcoh/punk) (`platform "tui"`, ADR 0027 & ADR 0028).

## Architecture

- **Catalog screen** (`ui/src/`):
  - Split into an acyclic 8-module DAG: `Main.punk` (TEA wiring and key dispatch), `Catalog.punk` (pure filtering, sorting, search, and marking), `Commands.punk` (DTOs, JSON codecs, and `Platform.Command` declarations), `Theme.punk` (palette, spinner, dialog chrome, progress bar), `View.punk` (main catalog layout), `Overlays.punk` (copy, copies/delete, help, filter, and history overlays), `Edit.punk` (metadata edit dialog; `Edit.Form` stays flat on `Main.Model` due to `eelcoh/punk#338`), and `Settings.punk` (settings and first-run setup dialog; `Settings.Form` stays flat on `Main.Model` due to `eelcoh/punk#338`).
  - `Element.indexedTable` + `Element.scrollbarY` + `Element.inView` with pinned header (`Mark`, `L K C`, `Title`, `Author`, `Size`).
  - `Local` / `Kobo` / `CrossPoint` location status pills, selected-book detail panel, key hints bar, braille spinner while scanning or transferring, and a multi-book progress bar.
  - Navigation (`↑`/`↓`/`j`/`k`, `Home`/`End`, `PgUp`/`PgDn`), sorting (`s` cycles title → author → series keeping selected book), marking (`Space`, `a`), and search (`/` with `Input.text`, `author:`/`title:`/`series:` prefixes, `Ctrl+U` clear, `Esc`/`Enter` keep query).
  - ACSM import requests are listed after books (`⇩`), shown only under `All books`, and can be fulfilled into Local (`Enter` → `1`).
  - Overlays via `Element.inFront`: `Filter` (`f`/`F`, `1`–`6`, arrows + `Enter`), `Help` (`?`, scrollable), `Copied lately` history (`h`), `Copy to` destinations + poor-PDF `Convert?` confirmation (`Enter`), `Copies` list + card-only delete confirmation (`d`, `1`–`9`, `y` only confirms), `Correct` metadata editor (`e`, local readable EPUBs only, `Tab`/`↑`/`↓` move, `Ctrl+U` clear, `Ctrl+S` save, `Esc` discard), and `Settings` / first-run setup (`,` / `.`, Kobo detection + picker, Wi-Fi reader test, validation, save + restart signal). Global shortcuts are guarded while an overlay is open.
- **Minimal-capability host contract** (`ui/punk.toml`, `ui/.punk/capabilities.json`):
  - Only `clock = true` (for the scan/copy spinner and progress). Zero direct file or network access.
  - Host commands: `catalog.refresh` (serial), `catalog.page`, `history.read`, `books.plan`, `books.copy` (job, serial), `books.copies`, `books.remove` (job, serial), `books.edit.open`, `books.edit.save` (serial), `settings.open`, `settings.detect`, `settings.test` (serial), and `settings.save` (serial).
  - Opaque IDs only (`bN` books, `aN` ACSM requests, `cN` copies) scoped to the active scan `generation`; raw filesystem paths never cross the catalog/copy/edit command boundary in requests or replies.
  - Every reply and progress message is bounded safely under `punk-tui`'s 64 KiB cap (display width + UTF-8 bytes for table/status fields; full cleaned text up to 1 KiB per field for editable metadata drafts and settings values, refusing oversized values instead of truncating).
- **Host adapter & sim suite** (`ui/host/`):
  - Implements `crossload_ui::Commands` over `crossload::books::Library`, `crossload::acsm::fulfil`, `crossload::books::correct`, `crossload::history::Record`, `crossload::config::Store`, and `crossload::crosspoint::Reader`.
  - Host-side safety enforcement: `books.copy` re-checks destination eligibility and `confirmPoor` before writing; `books.remove` delegates to `crossload::books::remove` (mounted card only, at least two copies, not Kobo-locked, not unreadable, SHA-256 readback match); `books.edit.save` writes a corrected copy in `import/` and leaves the original untouched; `settings.save` normalizes and validates paths and reader address while preserving unshown config fields (`kepub`, `profile`, `catalog`) and exposing `Restart`.
  - Wired unconditionally into `run-crossload` and exercised by `spec/tests/tui.rs` and `scripts/test-tui.py`.

## Building and testing locally

CI checks and builds the workspace in `.github/workflows/check.yml` against the released [punk-lang `v0.1.12`](https://github.com/eelcoh/punk/releases/tag/v0.1.12) archive (Linux `x86_64` and macOS Apple Silicon). Install it locally with:

```sh
curl -fsSL https://raw.githubusercontent.com/eelcoh/punk/main/install.sh | PUNK_VERSION=v0.1.12 sh
```

With `punk` on `PATH` (or pointed to via `PUNK=/path/to/punk`):

```sh
punk --version
punk fmt --check ui/src/*.punk
punk check --json ui/src/Main.punk | jq -e '.errors == 0 and .warnings == 0'
punk check --schema ui/src/Main.punk | grep -q '.punk/capabilities.json is up to date'
cargo test --locked -p crossload-punk-host
mise run check
python3 scripts/test-tui.py target/release/crossload
```
