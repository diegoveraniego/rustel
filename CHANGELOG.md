# Changelog

## Unreleased

- Tidal adds `d1`..`d16` and `p "name"` lanes, `do`, `where`, statement `let`, `if`, tuples, `:`, `++`, negative arguments, backtick infix, and per-event `theme`.
- Experimental SuperCollider (`.scd`) support on a native Rust DSP engine with SynthDefs, Patterns, server buses and buffers, and JITLib proxies. Strudel scores can define inline SynthDefs with `` scd`...` `` and play them with `.s("name")`, and in a `.scd` scene the Studio events view becomes a post window.
- Studio copies reach your computer's clipboard over SSH and in the browser VM, through OSC 52 in terminals that support it.
- Scores in Mondo (`.mondo`), Tidal (`.tidal`) and mini-notation (`.mini`) files. In Studio, the Scene menu switches a scene between Strudel, Mondo and Tidal, a new scene takes the current one's language, Settings picks the language of a new set, and a `@lang` field names it in the score.
- `rustel studio --lang` replaces `--mini`. Studio no longer opens a `.mini` file: play it with `rustel play`, or write it in Mondo as `s [bd sd]`.
- Plugins in a Tidal score, with their parameters: `vst "ott" "depth" 0.6`. In Mondo and Tidal, Studio completes plugin names, keys and presets, and the vst tab writes its picks as words.
- A Strudel score that fails is no longer retried as mini-notation.
- Vim mode: a yank or delete stays in Vim's register, which every scene shares, and leaves the system clipboard alone. Turn on Vim system clipboard in Settings > Keybinds to share them again.
- Shared sessions: Studio hosts or joins Flok sessions from Scene ▸ Collab or `--join`, with a Collab panel, per-server subsets in Settings ▸ collab, and a sandbox: a session's code makes sound and nothing else.
- `s("blue")` blue noise, also as an `fmwave` modulator. A loaded sample named `blue` plays instead.
- `timeStretch(2)` plays a sample for longer without changing its pitch, and `timeStretch(0.5)` for shorter. It renders the sample once and plays that body, so it costs nothing per voice; samples only, and from 0.0625 to 16.
- Five evaluation animations under Settings > Appearance > Editor: `shockwave`, `prism`, `decipher`, `thermal` and `elastic`. They need no graphics protocol.
- Ctrl+W in the set panel closes the selected score's tab, even one that is not on screen.
- Fixed: Tidal's `superimpose` with one function, and the number of a new scene after a scene closes. In Mondo and Tidal, a syntax error marks its place. In a Tidal scene, Ctrl+/ and Vim `gc` comment a line with `--`, Ctrl+D on `up` opens `note`, and a type annotation such as `:: Pattern Double` reads. A new scene takes the keyboard from an open panel. In Tidal, `0.25 ~> p` and `0.25 <~ p` shift `p`, a left section such as `(0.25 <~)` works, `up` is `note`, the `|<`, `|%`, `|**` and `||+` operator families work, and `1%8` is an eighth, as in TidalCycles. In Mondo, a `#` pipe calls a method-only function such as `sc` and keeps its pattern through `fold`, `partials` and `talkit`, and a function a prebake registers works as any other name, also in a pattern of functions such as `<twice fast> 2`. A score update no longer sends Link peers the tempo rustel bends to line up with them. An export with `--until-silence`, or with a `--duration` in seconds, no longer plays the first note of the next cycle. `rustel doc` shows Hydra entries in full, and `rustel vst --json` keeps to its filter.
- Session tapes, exports, crash reports and new sets are named in local time instead of UTC, and the set panel shows local save times. A tape's header still records the exact UTC time. A tape, take, export or crash report named for the clock is saved as `-2`, `-3` and so on when its name is taken, as in the hour a daylight-saving change repeats, instead of replacing the first. A path the musician gives is still written as given.
- Fixed in Studio: an undo back to the playing text replaces an edit that waits for its cycle line, deleting a score cancels its waiting launch, a slider with no step writes rounded values, copying samples into the set takes the bank a `.bank()` sound plays from, and the theme editor's colour picker keeps `reset`, `ansiN` and `none`.

## v0.1.13

- Native `tidal` and `mondo` notation frontends with live event highlighting in Studio.
- SuperDirt control bus modulation with `superdirt()` and `sdbus()`.
- `websocket(url)` input with permission controls in Studio and `--allow-websocket` on the CLI.
- Broader Strudel compatibility, including `onSchedule`/`onTrigger`/`onTriggerTime` hooks, live `.theme()` switching, held key inputs, MQTT output, SF2 soundfonts, and ESM imports.
- Faster native score evaluation, pattern queries, and reverb rendering, with wider zero-JS native score coverage.
- Linux: MIDI lists leave out Rustel's own connections and put `Midi Through` last. Studio keeps MIDI outputs open between Stop and Play (not on Windows), so patchbay links stay. A device's settings follow it to a new ALSA address.
- Fixed: score formatting in Studio, and full MIDI port names open the exact port instead of a partial match.

## v0.1.12

- Format scores in Studio, on save and in editors (LSP). The quick action (Ctrl+J) stacks and unstacks lanes.
- MIDI latency offset for all ports and for each port.
- `groupmod` changes `gain`, `lpf`, `lpq` and `fm` on playing notes. `print()` logs each event, and `_print()` shows it in Studio.
- Vim mode: `gcc` and `gc` comment lines.
- Faster pattern queries, audio and exports.

### Sound changes

- `ftype(1)` selects the ladder filter. The ladder replaces only the low-pass; `hpf` and `bpf` keep one biquad stage.

## v0.1.11

- Faster audio DSP rendering, reverb impulse generation, and filter/supersaw paths with lower memory use (~8 MiB less RAM).
- Studio **Edit ▸ Copy with prebakes** (and bindable `copy-with-prebakes` action) copies the active score with only the built-in extensions, global prebakes, and local prebakes it uses inlined for sharing.
- Added top-level `each(transform)` to apply a transform to every lane before stacking and running `all()`.
- Unknown sound and bank lint errors suggest the closest known name (`did you mean ...?`). Fuzzy search matches mid-name queries (3+ letters), and scale search ranks by scale name rather than tonic.
- Fixed: live knobs stay live on patterns ending with inline visualizers (`._pianoroll()`, `._scope()`), during rapid multi-knob drags and quantised launch countdowns, and across sibling VST/VSTi parameters; removed the `"not live"` text label in favour of the dashed rail.

## v0.1.10

- Faster score evaluation, live edits, and pattern querying with lower memory use. `rustel bench` reports engine tier, CPU time, allocations, and memory.
- VST3 plugins support MIDI CCs and expression in `.vsti()` (`modwheel`, `aftertouch`, `pitchbend`, `cc`) and continuous `.lfo()`, `.env()`, and `.bmod()` modulation on `.vst()` and `.vsti()`.
- Sample browser APIs for editors: `rustel samples list` (`--json`), `rustel samples audition`, and `ui_control` audition commands.
- Broader Strudel compatibility: global operator forms, `_name` methods, one-time logged stand-ins for unsupported names, offline cache for `await import(...)`, and automatic Studio prebake updates.
- Fixed: roll and spiral visuals follow `clip`, `legato`, and `duration`, and scores over 4,096 tokens keep visuals and controls active.

## v0.1.9

- Score outline and engine reporting: Studio View ▸ Score outline, and `rustel check` (with `--outline` and `--json`).
- `rustel lsp --stdio` for editors, `rustel doc --all` for the full reference, and lane controls over `--ui-events`.
- Studio can delete the last open score of a set, and marks empty scores with `○`.
- A stopped Studio closes its idle audio output after 30 seconds, which frees its memory.
- Replay exports play the master fader of the take. Exports reuse a reverb when `roomsize` changes back.
- Includes every change of [v0.1.8](https://github.com/tzfm/rustel/blob/main/CHANGELOG.md#v018), whose release was withdrawn.

### Sound changes

- Fixed: a `linger` or `zoom` note across a cycle keeps its onset under `.add()`, and a negative speed under 1 plays nothing, as in v0.1.7.

## v0.1.8

- Fixed: a live orbit that changes its `roomsize` back, or takes the `roomsize` of another orbit, reuses that reverb instead of making it again, so frequent room changes no longer cause audio underruns.
- Scene > Save, and `:w` in Vim mode, save the scene without playing it. `:wq` and `:x` save it and close the tab.
- A Studio crash saves unsaved edits, as quit does.
- Fixed: a plugin made with DPF, such as the Dragonfly reverbs, no longer prints an assertion on every audio block: the host gives it a list for the parameter values it changes itself.
- Fixed: `cc(id, channel)` from `midin()` refuses a channel that is not a whole number from 1 to 16, instead of reading silence or cutting 1.5 to channel 1.
- A `pickF` or `pick` name its lookup does not hold says which name is missing, without the JavaScript error text, also for a list picked by a name.
- Fixed: a refused orbit, bus or input channel names the last one allowed (`orbit 16 is outside the orbits 0 to 15`), instead of a range that read as if 16 were allowed.
- Fixed: Enter on a preset or a parameter of the plugin in a `vsti("name"` call still being typed writes the options object and closes the call, instead of doing nothing.
- Fixed: an export, a replay export or a stems export that cannot write a file names that file, instead of a bare "No such file or directory".
- Vim mode: `J` and `gJ` join lines, as in Vim. The shipped `$` label jumps move from `J` and `K` to `]$` and `[$`.
- `rustel check` names a note that a `gm_*` soundfont has no note for, such as `note("c2").s("gm_clarinet")`, instead of finding no issues while the note plays as silence.
- `rustel check` names a `talkit` setting the render refuses, such as `pitch: 49` or `quality: "garbled"`, instead of finding no issues while the voice is silent.
- `rustel check` and `rustel query` take `--prebake setup.js`, so a score calling a prebake's helpers checks clean.
- A sample source can be a repository page such as `https://github.com/user/repo`. It reads as `github:user/repo`, and a web page or a missing map says what to write instead.
- Fixed: a sample source turned off and on again on the Permissions page brings its sounds back, and the update it refused while off runs again.
- Fixed: the update a permission re-runs waits for the engine to start fetching the source, instead of sometimes being refused again with an unknown sound.
- Fixed: a playing score with a cycle past a native limit, such as `euclid(3, "<8 1000000>")`, loses only that cycle, instead of a longer gap and a "fell behind" warning.
- Fixed: a sample source turned off while its map was loading, then allowed again, brings its sounds back instead of leaving them unknown.
- Changed: stem files are named by their orbit number. The default orbit's stem is now `1.wav` (it was `2.wav`), and `o(0)` writes `0.wav` (it was `1.wav`).
- Fixed: the Studio footer stops saying an update "swaps in on the next cycle" once it plays, and says why when the engine refused it.
- Fixed: an Alt key over the mixer or another panel holding the keyboard no longer types into or edits the score.
- Fixed: an export of a score with an unknown chord, from the command line or the Studio sheet, says which chord, instead of writing a silent file with no message. The chord stays silent.
- `rustel check` queries the first 8 cycles, so a patterned value that is refused in a later one, such as `euclid(3, "<8 1000000>")`, is found and its cycle named.
- A pattern can set the tempo: `cps("<0.5 1>")` changes it at each onset, unless Link or MIDI clock leads.
- Fixed: a live output that fell behind and resumed is printed as a warning, not as an error, since the run plays on.
- Fixed: leaving a Link session or letting go of an incoming MIDI clock plays the score's own tempo again, instead of the bent tempo the follow left until the next update.
- Fixed: `mouseX` and `mouseY` inside `K()` say they need live control input, instead of a message about scope IDs.
- Fixed: while the score plays, Studio unloads the plugin of a lane you remove once its chains end, instead of keeping it loaded until Stop.
- Fixed: a `.dict()` name no dictionary has is an error, instead of a lane that plays silence.
- Fixed: the slider form and the knobs column's value form refuse a step of zero with the reason, as `rustel check` does, instead of writing a step of their own.
- The reference search also finds entries by extension name, description, tags, parameters and examples, and by words spread across them. These matches come after the usual matches, under more matches.
- The theme picker shows its Ctrl+N new, Ctrl+E edit and Ctrl+D delete keys.
- Fixed: an export, query or check whose every note an error dropped, such as a scale name that will not read, exits 1 with the reason instead of passing as silence; a partial drop still plays what it can.
- Fixed: the theme editor opened from the theme picker shows on top of the reference.
- A score made of patterns, controls, functions, arrows and lanes is evaluated without JavaScript, 15 to 60 times faster on a new session, and an edit builds only the calls it changed. The script engine starts only for a score that needs it: the memory breakdown and `rustel play` name the line that needs it.
- A score evaluated again keeps the answers of what it did not change, and a restarted section is asked only where it plays: the first query after an edit of a large score runs up to 170 times faster, and the first query of a score in sections about 17 times faster.
- A dense score edited while it plays keeps all its scheduled notes: a live window now enters the ring before the backlog cap drops anything, and only a genuinely full pipeline drops the newest events.
- The knobs column moves a plain number live while the set plays, as a slider does: the number of an audio control such as `lpf(4000)`, or of a function such as `pg(0.8)`, `fast(2)`, an `FX` stage's `soft(4.5)`, or a plugin option such as `vsti("Diva", { output: 0.111 })`. It needs no update, and edits not yet evaluated stay out of the sound. A plugin key turned on goes in as an update of its own. A rail that waits for an update is muted, dashed and marked "not live". A live move is written to the session tape.
- Hold Shift or Alt while you drag any slider for a fine drag, a tenth as far. f in the knobs column or the expanded slider locks it on.
- Fixed: the documented prebake helper `window.bpm = b => setcpm(b/4)` works after a score has run `initHydra()`, and a prebake that throws after an `await` reports its own line.
- Fixed: an update that starts on a rest and cannot play any of its notes no longer silences the set. The last good score keeps playing.
- Fixed: a slider move is written to the session tape once it settles, so a replay plays it.
- `samples('local:kits/q.json')` reads a sample map file in the granted folder, as a URL does. Its entries are relative to the file's folder and stay inside the grant.
- Fixed: an export of N cycles with a `cps` pattern lane lasts N cycles at the tempo the lane sets, in `rustel export --cycles` and the Studio export sheet.
- Fixed: with Vim editor keys on, text a remote client types arrives in order, as the docs say, instead of each character going in before the last.
- Fixed: the events pane uses the theme's palette so monochrome themes stay monochrome. In Vim mode, `ip` and `ap` select paragraphs, `.` repeats the last change, and Ctrl+[ steps to the previous scene from Normal mode.
- Fixed: a sample bank named by digits, such as the docs' own `samples('local:808')`, plays with `s("808")` instead of refusing every note.
- Fixed: a visuals dock moved from a side to the top or bottom starts at the band's own size, so it no longer vanishes beside the mixer; a dock with no room says the keys go to the score.
- Fixed: a General MIDI note outside its font's range says which notes the font plays instead of "failed to load", and Studio no longer counts such a font as a failed sound.
- Fixed: `talkit("42")` speaks the number instead of a silent refused voice.
- Fixed: `check` and Studio's update refuse an unknown `wtshape`, `warpshape`, `lpshape`, `hpshape` or `bpshape` name, which the voice would refuse when it plays.
- Fixed: a scene can call a name from a script that another scene of the set imports, as the docs say, instead of the check refusing it as unknown.
- Fixed: `rustel check` queries the score's first cycle, so a score that evaluates but refuses when it plays, such as a Euclid step past its limit or a KabelSalat `out(16)`, fails the check as query and export do.
- Fixed: one sample source in Settings that will not read fails only its own row; the other remote sources still load.
- Fixed: allowing a source or native orchestras on the Permissions page runs the refused update again by itself whatever refused it, as the docs say, not only for a refusal named on the footer.
- Fixed: talkit speaks C7, the top of its documented range, which was refused a hair above the range's limit in whole hertz.
- Fixed: a scale name that will not read, such as `scale("C3:kafi raga")`, says why its notes are dropped in export, query and Studio, instead of a silent lane with nothing said.
- Fixed: a Hydra animated array with an entry that is not a number, such as `osc([10, "x", 30])`, refuses the new score as the docs say, instead of installing it with a warning.
- Fixed: `rustel vst -j` gives each plugin its `status`, and a `reason` for one that failed its scan, as the readable list shows `off`.
- Fixed: allowing a sample source on the Permissions page fetches the score's `samples()` import it had refused and re-runs the update with it, instead of the check still finding the sounds unknown.
- Fixed: the slider form in quick action says on the footer why it did not write the fader, such as a min above the max, instead of an Enter that seems to do nothing.
- Fixed: a `limit` above 0 dBFS is refused and says why, since a ceiling above full scale holds nothing back.
- Fixed: a Hydra file with a hidden name, one that starts with `.`, is refused for being hidden, instead of a message about `..`.
- Fixed: Studio's footer says an update was refused, and that the last good score keeps playing, instead of still evaluating.

### Sound changes

- Changed: `.midi()` sends a pattern to MIDI in place of local audio. A `ccn`/`ccv` pattern sent to MIDI no longer plays a sound. To hear a pattern and send it to MIDI, use `stack(p, p.midi())`.
- Fixed: a `vsti` note ends 1 ms early, as a MIDI note does, so a plugin such as TripleCheese no longer clicks where one note follows the next.
- Fixed: a voice a shift moves before the start of an export, such as the first voice of a `strum` at cycle zero, is silent, with no refusal, so a Studio export of such a score no longer fails. Live play says so in plain words.
- Fixed: in an export, an infinite `note` or `freq`, such as the log2 of 0, is a refused voice, and so is NaN on a sample, instead of a note at the default pitch. A synth still reads a NaN note as absent.
- Fixed: `rustel replay --export` of a tape from a set goes through the set's master limiter, so it no longer clips where the take did not.
- Fixed: a `gain` that is no number, such as `"0.1..0.4"` or `"0.2:0.4"`, plays at 1 with a warning, instead of a refused, silent voice.
- Fixed: the documented second argument of `asym`, `diode`, `fold` and the other distortions sets the volume, as `.asym(.5, .3)` reads.
- Fixed: loop points outside 0 to 1, or a loopBegin after loopEnd, loop the whole sample as Web Audio does, instead of playing loud clipped noise.
- Fixed: `up` with values that name no controls, such as `up("7 12")` or `up(7)`, keeps the controls of the events underneath instead of replacing each event.
- Fixed: a KabelSalat signal past the range of a sample is silent on both channels, as the docs say, instead of full-scale noise on one.

## v0.1.7

- Release archives and installers include signed build provenance for independent verification with GitHub CLI.
- A video file plays as a sample: `mp4`, `m4v`, `mov`, `mkv` and `webm` play their audio track.
- `_video()` and `video()` draw a video sample's picture in sync with its sound. H.264, HEVC, AV1, VP9, VP8 and Motion JPEG decode natively.
- The visuals docks show the clips of `_video()` and `video()` lanes. Enter opens a clip in a desktop window.
- Settings ▸ General ▸ biggest video sets the largest video file that loads. The default is 256 MiB.
- `s0.initVideo()` plays WebM or MKV video and animated GIF, PNG or WebP. `initImage()` and `initVideo()` read files from the set folder.
- Hydra sketches read the mouse, `width` and `height`, and set `speed`, `bpm`, `fps` and `time`. Patterns read the mouse as `mousex` and `mousey`.
- The reference knows the Hydra names, and a shared sketch with calls Rustel does not support still runs.
- Picking a plugin from the reference opens its presets and closes the call.
- Each open scene keeps its plugins loaded, and a scene you close frees them.
- Plugins stay loaded when the output device or buffer size changes, and an undo within 5 seconds reuses the previous plugin copy.
- A plugin chain with up to 1 second of latency plays in time, also in exports, and edits reach it that much later.
- A plugin that fails or sends invalid audio goes silent with one warning, and the next evaluation loads it again.
- A Studio export names a plugin that does not load, and Ctrl+C stops `rustel export` to MP3.
- Samples, images and videos load only from allowed sources. `--allow-sample-origin` adds a source, and Settings ▸ Permissions allows a refused folder.
- Scores render faster on small machines and 64-bit ARM, queries of repeating patterns run up to 180 times faster, and decoded samples load faster the next time.
- On a slow machine, an edit of a playing score arrives late instead of being refused, and the set no longer goes silent when the old score also comes back late. A dense synth score no longer refuses its edits.
- On Linux, the audio keeps its priority over the studio, and rustelup offers to install rtkit when needed.
- Vim mode follows Vim more closely in motions, operators, text objects, Visual mode, search, paste, undo and vimrc files.
- The studio themes, except rustel-dark, live in [rustel-studio-themes](https://github.com/tzfm/rustel-studio-themes). A build without the `themes` feature keeps rustel-dark.
- Add MIDI file export. `rustel export --format midi` writes a Type 1 file, one track a lane. Studio adds a MIDI format to the export sheet.
- Add MIDI file import. `rustel import-midi` writes a score and keeps note lengths on the chosen grid. Track names do not activate solo mode. A dropped `.mid` file or File ▸ Import MIDI opens it as a new Studio scene.
- File ▸ Strudel patterns folds the pattern import and export into one row that opens in place.
- Fixed: a studio.json that another rustel version wrote keeps its settings.
- Fixed: the first chord or scale preview sounds, a scale preview keeps its tempo on a slow machine, and a sample preview says when it waits for its sample.
- Fixed: the first notes of a plugin with a named preset go through it, and a parameter pick works with a partial plugin name.
- Fixed: a terminal that answers Kitty pictures no longer types its answers into the score, and Edit ▸ Find chosen with a click takes typing.
- Fixed: in Vim mode, a key in a search box cancels a pending delete, `p` handles a Unicode line separator, and a pick on an opening quote writes inside the string.
- Fixed: a Hydra callback with a round number such as `mouse.x / 3000` compiles.
- Fixed: an edit of a playing Csound pattern no longer plays the old notes it replaces, unless Csound already started them.
- Fixed: File ▸ Export patterns names the export's whole path in the status line, shortened in the middle when the row cannot hold it, and a click on it shows the file in the desktop's file manager.
- Fixed: a second rewind stays on the line it already waits for. A preview labels a bare score at its pattern when a method starts at the left margin or a comment holds brackets. In Vim mode, a count on an inner quote stays inside the quotes. A burst of pads or knobs keeps the newest messages in order, including relative knob steps and button taps.

### Sound changes

- The room and the delay of a note through `.vst()` go through the plugin, as its dry sound does.

## v0.1.6

- rustls 0.23.46 fixes four rustls advisories.
- File ▸ Export patterns and File ▸ Import patterns write and read Strudel pattern exports. File ▸ Open set opens an export as a new set.
- In the set panel, `/` filters the scores, 1 to 9 opens a strip score, and the foot shows the selected file's details.
- Alt or Ctrl+Shift with a digit selects that strip score from the editor.
- Settings ▸ Set ▸ sync with score metadata renames a score's file to its `@title`.
- The export sheet shows the bounce's progress and can write stems. `rustel render --stems` writes one WAV per orbit.
- `talkit('hello')` speaks text in a score, and the `talkit` command speaks or writes a WAV. Talkit is experimental. See [Talkit](https://github.com/tzfm/rustel/blob/main/docs/talkit.md).
- View ▸ Knobs opens sliders for the numbers of the call under the caret, and the presets of a plugin call.
- The vst tab of the reference is a tree of presets and parameters. Settings ▸ VST filters the plugin list.
- An unknown preset name refuses the update and gives the nearest name.
- A `slider()` on `fm` moves the sounding voice.
- `oneshot(grid)` plays a pattern once on the next grid line.
- Auto evaluate applies an edit only to the playing score, and skips an edit that adds no instruction.
- Studio reloads scores when another program saves them.
- Vim keys work in lists, menus, search boxes, find, paste and replace. Default Vim mappings ship, and the wheel scrolls in Vim mode.
- Mac Option keys type their character.
- `register()` can replace a built-in name.
- Settings has an Appearance page, and the first tab is renamed General.
- A plugin edit loads only the copy that changed, and heavy sets spread plugin chains over several cores.
- Windows reports underruns, and Csound reports when it falls behind.
- `getTime()` reads 0 when a score starts from its first cycle.
- talkit and the Hydra synth live in their own repositories, pinned by tag.
- Fixed: long renders keep every note, a mono device plays orbits sent to other pairs, `talkit` speaks from a live score, Hydra `fps` works, a comment-only score stops Hydra, and two memory leaks.
- Fixed: stray colours in Windows Terminal, wobbling Kitty pictures, and startup leftovers in Apple Terminal.
- Sample copies that could write outside the set folder are refused. Fetches retry a 429 or 5xx response.

### Sound changes

- FM modulators run from the start of the render, as in strudel.
- LFO rates above the sample clock, and negative rates, keep moving.
- A sound under an explicit bank plays the bank's asset when the bank has one.
- `s("in")` takes the FM controls.
- `partials` plays up to 2047 partials with Firefox's tables, and renders much faster.
- Sawtooth, square and triangle tables have 4096 samples at every sample rate.

## v0.1.5

- `.csound()` and `.csoundm()` play Csound instruments. They need Csound 6.18 or a later 6.x. See [Csound](https://github.com/tzfm/rustel/blob/main/docs/csound.md).
- Studio has optional Vim keys and regular expression find. See [Vim editor keys](https://github.com/tzfm/rustel/blob/main/docs/studio.md#vim-editor-keys).
- View ▸ Inline visualizers turns the inline visualizers on and off.
- A Vim mapping can name a Studio action, as `<Action:visualizers>`.
- A score that stretches every voice no longer overruns the audio device.
- A MIDI press right after a release is no longer missed.
- File picker and artwork popups have Copy and Cut.

## v0.1.4

- Any Studio action can run from a MIDI button, learnt on Settings ▸ Keybinds. See [hardware](https://github.com/tzfm/rustel/blob/main/docs/hardware.md#midi-input).
- A Studio export uses the same samples as play, and fails when a sound does not load. `rustel export --json` lists the refusals.
- Studio shows a hint when audio struggles in a CPU power-saving mode. See [hardware](https://github.com/tzfm/rustel/blob/main/docs/hardware.md#output-latency).
- Presets come from any folder you add. A dropped `.vstpreset` goes to its plugin's folder, and a call with no preset plays `default.vstpreset`.
- Preset folders are watched, so a new preset shows with no rescan.
- Settings ▸ VST lists each plugin's state, and `scan` tests only new plugins.
- The plugin scan names the plugin it tests and limits the time per plugin.
- On macOS, plugins are created and released on the main thread. A bundle keeps its working plugins when one fails.
- A plugin search prefers whole words, so `vsti("TAL")` plays TAL-NoiseMaker.
- Rustel joins a running Link session at its tempo, and two sessions that joined each other merge.
- New: `stackLeft`, `stackRight`, `stackCenter`, `stackRepeat`, `degradeByWith`, `open` and `close`. Custom `xen` scales take ratio strings and patterns.
- Voices with distortion, `crush`, FM or a supersaw render faster.
- Stop stops the set when auto evaluate is on.
- A pipe into a reader that stops early ends quietly.
- The header's warning count lets go of a warning that nothing resolves.

### Sound changes

- Euclidean rhythms take negative steps and more pulses than steps.
- Distortion curves compute `tanh` more exactly and faster.
- `randL` uses the score's random seed.

## v0.1.3

- `.vst()` and `.vsti()` play VST3 effects and instruments, with parameters and presets. Plugin support is experimental. See [Plugins](https://github.com/tzfm/rustel/blob/main/docs/plugins.md).
- Plugins are scanned in a separate process, so a plugin fault does not stop Rustel.
- `K(...)` runs KabelSalat synths and effects. See [KabelSalat graphs](https://github.com/tzfm/rustel/blob/main/docs/kabelsalat.md).
- `--link` and the Devices panel join Rustel to an Ableton Link session. See [hardware](https://github.com/tzfm/rustel/blob/main/docs/hardware.md#link).
- Settings ▸ Live coding turns on auto evaluate, which applies an edit after a typing pause.
- Studio and the CLI report device underruns apart from DSP deadline misses.
- Studio's export runs the prebakes before the score.
- A set you only open and play keeps its files unchanged.
- The bank check knows the General MIDI names and ignores case. A sound only some machines hold is a note, not an error.
- A refused voice is reported once per score text.
- `rustelup` runs from PowerShell 7 and under the default execution policy.

### Sound changes

- Stop fades a routed orbit with the main pair.
- Master volume and limiter changes ramp without clicks.
- On macOS, Studio keeps its output stream open across Stop, so there is no click.

## v0.1.2

- `rustel play song.strudel` plays a score, and `rustel export` bounces one to a file.
- `rustelup --branch main` and `rustelup --commit <hash>` build and install from source.
- A score can `import()` a helper script from a trusted origin. See [Script imports](https://github.com/tzfm/rustel/blob/main/SECURITY.md#script-imports).
- `rustel studio my_folder` creates a missing set folder.
- Settings ▸ Reference hides kinds of entries, and an empty search lists the headings by use.
- A reference search shows each function under the name you type.
- `isobite` and `cycleStruct` play the next cycle of a pattern on each event of a structure.
- `bus` takes a name.
- `getTime()`, `getCps()`, `getRandsAtTime()`, `getFrequencyFromValue()` and `.onSchedule()` are available.
- Studio marks the playing section of `arrange`.
- Studio asks what to do when it cannot save a score as you open another set.
- Pattern queries are faster.
- Library builds can leave out the scale table and the control reference text.
- Fixed: a slider move no longer silences a set with a refused voice, Space stops a sample preview the first time, and helper scripts no longer share names between scores.

### Sound changes

- The stop fade runs for the full 10 ms.
- `.pg()` and `.accent()` multiply the note's level.
- `s("one")` plays a constant signal for bus modulators.
- An `lpq` slider moves the resonance of a sounding note.

## v0.1.1

- Rustel tells you about a new release. `rustel config set check_updates false` turns this off.
- Settings ▸ Keybinds rebinds the panel shortcuts.
- Alt+click and Ctrl+click extend the selection.
- `rustls` 0.23.45 fixes [GHSA-2mjx-qc3c-rqvc](https://github.com/advisories/GHSA-2mjx-qc3c-rqvc).
- Devices with a 24-bit sample format play and record.
- Fixed: a key pressed during a resize is read at once, and `rustel render --format scalar-f32` reports the real length.

### Sound changes

- `tremolodepth(-1)` no longer writes NaN.
- A bus receiver's default sustain is 1.0.
- Live tremolo and LFOs start from the note's musical time.
- A supersaw note waits for the begin gate.
- LFO curves, ladder filters, delay feedback and supersaw spread stay in range.

## v0.1.0

First public release. The [README](https://github.com/tzfm/rustel#readme) shows what Rustel does and how to install.
