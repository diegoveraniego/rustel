# Studio design system

This document maps the Studio terminal interface: every component that
Studio draws, and every interaction pattern that it follows. It is the
reference for every change to the interface of `rustel-studio`.

Contents:

1. Purpose and rules
2. Screen layout
3. Foundations
4. Components
5. Interaction patterns
6. Duplication map
7. How to add or change UI

## 1. Purpose and rules

Each entry in this document names the module that draws a component and
the module that owns its state. The names are the names that the code
uses. A function or a type in code format is the owner of that rule.

Use this document before you change the interface:

1. Find the component or the pattern that does what you need.
2. Reuse it as it is. Call its owner. Do not copy its code.
3. If it does not do enough, extend the owner. Keep its look and its keys
   for the current callers.
4. If no entry fits, propose a new component in the pull request. Say why
   no listed component fits. Add the new entry to this document in the same
   pull request.

The maintainers refuse these changes:

- A new component that duplicates a listed component.
- A new key, a new hint wording or a new confirm flow for a job that a
  listed pattern already does.
- A colour value in drawing code. Colours come from the `Theme` tokens.
- A feature that does not work with Vim editor keys on.

The user guide, `docs/studio.md`, describes the same surfaces from the
musician's side. Keep the two documents in agreement. The code is the final
authority. If this document and the code disagree, correct this document in
the same pull request.

Terms used in this document:

| Term | Meaning |
| --- | --- |
| frame | The whole terminal screen that Studio draws once per tick. |
| region | A rectangle of the frame that `view/layout.rs` gives to one surface. |
| panel | A surface that can hold the keyboard. `view::PanelKind` lists them. |
| column | A panel docked at the left or right edge, such as the reference. |
| band | A panel docked along the top or bottom edge, such as the mixer. |
| sheet | A bordered surface that opens over the frame, such as Settings. |
| popup | A small sheet that opens at a point, such as the quick action. |
| chip | A short label with its own colour in the header, the strip or the footer. |
| hint line | A row of key hints joined by ` · `, such as `↑↓ move · Esc closes`. |
| status line | The footer row that says what Studio is doing. |
| toast | A one-row confirmation that shows over the frame for 1.4 s. |

## 2. Screen layout

`view::render` composes the frame. `view/layout.rs` computes every region
from the frame size and the open panels. The same regions serve drawing and
pointer hit tests, so a surface takes clicks exactly where it is drawn.

The diagram shows the frame with many regions open. It is not to scale. The
outer border marks the terminal edge. Studio does not draw it.

```text
+------------------------------------------------------------------------------+
|  File  Edit  Scene  Transport  View  Options  Help                           |  menu bar
| ◉ rustel STOPPED  ✓ ready   120.0 bpm · 0.50 cps · cycle 0.00  set ▸ first · |  header
| ──────────────────────────────────────────────────────────────────────────── |  beat line
|  1 first │ 2 drums ● │▶3 bass                                                |  scene strip
|---------+-------------------------------+-----+--------+---------------------|
| myset   │  1 $: s("bd sd")              │mini │ knobs  │ ref  samp  chord ... |  set panel,
|▸ 1 first│  2   .lpf(800)                │map  │ column │ search:              |  editor pane,
|  2 drums│  3                            │     │        │ 1013 functions · ... |  minimap,
|         │                               │     │        │  almostAlways  ...   |  knobs column,
|         │        editor pane            │     │        │                      |  reference column
|---------+-------------------------------+-----+--------+---------------------|
| ── mixer ──▶ master gain 0.0 dB ──────────────────────────────────────────── |  mixer band
|  master   orbit 1   ⌁ no midi                                                |
|------------------------------------------------------------------------------|
| line 2: unknown sound "abcde"                                                |  notice rows
| ready - terminal paste and the internal clipboard are available   1,1  0.0dB |  status line
| ♪ no output  ⌁ no midi                MASTER ^⇧Up/^⇧Down    pk  --  LUFS --  |  footer chips
+------------------------------------------------------------------------------+
```

Regions from top to bottom, outside zen mode:

| Region | Drawn by | State owner | Shown when |
| --- | --- | --- | --- |
| menu bar | `menu::render_bar` | `App.menu`, `app/menu_bar.rs` | Options ▸ Menu bar is on and the frame has 6 rows or more |
| header | `view/header.rs` `Header` | `App::studio_chrome` in `app/render.rs` | Options ▸ Header is on and the frame has 3 rows or more |
| beat line | `view/beat_line.rs` `BeatLine` | `settings::BeatLineStyle` | the header shows, the setting is not `off`, and the frame has 8 rows or more |
| scene strip | `view/scene_strip.rs` `SceneStrip` | `app/scene_strip.rs` | the frame has 9 rows or more |
| strip rule | `view/scene_strip.rs` | layout only | two panes, no band at the top, 11 rows or more |
| pane title | `view/source.rs` `PaneTitle` | `app/panes.rs` | two panes and a body of 4 rows or more |
| editor pane | `view/source.rs` `EditorPane` | `editor::Editor` per scene | always |
| minimap | `minimap::MinimapView` | `Scene.minimap` | the minimap setting is on and the pane is 64 columns or wider |
| scrollbar | `view/source.rs` `Scrollbar` | `app/panes.rs` | the minimap is off and the pane is 20 columns or wider |
| set panel | `set_panel::SetPanelView` | `App.set_panel`, `app/sets.rs` | `^B` |
| visuals docks | `viz_panel::VizDockView` | `App.viz_docks`, `app/viz_panel.rs` | View ▸ Visuals 1 or 2 |
| knobs column | `knobs_panel::KnobsView` | `App.knobs_panel`, `app/knobs.rs` | View ▸ Knobs or `^⇧K` |
| outline column | `outline_panel::OutlineView` | `App.outline_panel`, `app/outline.rs` | View ▸ Score outline |
| reference column | `reference::ReferenceView` | `App.reference_panel`, `app/reference_panel.rs` | `^F`, `^D` or `^Space` |
| mixer band | `mixer_panel::MixerPanelView` | `App.mixer_panel`, `app/mixer.rs` | `F4` |
| log band | `log::LogPanelView` | `App.log_panel`, `app/log_panel.rs` | `⇧F9` docks the log |
| notice rows | `view/footer.rs` `Footer` | `App.errors`, `app/audio_advisory.rs`, `app/piano_mode.rs` | an error, an audio warning or recent piano notes |
| status line | `view/footer.rs` `Footer` | `App.status` | outside zen |
| footer chips | `view/footer.rs` `Footer`, `meter::MasterDock` | `App.master`, `app/device_picker.rs` | Options ▸ Footer is on |

The layout carves the body in this order:

1. Bands: the mixer at the outer edge, then the docked log, then the
   memory band, then the visuals bands. A band needs 8 body rows to remain.
2. Columns: the visuals columns, then the set panel. Each pane keeps at
   least 40 columns beside the set panel.
3. The reference column takes 38 percent of the width, from 36 to 72
   columns. If a pane would have fewer than 50 columns, the reference lies
   over the rightmost pane.
4. The outline column, then the knobs column, next to the score.
5. The editor panes share the rest.

Sheets and popups do not take a region. They open over the frame. The
paint order, back to front, is:

1. `view::render`: the log sheet, the jobs sheet, the export sheet,
   Settings, the devices sheet, the theme picker.
2. `view::render`: the reference when it was raised last, the file picker,
   the visuals add sheet, the toast.
3. `app/render.rs`: the theme editor, the menu dropdowns, the popups, the
   remote-control sheet.
4. `app/render.rs`: the keyboard help, last.

### 2.1 Zen mode

`^K` or `F11` turns zen on for the current session. Zen removes the menu
bar, the header, the strip, the footer, the minimap, the set panel column,
the knobs column and the outline column. The panes take the whole frame.

- The reference lies over the right side of the score.
- The mixer opens as a band over the score.
- The set panel opens as a sheet.
- Piano mode uses the last row of the frame.
- `Esc` closes a band or a sheet that zen lays over the score.

### 2.2 Small terminals

Studio has no "terminal too small" screen. Each region shrinks to zero rows
or zero columns. At 24 by 8 the frame keeps the menu bar, the header, the
score and the footer:

```text
  File  Edit  Scene  Tra
 ◉ rustel STOPPED  ✓ rea
  1 $: s("bd")
  2


 ready - terminal… 1,1
 ♪ no output
```

Use these rules:

- A surface that does not fit draws nothing. Its geometry function returns
  `None`.
- A menu row whose sheet does not fit is disabled. The fields `help_fits`
  and `settings_fits` of `menu::MenuContext` carry this.
- A sheet that holds the keyboard and cannot draw must say so. The theme
  editor writes `theme editor open - more room needed; Esc goes back to the
  themes` on the first row. The other sheets draw nothing today. Section 6
  lists this.

## 3. Foundations

### 3.1 Colour tokens

Every colour comes from the active `theme::Theme`. A theme file can change
every token, so drawing code never writes a colour value. The table gives
the role of each token.

| Token | Role |
| --- | --- |
| `background` | Ground of the editor pane and the docked columns and bands. |
| `surface` | Ground of the menu bar, header, strip, footer and reference column. |
| `overlay` | Ground of every sheet and popup. |
| `foreground` | Text that the reader must read. |
| `muted` | Hints, labels, inactive tabs, line numbers, disabled menu rows. |
| `rule` | Borders, rules, separators, scrollbar tracks. |
| `accent` | Sheet titles, the active tab, chips, the current item. |
| `ok` | Playing, ready, success, a live device. |
| `warn` | Loading, dirty, a warning, an armed action. |
| `error` | Errors, refused updates, an orphan bracket, a recording. |
| `selection`, `selection_text` | The selected row and the selected text. |
| `mini` | Mini-notation spans, the prebake colour. |
| `event`, `event_inactive`, `playhead`, `grid` | The visualizers. |
| `minimap`, `minimap_viewport` | The minimap ground and its viewport band. |
| `syntax.*` | Score text: `text`, `comment`, `string`, `number`, `punctuation`, `keyword`, `function`. |
| `meter.*` | Level meters: `low`, `mid`, `high`, `peak`, `track`, `fader`. |

Optional tokens fall back to another token:

| Token | Falls back to |
| --- | --- |
| `caret` | `foreground` |
| `replay` | `warn` |
| `bracket` | `accent` |
| `slider_fill` | the current line, then `background` |
| `current_line` | no band |

Derived colours are methods on `Theme`. Call them. Do not mix colours of
your own.

| Method | Use |
| --- | --- |
| `fill_text()` | Text on a filled chip or a filled tab. |
| `pane_colour(index)` | The colour of pane 0 or pane 1, its tab and its title. |
| `replay_colour()` | A replay tab. |
| `label_colour(name)` | A steady colour for a name, such as a log source. |
| `engine(native)` | Native code versus script code in the outline and the memory breakdown. |
| `caret_line_fill()` | The caret line flash. |
| `bracket_style(...)` | Bracket marks. |

`theme::mix`, `theme::wash` and `theme::legible_against_floor` blend two
theme colours. Use them for tints, such as a held tab or a meter trough.

### 3.2 Text styles

| Style | Use |
| --- | --- |
| BOLD | Sheet titles, the active tab, the selected row, chips, the transport word. |
| DIM | Scene numbers on the strip, resolved log lines, the language tag in the header. |
| REVERSED | A drawn caret in a text field, the `normal` evaluation flash. |
| UNDERLINED | Menu mnemonics, lint errors, the loading line, sounding events with the `underline` mark. |
| ITALIC | Shipped sources in Settings, `also:` rows in the reference, empty-list notes in the devices sheet. |
| CROSSED_OUT | A tempo call that an outside clock overrides. |

### 3.3 Borders and rules

| Element | Glyphs | Style | Owner |
| --- | --- | --- | --- |
| sheet border | `╭ ╮ ╰ ╯ ─ │` | `rule` on `overlay` | `view::draw_sheet` |
| menu dropdown border | `╭ ╮ ╰ ╯ ─ │` | `muted` on `surface` | `view::draw_border` |
| group box in a sheet | `┌ ┐ ├ ┤ └ ┘ ─ │` | `muted`, title in `accent` | `settings/view.rs` `draw_group_border` |
| column rule | `│` | `rule` | each column's view |
| band rule with title | `── mixer ──▶ …` | `rule`, title in `accent` | `mixer_panel.rs`, `viz_panel/column.rs` |
| menu separator | `├───┤`, `├─ Language ─┤` | `muted` on `surface` | `menu::render_dropdowns` |

### 3.4 Spacing

- A sheet keeps one border cell and one space at each side. Content starts
  at `x + 2` and has `width - 4` columns.
- A sheet title sits on the top border at `x + 2`, with one space on each
  side.
- A sheet's hint line sits on the last row inside the border,
  `bottom - 2`.
- Header chips have 3 spaces between them.
- Hint segments are joined by ` · `: a space, a middle dot, a space.
- A list row that can be selected starts with a 2-cell marker column:
  `▸ ` on the selected row, two spaces on the others.

### 3.5 Glyphs

Studio draws decorative glyphs that a console font can lack.
`terminal::stand_in_char` holds one stand-in for each glyph. Each stand-in
is one cell wide, so the columns stay aligned.

- `terminal::symbol(glyph)` returns the glyph or its stand-in. Use it at a
  drawing site that spells one glyph.
- `terminal::safe_text(text)` does the same for a whole sentence.
- `terminal::sanitize_buffer` applies the table to every cell of the
  finished frame, as the last step of `app/render.rs`.

Add a stand-in to `stand_in_char` when you add a decorative glyph.

| Glyph | Meaning | Stand-in |
| --- | --- | --- |
| `▸` | selected row, submenu, closed fold, set separator in the header | `>` |
| `▾` | open fold | `v` |
| `▶` | playing scene | `>` |
| `▷` | replay tab | `>` |
| `»` | launch armed or counting down | `>` |
| `●` | unsaved edits, REC, a chosen radio | `·` |
| `○` | an unchosen radio, a take notice | `o` |
| `◉`, `●` | the logo dot: idle, beat | `o`, `·` |
| `✓` | ready, a ticked menu row, valid | `+` |
| `✗` | problems, an error | `x` |
| `⚠` | a warning, failed sounds | `!` |
| `◐` | loading sounds | `o` |
| `⚙` | prebake | `*` |
| `⟲` | the scene rewinds on play | `<` |
| `⇄` | an outside clock | `~` |
| `⇣` | a download or an export | `v` |
| `♪`, `♩` | output and input device | `~` |
| `⌁` | MIDI | `~` |
| `▣` | pads | `#` |
| `⠋ ⠙ ⠸ ⠴` | spinner frames | `*` |
| `▮`, `▯` | lit and unlit orbit meter cells | `|`, none |
| `▏` | drawn caret in a text field, meter hold mark | `|` |
| `◆` | the colour painter's cursor | `*` |
| `…` | text that does not fit | none |
| `█ ░ ▓` | bars and progress | none |
| `⣿` and other Braille cells | scopes, minimap, sample waves | none |

### 3.6 Truncation

Text that does not fit loses characters, never a column. Measure text in
display cells with `unicode_width`. Do not count bytes or `char` values. A
wide character takes two cells.

| Rule | Owner | Use |
| --- | --- | --- |
| Keep the start, end with `…` | `view::ellipsize` | names, values, messages, labels |
| Keep the end, start with `…` | `view::ellipsize_front` | paths, where the file name matters |
| Keep the start, cut at a word, end with `…` | `reference/text.rs` `elide` | prose summaries in the reference |
| Keep the first and last path segments | `app/sets.rs` `elided_path` | paths in the status line |
| Keep whole segments | `view::draw_hint_line` | hint lines |
| Keep graphemes, end with `…`, pad to the column | `set_panel.rs` `fit_tape_label` | tape names in the set panel |

`ellipsize` and `ellipsize_front` return an empty string for zero cells.

### 3.7 Motion

| Motion | Owner | Timing |
| --- | --- | --- |
| toast | `App::toast`, `view/footer.rs` `render_toast` | 1.4 s |
| focus landing flash | `app/focus.rs` | 300 ms |
| evaluation flash | `app/evaluation_flash.rs`, `view/eval_effects.rs` | one pulse on success, two on failure |
| logo dot beat and busy pulse | `view/header.rs` `beat_pulse`, `busy_pulse` | the beat, 200 ms breaths |
| spinner | `jobs::jobs_mark_at` | 120 ms per frame, `⇣` when animation is off |
| loading line | `view/header.rs` `draw_loading_line` | shows after 250 ms, words after 1.5 s |
| take notice | `app/recording.rs` | 8 s |

The animation setting stops decorative motion. A spinner then shows its
still glyph.

## 4. Components

Each entry gives the owner, a diagram, the states, the keys and the mouse,
and where Studio uses the component. "Owner" is the function or type that
draws it. "State" is the type or the `App` field that holds what it shows.

### 4.1 Building blocks

These owners in `view.rs` are the base of every other surface. Call them.
Do not write a copy.

#### Sheet frame

Owner: `view::draw_sheet`, `view::draw_sheet_title`, `view::draw_border`.

`draw_sheet` clears an area to the `overlay` ground over text and terminal
images, then draws a rounded border in `rule`. `draw_sheet_title` writes the
title into the top border at `x + 2`, with one space on each side, in bold
`accent`. `draw_border` draws the border alone in a style that the caller
gives.

```text
╭─ export - first ───────────────────────────────╮
│ length   ● 16 cycles   ○ until silence          │
│ ...                                             │
│ Tab or click moves · ←/→ or typing changes · …  │
╰─────────────────────────────────────────────────╯
```

- Title variants: Settings and the theme editor put tabs in the border in
  place of a title. The log and the memory breakdown write their title in
  bold `muted`.
- Too small: a border needs 2 by 2 cells. Each sheet's geometry function
  sets its own minimum and returns `None` below it.
- Sheets that use it: Settings, export, theme picker, theme editor, colour
  painter, save theme, devices, remote control, file picker, help, jobs,
  log, memory breakdown, visuals add sheet, set panel sheet.
- Popups that use it: quick action, slider precision, replay edit, knobs
  add list, knobs edit form.
- The menu dropdowns call `draw_border` with `muted` on `surface`.

#### Clearing

Owner: `view::clear_overlay`, `view::clear_surface`.

- `clear_overlay` resets every cell of an area, applies a style and covers
  the terminal images under it. Use it for every surface that opens over
  other surfaces.
- `clear_surface` does the same without the images. Use it for a surface
  that lets a theme picture show through, such as the header or a docked
  column, and for scratch buffers.

#### Hint line

Owner: `view::draw_hint_line`, separator `view::HINT_GAP`.

A hint line names the keys of the surface that holds the keyboard. It joins
segments with ` · ` in `muted`. A segment shows whole or not at all. The
first segment that does not fit ends the line, so put the most needed key
first. Modifier words take their compact labels through
`keybinds::shortcut_label`: `Ctrl+` becomes `^`, `Shift+` becomes `⇧`, and
`Alt+` becomes `⌥` on macOS.

```text
↑↓ move · → or Enter opens · Esc closes · tag:… filters
```

At 30 columns the same hint reads `↑↓ move · → or Enter opens`.

- Segment grammar: `<key> <verb>`, such as `Enter renders` or `e top/bottom`.
  No colon. See 5.12 for the words.
- A hint built as one string can pass `text.split(HINT_GAP)`.
- Sheets that use it: the export form, Settings, the about page, the theme
  editor, devices, remote control, file picker, jobs, log, visuals add
  sheet.
- Panels that use it: the reference column, mixer, set panel, knobs,
  outline.

#### Ellipsis

Owner: `view::ellipsize`, `view::ellipsize_front`. See 3.6.

#### Selected row

There is no shared owner yet. Section 6 lists the variants. New lists use
this form, which the file picker and the visuals add sheet draw:

```text
▸ my-set                                3 scenes     selection_text on selection, BOLD
  other                                 1 score      foreground
```

- The marker column is 2 cells: `terminal::symbol("▸")` and a space, or two
  spaces.
- The selected row fills the whole list width with `selection`.
- A list that has the keyboard shows the marker. The selection colour
  stays when the list loses the keyboard only where the list says what is
  open, such as the set panel.

### 4.2 Menu bar and dropdowns

Owner: `menu::render_bar`, `menu::render_dropdowns`, `menu::dropdown_rects`.
State: `App.menu` (`menu::MenuState`), rebuilt each frame by `App::menus`
in `app/menu_bar.rs` through `menu::menus(&MenuContext)`.

```text
  File  Edit  Scene  Transport  View  Options  Help
             ╭─────────────────────────────╮
             │▸ New scene                ^N│   highlighted: fill_text() on accent
             │  Duplicate scene    F3 / ^⇧N│   accelerator and its alias
             │  Save                       │   no default chord
             ├─────────────────────────────┤   separator
             │  Previous scene           F6│
             │  Rewind on play          ^⇧U│
             ├─ Language ──────────────────┤   named separator
             │ ✓Strudel                    │   toggle row that is on
             │  Mondo                      │
             ╰─────────────────────────────╯
```

The File menu shows the other row kinds: `New session    n in set panel` is
a disabled row in `muted`, and `Strudel patterns            ▸` is a closed
group.

- Titles: `File Edit Scene Transport View Options Help`, in this order. The
  first letter is the mnemonic. It is always underlined.
- The selected title has `fill_text()` on `accent`, BOLD.
- A row has four parts:
  1. a cursor column, `▸` on the highlighted row,
  2. a mark column, `✓` for a toggle that is on,
  3. the label, with its mnemonic underlined,
  4. a trailer: the accelerator from `Keybinds::hint`, or `▸` and `▾` for a
     group.
- A list longer than the frame scrolls. The position `n/len` overwrites the
  bottom border in `muted`.
- States: closed, bar focused with no dropdown, dropped, highlighted row,
  disabled row, open group.
- Keys: `F1` toggles the bar. `Down` or `Enter` drops the menu. A title letter
  drops that menu. `Up` and `Down` step and wrap, and they skip separators and
  disabled rows. `Home` and `End` go to the first and last row. `PgUp` and `PgDn`
  move a page. `Left` and `Right` move to the next menu, or close and open a
  group. `Enter` or a row's letter chooses it. `Esc` closes.
- A chosen action or toggle closes the menu. A group row only opens or
  closes the group.
- Ctrl, Alt and Super chords pass through to the chord table with the menu
  still open.
- Mouse: a press on a title drops it. A second press on the dropped title
  closes it. A press on a row chooses it. A press outside closes the menu
  and is consumed. The pointer moves the highlight.
- Vim: with Vim list keys on, `j k h l` move as the arrows do, so they are
  no longer mnemonics.

### 4.3 Header

Owner: `view/header.rs` `Header`. State: `view::StudioChrome`, built by
`App::studio_chrome` in `app/render.rs`.

```text
 ◉ rustel PLAYING  ✓ ready   ● REC 1:23 · 45 MB   » verse in 1.5   ⚠ 3   120.0 bpm · 0.50 cps · cycle 12.25    cpu 9% · mem 96.0MB · 60fps 1.2ms   myset ▸ intro · strudel ●
```

Chips, left to right. Each chip is followed by 3 spaces.

| Chip | Text | Colour |
| --- | --- | --- |
| logo | ` ◉ rustel ` | `accent` BOLD. The dot beats with the music and breathes `warn` while a job runs. |
| transport word | `PLAYING`, `STOPPED`, `STOPPING`, padded to 8 cells | `ok`, `muted`, `warn`, BOLD |
| go chip | `✓ ready`, `◐ loading 3/8`, `⚠ 1 sound failed`, `✗ 2 problems` | `view::GoState::color` |
| camera | `CAM`, `CAM ●`, `CAM !` and others | by state |
| REC | `● REC m:ss · N MB`, `● REC SAMPLE m:ss` | `error` BOLD |
| take notice | `○ take ended · {reason}` for 8 s | `muted` |
| clock | `⇄ 120.0`, `⇄ out` | `ok` when locked, `warn` when not |
| launch | `» verse in 1.5` | `warn` BOLD |
| export | `⇣ first 42% ▁▃▅▇` | `muted` |
| jobs | `⠋ pack cache 40%`, `⠋ 3 jobs` | `accent` |
| warnings | `⚠ 3` | `warn` |
| tempo or loading words | `120.0 bpm · 0.50 cps · cycle 0.00`, or `loading sounds · 3/8 · 37% · bd` | `muted`, `accent` |

The right block holds the counters and the scene name: `myset ▸ intro ·
strudel ●`. The name is `warn` when dirty, `mini` for a prebake and
`replay_colour()` for a replay. The language tag is `muted` and DIM.

- Narrow: the left chips never drop. They are cut at the right edge. The
  tempo takes at most half of the room that is left. The right block drops
  the language tag and the set name first. The counters need 100 columns.
- Loading line: after 250 ms of loading, the header row gets an underline
  in `header::loading_line_colour` that grows with the load. Without true
  colour it is a tint.
- Mouse: a click on the go chip opens the log. A click on the warnings
  badge opens the log. A click on the jobs chip opens the jobs sheet. A
  click on the counters opens the memory breakdown in the log.

### 4.4 Beat line

Owner: `view/beat_line.rs` `BeatLine`. State: `settings::BeatLineStyle`.

```text
────────────     at rest
━━━━━━━━━━━━     pulse
───━━━━─────     travel
▁▂▃▄▅▄▃▂▁▁▂▃     wave
```

Each cell is `mix(muted, accent, level)` on `surface`.

### 4.5 Scene strip

Owner: `view/scene_strip.rs` `SceneStrip`, `scene_strip_layout`,
`scene_strip_hits`. State: `App.strip_mode` (`view::SceneStripMode`), chips
from `App::scene_chips` in `app/scene_strip.rs` (`view::SceneChip`).

```text
 ‹2 ▶3 intro ♪c1/10 ● │ 4 drop ⟲ ✗ │»5 verse in 1.5 │⚙ prebake (global)  3›
```

- Chip text: marker, number, name, then badges. Markers: `▶` playing, `»`
  armed, `⚙` prebake, `▷` replay. Badges: `⟲` rewinds on play, `♪c1/10` the
  learnt pad, `●` unsaved, `✗` lint problems, `in 1.5` cycles to launch.
- The current chip uses `pane_style`: `fill_text()` on the pane colour,
  BOLD. A chip shown in the other pane has a dim fill of its colour. A
  playing chip elsewhere is `ok`. Other chips are `muted`. Numbers are DIM.
- Chips are never cut. The strip scrolls to keep the current chip in view
  and shows `‹N` and `N›` counters.
- Rename mode: the current chip shows the draft and `▏`. The right side
  shows `Enter renames · Esc cancels` in `warn`.
- Learn mode: the right side shows `hit a pad on your controller · Esc
  cancels` in `warn`.
- Keys: `^R` renames, `^L` learns a pad, `^[` and `^]` (or `F6` and `F7`)
  step, `Alt+1` to `Alt+9` select a numbered score. In rename mode, typing
  replaces the name, `Enter` keeps it and `Esc` cancels.
- Mouse: a press on a chip selects the scene. It never plays it.

### 4.6 Pane title

Owner: `view/source.rs` `PaneTitle`, with `pane_style` from
`view/scene_strip.rs`. Shown only in a split.

```text
 ▶ drums ●
```

The title and the scene chip use the same `pane_style`, so they always
match. Prefix: `⚙ ` prebake, `▷ ` replay, `▶ ` playing. A click focuses the
pane.

### 4.7 Editor pane

Owner: `view/source.rs` `EditorPane`. State: `editor::Editor` per scene,
decorations from `app/render.rs` (`view::Decorations`).

```text
  1 $: s("bd sd").gain(slider(0.5, 0, 1, 0.01))
  2   .lpf(800)
  3 ┊ ▁▂▃▅▇▅▃▂▁ inline visual
```

- Gutter: right-aligned line numbers and one space, 4 to 8 cells. The
  caret's line number is `accent`. The others are `muted`. With line
  numbers off, the gutter is one cell. Inline visual rows show `┊` in
  `rule`.
- Text: `syntax.*` colours per token.
- Marks, applied in this order, the last one on top:

| Mark | Style |
| --- | --- |
| mini-notation | `mini`, with `mini_fill` when the theme sets it |
| slider cover | `accent` on a tint of `accent`, BOLD |
| overridden tempo | `muted`, CROSSED_OUT |
| bracket pair | `Theme::bracket_style`, `error` for an orphan |
| sounding event | `Theme::event_mark` (`theme::MarkStyle`) |
| lint error | `error` underline, BOLD |
| selection | `selection_text` on `selection` |

- Wrapping: `^U`. A continued row keeps the line's indent plus 4 cells.
- There are no gutter marks for diagnostics. Lint shows as an underline in
  the text, `✗ line:col · message` in the status line and `✗ N problems` in
  the header.

### 4.8 Inline slider

Owner: `view/source.rs` `draw_slider_control`, `slider_track_span`. State:
`App.live_sliders`, `App.armed_slider` in `app/slider.rs`.

```text
$: s("bd").lpf(─────█──────────────(800, 100, 4000))
               |<---- 20 cells --->|
```

- The pill covers the widened `slider` name. The bracket and the numbers
  stay text.
- States: normal, armed by the arrow keys (`selection`), selected text
  under it.
- Keys: `Alt+Up` and `Alt+Down` change the value by its step. `Alt+Enter`
  arms the slider under the caret, or the nearest, as a click does, and
  brings the caret to it (in Vim, only in Normal): it is
  `BindAction::ArmSlider`, which keeps its Alt key until a chord is learnt.
  With the slider armed, `Left` and `Right` move one notch (`h` and `l` in
  Vim's Normal), Shift moves one step, `Up` and `Down` (`k` and `j`) arm the
  slider before or after it, wrapping at the ends, `Enter` opens the
  precision popup (`h` and `l` step there too, and `T` switches Hz travel
  between linear and log), `Esc` lets go. A held key's step doubles every
  three repeats, up to eight times. In Vim's Normal an armed slider takes
  every plain key, so no motion runs under it.
- Status: with the caret on a slider, the footer names `Alt+Up/Down` and the
  arm key. Armed, it shows the value and the keys, spelt for the mode: `0.5
  · h/l adjust · H/L 0.01 · k/j other sliders · Enter opens popup · Esc lets
  go`. During a drag it shows the value, the mouse resolution and the fine
  drag state instead.
- Mouse: a press moves the knob there and arms the slider. Drag moves it.
  Shift or Alt drag, or the fine lock, moves it at 0.1 speed. The wheel
  moves one notch.
- `view::draw_slider_control` also draws the generator controls in the
  reference.

### 4.9 Scrollbars and minimap

| Part | Owner | Look |
| --- | --- | --- |
| vertical scrollbar | `view/source.rs` `Scrollbar` | `┃` handle in `muted`, `│` track in `rule` |
| horizontal scrollbar | `view/source.rs` `HorizontalScrollbar` | `─` with the handle in `muted`, the track in `rule` |
| minimap | `minimap::MinimapView` | Braille cells in token colours, `minimap_viewport` band |
| replay timeline bar | `replay.rs` `TimelineView` | `━` thumb in the replay colour, `─` track |
| reference code scrollbar | `reference/view.rs` | `┃` in `muted`, `│` in `rule` |

Mouse: a press on a scrollbar or the minimap moves the view there. Drag
moves it.

### 4.10 Flashes and landing marks

| Mark | Owner | When |
| --- | --- | --- |
| evaluation flash | `view::EvaluationPulse`, `view/backdrop.rs` `EvaluationFlash`, `view/eval_effects.rs` | an update, by the `evaluation animation` setting |
| caret line flash | `view/backdrop.rs` `CaretLineFlash` | `⇧F3` first error, the focus walk landing on the score |
| caret locator ring | `view::render_caret_locator` | the same, drawn over the popups |
| panel landing outline | `view.rs` `outline_landing` | the `⇧F10` focus walk landing on a panel: its edge in `accent` for 300 ms |

### 4.11 Footer

Owner: `view/footer.rs` `Footer`, `footer_hits`, `status_footer_hits`.
State: `App.status`, `App.errors`, `App.master` and the device state.

```text
 line 2: unknown sound "abcde"                                       notice row: error
 <> VIM NORMAL · ✗ 2:8 · unknown sound "abcde"            2,8   0.0dB   status line and level
 ♪ Speakers · ♩ Mic  ⌁ 1 out · 0 in · ▣ 1 pad   1 ▮▮▯▯ 1/2  MASTER ^⇧Up/^⇧Down  pk -12.0  -14.2 LUFS
```

Notice rows, top first. Each row is cut with `ellipsize`.

1. The error ribbon in `error`. A press on it opens the log.
2. Recent piano notes, `Notes  C4 + E4 · [60,64]`, for 60 s.
3. The audio warning in `warn`.

Status line, left to right:

- `<>`: the remote-control indicator, `ok` BOLD while a command arrives. A
  press opens the remote-control sheet.
- `FIND {pattern}` or `VIM NORMAL`: the find or Vim label in `accent` BOLD.
- The message. Priority: an error with no spare notice row (`error`), the
  piano status, a warning (`warn`), the lint finding (`warn`), then
  `App.status` (`foreground`).
- The ruler `line,col` in `muted`, right-aligned.

Chip row:

- Device chip `♪ {output} · ♩ {input}` in `accent`. The first cells light
  `ok` with the input level. A press opens the devices sheet.
- MIDI chip `⌁ 1 out · 0 in · ▣ 1 pad` or `⌁ no midi`. A press opens the
  devices sheet on the MIDI tab.
- Orbit chips `1 ▮▮▯▯ 1/2`, up to 8. A press routes the orbit to the next
  output pair.
- A scope between the status and the master dock.
- The master dock, 4.12.

### 4.12 Meters

| Meter | Owner | Look |
| --- | --- | --- |
| master dock | `meter::MasterDock` | level bar, fader cap, hold mark `▏`, gain readout, title `MASTER`, `CLIP`, `MUTED` or `PRE-LIM HOT`, limiter gauge, peak and LUFS |
| mixer strip | `mixer_panel.rs` `draw_desk` | vertical meter, fader cap, label, gain readout |
| visuals mixer widget | `viz_panel/mixer.rs` `MixerView` | `█` and `░` bar, `▌` hold mark |
| orbit chip | `view/header.rs` `render_orbit_chip` | `▮` and `▯` cells |
| audition meter | `reference/audition.rs` `render_samples_pulse` | `▮` knob on a `─` rail, gain label |

- Level colours come from `meter::level_color`: `meter.peak` at -1 dBFS and
  above, `meter.high` at -6, `meter.mid` at -18, `meter.low` below.
- The scale is `meter::scale_position`: -60 to +6 dB with a knee at -20 dB.
- Mouse: a press or a drag on a fader sets the gain, with a detent at
  unity. The wheel moves 0.5 dB.

### 4.13 Toast

Owner: `view/footer.rs` `render_toast`. State: `App.toast`, set by
`App::toast`, cleared after `TOAST_DURATION` (1.4 s).

```text
  copied 3 lines
```

One row, centred under the menu bar and the header, `fill_text()` on
`accent`, BOLD. A toast that does not fit is not drawn. Use a toast to
confirm an action that changes nothing on the screen, such as a copy. Use
the status line for everything else (see 5.13).

### 4.14 Keyboard help

Owner: `help.rs` `HelpView`. State: `App.help` (`help::HelpState`), context
from `App::help_context` (`help::HelpContext`).

```text
╭─ keyboard help ─────────────────────────────── editor ─╮
│ F1 / Esc                close help and return exactly where you were
│ NOW  Type normally; this is a modeless source editor.
│ ^Enter / F5             save and play the current scene
│ ─ all studio shortcuts ───────────────────────────────
│ F1                      open the menu bar
│ Up/Down · PgUp/PgDn · Home/End · wheel          1-14 / 63
╰────────────────────────────────────────────────────────╯
```

- Centred, at most 96 by 30, at least 28 by 11.
- The top card is the context of the surface that had the keyboard. The
  list under the rule holds every studio shortcut, read from `Keybinds`.
- Keys: `Esc` or `F1` closes. `Up`, `Down`, `PgUp`, `PgDn`, `Home`, `End` and the wheel
  scroll. Update and stop keep working.

### 4.15 Settings sheet

Owner: `settings/view.rs` `SettingsSheetView`. State: `settings::SettingsSheet`
in `App.settings_sheet`, keys in `app/settings_sheet.rs`.

```text
╭─general─appearance─sliders─keybinds─samples─vst─reference─permissions─about╮
│ ┌─ Playback ─────────────────────────────────────────────────────────────┐ │
│ │▸ launch on                off · immediate        every play waits for t│ │
│ │  master limiter           ○ off                  a brickwall on new set│ │
│                                                                            │
│ ├─ Live coding ──────────────────────────────────────────────────────────┤ │
│ │  auto evaluate            ○ off                  a paused edit applies │ │
│ │  typing pause             500 ms                 how long typing rests │ │
│                                                                            │
│ every play waits for this line · off plays now                             │
│                                                                            │
│ Tab pages · ↑/↓ select · ←/→/Space change · Enter choose · Esc close       │
╰────────────────────────────────────────────────────────────────────────────╯
```

- Tabs sit in the top border. The active tab is `accent` BOLD. The others
  are `muted`. A tab that does not fit is dropped.
- Group box: `draw_group_border` with `┌┐`, `├┤`, `└┘` in `muted` and the
  group title in `accent`.
- Setting row: marker, label, value in a 22-cell column cut with
  `ellipsize`, then the explanation in `muted`. When the row has no room for
  the whole explanation, the explanation of the selected row shows above the
  hint line.
- A blank row with no side bars separates two groups.
- Pages with their own layout:

| Page | Layout |
| --- | --- |
| sliders | a grid of slot boxes |
| keybinds | action, chord, `also …`, then `overridden` or `default` |
| samples | the cache controls and the sample sources |
| vst | folders and plugins |
| permissions | origins with `on` or `off` |
| about | terminal features and the capability report |

- Placement: the frame minus the footer, centred at the bottom, at most 70
  percent of the height. It needs 60 columns. Below that the menu disables
  Settings.
- Keys: `Tab` and `Shift+Tab` change the page. `Up` and `Down` select and wrap.
  `Left`, `Right` and `Space` change the value. `Enter` runs an action row or
  closes. `Esc` closes, or first cancels a pending confirm. `PgUp`, `PgDn`, `Home`
  and `End` page.
- Mouse: a press on a tab opens the page. A press on a row selects it. The
  wheel moves the selection.

### 4.16 Export sheet

Owner: `export::ExportSheetView`. State: `export::ExportSheet` in
`App.export_sheet`, the running bounce in `export::ExportGlance`.

```text
╭─ export - first ─────────────────────────────────────────╮
│▸length   ● 16 cycles   ○ until silence                    │
│ cycles   16                                               │
│ format   ● wav   ○ mp3   ○ midi                           │
│ limiter  ○ off   ● on   -1 dB · transparent               │
│ stems    ● off   ○ on                                     │
│ to       …exports/first.wav▏                              │
│ Tab or click moves · ←/→ or typing changes · Enter renders │
╰───────────────────────────────────────────────────────────╯
```

- Fields: radios `● text` and `○ text`, numbers, and the path, which keeps
  its end with `ellipsize_front`. The active field has `▸` in `accent` and a
  BOLD value.
- Render face: `rendering first · 42%`, a `█░` bar in `accent`, a scope line
  and `^⇧X ends it early and keeps the file · Esc runs on in the header`.
- Keys: `Tab`, `Shift+Tab`, `Up` and `Down` move between fields. `Left` and `Right`
  change a value. `Space` moves to the next format. Typing edits a number or
  the path. `Enter` renders. `Esc` closes. During a bounce `Esc` closes the sheet
  and the bounce runs on.
- Vim: the hint starts with `VIM NORMAL` or `VIM INSERT`. `j` and `k` move,
  `h` and `l` change, `i` types.

### 4.17 Theme picker, theme editor, colour painter, save sheet

Owners: `theme::ThemePickerView`, `theme_editor::ThemeEditorView`,
`theme_editor.rs` `render_picker` and `render_save_sheet`. State:
`theme::ThemePicker`, `theme_editor::ThemeEditor`, keys in
`app/theme_sheets.rs`.

```text
╭─ theme ───────────────── 44/76 ╮
│ search: type a theme           │
│   rainbow                      │
│   randomize ▶                  │
│   rings                        │
│ ▸ rustel-dark                  │
│   rustel-drift                 │
│                                │
│ ↑/↓ browse                     │
│ Enter keep · Esc back          │
│ ^N new · ^E edit · ^D delete   │
╰────────────────────────────────╯
```

- Theme picker: bottom right, 34 columns. The diagram shows 12 of its rows. Typing filters. `Up` and `Down`
  preview the theme at once. `Enter`, `Esc` and `^T` keep the theme on screen.
  `^D` asks for a second `^D` before it deletes a user theme.
- Theme editor: right side, 46 columns. Two tabs in the border, `settings`
  and `code`. The code tab applies valid JSON at once and shows `✓ valid -
  applied live` or `✗ {error}`.
- Colour painter: a 16 by 7 grid of swatches, `◆` on the cursor, and the hex
  value. Arrows paint live. `Enter` keeps. `Esc` puts the colour back.
- Save sheet: `name: dusk▏`, two buttons `save` and `save & keep`. The armed
  button is `fill_text()` on `accent`. `Esc` with unsaved changes opens it as
  `unsaved changes`.

### 4.18 Devices sheet

Owner: `devices::DevicePanelView`. State: `devices::DevicePanel` in
`App.panel`, keys in `app/device_picker.rs`.

```text
╭─ devices ────────────────────────────────────────────────────╮
│                                                              │
│  audio out   audio in   midi   gamepads   link               │
│   silent                   no sound · clock and visuals only │
│                                                              │
│                                                              │
│ Enter plays through it · Tab switches · Esc closes           │
╰──────────────────────────────────────────────────────────────╯
```

- Here `▸` marks the active device in `ok`, not the selection. The selected
  row has a `selection` band.
- MIDI tab: `[x]` and `[ ]` boxes for in and out, clock rows and offsets.
- It sits above the footer chip that opened it.
- Keys: `Up`, `Down`, `PgUp` and `PgDn` move. `Tab` switches the tab. `Enter` picks and
  closes. `Esc` closes. `Space` ticks a MIDI box.
- Mouse: a press on a row picks it and keeps the sheet. A press outside
  closes it.

### 4.19 Remote-control sheet

Owner: `app/remote_panel.rs` `RemotePanelView`, the edit field in
`app/remote_edit.rs`. State: `App.remote_panel_open`,
`App.remote_panel_selected`, `App.remote_edit`.

```text
╭─ remote control ──────────────────────────╮
│                                            │
│ remote control off                         │
│ ▸ enable                                   │
│   address: 127.0.0.1:9247                  │
│   token: ••••••••                          │
│   reveal token                             │
│   copy token                               │
│ Enter edits · blank token generates a code │
│ ↑/↓ Tab choose · Enter acts · R reveal · … │
╰────────────────────────────────────────────╯
```

A compact form with the title `remote` fits 9 rows. Keys: `Up`, `Down` and `Tab`
choose. `Enter` acts. `R` reveals. `C` copies. `Esc` closes.

### 4.20 File picker

Owner: `file_picker::FilePickerView`. State: `file_picker::FilePicker` in
`App.set_prompt` and in a visuals dock's `prompt`. Keys:
`app/list_keys.rs` `picker_key`.

```text
╭─ open a set or a Strudel export ─────────────────╮
│ path:                                            │
│ nothing in the folder to offer                   │
│                                                  │
│                                                  │
│ Enter opens it · Tab browses there · Esc back    │
╰──────────────────────────────────────────────────╯
```

With candidates, the rows read `▸ {name}` on the selected row, with a
detail at the right. An error shows in `error` on the row above the hint.

- The file picker is the one prompt of Studio. Every question that wants a
  path or a name uses it. Examples: open a set, rename, import, a bank
  alias, a folder, the Vim mappings path, the art text of a visuals widget.
- Field: `label: text`. While it types, the caret is a REVERSED cell and a
  selection uses the selection colours. The field scrolls by grapheme.
- Heading: the folder, kept at its end with `ellipsize_front`, or the count.
- Keys: typing edits the field. `Left`, `Right`, `Home` and `End` move the caret.
  Shift selects. `Up` and `Down` walk the list. `Tab` opens the folder browser.
  `Enter` chooses. `Esc` leaves typing, then closes.
- Mouse: a press in the field places the caret. A double press selects the
  field. A press on a row selects it. A double press opens it.

### 4.21 Popups

All popups use the sheet frame. Their content is a short list or a form.

| Popup | Owner | Opens from | Content |
| --- | --- | --- | --- |
| quick action | `app/smart_action.rs` `render` | `^J` | actions for the caret, then a number form |
| slider precision | `app/slider_precision.rs` `PrecisionView` | `Enter` on an armed slider | rail, value entry, travel and smoothing switches |
| replay edit | `app/replay_edit.rs` `ReplayEdit` | `T` or `Delete` on a timeline block | block duration form, or a delete question |
| add a knob | `knobs_panel.rs` `draw_add_list` | `a` in the knobs column | search and parameter list |
| edit the knob | `knobs_panel.rs` `draw_edit_form` | `e` or `Enter` in the knobs column | number form |

```text
╭─ ⌘ quick action ─────────────────────────╮
│▸ slider…  edit this fader                │
│  plain number  take the fader off        │
╰──────────────────────────────────────────╯
```

- Number form: `number_form::SliderForm`, rows `value`, `min`, `max`,
  `step`. `Tab`, `Shift+Tab`, `Up` and `Down` move between fields. `Enter` writes. `Esc`
  closes.
- A problem shows as `⚠ {problem}` in `error` on the last row.

### 4.22 Reference column

Owner: `reference::ReferenceView`, drawn in `reference/view.rs`. State:
`reference::ReferencePanel` in `App.reference_panel`. Keys and mouse in
`app/reference_panel.rs`.

```text
│ ref  samp  chord  scale  vst  gen  examp  Tab switches
│ search:
│ 1013 functions · type tag: to narrow by kind
│  temporal
│  almostAlways  Shorthand for .sometimesBy(0.9, fn)
│  chooseCycles  Picks one of the elements at random…
│    also: randcat
│ ↑↓ move · → or Enter opens · Esc closes · tag:… filters
```

- Ground: `surface`, with a `│` rule in `rule` at the left edge.
- Tabs row: the widest label set that fits (`reference`, `ref`, `ref`), the
  active tab in `accent` BOLD. When even the short labels do not fit, the row
  scrolls and shows `+N`.
- Search field: `search: {query}`, at most 64 characters, with the terminal
  caret. In Vim command mode with an empty query it reads `search: i or a
  types`.
- Count row in `muted`: `{n} functions`, `{r} of {n} sounds`, `no plugin
  named "q"`.
- List rows: headings in BOLD, names in `accent`, summaries in `muted` cut
  with `elide`. The selected name has `fill_text()` on `accent`, BOLD.
- Tabs:

| Tab | Content |
| --- | --- |
| reference | functions, headings by tag, the entry view |
| samples | banks and variants in folds `▸` and `▾`, sample details, the audition meter and wave |
| chords, scales | names and notes, a piano keyboard |
| vst | plugins, their presets and parameters |
| generator, examples | a preview picture, a tree, a code box |

- Entry view: signature in `accent` BOLD, prose, parameters in `ok`,
  examples with syntax colours.
- Keys: `Up` and `Down` move and stop at the ends. `PgUp` and `PgDn` page. `Right`
  opens or previews. `Left` folds. `Space` plays or stops. `Enter` inserts or
  copies, as the hint line says. `Tab` changes the tab. `Esc` goes back one
  level, then closes. `Alt+A` turns auto preview on or off.
- Mouse: a press selects and opens. The wheel moves the selection 3 rows.
  Drag selects text in an entry or the code box.
- Vim: the search field starts in command mode. `j k h l` move. `i` or `a`
  types. `Esc` returns to command mode.

### 4.23 Set panel

Owner: `set_panel::SetPanelView`. State: `set_panel::SetPanel` in
`App.set_panel`, keys and prompts in `app/sets.rs`.

```text
 myset                                │
▸ 1 first ●                           │
  2 drums                             │
  · scratch                           │
 ▸ sessions (3)                       │
──────────────────────────────────────│
first                                 │
strudel · open · strip 1 · on screen  │
saved Sep 24 03:15:30                 │
search: kick · no match               │
Enter · 1-9 open · / filter · n new   │
⌥O reveal · Del delete · +/- size     │
```

- Docked as a column on the left or the right, on `background`. In zen, or
  when the frame is narrow, it opens as a sheet at the bottom right.
- Rows: `{n} {name}{ ●}`. The current file is `accent` BOLD. An open file is
  `foreground`. A file not on the strip is `muted` with `·`. The selected row
  is `selection_text` on `selection`, BOLD, also without the keyboard.
- Details block under a rule: name, language, strip number, `@` fields,
  saved time.
- Error row: errors, the delete question, or the search field. A search
  with no match blinks between `error` and `muted` with the caret.
- Keys: `Up` and `Down` move and wrap. `PgUp`, `PgDn`, `Home` and `End`. `Enter` opens.
  `1` to `9` open a strip number. `Space` or `Left` and `Right` fold the sessions.
  `/` filters. `Delete` asks, then `Enter` deletes. `+` and `-` resize. `Esc`
  clears the filter, then returns to the score.
- Mouse: a press selects. A double press opens. The wheel moves one row.

### 4.24 Knobs column

Owner: `knobs_panel::KnobsView`. State: `knobs_panel::KnobsPanel` in
`App.knobs_panel`, rows from `app/knobs.rs`.

```text
│ knobs · lpf · fine
│ cutoff                    800
│ ·──────────█──────────────
│ ▾ presets (3)
│ ● Warm Pad
│ ←/→ · e edit · f fine
│ a add · Esc back
```

- One rail for each number of the call at the caret. The rail is `accent`,
  `muted` when off, `╌` while it waits for an update.
- The selected knob is BOLD while the column has the keyboard.
- Empty: `- empty -`, or `put the caret in a call`.
- Keys: `Up` and `Down` move and wrap. `Left` and `Right` move the value. `e` or
  `Enter` edits. `a` adds. `f` locks fine moves. `Delete` turns a knob off. `Esc`
  returns to the score. Zen refuses to open the column.
- Mouse: a press on a rail moves it there. Drag moves it.

### 4.25 Outline column

Owner: `outline_panel::OutlineView`. State: `outline_panel::OutlinePanel`
in `App.outline_panel`, keys in `app/outline.rs`.

```text
│ outline                      native
│ $: s("bd")
││ · bank("tr808")
│ ↑/↓ node · Enter go to it
│ Esc back to the score
```

Node colours come from `Theme::engine(native)`. A `│` in `accent` marks the
statement at the caret. Keys: `Up` and `Down` move. `Enter` moves the caret to the
node. `Esc` returns to the score. Zen refuses to open the column.

### 4.26 Collab column

Owner: `collab_panel::CollabPanelView`. State: `collab_panel::CollabPanel`
in each shared scene of `App.collab_sessions`, keys and mouse in
`app/collab.rs`.

```text
│● Flok · connected                  ×
│subset: strudel · pane 1
│https://flok.cc/s/rustel-1a2b3c4d
│▸ Copy link
│  Copy session name
│  Leave session
│── Users (2) ────────────────────────
│● ann (you)
│● ben
│── Activity ─────────────────────────
│ben joined
│↑/↓ action · Enter runs
│PgUp/PgDn feed · Esc closes
```

- It opens when a scene joins a shared session, and shows only while the
  current scene is in one. 38 columns, at least 24.
- The title names the server entry that the session joined through, from
  Settings ▸ collab. The dot is `ok` when connected and `warn` while it
  connects. Each person has the colour the session gave them.
- The selected action is `selection_text` on `selection`, BOLD. Leave
  session is `warn`.
- Keys: `Up` and `Down` choose an action. `Enter` runs it. `PgUp`, `PgDn`,
  `Home` and `End` scroll the activity feed. `Esc` closes the column.
- Mouse: a press on `×` closes it. A press on the link opens the session
  page in the browser. A press on an action runs it.

### 4.27 Mixer band

Owner: `mixer_panel::MixerPanelView`. State: `mixer_panel::MixerPanel` in
`App.mixer_panel`, `App.mixer`, keys in `app/mixer.rs`.

```text
── mixer ──▶ master gain 0.0 dB──────────────────────────────
 master   orbit 1   ⌁ no midi
             ·
 0.0 dB   -inf
 ←/→ strip · ↑/↓ fader · Tab the score's faders · 0 unity · e top/bottom · +/- size · Esc back
```

- The title rule names the selection after `▶`.
- Strips: input, each orbit, the limiter and the master. The score's
  sliders follow as horizontal faders.
- Keys: `Left` and `Right` choose a strip. `Up` and `Down` move its fader by 1 dB,
  Shift by 0.1 dB. `0` resets. `Tab` crosses to the score's faders. `e` moves
  the band to the other edge. `+` and `-` resize. `Esc` returns to the score.
  On the limiter, `c` changes the mode, `b` bypasses, `Backspace` removes it.
- Mouse: a press selects a strip. A drag moves a fader. The wheel moves
  0.5 dB.

### 4.28 Visuals docks

Owner: `viz_panel::VizDockView`, `viz_panel::VizAddView`, widgets in
`viz_panel/`. State: `viz_panel::VizPanel` in `App.viz_docks`, keys in
`app/viz_panel.rs`.

```text
│  visuals 1
│▸ scope · line · mono
│  <picture>
│ Tab picks · ↑/↓ kind · ←/→ style · Space colour
│ a adds · Delete removes · e moves · +/- size · Esc
```

- A dock is a column or a band. Widgets: scope, spectrum, vector, events,
  mixer, art, video, spacer.
- The header row and the hints show only while the dock has the keyboard.
- Hints use `viz_panel/column.rs` `fit_hints`, which flows the segments over
  two rows.
- Add sheet: `add a widget`, a list of kinds with a description.
- Keys: `Tab` picks a widget. `Up` and `Down` change its kind. `Left` and `Right`
  change its style. `Space` changes its colour. `a` adds. `Delete` removes. `e`
  moves the dock. `+` and `-` resize. `Esc` returns to the score.

### 4.29 Log, jobs and memory breakdown

| Surface | Owner | State | Opens from |
| --- | --- | --- | --- |
| log sheet or band | `log::LogPanelView` | `log::LogPanel` in `App.log_panel` | `F9`, `⇧F9` docks it |
| memory sidecar | `memory::MemorySidecarView` | `memory` figures | inside the log, right 30 percent |
| jobs sheet | `jobs::JobsPanelView` | `jobs::JobsPanel` in `App.jobs_panel` | View ▸ Background jobs, the jobs chip |
| memory band | `memory::MemoryView` | `App.memory_dock` | no entry point outside tests |

```text
╭─ log - ~/.rustel/sessions/studio.log ──────────── mem ───────────────╮
│ 00:00.0 info  studio   opened - {"name":"rustel"}  │ memory   84.0MB │
│ 00:00.0 info  terminal rustel-e2e · truecolor ✗    │ sounds       0B │
│ Esc closes · following · ↑↓ wheel scroll · drag selects · ^C copies  │
╰──────────────────────────────────────────────────────────────────────╯
```

- Log line: clock in `rule`, level in its colour, source in
  `label_colour`, text. A resolved warning is `muted` and DIM.
- Log keys: `Up`, `Down`, `PgUp`, `PgDn`, `Home`. `End` follows the newest line. `v`
  shows verbose lines. The copy chord copies. Docked: `e` moves the band and
  `+` and `-` resize it.
- Jobs: `⠋ background jobs`, one row for each job, `nothing in the
  background right now` when empty. The hint sits on the bottom border.

### 4.30 Replay timeline

Owner: `replay.rs` `TimelineView`, `TimelineShortcuts`, `split_timeline`.
State: `replay::ReplayTab`, keys in `app/replay_tabs.rs`.

```text
1          2 4.0s ●   ▶3 2.4s
⣿⣷⡄        ⣿⡇          ⣶⣤
0:00       0:04        0:09
━━━━━━─────────────── 1:23 · 12 saves
Esc editor · ←/→ blocks · Enter play · T duration · Del delete · Home/End ends
```

Each block is 12 columns. `Alt+T` focuses the timeline. `Left` and `Right`
choose a block. `Enter` plays it. `T` edits its duration. `Delete` asks before
it removes it. `Esc` returns to the editor.

### 4.31 Group boxes inside a panel

| Box | Owner |
| --- | --- |
| Settings group | `settings/view.rs` `draw_group_border` |
| slider mapping slot | `settings/view.rs` `render_mapping` |
| generator controls | `reference/view.rs`, `┌─ Controls ─┐` |
| snippet code box | `reference/view.rs`, a rounded `Block` in `rule` on `surface` |
| help divider | `help.rs`, `─ all studio shortcuts ─` |

A group box separates parts of one surface. It never holds the keyboard on
its own.

### 4.32 Text fields and carets

| Field | Owner | Caret |
| --- | --- | --- |
| file picker field | `file_picker.rs` `FieldDisplay` | REVERSED cell, selection, grapheme scroll |
| set panel search | `set_panel.rs` | REVERSED cell |
| reference search | `reference/panel.rs` `search_cursor` | terminal caret |
| number form | `number_form.rs` | terminal caret |
| export path and numbers | `export.rs` | `▏` |
| theme save name, painter hex | `theme_editor.rs` | `▏` |
| theme code tab | `theme_editor.rs` | REVERSED cell |
| remote address and token | `app/remote_edit.rs` | terminal caret |
| scene rename | `view/scene_strip.rs` | `▏` |

Studio lights at most one terminal caret in a frame. A focused panel takes
it into its field, or hides it. New fields use the file picker's field.

### 4.33 Spinners and progress

| Element | Owner | Look |
| --- | --- | --- |
| jobs mark | `jobs::jobs_mark_at` | `⠋ ⠙ ⠸ ⠴`, or `⇣` without animation |
| audition spinner | `reference/audition.rs` `spinner_glyph` | the same frames |
| loading line | `view/header.rs` `draw_loading_line` | underline that grows |
| export bar | `export.rs` | `█` and `░` |
| precache bar | `settings/model.rs` | `█` and `░` |
| export scope line | `export.rs` `scope_line` | `▁` to `█` |

## 5. Interaction patterns

### 5.1 Focus

One surface has the keyboard at a time. `app/focus.rs` owns the rule.

- `Focus` is `Editor`, `Panel(PanelKind)` or `Timeline`.
- `view::PanelKind` lists the panels that can hold the keyboard: reference,
  log, jobs, export, theme, theme editor, settings, devices, set, visuals,
  mixer, memory, knobs, outline.
- Some surfaces are not panels. Each takes the keys through its own
  routing step in `app/keyboard.rs`. They are the menu, the help, the
  remote-control sheet, the popups, the find bar, the scene rename and
  piano mode.
- `App::focus_panel` gives a panel the keyboard and raises it.
- `App::settle_focus` gives the keyboard back to the score when the panel
  that held it closes. Call it after you close a panel.
- A typed edit and a press on the score give the keyboard to the score.
- A panel with no room on the screen gives the keyboard back to the score.
  The status line says `{panel} has no room on screen - the keys go to the
  score`.

Focus walk:

- `⇧F10` or View ▸ Switch panel moves the keyboard to the next open
  surface. It never opens or closes a surface. The order is: the score, the
  timeline, visuals 1, visuals 2, the set panel, the mixer, the docked log,
  the reference, the knobs, the outline.
- The landing surface gets the landing flash for 300 ms. The status line
  says `keyboard on the mixer`, or `keyboard back on the score`.
- `F10` moves the caret to the other pane of a split.

### 5.2 Key routing

`app/keyboard.rs` `route_terminal_event` and `route_key_press` give each key
to the first owner that takes it. The order, in short:

1. Update, stop and the first-error chord. They work over every surface.
2. The menu and the help.
3. Popups: the quick action, the replay edit, the slider precision.
4. The scene strip in rename or learn mode, then the armed slider.
5. `Esc` with the score focused closes the front panel (`App::front_panel`).
6. The focused panel.
7. Surface chords, then the editor.

A focused panel gets each key first. A key that it does not use is
swallowed, and the status line says `the {panel} has the keyboard - Esc
gives it back to the score`. Chords, function keys, `Tab` and `Shift+Tab` are
not swallowed.

While Settings holds the keyboard, chords that open another sheet are
refused with `the settings have the keyboard - Esc closes them`.

### 5.3 Opening and closing

| Kind | The chord again | Menu row |
| --- | --- | --- |
| sheet (settings, theme, devices, export, log sheet) | focuses the sheet when it does not have the keyboard, then closes it | opens or focuses, never closes |
| docked column or band (set panel, mixer, knobs, outline, visuals) | closes it | toggle row with a tick, closes it |
| reference | `^D` closes it only when it has the keyboard, else retargets it | opens |

Report a close in the status line. A sheet says `{name} closed`, such as
`export closed`. A docked panel says `{name} hidden`, such as `mixer
hidden`. Settings, the jobs sheet, the theme picker and the help close with
no status today. Section 6 lists this.

### 5.4 Esc

`Esc` goes back one level. Each surface walks its own ladder, and the last
step leaves the surface:

1. Cancel what is pending: a confirm question, a learn, a drag selection.
2. Leave typing: Insert mode, a filter, a text field.
3. Go back inside the surface: a folded group, an entry page, a sub view.
4. Leave the surface.

The last step depends on the surface:

- A sheet or a popup closes.
- A docked column or band stays open and gives the keyboard to the score.
  The status line names the chord that hides it, such as `back to the
  score - the set panel stays; ^B hides it`.
- In zen, a band or a sheet that lies over the score closes.

`Esc` is not a `BindAction`, so its hint is written in the surface.

### 5.5 Enter

`Enter` does the main action of the selected row: open, insert, choose,
render, apply. The hint line names it, such as `Enter renders` or `Enter
inserts`. In a confirm question, `Enter` confirms.

### 5.6 List navigation

| Key | Action |
| --- | --- |
| `Up`, `Down` | move one row |
| `PgUp`, `PgDn` | move one page, stop at the ends (`app/list_keys.rs` `page_selection`) |
| `Home`, `End` | go to the first and the last row |
| `Enter` | do the row's action |
| `Right`, `Left` | open and close a fold |
| `Space` | play, preview or toggle the row |
| wheel | move the selection or scroll the view |

- `scroll::follow` keeps a margin of up to 2 rows around the selection. A
  click sets the margin to 0, so the row stays under the pointer.
- `app/list_keys.rs` `picker_key` owns the file picker keys.
- Vim list keys: `vim/keys.rs` `list_navigation_alias` turns `j k h l` into
  the arrows and `^D ^U` into `PgDn` and `PgUp`, for each panel in
  `panel_takes_list_navigation`. The alias applies only to a key that the
  panel did not use.
- Lists differ today on the ends: some wrap, some stop. Section 6 lists
  them. A new list stops at the ends.

### 5.7 Filters and search

- The set panel filters with `/`. `Enter` keeps the filter and goes to the
  first match. `Esc` clears it. A query with no match says `no match` and
  blinks.
- The reference, the theme picker and the knobs add list take typing
  straight into their search field.
- With Vim list keys on, a search field starts in command mode. `i`, `a` or
  `/` starts typing. `Esc` returns to command mode. The status line says
  `press i or a to type` for other letters.

### 5.8 Confirm twice

A destructive or disconnecting action asks before it runs. Use the
two-step form:

1. The first key arms the action. The status line or the panel says what
   will happen and the two keys: `delete drums from the disk? Enter deletes
   it · Esc keeps it`.
2. `Enter` confirms. `Esc` cancels and the status line says so.

Rules:

- Any other key cancels the question.
- A click never confirms a destructive action.
- The question names the object.
- A question for a key that the reader presses twice, such as quit, says
  `{key} again to quit`.

These actions ask today. Section 6 lists how their code differs.

- Quit, and cut the tail of a stop.
- Delete a theme, a sample, a set file or a replay block.
- Trim a sample.
- Leave a set with a score that did not save.
- Reset the knobs, clear the sample cache, reset all shortcuts.
- Take a chord that another action uses.
- Close the theme editor with unsaved work.

### 5.9 Toggles

- A menu toggle row has a tick when it is on. Choosing it closes the menu.
- A switch in Settings reads `● on` or `○ off`. `Space` or `Left` and `Right`
  change it.
- The status line confirms a toggle with the new state and the key that
  turns it back: `word wrap - long lines continue on the next row · ^U turns
  it off`.

### 5.10 Vim mode

Every feature works with Vim editor keys on. Follow these rules:

- In the score, Vim keys come first. A key that Vim does not claim keeps
  its Studio action.
- In a panel, `j k h l` and `^D ^U` move the list through
  `list_navigation_alias`.
- A search field uses Vim's command and insert modes through
  `vim/keys.rs` `VimTextSurface`: the reference, the set panel filter, the
  theme picker, the export sheet.
- A hint line in Vim command mode starts with `VIM NORMAL`. In insert mode
  it starts with `VIM INSERT` and names `Esc`.
- The footer shows the mode as `VIM NORMAL`, `VIM INSERT`, `VIM VISUAL` or
  `VIM V-LINE`.
- Keys from remote control always use the default editor keys.
- A chord that Vim takes, such as `^D`, moves to a Vim mapping. The menus
  and Settings ▸ Keybinds show the key that works in the current mode.

### 5.11 Key hints in menus, Settings and help

- Build the text of a learnable key from `Keybinds::hint(action)`. It
  follows a rebinding and returns an empty string for an unbound action.
- Use `App::shortcut_or_menu(action, menu)` when an action can be unbound.
  It names the menu path instead.
- Spell modifiers as `^` for Ctrl and `⇧` for Shift. `keybinds::shortcut_label`
  converts `Ctrl+`, `Shift+` and `Alt+`.
- Spell arrows as `↑ ↓ ← →`, and pairs as `↑/↓` or `↑↓`.
- Spell a menu path with `▸`: `View ▸ Knobs`.

### 5.12 Hint wording

A hint segment is `<key> <verb>`, in the present tense, lower case after the
key: `Enter renders`, `Tab pages`, `e top/bottom`, `+/- size`.

| Key | Words |
| --- | --- |
| `Esc` on a sheet | `Esc closes` |
| `Esc` on a docked panel | `Esc back to the score` |
| `Esc` inside a surface | `Esc back` |
| `Esc` in a question | `Esc cancels`, `Esc keeps` |
| `Tab` between pages | `Tab pages` |
| `Enter` | the verb of the action |

### 5.13 Status messages, toasts, errors and refusals

| Channel | Owner | Use | Lasts |
| --- | --- | --- | --- |
| status line | `App.status` | what Studio is doing, or what the last key did | until replaced |
| notice | `App::set_notice` | a status that must go away | 5 s |
| toast | `App::toast` | a confirmation with no other visible result, such as a copy | 1.4 s |
| take notice | `App.take_notice` | a take that ended on its own | 8 s |
| error ribbon | `App::set_error` | an error. It also goes to the log | editor and interface errors 5 s, engine errors until resolved |
| log | `log::StudioLog` | every warning and error, and verbose detail | the session |
| warnings badge | header `⚠ N` | warnings not seen yet | until seen, resolved, or 10 s for a warning that nothing resolves |

Status wording:

- Lower case. No full stop at the end.
- Name the surface first when it helps: `mixer: ←/→ strip · …`.
- Separate the fact and the advice with ` - `: `footer hidden - the status
  line stays`.
- Separate keys with ` · `.
- A long job ends its text with `…`: `clearing the cache…`.

Errors and refusals:

- An error is a failure that the reader must act on. Use `App::set_error`.
  The text goes to the footer and to the log.
- A refusal is a key that cannot work here. Say why and what works:
  `knobs: zen has no docked furniture - leave zen for the column`. Use the
  status line.
- A refused update keeps the last good score playing and says so:
  `refused - {reason} · the last good score keeps playing`.

### 5.14 Mouse

- A press on a panel gives it the keyboard. The jobs sheet and the devices
  sheet are exceptions: a press on them does not take the keyboard.
- A press outside the menu, the file picker, the devices sheet, the jobs
  sheet or the remote-control sheet closes it. The press is consumed,
  except outside the jobs sheet, which passes it on. The other sheets and
  the popups stay open.
- A press on a chip opens what the chip names.
- The wheel scrolls or moves the selection of the surface under the
  pointer. It does not move the keyboard.
- A double press within 500 ms opens or selects all.
- A drag on a fader or a rail moves it. Shift or Alt makes the move fine.
- `app/mouse.rs` `press_left` and `scroll_wheel`, and
  `app/pointer_shape.rs` `pointer_shape_at`, test the surfaces in the order
  they are painted. Add a new surface to all three.

### 5.15 Remote control

- `remote.rs` listens on `127.0.0.1:9247`. A client sends `auth <token>`,
  then `key <chord>` or `screen`.
- `app/event_loop.rs` `poll_remote` passes each key through
  `handle_terminal_event`, the same path as the terminal. Every feature that
  works from the keyboard works from remote control.
- A remote key never uses Vim keys.
- `screen` returns the frame as text. Draw state as text that a script can
  read, not as colour alone.
- The footer shows `<>` while remote control is on.

## 6. Duplication map

Each row names a thing that two or more modules draw or handle in their own
way. It says where the copies are and which owner must hold it. "Done" means
this document's first pull request moved the copies to the owner. "Open"
means the copies remain. Move an open row to its owner when you touch that
code. Do not add another copy.

### 6.1 Drawing

| What | Copies | Owner | Status |
| --- | --- | --- | --- |
| Sheet border | `devices::draw_border` used by 13 sheets, `menu.rs` `draw_border`, ratatui `Block` in `app/remote_panel.rs`, `app/slider_precision.rs`, `app/smart_action.rs`, `app/replay_edit.rs`, `knobs_panel.rs` (two) | `view::draw_sheet`, `view::draw_border` | Done |
| Sheet clear | `devices::draw_border` cleared the area again after `clear_overlay`. The theme editor cleared to `surface` before the overlay fill. The popups used ratatui `Clear` and `cover_images`. The set panel sheet used `clear_surface` | `view::draw_sheet` | Done |
| Sheet title | `set_stringn(x + 2, y, " title ", width - 4, accent BOLD)` in 11 files | `view::draw_sheet_title` | Done |
| Hint line fit | `reference/view.rs` `render_footer` (drop whole segments), and a cut in the middle of a word in the export, jobs, devices, file picker, remote, visuals add, Settings, theme editor, mixer, log, set panel, outline and knobs hints | `view::draw_hint_line` | Done |
| Hint line fit, open sites | export render face, theme picker rows, Settings vst, keybinds and permissions footers, memory band, help footer, visuals dock (`fit_hints`, flows over rows), replay `TimelineShortcuts` | `view::draw_hint_line` | Open |
| Hint row position | most sheets `bottom - 2`, jobs and memory band on the bottom border, visuals add sheet at the top | 3.4 | Open |
| Ellipsis at the end | `settings/view.rs` (two copies, `char` count), `app/remote_panel.rs` `token_label`, `view/header.rs` `launch_chip` | `view::ellipsize` | Done |
| Ellipsis at the front | `export.rs` `tail`, `file_picker.rs` heading (`char` count) | `view::ellipsize_front` | Done |
| Hard cuts with no ellipsis | pane title, menu rows, mixer labels, set panel names, file picker rows, events widget, mapping slots, header right block | `view::ellipsize` | Open |
| Widths in `char` or byte counts | `file_picker.rs` row room uses `marker.len()` in bytes, so the selected row's detail moves 2 cells, Settings label width, `meter.rs`, `knobs_panel.rs`, `reference/audition.rs`, `reference/panel.rs` `search_cursor` | `unicode_width` | Open |
| Selected row style | `selection_text` on `selection` BOLD (set panel, file picker, mixer, visuals), the same without BOLD (knobs add list), `fill_text()` on `accent` (reference names and banks), `selection` ground only (snippets, outline), `accent` BOLD (jobs, Settings rows), BOLD only (knobs) | 4.1 Selected row | Open |
| Selection marker | `▸ ` 2 cells (jobs, visuals, file picker, Settings), `▸` 1 cell (set panel, visuals mixer), none (reference, knobs, outline, mixer). `▸` means the active device in the devices sheet. `app/remote_panel.rs` and `menu.rs` write `▸` without `terminal::symbol` | 4.1 Selected row | Open |
| Scrollbars | `view/source.rs` `Scrollbar`, `minimap.rs` large-file column (`accent` handle), `view/source.rs` `HorizontalScrollbar`, `replay.rs` bar, `reference/view.rs` code scrollbar. The vertical click map is not the inverse of the handle | one scrollbar in `view/source.rs` | Open |
| Group box in a panel | `settings/view.rs` `draw_group_border`, mapping slots by hand, webcam placeholder by hand, `reference/view.rs` controls box and code box `Block`, help divider | a group box owner in `view.rs` | Open |
| Tabs in a border | `settings.rs` `tab_spans` computes columns, `theme_editor.rs` hard-codes `x + 2` and `x + 13` and its hit test | `settings.rs` `tab_spans` | Open |
| Text fields and carets | REVERSED cell (file picker, set search, theme code), `▏` glyph (export, theme save, painter, scene rename, `settings/model.rs`), `_` (theme picker), terminal caret (reference, number form, remote edit) | `file_picker.rs` `FieldDisplay` | Open |
| Number entry editing | `number_form.rs`, `app/slider_precision.rs`, `app/replay_edit.rs`, `app/remote_edit.rs`, each with its own limit and selection rule | `number_form.rs` | Open |
| Form rows in popups | `app/smart_action.rs` `render` and `knobs_panel.rs` `draw_edit_form` loop over rows, test `▸` and `⚠` in the text to pick a style | one form view in `number_form.rs` | Open |
| Popup placement | each sheet computes its own rectangle: bottom sheet `(x + 1, bottom - h, w - 2)` in `settings/model.rs`, `export.rs`, `log.rs`, bottom-right pickers in `theme.rs`, `file_picker.rs`, `theme_editor.rs`, `devices.rs`, `app/remote_panel.rs`, `viz_panel/mod.rs` | a placement helper in `view.rs` | Open |
| Column and band parts | `set_panel.rs` and `viz_panel/mod.rs` column parts, `mixer_panel.rs` and `viz_panel/mod.rs` band parts, `knobs_panel.rs` and `outline_panel.rs` right fixture parts | `view/layout.rs` | Open |
| Scroll offset | `scroll::follow` (reference, set, knobs, jobs), own code in `outline_panel.rs`, `viz_panel/column.rs` add sheet, `viz_panel/mod.rs`, `log.rs` | `scroll::follow` | Open |
| Meter and fader | unity detent in `meter.rs`, `mixer_panel.rs`, `reference/audition.rs`, trough tint and cap blend in `meter.rs` and `mixer_panel.rs`, level colours in `meter::level_color` and `viz_panel/mixer.rs`, orbit chip thresholds in `view/header.rs` | `meter.rs` | Open |
| Gain text | `meter::format_gain` `0.0dB`, `mixer_panel.rs` `gain_text` `0.0 dB`, `reference/audition.rs` `format_preview_gain`, `viz_panel/mixer.rs` `-∞ dB`, `mixer_panel.rs` `db_text` `-inf` | `meter.rs` | Open |
| Size text | `reference/view.rs` `size_label`, `set_panel.rs` `size_label` | `stats::format_bytes` | Open |
| Spinners | `jobs::jobs_mark_at` (120 ms, still glyph without animation), `reference/audition.rs` `spinner_glyph` (160 ms, ignores the setting) | `jobs::jobs_mark_at` | Open |
| Colour helpers | `rgb` in `view/backdrop.rs` and `view/eval_effects.rs`, beside `theme::true_rgb` and `graphics::rgb`. Blends in `view/backdrop.rs` and `view/eval_effects.rs`, beside `theme::mix` and `theme::wash`. Shader effects in `view/eval_effects.rs` use RGB values that are not theme tokens | `theme.rs` | Open |
| Braille tables | `view/backdrop.rs`, `view/eval_effects.rs`, `visuals/canvas.rs` | `visuals/canvas.rs` | Open |
| Scene identity marks | dirty `●` and the name colour in `view/header.rs`, `view/scene_strip.rs`, `view/source.rs` `PaneTitle` (literal `●`) | `view/scene_strip.rs` | Open |
| Glyphs with no stand-in | `▄ ▯ ━ ▌ ░ ▓ ┃ ⏎ × ‹ › ↺ -∞` | `terminal::stand_in_char` | Open |
| Hit rectangles in statics | packed `AtomicU64` for the warnings badge, the jobs chip and the memory chip, beside recomputed geometry for the other chips | recomputed geometry | Open |
| Sheet with no room | the theme editor says `more room needed`. Settings, export, the theme picker and the other sheets draw nothing while they hold the keyboard, as Settings does at 40 by 12 | 2.2 | Open |
| Memory band | `memory::MemoryView` and its keys have no entry point outside tests. The log shows the breakdown as its sidecar. Status texts still name `View > Memory` | remove, or give it a menu row | Open |

### 6.2 Behaviour

| What | Copies | Owner | Status |
| --- | --- | --- | --- |
| Confirm twice | 13 flags: `quit_armed`, stop tail, theme `deleting`, `confirm_delete`, `confirm_trim`, set `deleting`, set `unsaved`, knobs `reset_armed`, `confirm_clear_cache`, `confirm_reset_keybinds`, `KeybindLearn::Confirm`, `ReplayEdit`, theme editor `saving.closing`. Confirm keys, cancel rules and wording differ | one confirm state with the wording of 5.8 | Open |
| Destructive actions with no confirm | removing a sample source, a VST folder, a preset folder, a permission row, a mapping slot | 5.8 | Open |
| List keys | about 18 lists handle their own keys. Ends wrap in the set panel, knobs, jobs, theme picker, file picker, menu, Settings, visuals. Ends stop in the reference, devices, outline, remote sheet. Pages: `list_keys::page_selection`, `JobsPanel::page` (a copy), `SetPanel::step`, `OutlinePanel::step`, a fixed 8 in knobs | `app/list_keys.rs` | Open |
| `Esc` back to the score | the step "focus to the editor, the panel stays" is written in `app/sets.rs`, `app/viz_panel.rs`, `app/log_panel.rs`, `app/mixer.rs`, `app/memory_panel.rs`, `app/knobs.rs`, `app/outline.rs`, and four times in `app/keyboard.rs`, with seven status wordings | a helper in `app/focus.rs` | Open |
| Closing a panel | the reference closes in five places, the log, export, devices, jobs, visuals and set panel in two each. `close_panel` skips the theme editor's unsaved question and the export sheet's "the bounce runs on" status | `app/focus.rs` `close_panel` | Open |
| The chord again on an open panel | sheets focus first, docked panels close at once, each panel hard-codes its own close chord | 5.3 | Open |
| No room on screen | `app/render.rs` (with a status), `app/keyboard.rs` (silent), `app/focus.rs` focus walk checks | `app/focus.rs` | Open |
| Paint order for the pointer | `app/mouse.rs` `press_left`, `scroll_wheel`, `app/pointer_shape.rs` `pointer_shape_at`. The theme editor's place differs and the jobs sheet is missing from the pointer shape | one stack in `app/focus.rs` | Open |
| What stays global over a modal | `editor/find.rs` `find_global_chord`, Settings refusal and allow lists, `surface_chord` checks, the remote-control sheet, which blocks update and stop too | `app/keyboard.rs` | Open |
| Opening the log from the chrome | the go chip, the error line, the warnings badge and the memory chip each open or focus the log in their own way | `app/log_panel.rs` | Open |
| Double press window | 500 ms in `editor/mod.rs`, `textblock.rs`, `set_panel.rs`, `file_picker.rs` (two) | one constant | Open |
| Chord parsers | `keybinds::KeyCombo::parse`, `remote.rs` `parse_key`, `vim_config.rs`, `app/harness.rs` `parse_chord` | `keybinds.rs` | Open |
| Chord and alias text | `menu.rs` `with_alias`, `help.rs` `shortcut_with_alias`, `help.rs` and `app/key_bindings.rs` `shortcut_or_menu`, inline copies in `app/knobs.rs`, `app/log_panel.rs`, `app/viz_panel.rs` | `app/key_bindings.rs` | Open |
| Status wording | closed versus hidden versus silent, `learn cancelled` versus `learn called off`, copy messages as toast or status, `Command` versus `NORMAL` for the Vim mode, three panel name tables (`PanelKind::label`, focus walk statuses, `app/render.rs`), the same literal copied in two to six places | 5.13 | Open |
| Hint wording | `Esc close`, `Esc closes`, `Esc: close`, `Esc back`, `Esc score`, `Esc themes`, `Tab pages`, `Tab: pages`, `Tab tabs`, colons in the keybinds footer | 5.12 | Open |
| Empty states | `- empty -`, `nothing to mix yet`, `no {thing} named "q"`, `· no match`, `nothing in the folder to offer`, `select a sound` | `{what} - {how to add one}`, such as `none yet · a adds a folder` | Open |
| `Esc` on the collab column | `app/collab.rs` closes the column, where the other docked columns give the keyboard back to the score | 5.4 | Open |
| Toast copies the status | `app/remote_panel.rs`, `app/remote_edit.rs` write the same text to both | 5.13 | Open |

## 7. How to add or change UI

Do these steps for each change to the Studio interface:

1. Find the component in section 4 and the pattern in section 5.
2. Call the owner that the entry names. Do not draw your own border, title,
   hint line, ellipsis or selected row.
3. Take every colour from a `Theme` token or method in 3.1.
4. Spell decorative glyphs through `terminal::symbol` or
   `terminal::safe_text`. Add a stand-in to `terminal::stand_in_char` for a
   new glyph.
5. Measure text in display cells with `unicode_width`.
6. Give each key of the surface a hint segment. Build the key text of a
   learnable action from `Keybinds::hint`.
7. Make the feature work with Vim editor keys on. Follow 5.10.
8. Make the feature work over remote control. Follow 5.15.
9. Add a new surface to the paint order and to the three pointer orders in
   5.14.
10. If the component or the pattern is new, add its entry to this document
    in the same pull request. Give the reason that no entry fits.
11. If section 6 lists the code that you change, move it to its owner, or
    leave it as it is. Do not add another copy.
12. Update `crates/studio/tests/studio_frame.rs` and the goldens in
    `crates/studio-e2e/goldens/` when the screen changes on purpose. Name
    each visible change in the pull request.
