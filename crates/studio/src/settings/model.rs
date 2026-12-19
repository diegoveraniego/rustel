//! View models, grid geometry, and row projections for the settings sheet.

use super::*;

/// Which of the two rows put the files in the line, and so which one
/// follows them down.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PrecacheKind {
    /// The switch: the sources the player imported in Settings, fetched
    /// onto disk whenever the studio opens.
    Imports,
    /// Enter on the library row: every sound the studio ships with,
    /// fetched once so nothing ever waits on the network again.
    Library,
}

/// The pre-cache as its row on the samples page follows it: the files it
/// put in the loader's line, how many are still there, and the one in hand.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrecacheProgress {
    /// Which row started it, and so which row shows it.
    pub kind: PrecacheKind,
    /// Files the pre-cache queued.
    pub total: usize,
    /// Files still in the line.
    pub left: usize,
    /// The file the loader is fetching or decoding, when it has one.
    pub loading: Option<String>,
}

impl PrecacheProgress {
    /// Every file is in - or failed, which the log says - and the loader
    /// has nothing in hand.
    pub fn done(&self) -> bool {
        self.left == 0 && self.loading.is_none()
    }

    /// The count alone: what is in, out of what was asked for.
    pub fn count(&self) -> String {
        if self.done() {
            format!("{} fetched", self.total)
        } else {
            format!("{}/{}", self.total.saturating_sub(self.left), self.total)
        }
    }

    /// The value column of the switch that started it: the switch, then
    /// the count.
    pub fn value(&self) -> String {
        format!("● on · {}", self.count())
    }

    /// The explanation column while the files come in: a bar, the file
    /// in hand, and how many are still to come. `None` once they are in,
    /// when the row's own explanation is the better one.
    pub fn explain(&self) -> Option<String> {
        if self.done() {
            return None;
        }
        const WIDTH: usize = 10;
        let done = self.total.saturating_sub(self.left);
        let filled = (done * WIDTH)
            .checked_div(self.total)
            .unwrap_or(0)
            .min(WIDTH);
        let percent = (done * 100).checked_div(self.total).unwrap_or(0);
        let bar: String = "█".repeat(filled) + &"░".repeat(WIDTH - filled);
        Some(match &self.loading {
            Some(file) => format!("{bar} {percent}% · syncing {file} · {} to go", self.left),
            None => format!("{bar} {percent}% · {} to go", self.left),
        })
    }
}

pub struct SettingsSheetView<'a> {
    pub sheet: SettingsSheet,
    pub settings: &'a UiSettings,
    pub features: &'a TerminalFeatures,
    pub tier: Tier,
    pub registry: &'a CapabilityRegistry,
    /// The Cargo features the binary was built with, for the About page.
    pub build_features: &'a [&'a str],
    pub device: Option<&'a StudioDeviceInfo>,
    pub pressure: Option<&'a EnginePressureSnapshot>,
    pub max_polyphony_override: Option<usize>,
    /// Live camera acquisition state. Persisted consent stays in
    /// `UiSettings`; this snapshot reports what the asynchronous worker did.
    #[cfg(feature = "hydra")]
    pub hydra_webcam: Option<rustel_runtime::hydra::HydraWebcamStatus>,
    /// The two prebakes as their rows should read, in scope order.
    pub prebakes: [PrebakeRow; 2],
    /// Where new sets are made, as the row should read.
    pub sets_folder: String,
    /// Where finished audio takes are written, as the row should read.
    pub recordings_folder: String,
    /// The Collaboration page: display name and configured servers.
    pub collab: CollabPage,
    /// What the open set says about the limiter, when it says anything.
    ///
    /// The limiter rows are the studio's default. A set with a limiter of
    /// its own does not use them, and the switch row shows that. Without
    /// this text the switch looks broken while the set overrules it.
    pub set_limiter: Option<String>,
    /// What the downloaded samples take on disk, as the row should read -
    /// measured off the frame's turn, not this one.
    pub sample_cache: String,
    /// The pre-cache under way, or the last one, for its row to follow.
    pub precache: Option<PrecacheProgress>,
    /// The imported sources, in precedence order, as their rows read.
    pub sources: Vec<SourceRow>,
    /// The twelve mapping slots, as their boxes read.
    pub mappings: [SlotView; MAPPING_SLOTS],
    /// The shortcut rows, as the keybinds page reads them.
    pub bindings: Vec<KeybindRow>,
    /// The rows of the permissions page: the script origins, the sample
    /// origins, the CORS switch, the local folder, then the orchestra switch.
    pub permissions: Vec<PermissionRow>,
    /// The plugin folders and the two facts under them, as the vst page
    /// reads them.
    #[cfg(feature = "vst")]
    pub vst: VstPage,
    /// Only `super_seen` is read here, for the one place ⌘ is named in the
    /// whole studio: the About page can honestly say Command reaches this
    /// terminal, without any chord ever being advertised in that form.
    pub capabilities: KeyboardCapabilities,
    pub theme: &'a Theme,
}

#[cfg(test)]
impl<'a> SettingsSheetView<'a> {
    pub(super) fn test_default(
        sheet: SettingsSheet,
        settings: &'a UiSettings,
        features: &'a TerminalFeatures,
        theme: &'a Theme,
    ) -> Self {
        Self {
            sheet,
            settings,
            features,
            tier: settings.rendering.resolve(features),
            registry: rustel_runtime::capability_registry(),
            build_features: &[],
            device: None,
            pressure: None,
            max_polyphony_override: None,
            #[cfg(feature = "hydra")]
            hydra_webcam: None,
            prebakes: [PrebakeRow::default(); 2],
            sets_folder: String::new(),
            recordings_folder: String::new(),
            collab: CollabPage::default(),
            set_limiter: None,
            sample_cache: String::new(),
            precache: None,
            sources: Vec::new(),
            mappings: Default::default(),
            bindings: Vec::new(),
            permissions: Vec::new(),
            #[cfg(feature = "vst")]
            vst: VstPage::default(),
            capabilities: if features.keyboard {
                KeyboardCapabilities::enhanced()
            } else {
                KeyboardCapabilities::legacy()
            },
            theme,
        }
    }
}

impl SettingsSheetView<'_> {
    /// The shortest sheet worth drawing: a few rows of switches, the
    /// chrome around them, and the footer hint that says how to work it.
    pub(super) const MIN_ROWS_SHOWN: u16 = 4;

    /// A sheet across the bottom: the switches, then what the terminal is.
    ///
    /// The sheet takes the height it can get. When the terminal is too
    /// short for the whole list, the list scrolls. Only a terminal too
    /// short for even a few rows gets no sheet.
    pub fn geometry(available: Rect) -> Option<(Rect, Rect)> {
        // Two spare rows past the settings list: the about page's terminal
        // block needs them, and the sheet must be one height for both
        // pages so the mouse claims stay honest.
        let chrome = 3 + Self::explain_rows(available);
        // One height for every page of controls, so the mouse claims stay
        // honest while paging through them.
        let wanted = [ROWS, APPEARANCE_ROWS]
            .into_iter()
            .map(|rows| grouped_rows(rows).len() as u16)
            .max()
            .unwrap_or(0)
            + chrome;
        // Cap at 70% of available height so the top of the score stays visible
        // above the sheet, letting visual settings be seen live. Very short
        // terminals still keep enough height for MIN_ROWS_SHOWN + chrome.
        let max_height = (available.height * 7 / 10)
            .max(Self::MIN_ROWS_SHOWN + chrome)
            .min(available.height.saturating_sub(2));
        let height = wanted.min(max_height);
        if height < Self::MIN_ROWS_SHOWN + chrome || available.width < 60 {
            return None;
        }
        let area = Rect::new(
            available.x + 1,
            available.bottom().saturating_sub(height),
            available.width.saturating_sub(2),
            height,
        );
        let rows = Rect::new(
            area.x + 2,
            area.y + 1,
            area.width.saturating_sub(4),
            height.saturating_sub(chrome),
        );
        Some((area, rows))
    }

    /// Rows kept under the list to print the selected row's explanation,
    /// wrapped, plus the blank that separates it.
    ///
    /// None of them where the row itself has room for the longest
    /// explanation there is: it is already on the row, in full, and
    /// printing it again underneath spent five rows of the sheet saying
    /// one sentence twice. A narrow terminal trims the copy on the row,
    /// and there the block earns its place.
    ///
    /// Measured over every page of controls, because the sheet is one
    /// height for all of them.
    pub(super) fn explain_rows(available: Rect) -> u16 {
        let controls = || ROWS.iter().chain(APPEARANCE_ROWS).chain(REFERENCE_ROWS);
        let label = controls()
            .map(|row| row.label().chars().count())
            .max()
            .unwrap_or(14)
            .max(14);
        let longest = controls()
            .map(|row| row.explain().chars().count())
            .max()
            .unwrap_or(0);
        // What `render` leaves for the explanation on the row itself: the
        // list's width less the marker, the label column, the value column
        // and the single spaces between them.
        let inline = usize::from(available.width).saturating_sub(6 + 2 + label + 1 + 22 + 1 + 2);
        if inline >= longest {
            return 0;
        }
        // As many rows as the longest one actually wraps to here, and the
        // blank that keeps it off the list. It was four rows whatever the
        // width, which on most terminals meant three blank ones.
        let list_width = usize::from(available.width).saturating_sub(6);
        let wrapped = controls()
            .map(|row| wrap_words(row.explain(), list_width).len())
            .max()
            .unwrap_or(1);
        u16::try_from(wrapped.clamp(1, 4)).unwrap_or(4) + 1
    }
}

/// What one rule row does: open the first group, close one group and open
/// the next in a single row, or close the last.
#[derive(Clone, Copy, Debug)]
pub(super) enum GroupRule<'a> {
    Opens(&'a str),
    Between(&'a str),
    Closes,
}

impl<'a> GroupRule<'a> {
    pub(super) fn title(self) -> Option<&'a str> {
        match self {
            Self::Opens(title) | Self::Between(title) => Some(title),
            Self::Closes => None,
        }
    }
}

pub(super) fn wrap_words(text: &str, width: usize) -> Vec<String> {
    if width == 0 {
        return Vec::new();
    }
    let mut lines = Vec::new();
    let mut line = String::new();
    for word in text.split_whitespace() {
        let extra = usize::from(!line.is_empty()) + word.chars().count();
        if !line.is_empty() && line.chars().count() + extra > width {
            lines.push(std::mem::take(&mut line));
        }
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(word);
    }
    if !line.is_empty() {
        lines.push(line);
    }
    lines
}

pub(super) fn about_report(view: &SettingsSheetView<'_>) -> CapabilityReportV1 {
    let safety = CapabilitySafetyFacts::with_tripwire(
        view.device.map(|device| device.allocator_tripwire_armed),
    );
    let safety = view.pressure.map_or(safety, |pressure| {
        safety.with_live_report(&pressure.device, Some(pressure.producer_refusals))
    });
    let registry = view
        .device
        .map_or(view.registry, |device| device.registry.as_ref());
    let mut context = CapabilityReportContext::new(registry)
        .with_build_features(view.build_features)
        .with_safety(safety);
    if let Some(device) = view.device {
        context = context.with_audio(&device.audio);
    }
    CapabilityReportV1::capture(context)
}

/// The folders and packs the player imported, in precedence order.
///
/// Not a settings page: these are rows you added, so the keys are a
/// list's. Order is what settles two packs that both call something `bd`,
/// so it is visible - the row nearer the bottom is the one that wins, and
/// `[` / `]` is how you say which.
/// Slot boxes across the page. Three is what fits a box wide enough to
/// hold `cc74 · ch2`, a bar and the fader's name at the narrowest sheet
/// the studio will draw.
pub const MAPPING_COLUMNS: u16 = 3;
/// Each box: a rule with the slot number, what it is bound to, and the
/// fader it drives with its own bar.
pub(super) const SLOT_HEIGHT: u16 = 3;

/// One mapping slot as its box should read. The sheet owns none of this:
/// what a slot is bound to lives in the settings, what it drives lives in
/// the evaluated score, and whether it just moved lives in the MIDI feed.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SlotView {
    /// What it is bound to, short enough for the box: `cc74·2`, `x1`.
    /// Empty when nothing is.
    pub chip: String,
    /// What a turn of it means to the fader: `scaled`, `jump`, `relative`.
    pub takeover: &'static str,
    /// The fader it drives in the evaluated score, when the score has one
    /// that far along.
    pub fader: String,
    /// Where that fader stands, 0 at its floor and 1 at its ceiling.
    pub notch: Option<f32>,
    /// Its control moved just now: the confirmation that a mapping is
    /// live, without having to arm a learn to find out.
    pub live: bool,
    /// Waiting for a control to move.
    pub learning: bool,
}

/// The grid of slot boxes inside the sheet's row area.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SlotGrid {
    pub(super) area: Rect,
    width: u16,
    first: usize,
}

impl SlotGrid {
    pub fn new(rows: Rect) -> Option<Self> {
        Self::scrolled(rows, 0)
    }

    pub(super) fn scrolled(rows: Rect, first: usize) -> Option<Self> {
        let width = rows.width / MAPPING_COLUMNS;
        let wanted = SLOT_HEIGHT * (MAPPING_SLOTS as u16).div_ceil(MAPPING_COLUMNS);
        (width >= 14 && rows.height >= SLOT_HEIGHT).then_some(Self {
            area: Rect {
                height: rows.height.min(wanted),
                ..rows
            },
            width,
            first,
        })
    }

    /// Where one slot's box is, or none for a box this sheet is too short
    /// to show.
    pub fn cell(&self, slot: usize) -> Option<Rect> {
        let slot = u16::try_from(slot).ok()?;
        let (row, column) = (slot / MAPPING_COLUMNS, slot % MAPPING_COLUMNS);
        let row = usize::from(row).checked_sub(self.first)?;
        let y = self.area.y + u16::try_from(row).ok()? * SLOT_HEIGHT;
        (y + SLOT_HEIGHT <= self.area.bottom()).then(|| {
            Rect::new(
                self.area.x + column * self.width,
                y,
                self.width.saturating_sub(1),
                SLOT_HEIGHT,
            )
        })
    }

    /// The slot under a point, if the point is on one.
    pub fn at(&self, x: u16, y: u16) -> Option<usize> {
        (0..MAPPING_SLOTS).find(|slot| {
            self.cell(*slot)
                .is_some_and(|cell| cell.contains(ratatui::layout::Position::new(x, y)))
        })
    }
}

/// One row of the permissions page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PermissionRow {
    /// An origin the score imports scripts from, as the engine names it,
    /// such as `https://glossing.dev`.
    Origin {
        origin: String,
        /// Whether scores import scripts from it. A refused origin is on
        /// the page until the studio closes, so the player trusts it with
        /// one key.
        allowed: bool,
    },
    /// A source a score's `samples()`, images and videos load from, as
    /// `--allow-sample-origin` allows one: an address such as
    /// `github.com/me/kit/`, or a domain such as `github.com`. A refused
    /// source is on the page until the studio closes. `fixed` when the
    /// command line named it for the run.
    Source {
        rule: String,
        allowed: bool,
        fixed: bool,
    },
    /// The folder `samples('local:')` and a Hydra file outside the set
    /// read, as the page shows it. `fixed` when `--allow-local-samples`
    /// named one for the run.
    LocalFolder { folder: Option<String>, fixed: bool },
    /// A `ws://` address that `websocket(url)` may connect to, as
    /// `--allow-websocket` allows one. `fixed` when the command line named it
    /// for the run.
    WebSocket {
        address: String,
        allowed: bool,
        fixed: bool,
    },
    /// The native orchestra switch. It lasts one studio run: the studio
    /// does not keep it, and the next start turns it on.
    Csound { allowed: bool },
}

impl PermissionRow {
    /// Whether the row's permission is on.
    pub fn allowed(&self) -> bool {
        match self {
            Self::Origin { allowed, .. }
            | Self::Source { allowed, .. }
            | Self::WebSocket { allowed, .. }
            | Self::Csound { allowed } => *allowed,
            Self::LocalFolder { folder, fixed } => *fixed || folder.is_some(),
        }
    }

    /// Whether `other` is this row, on or off: a source, address or origin
    /// moves between the allowed and the refused, and the selection follows it.
    pub fn is_same_row(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Origin { origin, .. }, Self::Origin { origin: other, .. })
            | (Self::Source { rule: origin, .. }, Self::Source { rule: other, .. })
            | (
                Self::WebSocket {
                    address: origin, ..
                },
                Self::WebSocket { address: other, .. },
            ) => origin == other,
            _ => std::mem::discriminant(self) == std::mem::discriminant(other),
        }
    }
}

/// One action's binding, as its row should read.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct KeybindRow {
    /// The action's row label.
    pub action: &'static str,
    /// The chord as every surface spells it: `^S`, `F4`. Empty while a
    /// learn waits.
    pub chord: String,
    /// The midi message the row also answers to, as `cc74/ch2`. Empty
    /// when the row answers to its chord alone.
    pub midi: String,
    /// The studio's second chord for the same action - evaluate's `F5`,
    /// stop's `F8` - spelled `also F5` on the row so a shortcut the
    /// studio answers to is never a secret. Empty when there is none,
    /// and empty once the action is overridden or unbound: the alias
    /// belongs to the default and goes where it goes.
    pub also: String,
    /// Whether the chord is one the player set rather than the
    /// studio's own default.
    pub learnt: bool,
    /// Waiting for a chord to be pressed.
    pub learning: bool,
    /// The chord in hand is another action's and the row is asking:
    /// Enter takes it, Esc keeps what the other action has.
    pub confirm: bool,
}

pub(super) fn keybinds_footer_hint(
    sheet: SettingsSheet,
    settings: &UiSettings,
    features: &TerminalFeatures,
) -> String {
    if sheet.selected == TERMINAL_PROFILE_ROW {
        return "Left/Right: choose · Enter: next · Del: automatic".to_owned();
    }
    if sheet.selected == EDITOR_KEYBINDINGS_ROW {
        return "Left/Right: choose · Enter: next · Del: default".to_owned();
    }
    if sheet.selected == VIM_MAPPINGS_PATH_ROW {
        return "Enter: change path · Del: use default · Esc: close".to_owned();
    }
    if sheet.selected == LIST_NAVIGATION_ROW {
        return "j k h l as arrows · Left/Right or Enter: on/off · Del: on".to_owned();
    }
    if sheet.selected == VIM_CLIPBOARD_ROW {
        return "yanks and deletes fill the system clipboard · Left/Right or Enter: on/off · Del: off"
            .to_owned();
    }
    if sheet.selected == RESET_KEYBINDS_ROW {
        let profile = terminal_profile_label(settings, features);
        if sheet.confirm_reset_keybinds {
            return format!("Reset all to {profile} defaults? Enter: confirm · Esc: cancel");
        }
        return format!("Enter: reset all to {profile} defaults · Esc: close");
    }
    if settings.editor_keybindings == EditorKeybindings::Vim {
        match keybind_action_at(sheet.selected) {
            Some(BindAction::Docs) => {
                return "Vim: gd unless the vimrc maps it · Ctrl+D pages down · Enter: rebind"
                    .to_owned();
            }
            Some(BindAction::Wrap) => {
                return "Vim: no chord · Ctrl+U pages up · Enter: rebind".to_owned();
            }
            Some(BindAction::RenameScene) => {
                return "Vim: no chord · Ctrl+R redoes · Enter: rebind".to_owned();
            }
            _ => {}
        }
    }
    if settings.editor_keybindings == EditorKeybindings::Emacs {
        return "Emacs: C-c C-c eval · C-x 2/1/o split · M-x commands · Enter: rebind · Esc: close"
            .to_owned();
    }
    "Enter: rebind a key or a control · Del: terminal default · Tab: pages · Esc: close".to_owned()
}

/// A line on the sources page: a group border, air, a cache control, a
/// source row, or the empty-state line. The vst page has the same lines.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SourceLine {
    /// A group title: opens the first box, or closes one and opens the next.
    Header { section: SourceSection, first: bool },
    /// Blank row above a later group's rule - the same air main settings uses.
    Gap,
    /// Closes the last group box.
    Footer,
    /// A cache control at the top of the page, by its cursor index.
    Control(usize),
    /// No imports yet: what the user-samples section is for.
    NoImports,
    /// A source row, by its cursor index in the combined list.
    Row(usize),
    /// A preset name under the open plugin row of the vst page. The view
    /// reads the names from the page: the sheet keeps only their count
    /// for its cursor math. Not a row of the cursor.
    #[cfg(feature = "vst")]
    Detail,
    /// No preset folders yet: the empty state of the vst page's preset
    /// folder group.
    #[cfg(feature = "vst")]
    NoPresets,
    /// The echo of the vst page's plugin filter, above the rows it kept.
    /// The page holds the text; not a row of the cursor.
    #[cfg(feature = "vst")]
    Filter,
}

/// One configured collaboration server, as the Collaboration settings page shows it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CollabServerRow {
    pub name: String,
    pub platform: String,
    pub server: String,
    pub dialect: crate::collab::CollabDialect,
}

/// Snapshot of the Collaboration settings page.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct CollabPage {
    pub display_name: Option<String>,
    pub servers: Vec<CollabServerRow>,
}

/// Which boxed section a sources-page, collab-page, or vst-page header names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SourceSection {
    Cache,
    User,
    Defaults,
    CollabProfile,
    CollabServers,
    #[cfg(feature = "vst")]
    Plugins,
    #[cfg(feature = "vst")]
    PluginFolders,
    #[cfg(feature = "vst")]
    StandardFolders,
    #[cfg(feature = "vst")]
    PresetFolders,
    #[cfg(feature = "vst")]
    Scanned,
}

impl SourceSection {
    pub(super) fn title(self) -> &'static str {
        match self {
            Self::Cache => "sample cache",
            Self::User => "user samples",
            Self::Defaults => "default samples",
            Self::CollabProfile => "profile",
            Self::CollabServers => "servers",
            #[cfg(feature = "vst")]
            Self::Plugins => "plugins",
            #[cfg(feature = "vst")]
            Self::PluginFolders => "your folders",
            #[cfg(feature = "vst")]
            Self::StandardFolders => "standard folders",
            #[cfg(feature = "vst")]
            Self::PresetFolders => "preset folders",
            #[cfg(feature = "vst")]
            Self::Scanned => "scanned plugins",
        }
    }
}

/// The page's lines in order: sample-cache controls, user samples (or the
/// line that says there are none), then default samples - each in the same
/// boxed groups the other settings pages use. Each row's index is the one
/// the sheet's cursor walks - so the sheet can find the row under a click
/// by the same reckoning the page draws.
pub(super) fn source_lines(imported: usize, shipped: usize) -> Vec<SourceLine> {
    use SourceSection::{Cache, Defaults, User};
    section_lines(
        [Cache, User, Defaults],
        SOURCE_CONTROL_COUNT,
        imported,
        shipped,
    )
}

/// Lines on the Collaboration settings page: profile (`display name`) and
/// configured servers (0 to many). Add and reset live in footer key hints.
pub(super) fn collab_lines(servers: usize) -> Vec<SourceLine> {
    use SourceSection::{CollabProfile, CollabServers};
    let mut lines = Vec::with_capacity(servers + 6);
    lines.push(SourceLine::Header {
        section: CollabProfile,
        first: true,
    });
    lines.push(SourceLine::Control(0));
    lines.push(SourceLine::Gap);
    lines.push(SourceLine::Header {
        section: CollabServers,
        first: false,
    });
    if servers == 0 {
        lines.push(SourceLine::NoImports);
    } else {
        lines.extend((1..1 + servers).map(SourceLine::Row));
    }
    lines.push(SourceLine::Footer);
    lines
}

/// The lines of the vst page in order: the actions, the folders the player
/// added (or the empty-state line), the standard folders, the preset
/// folders, then one row for every plugin the scan found, with the presets
/// of the open row under it.
#[cfg(feature = "vst")]
pub(super) fn vst_lines(
    added: usize,
    standard: usize,
    presets: usize,
    scanned: usize,
    open: Option<(usize, usize)>,
    filter: bool,
) -> Vec<SourceLine> {
    use SourceSection::{PluginFolders, Plugins, PresetFolders, Scanned, StandardFolders};
    let mut lines = Vec::new();
    lines.push(SourceLine::Header {
        section: Plugins,
        first: true,
    });
    lines.extend((0..VST_CONTROL_COUNT).map(SourceLine::Control));
    lines.push(SourceLine::Gap);
    lines.push(SourceLine::Header {
        section: PluginFolders,
        first: false,
    });
    if added == 0 {
        lines.push(SourceLine::NoImports);
    }
    let at = VST_CONTROL_COUNT;
    lines.extend((at..at + added).map(SourceLine::Row));
    if standard > 0 {
        lines.push(SourceLine::Gap);
        lines.push(SourceLine::Header {
            section: StandardFolders,
            first: false,
        });
        lines.extend((at + added..at + added + standard).map(SourceLine::Row));
    }
    lines.push(SourceLine::Gap);
    lines.push(SourceLine::Header {
        section: PresetFolders,
        first: false,
    });
    if presets == 0 {
        lines.push(SourceLine::NoPresets);
    }
    let at = at + added + standard;
    lines.extend((at..at + presets).map(SourceLine::Row));
    if scanned > 0 || filter {
        lines.push(SourceLine::Gap);
        lines.push(SourceLine::Header {
            section: Scanned,
            first: false,
        });
        if filter {
            lines.push(SourceLine::Filter);
        }
        let at = at + presets;
        for index in 0..scanned {
            lines.push(SourceLine::Row(at + index));
            if let Some(count) = open
                .filter(|(open, _)| *open == index)
                .map(|(_, count)| count)
            {
                lines.extend(std::iter::repeat_n(SourceLine::Detail, count));
            }
        }
    }
    lines.push(SourceLine::Footer);
    lines
}

/// Three boxed groups: `controls` rows, the `listed` rows the player owns
/// (or the empty-state line), then the `fixed` rows the player does not own.
/// The third group is absent with no fixed row.
fn section_lines(
    sections: [SourceSection; 3],
    controls: usize,
    listed: usize,
    fixed: usize,
) -> Vec<SourceLine> {
    let mut lines = Vec::with_capacity(controls + listed + fixed + 8);
    lines.push(SourceLine::Header {
        section: sections[0],
        first: true,
    });
    lines.extend((0..controls).map(SourceLine::Control));
    lines.push(SourceLine::Gap);
    lines.push(SourceLine::Header {
        section: sections[1],
        first: false,
    });
    if listed == 0 {
        lines.push(SourceLine::NoImports);
    }
    lines.extend((controls..controls + listed).map(SourceLine::Row));
    if fixed > 0 {
        lines.push(SourceLine::Gap);
        lines.push(SourceLine::Header {
            section: sections[2],
            first: false,
        });
        lines.extend((controls + listed..controls + listed + fixed).map(SourceLine::Row));
    }
    lines.push(SourceLine::Footer);
    lines
}

/// The filter of the vst page's plugin list, as the App holds its text.
/// `/` starts the typing, every letter builds it - even the keys the
/// page's rows bind - Enter keeps it standing, and Esc drops it whole.
/// The App owns the text; the sheet holds only its [`VstFilterState`].
#[cfg(feature = "vst")]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum VstFilter {
    #[default]
    Off,
    /// The letters are still building it; the arrows and Enter end them.
    Typing(String),
    /// Enter kept it: the list stays filtered until `/` takes it back up.
    Set(String),
}

#[cfg(feature = "vst")]
impl VstFilter {
    /// While the letters build it, the page's keys are its text.
    pub fn is_typing(&self) -> bool {
        matches!(self, VstFilter::Typing(_))
    }

    /// While no filter holds, the page lists every plugin.
    pub fn is_off(&self) -> bool {
        matches!(self, VstFilter::Off)
    }

    /// The key a filter takes while it types, and the filter it leaves:
    /// a letter builds it, `/` types a slash, Enter keeps it standing,
    /// Backspace and Delete take a letter off - and an empty filter goes
    /// with them - Esc drops the whole filter, and the arrows end the
    /// typing and keep it standing.
    pub fn typed(self, code: crossterm::event::KeyCode) -> VstFilter {
        use crossterm::event::KeyCode;
        match (self, code) {
            (_, KeyCode::Esc) => VstFilter::Off,
            (VstFilter::Typing(text), KeyCode::Backspace | KeyCode::Delete) => {
                let mut text = text;
                if text.pop().is_none() {
                    VstFilter::Off
                } else {
                    VstFilter::Typing(text)
                }
            }
            (VstFilter::Typing(mut text), KeyCode::Char(letter)) => {
                text.push(letter);
                VstFilter::Typing(text)
            }
            (VstFilter::Set(text), KeyCode::Char('/')) => VstFilter::Typing(text),
            (VstFilter::Off, KeyCode::Char('/')) => VstFilter::Typing(String::new()),
            (typing, _) => kept(typing),
        }
    }

    /// The echo line of the filter, above the rows it kept: the text and
    /// its caret while it types, and a word when the text keeps no
    /// plugin.
    pub fn echo(&self, shown: usize) -> Option<String> {
        let echo = |text: &str, caret: &str| {
            if !text.is_empty() && shown == 0 {
                format!("filter: {text}{caret} · no plugins match")
            } else {
                format!("filter: {text}{caret}")
            }
        };
        match self {
            VstFilter::Off => None,
            VstFilter::Typing(text) => Some(echo(text, "▏")),
            VstFilter::Set(text) => Some(echo(text, "")),
        }
    }
}

/// A typing Enter or the arrows ended: the text stands as the filter, or
/// nothing stands when it is empty.
#[cfg(feature = "vst")]
fn kept(filter: VstFilter) -> VstFilter {
    match filter {
        VstFilter::Typing(text) if text.is_empty() => VstFilter::Off,
        VstFilter::Typing(text) => VstFilter::Set(text),
        standing => standing,
    }
}

/// Where the vst page's plugin filter stands, as the sheet holds it for
/// its key routing and its row math. The App owns the text and mirrors
/// its state here.
#[cfg(feature = "vst")]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum VstFilterState {
    /// No filter: the page lists every plugin.
    #[default]
    Off,
    /// A filter stands: the page lists the plugins its text kept.
    Set,
    /// The letters are building it: the page's keys are its text.
    Typing,
}

#[cfg(feature = "vst")]
impl VstFilterState {
    /// While the letters build it, the page's keys are its text.
    pub fn is_typing(self) -> bool {
        matches!(self, VstFilterState::Typing)
    }
}

/// The vst page as the page reads: the plugin folders and the preset
/// folders in cursor order, one row for every plugin the scan found, and
/// the plugin count under the list.
#[cfg(feature = "vst")]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VstPage {
    /// The folders the player added, then the standard folders.
    pub folders: Vec<VstFolder>,
    /// The folders with `.vstpreset` files the player added.
    pub preset_folders: Vec<VstFolder>,
    /// The presets of the plugin row the page lists open, by name. Empty
    /// while the host reads the folders: see [`SettingsSheet::vst_open`].
    pub open_presets: Vec<String>,
    /// Every plugin the host found, in the order the page lists them.
    pub scanned: Vec<VstScanned>,
    /// The number of plugins the host found in all folders.
    pub plugins: usize,
    /// Where the scan of the folders is, while it runs. The rescan row
    /// says it, so the page itself shows the scan the header badge stands
    /// for.
    pub scan: Option<rustel_runtime::vst::ScanProgress>,
    /// The echo of the plugin filter, above the rows it kept: the text
    /// and its caret while it types. `None` while no filter holds.
    pub filter: Option<String>,
    /// The plugins the page lists, by their place in the full scanned
    /// list. The page reads it only while a filter holds.
    pub shown: Vec<usize>,
}

/// One plugin the scan found, as its row reads: the name, where the plugin
/// is now, and its switch.
#[cfg(feature = "vst")]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VstScanned {
    pub name: String,
    /// The state of the plugin in this studio: `found` before its first
    /// load, then `loading`, `ready`, or `failed`.
    pub state: String,
    /// The switch `audio thread only`: the copies of the plugin stay on the
    /// audio thread.
    pub audio_thread: bool,
    /// How many preset files the preset folders hold for the plugin. The
    /// row says the number only when it is not zero.
    pub presets: usize,
}

/// One plugin folder, as its row reads.
#[cfg(feature = "vst")]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VstFolder {
    pub path: String,
    /// A folder the system names. The row is read-only, dimmed and tagged.
    pub standard: bool,
}

/// The plugin count, as the vst page and the status line say the number.
#[cfg(feature = "vst")]
pub(crate) fn plugins_found(count: usize) -> String {
    match count {
        1 => "1 plugin found".to_owned(),
        count => format!("{count} plugins found"),
    }
}
/// MiB/GiB label for a byte count, matching the sample cache row.
pub fn format_cache_bytes(bytes: u64) -> String {
    if bytes == 0 {
        return "empty".to_owned();
    }
    let mib = bytes as f64 / (1024.0 * 1024.0);
    if mib >= 1024.0 {
        format!("{:.1} GiB", mib / 1024.0)
    } else if mib >= 10.0 {
        format!("{mib:.0} MiB")
    } else {
        format!("{mib:.1} MiB")
    }
}

/// The rest of a remote pack's row: how many sounds it holds, how much
/// of it is on disk, and the bytes those files take.
pub fn source_cache_state(sounds: usize, cached: usize, files: usize, bytes: u64) -> String {
    let mut line = format!("{sounds} sound(s)");
    if files > 0 {
        line.push_str(&format!(" · {cached}/{files} cached"));
    }
    if bytes > 0 {
        line.push_str(&format!(" · {}", format_cache_bytes(bytes)));
    }
    line
}

/// One source on the Sources page, as its row reads: a pack or folder the
/// player imported, or one of the packs the studio ships with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceRow {
    pub spec: String,
    /// The folder's own name, told apart from its neighbours where it has
    /// to be. A page of identical truncated home paths is not a list you
    /// can pick from; the whole spec is still shown, on the row you are
    /// standing on, which is the one you are about to act on.
    pub label: String,
    /// What it brought, or why it brought nothing.
    pub state: String,
    /// Off, or not there: the row is kept but says so quietly.
    pub dimmed: bool,
    /// A pack the studio ships with, listed after the imports and drawn
    /// apart from them: it is the library's, not the player's, so it can
    /// be cached onto disk but not removed, turned off or reordered.
    pub shipped: bool,
    /// A folder already on this machine: the row says `(local)` and there
    /// is nothing to download.
    pub local: bool,
    /// Files on disk vs files named, for colouring the `n/m cached`
    /// fraction: full, partial, or none. Absent when there is no remote
    /// cache to count.
    pub cache_fill: Option<(usize, usize)>,
    /// While this pack's files are being cached onto disk: how far along.
    pub cache: Option<SourceCacheProgress>,
}

/// One shipped pack's files on their way onto disk, for its row to follow.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceCacheProgress {
    /// Distinct files the pack names.
    pub total: usize,
    /// Files still in the loader's line.
    pub left: usize,
    /// The pack's file the loader has in hand, when it has one.
    pub loading: Option<String>,
}

impl SourceCacheProgress {
    /// Every file is on disk - or failed, which the log says.
    pub fn done(&self) -> bool {
        self.left == 0 && self.loading.is_none()
    }

    /// The state column while the files come in: a bar, the count, and
    /// the file in hand; once they are in, that they are.
    pub fn label(&self) -> String {
        if self.done() {
            return format!("{} file(s) on disk", self.total);
        }
        const WIDTH: usize = 8;
        let done = self.total.saturating_sub(self.left);
        let filled = (done * WIDTH)
            .checked_div(self.total)
            .unwrap_or(0)
            .min(WIDTH);
        let percent = (done * 100).checked_div(self.total).unwrap_or(0);
        let bar: String = "█".repeat(filled) + &"░".repeat(WIDTH - filled);
        match &self.loading {
            Some(file) => format!("{bar} {percent}% · {done}/{} · {file}", self.total),
            None => format!("{bar} {percent}% · {done}/{}", self.total),
        }
    }
}

pub(super) fn about_content_height(width: u16) -> usize {
    let columns = if width >= 78 { 3 } else { 2 };
    let checklist =
        terminal_checklist(&TerminalFeatures::default(), KeyboardCapabilities::legacy());
    let report = CapabilityReportV1::capture(CapabilityReportContext::new(
        rustel_runtime::capability_registry(),
    ));
    5 + checklist.len().div_ceil(columns) + report.human_lines().len()
}

pub(super) fn terminal_checklist(
    features: &TerminalFeatures,
    capabilities: KeyboardCapabilities,
) -> [(&'static str, Option<bool>); 6] {
    let measured = |available| (available || !features.name.is_empty()).then_some(available);
    let pixels = features.cell_pixels.is_some_and(|(w, h)| w > 0 && h > 0);
    [
        ("Full colour", measured(features.truecolor)),
        ("Precise sliders", measured(features.pixel_mouse && pixels)),
        ("Smooth redraws", measured(features.sync_output)),
        ("Enhanced shortcuts", measured(capabilities.enhanced)),
        (
            "Pixel graphics",
            measured(RenderingMode::Kitty.supported(features)),
        ),
        (
            "Shortcut profile",
            crate::terminal::conflicts::profile_known(&features.name).then_some(true),
        ),
    ]
}
