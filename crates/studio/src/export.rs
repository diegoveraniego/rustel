//! Export one score from the studio: the sheet that asks how long, and the
//! thread that renders it.
//!
//! An export is always one score - the scene in the focused pane, as
//! written - because a bounce of "the set" would mean nothing. The two
//! prebakes run before it, as they do before a score in play, so a name a
//! set has taught the engine is there for the bounce too. Its library holds
//! the imported sources and the set's own samples that play has. It is the
//! same offline render `rustel export` performs, in a session of its own on
//! a thread of its own, so the engine playing the room is never touched.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::widgets::Widget;
use unicode_width::UnicodeWidthStr;

use super::prebake::{self, PrebakeScope};
use super::theme::Theme;
use rustel_runtime::samples::{GlobalSource, SampleLibrary, ScoreSampleAccess};
use rustel_runtime::{MP3_EXPORT, RenderFormat, Session, SessionConfig};
use rustel_transpiler::Language;

/// The ceiling a silence-ended export can run to.
const UNTIL_SILENCE_CEILING_SECS: f64 = 600.0;
/// How long the render waits for samples before bouncing without them.
const SAMPLE_WAIT: Duration = Duration::from_secs(60);

fn silence_hold_duration(hold_secs: f64) -> std::io::Result<Duration> {
    if !hold_secs.is_finite() || hold_secs < 0.1 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "silence hold must be a finite positive number",
        ));
    }
    // A hold longer than the render ceiling cannot finish by silence.
    Ok(Duration::from_secs_f64(
        hold_secs.min(UNTIL_SILENCE_CEILING_SECS),
    ))
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Length {
    Cycles(f64),
    UntilSilence { floor_db: f64, hold_secs: f64 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExportFormat {
    Wav,
    Mp3,
    Midi,
}

impl ExportFormat {
    pub fn extension(self) -> &'static str {
        match self {
            Self::Wav => "wav",
            Self::Mp3 => "mp3",
            Self::Midi => "mid",
        }
    }

    pub fn is_audio(self) -> bool {
        !matches!(self, Self::Midi)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ExportSettings {
    pub length: Length,
    pub format: ExportFormat,
    /// Writes a `<name> stems` folder beside the bounce instead of the one
    /// file, so it needs the wav format; the sheet keeps the two in step.
    pub stems: bool,
    pub limiter_enabled: bool,
    /// Snapshot of the mixer, kept even when bypassed so the export can enable it.
    pub limiter: rustel_audio::RenderLimiter,
}

impl Default for ExportSettings {
    fn default() -> Self {
        Self {
            length: Length::Cycles(16.0),
            format: ExportFormat::Wav,
            stems: false,
            limiter_enabled: false,
            limiter: rustel_audio::RenderLimiter {
                settings: rustel_audio::LimiterSettings {
                    threshold_db: rustel_audio::DEFAULT_THRESHOLD_DB,
                    character: rustel_audio::LimiterCharacter::default(),
                },
                makeup: false,
            },
        }
    }
}

impl ExportSettings {
    pub fn extension(&self) -> &'static str {
        self.format.extension()
    }

    pub fn describe_length(&self) -> String {
        match self.length {
            Length::Cycles(cycles) => format!("{} cycles", trim_number(cycles)),
            Length::UntilSilence {
                floor_db,
                hold_secs,
            } => format!(
                "until silence ({} dB for {} s)",
                trim_number(floor_db),
                trim_number(hold_secs)
            ),
        }
    }
}

fn trim_number(value: f64) -> String {
    let text = format!("{value:.2}");
    text.trim_end_matches('0').trim_end_matches('.').to_owned()
}

/// Which line of the sheet the keys go to.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Field {
    Length,
    /// Cycles, or the floor in dB when ending on silence.
    First,
    /// The hold, only when ending on silence.
    Second,
    Format,
    Limiter,
    Stems,
    /// The `to` line: the path itself, typed.
    Target,
}

impl Field {
    fn next(self, silence: bool) -> Self {
        match (self, silence) {
            (Self::Length, _) => Self::First,
            (Self::First, true) => Self::Second,
            (Self::First, false) | (Self::Second, _) => Self::Format,
            (Self::Format, _) => Self::Limiter,
            (Self::Limiter, _) => Self::Stems,
            (Self::Stems, _) => Self::Target,
            (Self::Target, _) => Self::Length,
        }
    }

    fn previous(self, silence: bool) -> Self {
        match (self, silence) {
            (Self::Length, _) => Self::Target,
            (Self::First, _) => Self::Length,
            (Self::Second, _) => Self::First,
            (Self::Format, true) => Self::Second,
            (Self::Format, false) => Self::First,
            (Self::Limiter, _) => Self::Format,
            (Self::Stems, _) => Self::Limiter,
            (Self::Target, _) => Self::Stems,
        }
    }
}

/// Where each control of the sheet is drawn, so a click lands on what the
/// reader sees. The radio labels are as wide as their text, so these come
/// from the one computation the painter also draws from.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SheetLayout {
    pub panel: Rect,
    pub cycles: Rect,
    pub until_silence: Rect,
    /// The cycles, or the floor when ending on silence.
    pub first: Rect,
    /// The hold; empty unless ending on silence.
    pub second: Rect,
    pub wav: Rect,
    pub mp3: Rect,
    pub midi: Rect,
    pub limiter_off: Rect,
    pub limiter_on: Rect,
    pub stems_off: Rect,
    pub stems_on: Rect,
    pub target: Rect,
}

/// What a click on the sheet landed on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hit {
    Length { silence: bool },
    Number(Field),
    Format(ExportFormat),
    Limiter { enabled: bool },
    Stems { on: bool },
    Target,
}

/// The strings the sheet shows, built once for the painter and the layout.
struct Texts {
    cycles: String,
    silence: String,
    first: String,
    second: String,
}

fn radio(on: bool, text: &str) -> String {
    format!("{} {text}", if on { "●" } else { "○" })
}

/// The open sheet.
#[derive(Clone, Debug, PartialEq)]
pub struct ExportSheet {
    pub scene_name: String,
    pub settings: ExportSettings,
    pub field: Field,
    /// Digits typed into the number under the caret, until they are taken.
    typed: String,
    pub target: PathBuf,
    /// The musician edited `target`: it is written as it reads.
    path_typed: bool,
    /// Vim Command mode until `i` or `a` asks to type.
    pub(crate) vim_insert: bool,
}

/// What a key did to the sheet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SheetAction {
    Nothing,
    Close,
    Render,
}

impl ExportSheet {
    pub fn open(
        scene_name: String,
        settings: ExportSettings,
        directory: &Path,
        unix_seconds: i64,
    ) -> Self {
        let mut sheet = Self {
            scene_name,
            settings,
            field: Field::Length,
            typed: String::new(),
            target: PathBuf::new(),
            path_typed: false,
            vim_insert: false,
        };
        sheet.target = directory.join(sheet.filename(unix_seconds));
        sheet
    }

    fn filename(&self, unix_seconds: i64) -> String {
        let tape = rustel_runtime::session_log::default_session_filename(
            unix_seconds,
            Some(Path::new(&self.scene_name)),
        );
        let base = tape
            .strip_suffix(rustel_runtime::product::SESSION_FILE_SUFFIX)
            .unwrap_or(&tape);
        format!("{base}.{}", self.settings.extension())
    }

    pub(crate) fn vim_insert(&self) -> bool {
        self.vim_insert
    }

    pub(crate) fn set_vim_insert(&mut self, insert: bool) {
        self.vim_insert = insert;
    }

    /// Space toggles a choice on these lines. On a number or the path it
    /// is text, so Command keeps it out until Insert.
    pub(crate) fn space_changes_a_choice(&self) -> bool {
        matches!(
            self.field,
            Field::Length | Field::Format | Field::Limiter | Field::Stems
        )
    }

    fn silence(&self) -> bool {
        matches!(self.settings.length, Length::UntilSilence { .. })
    }

    /// The format's extension on the target - only where the extension is
    /// the sheet's own (or missing), so a typed `take.final` is left alone.
    fn retarget(&mut self) {
        let extension = self
            .target
            .extension()
            .and_then(|extension| extension.to_str())
            .map(str::to_ascii_lowercase);
        if matches!(
            extension.as_deref(),
            None | Some("wav" | "mp3" | "mid" | "midi")
        ) {
            self.target.set_extension(self.settings.extension());
        }
    }

    /// Stems need the wav format, so the pair moves together: stems on
    /// takes the format back to wav, and another format turns stems off.
    fn set_stems(&mut self, stems: bool) {
        self.settings.stems = stems;
        if stems && self.settings.format != ExportFormat::Wav {
            self.settings.format = ExportFormat::Wav;
            self.retarget();
        }
    }

    fn choose_format(&mut self, format: ExportFormat) {
        if format == ExportFormat::Mp3 && !MP3_EXPORT {
            return;
        }
        if format == ExportFormat::Midi
            && matches!(self.settings.length, Length::UntilSilence { .. })
        {
            self.settings.length = Length::Cycles(16.0);
        }
        if self.settings.format != format {
            self.settings.format = format;
            if format != ExportFormat::Wav {
                self.settings.stems = false;
            }
            self.retarget();
        }
    }

    fn texts(&self) -> Texts {
        let first = self.number_text(Field::First);
        let second = self.number_text(Field::Second);
        let (cycles, silence) = if self.silence() {
            (
                "cycles".to_owned(),
                format!("until silence ({first} dB for {second} s)"),
            )
        } else {
            (format!("{first} cycles"), "until silence".to_owned())
        };
        Texts {
            cycles,
            silence,
            first,
            second,
        }
    }

    /// A click: the caret moves there, and a radio is chosen outright - a
    /// label is unambiguous in a way a whole row is not.
    pub fn click(&mut self, hit: Hit) {
        self.commit_typed();
        self.vim_insert = false;
        match hit {
            Hit::Length { silence } => {
                self.field = Field::Length;
                if silence != self.silence() && (!silence || self.settings.format.is_audio()) {
                    self.toggle_choice();
                }
            }
            Hit::Number(field) => self.field = field,
            Hit::Format(format) => {
                self.field = Field::Format;
                self.choose_format(format);
            }
            Hit::Target => self.field = Field::Target,
            Hit::Limiter { enabled } => {
                self.field = Field::Limiter;
                if self.settings.format.is_audio() {
                    self.settings.limiter_enabled = enabled;
                }
            }
            Hit::Stems { on } => {
                self.field = Field::Stems;
                self.set_stems(on);
            }
        }
    }

    pub fn tab(&mut self, backwards: bool) {
        self.commit_typed();
        self.vim_insert = false;
        self.field = if backwards {
            self.field.previous(self.silence())
        } else {
            self.field.next(self.silence())
        };
    }

    /// ←/→: select the choice in that direction, or nudge a number.
    ///
    /// Choice arrows are deliberately idempotent so a held key reported as
    /// `Press, Repeat…` cannot flicker between modes on iTerm2 or another
    /// enhanced-keyboard terminal. Space retains the explicit toggle gesture.
    pub fn step(&mut self, direction: i8) {
        self.commit_typed();
        match self.field {
            Field::Length => {
                self.settings.length = if direction > 0 {
                    match self.settings.length {
                        Length::Cycles(_) if self.settings.format.is_audio() => {
                            Length::UntilSilence {
                                floor_db: -60.0,
                                hold_secs: 2.0,
                            }
                        }
                        current => current,
                    }
                } else {
                    match self.settings.length {
                        Length::UntilSilence { .. } => Length::Cycles(16.0),
                        current @ Length::Cycles(_) => current,
                    }
                };
            }
            Field::Format => {
                // The radios read wav, mp3, midi, so an arrow steps onto
                // the neighbour that way and holds at the end of the row.
                let next = match (self.settings.format, direction > 0) {
                    (ExportFormat::Wav, true) if MP3_EXPORT => ExportFormat::Mp3,
                    (ExportFormat::Wav, true) | (ExportFormat::Mp3, true) => ExportFormat::Midi,
                    (ExportFormat::Midi, false) if MP3_EXPORT => ExportFormat::Mp3,
                    (ExportFormat::Midi, false) | (ExportFormat::Mp3, false) => ExportFormat::Wav,
                    (current, _) => current,
                };
                self.choose_format(next);
            }
            Field::Limiter => {
                if self.settings.format.is_audio() {
                    self.settings.limiter_enabled = direction > 0;
                }
            }
            Field::Stems => self.set_stems(direction > 0),
            Field::First => match &mut self.settings.length {
                Length::Cycles(cycles) => {
                    *cycles = (*cycles
                        + f64::from(direction) * if *cycles >= 16.0 { 4.0 } else { 1.0 })
                    .max(1.0)
                }
                Length::UntilSilence { floor_db, .. } => {
                    *floor_db = (*floor_db + f64::from(direction) * 6.0).clamp(-120.0, 0.0)
                }
            },
            Field::Second => {
                if let Length::UntilSilence { hold_secs, .. } = &mut self.settings.length {
                    *hold_secs = (*hold_secs + f64::from(direction) * 0.5)
                        .clamp(0.1, UNTIL_SILENCE_CEILING_SECS);
                }
            }
            Field::Target => {}
        }
    }

    fn toggle_choice(&mut self) {
        self.commit_typed();
        match self.field {
            Field::Length => {
                if self.settings.format.is_audio() {
                    self.settings.length = match self.settings.length {
                        Length::Cycles(_) => Length::UntilSilence {
                            floor_db: -60.0,
                            hold_secs: 2.0,
                        },
                        Length::UntilSilence { .. } => Length::Cycles(16.0),
                    };
                }
            }
            Field::Format => {
                let next = match self.settings.format {
                    ExportFormat::Wav if MP3_EXPORT => ExportFormat::Mp3,
                    ExportFormat::Wav => ExportFormat::Midi,
                    ExportFormat::Mp3 => ExportFormat::Midi,
                    ExportFormat::Midi => ExportFormat::Wav,
                };
                self.choose_format(next);
            }
            Field::Limiter => {
                if self.settings.format.is_audio() {
                    self.settings.limiter_enabled = !self.settings.limiter_enabled;
                }
            }
            Field::Stems => {
                let stems = !self.settings.stems;
                self.set_stems(stems);
            }
            Field::First | Field::Second | Field::Target => {}
        }
    }

    /// Digits typed on a number line replace it; on the `to` line the keys
    /// edit the path itself.
    pub fn type_char(&mut self, character: char) {
        if self.field == Field::Target {
            if !character.is_control() {
                let mut path = self.target.to_string_lossy().into_owned();
                path.push(character);
                self.target = PathBuf::from(path);
                self.path_typed = true;
            }
            return;
        }
        if !matches!(self.field, Field::First | Field::Second) {
            return;
        }
        if character.is_ascii_digit()
            || character == '.'
            || (character == '-' && self.typed.is_empty())
        {
            self.typed.push(character);
        }
    }

    pub fn backspace(&mut self) {
        if self.field == Field::Target {
            let mut path = self.target.to_string_lossy().into_owned();
            path.pop();
            self.target = PathBuf::from(path);
            self.path_typed = true;
            return;
        }
        self.typed.pop();
    }

    fn commit_typed(&mut self) {
        if self.typed.is_empty() {
            return;
        }
        let typed = std::mem::take(&mut self.typed);
        let Ok(value) = typed.parse::<f64>() else {
            return;
        };
        if !value.is_finite() {
            return;
        }
        match (self.field, &mut self.settings.length) {
            (Field::First, Length::Cycles(cycles)) => *cycles = value.max(0.25),
            (Field::First, Length::UntilSilence { floor_db, .. }) => {
                *floor_db = value.clamp(-120.0, 0.0)
            }
            (Field::Second, Length::UntilSilence { hold_secs, .. }) => {
                *hold_secs = value.clamp(0.1, UNTIL_SILENCE_CEILING_SECS)
            }
            _ => {}
        }
    }

    pub fn key(&mut self, code: crossterm::event::KeyCode, shift: bool) -> SheetAction {
        use crossterm::event::KeyCode;
        match code {
            KeyCode::Esc => return SheetAction::Close,
            KeyCode::Enter => {
                self.commit_typed();
                return SheetAction::Render;
            }
            KeyCode::Tab => self.tab(shift),
            KeyCode::BackTab | KeyCode::Up => self.tab(true),
            KeyCode::Down => self.tab(false),
            KeyCode::Left => self.step(-1),
            KeyCode::Right => self.step(1),
            KeyCode::Backspace => self.backspace(),
            KeyCode::Char(' ')
                if matches!(
                    self.field,
                    Field::Length | Field::Format | Field::Limiter | Field::Stems
                ) =>
            {
                self.toggle_choice()
            }
            KeyCode::Char(character) => self.type_char(character),
            _ => {}
        }
        SheetAction::Nothing
    }

    /// The settings as they stand, digits included. A typed path without
    /// an extension gets the format's here, so the file is what the sheet
    /// said it would be.
    pub fn settings(&mut self) -> ExportSettings {
        self.commit_typed();
        self.retarget();
        self.settings
    }

    /// Keep the suggested name for this job until it finishes writing.
    pub fn reserve_target(&self) -> std::io::Result<ExportTarget> {
        if self.path_typed {
            return Ok(self.target.clone().into());
        }
        ExportTarget::reserve(&self.target, self.settings.stems)
    }

    fn number_text(&self, field: Field) -> String {
        if self.field == field && !self.typed.is_empty() {
            return self.typed.clone();
        }
        match (field, self.settings.length) {
            (Field::First, Length::Cycles(cycles)) => trim_number(cycles),
            (Field::First, Length::UntilSilence { floor_db, .. }) => trim_number(floor_db),
            (Field::Second, Length::UntilSilence { hold_secs, .. }) => trim_number(hold_secs),
            _ => String::new(),
        }
    }
}

/// Columns of the little scope beside a render's progress.
pub const SCOPE_COLUMNS: usize = 16;

/// How far a render has got, and what it sounds like, for the header.
struct Progress {
    frames_written: AtomicUsize,
    frames_total: AtomicUsize,
    sample_rate: AtomicUsize,
    /// Peak of each of the last few slices of rendered audio.
    peaks: Mutex<std::collections::VecDeque<f32>>,
    /// The plugin lines of the report: see `RenderReport::plugin_lines`.
    plugin_lines: Mutex<Vec<String>>,
}

/// One look at a render in progress.
#[derive(Clone, Debug, PartialEq)]
pub struct ExportGlance {
    pub scene_name: String,
    /// Rendered so far, in seconds of audio.
    pub seconds: f64,
    /// Of the length asked for - `None` when the end is decided by silence.
    pub percent: Option<u8>,
    pub peaks: [f32; SCOPE_COLUMNS],
    /// True while the render wrote no frame: it loads its samples or
    /// builds its plugin copies, and a finish now leaves no file.
    pub preparing: bool,
}

/// The peaks of a render in progress, as one line of block heights: the
/// picture a DAW's render window gives of what it is writing.
pub(crate) fn scope_line(peaks: &[f32; SCOPE_COLUMNS]) -> String {
    const BARS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
    peaks
        .iter()
        .map(|peak| {
            let level = peak.clamp(0.0, 1.0).sqrt();
            BARS[((level * 7.0).round() as usize).min(7)]
        })
        .collect()
}

/// Snapshot the host default and any persisted score override for an isolated
/// export. Re-evaluating source text can then override this inherited value.
/// The export imports scripts from the origins of the permissions page,
/// reads samples and media under its grants, and runs orchestras under its
/// switch, too. An export renders faster than time, so it never follows the
/// pointer: `mousex` reads 0, the same in every bounce.
pub(super) fn session_config(
    default: &SessionConfig,
    host_default: usize,
    score_override: Option<usize>,
    import_origins: &[String],
    sample_grants: &super::engine::SampleGrants,
    csound_allowed: bool,
) -> SessionConfig {
    let mut config = default
        .clone()
        .with_max_polyphony(score_override.unwrap_or(host_default))
        .with_score_import_access(super::engine::import_access(
            default,
            import_origins,
            csound_allowed,
        ))
        .with_score_sample_access(super::engine::sample_access(default, sample_grants))
        .with_score_websocket_access(rustel_runtime::ScoreWebSocketAccess::denied());
    config.pointer = None;
    config
}

/// What one bounce plays: the score's source, the language it is written
/// in, the two setup sources that run before it, and the sounds the
/// studio adds to the default library.
pub struct ExportScore {
    pub source: String,
    /// The language of `source`, from its scene's file.
    pub language: Language,
    /// Whose text `source` is: a shared session's text bounces with no more
    /// reach than it plays with.
    pub origin: rustel_runtime::ScoreOrigin,
    pub prebakes: [String; 2],
    pub csound: rustel_runtime::CsoundSnapshot,
    pub samples: ExportSamples,
}

/// The sounds play has beyond the default library: the player's bank
/// renames, the sources on Settings > Samples and the set's own folder.
#[derive(Default)]
pub struct ExportSamples {
    pub bank_renames: HashMap<String, String>,
    pub source_bank_renames: HashMap<(String, String), String>,
    pub global_sources: Vec<GlobalSource>,
    pub set_folder: Option<PathBuf>,
}

impl ExportSamples {
    /// Give the bounce's library what the studio gives the engine's, in the
    /// same order: the renames first, so imported banks arrive under the
    /// names the player chose. The folders are read again here, so a
    /// source that does not read now is left out of the bounce. The studio
    /// log already names such a source.
    fn adopt(&self, library: &SampleLibrary, access: &ScoreSampleAccess) {
        library.set_import_policy(access.clone());
        library.set_bank_renames(self.bank_renames.clone());
        library.set_source_bank_renames(self.source_bank_renames.clone());
        if let Some(folder) = &self.set_folder {
            let _ = library.adopt_set_folder(folder);
        }
        library.adopt_global_sources(&self.global_sources);
    }
}

/// A suggested name owns a private directory beside the output during the bounce.
#[derive(Debug)]
pub struct ExportTarget {
    pub(super) path: PathBuf,
    reservation: Option<tempfile::TempDir>,
}

impl From<PathBuf> for ExportTarget {
    fn from(path: PathBuf) -> Self {
        Self {
            path,
            reservation: None,
        }
    }
}

impl ExportTarget {
    fn reserve(target: &Path, stems: bool) -> std::io::Result<Self> {
        use std::io::ErrorKind;
        let parent = target
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        std::fs::create_dir_all(parent)?;
        for number in 1.. {
            let path = rustel_runtime::session_log::numbered_path(target, number);
            let folder;
            let output = if stems {
                folder = rustel_audio::stems_folder(&path);
                &folder
            } else {
                &path
            };
            let mut name = std::ffi::OsString::from(".rustel-export-");
            name.push(output.file_name().ok_or(ErrorKind::InvalidInput)?);
            let reservation = match tempfile::Builder::new()
                .prefix(&name)
                .rand_bytes(0)
                .tempdir_in(parent)
            {
                Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
                result => result?,
            };
            match output.symlink_metadata() {
                Ok(_) => continue,
                Err(error) if error.kind() == ErrorKind::NotFound => {
                    return Ok(Self {
                        path,
                        reservation: Some(reservation),
                    });
                }
                Err(error) => return Err(error),
            }
        }
        unreachable!("every numbered export name is taken")
    }

    fn write(
        self,
        stems: bool,
        render: impl FnOnce(&Path) -> Result<f64, String>,
    ) -> Result<f64, String> {
        let Some(reservation) = &self.reservation else {
            return render(&self.path);
        };
        // The stems writer already creates its output directory exclusively.
        if stems {
            return render(&self.path);
        }
        let staged = reservation
            .path()
            .join(self.path.file_name().unwrap_or_default());
        let outcome = render(&staged);
        // A bounce can report a refused note after writing usable audio.
        // Stopping before the first frame produces no file.
        if staged.try_exists().map_err(|error| error.to_string())? {
            tempfile::TempPath::try_from_path(staged)
                .and_then(|file| {
                    file.persist_noclobber(&self.path)
                        .map_err(|error| error.error)
                })
                .map_err(|error| format!("cannot write {}: {error}", self.path.display()))?;
        }
        outcome
    }
}

/// The render, on its own thread.
pub struct ExportJob {
    pub scene_name: String,
    pub target: PathBuf,
    pub started: Instant,
    /// What the job writes. An audio job can fade out early.
    format: ExportFormat,
    /// Ends by silence, so a percentage would be of a ceiling nobody chose.
    open_ended: bool,
    /// Writes a stems folder beside the target instead of the one file.
    stems: bool,
    receiver: Receiver<Result<f64, String>>,
    progress: Arc<Progress>,
    finish: Arc<AtomicBool>,
    finished_early: bool,
}

impl ExportJob {
    /// Render `score` with `settings` into `target`. `config` is the
    /// studio's current session configuration, including the current host
    /// polyphony default. The source may override it with setMaxPolyphony.
    /// The score's `prebakes` are the two setup sources in
    /// [`PrebakeScope::ALL`] order - the global one first, then the set's -
    /// run before the score, as the engine runs them before a score in play.
    pub fn start(
        scene_name: String,
        score: ExportScore,
        settings: ExportSettings,
        config: SessionConfig,
        target: impl Into<ExportTarget>,
    ) -> std::io::Result<Self> {
        if settings.format == ExportFormat::Midi
            && matches!(settings.length, Length::UntilSilence { .. })
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "a MIDI export needs a cycle length",
            ));
        }
        if let Length::UntilSilence { hold_secs, .. } = settings.length {
            silence_hold_duration(hold_secs)?;
        }
        let (sender, receiver) = channel();
        let destination = target.into();
        // The status line keeps the path while the worker owns its reservation.
        let target = destination.path.clone();
        let progress = Arc::new(Progress {
            frames_written: AtomicUsize::new(0),
            frames_total: AtomicUsize::new(0),
            sample_rate: AtomicUsize::new(config.sample_rate as usize),
            peaks: Mutex::new(std::collections::VecDeque::with_capacity(SCOPE_COLUMNS)),
            plugin_lines: Mutex::new(Vec::new()),
        });
        let finish = Arc::new(AtomicBool::new(false));
        let worker_progress = Arc::clone(&progress);
        let worker_finish = Arc::clone(&finish);
        thread::Builder::new()
            .name("studio-export".into())
            // A bounce evaluates and queries exactly as the engine does, so it
            // needs the engine's stack. On the platform default the JavaScript
            // runtime's budget is larger than the thread it is measured
            // against, and a refusal it means to report becomes a crash.
            .stack_size(rustel_runtime::QUERY_WORKER_STACK_BYTES)
            .spawn(move || {
                let outcome = destination.write(settings.stems, |path| {
                    render(
                        &score,
                        settings,
                        config,
                        path,
                        &worker_progress,
                        &worker_finish,
                    )
                });
                let _ = sender.send(outcome);
            })?;
        Ok(Self {
            scene_name,
            target,
            started: Instant::now(),
            format: settings.format,
            stems: settings.stems,
            open_ended: settings.format.is_audio()
                && matches!(settings.length, Length::UntilSilence { .. }),
            receiver,
            progress,
            finish,
            finished_early: false,
        })
    }

    /// Where the files land: the stems folder when the bounce is stems, the
    /// target itself when it is the one file.
    pub fn output(&self) -> PathBuf {
        if self.stems {
            rustel_audio::stems_folder(&self.target)
        } else {
            self.target.clone()
        }
    }

    /// Seconds rendered, or why not. `None` while it is still going.
    pub fn poll(&self) -> Option<Result<f64, String>> {
        match self.receiver.try_recv() {
            Ok(result) => Some(result),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => {
                Some(Err("export worker stopped unexpectedly".into()))
            }
        }
    }

    /// End the render now: a tenth of a second of fade, then the file is
    /// closed with everything rendered so far. Before the first frame the
    /// render ends with no file.
    pub fn finish(&mut self) {
        self.finished_early = true;
        self.finish.store(true, Ordering::Relaxed);
    }

    pub fn finished_early(&self) -> bool {
        self.finished_early
    }

    pub fn is_audio(&self) -> bool {
        self.format.is_audio()
    }

    /// The plugin lines of the render that refuse no note: see
    /// `RenderReport::plugin_lines`. The render keeps them for its outcome.
    pub fn take_plugin_lines(&self) -> Vec<String> {
        let lines = self.progress.plugin_lines.lock();
        lines
            .map(|mut lines| std::mem::take(&mut *lines))
            .unwrap_or_default()
    }

    /// A job whose render landed with `outcome` and whose report gave
    /// `plugin_lines`.
    #[cfg(test)]
    pub(crate) fn landed_for_test(
        scene_name: &str,
        outcome: Result<f64, String>,
        plugin_lines: Vec<String>,
    ) -> Self {
        let (sender, receiver) = channel();
        let _ = sender.send(outcome);
        Self {
            scene_name: scene_name.into(),
            target: PathBuf::new(),
            started: Instant::now(),
            format: ExportFormat::Wav,
            open_ended: false,
            stems: false,
            receiver,
            progress: Arc::new(Progress {
                frames_written: AtomicUsize::new(0),
                frames_total: AtomicUsize::new(0),
                sample_rate: AtomicUsize::new(48_000),
                peaks: Mutex::new(std::collections::VecDeque::new()),
                plugin_lines: Mutex::new(plugin_lines),
            }),
            finish: Arc::new(AtomicBool::new(false)),
            finished_early: false,
        }
    }

    pub fn glance(&self) -> ExportGlance {
        let written = self.progress.frames_written.load(Ordering::Relaxed);
        let total = self.progress.frames_total.load(Ordering::Relaxed);
        let rate = self.progress.sample_rate.load(Ordering::Relaxed).max(1);
        let mut peaks = [0.0f32; SCOPE_COLUMNS];
        if let Ok(recent) = self.progress.peaks.lock() {
            let start = SCOPE_COLUMNS.saturating_sub(recent.len());
            for (slot, peak) in peaks[start..].iter_mut().zip(recent.iter()) {
                *slot = *peak;
            }
        }
        ExportGlance {
            scene_name: self.scene_name.clone(),
            seconds: written as f64 / rate as f64,
            percent: (!self.open_ended && total > 0)
                .then(|| ((written as f64 / total as f64) * 100.0).round().min(100.0) as u8),
            peaks,
            preparing: written == 0,
        }
    }
}

fn render(
    score: &ExportScore,
    settings: ExportSettings,
    mut config: SessionConfig,
    target: &Path,
    progress: &Progress,
    finish: &Arc<AtomicBool>,
) -> Result<f64, String> {
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("cannot create {}: {error}", parent.display()))?;
    }
    let shared = score.origin == rustel_runtime::ScoreOrigin::Shared;
    if shared {
        config.set_folder = None;
        config.score_sample_access = config.score_sample_access.for_shared();
    }
    let mut session = Session::with_config(config).map_err(|error| error.to_string())?;
    let audio = settings.format.is_audio();
    if !shared {
        // Seed cached files before setups can request them again.
        session.restore_csound_snapshot(&score.csound);
    }
    if audio {
        session.set_export_limiter(settings.limiter_enabled.then_some(settings.limiter));
        session.set_stems_export(settings.stems);
        // The render does not care what the CLI would print. A library that
        // cannot be reached leaves the synths sounding, and the export fails
        // on each sample it lacks.
        let _ = session.enable_default_samples();
        if !shared && let Some(library) = session.sample_library() {
            score
                .samples
                .adopt(library, &session.config().score_sample_access);
        }
    } else {
        // A MIDI file plays no sample, but a getDuration call reads one.
        session.enable_default_samples_for_durations();
    }
    if !shared {
        // What play runs, the bounce runs: the two setups first, so a score can
        // call by name what its set taught the heap. A setup the engine refuses
        // stops the bounce naming itself, not the score line that misses it.
        // Only a setup emptied down to nothing is nothing to run.
        for (scope, setup) in PrebakeScope::ALL.iter().zip(&score.prebakes) {
            if prebake::is_blank(setup) {
                continue;
            }
            session
                .evaluate_prebake(setup)
                .map_err(|error| format!("prebake ({}): {error}", scope.label()))?;
        }
        // Keep setup additions, with accepted definitions taking precedence.
        let mut csound = session.csound_snapshot();
        csound
            .merge(&score.csound)
            .map_err(|error| error.to_string())?;
        session.restore_csound_snapshot(&csound);
    }
    // A score that defines no pattern is refused, as the CLI export refuses
    // it, rather than written as a silent file.
    session.set_next_origin(score.origin);
    session
        .evaluate_playable_cancellable(
            &score.source,
            score.language,
            &std::sync::atomic::AtomicBool::new(false),
        )
        .map_err(|error| error.to_string())?;
    if audio {
        let sounds = rustel_runtime::sounds::in_score(&score.source);
        session.prefetch_sounds(&sounds);
        // The export chord ends this wait. No frame exists yet, so the
        // export ends with no file.
        let _ = session.wait_for_sample_loads_until(SAMPLE_WAIT, || finish.load(Ordering::Relaxed));
        if finish.load(Ordering::Relaxed) {
            return Err(rustel_runtime::RENDER_ENDED_BEFORE_AUDIO.to_owned());
        }
    }
    let duration = match settings.length {
        // A tempo lane can change the tempo on the way, so the bounce ends
        // at its last cycle; this length is only the first guess.
        Length::Cycles(cycles) => {
            session.set_render_cycles(Some(cycles));
            cycles / session.config().cps
        }
        Length::UntilSilence {
            floor_db,
            hold_secs,
        } if audio => {
            let floor = 10f64.powf(floor_db / 20.0) as f32;
            let hold = silence_hold_duration(hold_secs).map_err(|error| error.to_string())?;
            session.stop_export_when_silent(floor, hold);
            UNTIL_SILENCE_CEILING_SECS
        }
        Length::UntilSilence { .. } => {
            return Err("a MIDI export needs a cycle length".into());
        }
    };
    let format = match settings.format {
        ExportFormat::Wav => RenderFormat::ScalarWav,
        ExportFormat::Mp3 => RenderFormat::ScalarMp3,
        ExportFormat::Midi => RenderFormat::Midi,
    };
    let report = if audio {
        let rate = session.config().sample_rate;
        progress.sample_rate.store(rate as usize, Ordering::Relaxed);
        // A slice of the scope is a sixteenth of a second: the header redraws
        // no faster, and a peak per slice is all it shows.
        let slice_frames = (rate as usize / 16).max(1);
        let mut slice_peak = 0.0f32;
        let mut slice_seen = 0usize;
        let mut observer = |tick: rustel_audio::RenderTick<'_>| {
            progress
                .frames_written
                .store(tick.frames_written, Ordering::Relaxed);
            progress
                .frames_total
                .store(tick.frames_total, Ordering::Relaxed);
            slice_peak = tick
                .block
                .iter()
                .fold(slice_peak, |peak, sample| peak.max(sample.abs()));
            slice_seen += tick.block.len() / 2;
            if slice_seen >= slice_frames {
                if let Ok(mut peaks) = progress.peaks.try_lock() {
                    if peaks.len() >= SCOPE_COLUMNS {
                        peaks.pop_front();
                    }
                    peaks.push_back(slice_peak);
                }
                slice_peak = 0.0;
                slice_seen = 0;
            }
        };
        session
            .render_controlled(
                duration,
                target,
                format,
                false,
                Some(&mut observer),
                Some(Arc::clone(finish)),
            )
            .map_err(|error| error.to_string())?
    } else {
        session
            .render_controlled(duration, target, format, false, None, None)
            .map_err(|error| error.to_string())?
    };
    if let Ok(mut lines) = progress.plugin_lines.lock() {
        lines.clone_from(&report.plugin_lines);
        lines.extend(report.unknown_chords.iter().cloned());
        lines.extend(
            report
                .midi
                .iter()
                .flat_map(|midi| midi.warnings.iter().cloned()),
        );
    }
    // Written, but not the score: see `RenderReport::failure`.
    if let Some(message) = report.failure() {
        return Err(message);
    }
    // A refused note is silent in the file. Play logs it and goes on, but a
    // bounce with a missing note is not the score either.
    if !report.voices_refused.is_empty() {
        return Err(report.voices_refused.join(" · "));
    }
    Ok(report.duration_secs)
}

pub struct ExportSheetView<'a> {
    pub sheet: &'a ExportSheet,
    pub theme: &'a Theme,
    /// Vim text modes own the fields and the list keys.
    pub vim: bool,
    /// The bounce the sheet stays open over, when one runs: the sheet
    /// turns from its settings to the render's progress.
    pub exporting: Option<&'a ExportGlance>,
    /// The chord that ends the bounce early, as the keybind table spells it.
    pub export_hint: &'a str,
}

impl ExportSheetView<'_> {
    pub fn geometry(available: Rect) -> Option<Rect> {
        let height = 9;
        if available.height < height + 2 || available.width < 44 {
            return None;
        }
        Some(Rect::new(
            available.x + 1,
            available.bottom().saturating_sub(height),
            available.width.saturating_sub(2),
            height,
        ))
    }

    /// Where everything goes, for drawing and for the pointer alike.
    pub fn layout(sheet: &ExportSheet, available: Rect) -> Option<SheetLayout> {
        let panel = Self::geometry(available)?;
        let x = panel.x + 2;
        let right = panel.right().saturating_sub(2);
        let texts = sheet.texts();
        let span = |x: u16, y: u16, text: &str| {
            let width = (UnicodeWidthStr::width(text) as u16).min(right.saturating_sub(x));
            Rect::new(x, y, width, 1)
        };
        let silence = sheet.silence();
        let y = panel.y + 1;
        let cycles = span(x + 9, y, &radio(!silence, &texts.cycles));
        let until_silence = span(cycles.right() + 3, y, &radio(silence, &texts.silence));
        let y = panel.y + 2;
        let (first, second) = if silence {
            (
                span(x + 9, y, &format!("{} dB", texts.first)),
                span(x + 29, y, &format!("{} s", texts.second)),
            )
        } else {
            (span(x + 9, y, &texts.first), Rect::default())
        };
        let y = panel.y + 3;
        let wav = span(
            x + 9,
            y,
            &radio(sheet.settings.format == ExportFormat::Wav, "wav"),
        );
        let mp3 = if MP3_EXPORT {
            span(
                wav.right() + 3,
                y,
                &radio(sheet.settings.format == ExportFormat::Mp3, "mp3"),
            )
        } else {
            Rect::default()
        };
        let midi_x = if mp3.width > 0 {
            mp3.right() + 3
        } else {
            wav.right() + 3
        };
        let midi = span(
            midi_x,
            y,
            &radio(sheet.settings.format == ExportFormat::Midi, "midi"),
        );
        let y = panel.y + 4;
        let limiter_off = span(x + 9, y, &radio(!sheet.settings.limiter_enabled, "off"));
        let limiter_on = span(
            limiter_off.right() + 3,
            y,
            &radio(sheet.settings.limiter_enabled, "on"),
        );
        let y = panel.y + 5;
        let stems_off = span(x + 9, y, &radio(!sheet.settings.stems, "off"));
        let stems_on = span(stems_off.right() + 3, y, &radio(sheet.settings.stems, "on"));
        let target = Rect::new(x + 9, panel.y + 6, right.saturating_sub(x + 9), 1);
        Some(SheetLayout {
            panel,
            cycles,
            until_silence,
            first,
            second,
            wav,
            mp3,
            midi,
            limiter_off,
            limiter_on,
            stems_off,
            stems_on,
            target,
        })
    }

    /// What is under a cell, if anything the sheet answers to.
    pub fn hit(sheet: &ExportSheet, available: Rect, x: u16, y: u16) -> Option<Hit> {
        let layout = Self::layout(sheet, available)?;
        let on = |rect: Rect| rect.width > 0 && y == rect.y && x >= rect.x && x < rect.right();
        if on(layout.cycles) {
            Some(Hit::Length { silence: false })
        } else if on(layout.until_silence) {
            Some(Hit::Length { silence: true })
        } else if on(layout.first) {
            Some(Hit::Number(Field::First))
        } else if on(layout.second) {
            Some(Hit::Number(Field::Second))
        } else if on(layout.wav) {
            Some(Hit::Format(ExportFormat::Wav))
        } else if on(layout.mp3) {
            Some(Hit::Format(ExportFormat::Mp3))
        } else if on(layout.midi) {
            Some(Hit::Format(ExportFormat::Midi))
        } else if on(layout.limiter_off) {
            Some(Hit::Limiter { enabled: false })
        } else if on(layout.limiter_on) {
            Some(Hit::Limiter { enabled: true })
        } else if on(layout.stems_off) {
            Some(Hit::Stems { on: false })
        } else if on(layout.stems_on) {
            Some(Hit::Stems { on: true })
        } else if y == layout.target.y && x >= layout.panel.x && x < layout.panel.right() {
            // The whole row: a short path is still the line to type on.
            Some(Hit::Target)
        } else {
            None
        }
    }
}

impl Widget for ExportSheetView<'_> {
    fn render(self, area: Rect, buffer: &mut Buffer) {
        let Some(layout) = Self::layout(self.sheet, area) else {
            return;
        };
        let panel = layout.panel;
        let theme = self.theme;
        let sheet = self.sheet;
        super::view::draw_sheet(buffer, panel, theme);
        super::view::draw_sheet_title(
            buffer,
            panel,
            &format!("export - {}", sheet.scene_name),
            theme,
        );
        let x = panel.x + 2;
        let width = usize::from(panel.width.saturating_sub(4));
        if let Some(glance) = self.exporting {
            // The render face, as a DAW's render window shows a render: how
            // far it is, and whether there is still anything to hear.
            let seconds = glance.seconds.max(0.0) as u64;
            let how_far = match glance.percent {
                _ if glance.preparing => "preparing".to_owned(),
                Some(percent) => format!("{percent}%"),
                None => format!("{}:{:02}", seconds / 60, seconds % 60),
            };
            buffer.set_stringn(
                x,
                panel.y + 1,
                format!("rendering {} · {}", glance.scene_name, how_far),
                width,
                Style::default().fg(theme.foreground),
            );
            // A bar asks for a ceiling nobody chose with an open end, so
            // there the moving scope alone carries the picture.
            if let Some(percent) = glance.percent {
                let filled = ((width as f64) * f64::from(percent) / 100.0).round() as usize;
                let filled = filled.min(width);
                let bar = format!("{}{}", "█".repeat(filled), "░".repeat(width - filled),);
                buffer.set_stringn(
                    x,
                    panel.y + 2,
                    bar,
                    width,
                    Style::default().fg(theme.accent),
                );
            }
            buffer.set_stringn(
                x,
                panel.y + 3,
                scope_line(&glance.peaks),
                width,
                Style::default().fg(theme.accent),
            );
            // Before the first frame no file exists to keep.
            let ends = if glance.preparing {
                "ends it with no file"
            } else {
                "ends it early and keeps the file"
            };
            let hint = format!("{} {ends} · Esc runs on in the header", self.export_hint);
            buffer.set_stringn(
                x,
                panel.bottom().saturating_sub(2),
                &hint,
                width,
                Style::default().fg(theme.muted),
            );
            return;
        }
        let label = |buffer: &mut Buffer, y: u16, text: &str| {
            buffer.set_stringn(x, y, text, width, Style::default().fg(theme.muted));
        };
        let paint_radio = |buffer: &mut Buffer, rect: Rect, text: &str, on: bool, active: bool| {
            let mut style = Style::default().fg(if on { theme.foreground } else { theme.muted });
            if active {
                style = style.add_modifier(Modifier::BOLD);
            }
            buffer.set_stringn(
                rect.x,
                rect.y,
                radio(on, text),
                usize::from(rect.width),
                style,
            );
        };
        let value_style = |active: bool| {
            let style = Style::default().fg(theme.foreground);
            if active {
                style.add_modifier(Modifier::BOLD)
            } else {
                style
            }
        };
        let texts = sheet.texts();
        let silence = sheet.silence();
        // length
        label(buffer, panel.y + 1, "length ");
        let active = sheet.field == Field::Length;
        paint_radio(buffer, layout.cycles, &texts.cycles, !silence, active);
        paint_radio(
            buffer,
            layout.until_silence,
            &texts.silence,
            silence,
            active && sheet.settings.format.is_audio(),
        );
        // number line(s)
        if silence {
            label(buffer, panel.y + 2, "floor  ");
            buffer.set_stringn(
                layout.first.x,
                layout.first.y,
                format!("{} dB", texts.first),
                usize::from(layout.first.width),
                value_style(sheet.field == Field::First),
            );
            buffer.set_stringn(
                x + 24,
                panel.y + 2,
                "hold ",
                5,
                Style::default().fg(theme.muted),
            );
            buffer.set_stringn(
                layout.second.x,
                layout.second.y,
                format!("{} s", texts.second),
                usize::from(layout.second.width),
                value_style(sheet.field == Field::Second),
            );
        } else {
            label(buffer, panel.y + 2, "cycles ");
            buffer.set_stringn(
                layout.first.x,
                layout.first.y,
                &texts.first,
                usize::from(layout.first.width),
                value_style(sheet.field == Field::First),
            );
        }
        // format
        label(buffer, panel.y + 3, "format ");
        let active = sheet.field == Field::Format;
        paint_radio(
            buffer,
            layout.wav,
            "wav",
            sheet.settings.format == ExportFormat::Wav,
            active,
        );
        if MP3_EXPORT {
            paint_radio(
                buffer,
                layout.mp3,
                "mp3",
                sheet.settings.format == ExportFormat::Mp3,
                active,
            );
        }
        paint_radio(
            buffer,
            layout.midi,
            "midi",
            sheet.settings.format == ExportFormat::Midi,
            active,
        );
        // master limiter, with the ceiling and character inherited from the mixer
        label(buffer, panel.y + 4, "limiter");
        let active = sheet.field == Field::Limiter && sheet.settings.format.is_audio();
        paint_radio(
            buffer,
            layout.limiter_off,
            "off",
            !sheet.settings.limiter_enabled,
            active,
        );
        paint_radio(
            buffer,
            layout.limiter_on,
            "on",
            sheet.settings.limiter_enabled,
            active,
        );
        let details_x = layout.limiter_on.right() + 3;
        let limiter = sheet.settings.limiter;
        buffer.set_stringn(
            details_x,
            panel.y + 4,
            format!(
                "{} dB · {}{}",
                trim_number(f64::from(limiter.settings.threshold_db)),
                limiter.settings.character.key(),
                if limiter.makeup { " · makeup" } else { "" }
            ),
            usize::from(panel.right().saturating_sub(2).saturating_sub(details_x)),
            Style::default().fg(theme.muted),
        );
        // stems: one wav a sounding orbit, beside the bounce
        label(buffer, panel.y + 5, "stems  ");
        let active = sheet.field == Field::Stems;
        paint_radio(
            buffer,
            layout.stems_off,
            "off",
            !sheet.settings.stems,
            active,
        );
        paint_radio(buffer, layout.stems_on, "on", sheet.settings.stems, active);
        // The active field carries the same marker as the other sheets.
        let active_y = match sheet.field {
            Field::Length => panel.y + 1,
            Field::First | Field::Second => panel.y + 2,
            Field::Format => panel.y + 3,
            Field::Limiter => panel.y + 4,
            Field::Stems => panel.y + 5,
            Field::Target => panel.y + 6,
        };
        buffer.set_string(
            panel.x + 1,
            active_y,
            super::terminal::symbol("▸"),
            Style::default().fg(theme.accent),
        );
        // target: a text field, with the caret up while it is the one typed into
        label(buffer, panel.y + 6, "to     ");
        let editing = sheet.field == Field::Target;
        let typing = editing && (!self.vim || sheet.vim_insert());
        let mut path = sheet.target.display().to_string();
        if typing {
            path.push_str(super::terminal::symbol("▏"));
        }
        buffer.set_stringn(
            layout.target.x,
            layout.target.y,
            super::view::ellipsize_front(&path, layout.target.width),
            usize::from(layout.target.width),
            value_style(editing),
        );
        let hint: &[&str] = if self.vim {
            if sheet.vim_insert() {
                &["VIM INSERT", "Esc returns to Command", "Enter renders"]
            } else if sheet.space_changes_a_choice() {
                &[
                    "VIM NORMAL",
                    "j/k moves",
                    "h/l changes",
                    "Space toggles",
                    "i types",
                    "Enter renders",
                    "Esc closes",
                ]
            } else {
                &[
                    "VIM NORMAL",
                    "j/k moves",
                    "h/l changes",
                    "i types",
                    "Enter renders",
                    "Esc closes",
                ]
            }
        } else {
            &[
                "Tab or click moves",
                "←/→ or typing changes",
                "Enter renders",
                "Esc closes",
            ]
        };
        super::view::draw_hint_line(
            buffer,
            Rect::new(x, panel.y, panel.width.saturating_sub(4), panel.height),
            panel.bottom().saturating_sub(2),
            hint,
            theme,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::KeyCode;

    /// Two setups with nothing in them, for a bounce with no setup to run.
    fn no_prebakes() -> [String; 2] {
        [String::new(), String::new()]
    }

    /// A Strudel score as written, with no setup.
    fn plain_score(source: &str) -> ExportScore {
        ExportScore {
            source: source.into(),
            language: Default::default(),
            origin: Default::default(),
            prebakes: no_prebakes(),
            csound: rustel_runtime::CsoundSnapshot::default(),
            samples: ExportSamples::default(),
        }
    }

    #[test]
    fn overlapping_exports_keep_both_bounces_and_a_typed_name_is_kept() {
        let directory = tempfile::tempdir().unwrap();
        let mut sheet = ExportSheet::open(
            "drums".into(),
            ExportSettings {
                length: Length::Cycles(0.125),
                ..ExportSettings::default()
            },
            directory.path(),
            0,
        );
        for stems in [false, true] {
            sheet.settings.stems = stems;
            let first = sheet.reserve_target().unwrap();
            let second = sheet.reserve_target().unwrap();
            let bounce = |target, score| {
                ExportJob::start(
                    "drums".into(),
                    plain_score(score),
                    sheet.settings,
                    SessionConfig::default(),
                    target,
                )
                .unwrap()
            };
            let second = bounce(second, "note('g4').s('sine')");
            let first = bounce(first, "note('c3').s('sine')");
            assert_eq!(first.target, sheet.target);
            assert_eq!(
                second.target,
                rustel_runtime::session_log::numbered_path(&sheet.target, 2)
            );
            let audio = |job: &ExportJob| {
                await_outcome(job, Duration::from_secs(120)).unwrap();
                let output = if stems {
                    job.output().join("main.wav")
                } else {
                    job.output()
                };
                rustel_runtime::test_support::read_pcm16_stereo_wav(&output).unwrap()
            };
            assert!(
                audio(&first) != audio(&second),
                "the exports contain different notes"
            );
        }

        sheet.field = Field::Target;
        sheet.backspace();
        sheet.type_char('v');
        std::fs::write(&sheet.target, "typed bounce").unwrap();
        assert_eq!(sheet.reserve_target().unwrap().path, sheet.target);
    }

    #[test]
    fn the_sheet_moves_between_fields_and_takes_digits_and_arrows() {
        let mut sheet = ExportSheet::open(
            "drums".into(),
            ExportSettings::default(),
            Path::new("/sets/exports"),
            0,
        );
        let stamp = rustel_runtime::session_log::dashed_timestamp(0);
        assert_eq!(
            sheet.target,
            Path::new(&format!("/sets/exports/drums-{stamp}.wav"))
        );
        assert_eq!(sheet.field, Field::Length);
        sheet.key(KeyCode::Tab, false);
        assert_eq!(sheet.field, Field::First);
        sheet.key(KeyCode::Char('3'), false);
        sheet.key(KeyCode::Char('2'), false);
        sheet.key(KeyCode::Tab, false);
        assert_eq!(sheet.settings.length, Length::Cycles(32.0));
        assert_eq!(sheet.field, Field::Format, "no hold line for cycles");
        sheet.key(KeyCode::Right, false);
        let format = if MP3_EXPORT {
            ExportFormat::Mp3
        } else {
            ExportFormat::Midi
        };
        assert_eq!(sheet.settings.format, format);
        assert_eq!(
            sheet.target,
            PathBuf::from(format!(
                "/sets/exports/drums-{stamp}.{}",
                format.extension()
            ))
        );
        sheet.key(KeyCode::Left, false);
        assert_eq!(sheet.settings.format, ExportFormat::Wav);
        sheet.key(KeyCode::Tab, false);
        assert_eq!(sheet.field, Field::Limiter);
        sheet.key(KeyCode::Tab, false);
        assert_eq!(sheet.field, Field::Stems);
        sheet.key(KeyCode::Tab, false);
        assert_eq!(sheet.field, Field::Target, "the to line is a field too");
        sheet.key(KeyCode::Tab, false);
        assert_eq!(sheet.field, Field::Length);
        sheet.key(KeyCode::Right, false);
        assert_eq!(
            sheet.settings.length,
            Length::UntilSilence {
                floor_db: -60.0,
                hold_secs: 2.0
            }
        );
        sheet.key(KeyCode::Tab, false);
        sheet.key(KeyCode::Left, false);
        sheet.key(KeyCode::Tab, false);
        assert_eq!(sheet.field, Field::Second);
        sheet.key(KeyCode::Right, false);
        assert_eq!(
            sheet.settings(),
            ExportSettings {
                length: Length::UntilSilence {
                    floor_db: -66.0,
                    hold_secs: 2.5
                },
                format: ExportFormat::Wav,
                ..ExportSettings::default()
            }
        );
        assert_eq!(sheet.key(KeyCode::Enter, false), SheetAction::Render);
        assert_eq!(sheet.key(KeyCode::Esc, false), SheetAction::Close);
        assert_eq!(
            sheet.settings.describe_length(),
            "until silence (-66 dB for 2.5 s)"
        );
    }

    #[test]
    fn oversized_silence_hold_stays_within_the_render_ceiling() {
        let mut sheet = ExportSheet::open(
            "drums".into(),
            ExportSettings::default(),
            Path::new("/sets/exports"),
            0,
        );
        sheet.key(KeyCode::Right, false);
        sheet.key(KeyCode::Tab, false);
        sheet.key(KeyCode::Tab, false);
        assert_eq!(sheet.field, Field::Second);
        for digit in "10000000000000000000000000000000000000000".chars() {
            sheet.key(KeyCode::Char(digit), false);
        }
        sheet.key(KeyCode::Enter, false);
        assert_eq!(
            sheet.settings.length,
            Length::UntilSilence {
                floor_db: -60.0,
                hold_secs: UNTIL_SILENCE_CEILING_SECS,
            }
        );
        assert_eq!(
            silence_hold_duration(f64::MAX).unwrap(),
            Duration::from_secs(600)
        );
    }

    #[test]
    fn invalid_silence_hold_is_rejected_before_starting_a_worker() {
        for hold_secs in [f64::NAN, f64::INFINITY, -1.0] {
            let settings = ExportSettings {
                length: Length::UntilSilence {
                    floor_db: -60.0,
                    hold_secs,
                },
                ..ExportSettings::default()
            };
            let error = ExportJob::start(
                "drums".into(),
                plain_score("s('sine')"),
                settings,
                SessionConfig::default(),
                PathBuf::from("/tmp/unused-export.wav"),
            )
            .err()
            .expect("invalid hold rejected before worker launch");
            assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
        }
    }

    #[test]
    fn an_export_worker_that_exits_without_a_result_reports_failure() {
        let (sender, receiver) = channel();
        drop(sender);
        let job = ExportJob {
            scene_name: "drums".into(),
            target: PathBuf::new(),
            started: Instant::now(),
            format: ExportFormat::Wav,
            open_ended: false,
            stems: false,
            receiver,
            progress: Arc::new(Progress {
                frames_written: AtomicUsize::new(0),
                frames_total: AtomicUsize::new(0),
                sample_rate: AtomicUsize::new(48_000),
                peaks: Mutex::new(std::collections::VecDeque::new()),
                plugin_lines: Mutex::new(Vec::new()),
            }),
            finish: Arc::new(AtomicBool::new(false)),
            finished_early: false,
        };
        assert_eq!(
            job.poll(),
            Some(Err("export worker stopped unexpectedly".into()))
        );
    }

    #[test]
    fn held_arrows_set_binary_choices_without_repeat_flicker() {
        let mut sheet = ExportSheet::open(
            "drums".into(),
            ExportSettings::default(),
            Path::new("/sets/exports"),
            0,
        );

        sheet.key(KeyCode::Right, false);
        let silence = sheet.settings.length;
        sheet.key(KeyCode::Right, false);
        assert_eq!(
            sheet.settings.length, silence,
            "repeat keeps the right choice"
        );
        sheet.key(KeyCode::Left, false);
        let cycles = sheet.settings.length;
        sheet.key(KeyCode::Left, false);
        assert_eq!(
            sheet.settings.length, cycles,
            "repeat keeps the left choice"
        );

        sheet.field = Field::Format;
        sheet.key(KeyCode::Right, false);
        sheet.key(KeyCode::Right, false);
        assert_eq!(
            sheet.settings.format,
            ExportFormat::Midi,
            "right consistently selects MIDI"
        );
        sheet.key(KeyCode::Left, false);
        sheet.key(KeyCode::Left, false);
        assert_eq!(
            sheet.settings.format,
            ExportFormat::Wav,
            "left consistently selects wav"
        );

        sheet.key(KeyCode::Char(' '), false);
        assert_eq!(
            sheet.settings.format,
            if MP3_EXPORT {
                ExportFormat::Mp3
            } else {
                ExportFormat::Midi
            },
            "Space moves to the next format"
        );

        sheet.settings.format = ExportFormat::Wav;
        sheet.field = Field::Limiter;
        sheet.key(KeyCode::Right, false);
        sheet.key(KeyCode::Right, false);
        assert!(sheet.settings.limiter_enabled);
        sheet.key(KeyCode::Left, false);
        sheet.key(KeyCode::Left, false);
        assert!(!sheet.settings.limiter_enabled);
        sheet.key(KeyCode::Char(' '), false);
        assert!(sheet.settings.limiter_enabled);
    }

    /// The sheet over a running bounce is the render window: how far, a
    /// bar under a chosen ceiling, a moving scope, and the way out.
    #[test]
    fn the_sheet_draws_the_render_over_its_bounce() {
        let theme = Theme::default();
        let sheet = ExportSheet::open(
            "drums".into(),
            ExportSettings::default(),
            Path::new("exports"),
            0,
        );
        let area = Rect::new(0, 0, 100, 20);
        let render = |glance: Option<&ExportGlance>| {
            let mut buffer = Buffer::empty(area);
            ExportSheetView {
                sheet: &sheet,
                theme: &theme,
                vim: false,
                exporting: glance,
                export_hint: "Ctrl+Shift+E",
            }
            .render(area, &mut buffer);
            (0..area.height)
                .map(|y| {
                    (0..area.width)
                        .map(|x| buffer.cell((x, y)).unwrap().symbol().to_string())
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
                .join("\n")
        };
        let mut peaks = [0.0f32; SCOPE_COLUMNS];
        peaks.fill(0.25);
        let bounded = ExportGlance {
            scene_name: "drums".into(),
            seconds: 6.0,
            percent: Some(42),
            peaks,
            preparing: false,
        };
        let text = render(Some(&bounded));
        assert!(text.contains("rendering drums · 42%"), "{text}");
        assert!(text.contains('█'), "{text}");
        assert!(text.contains('░'), "{text}");
        assert!(text.contains("▅▅▅▅"), "{text}");
        assert!(
            text.contains("Ctrl+Shift+E ends it early and keeps the file"),
            "{text}"
        );
        assert!(text.contains("Esc runs on in the header"), "{text}");
        assert!(!text.contains("Enter renders"), "{text}");

        // An open end has no ceiling anyone chose, so no bar and no
        // percent: the clock and the moving scope carry the picture.
        let open = ExportGlance {
            scene_name: "drums".into(),
            seconds: 67.0,
            percent: None,
            peaks,
            preparing: false,
        };
        let text = render(Some(&open));
        assert!(text.contains("rendering drums · 1:07"), "{text}");
        assert!(!text.contains('%'), "{text}");
        assert!(!text.contains('░'), "{text}");

        // Before the first frame the render prepares, and an end leaves no
        // file to keep.
        let preparing = ExportGlance {
            seconds: 0.0,
            preparing: true,
            ..open
        };
        let text = render(Some(&preparing));
        assert!(text.contains("rendering drums · preparing"), "{text}");
        assert!(
            text.contains("Ctrl+Shift+E ends it with no file · Esc runs on in the header"),
            "{text}"
        );
        assert!(!text.contains("0:00"), "{text}");
    }

    #[test]
    fn a_click_chooses_what_it_lands_on() {
        let area = Rect::new(0, 0, 100, 20);
        let mut sheet = ExportSheet::open(
            "drums".into(),
            ExportSettings::default(),
            Path::new("exports"),
            0,
        );
        let layout = ExportSheetView::layout(&sheet, area).expect("room");
        assert!(layout.until_silence.x > layout.cycles.right(), "{layout:?}");
        assert_eq!(layout.second, Rect::default(), "no hold on a cycles export");

        let hit =
            ExportSheetView::hit(&sheet, area, layout.until_silence.x, layout.until_silence.y);
        assert_eq!(hit, Some(Hit::Length { silence: true }));
        sheet.click(hit.expect("hit"));
        assert!(sheet.silence());
        assert_eq!(sheet.field, Field::Length);
        // Choosing what is already chosen changes nothing.
        sheet.click(Hit::Length { silence: true });
        assert!(sheet.silence());

        let layout = ExportSheetView::layout(&sheet, area).expect("room");
        assert!(layout.second.width > 0, "the hold appeared: {layout:?}");
        let hit = ExportSheetView::hit(&sheet, area, layout.second.x, layout.second.y);
        assert_eq!(hit, Some(Hit::Number(Field::Second)));
        if MP3_EXPORT {
            let hit = ExportSheetView::hit(&sheet, area, layout.mp3.x + 1, layout.mp3.y);
            assert_eq!(hit, Some(Hit::Format(ExportFormat::Mp3)));
            sheet.click(Hit::Format(ExportFormat::Mp3));
            assert_eq!(sheet.settings.format, ExportFormat::Mp3);
            assert!(sheet.target.to_string_lossy().ends_with(".mp3"));
        } else {
            assert_eq!(
                layout.mp3,
                Rect::default(),
                "no mp3 radio without the encoder"
            );
        }
        let hit = ExportSheetView::hit(&sheet, area, layout.stems_on.x + 1, layout.stems_on.y);
        assert_eq!(hit, Some(Hit::Stems { on: true }));
        sheet.click(hit.expect("hit"));
        assert!(sheet.settings.stems);
        assert_eq!(
            sheet.settings.format,
            ExportFormat::Wav,
            "stems need the wav format"
        );
        assert!(
            sheet.target.to_string_lossy().ends_with(".wav"),
            "{}",
            sheet.target.display()
        );
        let hit = ExportSheetView::hit(&sheet, area, layout.midi.x + 1, layout.midi.y);
        assert_eq!(hit, Some(Hit::Format(ExportFormat::Midi)));
        sheet.click(Hit::Format(ExportFormat::Midi));
        assert_eq!(sheet.settings.format, ExportFormat::Midi);
        assert!(sheet.target.to_string_lossy().ends_with(".mid"));
        assert!(!sheet.silence(), "a MIDI export keeps a cycle length");
        assert_eq!(
            ExportSheetView::hit(&sheet, area, layout.panel.x + 3, layout.target.y),
            Some(Hit::Target),
            "the whole to row is the path"
        );
        assert_eq!(
            ExportSheetView::hit(&sheet, area, layout.panel.x + 3, layout.panel.y),
            None,
            "the border is nothing"
        );
    }

    #[test]
    fn stems_need_the_wav_format_so_the_choices_move_together() {
        let mut sheet = ExportSheet::open(
            "drums".into(),
            ExportSettings::default(),
            Path::new("exports"),
            0,
        );
        sheet.field = Field::Stems;
        sheet.key(KeyCode::Char(' '), false);
        assert!(sheet.settings.stems, "Space toggles the stems choice");
        if MP3_EXPORT {
            sheet.field = Field::Format;
            sheet.key(KeyCode::Right, false);
            assert_eq!(sheet.settings.format, ExportFormat::Mp3);
            assert!(!sheet.settings.stems, "mp3 turns stems off");
            assert!(sheet.target.to_string_lossy().ends_with(".mp3"));
            sheet.field = Field::Stems;
            sheet.key(KeyCode::Right, false);
            assert!(sheet.settings.stems);
            assert_eq!(
                sheet.settings.format,
                ExportFormat::Wav,
                "stems take the format back to wav"
            );
            assert!(sheet.target.to_string_lossy().ends_with(".wav"));
        }
    }

    #[test]
    fn the_to_line_is_typed_into_and_keeps_its_own_extension() {
        let mut sheet = ExportSheet::open(
            "drums".into(),
            ExportSettings::default(),
            Path::new("exports"),
            0,
        );
        for _ in 0..5 {
            sheet.key(KeyCode::Tab, false);
        }
        assert_eq!(sheet.field, Field::Target);
        while !sheet.target.as_os_str().is_empty() {
            sheet.key(KeyCode::Backspace, false);
        }
        for character in "/tmp/bounces/take one".chars() {
            sheet.key(KeyCode::Char(character), false);
        }
        assert_eq!(sheet.target, PathBuf::from("/tmp/bounces/take one"));
        // Enter's settings() adds the format where the reader typed none…
        sheet.settings();
        assert_eq!(sheet.target, PathBuf::from("/tmp/bounces/take one.wav"));
        // …and a flip of the format follows it, but never rewrites a
        // deliberate extension.
        while sheet.field != Field::Format {
            sheet.key(KeyCode::Tab, true);
        }
        sheet.key(KeyCode::Right, false);
        let extension = if MP3_EXPORT { "mp3" } else { "mid" };
        assert_eq!(
            sheet.target,
            PathBuf::from(format!("/tmp/bounces/take one.{extension}"))
        );
        sheet.target = PathBuf::from("/tmp/bounces/take.final");
        sheet.key(KeyCode::Left, false);
        assert_eq!(sheet.target, PathBuf::from("/tmp/bounces/take.final"));
        // Tab wraps back to the top through the limiter, stems and to lines.
        while sheet.field != Field::Length {
            sheet.key(KeyCode::Tab, false);
        }
    }

    #[test]
    fn the_export_job_limits_wav_and_mp3_and_can_bypass_or_make_up_gain() {
        let dir = tempfile::tempdir().expect("export dir");
        let bounce = |settings: ExportSettings, filename: &str| {
            let target = dir.path().join(filename);
            let job = ExportJob::start(
                "loud".into(),
                plain_score("s('sine').gain(8)"),
                settings,
                SessionConfig::default(),
                target.clone(),
            )
            .expect("job");
            let deadline = Instant::now() + std::time::Duration::from_secs(120);
            loop {
                if let Some(result) = job.poll() {
                    assert_eq!(result.expect("render"), 0.5);
                    break;
                }
                assert!(Instant::now() < deadline, "export timed out");
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            target
        };
        let mut settings = ExportSettings {
            length: Length::Cycles(0.25),
            limiter_enabled: true,
            limiter: rustel_audio::RenderLimiter {
                settings: rustel_audio::LimiterSettings {
                    threshold_db: -12.0,
                    character: rustel_audio::LimiterCharacter::Warm,
                },
                makeup: false,
            },
            ..ExportSettings::default()
        };
        let limited = bounce(settings, "limited.wav");
        let pcm = rustel_runtime::test_support::read_pcm16_stereo_wav(&limited).expect("WAV");
        let peak = |pcm: &[f32]| pcm.iter().fold(0.0f32, |peak, s| peak.max(s.abs()));
        assert!(
            (0.24..0.252).contains(&peak(&pcm)),
            "ceiling: {}",
            peak(&pcm)
        );

        if MP3_EXPORT {
            settings.format = ExportFormat::Mp3;
            let mp3 = bounce(settings, "limited.mp3");
            let expected = dir.path().join("expected.mp3");
            rustel_runtime::test_support::encode_mp3(&expected, 48_000, &pcm)
                .expect("encode limited WAV");
            assert_eq!(
                std::fs::read(mp3).unwrap(),
                std::fs::read(expected).unwrap(),
                "MP3 must encode the limited audio"
            );
            settings.format = ExportFormat::Wav;
        }
        settings.limiter.makeup = true;
        let makeup = bounce(settings, "makeup.wav");
        let makeup = rustel_runtime::test_support::read_pcm16_stereo_wav(&makeup).unwrap();
        assert!((0.99..=1.0).contains(&peak(&makeup)));

        settings.limiter_enabled = false;
        let bypassed = bounce(settings, "bypassed.wav");
        let bypassed = rustel_runtime::test_support::read_pcm16_stereo_wav(&bypassed).unwrap();
        assert!(peak(&bypassed) > 0.9);
        assert_ne!(
            makeup, bypassed,
            "limiting with makeup still shapes the signal"
        );
    }

    /// The job's outcome, polled until it arrives or `within` runs out.
    #[expect(
        clippy::panic_in_result_fn,
        reason = "the deadline is the test failure"
    )]
    fn await_outcome(job: &ExportJob, within: std::time::Duration) -> Result<f64, String> {
        let deadline = Instant::now() + within;
        loop {
            if let Some(outcome) = job.poll() {
                return outcome;
            }
            assert!(Instant::now() < deadline, "export never finished");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    /// What play runs, the bounce runs: a name a setup defined is there
    /// for the export, and a setup the engine refuses stops the bounce
    /// naming itself, not the score line that misses the name.
    #[test]
    fn the_bounce_runs_the_prebakes_before_the_score() {
        let dir =
            std::env::temp_dir().join(format!("rustel-export-prebake-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let bounce = |prebakes: [String; 2], filename: &str| {
            let target = dir.join(filename);
            let job = ExportJob::start(
                "song".into(),
                ExportScore {
                    source: "$: s('sine').gain(half())".into(),
                    language: Default::default(),
                    origin: Default::default(),
                    prebakes,
                    csound: rustel_runtime::CsoundSnapshot::default(),
                    samples: ExportSamples::default(),
                },
                ExportSettings {
                    length: Length::Cycles(0.5),
                    format: ExportFormat::Wav,
                    ..ExportSettings::default()
                },
                SessionConfig::default(),
                target.clone(),
            )
            .expect("job");
            (await_outcome(&job, Duration::from_secs(120)), target)
        };
        let (result, target) = bounce(
            [String::from("globalThis.half = () => 0.5"), String::new()],
            "with-setup.wav",
        );
        result.expect("the setup's name reaches the score");
        let pcm = rustel_runtime::test_support::read_pcm16_stereo_wav(&target).expect("WAV");
        assert!(
            pcm.iter().any(|sample| sample.abs() > 0.1),
            "the bounce has sound"
        );
        let (error, _) = bounce(
            [String::new(), String::from("throw new Error('no setup')")],
            "refused.wav",
        );
        let error = error.expect_err("a refused setup stops the bounce");
        assert!(
            error.starts_with("prebake (local): "),
            "the refusal names the setup, not the score: {error}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_bounce_keeps_the_live_csound_orchestra() {
        let dir = tempfile::tempdir().expect("export dir");
        let orchestra = dir.path().join("helper.orc");
        std::fs::write(&orchestra, "instr ExportHelper\nendin").expect("orchestra file");
        let mut config = SessionConfig::default();
        config.score_import_access.permit_csound();
        config
            .score_import_access
            .permit_local_root(dir.path())
            .expect("orchestra grant");
        let mut session = Session::with_config(config.clone()).expect("session");
        let setup = "await loadOrc('local:helper.orc');\n\
                     loadCSound(`instr ExportVoice\n aout oscili 0.01, p4\n outs aout, aout\nendin`)";
        if let Err(error) = session.evaluate_prebake(setup) {
            if std::env::var_os("RUSTEL_CSOUND_LIBRARY").is_none()
                && error.to_string().contains("Csound 6 is not available")
            {
                return;
            }
            panic!("load the live orchestra: {error}");
        }
        let bounce = |score, filename, allowed| {
            let target = dir.path().join(filename);
            let job = ExportJob::start(
                "csound".into(),
                score,
                ExportSettings {
                    length: Length::Cycles(0.25),
                    format: ExportFormat::Wav,
                    ..ExportSettings::default()
                },
                session_config(
                    &config,
                    config.max_polyphony,
                    None,
                    &[],
                    &Default::default(),
                    allowed,
                ),
                target.clone(),
            )
            .expect("job");
            await_outcome(&job, Duration::from_secs(120)).expect("render the score");
            rustel_runtime::test_support::read_pcm16_stereo_wav(&target).expect("WAV")
        };
        let mut score = plain_score("note('a3').csound('ExportVoice')");
        score.prebakes[0] = setup.to_owned();
        assert!(
            bounce(score, "setup.wav", true)
                .iter()
                .any(|sample| sample.abs() > 0.001),
            "a setup orchestra exports before the first playback snapshot"
        );
        session
            .evaluate(
                "loadCSound(`instr ExportVoice\n aout oscili 0.2, p4\n outs aout, aout\nendin`);\n\
                 note('a3').csound('ExportVoice')",
            )
            .expect("accept the edited orchestra");
        std::fs::remove_file(orchestra).expect("remove the cached orchestra file");
        let mut score = plain_score("note('a3').csound('ExportVoice')");
        score.prebakes[0] = setup.to_owned();
        let snapshot = session.csound_snapshot();
        score.csound = snapshot.clone();
        drop(session);
        assert!(
            bounce(score, "accepted.wav", true)
                .iter()
                .any(|sample| sample.abs() > 0.05),
            "the accepted orchestra takes precedence over the earlier setup"
        );

        let mut score = plain_score("note('a3').csound('ExportAdded')");
        score.csound = snapshot.clone();
        score.prebakes[0] = format!(
            "{setup}\nloadCSound(`instr ExportAdded\n aout oscili 0.2, p4\n outs aout, aout\nendin`)"
        );
        assert!(
            bounce(score, "added.wav", true)
                .iter()
                .any(|sample| sample.abs() > 0.05),
            "new setup instruments survive beside the accepted orchestra"
        );

        let mut score = plain_score("note('a3').s('sine')");
        score.csound = snapshot;
        assert!(
            bounce(score, "sine.wav", false)
                .iter()
                .any(|sample| sample.abs() > 0.05),
            "unused orchestra history must not block other instruments"
        );
    }

    /// A tempo lane sets how long a bounce of cycles lasts: one cycle at
    /// 1 cps and one at 2 cps take 1.5 s, not the 4 s two cycles take at
    /// the session tempo.
    #[test]
    fn a_bounce_of_cycles_follows_a_tempo_lane() {
        let dir = std::env::temp_dir().join(format!("rustel-export-tempo-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let job = ExportJob::start(
            "lane".into(),
            plain_score("$: cps(\"<1 2>\").gain(0)\n$: note(\"c3 e3\").s(\"sine\")"),
            ExportSettings {
                length: Length::Cycles(2.0),
                format: ExportFormat::Wav,
                ..ExportSettings::default()
            },
            SessionConfig::default(),
            dir.join("lane.wav"),
        )
        .unwrap();
        let seconds = await_outcome(&job, std::time::Duration::from_secs(120)).expect("rendered");
        assert!((seconds - 1.5).abs() < 0.05, "{seconds}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_midi_job_writes_a_parseable_file() {
        let dir = tempfile::tempdir().expect("export dir");
        let target = dir.path().join("bounce.mid");
        let job = ExportJob::start(
            "melody".into(),
            plain_score("note(\"c4 e4\").s(\"gm_piano\")"),
            ExportSettings {
                length: Length::Cycles(2.0),
                format: ExportFormat::Midi,
                ..ExportSettings::default()
            },
            SessionConfig::default(),
            target.clone(),
        )
        .unwrap();
        let seconds = await_outcome(&job, std::time::Duration::from_secs(120)).expect("rendered");
        assert!(
            (seconds - 4.0).abs() < 0.05,
            "two cycles at 0.5 cps: {seconds}"
        );
        assert_eq!(
            job.glance().percent,
            None,
            "a MIDI file has no audio progress"
        );
        let bytes = std::fs::read(&target).unwrap();
        let imported =
            rustel_smf::import_smf(&bytes, &rustel_smf::ImportOptions::default()).unwrap();
        assert!(!imported.report.lanes.is_empty());
        assert!(imported.report.lanes[0].notes > 0);
    }

    /// A pattern that threw bounces silent where the score is not. The file
    /// is written, but the job reports the CLI's failure - the sheet shows
    /// "export of … failed: …" - rather than a finished export.
    #[test]
    fn a_job_whose_pattern_threw_fails_with_the_clis_words() {
        let dir = tempfile::tempdir().expect("export dir");
        let target = dir.path().join("threw.wav");
        let job = ExportJob::start(
            "threw".into(),
            plain_score(r#"note("c4 e4").fmap(x => { throw new Error("boom-in-query") })"#),
            ExportSettings {
                length: Length::Cycles(0.5),
                format: ExportFormat::Wav,
                ..ExportSettings::default()
            },
            SessionConfig::default(),
            target.clone(),
        )
        .expect("job");
        let error = await_outcome(&job, std::time::Duration::from_secs(120))
            .expect_err("a silent bounce is not a finished export");
        assert!(
            error
                .starts_with("the pattern threw while querying, so part of the bounce is silent: ")
                && error.contains("boom-in-query"),
            "{error}"
        );
        assert!(target.exists(), "the file is written either way");
    }

    /// A sound the export cannot find leaves a hole in the bounce. The file
    /// is written, but the job fails and names the sound.
    #[test]
    fn a_job_with_a_sound_it_cannot_find_fails_and_names_it() {
        let dir = tempfile::tempdir().expect("export dir");
        let target = dir.path().join("missing.wav");
        let job = ExportJob::start(
            "missing".into(),
            plain_score(r#"s("sine nosuchsound")"#),
            ExportSettings {
                length: Length::Cycles(1.0),
                format: ExportFormat::Wav,
                ..ExportSettings::default()
            },
            SessionConfig::default(),
            target.clone(),
        )
        .expect("job");
        let error = await_outcome(&job, std::time::Duration::from_secs(120))
            .expect_err("a bounce with a missing sound is not a finished export");
        assert!(error.starts_with("nosuchsound is not loaded"), "{error}");
        assert!(target.exists(), "the file is written either way");

        // A finish before the first frame ends the render with no file, so
        // no file names the missing sound.
        let ended = dir.path().join("ended.wav");
        let progress = Progress {
            frames_written: AtomicUsize::new(0),
            frames_total: AtomicUsize::new(0),
            sample_rate: AtomicUsize::new(48_000),
            peaks: Mutex::new(std::collections::VecDeque::new()),
            plugin_lines: Mutex::new(Vec::new()),
        };
        let error = render(
            &plain_score(r#"s("sine nosuchsound")"#),
            ExportSettings {
                length: Length::Cycles(0.5),
                format: ExportFormat::Wav,
                ..ExportSettings::default()
            },
            SessionConfig::default(),
            &ended,
            &progress,
            &Arc::new(AtomicBool::new(true)),
        )
        .expect_err("a render that ends before its first frame is not an export");
        assert_eq!(error, rustel_runtime::RENDER_ENDED_BEFORE_AUDIO);
        assert!(!ended.exists(), "the render wrote no file");
    }

    #[test]
    fn max_polyphony_export_jobs_honor_host_defaults_and_score_overrides() {
        fn bounce(voices: usize, inherited: Option<usize>, override_voices: bool) -> Vec<u8> {
            let target = std::env::temp_dir().join(format!(
                "rustel-export-polyphony-{}-{voices}-{inherited:?}-{override_voices}.wav",
                std::process::id()
            ));
            let setter = if override_voices {
                "setMaxPolyphony(4);"
            } else {
                ""
            };
            let job = ExportJob::start(
                "polyphony".into(),
                plain_score(&format!("{setter} stack(note('c3'), note('e3'), note('g3'), note('c4')).s('sine').gain(0.05).attack(0).decay(0).sustain(1)")),
                ExportSettings { length: Length::Cycles(0.025), format: ExportFormat::Wav, ..ExportSettings::default() },
                session_config(&SessionConfig::default(), voices, inherited, &[], &Default::default(), false),
                target.clone(),
            ).expect("start export job");
            let deadline = Instant::now() + std::time::Duration::from_secs(30);
            loop {
                if let Some(result) = job.poll() {
                    result.expect("export WAV");
                    break;
                }
                assert!(Instant::now() < deadline, "export did not finish");
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            let wav = std::fs::read(&target).expect("WAV");
            std::fs::remove_file(&target).expect("remove test WAV");
            wav
        }
        let limited = bounce(1, None, false);
        let unrestricted = bounce(4, None, false);
        assert_ne!(
            limited, unrestricted,
            "the job must use the passed host budget"
        );
        // The origins and the sources of the permissions page reach the
        // export.
        let origins = ["https://glossing.dev".to_owned()];
        let grants = crate::engine::SampleGrants {
            sources: vec!["cdn.kit.example".to_owned()],
            ..Default::default()
        };
        let config = session_config(
            &SessionConfig::default(),
            192,
            None,
            &origins,
            &grants,
            false,
        );
        assert_eq!(config.max_polyphony, 192);
        assert_eq!(config.score_import_access.origins(), origins);
        assert_eq!(
            config
                .score_sample_access
                .sources()
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>(),
            ["cdn.kit.example"]
        );
        let mut live = Session::new().expect("live session");
        live.evaluate("setMaxPolyphony(1); s('sine')")
            .expect("set persistent override");
        live.evaluate("s('sine')")
            .expect("source no longer contains the setter");
        let inherited = live.max_polyphony_override();
        assert_eq!(inherited, Some(1));
        assert_eq!(
            limited,
            bounce(192, inherited, false),
            "export inherits a prior accepted setting even after its setter is removed"
        );
        assert_eq!(
            unrestricted,
            bounce(192, inherited, true),
            "an explicit exported score overrides inherited module state"
        );
        assert_eq!(
            unrestricted,
            bounce(1, None, true),
            "an explicit score override wins"
        );
    }

    #[test]
    fn finishing_a_job_early_keeps_what_was_rendered() {
        let dir = std::env::temp_dir().join(format!("rustel-export-early-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let target = dir.join("bounce.wav");
        let requested_cycles = 300.0;
        let requested_seconds = requested_cycles / SessionConfig::default().cps;
        let mut job = ExportJob::start(
            "melody".into(),
            plain_score("note(\"c3 e3 g3\").s(\"sine\")"),
            ExportSettings {
                length: Length::Cycles(requested_cycles),
                format: ExportFormat::Wav,
                ..ExportSettings::default()
            },
            SessionConfig::default(),
            target.clone(),
        )
        .unwrap();
        let deadline = Instant::now() + std::time::Duration::from_secs(120);
        // Let it get going, then end it.
        while job.glance().seconds < 0.5 {
            assert!(Instant::now() < deadline, "never started rendering");
            assert!(job.poll().is_none(), "finished before it was asked to");
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        job.finish();
        let outcome = loop {
            if let Some(outcome) = job.poll() {
                break outcome;
            }
            assert!(Instant::now() < deadline, "export never finished");
            std::thread::sleep(std::time::Duration::from_millis(1));
        };
        let seconds = outcome.expect("rendered");
        assert!(job.finished_early());
        assert!((0.5..requested_seconds).contains(&seconds), "{seconds}");
        let bytes = std::fs::metadata(&target).unwrap().len();
        assert_eq!(bytes, 44 + (seconds * 48_000.0).round() as u64 * 4);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A plugin copy that does not start leaves its note with no plugin.
    /// The file is written, but the job fails and names the plugin, and
    /// the line of the export does not go to the live session. A copy with
    /// no number in its output for 1 s fails the job the same way, with
    /// stems too, and a short note through such a plugin gives a warning.
    #[cfg(feature = "vst")]
    #[test]
    fn a_job_whose_plugin_does_not_start_fails_and_names_it() {
        let (_plugins, folder) = crate::engine::load_mode_tests::fixture_plugins();
        let presets = folder
            .path()
            .join("presets")
            .join(rustel_vst3_fixture::NAME);
        // A preset of a different plugin: a copy with it does not start.
        let mut other = rustel_vst3_fixture::preset(0.5, 0.0);
        other[8] = b'0';
        std::fs::write(presets.join("Other.vstpreset"), other).expect("preset file");
        let host = rustel_runtime::vst::host();
        host.set_preset_folders(Vec::new());
        host.wait_idle();
        let _ = host.take_errors();
        let dir = tempfile::tempdir().expect("export dir");
        let target = dir.path().join("other.wav");
        let job = ExportJob::start(
            "other".into(),
            plain_score(r#"note("c3").s("sine").vst("rustel fixture", { preset: "Other" })"#),
            ExportSettings {
                length: Length::Cycles(0.5),
                format: ExportFormat::Wav,
                ..ExportSettings::default()
            },
            SessionConfig::default(),
            target.clone(),
        )
        .expect("job");
        let error = await_outcome(&job, std::time::Duration::from_secs(120))
            .expect_err("a bounce with a plugin that does not start is not a finished export");
        let named = format!("vst skipped: {} did not start: ", rustel_vst3_fixture::NAME);
        assert!(error.starts_with(&named), "{error}");
        assert!(target.exists(), "the file is written either way");
        assert_eq!(host.take_errors(), Vec::<String>::new());

        // A copy with no number in its output for 1 s of a note plays
        // silence to the end of the render. The job fails and names the
        // plugin, with stems too, and the files are written either way.
        let export = |name: &str, source: &str, stems: bool| {
            let target = dir.path().join(format!("{name}.wav"));
            let settings = ExportSettings {
                length: Length::Cycles(1.0),
                format: ExportFormat::Wav,
                stems,
                ..ExportSettings::default()
            };
            let score = plain_score(source);
            let job = ExportJob::start(
                name.into(),
                score,
                settings,
                SessionConfig::default(),
                target.clone(),
            )
            .expect("job");
            let outcome = await_outcome(&job, std::time::Duration::from_secs(120));
            (outcome, job.take_plugin_lines(), target)
        };
        let fault = r#"note("c3").s("sine").vst("rustel fixture", { fault: 1 })"#;
        let silent = format!(
            "vst {}: no number in the output for 1 s, so the stage plays silence to the end",
            rustel_vst3_fixture::NAME
        );
        let (outcome, _, target) = export("faulted", fault, false);
        assert_eq!(outcome, Err(silent.clone()));
        assert!(target.exists(), "the file is written either way");
        let (outcome, _, target) = export("faulted-stems", fault, true);
        assert_eq!(outcome, Err(silent));
        let folder = rustel_audio::stems_folder(&target);
        assert!(folder.join("main.wav").exists(), "the stems are written");
        // A note of 0.25 s gives no fault: the copy is silent where the note
        // is, and the job gives the line of the samples that were no number
        // as a warning.
        let short = r#"note("c3 ~ ~ ~ ~ ~ ~ ~").s("sine").vst("rustel fixture", { fault: 1 })"#;
        let (outcome, lines, target) = export("short", short, false);
        assert!(outcome.is_ok(), "{outcome:?}");
        let not_a_number = format!(
            "vst {}: a sample of the output was not a number and played as silence",
            rustel_vst3_fixture::NAME
        );
        assert!(lines.contains(&not_a_number), "{lines:?}");
        let pcm = rustel_runtime::test_support::read_pcm16_stereo_wav(&target).expect("WAV");
        assert!(pcm.iter().all(|sample| *sample == 0.0));
        assert_eq!(host.take_errors(), Vec::<String>::new());
    }
}
