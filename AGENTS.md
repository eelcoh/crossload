# For agents working on this app

Crossload is a terminal app in [punk-lang](https://github.com/eelcoh/punk) on the
`tui` platform (`platform "tui"`), in the Elm architecture:
`main = { init = init, update = update, view = view, subscriptions = subscriptions }`. Read the language reference first:
`~/.punk/current/share/punk/llms.txt` (or `src/punk/llms.txt` in the punk
repository).
See **Style** in that reference for module boundaries and readable functions.

## Layout

```
punk.toml, src/       the app, in punk
.punk/host/           the program: `main`, which opens the folders, devices and
                      addresses the app may use, and hands them over
rust/commands/        does the host commands listed in punk.toml
rust/apps/crossload/  the logic behind them and the command line, with no
                      access of its own to files or the network
rust/caps/            the Adobe and Kobo capabilities: `<name>` is the interface
                      and a test version, `<name>-native` the real one
rust/spec/            acceptance tests on simulated devices
```

`rust/` is the Cargo workspace; `.punk/host` is a member of it. Keep
`rust/rust-toolchain.toml` and `.punk/host/rust-toolchain.toml` the same.
`.github/CODEOWNERS` says what a person must review: everything except the
code in `rust/apps/`. Never add a dependency or a permission on your own.

## Rules

- punk is Elm-like: `f a b`, `fn x =`, `case ... of`, `|>`, `Maybe`,
  `Result`. When in doubt, do what Elm does. There are no loops: use
  `List.*`, `fold`, or recursion.
- Every top-level function has a type annotation.
- No `crash` or `dbg` outside `expect` tests. Return `Result` with your own
  error tags.
- `punk fmt` decides the layout. Every `.punk` file is formatted.
- Before you say a change is done, the loop below is clean and the tests pass.
- `punk.toml` says what the app may do (the clock, randomness, the log,
  files, which tables with which operations). It is the person's: never
  widen it on your own. When a feature needs more (error P501), name the
  line it needs in your answer or PR, as a change for review.
- `update`, `view` and `subscriptions` are pure. Effects are `Cmd`s that the
  platform runs, and they answer with a `Msg`. Keys and timers come in only
  through `subscriptions`.

## Work loop

```
punk fmt src/*.punk
punk check --json src/Main.punk    # fix the first problem, repeat
punk check --schema src/Main.punk  # update .punk/capabilities.json
punk test src/Main.punk            # the expect tests next to the code
punk test                          # the program's own tests
mise run check                     # all Rust: format, lint, tests, release build
(cd rust && cargo ambit check)     # the rules on what each crate may do
punk run tui                       # run it from the project directory
```

`punk build` writes a debug build to `build/crossload`. `mise run build` makes
the release build.

Skills: `punk-check-loop`, `punk-tui-screen` (a new screen, key or effect) and
`punk-tui-host-command` (work the program that runs the app does for it).

## What the app can do

The app itself has only the clock. Everything else is a host command:
listed under `[tui.commands]` in `punk.toml`, declared in
`src/Commands.punk`, and done in `rust/commands/`.
