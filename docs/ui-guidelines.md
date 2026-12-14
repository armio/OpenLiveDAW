# OpenLiveDAW UI guidelines

OpenLiveDAW runs on a touchscreen at front-of-house: a dark venue, arm's length, often in a
hurry. On macOS a touchscreen is a single-pointer mouse (tap = click, drag = mouse drag), so
there is no hover, no right-click, no multi-touch and no modifier key.

These rules were derived with the **UI/UX Pro Max** skill (`.claude/skills/ui-ux-pro-max`,
`references/quick-reference.md` sections 1, 2, 5, 6, 8, 9). The skill's rule ids are given in
brackets. Tokens live in `crates/oldaw-app/src/theme.rs`; GPUI patterns are in
`docs/dev/gpui-notes.md`.

## Rules

| # | Rule | Skill rule ids |
|---|---|---|
| P1 | Every action is a single tap on a visible, labelled control. Never require hover, right-click, double-click, long-press, pinch or a modifier key. Keyboard shortcuts are accelerators only. | hover-vs-tap, gesture-alternative |
| P2 | Hit targets are at least 48 x 48 px with at least 8 px between neighbours (12 px standard). If a glyph is smaller, enlarge the hit area, not the glyph. | touch-target-size, touch-spacing, no-precision-required |
| P3 | Every tappable element shows a pressed state within one frame, and a selected state that does not change its size. | press-feedback, state-clarity |
| P4 | A drag (pan the timeline, scroll a list) starts only after about 6 px of travel, and every drag has a button: page up / page down for lists, zoom and Fit for the time axis, previous / next marker, Loop start / Loop end for the loop strip, the marker list for the playhead. | drag-threshold, dragging-alternative |
| P5 | State is never color alone. Recording = red indicator AND the word REC AND a running timer; clipping = the word CLIP; alerts = icon and text; choices = radio or checkbox glyph. **Exception, at the owner's request: the ARM / MUTE / SOLO buttons** show their state by fill alone (filled versus outlined, see "Track toggles" below); under the meter strips the armed state is still the filled "R" badge. | color-not-only |
| P6 | Nothing irreversible happens on one accidental tap. Stopping a recording asks, with "Keep recording" as the default and the red "Stop recording" set apart. RECORD LOCK disables Stop and every stopping shortcut. Reversible actions (marker, arm, rename, track color, delete marker) apply at once and offer Undo in a toast. | confirmation-dialogs, undo-support, destructive-emphasis |
| P7 | Critical alerts are a persistent banner with icon, cause and next step, until acknowledged. Informational toasts leave after about 4 s and never take focus. | persistent-errors, error-clarity, toast-dismiss |
| P8 | One primary action per screen: RECORD is the only large solid red control outside a confirmation dialog. The small ARM buttons of armed tracks are also record red (owner's request): red means "this will be recorded". | primary-action |
| P9 | Lists over 50 rows are virtualized; a frame stays well under 16 ms with 128 meters moving. Animated areas are custom-painted, not built from one element per meter. | virtualize-lists, main-thread-budget |
| P10 | Numbers that change (timers, timecode, dB, disk time) use tabular figures of the UI font (`numeric()`, `tabular()`, `font::numbers()`), so their width never changes and nothing beside them moves. | number-tabular |

Also: navigation is a persistent rail of at most five destinations (today four: Meters, Tracks, Session, Setup), each icon + label, the
active one marked by the accent and a bar [persistent-nav, navigation-consistency,
nav-label-icon, nav-state-active, bottom-nav-limit, adaptive-navigation]; every view has an
empty state with the next step as a button [empty-states]; colors are semantic tokens
[color-semantic]; spacing comes from one scale [spacing-scale].

## Tokens (logical px)

| Group | Tokens |
|---|---|
| Sizes | hit_min 48 · control_h 56 · color swatch 64 high, at least 56 wide (color dialog 680 wide) · track color chip 40 in a 48 target · transport button 72 x 72 (RECORD 120 x 72) · nav item 80 x 64 · row_h 64 · top bar 72 · transport bar 104 · nav rail 88 · drag threshold 6 |
| Spacing | 4, 8, 12, 16, 24, 32, 48 (`space::S1` .. `S7`) |
| Radii | 8 controls · 12 cards and dialogs · pill for chips |
| Type | 13 caption (minimum anywhere) · 15 body · 17 label and row names · 19 heading (card titles) · 24 title (views, dialogs) · 30 secondary time (22 in a narrow window) · 56 primary time. Line height 1.45 for running text (`text::LEADING`, the window default), 1.25 for headings and labels that may wrap (`text::LEADING_TIGHT`). Weights by role (`theme::weight`): `CONTROL` medium for button labels, values and field captions; `NAME` semibold for the name of a row, card headings and note headlines; `STRONG` bold for titles, the clock and short all-caps state labels (ARM, CLIP, R). Light text on a dark background looks heavier than it is, so controls are not semibold |
| Fonts | Inter, bundled (`assets/fonts`, built by `scripts/build-fonts.py`, SIL Open Font License), so every computer and every screenshot shows the same text. `font::UI` (Inter) for everything up to 19 px, `font::DISPLAY` (Inter Display, Inter's cut for large sizes) from 22 px: the clock, the timecode, titles. `font::CAPS` (Inter Caps: Inter with 0.06 em between letters, since GPUI has no letter-spacing) for short words in capitals (ARM, MUTE, SOLO, CLIP, PLAYHEAD, the transport): capitals at small sizes clump together without the extra space. Buttons, toggles and chips pick it themselves for a label in capitals (`font::for_label`). The bundled files have a serifed capital I and a tailed lowercase l built in, so I, l and 1 never look alike. Numbers use `tnum` (`font::tabular()`). A label centered in a box of its own (button, chip, badge, header cell) takes its line height from `text::caps_line(size, box_height)`: the line fills the box and the baseline lands on the pixel grid, so capitals and figures sit in the middle instead of being rounded up. Canvas text goes through `paint_text`, which does the same. |

| Color | Value | Use |
|---|---|---|
| bg / surface / surface_raised / surface_sunken | #0F172A / #192134 / #232D45 / #0A0F1C | window, cards, controls, meter wells and timeline |
| border | #2A3550 | card and control outlines |
| text / text_muted / text_disabled | #F8FAFC / #94A3B8 / #64748B | |
| accent (on_accent #0F172A) | #38BDF8 | selection, focus ring, active nav item, primary button of a card or dialog |
| record (white text), record_live | #DC2626, #EF4444 | RECORD button; indicator while recording |
| play (dark text) | #22C55E | playing, success, pass |
| warning (dark text) / critical (white text) / info | #F59E0B / #DC2626 / #38BDF8 | |
| meter zones | #22C55E below -12 dBFS, #F59E0B to -3, #EF4444 above | RMS brighter inside the peak bar, 2 px hold line |
| meter_clip (white text) | #DC2626 (4.83:1) | IN CLIP / OUT CLIP block; slim strips add "Next CLIP" in the Meters header |

The accent is sky blue, not the skill palette's purple: purple is a console channel color
and red must stay unique to RECORD. Track colors come from the session; text on a track
color uses `Rgb::readable_text()`. Motion: none beyond instant press feedback.

Window: minimum 1024 x 700, designed for 1440 x 900, must work at 1920 x 1080. Below 1280 px
wide the compact layouts apply (`size::COMPACT_BELOW_W`).

## Patterns to reuse

- **Dialog**: centered card over a 60 % black scrim, title 22, body 15, buttons 56 high and at
  least 140 wide. Scrim tap and Escape are the safe choice. The safe button is on the right;
  a destructive one is red and on the far left.
- **Text entry**: always the text dialog (one 56 px field, [Cancel] [Done]); in a view a value
  that can be edited is a `field_button` that opens it.
- **A value with a few fixed choices** (the session's timecode frame rate) is also a `field_button`; it opens a dialog with one full-width `choice` per value, the current one marked "(current)", and a tap applies it, closes the dialog and confirms with a toast once the engine has echoed the edit. In the New session dialog the same value is a stepper, and the last choice is stored in `preferences.txt` as the default for the next new session.
- **A choice that could also change what is already there** (Setup, Timeline mode): the two modes are `choice` buttons with one line of helper text that says what each means ("Sequential: takes follow each other. Time of day: takes sit at the clock time they were recorded."). When the session has takes that are not where the tapped mode would put them, the tap opens a dialog with two large buttons, "Only new takes" (left) and "Move existing takes" (right, accent); scrim and Escape change nothing at all. The result is one toast after the engine has echoed it, with the count ("Time of day: 2 takes moved to the clock time of recording.") and, when takes overlap by the clock, that they were placed right after the take before. If the takes stay, a line under the choice says so and how to move them later (tap the mode again). Never while recording.
- **A button with the same label does the same thing everywhere**: "Open session" in the empty state of Meters and Tracks opens the file dialog (and shows the Session view), exactly like "Open session" in the Session view; all of them call `views::open_session`. A button that only navigates to a view with an identical button costs a second tap.
- **Color picker** (Track color): the color chip of a track row in the Tracks view (the
  track number on the track color, a 40 px chip in a 48 px target, with a small chevron
  that marks it as a button) opens a dialog with 24 swatches in a 6 x 4 grid, 64 px high,
  about 90 px wide (never under 56), 8 px apart; it fits a 1024 x 700 window without
  scrolling. The palette is 11 hues in two tones plus two grays: rows 1 and 3 hold the
  bright tones (Red, Orange, Amber, Yellow, Lime, Green / Aqua, Cyan, Sky, Purple, Pink,
  Silver), rows 2 and 4 the deeper tone of each, right under it (Crimson, Rust, Bronze,
  Mustard, Olive, Forest / Teal, Ocean, Blue, Violet, Magenta, Gray). It lives in the app
  (`TRACK_COLORS`) and contains the session format's default palette and the neutral gray
  with their exact RGB, so automatically colored tracks show as selected; the core
  palette for new sessions is unchanged. Every swatch is at least 3:1 against BG, SURFACE
  and SURFACE_RAISED and carries the NAME of its color (one short word) in
  `Rgb::readable_text()` at 4.5:1 or more (unit-tested), so nobody has to tell hues apart.
  The current color is marked by the white ring ONLY, at the owner's request (no "Current"
  word, no tick: the ring plus the name in the toast is enough); with several tracks of
  different colors nothing is ringed. A tap applies (`TrackColorChanged`, locked),
  closes the dialog and shows a toast with Undo ("Kick 2 color: Teal", "3 tracks colored
  Purple") that restores the previous color and lock;
  no confirmation, because it is reversible. In select mode the "Color" button opens the
  same dialog for all picked tracks: one edit per track, ONE Undo for all. A red track is
  not an armed track: armed is the red ARM button (the "R" badge under a meter strip), the
  color chip only ever shows the track number. [touch-target-size, touch-spacing, color-not-only,
  color-accessible-pairs, undo-support, success-feedback, escape-routes]
- **Error prevention beside the choice** (Setup, Sample rate): when a choice cannot work,
  say so in persistent helper text under the choices BEFORE the action button is tapped,
  not only in the alert after it was refused. The text states the situation ("Loopback
  Audio is running at 48 kHz, not 96 kHz."), the rule ("OpenLiveDAW does not change the
  sample rate of a device.") and every way out (choose that rate here, or change the device
  in Audio MIDI Setup / on the console and tap Refresh devices; what the open session needs).
  It has an icon and words, stays as long as it is true, goes away when the choice is
  valid, and the action button stays enabled. A one-line flag in the tapped list row points
  to it when it may be below the fold. Use `helper_note`. [input-helper-text,
  error-placement, error-clarity, error-recovery, persistent-errors, error-clears-on-fix,
  submit-not-pre-disabled, color-not-only]
- **Live facts apart from capabilities** (Setup, device rows): what a device is doing now is
  a labelled chip ("Now 48 kHz"), what it could do is muted text ("can run at 44.1 / 48 /
  96 kHz"), and the default of a choice follows the live fact (the rate the device is
  running at is pre-selected and marked "· now"). Names that identify something are shown in
  full and wrap instead of being cut ("Loopback Audio" / "Loopback Audio 2"). Facts that can
  change outside the app are re-read when the view is entered and have a visible Refresh
  button that confirms with a toast. [truncation-strategy, field-grouping,
  success-feedback, redundant-entry]
- **Lists**: 64 px rows, `uniform_list`, page buttons beside or above, drag-to-scroll with the
  threshold. A control inside a tappable row stops the tap from reaching the row.
- **Track toggles** (ARM / MUTE / SOLO in the Tracks row header, their read-only twins in select mode, the ARM toggle of the Meters detail strip): all three are the same size with ONE centered word that never changes (no badge, no second line, no "ON"). Off = neutral outline with muted text. On = the whole button filled: ARM record red with white text, MUTE amber (the warning color) with dark text, SOLO the accent with dark text. Filled versus outlined is the state cue; this is the owner's deliberate exception to P5. Targets stay 48 px high, the press feedback stays, and an armed ARM button stays red while it is disabled during a take.
- **Arrange view (Tracks)**: one row per track = header cell (color chip with the number,
  name, ARM / MUTE / SOLO, meter) + lane (clips with waveforms) on ONE time scale; ruler (56 px) and
  loop strip (48 px) stay fixed above the lanes. Zones have one job each: tap or drag in the
  ruler moves the playhead (a tap in a lane too), drag in the loop strip draws or adjusts
  the loop (handles have 48 px hit areas), drag in the lanes pans (horizontal) or scrolls
  rows (vertical), locked to the dominant axis after the threshold. A drag shows a live
  preview and sends ONE command on release (a scrub sends Locate at most 20 times a second);
  what stays on screen afterwards is what the engine reports, never the preview. If the
  engine refuses, the explanation is one toast, not one per drag step. Row height and time
  zoom are steppers.
- **Follow** (Tracks) is one button that cycles Off, Page, Continuous and always spells the mode ("Follow: Page"): Page turns the page when the playhead passes 90 % of the lanes, Continuous holds the playhead at four fifths of the lanes, so most of the view shows what was just played, and moves the waveforms under it (the view stays at 0 until the playhead gets there).
  Following only acts while playing or recording and when zoomed in (at Fit everything is on screen); panning by hand shows "Follow: Off" until the button is tapped, and the chosen mode is stored in `preferences.txt` (default Page).
- **Per-machine view settings** (meter strip width, row height, follow mode) are steppers or cycle buttons whose value is
  stored in `preferences.txt` in the platform config directory, never in the session.
- **A header bar that does not fit** wraps into a second row or shortens labels below
  1280 px; it never shrinks targets. A status text that matters (device, disk time) gets the
  width of its longest value instead of being cut with an ellipsis.
- **Slim meters**: below 40 px strip width the name under a strip is dropped and below the
  number's own width only every 2nd / 4th / 8th strip is numbered; the detail strip names
  the tapped meter. A legend line explains peak, RMS, hold and IN / OUT CLIP.
- **Clip warnings say where they came from** ("red with context: the number in a colored
  chip, the verb on the button, the origin in the warning"): IN CLIP is an overloaded input,
  OUT CLIP an overloaded playback output (only from output meter data); each clears on its
  own ("Clear IN clip", "Clear OUT clip" in the detail strip) and the Meters header has
  "Clear clips (n)" for all. A tap on a strip only selects it: it never clears a warning.
  The block is `METER_CLIP` (#DC2626, white text 4.83:1) and spells IN CLIP / OUT CLIP
  where it fits (IN / OUT on slimmer strips). Below 64 px strip width the header adds
  "Next CLIP" (48 px), which selects the next warning; the view follows it to its page.
- **What RECORD will do, before and during the take**: a fixed-width summary beside
  RECORD (so RECORD never moves) says "48/48 ready" or, with a warning icon, "32/48 ready ·
  No input: 33–48" before the tap, and "32 files recording · 16 armed not recorded" during
  the take. RECORD still starts at once; the take-end toast gives the real file count and
  a "Files" button that opens the take in Session, where the tracks without input are
  listed.
- **A check result belongs to the setup it checked** (Setup, Pre-flight): the result keeps
  session, recording folder, device, sample rate, inputs and armed tracks; when any of them
  changes the card says "Out of date: check again" with the reasons, dims the old rows and
  makes "Check again" the accent button.
- **Bulk changes keep their scope**: "Disarm all" is never shortened; Arm all, Disarm all
  and Select sit on the left of the Tracks bar, view settings (zoom, rows, follow, loop) in
  a "View & loop" panel whose open / closed state is stored in `preferences.txt`. A bulk
  change always offers Undo, which restores exactly the tracks it changed.
- **Exports never replace work**: a default destination that exists gets a free name
  ("Show-2.aaf"); an AAF that leaves material out is reported as "Partial AAF" (a warning
  with the missing files) and stays visible in the Session export card ("Last export: partial")
  until the next export. Session audio files are never touched.
- **Recovered takes** show "Recovered 47/48" in the take list; the file list puts the
  missing files first. The restore toast names the take and its count and opens it ("Files").
  The take list and the file list are Tab stops (Tab / Shift-Tab) with the accent focus
  ring; Up / Down choose a take, Page Up / Page Down scroll the files.
- **PLAY and the space bar** start from the same place (the loop or the last take when the
  playhead rests at the end of the session). While recording, the space bar only explains.
- **Choices**: `choice` (radio glyph) for one of several, `check_option` (checkbox glyph) for
  on / off, `stepper` (minus, value, plus) for numbers. No sliders, no drop-downs.
- **Toasts** appear above the transport bar, so they cover the bottom edge of a view: keep
  controls that are needed right after an action away from there.
- **Engine access**: only through `AppModel` methods, which send `EngineCommand`s. The mirror
  session changes when the engine echoes the edit, never directly.

## Pre-merge checklist for UI changes

- [ ] Every new control is at least 48 x 48 px, 8 px from its neighbours, labelled, and
      reachable with one tap. Nothing depends on hover, right-click or a modifier key.
- [ ] Pressed and selected states are visible and do not resize anything.
- [ ] No state is carried by color alone (icon, word or glyph as well); the only exception is the fill of ARM / MUTE / SOLO.
- [ ] Any drag has the 6 px threshold and a button that does the same thing.
- [ ] Destructive or irreversible actions confirm; reversible ones offer Undo in a toast.
      Nothing new can stop a recording with one tap or one key, and RECORD LOCK still wins.
- [ ] No literal colors, sizes, weights or fonts in views: tokens from `theme.rs` only. Text is at
      least 13 px; changing numbers use `numeric()` or `tabular()` (painted text: `font::numbers()`).
- [ ] Long names end in "…" (`one_line()`, or `line_clamp(1)` + `text_ellipsis()`; `truncate()`
      does not ellipsize in a flex row). Ranges use an en dash ("1–6 of 48", "04:08 – 10:59").
- [ ] No new solid red control outside a confirmation dialog (RECORD and armed ARM buttons are the red ones).
- [ ] Messages are in the operator's words (kHz, "did not close properly"), never the
      program's (Hz counts, journal, engine), and say what to do next.
- [ ] The view has an empty state (`--no-session`, `--no-device`).
- [ ] Per-frame work stays small: long lists are virtualized, animated data is painted in a
      `canvas`, and a view asks for animation frames only while something moves.
- [ ] Logic that needs no window (layout maths, selection, formatting, model actions) has
      unit tests.
- [ ] Screenshots at 1440 x 900 and 1024 x 700 were taken with `scripts/ui-screenshot.sh`
      and looked at: no overlaps, no clipped text, readable contrast.
- [ ] `cargo fmt`, `cargo clippy -p oldaw-app --all-targets -- -D warnings` and
      `cargo test -p oldaw-app` pass. The app still runs with `--demo`.
