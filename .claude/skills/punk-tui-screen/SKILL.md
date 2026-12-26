---
name: punk-tui-screen
description: Use when adding a screen, a key binding, an input, a timer or a background effect to a punk terminal app (platform "tui", the Elm architecture with Model, Msg, update, an Element view, subscriptions and Cmd).
---

# Add a screen or a key to a terminal app

A terminal app is the Elm architecture:
`main = { init = init, update = update, view = view, subscriptions = subscriptions }`,
with `update : Msg -> Model -> (Model, Cmd Msg)`, `view : Model -> Element Msg` and
`subscriptions : Model -> Sub Msg`. The app does no effects itself: it
returns `Cmd`s, and the platform answers with a `Msg`. Keys, pastes, the
terminal's size and timers reach `update` through `subscriptions`; clicks,
text and toggles of the view's inputs through their attributes.
`examples/library/src/Main.punk` and `examples/counter/src/Main.punk` are the
models.

## Steps

1. **Model.** Add what the screen needs to `Model`. For a new screen, add
   a field like `screen : Screen` with `type Screen = List | Detail Str`,
   and start it in `init` (a value, not a function).
2. **Msg.** Add a variant for each new input: `Pressed Tui.Key` for keys,
   `Loaded (Result Str Str)` for the result of an effect, `Tick Int` for a
   timer.
3. **subscriptions.** Listen for what the screen needs: `Sub.onKey Pressed`,
   `Sub.onPaste`, `Sub.onResize`, `Clock.every 1000 Tick`, combined with
   `Sub.batch [...]`. It is asked again after every update, so it can depend
   on the model (a timer only on the screen that shows it). A key that
   nothing listens to never reaches `update`.
4. **update.** Add branches:
   - keys: `Pressed (Char "d") -> ...`, `Pressed Enter`, `Pressed Esc`, `Pressed Up`, ...
   - results: `Loaded (Ok text) -> ...` and the `Err` case too
   - an effect: return it as the command, `(model, File.read path Loaded)`,
     or `Cmd.batch [...]`; `Cmd.after ms msg` for a one-off delay
   - work the platform has no command for (a scan, copying to a device):
     a host command or job, see the skill `punk-tui-host-command`
   Each branch returns `(newModel, cmd)`, with `Cmd.none` when there is
   nothing to do.
5. **view.** Draw from the model only, with `Element` (elm-ui's API;
   `import Platform.Element`, `Platform.Font`, `Platform.Border`, ...):
   `Element.column`/`Element.row` with `Element.width Element.fill`,
   `Element.el [Border.width 1, Border.title "Books"] ...` for a frame,
   `Element.scrollbarY` on a list and `Element.inView` on its selected line,
   `Element.table`/`Element.indexedTable` for aligned columns (with a pinned
   header when combined with `Element.scrollbarY`),
   `Element.inFront`, `behindContent`, `above`, `below`, `onLeft`, and
   `onRight` for overlays and anchored popups,
   `Font.color (Element.rgb255 0 205 0)`, `Element.wrappedRow` for tags
   or buttons that go on in a new line, `Border.widthEach` for a single
   line (a rule under a header), `Border.dashed`/`dotted`, and the weights
   (`Font.semiBold` and up draw bold). `Element.focused [Background.color ...]`
   on a button draws it that way instead of reversed while it has focus;
   unlike elm-ui, it also applies while something inside the element has
   focus (as CSS `:focus-within`), so it can mark a row around an input. Shadows, `Element.alpha`,
   `Element.pointer` and letter spacing only show in the browser, and a
   colour's alpha only as 0 (no colour) or opaque. `Element.link [] { url, label }`
   is underlined and takes focus; Enter hands an `https://` URL whose origin
   is under `[capabilities.links] allow` (or `mailto:` with `mailto = true`)
   to the program, through `App::on_link(links(), |url| ...)` in the host
   crate, and does nothing else. `Element.image` draws its `description`.
   Lengths are pixels: 8 px is a
   column, 16 px a row. Pick the screen with `case model.screen of`.
   Typed text is an `Input.text [Element.id "search"] { onChange = Searched, ... }`,
   focused with `Cmd.focus "search"`; its keys that are not text (Esc,
   Enter) come through `Events.onKey`. A button is `Input.button`, a
   checkbox `Input.checkbox`. `Input.multiline` takes several lines (Enter
   is a new line there, so submit with a button or a Ctrl key), and
   `Input.currentPassword`/`Input.newPassword` show dots unless `show`.
   Times on the wall come from `Time.here GotZone` (with `clock = true`)
   and `Time.toHour zone posix` etc.; the program that runs the app
   gives the zone (`.with_zone(&zone())` in `.punk/host/src/main.rs`,
   UTC without it). Tab moves the focus between them.
6. **Check.** Run the skill `punk-check-loop` until it is clean.
7. **Test.** Drive the app on ambit's sim terminal. Send keys, then assert
   on the rendered screen text. The generated simulator tests live in
   `.punk/host/tests/`. In the sim, `Time.here` answers UTC unless the test
   gives one (`app.with_zone(&Zone { offset: 60, eras: vec![] })`), so
   assert on UTC times or pass one. Run `punk test` from the project directory. Existing
   projects with a `tui/` host can use the same command.

## Rules

- A big app splits into modules next to `src/Main.punk` (`View.punk`,
  `Commands.punk`, `Theme.punk`), as in `examples/catalog`. Every module
  of the app may import `Platform.*` and calls it as `Main` does. Types
  `Main` exposes to the platform (`Model`, `Msg`) stay in `Main`; pass a
  sibling what it needs (`entryLine : Bool -> Entry -> Element msg`).
  `punk check` on any module checks the whole app (`punk check src/View.punk`
  checks through `src/Main.punk`).

- Write views with `Element`. The old `View` module was removed in v0.1.11
  (P601 says what each of its functions becomes).
- A key goes to the focused input first, then to `Events.onKey` of the
  focused element and its ancestors (stopping at the active `inFront` scope),
  then to `Sub.onKey`.
- A focusable `Element.inFront` overlay traps `Tab`/`BackTab` and makes
  background elements inert, restoring focus when closed. Unconsumed keys
  still reach `Sub.onKey`, so guard global shortcuts while a dialog is open.

- `update`, `view` and `subscriptions` are pure: no `!` functions in a
  terminal app.
- `File.read` and `File.list` reach only the app's folder.
- Terminals honour `NO_COLOR` (set and non-empty resets foreground and background colours while keeping bold, underline, dim, and reversed focus), so do not rely on colour alone.
- `compare` does not take `Str`. Sort by `Str.toUtf8` bytes.
