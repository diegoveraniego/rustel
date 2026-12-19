//! CLI argument definitions, command tree, and sample-access helpers.

use super::*;

/// The help colours, as cargo uses them: bold green headings, bold cyan
/// literals and cyan placeholders. Clap disables them on a pipe and when
/// `TERM` is `dumb` or absent, as `style` does. `NO_COLOR` disables them
/// everywhere, as for the rest of the output.
pub(crate) fn help_styles() -> clap::builder::Styles {
    use clap::builder::styling::{AnsiColor, Effects, Styles};
    if color_disabled() {
        return Styles::plain();
    }
    Styles::styled()
        .header(AnsiColor::Green.on_default() | Effects::BOLD)
        .usage(AnsiColor::Green.on_default() | Effects::BOLD)
        .literal(AnsiColor::Cyan.on_default() | Effects::BOLD)
        .placeholder(AnsiColor::Cyan.on_default())
        .error(AnsiColor::Red.on_default() | Effects::BOLD)
        .valid(AnsiColor::Green.on_default())
        .invalid(AnsiColor::Yellow.on_default())
}

#[derive(Parser, Debug)]
#[command(
    name = product::COMMAND_NAME,
    version = product::VERSION,
    about = "Headless pattern runtime and local file-to-speakers loop",
    long_about = product::CLI_LONG_ABOUT,
    styles = help_styles(),
    after_help = "Example: rustel play song.strudel --watch\n\nDocumentation: https://github.com/tzfm/rustel/blob/main/docs/cli.md\nReport a bug: https://github.com/tzfm/rustel/issues",
    disable_help_flag = true
)]
pub(crate) struct Cli {
    /// Print full help, including examples.
    #[arg(short = 'h', long, global = true, action = clap::ArgAction::HelpLong)]
    pub(crate) help: Option<bool>,
    /// Disable ANSI colour and styling.
    #[arg(long, global = true)]
    pub(crate) no_color: bool,
    /// Never prompt for input; cache deletion requires --force.
    #[arg(long, global = true)]
    pub(crate) no_input: bool,
    /// Disable release checks and update notices for this run.
    #[arg(long, global = true)]
    pub(crate) no_update_check: bool,
    /// Disable ANSI styling and animated progress.
    #[arg(long, global = true)]
    pub(crate) plain: bool,
    /// Suppress notices and progress; keep results and errors.
    #[arg(short = 'q', long, global = true)]
    pub(crate) quiet: bool,
    /// Show progressively more live diagnostics (-v, -vv, -vvv).
    ///
    /// The first two levels stay human-readable. The third emits every live
    /// diagnostic as JSON, including the versioned per-second engine-pressure
    /// report. Score source events remain opt-in with --score-events.
    #[arg(
        short = 'v',
        long,
        action = clap::ArgAction::Count,
        global = true,
        help_heading = "Diagnostics"
    )]
    pub(crate) verbose: u8,
    /// Engine-owned DSP kernels: auto or portable.
    ///
    /// Portable forces the convolution, supersaw and wavetable reference
    /// kernels. It does not disable RustFFT or compiler-generated SIMD.
    #[arg(
        long,
        global = true,
        default_value = "auto",
        value_name = "auto|portable",
        help_heading = "Diagnostics"
    )]
    pub(crate) acceleration: AccelerationPreference,
    #[command(subcommand)]
    pub(crate) command: Command,
}

#[derive(Debug, clap::Args)]
pub(crate) struct MusicianArgs {
    /// Score to play until Ctrl-C or --duration.
    #[arg(value_name = "FILE", required = true)]
    pub(crate) file: Option<PathBuf>,
    /// Evaluate setup JavaScript on the same heap before the score.
    #[arg(long, value_name = "FILE", help_heading = "Playing")]
    pub(crate) prebake: Option<PathBuf>,
    /// Reload stable saves without restarting the Session or audio stream.
    #[arg(long, help_heading = "Playing")]
    pub(crate) watch: bool,
    /// Play for this many wall-clock seconds.
    #[arg(long, help_heading = "Playing")]
    pub(crate) duration: Option<f64>,
    /// Cycles per second the score starts at; setcps/setcpm in the score win.
    #[arg(long, default_value_t = 0.5, help_heading = "Playing")]
    pub(crate) cps: f64,
    /// The audio output to open: a device name, or `silent` for none -
    /// the clock, the meters and takes without audio hardware.
    #[arg(long, value_name = "NAME")]
    pub(crate) output: Option<String>,
    /// Output buffer in frames - the latency knob: the callback size on
    /// macOS and Linux; on Windows (WASAPI shared mode) the callback stays
    /// at the 10 ms device period and this is the buffer queued ahead of it.
    /// Smaller plays a key press sooner and costs more CPU; automatic asks
    /// for 128 on real hardware. 32..=16384. RUSTEL_LIVE_BUFFER_FRAMES
    /// reaches the automatic path the same way.
    #[arg(
        long,
        value_name = "FRAMES",
        help_heading = "Playing",
        value_parser = clap::value_parser!(u32).range(
            i64::from(rustel_audio::AudioBufferPreference::MIN_FRAMES)
                ..=i64::from(rustel_audio::AudioBufferPreference::MAX_FRAMES),
        )
    )]
    pub(crate) buffer_frames: Option<u32>,
    #[command(flatten)]
    pub(crate) sample_access: SampleAccessArgs,
    /// How much of the set to record. Watched sets are recorded by default -
    /// `normal` keeps the saves that installed, `debug` also keeps rejected
    /// saves and engine diagnostics, which is what a bug report needs.
    #[arg(
        long,
        value_name = "MODE",
        num_args = 0..=1,
        default_missing_value = "debug",
        help_heading = "Session tapes"
    )]
    pub(crate) save_session: Option<SessionModeArg>,
    /// Do not record this set.
    ///
    /// Recording is on by default. A tape is a few kB of text, and a set that
    /// was not recorded cannot be recovered.
    #[arg(
        long,
        conflicts_with_all = ["save_session", "session_file"],
        help_heading = "Session tapes"
    )]
    pub(crate) no_save_session: bool,
    /// Where to write the recording.
    #[arg(
        long,
        value_name = "FILE",
        alias = "session-filename",
        help = product::SESSION_FILE_HELP,
        help_heading = "Session tapes"
    )]
    pub(crate) session_file: Option<PathBuf>,
    /// Print the active code to the terminal as it changes.
    ///
    /// Sugar for the same renderer as the `watch-code` subcommand.
    #[arg(long, long_help = product::FOLLOW_LONG_HELP, help_heading = "Playing")]
    pub(crate) follow: bool,
    /// Emit the bounded, versioned live-UI event stream on stdout.
    ///
    /// Stdout carries only the protocol. The run's own narration goes to
    /// stderr, as for any other command, and is JSON in this mode. The two
    /// streams carry different objects.
    #[arg(long, hide = true, conflicts_with = "follow")]
    pub(crate) ui_events: bool,
    /// Emit `score_active` JSON on stderr for `watch-code` or another editor.
    #[arg(long = "score-events", help_heading = "Playing")]
    pub(crate) announce_score: bool,
    /// Print the report as JSON instead of a readable summary.
    ///
    /// `--follow` draws the sounding score to the same stdout, which would
    /// leave a reader parsing prose out of the middle of a JSON document.
    #[arg(
        short = 'j',
        long,
        conflicts_with = "follow",
        help_heading = "Diagnostics"
    )]
    pub(crate) json: bool,
    /// Sounds to warm in addition to the ones the score itself names. Internal:
    /// a replay fills this from the whole tape, so a sample that first appears
    /// late in the set is ready before the set starts.
    #[arg(skip)]
    pub(crate) preload_sounds: Vec<String>,
    /// Start the first score a reload installs on its own first beat rather
    /// than the running count. Internal: set by replay from
    /// [`ReplayPlan::first_install_from_zero`].
    #[arg(skip)]
    pub(crate) first_install_from_zero: bool,
    /// Signalled once the watch loop anchors cycle zero. Internal: replay
    /// starts delivering saves only then.
    #[arg(skip)]
    pub(crate) anchored: Option<std::sync::mpsc::Sender<()>>,
    /// Publish a MIDI port of this name for other software to connect to.
    ///
    /// Saves setting up a loopback first: on macOS and Linux the DAW simply
    /// sees this name, with no IAC bus to enable. May be repeated. Windows has
    /// no such facility - install a loopback driver there and pass its port
    /// name to `.midi()` instead.
    ///
    /// A flag rather than something the score says, because which ports exist
    /// is a fact about this machine: the score stays `.midi('name')` and runs
    /// unchanged on strudel.cc.
    #[arg(
        long,
        value_name = "NAME",
        num_args = 0..=1,
        default_missing_value = product::COMMAND_NAME
    )]
    pub(crate) midi_virtual: Vec<String>,
    /// Send MIDI clock to this port, with Start, Continue and Stop.
    ///
    /// 24 pulses a beat and 96 a cycle, scheduled from the engine's own
    /// cycle-to-time mapping, so the hardware follows rustel rather than the
    /// other way round. A port named here rather than in the score, because
    /// which ports exist is a fact about this machine - as with
    /// `--midi-virtual`, the score stays portable to strudel.cc.
    #[arg(long, value_name = "PORT")]
    pub(crate) midi_clock_out: Option<String>,
    /// Follow MIDI clock from this port instead of the internal tempo.
    ///
    /// The scheduler bends its tempo towards the incoming clock and jumps
    /// when the phase is too far off to bend, so a `setcps` in the score is
    /// overridden while a clock is heard. Nothing starts playback by itself:
    /// an incoming Start is followed, not obeyed.
    #[arg(long, value_name = "PORT")]
    pub(crate) midi_clock_in: Option<String>,
    /// Join the Link session on the local network.
    ///
    /// Tempo and phase follow the session's grid, and play and stop travel
    /// both ways with whatever else speaks the protocol. Nothing starts
    /// playback by itself: a session that is playing is followed, not
    /// obeyed. Not kept between runs, in the studio as here. Not with
    /// `--midi-clock-in`, as one clock at a time drives the tempo.
    #[arg(long, help_heading = "Playing", conflicts_with = "midi_clock_in")]
    pub(crate) link: bool,
    /// The audio input to open for `s("in")`: a device name, or a distinctive
    /// substring of one. `rustel devices` lists the inputs with their channel
    /// counts, which is how far `in:N` goes.
    ///
    /// Without it no input stream is opened at all and `s("in")` is silence -
    /// the studio has a device panel for this (^P, audio in), and the live
    /// command has no panel.
    #[arg(long, visible_alias = "input", value_name = "NAME")]
    pub(crate) audio_input: Option<String>,
}

/// What `replay --export` writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum ReplayExportFormat {
    /// Deterministic scalar PCM.
    Wav,
    /// The same render, LAME-encoded at 320 kbps.
    Mp3,
}

#[derive(clap::Args, Debug)]
pub(crate) struct ClearOptions {
    /// Delete without an interactive confirmation.
    #[arg(short = 'f', long)]
    pub(crate) force: bool,
    /// Describe what would be deleted without changing any files.
    #[arg(short = 'n', long)]
    pub(crate) dry_run: bool,
}

#[derive(Subcommand, Debug)]
pub(crate) enum SamplesCommand {
    /// Download the shipped sample packs onto disk, skipping what is there.
    ///
    /// The default library is what `s("bd")` and friends read: Dirt-Samples,
    /// the piano bank, VCSL, the General MIDI soundfonts and the rest of the
    /// pin file. Files land in the sample cache beside the configuration and
    /// the loader reads them from there first, so a cached set plays offline.
    /// A pack already on disk is skipped file by file, so a second run
    /// fetches only what is missing.
    ///
    /// A progress bar counts the files fetched and names the file that is
    /// being fetched. Interrupt with Ctrl-C at any point; what landed stays,
    /// and the next run continues from there.
    ///
    /// A pack's list is pinned and hash-verified, so what this caches is
    /// exactly what a session would fetch on demand. What a score imports
    /// itself - samples("https://..."), samples("local:...") - is its own
    /// request with its own grants (--allow-sample-origin,
    /// --allow-local-samples) and is fetched as the score plays; this
    /// command reaches the shipped packs.
    Cache {
        /// Only these packs, by name as --list shows them. With none, every
        /// pack in the pin file, in its order.
        #[arg(value_name = "PACK")]
        packs: Vec<String>,
        /// Print what each pack holds and how much of it is on disk, then
        /// exit. Fetches the pack lists, since a manifest's file count is
        /// the one thing that cannot be known without it.
        #[arg(long)]
        list: bool,
        /// Emit one JSON progress object per change on stderr and the
        /// summary as JSON on stdout, for scripting. No bar is drawn.
        #[arg(short = 'j', long)]
        json: bool,
    },
    /// List available sample packs, sound names, variant counts, import hints,
    /// and local cache states.
    List {
        /// Filter by pack name (case-insensitive substring). Repeatable.
        #[arg(long, value_name = "PACK")]
        pack: Vec<String>,
        /// Filter by category (drums, percussion, piano, orchestra, wavetable,
        /// dirt, gm, synth, score, set, mine, other).
        #[arg(long, value_name = "CATEGORY")]
        category: Option<String>,
        /// Show only sounds with at least one file cached on disk.
        #[arg(long)]
        cached: bool,
        /// Inspect one or more external `samples(...)` sources instead of the
        /// shipped packs (for example `github:eddyflux/crate` or `local:kits`).
        #[arg(long, value_name = "SOURCE")]
        source: Vec<String>,
        #[command(flatten)]
        sample_access: SampleAccessArgs,
        /// Emit the full versioned catalogue as JSON for editor tooling.
        #[arg(short = 'j', long)]
        json: bool,
    },
    /// Preview one sound immediately without writing a score, or keep a
    /// persistent stdio audition session open with `--stdio`.
    Audition {
        /// Sound name and optional variant (`bd`, `bd:2`, `crate_sd:1`).
        #[arg(
            value_name = "SOUND",
            required_unless_present = "stdio",
            conflicts_with = "stdio"
        )]
        sound: Option<String>,
        /// Keep one audio output open and accept `ui_control` NDJSON commands
        /// on stdin, writing `ui_control_ack` records to stdout.
        #[arg(long)]
        stdio: bool,
        /// External `samples(...)` source to load (`github:eddyflux/crate`,
        /// `local:kits`, or an HTTPS manifest URL).
        #[arg(long, value_name = "SOURCE")]
        source: Option<String>,
        /// Pitch to play as a MIDI number or note name (`60`, `c4`). Repeat to
        /// audition a chord.
        #[arg(long, value_name = "NOTE", conflicts_with = "stdio")]
        note: Vec<String>,
        /// Linear gain (0..=4).
        #[arg(long, default_value_t = 1.0, conflicts_with = "stdio")]
        gain: f32,
        /// Maximum preview length in seconds (0.01..=30).
        #[arg(long, value_name = "SECS", conflicts_with = "stdio")]
        duration: Option<f64>,
        /// Audio output device name, or `silent` for headless playback.
        #[arg(long, value_name = "NAME")]
        output: Option<String>,
        /// Output buffer size in frames (32..=16384).
        #[arg(
            long,
            value_name = "FRAMES",
            value_parser = clap::value_parser!(u32).range(
                i64::from(rustel_audio::AudioBufferPreference::MIN_FRAMES)
                    ..=i64::from(rustel_audio::AudioBufferPreference::MAX_FRAMES),
            )
        )]
        buffer_frames: Option<u32>,
        #[command(flatten)]
        sample_access: SampleAccessArgs,
        /// Print a JSON summary on stdout in one-shot mode.
        #[arg(short = 'j', long)]
        json: bool,
    },
    /// Remove every downloaded sample file - the shipped packs' cache and
    /// the score-selected responses beside it - and say how much that was.
    ///
    /// Nothing decoded is touched: what a running session holds in RAM goes
    /// on playing, and the next sound that needs a file fetches it again.
    /// Files that are not the cache's own - anything in the folder that is
    /// not a digest-named entry - are left where they are. For the
    /// score-selected namespace only, pinned files kept, there is
    /// `clear-score-cache`.
    Clear {
        #[command(flatten)]
        options: ClearOptions,
        /// Print the report as JSON instead of a readable line.
        #[arg(short = 'j', long)]
        json: bool,
    },
}

impl SamplesCommand {
    /// Whether this subcommand speaks JSON, so the run's narration and its
    /// error envelope follow the same switch as its report.
    pub(crate) fn wants_json(&self) -> bool {
        match self {
            Self::Cache { json, .. } | Self::Clear { json, .. } | Self::List { json, .. } => *json,
            Self::Audition { stdio, json, .. } => *stdio || *json,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub(crate) enum SessionModeArg {
    /// Only the saves that installed: a clean, replayable performance.
    Normal,
    /// Every save plus engine diagnostics: the bug report.
    Debug,
}

impl From<SessionModeArg> for rustel_runtime::session_log::SessionMode {
    fn from(mode: SessionModeArg) -> Self {
        match mode {
            SessionModeArg::Normal => Self::Normal,
            SessionModeArg::Debug => Self::Debug,
        }
    }
}

#[derive(Subcommand, Debug)]
pub(crate) enum ConfigCommand {
    /// Print the saved value, or its default when unset.
    Get {
        #[arg(value_enum)]
        key: ConfigKey,
    },
    /// Save a value for every Rustel command, including Studio.
    Set {
        #[arg(value_enum)]
        key: ConfigKey,
        #[arg(action = clap::ArgAction::Set)]
        value: bool,
    },
}

#[derive(Clone, Copy, Debug, clap::ValueEnum)]
pub(crate) enum ConfigKey {
    /// Check for new stable releases during interactive use.
    #[value(name = "check_updates")]
    CheckUpdates,
}

#[derive(Subcommand, Debug)]
pub(crate) enum Command {
    /// Play a score through the audio device until Ctrl-C.
    ///
    /// `--watch` reloads each stable save with no restart of the audio
    /// stream. To write a file, use `rustel export`.
    Play(Box<MusicianArgs>),
    /// Read or write user-wide settings in rustel.json.
    Config {
        #[command(subcommand)]
        command: ConfigCommand,
    },
    /// Remove score-selected network responses from the bounded disk cache.
    /// Pinned and host-trusted sample files are kept.
    ClearScoreCache {
        #[command(flatten)]
        options: ClearOptions,
    },
    /// Manage and inspect the sample library: list sounds, preview sounds,
    /// fetch shipped packs onto disk, or empty the cache.
    ///
    ///     rustel samples list --json  # catalogue of packs, sounds, and cache state
    ///     rustel samples audition bd  # preview one sound immediately
    ///     rustel samples cache        # every pack, with a progress bar
    ///     rustel samples cache piano  # one pack, by name
    ///     rustel samples cache --list # what each pack holds, what is here
    ///     rustel samples clear        # remove every downloaded file
    Samples {
        #[command(subcommand)]
        command: SamplesCommand,
    },
    /// Serve a folder of samples to a browser, so strudel.cc (or any web
    /// build) can play them.
    ///
    #[command(long_about = product::SERVE_SAMPLES_LONG_ABOUT)]
    ServeSamples {
        /// Folder to serve (default: the working directory).
        #[arg(value_name = "DIR")]
        dir: Option<PathBuf>,
        /// Port to listen on. 5432 is what `samples('local:')` expects.
        #[arg(long, default_value_t = 5432)]
        port: u16,
        /// Address to bind. Localhost by default: `0.0.0.0` puts your sample
        /// folder on every network you are joined to.
        #[arg(long, default_value = "127.0.0.1")]
        host: String,
        /// Browser origin allowed to read the folder. Repeat to allow more
        /// than one. Supplying any value replaces the default
        /// `https://strudel.cc` grant.
        #[arg(long = "allow-origin", value_name = "ORIGIN")]
        allow_origins: Vec<String>,
    },
    /// Watch what a MIDI controller actually sends: notes, velocity, CC.
    ///
    ///     rustel midi-monitor MiniLab
    ///
    /// The panel legend on a controller and the CC numbers it emits routinely
    /// disagree, so the only reliable way to learn a knob is to turn it and
    /// look. Ends on Ctrl-C (or --duration) with a summary of every control
    /// seen and the range it covered - which is the mapping you then write into
    /// a score.
    MidiMonitor {
        /// Input port: one distinctive word of its name, or its index from
        /// `rustel devices`. Defaults to the first input.
        #[arg(value_name = "PORT")]
        port: Option<String>,
        /// Stop after this many seconds instead of waiting for Ctrl-C.
        #[arg(long, value_name = "SECS")]
        duration: Option<f64>,
        /// Print one JSON object per message, for piping.
        #[arg(long)]
        json: bool,
        /// Wait for ONE control to move, print the pattern that reads it, exit.
        /// Turn the knob you want to map.
        #[arg(long, conflicts_with_all = ["json", "quiet"])]
        learn: bool,
        /// Show clock and active-sensing bytes, which are otherwise hidden
        /// because a clocked device sends 24 of them per beat.
        #[arg(long)]
        timing: bool,
    },
    /// Watch what a gamepad actually sends, as a score reads it.
    ///
    ///     rustel gamepad-monitor
    ///
    /// The thing to run when a pad is plugged in and nothing moves: every
    /// button and stick prints as `gamepad(0) Controller: a pressed` or
    /// `x1 +0.72`, and anything no score can read prints with its raw code.
    GamepadMonitor {
        /// Stop after this many seconds; thirty by default.
        #[arg(long, value_name = "SECS")]
        duration: Option<f64>,
    },
    /// List every device this machine offers: MIDI in, MIDI out, and audio.
    ///
    /// The one command to run before writing a score that talks to hardware -
    /// `.midi()` needs an output name, a controller is an input (a different
    /// namespace, so the same box can appear in both), and the audio list says
    /// which device a set will actually open.
    Devices {
        /// Emit raw JSON instead of the human-readable list, for scripting.
        #[arg(short = 'j', long)]
        json: bool,
    },
    /// List the VST3 plugins `.vst()` finds, or one plugin with its parameters.
    ///
    ///     rustel vst                # every plugin found
    ///     rustel vst supermassive   # one plugin: parameters and presets
    ///     rustel vst serum "osc a"  # the parameters of one group
    ///     rustel vst --rescan       # read each plugin again
    ///
    /// The first run reads each plugin bundle in a process of its own and
    /// keeps the plugin names in a scan cache. A bundle with the same files
    /// gets no new read. A bundle with a fault at the read stays off until
    /// its files change or `--rescan`. A name loads that one plugin. A part
    /// of a name is enough when one plugin only has that part. Plugin
    /// folders: the standard VST3 folders of the system, or the folders in
    /// `RUSTEL_VST3_PATH` when set.
    Vst {
        /// Plugin to load.
        #[arg(value_name = "NAME")]
        name: Option<String>,
        /// Show the parameters with this word in their group, name or key.
        #[arg(value_name = "FILTER", requires = "name")]
        filter: Option<String>,
        /// Emit raw JSON instead of the human-readable list, for scripting.
        #[arg(short = 'j', long)]
        json: bool,
        /// Empty the scan cache and read each plugin bundle again.
        #[arg(long, conflicts_with = "worker")]
        rescan: bool,
        /// Internal: run this bundle for the host that started this
        /// process. Each plugin bundle runs in a process of its own.
        #[arg(long, hide = true, value_name = "BUNDLE", conflicts_with = "name")]
        worker: Option<PathBuf>,
    },
    /// Report the binary, CPU, runtime tiers, selected capabilities, and audio facts.
    Doctor {
        /// Emit the stable versioned JSON schema instead of the human view.
        #[arg(long)]
        json: bool,
    },
    /// Show the reference entry for a name: a function, control, chord,
    /// scale, sound, or painter.
    ///
    /// Chord and scale symbols resolve exactly as spelled - `doc ^7` and
    /// `doc +` find those chords - while other names match case-insensitively
    /// and by synonym, the same way the studio's reference panel looks them
    /// up. The text view is the very body the panel draws. Pass `--all` to
    /// list the full catalogue (add `--json` for editor tooling).
    #[cfg(feature = "studio")]
    Doc {
        /// The name to look up.
        #[arg(
            value_name = "NAME",
            required_unless_present = "all",
            conflicts_with = "all"
        )]
        name: Option<String>,
        /// Emit every documented entry in the reference catalogue.
        #[arg(long)]
        all: bool,
        /// Emit JSON instead of readable text.
        #[arg(long)]
        json: bool,
    },
    /// Run the Language Server Protocol server over stdio for external editors.
    ///
    /// Serves completion, hover, and live lint diagnostics from the engine's
    /// reference catalogue and static linter without starting audio.
    #[cfg(feature = "studio")]
    Lsp {
        /// Speak LSP over stdin and stdout (default transport).
        #[arg(long)]
        stdio: bool,
    },
    #[command(long_about = product::WATCH_CODE_LONG_ABOUT)]
    WatchCode,
    /// List MIDI ports - outputs, then inputs - each in the order a numeric
    /// selector indexes them.
    ///
    /// Either name reaches an output: `.midi('IAC Driver Bus 1')` or
    /// `.midi(0)`; a score listens on an input with `midin('MiniLab')` or
    /// `midin(0)`.
    /// Names match case-insensitively on any substring, because the full names
    /// carry platform noise nobody should have to type.
    MidiList {
        /// Emit raw JSON instead of the human-readable list, for scripting.
        #[arg(short = 'j', long)]
        json: bool,
    },
    /// Replay a recorded set: the saves land on the same clock they were
    /// played on, through the real audio device.
    ///
    /// The score is written to a plain file as it goes, so pointing an editor
    /// at that file lets you WATCH the performance being typed.
    Replay {
        /// Emit the live event stream as JSON instead of sentences.
        ///
        /// A replay plays a score down the same path a watched one does, so
        /// it says the same things and takes the same flag to have them as
        /// objects. `-v` still chooses how much there is to say.
        #[arg(short = 'j', long)]
        json: bool,
        /// Session file written by `--save-session`.
        #[arg(value_name = "SESSION")]
        session: PathBuf,
        /// Also write the score to this path as it replays, so an editor
        /// pointed at it shows the set being typed. Off by default: replay
        /// then writes its working file to a temporary directory and removes
        /// it at the end. `--export` writes no score file.
        #[arg(long, value_name = "FILE")]
        out: Option<PathBuf>,
        /// The audio output to open: a device name, or `silent` for none -
        /// a replay without audio hardware keeps its clock and its protocol.
        #[arg(long, value_name = "NAME")]
        output: Option<String>,
        /// Bounce the replayed set to WAV or MP3 instead of playing it: the
        /// recording becomes audio with no DAW and no loopback device.
        ///
        /// Renders offline in one pass, with no audio device. Saves install at
        /// their recorded offsets from `--from`; `--speed` does not apply.
        #[arg(long, value_name = "FILE")]
        export: Option<PathBuf>,
        /// Container for `--export`. Defaults to the extension of the path,
        /// so `--export set.mp3` needs no flag.
        #[arg(long, value_name = "FORMAT", value_enum)]
        format: Option<ReplayExportFormat>,
        /// Export this many seconds of the set, counted from `--from`.
        ///
        /// A session changes tempo whenever the artist did, so bars and cycles
        /// are not a length a tape can be trimmed by - export a single score
        /// with `--cycles` if you want a musical count.
        #[arg(long, value_name = "SECS", requires = "export")]
        duration: Option<f64>,
        /// Print the active code to the terminal as it changes, so you can
        /// watch the set play itself.
        ///
        /// This is the terminal renderer; use `--score-events` when another
        /// process or editor needs the JSON transport instead.
        #[arg(long)]
        follow: bool,
        /// Emit `score_active` JSON on stderr for `watch-code` or another editor.
        #[arg(long = "score-events", conflicts_with = "export")]
        score_events: bool,
        /// Compress the gaps between saves while leaving the music's tempo
        /// unchanged.
        ///
        /// Use it only for that. Each state gets proportionally fewer cycles,
        /// so alternations, `rib` sections and in-flight samples do not play
        /// as recorded. Reproduce bugs at 1, and use `--from` to reach a
        /// moment in the set.
        #[arg(long, default_value_t = 1.0)]
        speed: f64,
        /// Start this many seconds into the set - the same `t` the tape
        /// records against each save, counted from the moment the set began.
        /// `--from 600` opens ten minutes in. Not cycles, not bars.
        ///
        /// The state the set was sounding at that moment lands first, so the
        /// music starts where you asked rather than from the last edit.
        #[arg(long, default_value_t = 0.0)]
        from: f64,
        #[command(flatten)]
        sample_access: SampleAccessArgs,
    },
    /// Open the native modeless terminal studio.
    ///
    /// The score is edited and visualized in-process; F5 updates and plays,
    /// F8 stops, and Ctrl+S also updates. A missing `.strudel`, `.mondo` or
    /// `.tidal` file opens as a new score in that language. Any other
    /// missing path opens as a new set folder.
    #[cfg(feature = "studio")]
    Studio {
        /// A set folder, or a score to open with its folder as the set.
        /// With none, the set open last time, or a new set in the sets
        /// folder on a first run.
        #[arg(value_name = "FILE")]
        file: Option<PathBuf>,
        /// Initial cycles per second; evaluated score settings may replace it.
        #[arg(long, default_value_t = 0.5)]
        cps: f64,
        /// The language of a new set's first scene: `strudel`, `mondo` or
        /// `tidal`. A new score path's extension names it instead;
        /// otherwise Settings' default language names it.
        #[arg(long, value_name = "LANG", value_parser = rustel_studio::parse_scene_language)]
        lang: Option<Language>,
        /// Colour theme: a built-in name, a name under the user theme
        /// directory, or a path to a theme file. Defaults to $RUSTEL_THEME.
        #[arg(long, value_name = "NAME")]
        theme: Option<String>,
        /// Print the available theme names and the directory user themes are
        /// read from, then exit.
        #[arg(long)]
        list_themes: bool,
        /// Ask the hosting terminal what it can do - graphics protocols,
        /// cell size, glyph coverage - print the answers, and exit. The
        /// diagnostic for "why is the tier not engaging here".
        #[arg(long)]
        probe_terminal: bool,
        /// The audio output to open: a device name, or `silent` for none -
        /// the clock, the meters, the visualizers and takes without audio
        /// hardware (a machine without any, an ssh session, a recording).
        #[arg(long, value_name = "NAME")]
        output: Option<String>,
        /// Output buffer in frames - the latency knob: the callback size on
        /// macOS and Linux; on Windows (WASAPI shared mode) the callback
        /// stays at the 10 ms device period and this is the buffer queued
        /// ahead of it. Smaller plays a key press sooner and costs more CPU;
        /// automatic asks for 128 on real hardware. 32..=16384. The settings
        /// sheet's "audio out latency" row is the same knob, remembered.
        #[arg(
            long,
            value_name = "FRAMES",
            value_parser = clap::value_parser!(u32).range(
            i64::from(rustel_audio::AudioBufferPreference::MIN_FRAMES)
                ..=i64::from(rustel_audio::AudioBufferPreference::MAX_FRAMES),
        )
        )]
        buffer_frames: Option<u32>,
        /// The audio input to open for `s("in")`: a device name, or a
        /// distinctive substring of one. Without it no input stream is opened
        /// and `s("in")` is silence, so a score that listens needs this or a
        /// pick in the device panel (^P, audio in). `rustel devices` lists the
        /// inputs this build sees, with their channel counts - which is how
        /// far `in:N` goes.
        #[arg(long, value_name = "NAME")]
        input: Option<String>,
        /// Join the Link session on the local network at start. The device
        /// panel's link tab (^P, link) is the same switch, and neither is
        /// kept between runs.
        #[arg(long)]
        link: bool,
        #[command(flatten)]
        sample_access: SampleAccessArgs,
        /// How much of the set to record. Studio sets are recorded by default
        /// from the first evaluate - `normal` keeps the scores that
        /// installed, `debug` also keeps rejected ones.
        #[arg(long, value_name = "MODE", num_args = 0..=1, default_missing_value = "debug")]
        save_session: Option<SessionModeArg>,
        /// Do not record this set.
        #[arg(long, conflicts_with_all = ["save_session", "session_file"])]
        no_save_session: bool,
        /// Where to write the recording.
        #[arg(long, value_name = "FILE", help = product::STUDIO_SESSION_FILE_HELP)]
        session_file: Option<PathBuf>,
        /// Let remote clients press keys and read the screen.
        /// Defaults to 127.0.0.1:9247; pass a port or IP:port to change it.
        /// LAN and wildcard addresses are supported. This is plaintext TCP:
        /// use a trusted network or encrypted tunnel.
        /// Options > Remote control (F1, O, R) lets you enable it and copy
        /// the token. Send `auth <token>` once, then `key ctrl-s`, `key a`,
        /// or `screen`, one command per line. Clients have full UI control.
        #[cfg(feature = "remote-control")]
        #[arg(
            long,
            value_name = "ADDR",
            num_args = 0..=1,
            default_missing_value = "9247",
            require_equals = true,
            value_parser = rustel_studio::parse_bind
        )]
        remote_control: Option<std::net::SocketAddr>,
        /// Reuse this token across restarts and toggles. Otherwise each enable
        /// generates a fresh code and private token file. This option exposes
        /// the token in process arguments; avoid it on shared machines.
        #[cfg(feature = "remote-control")]
        #[arg(long, value_name = "TOKEN", requires = "remote_control", value_parser = rustel_studio::parse_auth_token)]
        auth_token: Option<String>,
        /// Join a shared session at start, by its name or link
        /// (`https://flok.cc/s/<name>`). Studio asks for your name first.
        #[arg(long = "join", value_name = "NAME_OR_LINK")]
        room: Option<String>,
        /// Not a studio flag. Accepted so the refusal can say where the
        /// studio's own prebakes live, rather than clap's "unexpected
        /// argument" sending someone to look for a file that is not the
        /// answer.
        #[arg(long, hide = true, value_name = "FILE")]
        prebake: Option<PathBuf>,
        /// Emit bounded Studio frame and input-to-paint measurements.
        #[arg(long, hide = true)]
        performance_events: bool,
    },
    /// Lint a score without playing it: syntax, mini-notation, and the names
    /// it uses - scales, notes, chords, and (once the sample manifests have
    /// loaded) sounds and banks. Reports findings and exits 1 for syntax or
    /// value errors; informational notes do not fail the check.
    ///
    /// Use `check` while editing to see every issue and where it is; use
    /// `validate` when a script only needs a yes/no "does this evaluate".
    Check {
        #[command(flatten)]
        input: SourceInput,
        /// Evaluate setup JavaScript before the score, as `play` does, so
        /// the names it defines are known.
        #[arg(long, value_name = "FILE")]
        prebake: Option<PathBuf>,
        /// Do not load the sample library; sound names are then not judged.
        #[arg(long)]
        no_samples: bool,
        /// Print the score's statement and call tree, marking each node as
        /// native or script.
        #[arg(long)]
        outline: bool,
        /// Emit one JSON object per finding instead of the human-readable
        /// list, for scripting.
        #[arg(short = 'j', long)]
        json: bool,
    },
    /// Evaluate source and list the events it produces over a cycle span.
    ///
    /// One line an event by default; `--json` for the canonical haps, with
    /// exact fractions, that a script parses.
    Query {
        #[command(flatten)]
        input: SourceInput,
        /// Evaluate setup JavaScript before the score, as `play` does.
        #[arg(long, value_name = "FILE")]
        prebake: Option<PathBuf>,
        /// Cycle begin (rational string like 0/1, or decimal).
        #[arg(long, default_value = "0")]
        begin: String,
        /// Cycle end (exclusive).
        #[arg(long, default_value = "1")]
        end: String,
        /// Print the report as JSON instead of a readable event list.
        #[arg(short, long)]
        json: bool,
    },
    /// Schedule a score for a finite duration and report what it played, or
    /// watch a file on the device sample clock.
    ///
    /// Nothing is heard unless `--device-audio` opens the system's default
    /// device: this is the headless harness that tests and scripts drive. To
    /// simply hear a score, use `rustel play <score>`, which opens a device
    /// for you.
    Trace {
        #[command(flatten)]
        input: SourceInput,
        /// Time to schedule: seconds (8, 8s), minutes (2m, 1:30), hours (1h),
        /// or bars (16b). Defaults to 2 seconds; incompatible with watch.
        #[arg(long)]
        duration: Option<String>,
        #[arg(long, default_value_t = 0.5)]
        cps: f64,
        /// Send scalar note/frequency output to default CPAL. With --watch,
        /// stream until stopped. Requires `--features device-audio`.
        #[arg(long)]
        device_audio: bool,
        /// Keep a source file running, installing stable saves on the live
        /// sample clock until SIGINT/SIGTERM. Requires --device-audio.
        #[arg(
            long,
            requires = "device_audio",
            conflicts_with_all = ["eval", "duration"]
        )]
        watch: bool,
        /// Print the report as JSON instead of a readable summary.
        #[arg(short = 'j', long)]
        json: bool,
        /// Emit `score_active` JSON on stderr for `watch-code` or another editor.
        #[arg(long = "score-events", requires = "watch")]
        score_events: bool,
    },
    /// Bounce a score to a file, offline.
    #[command(visible_alias = "export", long_about = product::RENDER_LONG_ABOUT)]
    Render {
        #[command(flatten)]
        input: SourceInput,
        /// Evaluate setup JavaScript on the same heap before the score.
        #[arg(long, value_name = "FILE")]
        prebake: Option<PathBuf>,
        /// How long: seconds (60, 30s), minutes (2m, 1:30) or bars (16b).
        /// Ends on the nearest whole cycle, never mid-bar. [default: 8 cycles]
        #[arg(long, value_name = "LENGTH", conflicts_with = "cycles")]
        duration: Option<String>,
        /// How many cycles to bounce - a musical length.
        #[arg(long, value_name = "N")]
        cycles: Option<f64>,
        /// After the length, keep going until the music has stayed quiet, so
        /// a reverb or delay tail is never cut; a looping score stops at the
        /// length plus a minute at most.
        #[arg(long)]
        until_silence: bool,
        /// What counts as quiet, in dBFS.
        #[arg(
            long,
            value_name = "DBFS",
            default_value_t = -60.0,
            allow_negative_numbers = true,
            requires = "until_silence"
        )]
        silence_floor: f64,
        /// How long it must stay quiet before the bounce ends, in seconds.
        #[arg(
            long,
            value_name = "SECS",
            default_value_t = 2.0,
            requires = "until_silence"
        )]
        silence_hold: f64,
        /// Cycles per second the score starts at; setcps/setcpm in the score win.
        #[arg(long, default_value_t = 0.5)]
        cps: f64,
        /// Where to write. [default: the score's name with the format's
        /// extension, beside the score]
        #[arg(short, long, value_name = "FILE")]
        output: Option<PathBuf>,
        /// The file's format; read off --output's extension when absent
        /// (.mp3 is mp3, .json is onset-json, .mid is MIDI, anything else the
        /// normal WAV).
        #[arg(long, value_enum)]
        format: Option<RenderCliFormat>,
        /// Ticks per quarter note for a MIDI file. [default: 480]
        #[arg(long, value_name = "PPQ")]
        ppq: Option<u16>,
        /// Meter for a MIDI file, N/D. [default: 4/4]
        #[arg(long, value_name = "N/D")]
        meter: Option<String>,
        /// Beside the file, write a `<name> stems` folder: the same bounce
        /// as main.wav plus one WAV per sounding orbit, tapped before the
        /// export limiter so they sum back to the unmastered main. WAV only.
        #[arg(long)]
        stems: bool,
        /// The sample rate in Hz.
        #[arg(long, default_value_t = 48000, value_name = "HZ")]
        sample_rate: u32,
        /// Print the report as JSON - only JSON - instead of a line of text.
        #[arg(short = 'j', long)]
        json: bool,
    },
    /// Convert a Standard MIDI File into a Rustel score.
    #[command(name = "import-midi")]
    ImportMidi {
        /// The MIDI file to read.
        input: PathBuf,
        /// Where to write the score. [default: the input name with .strudel]
        #[arg(short, long, value_name = "FILE")]
        output: Option<PathBuf>,
        /// Replace an existing score.
        #[arg(long)]
        force: bool,
        /// Print the report as JSON - only JSON.
        #[arg(short = 'j', long)]
        json: bool,
    },
    /// Benchmark a score or `-e` pattern: wall time, CPU time, allocations, and memory.
    ///
    ///     rustel bench -e 'n("0 .. 63")' --begin 0 --end 16
    ///     rustel bench song.strudel --json
    Bench {
        #[command(flatten)]
        input: SourceInput,
        #[arg(long, default_value = "0")]
        begin: String,
        #[arg(long, default_value = "1")]
        end: String,
        #[arg(long, default_value_t = 200)]
        iterations: u64,
        /// Print the metrics as JSON instead of a readable summary.
        #[arg(short = 'j', long)]
        json: bool,
    },
    /// Evaluate a score exactly once and report yes/no: does it evaluate?
    ///
    /// A single verdict for scripts - exit 0 and "valid" when the score
    /// evaluates, non-zero otherwise. For a list of every issue and where it
    /// is, use `check` instead.
    Validate {
        #[command(flatten)]
        input: SourceInput,
        /// Emit the verdict as JSON instead of a human-readable line.
        #[arg(short = 'j', long)]
        json: bool,
    },
    /// Tab completion for every command, flag and value.
    ///
    ///     rustel completions --install        # your $SHELL, into its completions folder
    ///     rustel completions zsh --install    # or name the shell
    ///     rustel completions fish             # or print the script
    ///
    /// --install writes the script where the shell looks on its own (zsh's
    /// ~/.zfunc, bash-completion's user folder, fish's completions folder,
    /// elvish's lib, a PowerShell profile script) and prints the one rc line
    /// the shell still needs, if any; it never edits an rc file.
    Completions {
        /// The shell; read from $SHELL when left out.
        #[arg(value_enum)]
        shell: Option<clap_complete::Shell>,
        /// Write the script where the shell looks for completions instead of
        /// printing it, and say what, if anything, the shell's rc still needs.
        #[arg(long)]
        install: bool,
    },
}

#[derive(Clone, Debug, clap::Args)]
pub(crate) struct SourceInput {
    /// Path to a score file. A `.scd`, `.mondo`, `.tidal` or `.mini` file is read in
    /// that language; any other is Strudel.
    pub(crate) file: Option<PathBuf>,
    /// Inline score expression: JavaScript, with mini-notation inside quotes.
    #[arg(short = 'e', long = "eval")]
    pub(crate) eval: Option<String>,
    #[command(flatten)]
    pub(crate) sample_access: SampleAccessArgs,
}

impl SourceInput {
    /// The language of the score, from its file's extension. An expression,
    /// stdin, or a file with another extension is Strudel.
    pub(crate) fn language(&self) -> Language {
        self.file
            .as_deref()
            .and_then(Language::of_path)
            .unwrap_or_default()
    }
}

#[derive(Clone, Debug, Default, clap::Args)]
pub(crate) struct SampleAccessArgs {
    /// Let scores load samples, images and videos from this source. A
    /// domain, such as example.com, allows https from it and its
    /// subdomains. An address, such as example.com/kits/, allows that
    /// folder and below. Plain http needs the scheme, such as
    /// http://localhost:8000/. Repeatable. A redirect must reach an address
    /// that an allowed source allows.
    #[arg(
        long = "allow-sample-origin",
        value_name = "SOURCE",
        help_heading = "Sample access"
    )]
    pub(crate) sources: Vec<String>,
    /// Do not allow the built-in sources (raw.githubusercontent.com,
    /// strudel.b-cdn.net, shabda.ndre.gr and cdn.freesound.org) for what a
    /// score asks for. Scores then load only from the sources given above.
    /// The default banks still load.
    #[arg(long = "strict-sample-origins", help_heading = "Sample access")]
    pub(crate) strict_origins: bool,
    /// Permit samples('local:...') beneath this directory.
    #[arg(long = "allow-local-samples", value_name = "DIR")]
    pub(crate) local_root: Option<PathBuf>,
    /// The set whose own audio plays by name: a replay of its tape sets it.
    #[arg(skip)]
    pub(crate) set_folder: Option<PathBuf>,
    /// Trust this exact https origin for `await import('https://...')`. The
    /// script runs as setup code before the score. Repeatable. By default
    /// no script loads.
    #[arg(long = "allow-import-origin", value_name = "ORIGIN")]
    pub(crate) import_origins: Vec<String>,
    /// Permit native Csound orchestra code, including file and process access.
    #[arg(long = "allow-csound")]
    pub(crate) csound: bool,
    /// Permit loadOrc() to read orchestra files beneath this directory.
    #[arg(long = "allow-local-orchestras", value_name = "DIR")]
    pub(crate) local_orchestras: Option<PathBuf>,
    /// Permit score-chosen OSC destinations other than loopback.
    /// Repeatable. The value must be an IP literal; names are not resolved
    /// on the music thread.
    #[cfg(feature = "osc")]
    #[arg(long = "allow-osc-host", value_name = "IP")]
    pub(crate) osc_hosts: Vec<String>,
    /// Permit score-chosen MQTT brokers other than loopback. Repeatable IP literal.
    #[cfg(feature = "mqtt")]
    #[arg(long = "allow-mqtt-host", value_name = "IP")]
    pub(crate) mqtt_hosts: Vec<String>,
    /// Permit `websocket(url)` connections to this ws:// address (or origin
    /// prefix). Repeatable. By default all WebSocket connections are off.
    #[arg(long = "allow-websocket", value_name = "URL")]
    pub(crate) websocket_addresses: Vec<String>,
}

/// [`with_sample_access`] for a command that reads or bounces a score with
/// no live input: as an offline bounce, it opens no WebSocket.
pub(crate) fn with_offline_access(
    config: SessionConfig,
    args: &SampleAccessArgs,
) -> Result<SessionConfig, RuntimeError> {
    Ok(with_sample_access(config, args)?
        .with_score_websocket_access(rustel_runtime::ScoreWebSocketAccess::denied()))
}

pub(crate) fn with_sample_access(
    mut config: SessionConfig,
    args: &SampleAccessArgs,
) -> Result<SessionConfig, RuntimeError> {
    let mut access = ScoreSampleAccess::denied();
    if !args.strict_origins {
        access.permit_builtin_sources();
    }
    for source in &args.sources {
        access
            .permit_source(source)
            .map_err(RuntimeError::Message)?;
    }
    if let Some(root) = &args.local_root {
        access
            .permit_local_root(root)
            .map_err(RuntimeError::Message)?;
    }
    config.score_sample_access = access;
    config.set_folder.clone_from(&args.set_folder);
    if args.csound {
        config.score_import_access.permit_csound();
    }
    for origin in &args.import_origins {
        config
            .score_import_access
            .permit_origin(origin)
            .map_err(RuntimeError::Message)?;
    }
    if let Some(root) = &args.local_orchestras {
        config
            .score_import_access
            .permit_local_root(root)
            .map_err(RuntimeError::Message)?;
    }
    #[cfg(feature = "osc")]
    {
        let mut osc_access = ScoreOscAccess::loopback_only();
        for host in &args.osc_hosts {
            osc_access
                .permit_host(host)
                .map_err(RuntimeError::Message)?;
        }
        config.score_osc_access = osc_access;
    }
    #[cfg(feature = "mqtt")]
    {
        let mut mqtt_access = ScoreMqttAccess::loopback_only();
        for host in &args.mqtt_hosts {
            mqtt_access
                .permit_host(host)
                .map_err(RuntimeError::Message)?;
        }
        config.score_mqtt_access = mqtt_access;
    }
    for address in &args.websocket_addresses {
        config
            .score_websocket_access
            .permit_address(address)
            .map_err(RuntimeError::Message)?;
    }
    Ok(config)
}

/// Evaluate a `--prebake` file before a score is checked or queried, and
/// give the names it defines to the lint.
pub(crate) fn load_prebake(
    session: &mut Session,
    prebake: Option<&std::path::Path>,
) -> Result<rustel_runtime::lint::LintContext, RuntimeError> {
    let Some(path) = prebake else {
        return Ok(rustel_runtime::lint::LintContext::default());
    };
    let source = read_bounded_file(path, "prebake")?;
    // A sample import in the prebake reports through the command's own
    // channel, as one in the score does.
    if !rustel_runtime::sounds::samples_imports(&source).is_empty() {
        session.set_direct_diagnostic_logging(false);
    }
    session.evaluate_prebake_cancellable(&source, &EVALUATION_CANCELLED)?;
    Ok(rustel_runtime::lint::LintContext::from_evaluated_setup(
        session.defined_setup_names().iter().cloned(),
        [source.as_str()],
    ))
}

/// Score and optional prebake loaded before live playback.
/// Keep both together so the live producer receives the explicit prebake.
pub(crate) struct LoadedLiveSources {
    pub(crate) score: String,
    pub(crate) prebake: Option<(PathBuf, String)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub(crate) enum RenderCliFormat {
    Wav,
    ScalarWav,
    /// The scalar render as 32-bit float WAV, unclamped. For comparing
    /// against a browser, whose OfflineAudioContext returns unclamped floats;
    /// a normal bounce should stay `scalar-wav`, which is what strudel.cc
    /// itself writes.
    ScalarF32,
    OnsetJson,
    /// The scalar render LAME-encoded at 320 kbps.
    Mp3,
    /// A Type 1 Standard MIDI File.
    Midi,
}

impl From<RenderCliFormat> for RenderFormat {
    fn from(value: RenderCliFormat) -> Self {
        match value {
            RenderCliFormat::Wav => RenderFormat::Wav,
            RenderCliFormat::ScalarWav => RenderFormat::ScalarWav,
            RenderCliFormat::ScalarF32 => RenderFormat::ScalarF32Wav,
            RenderCliFormat::OnsetJson => RenderFormat::OnsetJson,
            RenderCliFormat::Mp3 => RenderFormat::ScalarMp3,
            RenderCliFormat::Midi => RenderFormat::Midi,
        }
    }
}
