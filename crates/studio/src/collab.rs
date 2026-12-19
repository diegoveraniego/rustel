//! Shared editing sessions: a scene's text, the people in it, and the
//! evaluations they send, over a collaboration platform.
//!
//! Studio talks to a [`Session`] and picks a [`Platform`], the protocol, by
//! the id the settings keep. A relay server is the one platform today. A
//! server is data: each entry in the settings names one, such as Flok's
//! public server. Another protocol is a new module with its own `Platform`
//! and `Session`, added to [`PLATFORMS`], and nothing else in Studio
//! changes.

pub mod diff;
mod relay;
pub(crate) use relay::lan::{
    is_invitation as is_lan_invitation, validate_address as validate_lan_address,
};

/// Which language subset a shared session allows.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum CollabDialect {
    /// Pure Web-Strudel compatibility: Rustel-only calls are refused and dimmed.
    #[default]
    Strudel,
    /// Full Rustel feature set.
    Rustel,
}

impl CollabDialect {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Strudel => "strudel",
            Self::Rustel => "rustel",
        }
    }

    /// The subset a label names, as [`Self::label`] writes it.
    pub fn from_label(label: &str) -> Option<Self> {
        [Self::Strudel, Self::Rustel]
            .into_iter()
            .find(|subset| subset.label().eq_ignore_ascii_case(label))
    }

    pub const fn toggle(self) -> Self {
        match self {
            Self::Strudel => Self::Rustel,
            Self::Rustel => Self::Strudel,
        }
    }

    pub const fn enforces_web_strudel(self) -> bool {
        matches!(self, Self::Strudel)
    }
}

/// Centralized capability policy for a scene, derived from whether it is in a
/// shared room and which dialect subset that room enforces.
///
/// One owner answers every room and dialect question across menus, evaluation,
/// linting, and reference panels so rules cannot drift apart.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SceneCapabilities {
    /// The scene is attached to a live shared collaboration room.
    pub in_room: bool,
    /// Enforce strict compatibility with the Strudel web page.
    pub web_strudel_subset: bool,
    /// Allow rewinding / restarting from cycle 0 (`Rewind update`, `Rewind on play`).
    pub allow_eval_restart: bool,
    /// Allow auto-evaluate on typing pause.
    pub allow_auto_evaluate: bool,
    /// Whose text the scene's evaluations run. Every room scene's text is
    /// [`rustel_runtime::ScoreOrigin::Shared`], whatever the dialect: anyone
    /// in the room can write it.
    pub origin: rustel_runtime::ScoreOrigin,
}

impl SceneCapabilities {
    /// Normal local scene: full Rustel features, the performer's own text.
    pub const FULL: Self = Self {
        in_room: false,
        web_strudel_subset: false,
        allow_eval_restart: true,
        allow_auto_evaluate: true,
        origin: rustel_runtime::ScoreOrigin::Own,
    };

    /// Shared collaboration scene with the given dialect subset.
    pub const fn for_room(dialect: CollabDialect) -> Self {
        let web_strudel = dialect.enforces_web_strudel();
        Self {
            in_room: true,
            web_strudel_subset: web_strudel,
            allow_eval_restart: !web_strudel,
            allow_auto_evaluate: false,
            origin: rustel_runtime::ScoreOrigin::Shared,
        }
    }
}

/// One replacement in editor bytes. Edits come in order: each one's offset
/// is in the text left by the edit before it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ByteEdit {
    pub at: usize,
    pub delete: usize,
    pub insert: String,
}

/// Someone else in the session, with their caret in editor bytes.
#[derive(Clone, Debug, PartialEq)]
pub struct Peer {
    pub client: u64,
    pub name: String,
    /// `#rrggbb`.
    pub colour: String,
    /// `anchor..head` in editor bytes; `None` while their caret is
    /// elsewhere, or hidden.
    pub caret: Option<(usize, usize)>,
}

/// Where the connection stands.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CollabStatus {
    Connecting,
    Connected,
    Reconnecting(String),
}

/// What changed since the last poll.
#[derive(Debug)]
pub enum CollabEvent {
    Status(CollabStatus),
    /// The session's text arrived: it replaces whatever the scene held, and
    /// the scene plays it in `language`.
    Joined {
        text: String,
        language: rustel_transpiler::Language,
        /// The subset the session's host chose. A session with none, such
        /// as one started on the Strudel web page, is [`CollabDialect::Strudel`].
        subset: CollabDialect,
    },
    /// The session holds no text that Studio plays: the reason, for the
    /// status line. The scene leaves it.
    Refused(String),
    /// The host changed the bound pane's language subset.
    Subset(CollabDialect),
    /// Text other people typed.
    Edits(Vec<ByteEdit>),
    /// Someone came, left, or moved their caret.
    Peers,
    /// A session policy or voting status message.
    Notice(String),
    Approved {
        user: String,
        body: String,
    },
    Stopped {
        user: String,
    },
    /// Someone evaluated the session's text.
    Evaluated {
        user: String,
        body: String,
    },
}

/// A collaboration service a scene can share its text through.
pub trait Platform: Sync {
    /// The settings' key for it.
    fn id(&self) -> &'static str;
    /// The protocol's name, where a person picks one.
    fn name(&self) -> &'static str;
    /// A room name nobody else is likely to have picked.
    fn new_room(&self) -> String;
    /// Whether `room`, a name or a link, names a room on `server`.
    fn check(&self, server: &str, room: &str) -> Result<(), String>;
    /// Whether a session can play `language`, else why not.
    fn plays(&self, language: rustel_transpiler::Language) -> Result<(), String>;
    /// Join `room`, a name or a link to it, on `server` as `name`. A new
    /// session starts as `start` says. `None` joins the session in the
    /// language and subset it has, which [`CollabEvent::Joined`] names.
    fn join(
        &self,
        server: &str,
        room: &str,
        start: Option<NewSession>,
        name: String,
    ) -> Result<Box<dyn Session>, String>;
}

/// What a session that this Studio hosts starts as. Everyone who joins it
/// takes both from the session.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct NewSession {
    pub language: rustel_transpiler::Language,
    pub subset: CollabDialect,
}

/// One scene's place in a session.
pub trait Session {
    /// Take what the network brought. Never waits.
    fn poll(&mut self) -> Vec<CollabEvent>;
    /// The scene's text, after this person changed it.
    fn push_text(&mut self, text: &str);
    /// This person's caret, in editor bytes.
    fn push_caret(&mut self, anchor: usize, head: usize);
    /// Undo this person's own last edit; `None` until the text has arrived.
    fn undo(&mut self) -> Option<Vec<ByteEdit>>;
    fn redo(&mut self) -> Option<Vec<ByteEdit>>;
    /// Ask everyone in the session to play `body`.
    fn publish_evaluation(&mut self, body: &str) -> bool;
    /// Local relay sessions wait for server authorisation before playing.
    fn publish_stop(&mut self) -> bool {
        false
    }
    fn server_evaluates(&self) -> bool {
        false
    }
    fn is_lan_host(&self) -> bool {
        false
    }
    /// Say goodbye and close the connection.
    fn leave(self: Box<Self>);
    fn status(&self) -> &CollabStatus;
    /// Whether the session's text has arrived.
    fn is_joined(&self) -> bool;
    fn peers(&self) -> &[Peer];
    /// This person's name and `#rrggbb` colour as the others see them.
    fn me(&self) -> (&str, &str);
    /// The room's name.
    fn room(&self) -> &str;
    /// Where others join: a page to open, else the address to type.
    fn link(&self) -> &str;
    /// The text as the session has it, to start over from when an edit
    /// from it could not be placed.
    fn text(&self) -> &str;
    /// Facts only this platform has, for the session panel.
    fn details(&self) -> Vec<(&'static str, String)>;
}

/// Every platform Studio can join, the default first.
pub const PLATFORMS: &[&dyn Platform] = &[&relay::Relay, &relay::lan::Lan];

/// The platform the settings name, or the default for a name no build has.
pub fn platform(id: &str) -> &'static dyn Platform {
    PLATFORMS
        .iter()
        .copied()
        .find(|platform| platform.id() == id)
        .unwrap_or(PLATFORMS[0])
}

/// Eight random hex digits: enough to keep two new rooms apart. A room
/// name is not a secret, since anyone who has the link can join.
pub(crate) fn room_suffix() -> String {
    let mut bytes = [0u8; 4];
    // Without the system's randomness the clock still tells rooms apart.
    if getrandom::fill(&mut bytes).is_err() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.subsec_nanos());
        bytes = nanos.to_le_bytes();
    }
    format!("{:08x}", u32::from_le_bytes(bytes))
}
