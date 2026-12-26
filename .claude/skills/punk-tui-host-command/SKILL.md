---
name: punk-tui-host-command
description: Use when a punk terminal app (platform "tui") needs work the platform has no command for (a scan, copying to a device, a network call) and the program that runs it should do it: a host command or a job with progress and cancel (ADR 0028).
---

# Add a host command or a job to a terminal app

The app does no effects itself. Work that the platform's own commands
(`File.read`, `File.list`, `Clock.now`, `Cmd.after`) don't cover is a host
command: the app asks for it with typed values, and the Rust program that
runs the app does it. A command answers once; a job (`progress = true`)
also reports progress and can be cancelled. `examples/library/` copies the
marked books to a Kobo as a job; `examples/catalog/` (the tutorial's
"Ask the host") also reads a folder a page at a time and recovers from a
failed page. Their `src/Main.punk`, `punk.toml`, `.punk/host/src/main.rs`
and `.punk/host/tests/sim.rs` are the models.

## Steps

1. **punk.toml.** List the command under `[tui.commands]`:
   `"catalog.scan" = {}` for a command, `"books.copy" = { progress = true }`
   for a job; add `serial = true` when runs must not overlap (one device).
   A name is lowercase words with `.` between them, at most 64 bytes. A
   reviewer reads this list: it is everything the app asks of its host.
2. **The command, in punk.** `import Platform.Command`, and with
   `Json.Encode as E`, `Json.Decode as D`:
   ```punk
   scan : Command Str (List Str)
   scan =
       Command.define "catalog.scan" (fn dir = E.encode 0 (E.string dir)) (D.parse (D.list D.string))
   ```
   For a job, `Command.job name encode progressDecoder doneDecoder` gives a
   `Command.Job arg progress done`. Write the name in quotes right there,
   not through a variable.
3. **Msg.** `Scanned (Result (List Str) Command.Error)` for a command,
   `Copied (Command.Update Progress Int)` for a job.
4. **update.** Start it: `(model, Command.run scan dir Scanned)`, or
   `(model, Command.start "copy" copyBooks ids Copied)` under a key you
   pick. Handle every answer:
   - `Copied (Progress p)`: any number of times; only the newest while the
     app is busy.
   - `Copied (Done (Ok n))`, once.
   - `Err (Failed why)` (the handler's `Err`), `Err (BadReply why)` (the
     reply didn't decode) and `Err Cancelled`.
   `Command.cancel "copy"` stops the job under that key; starting the key
   again supersedes the old run, whose answers the app never sees.
   - Streaming results: not through progress, which the app may only see
     the newest of. Make a command that answers one page, and in the
     branch for its answer ask for the next page (`examples/catalog`).
   - A failure is not the end: keep what the model has, show why, and let
     a key try again (`r` in the catalog reads on from where it stopped).
5. **Check.** Run the skill `punk-check-loop`. P501 says what `punk.toml`
   lacks, or that `Command.job` needs `progress = true` (and
   `Command.define` must not have it). `punk check --schema` warns about a
   listed command the code doesn't use.
6. **The handler, in Rust.** `punk build` generates the trait `Commands`
   from `punk.toml` into the host crate (`.punk/host/src/lib.rs` includes
   it). Implement it in the wiring, `.punk/host/src/main.rs`, and hand it
   over with `use my_app::{Commands, WithCommands};` and
   `init(...).with_commands(MyCommands { ... })`:
   - a command: `fn catalog_scan(&self, arg: &str, cancel: &punk_tui::Cancel) -> Result<String, String>`
   - a job: `fn books_copy(&self, arg: &str, job: &punk_tui::Job) -> Result<String, String>`;
     call `job.progress(json)` after each item and stop when
     `job.cancelled()`.
   `arg` is the JSON of the app's encoder; return the JSON for its decoder
   (serde_json is fine: `cargo add serde_json` in `.punk/host`). Return `Err` for a failure the app should show: a
   panic ends the app. Replies and progress are at most 64 KiB.
7. **Test.** In `.punk/host/tests/sim.rs`, implement `Commands` with a
   fake that records its arguments, wire it with `.with_commands(fake)`,
   press the keys and assert on the screen. The sim runs the work at once:
   the progress arrives, in order, before the result. Run `punk test`.

## Rules

- Every `Command.define` and `Command.job` name is in `[tui.commands]`, and
  a listed command has a handler, or the host crate doesn't compile.
- Validate `arg` in the handler like any input; never trust a path in it
  to stay inside a folder (see `copy_book` in the library example).
- A handler can be stopped or fail halfway (cancel, quit, an error). Make
  what it leaves behind safe: write to a temporary name (`book.epub.part`)
  and rename at the end, as `copy_book` does.
- An older host crate (from an earlier `punk new tui`) gets the trait by
  adding the `include!` line of a new `src/lib.rs` and the `tui-commands`
  step of a new `build.rs`.
- To embed the punk app inside an existing Rust binary that owns `main`
  (CLI overrides, restart loop after saving settings, offline builds), see
  "Embedding a punk app in your Rust program" in `platforms/tui/README.md`
  and `examples/embed/`.
