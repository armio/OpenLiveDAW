# GPUI 0.2.2 notes for OpenLiveDAW

A cheat-sheet of the patterns `crates/oldaw-app` actually uses, each verified in this
repository (unit tests plus `scripts/ui-screenshot.sh`). GPUI source for reference:
`~/.cargo/registry/src/index.crates.io-*/gpui-0.2.2` (`src/` and `examples/`).

## Where things are

| File | Role |
|---|---|
| `main.rs` | CLI options, `create_engine()` (the ONE place an engine is built), window |
| `shell.rs` | Root view: chrome layout, UI tick, dialogs, toasts, banner, key bindings |
| `chrome.rs` | Top bar pieces, nav rail, transport bar |
| `model.rs`, `model/actions.rs` | `AppModel`: session mirror and every user action (no window needed, unit-tested) |
| `components.rs` | Button, Toggle, Chip, DialogFrame, ToastCard, BannerBar, card, stepper, choice ... |
| `theme.rs` | Every colour, size, spacing, radius and font token |
| `views/*.rs` | Meters, Tracks (`arrange.rs`: the arrange view, lanes with waveforms; `tracks.rs` keeps the selection maths), Session, Setup |
| `meter_layout.rs`, `timeline_layout.rs`, `arrange_layout.rs`, `gesture.rs`, `format.rs` | Pure maths and formatting, unit-tested |
| `waveform.rs` | `WaveformSource`: `FileWaveforms` (peak files of the real engine) and `SyntheticWaveforms` (demo) |
| `prefs.rs` | Per-machine preferences file (`OLDAW_CONFIG_DIR` overrides the folder) |
| `text_input.rs` | Single-line text field (IME aware) |
| `file_dialog.rs` | Platform open dialogs behind one function (stubbed in demo mode) |
| `demo_engine.rs` | In-memory `EngineControl` |

## Bootstrap

```rust
Application::new().with_assets(assets::Assets).run(move |cx: &mut App| {
    shell::bind_keys(cx);
    text_input::bind_keys(cx);
    cx.on_window_closed(|cx| if cx.windows().is_empty() { cx.quit() }).detach();
    cx.open_window(WindowOptions { window_min_size: Some(size(px(1024.), px(700.))), ..Default::default() },
        move |window, cx| { let model = cx.new(|_| AppModel::new(engine)); cx.new(|cx| Shell::new(model, window, cx)) });
});
```

`window.on_window_should_close(cx, |window, cx| -> bool)` vetoes closing (used to ask before
quitting while recording). `window.remove_window()` closes from code.

## Entities, notify, observe

- State lives in `Entity<T>` (`cx.new(|cx| T::new(cx))`). Read with `entity.read(cx)`, change
  with `entity.update(cx, |t, cx| { ...; cx.notify(); })`. Nothing redraws without `notify()`.
- A view that shows model data keeps `_observe: Subscription = cx.observe(&model, |_, _, cx| cx.notify())`.
  A dropped `Subscription` stops observing: store it or `.detach()` it.
- `cx.observe_in(&entity, window, |this, entity, window, cx| ...)` is the variant with a window
  (needed to move focus). `cx.subscribe_in(&entity, window, |this, entity, event, window, cx| ...)`
  receives events of an `EventEmitter`.
- Borrowing: `let model = self.model.read(cx)` borrows `cx` immutably. Helpers that only need
  `cx.listener(..)` must take `cx: &Context<Self>`, not `&mut`, or the borrow checker refuses.
  Inside closures clone the `Entity` first (`let e = self.model.clone(); let m = e.read(cx);`).
- `cx.listener(|this, event, window, cx| ...)` turns a method on the view into a click handler;
  `cx.processor(|this, range, window, cx| ...)` does the same for `uniform_list` rows.
- Async: `cx.spawn(async move |this, cx| { let v = task.await; this.update(cx, |view, cx| ...).ok(); }).detach()`.
  `cx.background_executor().spawn(future)` for work that needs no app access.

## The UI tick

`Shell::schedule_frame_tick` re-arms `window.on_next_frame(..)` every frame; a 250 ms timer is
the fallback when the platform delivers no frames. One tick = `AppModel::tick(now)`: drain
`poll_events`, read `status()`, `MeterBank::take` into one `MeterBallistics` per channel.
The model reports what changed (`TickOutcome`), and only then is anything notified:

- chrome pieces are `AnyView::from(entity).cached(StyleRefinement::default().size_full())`,
  so an un-notified piece reuses its previous paint;
- views that animate call `window.request_animation_frame()` in `render` (Meters and Tracks
  always); a hidden view is not rendered, so it stops;
- the clock is notified only when its text changes.

## Elements and styling

- `div()` + fluent style methods; sizes always from `theme` (`px(size::CONTROL_H)`).
- Pressed state: `.active(|style| style.bg(color::SURFACE_PRESSED))` on an element with an
  `.id(..)`. It shows in the same frame as the press. There is NO hover styling in this app.
- Selected state changes colours and the border colour only; the border is always there
  (`.border_2()`), transparent when unused, so the size never changes.
- Reusable pieces are `#[derive(IntoElement)]` structs with `impl RenderOnce`, or plain
  functions returning `Div` / `Stateful<Div>` (an element with an id).
- Conditional parts: `.when(cond, |d| d.child(..))`, `.children(option_or_iterator)`.
- Element ids must be unique among siblings: `("track-row", index)`.

## Clicks, nested targets, drags

- `.on_click(handler)` needs an `.id()`. It fires when press and release both land on the
  element. A child and its parent BOTH receive the click; call `cx.stop_propagation()` in the
  child's handler when the parent must not act (`views::act_inner`, the Edit button of a
  marker row).
- Raw events: `.on_mouse_down(MouseButton::Left, ..)`, `.on_mouse_move(..)` (only while the
  pointer is over the element), `.on_mouse_up(..)`, `.on_mouse_up_out(..)` (released outside:
  end the gesture there too). `event.pressed_button` on a move tells whether a drag is live.
- Drag threshold: `gesture::DragTracker` (`press` / `moved` / `release`). A press becomes a
  drag after `size::DRAG_THRESHOLD` px. Lists set a `swallow_click` flag while dragging and
  every row handler checks it, because the release of a drag still produces a click.
- `.occlude()` blocks the pointer for everything painted earlier, including ancestors: the
  dialog scrim uses it, so nothing under a dialog reacts, and taps on the dialog's own
  buttons leave the keyboard focus in its text field.

## Custom painting

```rust
canvas(
    move |bounds, _window, _cx| { /* prepaint: compute layout, store bounds for hit tests */ state },
    move |bounds, state, window, cx| { window.paint_layer(bounds, |window| { /* clipped */ }); },
).size_full()
```

- `window.paint_quad(fill(bounds, colour))`, or `quad(bounds, Corners::all(px(r)), bg, border_w, border_colour, BorderStyle::default())`.
- Text: `window.text_system().shape_line(text, px(size), &[TextRun {..}], None)`, then
  `line.paint(origin, line_height, window, cx)`; `line.width` measures. Helpers `paint_text`,
  `measure`, `fit_label` live in `views/meters.rs`.
- Data goes into the closures by value: copy small structs out of the model in `render`
  (`Strip`, `ArrangeData`). Never build one element per meter.
- Canvas geometry needed by event handlers (bounds, current scale) is shared through
  `Rc<Cell<..>>`, written in prepaint and read in the handlers.

## Lists and scrolling

- `uniform_list(id, count, cx.processor(|this, range, window, cx| rows))` builds only visible
  rows. Give every row `.w_full()` or it shrinks to its content.
- `.track_scroll(handle.clone())` with a `UniformListScrollHandle`; its
  `handle.0.borrow().base_handle` is a `ScrollHandle` with `offset()`, `max_offset()`,
  `bounds()` and `set_offset(point(px(0.), px(-y)))` (offsets are negative when scrolled).
  Page buttons and drag-to-scroll both use `set_offset`.
- Any element: `.id(..).overflow_y_scroll().track_scroll(&scroll_handle)`.
- A touchscreen sends no wheel events: every scrollable area needs page buttons.

## Actions, keys, focus

- `actions!(namespace, [PlayStop, ..])`, `cx.bind_keys([KeyBinding::new("space", PlayStop, Some("Shell"))])`,
  then on the root: `.key_context("Shell").track_focus(&focus_handle).on_action(cx.listener(..))`.
- Key bindings are matched along the whole focus path, ancestors included, so a text field
  must not sit under a context that binds printable keys (`space`, `m`). While a text dialog
  is open the shell switches its context to `"ShellEditing"`, which binds only Escape;
  typing "Drum mix" into the rename dialog is part of the screenshot checks.
- `window.focus(&handle)`; `handle.is_focused(window)`. Focus the field when a dialog opens
  and the shell's own handle when it closes (`Shell::sync_text_dialog`).
- `secondary-` in a key binding is cmd on macOS and ctrl elsewhere.

## Text input

`text_input::TextInput` (adapted from gpui's `examples/input.rs`): implements
`EntityInputHandler` (UTF-16 ranges, marked text for IME), a custom `Element` that registers
`window.handle_input(&focus, ElementInputHandler::new(bounds, entity), cx)` each frame, and
editing keys as actions in the `"TextInput"` context. Printable characters arrive through
`replace_text_in_range`, never through key bindings. It emits `Submitted` (Enter) and
`Cancelled` (Escape). The shell owns ONE instance shared by every text dialog;
`reset(text, placeholder, cx)` selects everything so typing replaces the old value.
There is no on-screen keyboard: on a keyboard-less touchscreen use the system one
(macOS: Accessibility Keyboard).

## Overlays

Dialogs, toasts and the banner are ordinary children of the shell root, added last so they
paint on top: the scrim is `absolute().inset_0().occlude()` with the card centred in it.
A new dialog is a `Dialog` variant in the model plus an arm in `Shell::render_dialog`.

## Assets

`impl AssetSource for Assets` serves `include_bytes!` SVGs; `svg().path("icons/x.svg")
.size(px(24.)).text_color(c)` renders them as alpha masks (the SVG's own colours are
ignored). New icon: add the file, the `Icon` variant, its `path()` arm and the `FILES` row.

## File dialogs

`cx.prompt_for_paths(PathPromptOptions { files, directories, multiple, prompt })` returns a
oneshot receiver. Use it only through `file_dialog::pick`, which answers with a fixed path
in demo mode and awaits the answer on the main thread (`cx.spawn`). "Open session" buttons
call `views::open_session(&model, cx)`; "Choose folder" is `Shell::choose_folder`. The
platform dialogs have never been run by the headless checks (Linux has no portal there):
what is verified is that one tap reaches `pick` (demo: the stub's answer is sent to the
engine).

## Moving takes

`SessionEvent::TakesMoved { starts }` (oldaw-core) is the only way a take changes its
timeline position; `Session::take_layout(mode)` computes the starts for a timeline mode.
Markers and regions inside a take move with it (`position_after_move`,
`range_after_move`). The engine stops playback, moves playhead and loop the same way and
clears a loop that is left without audio. The model asks first (`Dialog::MoveTakes`).

## Pitfalls met here

- `truncate()` adds an ellipsis only when the element has a definite width on the first
  measure pass. Inside nested flex rows cut by character count (`format::ellipsize`) or
  measure with `fit_label` in a canvas.
- `flex_wrap()` rows inside an auto-height card of a scroll container were measured with the
  wrong number of lines, leaving the card too tall. Use explicit rows there.
- Change other entities from event handlers, observers or the tick, not from `render`
  (the shell prepares the text field in an `observe_in` callback for this reason).
- An instant xdotool `click` can leave the pressed style stuck; the screenshot script
  presses, waits a few frames, then releases.
- Keep `gpui` on the default target dir: a cold build takes many minutes.

## The arrange view (`views/arrange.rs`)

- NOT a `uniform_list`: the view virtualises rows itself (`Geometry::visible_rows`),
  because header cells and lanes must scroll together and the lanes are painted. One
  `canvas` paints ruler, loop strip, lanes, clips, waveforms and the playhead; only the
  header cells of the visible rows are elements (absolutely positioned `div`s with real
  toggle buttons, so ARM / MUTE / SOLO keep their press states).
- One set of mouse handlers on the arrange box (`on_mouse_down` / `on_mouse_move` /
  `on_mouse_up` / `on_mouse_up_out`) dispatches by zone (`Geometry::zone_at`: ruler, loop
  strip, lanes). All decisions are pure functions or small state machines in
  `arrange_layout.rs` (`LoopDrag`, axis lock, follow modes (Off, Page, Continuous), scrub throttle): test them
  there, not through a window.
- A gesture that ends as a drag sets `swallow_click`, so the `on_click` of a child under
  the pointer (track name, toggle) does not fire as well.
- Commands from drags: preview in view state, ONE `EngineCommand` on release (scrub: at
  most one Locate per `SCRUB_INTERVAL`). The view remembers `AppModel::rejected_commands`
  when a scrub starts and stops sending once it changes, so a refusing engine produces one
  toast. After release the view draws `status.position` / `status.loop_range` again, so a
  refused command leaves no preview behind.
- Waveforms: `WaveformSource::waveform()` never blocks (it returns what is in memory and
  queues the rest). `service()` does the file reads; the view runs it every
  `SERVICE_INTERVAL` with `cx.background_executor().spawn(..)` from a `cx.spawn` loop and
  notifies when it reports new data. Paint asks `PeakPyramid::columns` for the visible
  part of visible clips only and caches the bars per clip (key: scale, scroll, clip
  length); `begin_frame` drops cache entries that were not used in the last paint.
- A text wider than its painted chip (slim meter numbers) needs its own backing quad:
  text painted over the gap between two quads is unreadable.

## Headless screenshots (Linux)

```
scripts/ui-screenshot.sh OUT.png [--size WxH] [--settle S] [--click X,Y] [--drag X1,Y1,X2,Y2]
                         [--key KEYSYM] [--type TEXT] [--wait S] [--shot FILE.png] [-- APP ARGS]
scripts/ui-screenshot.sh out.png --shot idle.png --click 300,188 --type "Drum mix" -- --demo --view tracks
```

It starts Xvfb, runs the app with `WAYLAND_DISPLAY` unset (gpui then uses X11) and
`VK_ICD_FILENAMES` / `VK_DRIVER_FILES` pointing at Mesa lavapipe
(`/usr/share/vulkan/icd.d/lvp_icd.json`), performs the actions in order and captures with
ImageMagick `import`. Demo flags that help: `--view NAME`, `--tracks N`, `--empty`,
`--no-session`, `--no-device`, `--demo-alerts`, `--window-size WxH`.
