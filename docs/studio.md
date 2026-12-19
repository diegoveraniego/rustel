# Native terminal studio

Studio is an editor, player, and recorder for scores. Start it with a
score or a set folder:

```sh
rustel studio
rustel studio song.strudel
rustel studio set/
```

With no path, Studio opens the last set. On first use, it creates a set. A new
path that ends in `.strudel`, `.mondo` or `.tidal` opens a starter
score in that language, as `--lang` would. Update writes the file and plays it. Any other new
path, such as `rustel studio set1`, creates a set folder with a starter scene.
File > Open set does the same with a path you type. The parent folder must
exist.

A path given to File > Open set can be a Strudel pattern export: a `.json`
object that holds one pattern of code per entry. Such a file is not a set on
disk, so Studio makes a set of it. The new set folder sits beside the others and
takes its name from the export file. One score is written per entry. A score
that carries a `@title` field takes it as its file name, an entry keyed by a
name takes the key, and the rest are numbered `pattern 1`, `pattern 2` and so on
in the order the patterns were made. The open-set prompt offers these exports
beside the sets, and File > Strudel patterns > Import does the same import
into the set already open: one score file an entry lands in the set's folder.
An entry the set already holds under its name is skipped and counted, a name
that holds other code goes on to `name 2`, and nothing is overwritten. File >
Strudel patterns > Export writes the set's scores the other way: one pattern
export at
the sets root, keyed by name, the score on screen as it stands with its
unsaved edits, and the export loads in strudel.cc and in the open-set prompt
alike.

Type or paste a score, then press **Ctrl+S** or **F5**. Press **Ctrl+G** or **F8**
to stop. Editing does not change the playing score until you update it. If an
update fails, the last good score keeps playing. An update that changes nothing
leaves the file, and its changed date, alone, so a set you only opened and played
stays as it was.

Use one editor for each score file. Studio does not merge external edits with
unsaved edits. See [External changes](#external-changes) to follow saves from
another program.

## Shortcuts

`^` means Control on every platform, including macOS. `⇧` means Shift. `Alt`
means Option on macOS. Some terminals need an option to send Alt keys.

Enhanced terminals can send **Ctrl+Enter** for Update and **Ctrl+.** for Stop.
The **Ctrl+S / F5** and **Ctrl+G / F8** alternatives also work in legacy terminals.
Use these alternatives if the terminal or operating system takes a shortcut.

| Action | Shortcut |
| --- | --- |
| Menu bar | F1, then the menu letter; Esc closes it |
| Update (write the file and play it) | ^Enter; ^S or F5 |
| Stop | ^.; ^G or F8 |
| Undo / redo | ^Z / ^⇧Z or ^Y |
| Comment / uncomment | ^/ or ^7 |
| Find in the score | ^⇧Y; Ctrl+Shift+F2 where the terminal keeps it |
| Devices | ^P |
| Master volume | ^⇧↑ / ^⇧↓; Ctrl+F12 / Ctrl+F11 |
| Slider under the caret | Alt+↑ / Alt+↓ |
| Quick action at the caret | ^J |
| Knobs column | ^⇧K; View ▸ Knobs |
| Zen mode | ^K or F11 |
| Word wrap | ^U |
| Previous / next scene | ^[ / ^]; F6 / F7 |
| New scene / duplicate | ^N / F3 |
| Rename scene | ^R; Scene > Rename scene |
| Close scene | ^W |
| Record a take | ^⇧R; Shift+F11 |
| Record an input sample | ^H |
| Log | F9; Shift+F9 docks it, Ctrl+F9 where the terminal keeps it |
| Mixer | F4 |
| Export | ^⇧X; Shift+F12 |
| Set panel | ^B |
| Open a set | ^⇧O; Shift+F6 |
| Theme | ^T |
| Settings | ^O |
| Learn a pad / forget it | ^L / ^⇧L; Shift+F8 forgets |
| Values for the argument at the caret; the reference | ^F or Ctrl+Space |
| Docs for the function at the caret | ^D |
| Piano mode | F12 |
| Split / close the split | ^E |
| Focus the other pane | F10 or ^⇧E |
| Quit | ^Q twice |

A legacy terminal, such as tmux without extended keys, cannot send Ctrl+Shift
with a letter. There the key after the `;` takes its place, and ^⇧U becomes
Shift+F7. The menus and Settings ▸ Keybinds show the key your terminal gets.

Ctrl+Shift+Y opens a find bar for the score. It starts empty. Type a
regular expression; the bar selects the first match as you type. Enter moves
to the next match and keeps the bar open. Backspace on an empty bar leaves it
open. Esc or a click elsewhere closes it. Some terminals keep this chord for
themselves; Settings > Keybinds shows the fallback.

With Vim editor keys on, Ctrl+Shift+Y and Edit > Find open the Vim search
prompt. Enter searches once and closes it. `n` and `N` walk the matches.

Vim changes Ctrl+R in the score editor and uses Ctrl+[ to leave Insert,
Visual, or a pending command. In Normal mode, Ctrl+[ still switches to the
previous scene. See [Settings](#settings) for Vim controls.

In a split view, use **Ctrl+Shift+[ / Ctrl+Shift+]** to change scenes. F6 and F7
also work. Each pane has its own caret and scroll position. A scene shows in one
pane at a time. Each pane has its own colour: the first wears the theme's
accent, and the second wears another accent. The pane's tab and its title both
wear it, filled where the caret is and on a dim fill where it is not. Tabs that
are nowhere open stay muted. A click on the tab of a scene in the other pane
moves the caret to that pane, as F10 does. A split does not create a second
player.

F1 opens keyboard help when the menu bar is hidden. Menus show available
actions and shortcuts. Press Esc to return to the editor. To cancel the first
Quit key, press another key. File ▸ Quit exits directly. Normal quit saves edits.
A crash saves them too, before the crash report.

### Selecting text

Hold Shift with a movement key to select. Shift+Home and Shift+End select to
the start and the end of the line. Shift+click moves the end of the selection
to the pointer.

Some terminals keep these keys and do not send them to Studio:

- Ghostty on Linux keeps Shift+Home, Shift+End, Shift+PageUp and
  Shift+PageDown to scroll its history. Add these lines to the Ghostty config
  to free them:

  ```text
  keybind = shift+home=unbind
  keybind = shift+end=unbind
  keybind = shift+page_up=unbind
  keybind = shift+page_down=unbind
  ```

- kitty keeps Shift+click for its own selection. Use Alt+click or Ctrl+click
  in Studio.

Keyboard help (F1) says when the terminal does not send Shift+Home and
Shift+End.

## Scenes

A scene is a score file: `.strudel` for Strudel, or `.mondo` or `.tidal` for a
score written in [Mondo or Tidal](compatibility.md). Studio does not open a
`.mini` file. Play one with `rustel play`, or write the pattern in Mondo as
`s [bd sd]`. A set can have up to 16 open scenes.
Selecting a scene changes the editor; it does not start playback. Update the
selected scene to play it. The scene strip marks the playing scene with `▶`
and unsaved edits with `●`.

Alt with 1 to 9 selects the score that holds that number on the strip. It
works while the editor has the keyboard, so you can switch scores without the
set panel. The panel's rows show the numbers, and a number the strip does not
hold says so in the footer. Apple Terminal, and iTerm2 without the keyboard
protocol, send Option with a digit as a typed character, such as `¡`. That is
also what the `§` key of an ISO Mac keyboard sends, so there the character
types. Press the digit in the set panel instead.

Use Ctrl+N for a new scene or F3 to duplicate the current scene. These actions
create files. Scene > Rename scene renames the scene and its file. Rename has
no default shortcut. You can assign one in Settings > Keybinds. Ctrl+W closes
the tab and saves its edits. It does not delete the file. If Studio cannot save the edits,
the tab stays open. Closing a scene also forgets its pad assignment and rewind
setting.

The Language rows of the Scene menu, Strudel, Mondo and Tidal, choose the
language of the current scene, and the current one wears a tick. They rename
its file to `.strudel`, `.mondo` or `.tidal` and keep the text. The
header shows the language after the scene name, as `first · strudel`. The
**default language** row in Settings > General > Editor picks the language of
a new set's first scene, which starts with a starter score in that language; it
starts at Strudel. `rustel studio --lang mondo` (or `strudel`, `tidal`)
uses that language for this run instead. A new scene, with Scene > New scene,
is written in the language of the current one. A snippet from the reference
is Strudel, so it plays alone and does not play under a score in another
language.

Tidal tutorials use sounds from the full Dirt-Samples, such as `sn`, `arpy`
and `drum`. Studio ships the same 10 Dirt-Samples sounds as Strudel, so a
Tidal score with those names plays them silent and says the sound is not
loaded. To play them in every scene, add `github:tidalcycles/dirt-samples`
in Settings ▸ Samples. Studio fetches each sound the first time a score
plays it.

Update saves the scene and plays it. Scene > Save saves the scene and keeps
what plays. It renames the file to the score's `@title` and `@lang` first, as
an update does. Save has no default shortcut. You can assign one in Settings >
Keybinds. In Vim mode, `:w` saves, and `:wq` or `:x` saves and closes the tab.

To launch a scene from a MIDI pad, select it, press Ctrl+L, and press the pad.
Ctrl+Shift+L forgets the assignment. Connect the controller before you press
Ctrl+L. Studio listens for pads on every MIDI input that Devices lists. You
do not need to select the controller there.
Pad launches use the current launch setting.

### Sets

A set folder contains scores, `rustel-set.json`, and a `sessions/` folder. The
JSON file stores set options, including open scenes, pad assignments, panes,
the local prebake, and the master limiter.

Use the File menu to create, open, or rename a set. Open Recent lists the last
eight sets. Changing sets saves edits. If Studio cannot save a score, the set
panel asks what to do. Enter retries the save. Del leaves the set without the
edits it could not save. Esc keeps the set open. The current music continues
until you update a score or stop it.

New sets go in `<rustel-config>/sets/` by default. Change the default folder in
Settings. This affects new sets; it does not move existing sets.

In file picker and artwork popups, drag or hold Shift with movement keys to
select text. Double-click selects the whole field. Copy, Cut, Paste, and
Select all use your configured shortcuts.
The selected field shows its Copy shortcut. A terminal's native Copy command
uses the terminal's own selection.

Without a desktop clipboard, such as over SSH or in a browser VM, a copy also
goes to the terminal as OSC 52. A terminal that supports OSC 52 puts the text
on your computer's clipboard.

### The set panel

Press Ctrl+B. Use the arrows to select a score or session, then Enter to open
it. Press 1 to 9 to open the score that holds that number on the strip. Space
folds a section. Esc returns to the editor. Use `+` and `-` to change the
panel size.

Ctrl+W closes the selected score's tab, which need not be the one in the
editor. It saves the edits first, as Ctrl+W in the editor does, and the row
stays selected. A score that is not open says so. The panel follows the
close-scene key when you rebind it.

The panel's foot shows the selected row's details under its own rule: the
name, its language, its strip number and open state, the `@` fields its
leading comments carry, and when it was last saved. The block follows the selection with no
key of its own. A tape's row shows its recording time, and the sessions fold
its count. The hint rows at the panel's bottom name the open, strip and
filter keys.

Press `/` to filter the scores: type, and the panel hides the scores the query
does not answer. A query matches a name or any `@` field value. Enter leaves
the filter standing and moves to the first match. Esc restores the full list.
The sessions fold is never filtered. The box shows its caret while it types.
When the query matches nothing, the row says no match and blinks, so an empty
list cannot read as an empty folder. While a filter stands, Backspace takes the
box back up and deletes from the query. It never starts a delete of a file. In
vim mode `/` opens the box typing, as Vim's own search does. Every letter types
at once, `j` and `k` included: the insert mappings of the score do not reach
the box. Esc leaves typing, and `j k h l` walk the list again. Press `i` or
`a` to type.

Delete asks for confirmation before it removes a file. Confirming also discards
its unsaved edits, and cancels its launch that still waits for a cycle line or
its sounds. Deleting the last open score opens the next score in the
list, or the one before it at the end; with no other score, a new empty score.
Studio does not delete the active session tape. Keep a separate backup of sets
you want to preserve.

A score's details block says empty when it holds nothing but whitespace.

### Prebakes

A prebake runs setup code before scores. Open the global or local prebake from
Options > Global prebake or Options > Local prebake, or from Settings. Learn a
key for either on Settings > Keybinds. The global file is
`<rustel-config>/prebake.strudel`. The local prebake
is stored in the set. Studio runs the global code first, then the local code.
Opening another set runs its local prebake. Helpers from the last set's local
prebake do not pass the check there.

Update checks and saves the prebake, then applies it to the playing score. It
does not start playback when Studio is stopped. Use `globalThis` or `register`
to share helpers with scores. A top-level `const` is local to its setup run.
Sample loading is allowed in a prebake. Transport changes, live MIDI input,
and `initHydra` must stay in scores. A prebake may still define a helper that
wraps them, such as `window.bpm = b => setcpm(b/4)`: the call runs in the
score that calls the helper. Choose Edit > Copy with prebakes (or bind
`copy-with-prebakes` in Keybinds or Vim mappings) to copy the active score with
only the built-in extension and prebake definitions it uses (and their
dependencies) inlined.

A write that replaces a name the engine owns, such as `window.note = …`, runs
and is kept. The footer names the write once, so you know what every score
after it means by that name.

### Script imports

A score or a prebake loads a helper script with
`await import('https://glossing.dev/scripts.js')`. Studio runs the script as
setup code before the text with the import.

Studio loads a script only from an origin you trust. The first update of such
a score stops with `https://glossing.dev is not trusted`. Press Ctrl+O, go to
the Permissions page, and press Enter on the origin: the refused update runs
again by itself, so the score loads with no second keypress.
Each origin reads `on` or `off`: Space flips a row in place, so you can take
a trust back without the origin leaving the page. Studio keeps the trusted
origins in `studio.json`. Press `d` on an origin to remove the origin.

### Native orchestras

The Permissions page also holds the `native orchestras` switch, which starts
on each run. Csound playback requires the library. Space turns the switch
off for the run, and a score that loads an orchestra while it is off stops
with `Csound is not permitted`. Press Enter on the switch and the refused
update runs again by itself. Studio does not save this switch. See
[Csound](csound.md) for what an orchestra can do.

Turning the switch off blocks later orchestra use. A playing orchestra
continues until you stop playback or accept another score.

The first update after you trust an origin fetches the script. The update
waits for the fetch, 8 seconds at most. Studio fetches each script one time
per launch, so an import needs the network. For a set you play offline, paste
the script into a prebake.

A score plays with the names from its own imports. Suppose two scripts each
define `.sc()` in a different way. A scene with the first import gets the
first `.sc()`, and a scene with the second import gets the second, in any play
order. A name from one script only stays available to every scene. An import
in a prebake shares all its names with every score in the set.

The script runs in the score sandbox, with the limits of a prebake. A helper
that needs a browser page does not work. [KabelSalat graphs](kabelsalat.md)
run through `K` or `worklet`; graph node names are local to the graph. Studio does not
check a score with an import, or a score in a set where another scene has
one, for unknown function names: the script defines names Studio does not read
before the script runs. See
[Script imports](../SECURITY.md#script-imports) for the security rules.

### Samples and media

A score's `samples()`, Hydra images and Hydra videos load only from a source
that you allow. `raw.githubusercontent.com`, `strudel.b-cdn.net`,
`shabda.ndre.gr` and `cdn.freesound.org` are always allowed. They serve the
`github:`, `bubo:` and `shabda:` shorthands, the default banks, and the
freesound sounds that shared scores name. They have no row on the page. With
`--strict-sample-origins`, they are off for what a score asks for during the
run. The default banks still load.

When a score loads a file that no source allows, the score plays without the
file. The folder of the file comes onto the Permissions page as `samples off`.
Press Enter to allow the folder and all addresses below it. Space turns a
source off or on, and `d` removes it. A source turned off or removed takes
the banks it allowed, and their files no longer load. Packs you imported in
Settings stay.

Press `e` to edit a source. The text sets what the source allows:

- A domain, such as `github.com`. It allows HTTPS from that domain and its
  subdomains.
- An address, such as `github.com/me/kits/`. It allows HTTPS from that
  address and below.
- A full address, such as `http://localhost:8000/`. Plain HTTP and a server
  on this computer need the full address.

The edit must still allow what the row allowed, so a typing error cannot
allow a different site. To allow all of `github.com/me/kits/808/`, cut it
down to `github.com`. A script origin stays exact, and `e` does not edit it.

The `local:` row is the folder that `samples('local:...')` reads. Hydra also
reads a file from it when the set folder does not have the file. The row
comes onto the page when a score asks for a `local:` file, or when a folder
is set. Press Enter to choose the folder, and `d` to forget it. With
`--allow-local-samples`, the folder of the flag is used for the run.

Studio keeps the sources and the folder in `studio.json`. If an update
stopped on a refusal, it runs again when you give the permission. Otherwise
the next update reads with the new permission. A redirect must reach an
address that an allowed source allows. See
[Sample access](../SECURITY.md#sample-access) for the rules.

## Checking and playback

Studio checks the source after a short typing pause. The first-error command,
Shift+F3, moves the caret to the first reported problem. Legacy terminals use
the fallback shown in the menu. Open the Log for the full message. A failed
update does not replace the last good score.

The readiness indicator shows whether sounds are ready, loading, or failed.
Click it to open the Log. It cannot predict every sound that code will select
at runtime.

The default playback load mode waits for the first two cycles of sounds. An
old score keeps playing while a new score loads. Stop cancels a pending update.
In asynchronous load mode, notes whose sounds are not ready can be skipped.
Change this option under Settings ▸ General ▸ Playback. The wait includes the
VST3 plugins of the score: see [plugins](plugins.md#load-time-and-memory).

During playback, Studio marks each mini-notation value while its note sounds.
In an `arrange` call, Studio also marks the cycle count of the section in
play, so you see your place in the song:

```js
arrange(
  [8, note("c2*4")],
  [4, note("c2*4, g3*8")]
)
```

The `8` stays marked for 8 cycles, then the `4` for 4 cycles. A section needs
the form `[cycles, pattern]` inside the call to get a mark. A section with no
sound has no mark.

### Launch timing

The launch setting selects immediate playback or the next beat, cycle, two
cycles, four cycles, or eight cycles. It applies to updates and pad launches.
Choose the setting before you launch the next scene.

To start the score at cycle zero, use Ctrl+Shift+S or Shift+F5. To make this the
scene default, enable Rewind on Play with Ctrl+Shift+U, or Shift+F7 in a legacy
terminal. The scene strip marks this setting with `⟲`.

### Auto evaluate

While the set plays, an edit can apply itself. Turn auto evaluate on under
Settings ▸ Live coding. It is off by default: an update is a deliberate
press.

An edit applies only after you rest. The typing pause sets how long: 250 ms,
500 ms, 1 s, or 2 s. The default is 500 ms.

Only a clean edit applies. Text that fails the check is refused, the last
good score keeps playing, and the footer says why. An applied edit writes
the score's file and never flashes the pane: a flash confirms a keypress,
and nobody pressed anything.

The launch setting names the line an applied edit waits for, the same line
an update waits for. With the launch row off, the edit plays at once. Beat
or cycle holds it for the line the row names, and the header shows the
`» scene` countdown while it waits.

Auto evaluate works while the set plays. A stopped set stays stopped, so
Ctrl+S remains how playback starts. While one score plays, the pause applies
an edit of that score alone: an edit of another score of the set stays in
its file, and the evaluate key is the one that runs it.

### External changes

Another program can edit score files in the set. Choose watch external changes
in Settings ▸ Live coding. Off is the default.

`sync` watches the score in the active tab. It puts the file's text in the
editor and leaves the playing score alone.

`sync & eval` watches every score file in the set folder, in any language, and
every open score. When a file is saved, Studio opens its tab, or selects it if
it is already open, and evaluates the text as an update would. It plays even
when the set is stopped.

Studio checks each watched file's size and modification time ten times a second
and reads it after a change stays put for one check. A save made by Studio
itself is ignored.

A save from another program that changes the text replaces the open editor's
text, including edits that are not saved yet. Studio does not merge the two.

### Sync with score metadata

A score can name its own file. Sync with score metadata, under Settings ▸ Set,
is on by default. An update renames the score's file to its @title field. A
save from another program keeps its file name until your next update:

```javascript
/*
  @title night drive
  @by you
*/
$: s("bd sd")
```

The characters a name may not hold turn into dashes, and both ends are
trimmed. A name another score or file already holds is not taken. The ribbon
says so, and the file keeps its name. A score with no @title is left
alone.

A @lang field of `strudel`, `mondo` or `tidal` names the score's language the
same way. The update reads the text in that language, and once the text is
clean in it the file takes its extension. Tidal writes its fields as `--`
lines:

```text
-- @lang tidal
d1 $ s "bd sd"
```

Studio ignores `@lang mini`. With the setting on, a Scene menu language
rewrites the score's @lang field to match, in the language's own comment. A
language that cannot read the comment the field sits in removes the line.

### Stopping

The first Stop lets envelopes and effect tails finish. The transport shows
STOPPING during this time. Press Stop again to cut the sound. An update during
a tail starts the new score.

## Devices and audio

Press Ctrl+P to select audio output, audio input, or MIDI devices. Choose
`silent` output to edit and run the transport without a sound card. Use
`rustel devices` outside Studio for detailed device information.

### Audio in

Audio input starts with no device selected. Select an input in Devices, or use:

```sh
rustel studio song.strudel --input Scarlett
```

Use `s("in")` for input channel zero or `s("in:1")` for channel one. With no
input selected, these sounds are silent. Use the mixer to adjust input gain.
Select no input again to close the input stream.

Input sounds use live audio. To reverse audio or select a fixed region with
`begin` and `end`, record a sample first. Do not expect a live input to behave
like a stored sample.

### Audio out latency

Open Settings ▸ General ▸ Audio out. The **audio out latency** row sets the
output buffer. Automatic lets the device choose. A smaller buffer reduces
latency but can cause crackles. A larger buffer gives the device more time.
The display shows frames, milliseconds, and the size the device accepted.

You can also start Studio with `--buffer-frames`, from 32 to 16384 frames.
Input buffering adds its own delay. Check the selected device and sample rate
when comparing latency between systems.

### Clock sync and external output

Press Ctrl+P and use Tab to go to the MIDI tab of Devices. The `clock in`,
`clock out`, and `offset` rows are below the ports. Press Left or Right on a
clock row to select a port. The `clock in` row offers only the ports with a
ticked `in` box. The `clock out` row offers only the ports with a ticked `out`
box.

The `offset` row sets a global MIDI output latency offset (`-500` to `+500` ms;
negative sends earlier, positive delays) using Left/Right or `-`/`+` (1 ms),
Shift+Left/Right or `[`/`]` (5 ms), and `0`/Delete to reset. On any output port
row, `-`/`+` and `[`/`]` set a per-port override and Delete returns to `global`.
The effective offset applies live to both `.midi()` output and `clock out`.

Incoming clock can control tempo, but does not start the score. While it is
active, its tempo takes precedence over the score tempo.

Scores can send MIDI, OSC, and serial output. Device errors appear in the Log.
Stop sends the relevant note-off messages. See [hardware](hardware.md) for
ports, controllers, permissions, and platform setup.

### Link sessions

Press Ctrl+P and use Tab to go to the `link` tab of Devices. It holds one
checkbox. Press Space to join the session on the local network, or to leave
it. The row then shows how many others are in it, and the tempo it runs.

The session is off at each start. Joining is a thing done on purpose, because
it puts this studio on a grid that other machines run. Start Studio with
`rustel studio song.strudel --link` to join before the first evaluation.

While the session is on, its tempo and its play and stop states are shared.
A session that starts playing starts this studio. A session that stops stops
it. When this studio starts or stops, the session is told the same. A new
tempo from an evaluation is given to the session, and a tempo change made
elsewhere is followed here.

Two players on the same computer can share a Link clock even when the
computer has no default network route.

The Link session and the MIDI clock in are two outside clocks. Only one of
them leads. Join the Link session, and the clock in is released.

## Reference

Two shortcuts open the reference panel for the caret position:

- **Ctrl+F** shows what you can write at the caret. In an empty argument that
  takes a list of values, such as `warpmode(`, it lists the values. In a
  string, it lists the names that fit, such as sounds, scales, chords, or
  colors. After a `.`, it lists functions. On a word, it searches the
  reference for that word. Elsewhere in a call, it opens the documentation of
  that function, as Ctrl+D does. Outside a call, it opens the reference to
  browse and search.
- **Ctrl+D** opens the documentation of the function at the caret. Inside an
  argument, this is the function that takes the argument. Inside a string, it
  lists the names that fit, as Ctrl+F does.

A Mondo or Tidal score has no call brackets, and Ctrl+F reads its arguments
the way the language writes them: `s b` in Mondo or `s "b"` in Tidal lists
sounds. A chosen function goes in as its name, as in `# fast`. In a Tidal
scene, a name Tidal spells its own way finds the entry it stands for:
Ctrl+D on `up` opens `note`.

**Ctrl+Space** does the same as Ctrl+F in a terminal that sends it. macOS
keeps Ctrl+Space for input sources by default. The menus and Settings show
Ctrl+Space only where Studio expects it to arrive.

Hydra code has its own names. `osc`, `noise`, `shape` and `src` are shader
sources in a Hydra statement and pattern functions in pattern code, so the
panel follows the statement at the caret:

- In a Hydra statement, Ctrl+F and the suggestions list only Hydra names,
  under the `hydra` heading. Ctrl+F outside a call browses all of them.
- In pattern code, they never list a Hydra name, not even for `tag:hydra`.
- Ctrl+D opens the entry in the language of the statement: `osc` in
  `osc(10).out()` is the Hydra source.

A statement is Hydra code when the score calls `initHydra()` and the
statement starts with a Hydra name, such as `osc`, `src`, `o0`, `s0` or
`render`. The argument of `H()` is pattern code. On an empty line, or while
you type the first name, the statement above decides: below
`await initHydra()` or a Hydra statement, the list is Hydra.

Use arrows to select an item. Enter uses the selected item as shown in the
footer. Depending on the view, it inserts text or copies an example. Esc goes
back or closes the panel. Search filters such as `tag:vis` and `tag:snippet`
find visualizers and reusable snippets.

A function with more than one name has one row. The row shows the name your
search text matches best, and a line under the row lists the other names after `also:`. Enter
writes the name the row shows: search `cutoff` and Enter writes `cutoff`,
search `lpf` and Enter writes `lpf`. When two names differ only in case, the
row shows the camelCase name. A capital in your search text selects the names
with this capital first: `cycleS` puts `cycleStruct` before `cyclesPer`.

Settings ▸ Reference has one switch for each of seven kinds of entry. All
seven are on by default. Turn one off to hide the kind from the reference and
the suggestions:

- **OSC / SuperDirt**: controls only SuperDirt or another OSC receiver reads,
  plus `osc()`, `oschost` and `oscport`.
- **serial**: `serial()`.
- **FM routing matrix**: `fmi11` to `fmi88`. The operator controls, such as
  `fmi`, `fmi2` and `fmh`, stay listed.
- **bind & join**: `bind`, `innerJoin`, `appLeft` and the rest of the family.
  You use them to write new pattern functions.
- **pattern internals**: `withHap`, `splitQueries` and other hap plumbing.
- **KabelSalat**: `K()`, `S()`, graph nodes and inputs such as `sFreq` and
  `sGate`. This setting does not change score playback.
- **Hydra**: the Hydra names, plus `initHydra()` and `clearHydra()`. This
  setting does not change the visuals.

A hidden kind stays in reach. `tag:osc`, `tag:serial`, `tag:fm_matrix`,
`tag:bind`, `tag:internals`, `tag:kabelsalat` and `tag:hydra` list the kind
anyway, and Ctrl+D still opens the documentation. `tag:hydra` lists Hydra
names only in Hydra code.

In the panel, Tab goes to the next tab. The examples tab has parts, tracks,
sound design, and Hydra visuals. The generator tab makes new music from a
direction, such as Acid current. In both tabs, Space plays the music and `c`
copies the code. A copy does not change the score. Paste the code into the
score, then update the score. In the generator tab, `g` makes new music and
`v` makes music like it, and both play it at once. Over a playing score, the
footer says `previewing the snippet under the score`, and generated music
starts on the next cycle.

The vst tab lists the VST3 plugins in the plugin folders. Right arrow loads a
plugin and opens its row onto two rows under it: its presets and its
parameters. Right arrow on one of the two makes that half the view of the
tab, with a trail on the search line - `Serum > presets` - and its own
search. Left arrow and Esc go back to the plugin list. In the parameters
view, right arrow on a group shows its parameters, and left arrow closes the
group first. A parameter row shows the name a score writes, the title and
the default.

In a `.vst()` or `.vsti()` call, Ctrl+F completes from the plugin host. The
first string lists the plugin names: a part of a name finds the plugin, and a
plugin of a known kind shows only for its own call. The object lists the
parameter keys of the plugin, each with its title and default, when the plugin
has loaded.
The string of `preset` lists the preset files of the plugin.
In Mondo and Tidal the same lists follow the words of the call: the word
after `vst` or `vsti` lists the names, a key place lists the keys, and the
word after `preset` lists the presets. A picked name or preset goes in
quotes, and a picked key takes its default value, as `depth 0.5` in Mondo
and `"depth" 0.5` in Tidal.
Type to search the plugins by name. In the view of a half, the search finds
its rows: parameters by name, title or group, presets by name. Enter on a
plugin writes
`.vst("name")` for an effect and `.vsti("name")` for an instrument at the
caret. With the caret in the arguments of a call, the new call goes after
that call's `)`, not inside it. An empty `.vst(` takes the name only. A call
with no `)` yet must be closed first. Enter on a parameter writes the
parameter with its default, and Enter on a preset writes `preset: "name"`.

F12 enables Piano mode. Use it to enter notes from the keyboard. Leave Piano
mode before you use those keys to edit ordinary text.

## Samples

Open the Samples tab in Reference to browse banks. Right expands a bank and
Left folds it. Space starts or stops a preview. Enter inserts or copies the
selection; check the footer for the current action.

Alt+A turns on auto preview. The up and down arrows then play each row the
cursor lands on. It works on the Samples, Chords and Scales tabs. Studio keeps
the choice in `studio.json`, so it stays on for the next session. Press Alt+A
again to turn it off. The foot of the list names the shortcut beside the move
keys, and the volume row says `auto on` or `auto off`.

Drag and drop an audio file or folder into the terminal window running Studio
to import samples. You can also add folders and packs in Settings ▸ Samples.
Samples in the set folder are discovered automatically. Use File ▸ Copy
samples into the set when you need a portable set. A dropped `.vstpreset`
file goes to the preset folder of its plugin. See
[Plugins](plugins.md#presets). A dropped `.mid` or `.midi` file becomes a new
score scene, and File ▸ Import MIDI does the same from a path you choose.
The MIDI file is not changed. The import writes JavaScript, so it
needs JavaScript mode.

The sample view supports alias changes and file deletion. Check the
confirmation before deleting a file. An alias must not replace an existing
bank name. See [local samples](local-samples.md) for folder names, bank aliases,
and stable sample order.

The disk cache stores downloaded files and their decoded sound. The decoded
sound takes 2 GiB at most, and the oldest goes first. The cache is separate
from decoded samples held in memory. Use the Samples settings to fetch
imports, cache samples, or clear the disk cache. Clearing the cache requires
confirmation. A later use can download the files again.

## Sliders

Use `slider(value, min, max, step)` with literal numbers:

```js
$: s("bd sd").gain(slider(0.5, 0, 1, 0.01))
```

Update the score to activate its controls. Drag a slider, scroll over it, or
press Alt+Up / Alt+Down with the caret on it. Keyboard changes use its step.
A live change updates the code and is recorded in the session tape.

A slider placed directly on `gain`, `lpf` or `lpq` also moves notes already
sounding. An exact move takes 5 ms. With slider smoothing on in Settings, a
mouse move takes 35 ms. With a lowpass envelope on the same note, such as
`lpenv` or `lpattack`, an `lpf` slider changes from the next note. A slider
that is the value of a plugin key moves the parameter value at once: see
[plugins](plugins.md#names-and-values). Any other control changes from the
next note.

Ctrl+J opens the quick action at the caret or selection. On a number, it can
create a slider. On a slider, it can change or remove the control. When two or
more lanes are selected (including from Vim Visual mode), it folds them into a
single `stack(...)` lane while keeping comments and muted lanes silent. When
the caret or selection sits on a `stack(...)` or `.stack(...)` lane, it splits
the voices back into separate lanes and carries any trailing method chain onto
each voice. Selecting a subset of voices inside a three-or-more voice
`stack(...)` also offers pulling just the selected voices out into separate
lanes. The action is not offered when the score has a syntax error, or when the
edit would change which lanes play: for example, a soloed lane with one that is
not, or a named lane when another lane has the same name. These source edits
require an update before they change playback.

The sliders page in Settings can bind a MIDI knob or controller axis to a
slider. The keybinds page can bind a button to any studio action, Update and
Stop included. See [hardware](hardware.md) for setup. Terminals that report
pixel positions give finer mouse control; other terminals use cell positions.
A drag lands on a whole number when the cell or the pixel under the pointer
holds one that the slider's steps reach.

## Knobs

View ▸ Knobs or ^⇧K opens a column beside the score. It reads the call the
caret is in, and its top row names that call. Its numbers show as sliders:
each plain numeric argument, each `slider(...)` argument, and each numeric
entry of an options object. A plain argument goes by the name the reference
gives it, such as `frequency` for `lpf(800)`. A different call under the
caret moves the rails with it. The column stays while you edit. Esc returns
the keyboard to the score, and ^⇧K closes the column. A terminal that cannot
tell ^⇧K from ^K uses View ▸ Knobs.

Options objects belong to calls that take them, such as
`set({ cutoff: 800, resonance: 5 })` and `vst("Name", { mix: 0.5 })`. An
audio control such as `lpf` takes a number: `lpf(800)` has a rail, and
`lpf({ cutoff: 800 })` has none, because the engine refuses that note.

A rail writes the score in place as you move it. If the score already holds
a `slider(value, min, max, step)`, the rail moves its value argument and
keeps the call, and the change sounds at once. The score is the master. The
column only edits what is written.

A plain number that the engine reads as a pattern also sounds at once while
the set plays, with no update and with auto evaluate on or off. That is the
number of an audio control, such as the `4000` of `lpf(4000)`, and each
number of a function such as `pg(0.8)`, `fast(2)` or `seg(4)`, and the
distortion of an `FX` waveshaper such as `soft(4.5)`, and each entry of
a plugin's options, such as the `0.111` of `vsti("Diva", { output: 0.111 })`.
The first move installs the playing score again, unchanged, with that
number live. Edits you have not evaluated stay out of the sound. After that
each move sets the number, as a slider does. Any other number in an options
object, a number in the other places of a plugin call, or a number of a
function defined in the score sounds at once while the set plays and auto
evaluate is on, with the next update. A stopped set, or auto evaluate off,
keeps the typing pause. While the set plays, a plugin key that a rail
turns on sounds at once, as an update of its own, when no other edit waits
for an update.

While the set plays and auto evaluate is off, a rail that the next update
must carry is muted, on a dashed rail, with "not live" beside its value.
Its hint says "plays after an update", or "⌫ off · plays on update" for an
entry with an off stop. That is a number the playing score
does not hold yet, such as the `8` of a `seg(8)` you typed and did not
evaluate, or a number no live cell can stand in for. The move still writes
the score.

A number with no `slider(...)` gets bounds the studio works out:

- A plugin parameter travels 0 to 1, the numbers a `vst` call takes.
- A function or a control travels the numbers its reference gives it. A
  count moves in whole numbers: `seg(16)`, `ply(3)`, `chop(8)` and
  `euclid(3, 8)` never land between two. A speed such as `fast(1.5)` moves
  in quarters, a place in the cycle such as `off(0.125)` in sixteenths, a
  chance such as `degradeBy(0.3)` in hundredths, and `lpf` from 20 to 20000
  Hz on a log scale. A number past the travel, such as `seg(128)`, widens
  it.
- Any other number up to 1 travels 0 to 1. A larger number travels from 0
  to a round number at least twice its value, in whole steps when it is a
  whole number. A negative number travels the same way below zero.

The bounds stay put while the caret stays in the call, so a value pushed to
the top does not widen its rail. Each rail keeps its row too: an entry that
goes off, comes back or moves in the object does not push the others. Press
Enter to set your own bounds. The studio keeps them for that call name and
parameter.

← and → move a rail one notch, as the score's own sliders move. A notch is
one step on a rail of up to 200 steps. On a longer rail it is about a
hundredth of the travel, in 1, 2 or 5 steps times a power of ten, and on a
log rail a hundredth of the travel. A notch stops on its own grid, so a
value with a fraction, such as 16.3, comes back to 16.5 and 17. Shift+← and
Shift+→ move one step. A drag lands on a whole number when the cell or the
pixel under the pointer holds one that the rail's steps reach. It holds the
rail it started on: the pointer can leave the column, and the rail follows
it until you let go.

Hold Shift or Alt while you drag any slider for a fine drag: a rail of the
column, a score slider, the expanded slider or a desk fader. The value
stops jumping to the pointer and moves a tenth as far as the pointer, from
where you took hold. Let go of the key and the drag goes on at full speed
from there, with no jump. Some terminals keep a Shift or Alt drag for their
own text selection. Press f in the column or in the expanded slider to lock
fine drags on, and f again to turn the lock off. The column's title says
"fine" while the lock is on, and the status line says "fine" during a fine
drag. A press on the off stop still turns the rail off. A fine drag that
took hold moves past it to the rail's minimum.

The far left of a rail is an off stop. On an object entry it takes the entry
out of the score and leaves its comments where they are. Backspace or
Delete does the same. The column's last two rows name the keys: the first
for the rail under the hand, the second for the call. The rail dims at the off stop, and a move right writes the entry back
as it was. If you edit the call while the entry is off, the entry comes back
at the front of the object. A plain numeric argument has no off stop,
because the call needs it. Home moves it to the bottom of its rail.

Press Enter to type an exact value, with min, max and step in the same form. A
value below min or above max moves that bound to it. The form writes what the
score keeps: a plain number changes the literal, and on a
`slider(...)` argument it rewrites the call's own bounds.

On a `vst(...)` or `vsti(...)` call, press `a` for the plugin's parameter list.
It opens over the score beside the column. Type to search, and press Enter or
click a name to add it as a rail at its default value. The wheel and the
trackpad scroll the list. Plugin values show and write three decimals at
most. The choice is kept in the studio's settings, so the same plugin shows
the same rails in every set. Delete in the list forgets a kept choice, and
Delete on a kept rail that is off takes it off the column.

Before you choose, a plugin call shows up to 10 suggested rails, off until
you move one. A host cannot see a plugin's window, so the studio ranks what
the plugin tells it: the dry/wet mix first when the plugin names one, then
the continuous parameters in the plugin's own order, then its switches and
lists, which are mostly modes and settings. A bypass, a program change and
the MIDI controller stand-ins some plugins add are left out. The first rail
you add or take off starts your own list from the suggestions you kept.
Press `r` twice to drop your list and get the suggestions back. Any other key
between the two keeps your list. Values in the score stay as they are.

A call whose options the reference documents, such as `_pianoroll`,
`scope`, `spectrum`, `lfo` and `env`, shows up to 10 of its documented keys
as rails, in the order of the reference. A key the score does not hold is
off until you move it. It comes on at the value the call already uses, so
the sound and the picture stay the same until the next move. For a painter,
that is the value the terminal uses. A key with no such value, such as
`sync` of `lfo`, is in the `a` list only, and it comes on at the middle of
its travel. A key written by its alias, such as `a` for the `attack` of
`env`, or in another case, is that key. Press `a` for the full list. Enter
or a click adds a key, and a call with nothing in it, such as
`_pianoroll()`, gets the object. A key the score already holds stays as it
is. A key that takes text, such as a colour, a key the terminal ignores,
and the FX stage index `fxi` have no rail.

## Score outline

View ▸ Score outline opens a column beside the score. It shows the score as a
tree: each statement, each call of a chain and each argument with parts of
its own. A part in the theme's native colour runs without the script engine.
A part in the script colour needs it, such as an operator, a loop, or a call
that only JavaScript has. The column reads the score again when the text
changes, and only while it is open. While the text does not parse, it keeps
the last tree. Its title says what ran the score, native or script, once the
score plays as written, and "not run" before an update. The colours of the
tree read the text alone. A bar in the accent colour marks the statement that holds the caret. ↑ and ↓ choose a node, Enter or a
click puts the caret on it, and Esc returns the keyboard to the score.

The memory breakdown says the same for the whole score in one word: native
or script.

## Mixer and limiter

Press F4 to open the mixer. Change master volume with Ctrl+Shift+Up / Down.
If the terminal takes those shortcuts, Ctrl+F11 (the left key) lowers the
volume and Ctrl+F12 raises it. If the terminal or the desktop also takes one of
those keys, Studio uses a spare function key; the keyboard help shows it. You
can also drag or scroll the master meter. This changes output volume without
editing the score.

`orbit(n)` sends a track to an effects bus. In the mixer, choose the output pair
for each orbit. If that pair is unavailable, it falls back to the main pair.
A take records the main pair; it is not a recording of all separate outputs.

To protect the master output, use Transport ▸ Add limiter to set. In the
limiter's mixer strip,
change the ceiling with arrows, use `c` to change mode, and use `b` or Enter to
bypass it. Backspace removes it. With makeup gain on, the default, the limiter
lifts its ceiling to full scale: a lower ceiling limits harder and the master
gets louder, never past 0 dBFS. Turn makeup off in Settings > Limiter to keep
the master at or below the ceiling. The set remembers this limiter. The default
limiter setting affects new or unconfigured sets. A score's `.limit(...)` is a
separate effect.

Audio settings on the General page also set the maximum polyphony. More voices can use
more CPU. A score can override the limit with `setMaxPolyphony(...)`.

## Visuals

The View menu opens the two visuals docks. Use `e` to change a dock's edge and
`+` or `-` to resize it. Use its controls to choose a scope, spectrum, events,
mixer, or another visual. Follow the footer for actions in the selected view.

A video widget plays a video sample's picture in its slot. Use the arrows to
pick which clip feeds it, from every video the set sounds. Press Enter and the
clip opens a window of its own on the desktop, in sync with the sound, and the
widget folds to a note. Press Enter again, or close the window, and the clip
comes back to the dock. Windows are placed and sized by hand, one per clip,
and none of it outlives the studio.

Scores can also contain inline visualizers. Use the visualizers switch in
Settings, or View > Inline visualizers, to show or hide them. Bind a key for
Inline visualizers on the Settings > Keybinds page. Visual settings control
their appearance and opacity. See [Hydra](hydra.md) for shader visuals and
backgrounds. Visuals stop advancing when playback stops.

## Themes

Press Ctrl+T to choose a theme. Type to search, use arrows to select, and press
Enter to keep the selection. Ctrl+N creates a user theme. Ctrl+E edits one; an
edit to a built-in theme creates a user copy. Ctrl+D asks to delete a user theme.

The theme documents, except rustel-dark, and the Rust that draws them, live in
[rustel-studio-themes](https://github.com/tzfm/rustel-studio-themes).
The default build includes the extra documents. A build without the `themes` feature keeps `rustel-dark`.

User themes are JSON files in `<rustel-config>/themes/`. `--theme` accepts a
theme name or a path to a theme file, such as `--theme ./midnight.json`. You
can list themes or select one at startup:

```sh
rustel studio --list-themes
rustel studio --theme rustel-dark song.strudel
```

### Minimal user theme

Save this example as `<rustel-config>/themes/my-theme.json`, then select it in
the theme picker:

```json
{
  "background": "#121419",
  "surface": "#181b22",
  "overlay": "#1f2430",
  "foreground": "#e2e7ef",
  "muted": "#5b6371",
  "rule": "#303640",
  "accent": "#55d6e8",
  "ok": "#70d98b",
  "warn": "#ffca28",
  "error": "#ff6b6b",
  "selection": "#37465e",
  "selection_text": "#ffffff",
  "mini": "#70d98b",
  "event": "#ffca28",
  "event_inactive": "#7491d2",
  "playhead": "#ffca28",
  "grid": "#373d46",
  "minimap": "#15181d",
  "minimap_viewport": "#2a3140",
  "syntax": {
    "text": "#e2e7ef",
    "comment": "#5b6371",
    "string": "#70d98b",
    "number": "#ffca28",
    "punctuation": "#d986ff"
  },
  "meter": {
    "low": "#70d98b",
    "mid": "#c8e06a",
    "high": "#ffca28",
    "peak": "#ff6b6b",
    "track": "#242833",
    "fader": "#e2e7ef"
  }
}
```

Themes can also use shader effects. A theme cannot grant camera access.
Webcam input is off by default and needs explicit consent in Settings.

Every colour also accepts `reset` for the terminal default and `ansiN` for
palette slot N, so a theme can wear the palette the terminal already carries.
The built-in `terminal` theme is exactly that: a studio that looks like the
rest of your terminal, Kitty scheme or Noctalia template included. It takes
the bright slot 12 for its accent. Its sibling, `terminal-warm`, moves the
accent and the selection to slot 1, so a palette whose bright slot reads badly
as an accent has another to wear. Two things follow from a colour the studio
cannot measure. A theme that keeps `reset` as its ground should set
`event_mark` to `underline`, as `terminal` does, because a tint has no ground
to tint. And the filled chips write the palette's black, slot 0, so they read
best on a palette whose black is dark. A painter that fades a colour toward
such a ground keeps the colour whole, since a fade with nothing to blend into
would otherwise land on the ground itself.

## Settings

Press Ctrl+O. Use Tab to change pages, arrows to select or change values, and
Space to toggle a switch. The General page covers playback, live coding and
the set. The other pages cover samples, controller mapping, key bindings, the
kinds of entry the reference lists, and the origins trusted for
[script imports](#script-imports).
The About page reports terminal capabilities.

The Appearance page holds everything visual: the chrome, the editor's marks,
where the panels dock, and the drawing tier.

The **beat line** row in the Look group adds a thin strip under the header
that keeps the tempo visible from across the room. It follows the header's
own beat clock and the theme's colours, and `←/→` walks its looks: `pulse`
breathes on each beat, brightest on the downbeat, `travel` sends a bright
segment across once per cycle, and `wave` rolls a swell along the line. It
rests as a dim flat line while nothing plays.

The `evaluation animation` row, under `flashing on evaluation` in the Editor
group, shapes the flash a run of code makes when you evaluate it. `normal`
swaps the lines in and out at once. `fade fast`, `fade medium` and `fade
slow` fade the swap in and out. `swipe` fades the flash away behind a soft
edge that sweeps left to right across each line, `zap` hits hard and
evaporates, `steps` dims through four chunky rungs, `glitch` shatters lines
into fast bands of blocks and flips, and `wave` sends a band of light along
each line. `shockwave` blasts a 2D radial Braille ring and damped harmonic
wake from the center of the code, `prism` sweeps a diagonal caustic with
chromatic ghosting and a spectral rainbow tail, `decipher` tumbles characters
through cryptographic and musical glyphs before snapping back with a lock-in
spark, `thermal` cools the lines from white-hot forge light through orange
and crimson embers with rising Braille sparks, and `elastic` kicks alternating
lines horizontally on a damped spring with directional motion-blur trails. All
animations use plain terminal cells and need no graphics protocol. The row
above says which evaluations flash at all.

The Terminal row at the top of the Keybinds page selects the list of shortcuts
that Studio avoids because the terminal takes them. Keep it on automatic unless
Studio detects the wrong terminal. If you select another terminal, the row
shows both names, for example `Windows Terminal (this terminal: kitty)`. The
status line says so too, and the Log has a warning when Studio starts with
such a selection. Studio then does not avoid the shortcuts that your terminal
takes, so some of them can stop working. Press Del on the row to return to
automatic.

To change a shortcut, select its row, press Enter, then press the new chord.
Del restores the default. The panel shortcuts Alt+O, Alt+R, Alt+D and Alt+T
are at the end of the list. The panel footers show the chord you set.

In iTerm2, Option set to Normal composes a character. Studio knows the
characters the profile sends and recovers the Option panel shortcut where
the focused surface uses it. Option+T then focuses the tape timeline, and
the composed character types normally everywhere else. Set Option to Esc+
if you want the raw Alt key instead.

The vst page lists the folders the plugin host reads for VST3 plugins: your
folders first, then the standard folders of the system. Press `a` to add a
folder and `d` to remove one of yours. Enter on `scan` reads every folder and
tests each new or changed plugin, for example after you install a plugin.
Enter on `rescan` empties the scan cache and tests each plugin again. While a
scan runs, the `scan` row names the plugin in its test. The page shows the number of plugins found and the preset
folder, `<rustel-config>/vst`, with one folder of `.vstpreset` files for each
plugin. A row for each plugin ends the page, with its state, and with its
fault when it failed. Space on a plugin row turns its switch
`audio thread only` on or off, for a plugin that breaks on another thread.
The row then ends in `audio thread only`. Before the load or the test of its
plugin, a row has the name of its bundle and takes no switch. A plugin copy
that loads after the change follows the switch. Studio keeps the switches in
`<rustel-config>/rustel.json`, so `rustel play` follows them too. See
[plugins](plugins.md#where-the-audio-runs).

Studio saves preferences in `<rustel-config>/studio.json`. The default config
folder is `~/.rustel`, including `%USERPROFILE%\.rustel` on Windows.
`RUSTEL_CONFIG_DIR` selects another folder. Zen mode lasts for the current
session only.

### Score formatting

Edit > Format (bindable as `format` in Keybinds or `<Action:format>` in Vim
mappings, and served over LSP `textDocument/formatting` and
`textDocument/rangeFormatting`) formats the whole score. With a selection, it
formats the selected line(s), expanding best-effort to the enclosing statement
or lane root so untouched lanes stay as written. The caret stays on its code
and the page does not scroll. With auto evaluate on, the formatted score is
applied after the typing pause. Format on save also runs on update (Ctrl+S).
Strudel quote semantics (`"..."`
mini-notation, `'...'` literal strings, and template literals) and comments
stay intact. A score with a syntax error anywhere is left unchanged, and so is
one whose meaning the result would change.

Settings > General > Formatting controls the everyday options (indent, line
width, method chain wrapping, blank lines between lanes, and format on save).
All formatting rules can also be edited directly under `"format"` in
`studio.json`:

```json
{
  "format": {
    "indent_width": 2,
    "use_tabs": false,
    "line_width": 80,
    "chain_style": "auto",
    "blank_lines_between_lanes": "one",
    "trailing_commas": "multiline",
    "semicolons": false,
    "format_on_save": false
  }
}
```

`chain_style` accepts `auto`, `multiline`, or `compact`.
`blank_lines_between_lanes` accepts `one` (`1`), `none` (`0`), or `keep`.
`trailing_commas` accepts `multiline` or `none`. Custom values set in
`studio.json` are preserved across Settings saves, and stack/unstack quick
actions follow the same indent, lane spacing, trailing comma, and semicolon
rules.

Use Automatic rendering unless you need a specific mode. Available modes
depend on terminal glyphs, colors, image support, and reported dimensions.
An unsupported choice falls back to Automatic. Image rendering can cost more
than text cells. Reduce the frame rate in Appearance settings if visuals use
too much CPU. Check the Log for device or render errors.

### Vim editor keys

The Editor keybindings row selects Default or Vim. Default keeps the usual
editor controls. Vim starts in Normal mode. Press `i` to insert text and Esc,
Ctrl+[ or Ctrl+C to return to Normal mode. The status line shows the mode
beside warnings and errors. Vim uses a steady block in Normal and Visual and
a steady bar in Insert. The caret shape setting applies outside Vim. Studio
saves this choice in `studio.json`.

Vim supports `hjkl`, word motions (`w`, `b`, `e`), `0`, `^`, `$`, `gg`, and `G`.
Use `dd` to delete a line or `:42` then Enter to go to line 42. Counts work
with motions and edits, such as `3j` and `2dd`. Use `a`, `I`, `A`, `o`, and `O`
to enter Insert mode, `d`, `c`, and `y` with a motion to delete, change, or
copy text, and `p` or `P` to put it back. A yank or delete fills Vim's
register, which every scene shares, and leaves the system clipboard alone.
`r` then a character replaces the character under the cursor, and
a count replaces that many. `J` joins the next line with one space, `gJ`
joins it as it is, and a count joins that many lines. `gcc` comments or
uncomments the line, and `gc` with a motion or text object, such as `gc3j` or
`gcip`, its lines. `D` deletes to the end
of the line.
`C` changes that text. `v` selects characters and `V` selects lines.
A selection made with the mouse or with Shift+arrows enters Visual. `d`,
`c`, `y`, `x`, `X`, `D`, `C`, `Y`, `J`, `p`, and `P` act on it. Backspace or
Delete deletes it, and `r` then a character replaces every selected
character. Esc returns to Normal. `.` repeats the last change, with an optional
count. `u` undoes an edit. Ctrl+R in Normal or Visual mode redoes it.
`:redo` then Enter also redoes an edit. `:w` saves the scene without playing
it, and `:wq` or `:x` saves it and closes the tab. Ctrl+D and Ctrl+U move half a page
down and up. A count moves that many lines.

`/` searches forward and `?` backward. Edit > Find opens `/`. Type a regular
expression and press Enter. `n` repeats the search and `N` repeats it in the
other direction; both take counts, such as `2n`. A count on the search also
works: `3/foo` lands on the third match. An empty pattern repeats the last
search. The search wraps and is case-sensitive. It uses the Rust regex syntax
in [regex](https://docs.rs/regex/latest/regex/#syntax), so `\$` finds a literal
dollar sign and `\d+` finds digits. Backreferences and look-around are not
supported. Zero-width matches are skipped.

Text objects select or edit text between separators or across paragraphs.
`vi(` selects inside parentheses, `vi"` selects inside double quotes, and `vip`
selects an inner paragraph. Use `a` instead of `i` to include separators or
surrounding blank lines, such as `va(` or `dap`. These objects also work with
`d`, `c`, and `y`, such as `ci"` to replace a string or `dip` to delete a
paragraph. Supported separators are `()`, `[]`, `{}`, `<>`, single quotes,
double quotes, and backticks.

The Vim system clipboard row in the Vim section of Settings > Keybinds is
off by default. Turn it on to share the register with the system clipboard,
as Vim's `set clipboard=unnamedplus` does. A yank or delete then also fills
the system clipboard, and `p` puts the newest copy from any app. With the row
off, Edit > Copy and Edit > Paste still use the system clipboard. A map
reaches them from Vim keys, such as `vnoremap <Space>y <Action:copy>` and
`nnoremap <Space>p <Action:paste>`.

Vim keys take priority while the editor has focus. Unclaimed keys keep their
Studio action. A pending Vim command or mapping owns the next key. While Vim
keys are on, Docs answers to `gd` through a default mapping, and Wrap has no
default chord. Ctrl+D and Ctrl+U page instead. Settings > Keybinds shows
these Vim defaults. A vimrc line for `gd` replaces the Docs mapping. A learnt
chord replaces the withdrawn table chords, and a learnt chord on Ctrl+D or
Ctrl+U wins over the page motion. Settings, prompts, and other panels keep
their usual controls, except the list keys below. Menus show the shortcuts
available in the current context. In Insert mode, Ctrl+R is reserved for
register entry, which is not supported. Pasted text stays literal. On
terminals without bracketed paste, enter Insert mode before pasting.

The Vim list keys row in the Vim section of Settings > Keybinds is on by
default. Plain `j`, `k`, `h`, and `l` move lists, menus, and help as the
arrows do. Ctrl+D and Ctrl+U page every list panel. A panel command keeps
its meaning. The other menu letters do too. While the row is on, these four
letters navigate menus even when they spell a menu mnemonic. Turn the row
off to keep them for text fields and menu mnemonics. The arrows always work.

A search box in the reference column starts in Command mode while the list
keys are on. `j`, `k`, `h`, and `l` walk the list, and the other letters stay
out of the search. Press `i` or `a` to type in the search, then Esc to return
to Command. Space still auditions the selected row. An anchored completion
starts in Insert mode.

The theme picker and the export sheet use the same modes. `j` and `k` move
the list or the form, `i` or `a` type, and Esc returns to Command. On the
export sheet, `h` and `l` change a choice or a number, and Space toggles a
choice. In Command mode, `p` puts Vim's register into the search or form
and enters Insert. Insert types every letter at once, `j` and `k` included,
as Vim's own command line does. The insert mappings of the score, such as the
shipped `jk`, do not reach these fields. Esc leaves Insert.

### Custom Vim mappings

The first time you enable Vim, Studio creates `~/.rustel/vimrc` if it does not
exist. `RUSTEL_CONFIG_DIR` changes that folder. Built-in bindings remain active
until a map line overrides them. Studio also ships default mappings beneath
your file. Your file overrides them line for line. The shipped mappings
include `U` update, `Q` stop, `]$` and `[$` for `$` labels, `M` for `_`, `jk`
to leave Insert, `gcl` and `gc` to comment, and `gf` for the Reference. The
shipped `<Space>` chords are `V` visualizers, `O` set panel, `H` and `L`
previous and next scene, `P` local prebake, `I` panels, and `1` and `2`
visual set one and two.

Edit the file in your own editor. The Vim mappings path row appears below
Editor keybindings when Vim is enabled. Press Enter to set a full file path,
or Del to restore the default path. Studio saves the path in `studio.json`
and keeps it when you switch between Default and Vim. The file can be a
dedicated Vimscript file or a copy of your Vim or Neovim mappings. The file
name and extension do not matter; Studio reads map lines from the file.

For example, this file searches the score with `]$` and `[$`, types an
underscore with `M`, toggles the inline visualizers with Space V, and leaves
Insert mode with `jk`:

```vim
nnoremap U <Action:update>
nnoremap Q <Action:stop>
nnoremap <Space>V <Action:visualizers>
nnoremap ]$ /\$<CR>
nnoremap [$ ?\$<CR>
nnoremap M i_<C-c>l
nnoremap X hx
inoremap jk <Esc>
```

Studio reads these map commands: `noremap`, `map`, `nnoremap`, `inoremap`,
`vnoremap`, `xnoremap`, and `onoremap`. `noremap` and `map` apply to Normal,
Visual, and Operator-pending mode. Before the left-hand side, Studio ignores
the flags `<silent>`, `<nowait>`, `<buffer>`, `<unique>`, `<special>`, and
`<script>`.

Each map takes a key sequence and a replacement. Replacement keys use the
built-in commands and do not expand other mappings. Use uppercase letters for
Shift, `<C-r>` for Ctrl+R, `<A-x>` for Alt+X, and `<S-Tab>` for Shift+Tab.
Named keys include `<Esc>`, `<CR>`, `<Enter>`, `<Tab>`, `<BS>`, `<Del>`,
`<Space>`, `<lt>`, arrow keys, `<Home>`, `<End>`, `<PageUp>`, `<PageDown>`,
and `<F1>` through `<F24>`. Use `<lt>` for a literal `<`. `<Nop>` disables
the input sequence in that mode. Your terminal must send the keys to Studio
for a mapping to work.

Studio skips a line it cannot use: Ex commands (`:...`), plugin commands,
function callbacks, `<leader>`, `<Plug>`, and unknown key notation. Write
your actual leader key, such as `<Space>V`, instead of `<leader>V`.

A replacement can call a Studio action: `<Action:update>`, `<Action:stop>`,
`<Action:visualizers>`, `<Action:find>`, or a label from the Keybinds page
such as `<Action:toggle inline visualizers>`. The action follows its binding,
so a rebind moves the mapping with it. Pointing the map at the action's key
also works, but it stops following if the key changes. An unknown action name
skips the line.

The stable names for `<Action:...>` are:

- Transport: `update`, `stop`, `rewind-update`
- Menus and surfaces: `menu-bar`, `help`, `settings`, `global-prebake`,
  `local-prebake`, `devices`, `theme`,
  `reference`, `docs`, `piano-mode`, `set-panel`, `mixer`, `visuals-one`,
  `visuals-two`, `visualizers`, `log`, `log-sticky`, `focus-panels`, `jobs`,
  `memory`, `export`, `smart-action`, `split`, `hop-pane`
- Editor: `undo`, `redo`, `copy`, `copy-with-prebakes`, `cut`, `paste`,
  `select-all`, `comment`, `format`, `find`, `first-error`
- Scenes: `new-scene`, `duplicate-scene`, `save-scene`, `record-take`, `record-sample`,
  `rename-scene`, `close-scene`, `learn-pad`, `forget-pad`, `scene-rewind`,
  `previous-scene`, `next-scene`
- View: `word-wrap`, `zen-mode`, `master-up`, `master-down`, `open-set`, `quit`
- Panels: `show-file`, `rename-file`, `delete-sample`, `trim-sample`,
  `focus-timeline`

Names are case-insensitive. The label shown on the Keybinds page also works.

Studio does not run the file as Vimscript; it only reads map lines.
Conditions and function bodies are not evaluated: a map line inside `if` or
`function` is read the same way. Comments start with `"` on their own line.

Studio reloads external edits automatically between commands. An incomplete
key sequence waits up to one second, then uses the matching shorter mapping
or the original keys. A missing file uses built-in bindings. Studio never
overwrites an existing mapping file.

This is a native subset of Vim. It does not load plugins or run Vimscript, and
named registers are not supported.

### On a bare Linux console

The Linux console has limited fonts and colors. Use the legacy shortcuts in
the table above. For a graphical terminal on a local console, one option is:

```sh
sudo apt install cage foot fonts-dejavu-core
cage -- foot -f "DejaVu Sans Mono:size=11" rustel studio song.strudel
```

Run this from the local console, not an SSH session. The compositor needs
access to the seat and video device. Check the distribution's seat setup if it
cannot start. Keep the plain console available when testing a new setup.

## Shared sessions

A shared session is a score that several people edit and play together,
each on their own computer. Shared sessions can run on a local Rustel Studio
host or use [Flok](https://flok.cc),
a live-coding editor people share in the browser. Studio joins a session as
one more person, so nobody needs the Flok page open, and anyone can still
join from it.

To start a session of your own, pick Scene ▸ Collab ▸ Host…. Studio
makes a new session, asks for your name, joins it and copies its link, such
as `https://flok.cc/s/rustel-3f9a1c2b`. Send that link to the others.

To join someone's session, pick Scene ▸ Collab ▸ Join… and type the
session's name or paste its link, or start Studio with it:

```sh
rustel studio --join https://flok.cc/s/my-jam
```

Studio asks for your name, which the others see beside your caret. It keeps
the name and offers it the next time: press Enter to use it, or type
another one.

The session opens in a new scene, on the session's first Strudel pane. A
session with no Strudel pane gets one. To join another pane, add its
number, as in `my-jam#doc=2`. Copying the session link keeps the selected
pane.

You can type while Studio joins. If the shared pane is empty, Studio sends
your edits to it. If you edited while joining and the shared pane already
has different text, Studio leaves the session and keeps your text in the
scene. The other players keep their copy.

In the session:

- What the others type appears where they type it, and your typing reaches
  them as you type.
- Each person's caret shows in their colour, with their name below it. When
  the line below holds code, the name goes after the end of the caret's
  line instead, so it never covers code. Their selection shows in a light
  tint of the same colour. Your own name shows beside your caret, as on the
  Flok page.
- Undo and redo take back only your own edits.
- Ctrl+S plays the session's score for everyone in it, as Ctrl+Enter does
  on the Flok page. When someone else plays it, Studio plays it too, if
  the text they played is in the session's text or is a panic's `silence`.
  Auto evaluate stays off in shared sessions so half-typed edits never
  broadcast.
- Each configured server has a subset, `strudel` or `rustel`. A session
  you host uses the subset of its server, and everyone who joins it uses
  that subset too, whatever their own entry says. A session started on the
  Flok page uses `strudel`. The `strudel` subset refuses Rustel-only calls,
  disables Rewind update and Rewind on play, and dims Rustel-only entries in
  the reference and suggestions, so the score stays playable in the browser.
- Tempo in a shared session comes from the session's own score text. If the
  score calls `setcps`, `setcpm`, or `setbpm`, that tempo plays. If the score
  sets no tempo, Studio plays it at 0.5 cps (120 bpm) instead of carrying
  over a faster or slower tempo from a local scene. Either way the tempo
  stays on your computer: it pushes no tempo change to Ableton Link. Local
  scenes outside a session keep the running tempo when you switch between
  them. MIDI clock input and Ableton Link still own the tempo when enabled.
  Flok has no shared network clock, so each participant's scheduler runs
  locally.
- Samples and helpers in a shared session must be portable across machines.
  Built-in defaults, General MIDI soundfonts, synths, and remote `samples(...)`
  declared in the score itself pass. Local `samples('local:...')` specs, files
  from the set folder, packs from Settings ▸ Samples that the score does not
  import, sounds imported only by another scene, and personal setup (prebake)
  helpers are refused by the checker and marked `[local only]` in the Samples
  tab. A local bank that shadows a built-in default (such as a local `bd`)
  emits a note rather than a refusal because peers still hear the default.
  Bank aliases renamed in Settings apply locally only. Remote `samples(...)`
  in a shared session still go through the normal permission prompt.

Anyone in a session can write its text, so Studio gives that text less
reach than your own scores. A session's score makes sound on your computer
and nothing else, in both subsets:

- It plays synths, built-in samples, soundfonts, and the samples its own
  `samples(...)` calls load.
- It loads no Csound orchestra, SuperCollider code, VST plugin, or script
  import.
- It sends nothing over MIDI, OSC, MQTT, or a serial port, and opens no
  visuals window.
- It changes no theme, and its tempo moves no Ableton Link tempo.

A call it cannot make, such as `loadCsound`, refuses with a message that
says why, and the score before it keeps playing. An export of a session's
scene has the same limits. When you leave the session, the scene keeps its
text, and that text then plays with your own permissions. Read it before
you play it.

Joining a session automatically opens the Collab panel beside the score.
The title row shows the platform and connection status beside the close
button. Below it sit the subset and pane details, the clickable join
link (click to open in your browser), quick actions (Copy link, Copy session
name, Leave session), the colour-coded participant list, and a live scrolling
activity feed of joins, leaves, and evaluations. Toggle it from View ▸ Collab
panel, click `×`, or press Esc while it is focused. It hides automatically
when switching to a non-collab scene and returns when switching back.

To leave a session, pick Leave session in the Collab panel, choose Scene ▸
Collab ▸ Leave (both ask for confirmation first), or close the scene's tab
(the first Ctrl+W asks and the second leaves). The scene keeps its text.
Leaving cancels any play request for that scene that still waits for
setup. If the shared score is already playing, it keeps the session's
permissions when Studio applies a new setup. You can review the score
and play it yourself.

Settings ▸ collab manages your display name and the list of collaboration
servers (0 to many entries, persisted in `studio.json`). The default entry is
Flok (`wss://flok.cc`, `strudel` subset). Press `a` to add a server (name,
URL, and subset), `n` to rename, Enter or `e` to edit the URL, Left, Right,
or Space to toggle the subset, `d` or Delete to remove after confirmation,
and `r` to reset defaults after confirmation. Duplicate server names and URLs
are refused. Removing all servers disables Host… and Join… in the Scene
menu. When one server is configured, Host… and Join… use it directly. When
two or more exist, Studio asks which server to use.

A shared session is not a session tape. The tapes under `sessions` in the
set panel record what you played, and stay on your computer.

Limits:

- A scene joins one pane. Studio does not play the session's other panes.
- In a Flok session, Stop stops Studio locally. A panic on the Flok page
  sends `silence`, which Studio plays like any other update. LAN sessions
  send a room-wide stop.
- Everyone in the session sees your name and your text, and so does the
  server.

### Hosting a LAN session

Both computers use a Studio build that supports **LAN (Troop)**. A host can
add a server in Settings ▸ collab (press `a`, select **LAN (Troop)**).
Give it a name and a bind address, for example
`http://0.0.0.0:57890?mode=anarchy`. A specific local IPv4 address can be
used in place of `0.0.0.0` to select the network interface. Select the
`rustel` subset for native Rustel scores or `strudel` for portable scores.

Pick Scene ▸ Collab ▸ Host… and select this entry. Enter your display name.
Studio opens a shared Strudel scene and copies a session-specific invitation
link when connected. Send the entire link privately to the other player. They
can paste it under Scene ▸ Collab ▸ Join… or run
`rustel studio --join '<invitation link>'`. No standalone server or browser is
needed. The host must keep the shared scene open. Leaving the host scene
closes the LAN relay; guest scenes retain their text.

The host sets the evaluation mode in the server address. All participants can
edit, select and undo their own edits in every mode.

| Mode | Update (Ctrl+S / Ctrl+Enter) |
| --- | --- |
| `anarchy` | Any participant can request the complete shared score. |
| `democracy` | A strict majority of connected participants must request the same score within 30 seconds. Repeat requests from one participant count once. |
| `dictatorship` | Only the host may update playback. |
| `turn-taking` | Participants update in connection order, cycling back to the host. |

The server checks the proposal against the current document. If text changes
before a request arrives, update again once the edits reach everyone.
Ctrl+G (or Ctrl+.) stops the room; every participant can stop playback.
A membership change clears pending votes. The room accepts up to eight
connections. To change the mode, edit the saved server address and host a new
session.

For common musical tempo and phase on the same LAN, each player can enable
Link in Devices (Ctrl+P, Link tab). The room controls evaluation and stop while
Link supplies the audio clock. Actual audio output latency depends on each
device. Use the same audio sample libraries and score dependencies on both
machines.

LAN traffic uses unencrypted WebSockets with a randomly generated invitation
key. Use a trusted private network or encrypted private VPN, and share the link
only with the intended participants. Allow the chosen TCP port through the
host's local firewall if needed. The server applies the existing shared-score
runtime restrictions, and does not execute the score itself. It keeps session
state in memory; save the scene locally to keep a copy.

### Building the LAN client on NixOS

The repository's `flake.nix` and `flake.lock` provide a Linux development
shell for x86-64 and AArch64. The Rust version comes from
`rust-toolchain.toml`, and the full Studio feature set is built using
`Cargo.lock`. Extract the shared source archive and run this from its root:

```sh
nix --extra-experimental-features 'nix-command flakes' develop -c \
  cargo run --locked --profile local -p rustel -- studio
```

The first launch downloads and compiles dependencies. Later launches reuse
the build cache. To join the host directly, append `--join '<invitation link>'`
after `studio`; append `--link` on both computers to follow the same musical
clock. Run inside the development shell so the dynamically loaded graphics
and window-system libraries remain available. A working audio output and
NixOS graphics drivers are provided by the host system.

### Using Flok with Strudel

Open [Flok](https://flok.cc), choose the Strudel target in a pane, and share
the session URL. Both people can edit and evaluate there. For Studio's native
audio and visuals, choose the configured Flok server and join the same link
in Studio. The `strudel` subset keeps the score compatible with the web
editor. Each computer can use either the browser or Studio.

## Remote control

Remote control is off by default. Enable it in Options ▸ Remote control or
start Studio with:

```sh
rustel studio --remote-control
```

The default address is `127.0.0.1:9247`. Studio generates a new token each time
you enable remote control, unless you set a token of your own. Use the
remote-control panel to reveal or copy it. A client must authenticate before
it can send keys or request the screen. An authenticated client has full
control of the Studio interface. Keys from a client use normal editing,
even when Vim editor keys are on.

Studio also writes each generated token to a file named
`rustel-studio-remote-<random>.token` in the system temporary directory. The
file contains only the token. File permissions give access only to your user
account. Studio deletes the file when remote control stops. If the Studio
process ends abnormally, the file can stay on disk. A token that you set with
`--auth-token` or in the panel has no file.

The connection is plain text. Keep it on localhost, or use an SSH tunnel for a
remote connection. Run `rustel studio --help` for listener options. See
[Studio remote control](../SECURITY.md#studio-remote-control) for what the
token grants and the limits of the listener.

## Sessions and replay

A session tape records installed scores, their timing, slider changes, and
stops. The first successful update creates a tape in the set's `sessions/`
folder. Replay does not create another tape.

Use `--no-save-session` to disable tapes. `--save-session debug` also records
rejected updates. `--session-file` selects a file explicitly.

Open a session from the set panel. Alt+T focuses its timeline. Select a block
with arrows and press Enter to play it. Ctrl+S updates an edited block.
Ctrl+W returns to the set.

Use `T` to change a block's duration. Tab switches between seconds and cycles.
Delete asks before it removes a block. You cannot rewrite the active live tape
or a debug tape. Use File ▸ New session to finish the current tape first. This
starts a new tape without interrupting the playing score.

## Recording

### Takes

Press Ctrl+Shift+R, or Shift+F11 in a legacy terminal, to record a take. Press
it again to finish. A take is a 24-bit stereo WAV of the final master mix at
the device sample rate. Studio saves it in the recordings folder. The default folder is
`<rustel-config>/recordings/`. Use the **recordings folder** row in Settings
to change it. With the default folder, a finished take also appears in the
`recordings` bank.

Recording includes the silence between Stop and the next update. A sample-rate
change or a disk error ends the take and adds a Log message. Normal quit closes
the file. Use Transport ▸ Reveal last export or take to find the output file.

Press Ctrl+H to record an input sample. Press it again to finish. The sample
appears in the recordings bank. It uses the selected input, or the system
default when none is selected. You cannot record an input sample and a take
at the same time.

## Export

Press Ctrl+Shift+X, or Shift+F12 in a legacy terminal, to render the focused
score offline. Export uses the text currently in the editor, including unsaved
changes. The global and local prebakes run first, as they do before a score in play, so a name a setup
defines is there for the bounce. The bounce also uses the same samples as
play: the folders and packs in Settings ▸ Samples, the audio in the set
folder, and your bank renames. Live playback continues.
If the export cannot find or load a sound, or the engine refuses a note, the
export fails and names the refusal. The file is still written. The check covers
every note the export schedules, also notes after an early end.
Use Tab and arrows to choose the length, WAV, MP3, or MIDI format, stems, and
output path. Space moves to the next format. Left and Right move to the format
beside the current one.

A MIDI export writes a Type 1 file with 480 ticks per quarter note and a 4/4
meter. It needs a fixed cycle length. Until-silence and the limiter apply to
audio only.

Choose a fixed number of cycles or **until silence**. Until-silence export stops
when audio stays below the threshold for the hold time. The defaults are
**−60 dB for 2 seconds**, with a **10-minute maximum**. Adjust the threshold
and hold time for quiet passages or long effect tails.

Studio exports at 48 kHz. The default output folder is `exports/` in the set
folder. When an export has an absolute output path, Studio remembers its
folder. The export dialog then starts in that folder, in every set, while the
folder exists.

The export limiter starts with the current mixer setting. Changing it in
the export dialog affects that export only. CLI exports do not inherit the set
limiter. Match limiter, duration, sample rate, and voice limit when comparing
an export with another render.

Turn stems on to write a `<name> stems` folder beside the take instead of the
one file. It holds `main.wav` with the same bounce, plus one stereo WAV for
each orbit that sounds, named by its orbit number (`1.wav` for the default
orbit). Each stem is tapped after its
orbit's delay, reverb, filter, duck and fader, before the master limiter, so
the stems sum back to an unmastered main and mastering stays in the DAW. Stems
need the WAV format: turning them on takes the format back to WAV, and MP3
turns them off. The status names the folder, because the take lands inside it.

For an audio export, press Ctrl+Shift+X again to end early. Studio adds a fade
and keeps the audio already rendered. Use Transport ▸ Reveal last export or take to
locate it. Before the first frame of audio, while Studio prepares the export,
the same keys end it with no file.
See [CLI export](cli.md#export) for command-line options.

## Log

Press F9 to open the Log, or Shift+F9 to dock it. iTerm2 keeps Shift+F9, so
there Ctrl+F9 docks it. Esc returns to the editor.
End follows the newest entry. Press `v` to show verbose entries. The file
always includes them.

The log file is `<rustel-config>/sessions/studio.log` unless
`RUSTEL_SESSION_DIR` selects another folder. A record looks like this:

`2026-08-25T18:04:11.482Z pid 1234 warn  [check] refused - line 2: unknown sound "abcde"`

Read the source and line number before retrying a failed update. The header's
warning count shows what still stands: a warning whose condition clears, such
as a score that checks clean again, leaves the count by itself, and a warning
nothing clears leaves it after ten seconds. Opening the Log acknowledges the
count right away. Resolved alerts remain visible as history.
For device failures, check Devices and the [hardware guide](hardware.md).
