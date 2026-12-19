//! Shared sessions in Studio, the Session Details panel, and
//! per-server dialect compatibility (`strudel` vs `rustel`).
//!
//! A scene in a session edits the session's shared text. Its text, its
//! caret and its evaluations go to the others, and theirs come back. The
//! scene's undo is the session's, so it undoes only this person's edits.
//! Closing the scene's tab or choosing Leave leaves the session.

use std::collections::{HashMap, HashSet, VecDeque};
use std::time::Duration;

use ratatui::style::Color;
use rustel_transpiler::Language;

use super::*;
use crate::collab::{ByteEdit, CollabDialect, CollabEvent, CollabStatus, Session};
use crate::collab_panel::{
    ActivityEntry, CollabAction, CollabPanel, CollabPanelData, CollabPerson, MAX_ACTIVITY_ENTRIES,
    action_at, close_at, current_hhmm, link_at, max_activity_scroll,
};
use crate::editor::{ByteOffset, Edit, EditOrigin, Revision, SharedStep, Transaction};
use crate::prefs::{
    CollabServerPref, DEFAULT_COLLAB_SERVER_NAME, DEFAULT_COLLAB_SERVER_URL, default_collab_server,
};
use crate::view::{CollabChip, PeerMark};

/// Why an evaluation is being installed: one someone else sent.
pub(super) const FROM_THE_ROOM: &str = "session";

/// How long an evaluation from the session waits for its text to arrive.
/// The text and the evaluation can travel apart, so the evaluation can
/// come first. One whose text never arrives does not play.
const TEXT_WAIT: Duration = Duration::from_secs(1);

/// The shortest time between two evaluations from the session that play
/// here. One that comes sooner waits, and a newer one takes its place.
const PLAY_GAP: Duration = Duration::from_millis(250);

/// The largest evaluation from the session that plays here, in bytes. A
/// score is far smaller.
const MAX_HEARD_BYTES: usize = 256 * 1024;

/// What a panic in the web editor sends: it stops the sound, and it is the
/// one evaluation that plays with no text of its own in the session.
const PANIC: &str = "silence";

/// The longest name the others see on a caret.
const MAX_NAME_CHARS: usize = 32;

/// Whether a server picker hosts a new session or joins an existing one.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum CollabPickIntent {
    Host,
    Join,
}

/// A scene in a shared session.
pub(super) struct SharedScene {
    pub(super) session: Box<dyn Session>,
    /// The name of the server entry it joined through, as the panels show it.
    pub(super) server: String,
    /// Which language subset this session enforces (`strudel` vs `rustel`).
    pub(super) dialect: CollabDialect,
    /// Per-session Session Details panel state (auto-opened on join).
    pub(super) panel: Option<CollabPanel>,
    invite_visible: bool,
    sync: SceneSync,
    /// An evaluation from the session, waiting for its text: who, what, when.
    heard: Option<(String, String, Instant)>,
    heard_from_self: bool,
    /// When an evaluation from the session last played here.
    played: Option<Instant>,
    /// The caret the session was last told, in editor bytes.
    caret: Option<(usize, usize)>,
    /// Whether the session has already reached `Connected` once.
    was_connected: bool,
    /// Whether the session is currently in `Reconnecting` (prevents duplicate retry lines).
    in_reconnecting: bool,
    /// Last-seen peers by client ID, used to diff join/leave/rename events.
    known_peers: HashMap<u64, (String, Color)>,
    /// Bounded chat-like presence and activity feed for the Collab panel.
    pub(super) activity: VecDeque<ActivityEntry>,
    /// Last score body evaluated by the room (locally published or received
    /// from a peer), used to let local resume play without re-broadcasting.
    pub(super) last_room_source: Option<String>,
}

enum SceneSync {
    /// The editor owns its text and undo until the first snapshot arrives.
    Joining { start: Revision, copy_link: bool },
    /// Only revisions newer than the last one sent need to reach the room.
    Bound { pushed: Option<Revision> },
}

impl SharedScene {
    fn new(session: Box<dyn Session>, server: &CollabServerPref, sync: SceneSync) -> Self {
        let mut known_peers = HashMap::new();
        for peer in session.peers() {
            if !peer.name.trim().is_empty() {
                known_peers.insert(
                    peer.client,
                    (
                        peer.name.clone(),
                        hex_colour(&peer.colour).unwrap_or(Color::Cyan),
                    ),
                );
            }
        }
        let was_connected = *session.status() == CollabStatus::Connected;
        let in_reconnecting = matches!(session.status(), CollabStatus::Reconnecting(_));
        Self {
            session,
            server: server.display_name().to_owned(),
            dialect: server.dialect,
            panel: Some(CollabPanel::default()),
            invite_visible: false,
            sync,
            heard: None,
            heard_from_self: false,
            played: None,
            caret: None,
            was_connected,
            in_reconnecting,
            known_peers,
            activity: VecDeque::new(),
            last_room_source: None,
        }
    }

    fn displayed_link(&self) -> &str {
        if self.session.server_evaluates() && !self.invite_visible {
            "Invitation hidden · click to reveal"
        } else {
            self.session.link()
        }
    }

    fn log_label(&self) -> &str {
        if self.session.server_evaluates() {
            "LAN session"
        } else {
            self.session.link()
        }
    }

    fn poll(&mut self) -> Vec<CollabEvent> {
        let mut events = self.session.poll();
        // The first read can include edits after the snapshot. Reconcile local
        // typing with the room at the end of that read.
        if matches!(self.sync, SceneSync::Joining { .. })
            && events
                .iter()
                .any(|event| matches!(event, CollabEvent::Edits(_)))
            && let Some(CollabEvent::Joined { text, .. }) = events
                .iter_mut()
                .find(|event| matches!(event, CollabEvent::Joined { .. }))
        {
            self.session.text().clone_into(text);
            events.retain(|event| !matches!(event, CollabEvent::Edits(_)));
        }
        events
    }

    pub(super) fn push_activity(&mut self, entry: ActivityEntry) {
        if self.activity.len() >= MAX_ACTIVITY_ENTRIES {
            self.activity.pop_front();
        }
        self.activity.push_back(entry);
    }

    fn peer_colour(&self, user: &str) -> Option<Color> {
        let (me, my_colour) = self.session.me();
        if me == user {
            return hex_colour(my_colour);
        }
        self.session
            .peers()
            .iter()
            .find(|peer| peer.name == user)
            .and_then(|peer| hex_colour(&peer.colour))
            .or_else(|| {
                self.known_peers
                    .values()
                    .find(|(name, _)| name == user)
                    .map(|(_, colour)| *colour)
            })
    }

    /// Diff current `session.peers()` against `known_peers` and log every
    /// join, leave, and rename in deterministic client-ID order.
    fn sync_peer_activity(&mut self) {
        let stamp = current_hhmm();
        let current_peers: Vec<(u64, String, Color)> = self
            .session
            .peers()
            .iter()
            .filter(|peer| !peer.name.trim().is_empty())
            .map(|peer| {
                (
                    peer.client,
                    peer.name.clone(),
                    hex_colour(&peer.colour).unwrap_or(Color::Cyan),
                )
            })
            .collect();
        let current_ids: HashSet<u64> = current_peers.iter().map(|(id, _, _)| *id).collect();

        // Detect leaves in deterministic client order.
        let mut left: Vec<(u64, String, Color)> = self
            .known_peers
            .iter()
            .filter(|(client, _)| !current_ids.contains(client))
            .map(|(&client, (name, colour))| (client, name.clone(), *colour))
            .collect();
        left.sort_by_key(|(client, _, _)| *client);
        for (client, name, colour) in left {
            self.known_peers.remove(&client);
            self.push_activity(ActivityEntry {
                stamp: stamp.clone(),
                icon: "○",
                colour: Some(colour),
                text: format!("{name} left"),
            });
        }

        // Detect joins and renames in deterministic client order.
        let mut sorted = current_peers;
        sorted.sort_by_key(|(client, _, _)| *client);
        for (client, name, colour) in sorted {
            match self.known_peers.get(&client) {
                None => {
                    self.known_peers.insert(client, (name.clone(), colour));
                    self.push_activity(ActivityEntry {
                        stamp: stamp.clone(),
                        icon: "●",
                        colour: Some(colour),
                        text: format!("{name} joined"),
                    });
                }
                Some((old_name, _)) if old_name != &name => {
                    let old_name = old_name.clone();
                    self.known_peers.insert(client, (name.clone(), colour));
                    self.push_activity(ActivityEntry {
                        stamp: stamp.clone(),
                        icon: "·",
                        colour: Some(colour),
                        text: format!("{old_name} is now {name}"),
                    });
                }
                Some(_) => {
                    self.known_peers.insert(client, (name, colour));
                }
            }
        }
    }
}

/// What the name prompt joins once a name is confirmed.
#[derive(Clone, Debug)]
pub(super) enum PendingSession {
    /// A room name or link someone gave.
    Join {
        server: CollabServerPref,
        room: String,
    },
    /// A new room this Studio starts, in the language of the scene it was
    /// started from.
    New {
        server: CollabServerPref,
        room: String,
        language: Language,
    },
}

/// In-progress Settings > Collab add-server wizard state.
#[derive(Clone, Debug)]
pub(super) struct PendingCollabServerDraft {
    pub platform: String,
    pub name: Option<String>,
    pub server: Option<String>,
}

/// Validate a collaboration server display name for Settings > Collab.
pub(super) fn validate_collab_server_name(raw: &str) -> Result<String, String> {
    let name = raw.trim();
    if name.is_empty() {
        return Err(format!(
            "type a server name (e.g. {DEFAULT_COLLAB_SERVER_NAME}, Studio)"
        ));
    }
    if name.chars().count() > MAX_NAME_CHARS || name.chars().any(char::is_control) {
        return Err(format!(
            "a server name is at most {MAX_NAME_CHARS} characters, on one line"
        ));
    }
    Ok(name.to_owned())
}

/// Validate a collaboration server URL for Settings > Collab.
pub(super) fn validate_collab_server_url(raw: &str) -> Result<String, String> {
    let text = raw.trim().trim_end_matches('/');
    if text.is_empty() {
        return Err(format!(
            "type a server address (e.g. {DEFAULT_COLLAB_SERVER_URL})"
        ));
    }
    if text.chars().any(char::is_whitespace) {
        return Err("a server address cannot contain spaces".into());
    }
    let Some((scheme, rest)) = text.split_once("://") else {
        return Err("a server address starts with wss://, ws://, https:// or http://".into());
    };
    if !matches!(
        scheme.to_ascii_lowercase().as_str(),
        "wss" | "ws" | "https" | "http"
    ) || rest.is_empty()
    {
        return Err("a server address starts with wss://, ws://, https:// or http://".into());
    }
    Ok(text.to_owned())
}

impl App {
    /// Whether at least one collaboration server is configured.
    pub(super) fn has_collab_servers(&self) -> bool {
        !self.prefs.collab_servers().is_empty()
    }

    /// When exactly one collaboration server is configured, borrow its display
    /// name for the Scene menu heading (`Collab (<name>)`).
    pub(super) fn single_collab_server_name(&self) -> Option<&str> {
        self.prefs.single_collab_server_name()
    }

    /// Snapshot for the Settings > Collaboration tab.
    pub(super) fn collab_settings_page(&self) -> crate::settings::CollabPage {
        let servers = self
            .prefs
            .collab_servers()
            .into_iter()
            .map(|entry| crate::settings::CollabServerRow {
                name: entry.display_name().to_owned(),
                platform: crate::collab::platform(&entry.platform).name().to_owned(),
                server: entry.server,
                dialect: entry.dialect,
            })
            .collect();
        crate::settings::CollabPage {
            display_name: self.prefs.collab_name.clone(),
            servers,
        }
    }

    /// Save a new display name from Settings > Collaboration.
    pub(super) fn set_collab_display_name(&mut self, raw: &str) -> Result<(), String> {
        let name = raw.trim();
        if name.is_empty() {
            self.clear_collab_display_name();
            return Ok(());
        }
        if name.chars().count() > MAX_NAME_CHARS || name.chars().any(char::is_control) {
            return Err(format!(
                "a name is at most {MAX_NAME_CHARS} characters, on one line"
            ));
        }
        self.prefs.collab_name = Some(name.to_owned());
        self.save_prefs_soon();
        self.status = format!("collaboration display name: {name}");
        self.dirty_frame = true;
        Ok(())
    }

    /// Clear the saved collaboration display name.
    pub(super) fn clear_collab_display_name(&mut self) {
        if self.prefs.collab_name.take().is_some() {
            self.save_prefs_soon();
            self.status = "collaboration display name cleared".into();
        } else {
            self.status = "collaboration display name is not set".into();
        }
        self.dirty_frame = true;
    }

    /// Begin adding a server entry from Settings > Collab.
    /// Auto-selects the sole platform when only one is built in; opens a
    /// platform picker when multiple platforms exist.
    pub(super) fn start_add_collab_server(&mut self) {
        let platforms = crate::collab::PLATFORMS;
        if platforms.len() <= 1 {
            let platform = platforms[0];
            self.pending_collab_draft = Some(PendingCollabServerDraft {
                platform: platform.id().to_owned(),
                name: None,
                server: None,
            });
            self.open_set_prompt(SetPrompt::AddCollabServerName);
        } else {
            self.open_set_prompt(SetPrompt::PickCollabPlatform);
        }
    }

    /// Continue adding a server after choosing a platform from `PickCollabPlatform`.
    pub(super) fn choose_collab_platform_for_add(&mut self, platform_id: &str) {
        let platform = crate::collab::platform(platform_id);
        self.pending_collab_draft = Some(PendingCollabServerDraft {
            platform: platform.id().to_owned(),
            name: None,
            server: None,
        });
        self.open_set_prompt(SetPrompt::AddCollabServerName);
    }

    /// Step 2 of add wizard: validate the server name and move to the URL step.
    pub(super) fn submit_add_collab_server_name(&mut self, raw: &str) -> Result<(), String> {
        let name = validate_collab_server_name(raw)?;
        if self.prefs.collab_server_name_taken(&name, None) {
            return Err(format!("a server named \"{name}\" already exists"));
        }
        let draft = self
            .pending_collab_draft
            .get_or_insert_with(|| PendingCollabServerDraft {
                platform: crate::collab::PLATFORMS[0].id().to_owned(),
                name: None,
                server: None,
            });
        draft.name = Some(name);
        self.open_set_prompt(SetPrompt::AddCollabServerUrl);
        Ok(())
    }

    /// Step 3 of add wizard: validate the URL and move to the subset picker.
    pub(super) fn submit_add_collab_server_url(&mut self, raw: &str) -> Result<(), String> {
        let server = validate_collab_server_url(raw)?;
        let platform_id = self
            .pending_collab_draft
            .as_ref()
            .map(|draft| draft.platform.as_str())
            .unwrap_or_else(|| crate::collab::PLATFORMS[0].id());
        if platform_id == "lan" {
            crate::collab::validate_lan_address(&server)?;
        }
        if self
            .prefs
            .collab_server_url_taken(platform_id, &server, None)
        {
            return Err("a server with this URL already exists".into());
        }
        let draft = self
            .pending_collab_draft
            .get_or_insert_with(|| PendingCollabServerDraft {
                platform: crate::collab::PLATFORMS[0].id().to_owned(),
                name: None,
                server: None,
            });
        draft.server = Some(server);
        self.open_set_prompt(SetPrompt::AddCollabServerDialect);
        Ok(())
    }

    /// Step 4 of add wizard: finalize the new server with the chosen subset.
    pub(super) fn finish_add_collab_server_dialect(
        &mut self,
        dialect: CollabDialect,
    ) -> Result<(), String> {
        let Some(draft) = self.pending_collab_draft.take() else {
            return Err("no pending server to add".into());
        };
        let platform = crate::collab::platform(&draft.platform);
        let name = draft
            .name
            .unwrap_or_else(|| DEFAULT_COLLAB_SERVER_NAME.to_owned());
        let server = draft
            .server
            .unwrap_or_else(|| DEFAULT_COLLAB_SERVER_URL.to_owned());
        self.add_collab_server_entry(&name, platform.id(), &server, dialect)
    }

    /// Validate and append a new collaboration server entry.
    pub(super) fn add_collab_server_entry(
        &mut self,
        raw_name: &str,
        platform_id: &str,
        raw_url: &str,
        dialect: CollabDialect,
    ) -> Result<(), String> {
        let name = validate_collab_server_name(raw_name)?;
        let server = validate_collab_server_url(raw_url)?;
        let platform = crate::collab::platform(platform_id);
        if platform.id() == "lan" {
            crate::collab::validate_lan_address(&server)?;
        }
        if self.prefs.collab_server_name_taken(&name, None) {
            return Err(format!("a server named \"{name}\" already exists"));
        }
        if self
            .prefs
            .collab_server_url_taken(platform.id(), &server, None)
        {
            return Err("a server with this URL already exists".into());
        }
        self.prefs.add_collab_server(CollabServerPref {
            name: name.clone(),
            platform: platform.id().to_owned(),
            server: server.clone(),
            dialect,
        });
        self.save_prefs_soon();
        self.status = format!("added {name} ({server}, {})", dialect.label());
        self.dirty_frame = true;
        Ok(())
    }

    /// Finish renaming server entry `index`.
    pub(super) fn finish_rename_collab_server(
        &mut self,
        index: usize,
        raw: &str,
    ) -> Result<(), String> {
        let name = validate_collab_server_name(raw)?;
        if self.prefs.collab_server_name_taken(&name, Some(index)) {
            return Err(format!("a server named \"{name}\" already exists"));
        }
        if self.prefs.rename_collab_server(index, name.clone()) {
            self.save_prefs_soon();
            self.status = format!("renamed collaboration server to {name}");
            self.dirty_frame = true;
        }
        Ok(())
    }

    /// Finish editing server entry `index`'s URL.
    pub(super) fn finish_edit_collab_server(
        &mut self,
        index: usize,
        raw: &str,
    ) -> Result<(), String> {
        let server = validate_collab_server_url(raw)?;
        let platform = self
            .prefs
            .collab_servers()
            .get(index)
            .map(|entry| entry.platform.clone())
            .unwrap_or_else(|| crate::collab::PLATFORMS[0].id().to_owned());
        if platform == "lan" {
            crate::collab::validate_lan_address(&server)?;
        }
        if self
            .prefs
            .collab_server_url_taken(&platform, &server, Some(index))
        {
            return Err("a server with this URL already exists".into());
        }
        if self.prefs.edit_collab_server(index, server.clone()) {
            self.save_prefs_soon();
            self.status = format!("updated collaboration server to {server}");
            self.dirty_frame = true;
        }
        Ok(())
    }

    /// Toggle server `index`'s subset (`strudel` <-> `rustel`).
    pub(super) fn toggle_collab_server_dialect(&mut self, index: usize) {
        if let Some(dialect) = self.prefs.toggle_collab_server_dialect(index) {
            self.save_prefs_soon();
            self.status = format!("server subset: {}", dialect.label());
            self.dirty_frame = true;
        }
    }

    /// Remove server `index` from Settings > Collaboration (down to 0 entries).
    pub(super) fn remove_collab_server(&mut self, index: usize) {
        if let Some(gone) = self.prefs.remove_collab_server(index) {
            self.save_prefs_soon();
            self.status = format!("removed {} ({})", gone.server, gone.dialect.label());
            self.dirty_frame = true;
        }
    }

    /// Restore the built-in default collaboration servers.
    pub(super) fn reset_collab_servers(&mut self) {
        self.prefs.reset_collab_servers();
        self.save_prefs_soon();
        self.status =
            format!("collaboration servers reset to defaults ({DEFAULT_COLLAB_SERVER_NAME})");
        self.dirty_frame = true;
    }

    /// Centralized capability policy for `scene_id`.
    pub(super) fn scene_capabilities(&self, scene_id: SceneId) -> crate::collab::SceneCapabilities {
        match self.collab_sessions.get(&scene_id) {
            Some(shared) => crate::collab::SceneCapabilities::for_room(shared.dialect),
            None => crate::collab::SceneCapabilities::FULL,
        }
    }

    /// Centralized capability policy for the active scene.
    pub(super) fn current_scene_capabilities(&self) -> crate::collab::SceneCapabilities {
        self.scene_capabilities(self.scenes.current().id)
    }

    /// Whether the active scene is enforcing Web-Strudel compatibility.
    pub(super) fn is_current_web_strudel_compat(&self) -> bool {
        self.current_scene_capabilities().web_strudel_subset
    }

    /// Whether `scene` is enforcing Web-Strudel compatibility.
    pub(super) fn scene_is_web_strudel_compat(&self, scene: &super::super::scenes::Scene) -> bool {
        self.scene_capabilities(scene.id).web_strudel_subset
    }

    /// Whose text an evaluation of `scene` runs, a snippet previewed over
    /// its score included: the composite carries the scene's text.
    pub(super) fn origin_for(&self, scene: SceneId) -> rustel_runtime::ScoreOrigin {
        self.scene_capabilities(scene).origin
    }

    /// Whether the Session Details panel is visible right now: only outside zen,
    /// while the active scene is in a shared session and its panel is open.
    pub(super) fn collab_panel_visible(&self) -> bool {
        !self.ui_settings.zen
            && self
                .collab_sessions
                .get(&self.scenes.current().id)
                .is_some_and(|shared| shared.panel.is_some())
    }

    /// Hide the active scene's Session Details panel, returning whether it was open.
    pub(super) fn hide_current_collab_panel(&mut self) -> bool {
        let id = self.scenes.current().id;
        self.collab_sessions
            .get_mut(&id)
            .is_some_and(|shared| shared.panel.take().is_some())
    }

    /// Snapshot of the active scene's shared session for rendering and hit-testing.
    pub(super) fn collab_panel_data(&self) -> Option<CollabPanelData<'_>> {
        let shared = self.collab_sessions.get(&self.scenes.current().id)?;
        Some(Self::collab_panel_data_for(shared))
    }

    /// Borrow both the active scene's open panel state and its snapshot for rendering.
    pub(super) fn collab_panel_view_pair(&self) -> Option<(&CollabPanel, CollabPanelData<'_>)> {
        let shared = self.collab_sessions.get(&self.scenes.current().id)?;
        let panel = shared.panel.as_ref()?;
        Some((panel, Self::collab_panel_data_for(shared)))
    }

    fn collab_panel_data_for(shared: &SharedScene) -> CollabPanelData<'_> {
        let session = &shared.session;
        let (my_name, my_colour) = session.me();
        let mut people = vec![CollabPerson {
            name: my_name.to_owned(),
            colour: hex_colour(my_colour).unwrap_or(Color::Cyan),
            you: true,
        }];
        people.extend(session.peers().iter().map(|peer| CollabPerson {
            name: peer.name.clone(),
            colour: hex_colour(&peer.colour).unwrap_or(Color::Cyan),
            you: false,
        }));
        CollabPanelData {
            server: &shared.server,
            status: session.status(),
            link: shared.displayed_link(),
            dialect: shared.dialect,
            details: session.details(),
            people,
            activity: &shared.activity,
        }
    }

    /// Toggle the Session Details panel while the active scene is in a shared session.
    pub(super) fn toggle_collab_panel(&mut self) {
        let id = self.scenes.current().id;
        let Some(is_open) = self
            .collab_sessions
            .get(&id)
            .map(|shared| shared.panel.is_some())
        else {
            self.say_not_in_session();
            return;
        };
        if is_open {
            self.close_panel(PanelKind::Collab);
            return;
        }
        if self.ui_settings.zen {
            self.status = "collab panel: leave zen for the docked collab panel".into();
            self.dirty_frame = true;
            return;
        }
        if let Some(shared) = self.collab_sessions.get_mut(&id) {
            shared.panel = Some(CollabPanel::default());
        }
        self.invalidate_maps();
        self.focus_panel(PanelKind::Collab);
        self.status = "collab panel opened · ↑/↓ action · Enter runs · Esc closes".into();
        self.dirty_frame = true;
    }

    /// Run one quick action from the Collab panel.
    fn run_collab_action(&mut self, action: CollabAction) {
        match action {
            CollabAction::CopyLink => self.copy_session_link(),
            CollabAction::CopySessionName => self.copy_collab_session_name(),
            CollabAction::LeaveSession => self.request_leave_collab_session(),
        }
    }

    /// Keyboard handler for the focused Session Details panel.
    pub(super) fn handle_collab_panel_key(&mut self, code: KeyCode) -> bool {
        if !self.collab_panel_visible() || self.regions.collab.is_empty() {
            self.focus = Focus::Editor;
            return false;
        }
        let max_scroll = self
            .collab_panel_data()
            .map_or(0, |data| max_activity_scroll(self.regions.collab, &data));
        let id = self.scenes.current().id;
        let Some(panel) = self
            .collab_sessions
            .get_mut(&id)
            .and_then(|shared| shared.panel.as_mut())
        else {
            return false;
        };
        match code {
            KeyCode::Up => panel.move_action(-1),
            KeyCode::Down => panel.move_action(1),
            KeyCode::Enter => {
                let action = panel.selected_action();
                self.run_collab_action(action);
                return true;
            }
            KeyCode::PageUp => panel.scroll_activity(5, max_scroll),
            KeyCode::PageDown => panel.scroll_activity(-5, max_scroll),
            KeyCode::Home => panel.jump_activity_top(max_scroll),
            KeyCode::End => panel.jump_activity_bottom(),
            KeyCode::Esc => {
                self.close_panel(PanelKind::Collab);
                return true;
            }
            _ => return false,
        }
        self.dirty_frame = true;
        true
    }

    /// Left-click handler for the docked Session Details panel.
    pub(super) fn press_collab_panel(&mut self, x: u16, y: u16) -> bool {
        let area = self.regions.collab;
        if !self.collab_panel_visible() || !within(area, x, y) {
            return false;
        }
        let hit = self.collab_panel_data().map(|data| {
            (
                close_at(area, &data, x, y),
                link_at(area, &data, x, y),
                action_at(area, &data, x, y),
            )
        });
        let Some((closed, clicked_link, action)) = hit else {
            return false;
        };
        if closed {
            self.close_panel(PanelKind::Collab);
            self.pointer = Some(Pointer::Panel);
            return true;
        }
        self.focus_panel(PanelKind::Collab);
        self.pointer = Some(Pointer::Panel);
        if clicked_link {
            self.open_session_page();
        } else if let Some(action) = action {
            let id = self.scenes.current().id;
            if let Some(panel) = self
                .collab_sessions
                .get_mut(&id)
                .and_then(|shared| shared.panel.as_mut())
            {
                panel.select_action(action);
            }
            self.run_collab_action(action);
        }
        self.dirty_frame = true;
        true
    }

    /// Mouse wheel handler over the Session Details panel: scrolls the activity feed.
    pub(super) fn wheel_collab_panel(&mut self, x: u16, y: u16, direction: f32) -> bool {
        let area = self.regions.collab;
        if !self.collab_panel_visible() || !within(area, x, y) {
            return false;
        }
        let max_scroll = self
            .collab_panel_data()
            .map_or(0, |data| max_activity_scroll(area, &data));
        let id = self.scenes.current().id;
        let Some(panel) = self
            .collab_sessions
            .get_mut(&id)
            .and_then(|shared| shared.panel.as_mut())
        else {
            return false;
        };
        // Positive direction is wheel up (older entries).
        panel.scroll_activity(if direction > 0.0 { 3 } else { -3 }, max_scroll);
        self.dirty_frame = true;
        true
    }

    /// Whether the active `.strudel` scene uses any Rustel-only feature
    /// (causing the top-right dialect pill to display `rustel` instead of `strudel`).
    pub(super) fn current_scene_uses_rustel_dialect(&self) -> bool {
        let scene = self.scenes.current();
        if !scene.is_score() || scene.language() != Language::Strudel {
            return false;
        }
        let revision = scene.editor.revision();
        if let Some((id, at, rustel)) = self.dialect.get()
            && id == scene.id
            && at == revision
        {
            return rustel;
        }
        let rustel = rustel_runtime::lint::uses_rustel_only_features(
            &scene.editor.source(),
            Language::Strudel,
        );
        self.dialect.set(Some((scene.id, revision, rustel)));
        rustel
    }

    /// The scene strip's badge for a scene in a session.
    pub(super) fn collab_chip_for(&self, id: SceneId) -> Option<CollabChip> {
        let shared = self.collab_sessions.get(&id)?;
        Some(CollabChip {
            people: shared.session.peers().len() + 1,
            connected: *shared.session.status() == CollabStatus::Connected,
        })
    }

    /// The header's short tag for the active scene's session. Who is in it
    /// is the session panel's to list.
    pub(super) fn current_collab_header_label(&self) -> Option<String> {
        let shared = self.collab_sessions.get(&self.scenes.current().id)?;
        let platform = &shared.server;
        Some(match shared.session.status() {
            CollabStatus::Connecting => format!("{platform} · connecting…"),
            CollabStatus::Connected => {
                let count = shared.session.peers().len() + 1;
                let noun = if count == 1 { "person" } else { "people" };
                format!("{platform} · {count} {noun}")
            }
            CollabStatus::Reconnecting(_) => format!("{platform} · reconnecting…"),
        })
    }

    /// The carets in a scene's session for the editor: this person's own name
    /// first so a moving peer never pushes the local badge sideways, followed
    /// by the other participants.
    pub(super) fn peer_marks_for(&self, scene: SceneId) -> Vec<PeerMark> {
        let Some(shared) = self.collab_sessions.get(&scene) else {
            return Vec::new();
        };
        let mut marks = Vec::with_capacity(shared.session.peers().len() + 1);
        if shared.session.is_joined()
            && let Some(own) = self.scenes.get(scene)
        {
            let (name, colour) = shared.session.me();
            let selection = own.editor.primary_selection();
            marks.push(PeerMark {
                name: name.to_owned(),
                colour: hex_colour(colour).unwrap_or(Color::Cyan),
                anchor: selection.anchor.0,
                head: selection.head.0,
                own: true,
            });
        }
        marks.extend(shared.session.peers().iter().filter_map(|peer| {
            let (anchor, head) = peer.caret?;
            Some(PeerMark {
                name: peer.name.clone(),
                colour: hex_colour(&peer.colour).unwrap_or(Color::Cyan),
                anchor,
                head,
                own: false,
            })
        }));
        marks
    }

    /// The room of the score selected in the set panel, for its details.
    pub(super) fn set_panel_room(&self) -> Option<crate::set_panel::RoomDetails> {
        let id = self.set_panel.as_ref()?.selected_file()?.open?;
        let shared = self.collab_sessions.get(&id)?;
        let session = &shared.session;
        let mut summary = vec![shared.server.clone()];
        summary.push(match session.status() {
            CollabStatus::Connecting => "connecting…".to_owned(),
            CollabStatus::Connected => "connected".to_owned(),
            CollabStatus::Reconnecting(_) => "reconnecting…".to_owned(),
        });
        summary.extend(
            session
                .details()
                .into_iter()
                .map(|(label, value)| format!("{label} {value}")),
        );
        let person = |name: &str, colour: &str, you: bool| crate::set_panel::RoomPerson {
            name: name.to_owned(),
            colour: hex_colour(colour).unwrap_or(Color::Cyan),
            you,
        };
        let (name, colour) = session.me();
        let mut people = vec![person(name, colour, true)];
        people.extend(
            session
                .peers()
                .iter()
                .map(|peer| person(&peer.name, &peer.colour, false)),
        );
        Some(crate::set_panel::RoomDetails {
            summary: summary.join(" · "),
            link: shared.displayed_link().to_owned(),
            people,
        })
    }

    /// Synchronize the open Reference / Autocomplete panel with the active
    /// scene's capabilities (Web-Strudel compat and room sample imports).
    pub(super) fn sync_reference_compat(&mut self) {
        let caps = self.current_scene_capabilities();
        let room_imports = caps.in_room.then(|| {
            rustel_runtime::sounds::samples_imports(&self.scenes.current().editor.source())
        });
        if let Some(panel) = self.reference_panel.as_mut() {
            let mut changed = false;
            if panel.web_strudel_compat != caps.web_strudel_subset {
                panel.set_web_strudel_compat(caps.web_strudel_subset);
                changed = true;
            }
            if panel.room_imports != room_imports {
                panel.set_room(room_imports);
                changed = true;
            }
            if changed {
                panel.refresh(&self.reference);
            }
        }
    }

    /// Start a session of one's own: picks the configured server (0 -> refused,
    /// 1 -> auto-selected, 2+ -> picker) and then asks for display name.
    pub(super) fn new_collab_session(&mut self) {
        let servers = self.prefs.collab_servers();
        match servers.as_slice() {
            [] => {
                self.status =
                    "no collaboration servers configured - add one in Settings > Collaboration"
                        .into();
                self.dirty_frame = true;
            }
            [only] => self.host_collab_on_server(only.clone()),
            _ => self.open_set_prompt(SetPrompt::PickCollabServer(CollabPickIntent::Host)),
        }
    }

    /// Begin joining an existing session: picks the configured server (0 -> allow
    /// pasting a direct LAN invitation link, 1 -> auto-selected, 2+ -> picker)
    /// and then asks for the room or URL.
    pub(super) fn start_join_collab_session(&mut self) {
        let servers = self.prefs.collab_servers();
        match servers.as_slice() {
            [] => {
                self.pending_collab_server = None;
                self.open_set_prompt(SetPrompt::JoinCollab);
            }
            [only] => {
                self.pending_collab_server = Some(only.clone());
                self.open_set_prompt(SetPrompt::JoinCollab);
            }
            _ => self.open_set_prompt(SetPrompt::PickCollabServer(CollabPickIntent::Join)),
        }
    }

    /// Handle a selection from `SetPrompt::PickCollabServer`.
    pub(super) fn choose_collab_server_for_session(
        &mut self,
        intent: CollabPickIntent,
        index: usize,
    ) {
        let servers = self.prefs.collab_servers();
        let Some(server) = servers.get(index).cloned() else {
            self.close_set_prompt();
            return;
        };
        match intent {
            CollabPickIntent::Host => self.host_collab_on_server(server),
            CollabPickIntent::Join => {
                self.pending_collab_server = Some(server);
                self.open_set_prompt(SetPrompt::JoinCollab);
            }
        }
    }

    fn host_collab_on_server(&mut self, server: CollabServerPref) {
        let platform = crate::collab::platform(&server.platform);
        let language = self.scenes.current().language();
        if let Err(reason) = platform.plays(language) {
            self.close_set_prompt();
            self.status = reason;
            self.dirty_frame = true;
            return;
        }
        let room = platform.new_room();
        self.pending_session = Some(PendingSession::New {
            server,
            room,
            language,
        });
        self.open_set_prompt(SetPrompt::CollabName);
    }

    /// The room is named from `--join` on the command line: allow falling back
    /// to the default server even if the saved server list is empty.
    pub(super) fn ask_collab_name_from_cli(&mut self, raw: &str) -> Result<(), String> {
        let server = self
            .prefs
            .collab_servers()
            .into_iter()
            .next()
            .unwrap_or_else(default_collab_server);
        self.pending_collab_server = Some(server);
        self.ask_collab_name(raw)
    }

    /// The room is named: ask who is joining. The name asked last time is
    /// offered, and Enter takes it.
    pub(super) fn ask_collab_name(&mut self, raw: &str) -> Result<(), String> {
        let raw = raw.trim();
        if raw.is_empty() {
            return Err("type a session name or link".into());
        }
        // A LAN invitation carries the host address and protocol. It works
        // even if the guest has never created any collaboration server entry.
        let server = if crate::collab::is_lan_invitation(raw) {
            CollabServerPref {
                name: "LAN (Troop)".into(),
                platform: "lan".into(),
                server: "http://0.0.0.0:57890".into(),
                dialect: CollabDialect::Rustel,
            }
        } else {
            match self.pending_collab_server.clone() {
                Some(server) => server,
                None => self
                    .prefs
                    .collab_servers()
                    .into_iter()
                    .next()
                    .ok_or_else(|| {
                        "no collaboration servers configured - add one in Settings > Collaboration"
                            .to_owned()
                    })?,
            }
        };
        // Checked here, where the room can still be retyped.
        crate::collab::platform(&server.platform).check(&server.server, raw)?;
        self.pending_session = Some(PendingSession::Join {
            server,
            room: raw.to_owned(),
        });
        self.pending_collab_server = None;
        self.open_set_prompt(SetPrompt::CollabName);
        Ok(())
    }

    /// The name is confirmed: remember it for next time and join.
    pub(super) fn join_collab_as(&mut self, name: &str) -> Result<(), String> {
        let name = name.trim();
        if name.is_empty() {
            return Err("type the name the others see on your caret".into());
        }
        if name.chars().count() > MAX_NAME_CHARS || name.chars().any(char::is_control) {
            return Err(format!(
                "a name is at most {MAX_NAME_CHARS} characters, on one line"
            ));
        }
        let pending = self
            .pending_session
            .clone()
            .ok_or_else(|| "no session to join - pick Join again".to_owned())?;
        let (server, room, language) = match pending {
            PendingSession::Join { server, room } => (server, room, None),
            PendingSession::New {
                server,
                room,
                language,
            } => (server, room, Some(language)),
        };
        self.join_collab(&server, &room, language, name.to_owned())?;
        self.pending_session = None;
        if self.prefs.collab_name.as_deref() != Some(name) {
            self.prefs.collab_name = Some(name.to_owned());
            self.save_prefs_soon();
        }
        if language.is_some() {
            let id = self.scenes.current().id;
            if let Some(shared) = self.collab_sessions.get_mut(&id) {
                match &mut shared.sync {
                    SceneSync::Joining { copy_link, .. } => *copy_link = true,
                    SceneSync::Bound { .. } => self.copy_session_link(),
                }
            }
        }
        Ok(())
    }

    /// Join a room, by name or link, as `name` on `server`. A new room
    /// starts in `language`. A room joined plays the language its pane
    /// names, which the scene takes when the text arrives.
    fn join_collab(
        &mut self,
        server: &CollabServerPref,
        room: &str,
        language: Option<Language>,
        name: String,
    ) -> Result<(), String> {
        let platform = crate::collab::platform(&server.platform);
        // The session's text replaces the scene's, so only a clean, empty
        // scene is reused. Anything else gets a new scene.
        let reuse_current = {
            let current = self.scenes.current();
            current.is_score()
                && language.is_none_or(|language| current.language() == language)
                && !current.dirty
                && current.editor.source().trim().is_empty()
                && !self.collab_sessions.contains_key(&current.id)
        };
        if !reuse_current && self.scenes.score_count() >= super::super::scenes::MAX_SCENES {
            return Err(format!(
                "the set already has {} scenes - close one to join a session",
                super::super::scenes::MAX_SCENES
            ));
        }
        let start = language.map(|language| crate::collab::NewSession {
            language,
            subset: server.dialect,
        });
        let session = platform.join(&server.server, room, start, name)?;
        if !reuse_current {
            let before = self.scenes.current().id;
            self.new_scene(false);
            // The room's text replaces the scene's: never another scene's.
            if self.scenes.current().id == before {
                session.leave();
                return Err(format!(
                    "could not open a scene for the shared session: {}",
                    self.status
                ));
            }
            if let Some(language) = language
                && self.scenes.current().language() != language
            {
                self.set_scene_language(language);
            }
        }
        let scene_id = self.scenes.current().id;
        let link = if session.server_evaluates() {
            "LAN session".to_owned()
        } else {
            session.link().to_owned()
        };
        self.attach_collab_session(scene_id, session, server);
        self.log.push(
            LogLevel::Info,
            "session",
            format!("joining {} {link}", server.display_name()),
        );
        self.status = format!("joining {link}");
        self.dirty_frame = true;
        Ok(())
    }

    /// What the server of a session is called here: the saved entry whose
    /// host the session's link names, else that host. A link can lead to a
    /// server other than the entry it was joined through.
    fn server_label(&self, link: &str, joined_through: &CollabServerPref) -> String {
        let host = |address: &str| {
            let url = url::Url::parse(address).ok()?;
            let host = url.host_str()?;
            Some(match url.port() {
                Some(port) => format!("{host}:{port}"),
                None => host.to_owned(),
            })
        };
        let Some(link_host) = host(link) else {
            return joined_through.display_name().to_owned();
        };
        if host(&joined_through.server).as_deref() == Some(link_host.as_str()) {
            return joined_through.display_name().to_owned();
        }
        self.prefs
            .collab_servers()
            .iter()
            .find(|entry| host(&entry.server).as_deref() == Some(link_host.as_str()))
            .map_or(link_host, |entry| entry.display_name().to_owned())
    }

    /// Attach a `Session` on `server` to `scene_id`, apply the server's
    /// dialect subset, and automatically open the Session Details panel.
    pub(super) fn attach_collab_session(
        &mut self,
        scene_id: SceneId,
        session: Box<dyn Session>,
        server: &CollabServerPref,
    ) {
        let Some(scene) = self.scenes.get_mut(scene_id) else {
            session.leave();
            return;
        };
        let sync = if session.is_joined() {
            scene.editor.share_history(true);
            SceneSync::Bound { pushed: None }
        } else {
            SceneSync::Joining {
                start: scene.editor.revision(),
                copy_link: false,
            }
        };
        let mut shared = SharedScene::new(session, server, sync);
        if !shared.session.server_evaluates() {
            shared.server = self.server_label(shared.session.link(), server);
        }
        if *shared.session.status() == CollabStatus::Connected {
            let text = format!("connected to {}", shared.server);
            shared.push_activity(ActivityEntry {
                stamp: current_hhmm(),
                icon: "●",
                colour: None,
                text,
            });
        }
        self.collab_sessions.insert(scene_id, shared);
        self.invalidate_maps();
        self.sync_reference_compat();
        self.lint_pending = true;
        self.last_edit_at = Instant::now();
    }

    /// Ask for confirmation before leaving the active scene's shared session.
    pub(super) fn request_leave_collab_session(&mut self) {
        let id = self.scenes.current().id;
        if !self.collab_sessions.contains_key(&id) {
            self.say_not_in_session();
            return;
        }
        self.open_set_prompt(SetPrompt::ConfirmLeaveCollab);
    }

    /// Leave the active scene's shared session cleanly while keeping the scene open.
    pub(super) fn leave_current_collab_session(&mut self) {
        let id = self.scenes.current().id;
        if !self.collab_sessions.contains_key(&id) {
            self.say_not_in_session();
            return;
        }
        let platform = self
            .collab_sessions
            .get(&id)
            .map_or_else(|| "shared".to_owned(), |shared| shared.server.clone());
        self.leave_collab_scene(id);
        self.status = format!("left the {platform} session");
        self.dirty_frame = true;
    }

    /// Take the scene `id` out of its session and keep it open as a score
    /// of its own.
    fn leave_collab_scene(&mut self, id: SceneId) {
        self.detach_collab_scene(id);
        if let Some(scene) = self.scenes.get_mut(id)
            && scene.editor.history_is_shared()
        {
            scene.editor.share_history(false);
        }
        self.sync_reference_compat();
        self.lint_pending = true;
        self.invalidate_maps();
        if id == self.scenes.current().id && self.focus == Focus::Panel(PanelKind::Collab) {
            self.focus = Focus::Editor;
        }
    }

    /// Whether closing the scene `id` must ask first: it leaves a room,
    /// which the others notice. The second close in a row confirms, and
    /// the room is left once the tab has really closed.
    pub(super) fn closing_leaves_session(&mut self, id: SceneId) -> bool {
        if !self.collab_sessions.contains_key(&id) || self.leave_answer == Some(id) {
            return false;
        }
        self.leave_armed = Some(id);
        let (platform, is_lan_host) = self
            .collab_sessions
            .get(&id)
            .map_or(("the", false), |shared| {
                (shared.server.as_str(), shared.session.is_lan_host())
            });
        self.status = if is_lan_host {
            format!(
                "{} again closes this tab and ends the {platform} session for everyone",
                self.keybinds.hint(BindAction::CloseScene)
            )
        } else {
            format!(
                "{} again closes this tab and leaves the {platform} session · the others keep playing",
                self.keybinds.hint(BindAction::CloseScene)
            )
        };
        self.dirty_frame = true;
        true
    }

    /// Open the active scene's session on the web, to watch it or share it.
    /// Without a desktop the link goes to the clipboard.
    pub(super) fn open_session_page(&mut self) {
        if let Some(shared) = self.collab_sessions.get_mut(&self.scenes.current().id)
            && shared.session.server_evaluates()
        {
            shared.invite_visible = !shared.invite_visible;
            self.status = if shared.invite_visible {
                "invitation revealed · click again to hide"
            } else {
                "invitation hidden"
            }
            .into();
            self.dirty_frame = true;
            return;
        }
        match self.current_session_link() {
            Some(link) if link.starts_with("http") => {
                self.reveal_target(RevealTarget::Url(link));
            }
            Some(_) => {
                self.status = "this session's server has no web page".into();
                self.dirty_frame = true;
            }
            None => self.say_not_in_session(),
        }
    }

    /// Put the active scene's session link on the clipboard, to send it.
    pub(super) fn copy_session_link(&mut self) {
        let Some(link) = self.current_session_link() else {
            self.say_not_in_session();
            return;
        };
        let private = self.in_lan_session();
        let (status, toast) = match self.clipboard.set_text(link.clone()) {
            Ok(()) if private => (
                "LAN invitation copied · share it privately".into(),
                "invitation copied".into(),
            ),
            Err(_) if private => (
                "could not copy invitation · click the hidden link to reveal it".into(),
                "could not copy invitation".into(),
            ),
            Ok(()) => (
                format!("copied {link} - send it to the others"),
                format!("copied {link}"),
            ),
            Err(error) => (
                format!("could not copy the link ({error}): {link}"),
                "could not copy link".into(),
            ),
        };
        self.status = status;
        self.toast(toast);
        self.dirty_frame = true;
    }

    /// Put the active scene's session room name on the clipboard.
    pub(super) fn copy_collab_session_name(&mut self) {
        if self.in_lan_session() {
            self.copy_session_link();
            return;
        }
        let Some(room) = self
            .collab_sessions
            .get(&self.scenes.current().id)
            .map(|shared| shared.session.room().to_owned())
        else {
            self.say_not_in_session();
            return;
        };
        let (status, toast) = match self.clipboard.set_text(room.clone()) {
            Ok(()) => (
                format!("copied session name: {room}"),
                format!("copied {room}"),
            ),
            Err(error) => (
                format!("could not copy session name ({error}): {room}"),
                "could not copy session name".into(),
            ),
        };
        self.status = status;
        self.toast(toast);
        self.dirty_frame = true;
    }

    fn current_session_link(&self) -> Option<String> {
        self.collab_sessions
            .get(&self.scenes.current().id)
            .map(|shared| shared.session.link().to_owned())
    }

    fn say_not_in_session(&mut self) {
        self.status = "this scene is not in a session".into();
        self.dirty_frame = true;
    }

    /// Leave the room of a scene that is gone or explicitly left.
    pub(super) fn detach_collab_scene(&mut self, id: SceneId) {
        if let Some(shared) = self.collab_sessions.remove(&id) {
            self.withdraw_deferred_update(id);
            let link = shared.log_label().to_owned();
            shared.session.leave();
            self.log
                .push(LogLevel::Info, "session", format!("left {link}"));
            if !self.collab_panel_visible() && self.focus == Focus::Panel(PanelKind::Collab) {
                self.focus = Focus::Editor;
            }
        }
    }

    /// A close that asked was answered with something else: say so, as a
    /// quit that was called off does.
    pub(super) fn call_off_leave(&mut self, asked: SceneId) {
        let still_open = self.scenes.get(asked).is_some();
        if self.leave_armed.is_none() && still_open && self.collab_sessions.contains_key(&asked) {
            self.status = "still in the shared session".into();
            self.dirty_frame = true;
        }
    }

    /// Send what this person did to the sessions, and apply what the others
    /// did. Called every frame. It never waits on the network.
    pub(super) fn pump_collab(&mut self) {
        if self.collab_sessions.is_empty() {
            return;
        }
        let ids: Vec<SceneId> = self.collab_sessions.keys().copied().collect();
        let mut changed = false;
        for id in ids {
            if self.scenes.get(id).is_none() {
                self.detach_collab_scene(id);
                continue;
            }
            self.send_local(id);
            let Some(shared) = self.collab_sessions.get_mut(&id) else {
                continue;
            };
            for event in shared.poll() {
                changed = true;
                self.take_collab_event(id, event);
            }
            self.play_heard_evaluation(id);
        }
        if changed {
            self.dirty_frame = true;
        }
    }

    /// This person's text, caret and undos, before anything remote lands:
    /// remote edits are placed in the text the session already has.
    fn send_local(&mut self, id: SceneId) {
        let (Some(scene), Some(shared)) =
            (self.scenes.get_mut(id), self.collab_sessions.get_mut(&id))
        else {
            return;
        };
        let SceneSync::Bound { pushed } = &mut shared.sync else {
            return;
        };
        let steps = scene.editor.take_shared_steps();
        let revision = scene.editor.revision();
        if *pushed != Some(revision) {
            shared.session.push_text(&scene.editor.source());
            *pushed = Some(revision);
        }
        let selection = scene.editor.primary_selection();
        let caret = (selection.anchor.0, selection.head.0);
        if shared.caret != Some(caret) {
            shared.caret = Some(caret);
            shared.session.push_caret(caret.0, caret.1);
        }
        let mut edits = Vec::new();
        for step in steps {
            let undone = match step {
                SharedStep::Undo => shared.session.undo(),
                SharedStep::Redo => shared.session.redo(),
            };
            edits.extend(undone.unwrap_or_default());
        }
        self.apply_room_edits(id, edits);
    }

    fn take_collab_event(&mut self, id: SceneId, event: CollabEvent) {
        let (link, platform) = match self.collab_sessions.get(&id) {
            // Owned: the event below changes the scene that holds them.
            Some(shared) => (shared.log_label().to_owned(), shared.server.clone()),
            None => return,
        };
        match event {
            CollabEvent::Status(CollabStatus::Connected) => {
                self.log
                    .push(LogLevel::Info, "session", format!("connected to {link}"));
                if let Some(shared) = self.collab_sessions.get_mut(&id) {
                    let reconnected = shared.in_reconnecting;
                    shared.in_reconnecting = false;
                    if !shared.was_connected {
                        shared.was_connected = true;
                        shared.push_activity(ActivityEntry {
                            stamp: current_hhmm(),
                            icon: "●",
                            colour: None,
                            text: format!("connected to {platform}"),
                        });
                    } else if reconnected {
                        shared.push_activity(ActivityEntry {
                            stamp: current_hhmm(),
                            icon: "●",
                            colour: None,
                            text: format!("reconnected to {platform}"),
                        });
                    }
                }
            }
            CollabEvent::Status(CollabStatus::Reconnecting(reason)) => {
                let reason = if self
                    .collab_sessions
                    .get(&id)
                    .is_some_and(|shared| shared.session.server_evaluates())
                {
                    "connection interrupted".to_owned()
                } else {
                    reason
                };
                self.log.push(
                    LogLevel::Warn,
                    "session",
                    format!("lost {link}: {reason} - reconnecting"),
                );
                if let Some(shared) = self.collab_sessions.get_mut(&id)
                    && !shared.in_reconnecting
                {
                    shared.in_reconnecting = true;
                    shared.push_activity(ActivityEntry {
                        stamp: current_hhmm(),
                        icon: "○",
                        colour: None,
                        text: "reconnecting…".into(),
                    });
                }
            }
            CollabEvent::Status(CollabStatus::Connecting) => {}
            CollabEvent::Notice(text) => {
                if let Some(shared) = self.collab_sessions.get_mut(&id) {
                    shared.push_activity(ActivityEntry {
                        stamp: current_hhmm(),
                        icon: "·",
                        colour: None,
                        text: text.clone(),
                    });
                }
                if self.scenes.current().id == id {
                    self.status = text;
                }
            }
            CollabEvent::Peers => {
                if let Some(shared) = self.collab_sessions.get_mut(&id) {
                    shared.sync_peer_activity();
                }
            }
            CollabEvent::Joined {
                text,
                language,
                subset,
            } => self.bind_room(id, &link, &text, language, subset),
            CollabEvent::Subset(subset) => self.apply_room_subset(id, subset, false),
            CollabEvent::Edits(edits) => self.apply_room_edits(id, edits),
            CollabEvent::Refused(reason) => {
                self.log
                    .push(LogLevel::Warn, "session", format!("left {link}: {reason}"));
                self.leave_collab_scene(id);
                self.status = reason;
            }
            CollabEvent::Stopped { user } => {
                if let Some(shared) = self.collab_sessions.get_mut(&id) {
                    shared.heard = None;
                    shared.push_activity(ActivityEntry {
                        stamp: current_hhmm(),
                        icon: "·",
                        colour: None,
                        text: format!("{user} stopped the room"),
                    });
                }
                let latest_room_launch = self.evaluation_on_its_way(id);
                let owns_transport = self.audible_scene == Some(id)
                    || (self.audible_scene.is_none() && latest_room_launch);
                self.withdraw_launches_of(id);
                if owns_transport {
                    let _ = self.handle_editor_effect(crate::editor::EditorEffect::Stop);
                }
            }
            CollabEvent::Approved { user, body } => self.hear_evaluation(id, user, body, true),
            CollabEvent::Evaluated { user, body } => self.hear_evaluation(id, user, body, false),
        }
    }

    fn hear_evaluation(&mut self, id: SceneId, user: String, body: String, from_self: bool) {
        if body.len() <= MAX_HEARD_BYTES
            && let Some(shared) = self.collab_sessions.get_mut(&id)
        {
            let colour = shared.peer_colour(&user);
            shared.push_activity(ActivityEntry {
                stamp: current_hhmm(),
                icon: "▶",
                colour,
                text: format!("{user} ran the score"),
            });
            shared.last_room_source = Some(body.clone());
            shared.heard = Some((user, body, Instant::now()));
            shared.heard_from_self = from_self;
        }
    }

    /// Bind the editor to the room once both copies of the score are available.
    fn bind_room(
        &mut self,
        id: SceneId,
        link: &str,
        text: &str,
        language: Language,
        subset: CollabDialect,
    ) {
        let (Some(scene), Some(shared)) =
            (self.scenes.get_mut(id), self.collab_sessions.get_mut(&id))
        else {
            return;
        };
        let (edited, copy_link) = match shared.sync {
            SceneSync::Joining { start, copy_link } => (
                start != scene.editor.revision() && !scene.editor.document().is_empty(),
                copy_link,
            ),
            SceneSync::Bound { .. } => (false, false),
        };
        if edited && !text.is_empty() && scene.editor.document().rope() != text {
            let reason = "left the session because both scores changed while joining. Your edits are here. The shared score is still in the room.";
            self.leave_collab_scene(id);
            self.log.push(LogLevel::Warn, "session", reason);
            self.status = reason.into();
            return;
        }
        shared.sync = SceneSync::Bound { pushed: None };
        shared.last_room_source = None;
        shared.caret = None;
        if !scene.editor.history_is_shared() {
            scene.editor.share_history(true);
        }
        if scene.language() != language {
            self.set_language_of(id, language);
        }
        if edited {
            self.send_local(id);
        } else if !self.take_room_text(id, text) {
            return;
        }
        self.apply_room_subset(id, subset, true);
        let name = self
            .collab_sessions
            .get(&id)
            .map(|shared| shared.session.me().0.to_owned())
            .unwrap_or_default();
        self.log.push(
            LogLevel::Info,
            "session",
            format!("joined {link} as {name}"),
        );
        if self.scenes.current().id == id {
            if copy_link {
                self.copy_session_link();
            } else if !self.status.starts_with("copied ") {
                self.status = format!("in {link} as {name}");
            }
        }
    }

    fn apply_room_subset(&mut self, id: SceneId, subset: CollabDialect, initial: bool) {
        if let Some(shared) = self.collab_sessions.get_mut(&id)
            && shared.dialect != subset
        {
            // Never let a remote document write widen a strict Strudel room into Rustel after join.
            if !initial
                && matches!(
                    (shared.dialect, subset),
                    (CollabDialect::Strudel, CollabDialect::Rustel)
                )
            {
                return;
            }
            shared.dialect = subset;
            if id == self.scenes.current().id {
                self.sync_reference_compat();
                self.lint_pending = true;
                self.submit_lint();
            }
        }
    }

    /// Put text from the room into the scene, each edit where it was made.
    /// An edit the editor cannot place starts the scene over from the
    /// room's whole text, so the two never drift apart.
    fn apply_room_edits(&mut self, id: SceneId, edits: Vec<ByteEdit>) {
        if edits.is_empty() {
            return;
        }
        let moment = self.moment();
        let Some(scene) = self.scenes.get_mut(id) else {
            return;
        };
        let mut placed = true;
        for edit in edits {
            let transaction = Transaction {
                edits: vec![Edit {
                    range: ByteOffset(edit.at)..ByteOffset(edit.at + edit.delete),
                    insert: edit.insert,
                }],
                selection_after: None,
                origin: EditOrigin::Programmatic,
            };
            if scene
                .editor
                .apply_remote_transaction(transaction, moment)
                .is_err()
            {
                placed = false;
                break;
            }
        }
        if !placed {
            let text = self
                .collab_sessions
                .get(&id)
                .map(|shared| shared.session.text().to_owned())
                .unwrap_or_default();
            self.log.push(
                LogLevel::Warn,
                "session",
                "an edit from the session did not fit here - took the session's whole text",
            );
            self.take_room_text(id, &text);
            return;
        }
        self.after_room_text(id);
    }

    /// Replace the scene's text with the room's. The caret stays where it
    /// was when that is still a place in the text, else goes to the start.
    /// Returns `false` after leaving the session if the text could not load.
    fn take_room_text(&mut self, id: SceneId, text: &str) -> bool {
        let moment = self.moment();
        let Some(scene) = self.scenes.get_mut(id) else {
            return false;
        };
        let length = scene.editor.document().len_bytes();
        let caret = scene.editor.primary_selection().head.0;
        let caret = if caret <= text.len() && text.is_char_boundary(caret) {
            caret
        } else {
            0
        };
        let replace = |caret: usize| Transaction {
            edits: vec![Edit {
                range: ByteOffset(0)..ByteOffset(length),
                insert: text.to_owned(),
            }],
            selection_after: Some(crate::editor::SelectionSet::single(ByteOffset(caret))),
            origin: EditOrigin::Programmatic,
        };
        // A caret inside a cluster is no place either: the start always is.
        if scene
            .editor
            .apply_transaction(replace(caret), moment)
            .is_err()
            && let Err(error) = scene.editor.apply_transaction(replace(0), moment)
        {
            let reason = format!("left the session because its text did not load: {error}");
            self.log.push(LogLevel::Error, "session", reason.clone());
            self.leave_collab_scene(id);
            self.status = reason;
            return false;
        }
        self.after_room_text(id);
        true
    }

    /// The bookkeeping after the room changed the scene's text.
    fn after_room_text(&mut self, id: SceneId) {
        let Some(scene) = self.scenes.get_mut(id) else {
            return;
        };
        // A Vim Normal caret must stay on a character after the text moved.
        let _ = scene.editor.normalize_after_input();
        scene.dirty = true;
        let revision = scene.editor.revision();
        // The room has this text: it came from there. Invalidate the cached
        // caret because an equal-UTF-8 edit can still shift UTF-16 offsets.
        if let Some(shared) = self.collab_sessions.get_mut(&id) {
            shared.caret = None;
            if let SceneSync::Bound { pushed } = &mut shared.sync {
                *pushed = Some(revision);
            }
        }
        self.invalidate_maps();
        self.rebuild_slider_spans();
        self.lint_pending = true;
        self.submit_lint();
    }

    /// Play what someone evaluated, once their text has arrived. Only text
    /// that everyone in the session can read plays: the scene's text, a
    /// block of it, or a panic. Anything else ends unplayed after the wait.
    fn play_heard_evaluation(&mut self, id: SceneId) {
        // If another scene is actively playing on our speakers, record the
        // peer's evaluation in the collab scene's activity/state without
        // hijacking audio away from the active scene.
        let playing_other_scene =
            self.is_playing() && self.audible_scene.is_some_and(|audible| audible != id);
        let Some(scene) = self.scenes.get(id) else {
            return;
        };
        let Some(shared) = self.collab_sessions.get_mut(&id) else {
            return;
        };
        if playing_other_scene && !shared.heard_from_self {
            shared.heard = None;
            return;
        }
        let Some((_, body, heard_at)) = shared.heard.as_ref() else {
            return;
        };
        let text = scene.editor.source();
        let arrived = text.trim_end() == body.trim_end();
        // The LAN relay verifies an exact document snapshot before broadcasting.
        // Later concurrent edits must not change which version plays.
        let authorized_snapshot = shared.session.server_evaluates();
        let shown = authorized_snapshot
            || arrived
            || body.trim() == PANIC
            || is_whole_line_slice(&text, body);
        if !shown {
            if heard_at.elapsed() >= TEXT_WAIT
                && let Some((user, _, _)) = shared.heard.take()
            {
                self.log.push(
                    LogLevel::Warn,
                    "session",
                    format!("{user} evaluated text the session does not have - it did not play"),
                );
            }
            return;
        }
        if shared
            .played
            .is_some_and(|played| played.elapsed() < PLAY_GAP)
        {
            return;
        }
        let Some((user, body, _)) = shared.heard.take() else {
            return;
        };
        shared.heard_from_self = false;
        shared.played = Some(Instant::now());
        let revision = scene.editor.revision();
        let source: Arc<str> = if arrived && !authorized_snapshot {
            Arc::from(text)
        } else {
            Arc::from(body)
        };
        let detached_snapshot = source.as_ref() != scene.editor.source().as_str();
        if self.scenes.current().id == id {
            self.begin_evaluation_feedback();
            self.status = format!("{user} evaluated");
        }
        self.log
            .push(LogLevel::Info, "session", format!("{user} evaluated"));
        let update = DeferredScoreUpdate {
            scene: id,
            revision,
            source,
            request: LaunchRequest {
                detached_snapshot,
                ..LaunchRequest::default()
            },
            explicit: true,
            is_replay: false,
            // A remote peer's evaluation never writes, renames, or switches the
            // language of a local scene file.
            write_scene: false,
            source_kind: FROM_THE_ROOM,
        };
        self.finish_score_update(update, false);
    }

    pub(super) fn stop_lan_session(&mut self) {
        let scene = self
            .audible_scene
            .unwrap_or_else(|| self.scenes.current().id);
        if let Some(shared) = self.collab_sessions.get_mut(&scene) {
            shared.heard = None;
            shared.session.publish_stop();
        }
    }

    pub(super) fn is_lan_scene(&self, scene: SceneId) -> bool {
        self.collab_sessions
            .get(&scene)
            .is_some_and(|shared| shared.session.server_evaluates())
    }

    pub(super) fn in_lan_session(&self) -> bool {
        self.is_lan_scene(self.scenes.current().id)
    }

    /// While a LAN room is joined, Link is a shared musical clock only.
    /// Its global transport cannot distinguish the room from a local scene.
    pub(super) fn lan_owns_transport(&self) -> bool {
        self.collab_sessions
            .values()
            .any(|shared| shared.session.server_evaluates())
    }

    /// Local rooms evaluate on the server's approval, including the sender.
    pub(super) fn request_lan_evaluation(&mut self, scene: SceneId, source: &str) -> bool {
        if !self
            .collab_sessions
            .get(&scene)
            .is_some_and(|shared| shared.session.server_evaluates())
        {
            return false;
        }
        self.send_local(scene);
        let shared = self.collab_sessions.get_mut(&scene).expect("shared scene");
        self.status = if shared.session.publish_evaluation(source) {
            "evaluation requested · awaiting room".into()
        } else {
            "session not ready · try again when connected".into()
        };
        self.dirty_frame = true;
        true
    }

    /// An evaluation this person made in a session's scene plays for
    /// everyone in it when the score changed or hasn't been evaluated by the
    /// room yet. Re-evaluating the room's already-evaluated score resumes
    /// locally without re-broadcasting an eval flash to peers.
    pub(super) fn share_evaluation(&mut self, scene: SceneId, source: &str, kind: &str) {
        if kind == FROM_THE_ROOM {
            return;
        }
        if let Some(shared) = self.collab_sessions.get_mut(&scene) {
            if shared
                .last_room_source
                .as_deref()
                .is_some_and(|last| last.trim_end() == source.trim_end())
            {
                return;
            }
            if !shared.session.publish_evaluation(source) {
                return;
            }
            shared.last_room_source = Some(source.to_owned());
            let (name, colour) = shared.session.me();
            let entry = ActivityEntry {
                stamp: current_hhmm(),
                icon: "▶",
                colour: hex_colour(colour),
                text: format!("{name} ran the score"),
            };
            shared.push_activity(entry);
        }
    }
}

/// Whether `body` (trimmed of leading/trailing blank lines) matches a contiguous
/// slice of whole lines in `text`, preventing interior-substring execution such
/// as stripping a leading `//` comment marker.
fn is_whole_line_slice(text: &str, body: &str) -> bool {
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return false;
    }
    let body_lines: Vec<&str> = trimmed.lines().collect();
    let text_lines: Vec<&str> = text.lines().collect();
    body_lines.len() <= text_lines.len()
        && text_lines
            .windows(body_lines.len())
            .any(|window| window == body_lines.as_slice())
}

/// A person's colour as the room gives it, such as `#30bced`.
fn hex_colour(text: &str) -> Option<Color> {
    crate::theme::parse_color(text)
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;
    use ratatui::style::Modifier;
    use ratatui::widgets::Widget;
    use rustel_transpiler::Language;

    use crate::app::SetPrompt;
    use crate::app::tests::support::app_over;
    use crate::editor::{ByteOffset, Edit, EditOrigin, HistoryMoment, Transaction};
    use crate::reference::{Reference, ReferencePanel, ReferenceView};
    use crate::theme::Theme;

    fn replace_current_source(app: &mut crate::app::App, source: &str) {
        let len = app.scenes.current().editor.source().len();
        let tx = Transaction {
            edits: vec![Edit {
                range: ByteOffset(0)..ByteOffset(len),
                insert: source.to_owned(),
            }],
            selection_after: None,
            origin: EditOrigin::Programmatic,
        };
        app.scenes
            .current_mut()
            .editor
            .apply_transaction(tx, HistoryMoment(1))
            .expect("replace source");
    }

    fn buffer_text(buffer: &Buffer) -> String {
        let mut out = String::new();
        for y in 0..buffer.area.height {
            for x in 0..buffer.area.width {
                out.push_str(buffer.cell((x, y)).expect("cell").symbol());
            }
            out.push('\n');
        }
        out
    }

    /// A room with no network: what Studio sends is dropped, leaving is
    struct ScriptedStep {
        peers: Option<Vec<crate::collab::Peer>>,
        status: Option<crate::collab::CollabStatus>,
        event: crate::collab::CollabEvent,
    }

    type ScriptQueue = std::rc::Rc<std::cell::RefCell<std::collections::VecDeque<ScriptedStep>>>;
    type PublishedEvals = std::rc::Rc<std::cell::RefCell<Vec<String>>>;

    /// A room with no network: leaving is recorded, and scripted peer/status/event
    /// steps can be pushed into it for deterministic behavior tests.
    struct QuietRoom {
        left: std::rc::Rc<std::cell::Cell<bool>>,
        status: crate::collab::CollabStatus,
        peers: Vec<crate::collab::Peer>,
        script: ScriptQueue,
        published_evals: PublishedEvals,
        joined: bool,
        text: String,
        server_authorized: bool,
    }

    impl crate::collab::Session for QuietRoom {
        fn poll(&mut self) -> Vec<crate::collab::CollabEvent> {
            let mut events = Vec::new();
            while let Some(step) = self.script.borrow_mut().pop_front() {
                if let Some(peers) = step.peers {
                    self.peers = peers;
                }
                if let Some(status) = step.status {
                    self.status = status;
                }
                if let crate::collab::CollabEvent::Joined { text, .. } = &step.event {
                    self.joined = true;
                    self.text.clone_from(text);
                }
                events.push(step.event);
            }
            events
        }
        fn push_text(&mut self, text: &str) {
            text.clone_into(&mut self.text);
        }
        fn push_caret(&mut self, _: usize, _: usize) {}
        fn undo(&mut self) -> Option<Vec<crate::collab::ByteEdit>> {
            None
        }
        fn redo(&mut self) -> Option<Vec<crate::collab::ByteEdit>> {
            None
        }
        fn publish_evaluation(&mut self, body: &str) -> bool {
            if !self.joined {
                return false;
            }
            self.published_evals.borrow_mut().push(body.to_owned());
            true
        }
        fn server_evaluates(&self) -> bool {
            self.server_authorized
        }
        fn leave(self: Box<Self>) {
            self.left.set(true);
        }
        fn status(&self) -> &crate::collab::CollabStatus {
            &self.status
        }
        fn is_joined(&self) -> bool {
            self.joined
        }
        fn peers(&self) -> &[crate::collab::Peer] {
            &self.peers
        }
        fn me(&self) -> (&str, &str) {
            ("sam", "#30bced")
        }
        fn room(&self) -> &str {
            "jam"
        }
        fn link(&self) -> &str {
            "https://flok.cc/s/jam"
        }
        fn text(&self) -> &str {
            &self.text
        }
        fn details(&self) -> Vec<(&'static str, String)> {
            vec![("pane", "1".into())]
        }
    }

    fn in_a_room_full(
        app: &mut crate::app::App,
        dialect: crate::collab::CollabDialect,
        peers: Vec<crate::collab::Peer>,
        joined: bool,
    ) -> (
        std::rc::Rc<std::cell::Cell<bool>>,
        ScriptQueue,
        PublishedEvals,
    ) {
        let left = std::rc::Rc::new(std::cell::Cell::new(false));
        let script: ScriptQueue = std::rc::Rc::new(std::cell::RefCell::new(Default::default()));
        let published_evals = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let id = app.scenes.current().id;
        app.attach_collab_session(
            id,
            Box::new(QuietRoom {
                joined,
                server_authorized: false,
                text: String::new(),
                left: left.clone(),
                status: crate::collab::CollabStatus::Connected,
                peers,
                script: script.clone(),
                published_evals: published_evals.clone(),
            }),
            &crate::prefs::CollabServerPref {
                dialect,
                ..crate::prefs::default_collab_server()
            },
        );
        (left, script, published_evals)
    }

    fn in_a_room_with(
        app: &mut crate::app::App,
        dialect: crate::collab::CollabDialect,
        peers: Vec<crate::collab::Peer>,
    ) -> (std::rc::Rc<std::cell::Cell<bool>>, ScriptQueue) {
        let (left, script, _) = in_a_room_full(app, dialect, peers, true);
        (left, script)
    }

    fn in_a_room(app: &mut crate::app::App) -> std::rc::Rc<std::cell::Cell<bool>> {
        in_a_room_with(
            app,
            crate::collab::CollabDialect::Strudel,
            vec![crate::collab::Peer {
                client: 7,
                name: "ana".into(),
                colour: "#ee6352".into(),
                caret: None,
            }],
        )
        .0
    }

    #[test]
    fn lan_update_waits_for_server_and_plays_the_approved_snapshot() {
        use crate::collab::{CollabDialect, CollabEvent, CollabStatus};
        let dir = tempfile::tempdir().unwrap();
        let mut app = app_over(dir.path());
        let id = app.scenes.current().id;
        let script: ScriptQueue = Default::default();
        let published: PublishedEvals = Default::default();
        let score = r#"$: s("bd")"#;
        app.attach_collab_session(
            id,
            Box::new(QuietRoom {
                left: Default::default(),
                status: CollabStatus::Connected,
                peers: Vec::new(),
                script: script.clone(),
                published_evals: published.clone(),
                joined: true,
                text: score.into(),
                server_authorized: true,
            }),
            &crate::prefs::CollabServerPref {
                platform: "lan".into(),
                dialect: CollabDialect::Rustel,
                ..crate::prefs::default_collab_server()
            },
        );
        script.borrow_mut().push_back(ScriptedStep {
            peers: None,
            status: None,
            event: CollabEvent::Joined {
                text: score.into(),
                language: Language::Strudel,
                subset: CollabDialect::Rustel,
            },
        });
        app.pump_collab();
        app.evaluate_with(crate::app::LaunchRequest::default())
            .unwrap();
        assert_eq!(published.borrow().as_slice(), [score]);
        assert!(
            app.inflight.is_empty(),
            "no local evaluation before authorisation"
        );
        replace_current_source(&mut app, r#"$: s("hh")"#);
        script.borrow_mut().push_back(ScriptedStep {
            peers: None,
            status: None,
            event: CollabEvent::Approved {
                user: "sam".into(),
                body: score.into(),
            },
        });
        app.pump_collab();
        assert!(
            !app.inflight.is_empty(),
            "the approved snapshot must play despite later edits"
        );
        assert_eq!(
            published.borrow().as_slice(),
            [score],
            "approval must not rebroadcast"
        );
    }

    #[test]
    fn lan_hides_room_secret_in_leave_prompt_and_joins_with_no_saved_servers() {
        use crate::collab::{CollabDialect, CollabStatus};
        let dir = tempfile::tempdir().unwrap();
        let mut app = app_over(dir.path());
        let id = app.scenes.current().id;
        app.attach_collab_session(
            id,
            Box::new(QuietRoom {
                left: Default::default(),
                status: CollabStatus::Connected,
                peers: Vec::new(),
                script: Default::default(),
                published_evals: Default::default(),
                joined: true,
                text: String::new(),
                server_authorized: true,
            }),
            &crate::prefs::CollabServerPref {
                name: "LAN (Troop)".into(),
                platform: "lan".into(),
                dialect: CollabDialect::Rustel,
                server: "http://0.0.0.0:57890".into(),
            },
        );
        app.request_leave_collab_session();
        let Some((SetPrompt::ConfirmLeaveCollab, picker)) = app.set_prompt.as_ref() else {
            panic!("expected leave confirmation prompt");
        };
        let note = picker.prompt_note.as_deref().unwrap_or_default();
        assert!(
            !note.contains("jam"),
            "LAN leave confirmation must not leak the room secret: {note}"
        );
        app.close_set_prompt();

        // Removing all configured servers still allows pasting a direct LAN invite.
        while !app.prefs.collab_servers().is_empty() {
            app.remove_collab_server(0);
        }
        app.start_join_collab_session();
        assert!(matches!(app.set_prompt, Some((SetPrompt::JoinCollab, _))));
        let invite = "http://192.168.1.50:57890/s/0123456789abcdef0123456789abcdef";
        app.ask_collab_name(invite).expect("LAN invite accepted");
        assert!(matches!(app.set_prompt, Some((SetPrompt::CollabName, _))));
    }

    #[test]
    fn lan_remote_eval_in_unfocused_pane_sets_its_own_playing_pane_and_retry_cannot_bypass() {
        use crate::collab::{CollabDialect, CollabEvent, CollabStatus};
        let dir = tempfile::tempdir().unwrap();
        let mut app = app_over(dir.path());
        let lan_id = app.scenes.current().id;
        let script: ScriptQueue = Default::default();
        let published: PublishedEvals = Default::default();
        let score = r#"$: s("bd")"#;
        app.attach_collab_session(
            lan_id,
            Box::new(QuietRoom {
                left: Default::default(),
                status: CollabStatus::Connected,
                peers: Vec::new(),
                script: script.clone(),
                published_evals: published.clone(),
                joined: true,
                text: score.into(),
                server_authorized: true,
            }),
            &crate::prefs::CollabServerPref {
                platform: "lan".into(),
                dialect: CollabDialect::Rustel,
                ..crate::prefs::default_collab_server()
            },
        );
        script.borrow_mut().push_back(ScriptedStep {
            peers: None,
            status: None,
            event: CollabEvent::Joined {
                text: score.into(),
                language: Language::Strudel,
                subset: CollabDialect::Rustel,
            },
        });
        app.pump_collab();

        // Background refused-update retry must never play a LAN scene locally.
        let rev = app.scenes.get(lan_id).unwrap().editor.revision();
        app.update_failure = Some((lan_id, rev));
        app.retry_refused_update();
        assert!(
            app.inflight.is_empty(),
            "retry_refused_update must not bypass LAN authorization"
        );

        // Split onto a second local scene and focus pane 1; LAN eval on pane 0
        // must record playing_pane = Some(0), not Some(1).
        app.toggle_split();
        assert_eq!(app.focused, 1);
        assert_eq!(app.panes[0].scene, lan_id);
        script.borrow_mut().push_back(ScriptedStep {
            peers: None,
            status: None,
            event: CollabEvent::Approved {
                user: "sam".into(),
                body: score.into(),
            },
        });
        app.pump_collab();
        assert_eq!(app.playing_pane, Some(0));
    }

    #[test]
    fn edits_made_while_joining_survive_the_first_room_snapshot() {
        use crate::collab::{CollabDialect, CollabEvent};

        for room_text in ["", "peer score"] {
            let dir = tempfile::tempdir().expect("temp dir");
            let mut app = app_over(dir.path());
            let id = app.scenes.current().id;
            let dialect = CollabDialect::Rustel;
            let (left, script, _) = in_a_room_full(&mut app, dialect, vec![], false);
            replace_current_source(&mut app, "local score");
            script.borrow_mut().push_back(ScriptedStep {
                peers: None,
                status: None,
                event: CollabEvent::Joined {
                    text: room_text.into(),
                    language: app.scenes.current().language(),
                    subset: dialect,
                },
            });
            app.pump_collab();

            assert_eq!(app.scenes.current().editor.source(), "local score");
            if room_text.is_empty() {
                assert_eq!(app.collab_sessions[&id].session.text(), "local score");
            } else {
                assert!(left.get());
                assert!(app.status.contains("both scores changed"));
            }
        }
    }

    fn press(app: &mut crate::app::App, code: crossterm::event::KeyCode, ctrl: bool) {
        use crossterm::event::{Event, KeyEvent, KeyModifiers};
        let modifiers = if ctrl {
            KeyModifiers::CONTROL
        } else {
            KeyModifiers::NONE
        };
        app.handle_terminal_event(Event::Key(KeyEvent::new(code, modifiers)))
            .expect("key");
    }

    fn paint_frame(app: &mut crate::app::App, width: u16, height: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("test terminal");
        terminal
            .draw(|frame| app.paint_into(frame, Instant::now()).expect("paint frame"))
            .expect("draw frame");
        buffer_text(terminal.backend().buffer())
    }

    #[test]
    fn closing_a_scene_in_a_room_asks_once_then_leaves() {
        use crossterm::event::KeyCode;
        let dir = tempfile::tempdir().expect("temp dir");
        let mut app = app_over(dir.path());
        app.new_scene(false);
        let id = app.scenes.current().id;
        let left = in_a_room(&mut app);

        press(&mut app, KeyCode::Char('w'), true);
        assert!(app.scenes.get(id).is_some(), "the first close only asks");
        assert!(
            app.status.contains("leaves the Flok session"),
            "{}",
            app.status
        );

        // Anything else calls it off.
        press(&mut app, KeyCode::Right, false);
        press(&mut app, KeyCode::Char('w'), true);
        assert!(
            app.scenes.get(id).is_some(),
            "an answer in between calls it off"
        );

        press(&mut app, KeyCode::Char('w'), true);
        assert!(left.get(), "the second close in a row leaves the room");
        assert!(!app.collab_sessions.contains_key(&id));
    }

    #[test]
    fn hosting_a_room_names_a_new_one_and_asks_who_joins() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut app = app_over(dir.path());
        app.new_collab_session();
        assert!(matches!(
            &app.pending_session,
            Some(super::PendingSession::New { room, .. }) if room.starts_with("rustel-")
        ));
        assert!(matches!(app.set_prompt, Some((SetPrompt::CollabName, _))));
    }

    #[test]
    fn the_set_panel_lists_everyone_in_the_selected_scores_room() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut app = app_over(dir.path());
        let _left = in_a_room(&mut app);
        app.toggle_set_panel();
        let room = app
            .set_panel_room()
            .expect("the selected score is in a room");
        assert_eq!(room.summary, "Flok · connected · pane 1");
        assert_eq!(room.link, "https://flok.cc/s/jam");
        let names: Vec<_> = room
            .people
            .iter()
            .map(|person| (person.name.as_str(), person.you))
            .collect();
        assert_eq!(names, [("sam", true), ("ana", false)]);
    }

    #[test]
    fn session_panel_auto_opens_hides_on_non_collab_scenes_and_supports_actions() {
        use crossterm::event::{Event, KeyCode, MouseButton, MouseEvent, MouseEventKind};
        let dir = tempfile::tempdir().expect("temp dir");
        let mut app = app_over(dir.path());

        // Normal scene: no session panel.
        assert!(!app.collab_panel_visible());

        // Enter a shared session on scene 1 -> panel auto-opens.
        let left = in_a_room(&mut app);
        assert!(app.collab_panel_visible());
        let text = paint_frame(&mut app, 130, 32);
        assert!(text.contains("Flok · connected"), "{text}");
        assert!(text.contains("https://flok.cc/s/jam"), "{text}");
        assert!(text.contains("subset: strudel · pane 1"), "{text}");
        assert!(text.contains("Users (2)"), "{text}");
        assert!(text.contains("sam (you)"), "{text}");
        assert!(text.contains("ana"), "{text}");
        assert!(text.contains("Copy link"), "{text}");
        assert!(text.contains("Copy session name"), "{text}");
        assert!(!text.contains("Open in browser"), "{text}");
        assert!(text.contains("Leave session"), "{text}");

        // Switching to a non-collab scene hides the panel automatically.
        app.new_scene(false);
        assert!(!app.current_scene_capabilities().in_room);
        assert!(!app.collab_panel_visible());
        let text_non_collab = paint_frame(&mut app, 130, 32);
        assert!(
            !text_non_collab.contains("Leave session"),
            "collab panel must hide on non-collab scene:\n{text_non_collab}"
        );

        // Switching back to the collab scene brings the panel back.
        app.select_scene(0);
        assert!(app.collab_panel_visible());
        let text_back = paint_frame(&mut app, 130, 32);
        assert!(text_back.contains("Leave session"), "{text_back}");

        // Toggle off via View > Collab panel action, then toggle back on.
        app.dispatch_menu_action(crate::menu::MenuAction::CollabPanel)
            .expect("toggle off");
        assert!(!app.collab_panel_visible());
        app.dispatch_menu_action(crate::menu::MenuAction::CollabPanel)
            .expect("toggle on");
        assert!(app.collab_panel_visible());
        assert_eq!(
            app.focus,
            crate::app::focus::Focus::Panel(crate::view::PanelKind::Collab)
        );
        let _ = paint_frame(&mut app, 130, 32);

        // Keyboard action: Copy link (row 0) copies the session link and shows a toast.
        press(&mut app, KeyCode::Enter, false);
        assert!(
            app.status.contains("copied https://flok.cc/s/jam"),
            "{}",
            app.status
        );
        assert_eq!(
            app.toast.as_ref().map(|(text, _)| text.as_str()),
            Some("copied https://flok.cc/s/jam")
        );

        // Keyboard action: Copy session name (row 1) copies the room name and shows a toast.
        press(&mut app, KeyCode::Down, false);
        press(&mut app, KeyCode::Enter, false);
        assert!(
            app.status.contains("copied session name: jam"),
            "{}",
            app.status
        );
        assert_eq!(
            app.toast.as_ref().map(|(text, _)| text.as_str()),
            Some("copied jam")
        );

        // Esc while focused closes the panel and returns focus to the score.
        press(&mut app, KeyCode::Esc, false);
        assert!(!app.collab_panel_visible());
        assert_eq!(app.focus, crate::app::focus::Focus::Editor);

        // Reopen and verify the displayed URL is directly hit-testable as a clickable link.
        app.toggle_collab_panel();
        let _ = paint_frame(&mut app, 130, 32);
        let (link_rect, leave_rect) = {
            let data = app.collab_panel_data().expect("data");
            let p = crate::collab_panel::parts(app.regions.collab, &data).expect("parts");
            assert!(crate::collab_panel::link_at(
                app.regions.collab,
                &data,
                p.link.x,
                p.link.y
            ));
            (p.link, p.actions[2].expect("leave rect"))
        };
        assert!(!link_rect.is_empty());
        app.handle_terminal_event(Event::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: leave_rect.x + 2,
            row: leave_rect.y,
            modifiers: crossterm::event::KeyModifiers::NONE,
        }))
        .expect("click leave");
        assert!(
            matches!(app.set_prompt, Some((SetPrompt::ConfirmLeaveCollab, _))),
            "clicking Leave session must open confirmation dialog first"
        );
        assert!(!left.get(), "must not disconnect before confirmation");
        assert!(app.current_scene_capabilities().in_room);

        // Esc cancels confirmation and keeps the session open.
        press(&mut app, KeyCode::Esc, false);
        assert!(app.set_prompt.is_none());
        assert!(!left.get());
        assert!(app.current_scene_capabilities().in_room);

        // Scene > Collab > Leave also asks for confirmation; Enter confirms and disconnects cleanly.
        app.dispatch_menu_action(crate::menu::MenuAction::LeaveCollab)
            .expect("leave menu");
        assert!(matches!(
            app.set_prompt,
            Some((SetPrompt::ConfirmLeaveCollab, _))
        ));
        press(&mut app, KeyCode::Enter, false);
        assert!(left.get(), "confirming Leave session must leave the room");
        assert!(!app.current_scene_capabilities().in_room);
        assert!(!app.collab_panel_visible());
    }

    #[test]
    fn activity_feed_logs_joins_leaves_evaluations_and_stays_bounded() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut app = app_over(dir.path());
        let (_left, script) =
            in_a_room_with(&mut app, crate::collab::CollabDialect::Strudel, vec![]);
        let scene_id = app.scenes.current().id;

        // 1. Peer joins.
        script.borrow_mut().push_back(ScriptedStep {
            peers: Some(vec![crate::collab::Peer {
                client: 10,
                name: "alice".into(),
                colour: "#ee6352".into(),
                caret: None,
            }]),
            status: None,
            event: crate::collab::CollabEvent::Peers,
        });
        app.pump_collab();
        // 2. Peer evaluates.
        script.borrow_mut().push_back(ScriptedStep {
            peers: None,
            status: None,
            event: crate::collab::CollabEvent::Evaluated {
                user: "alice".into(),
                body: r#"$: s("bd")"#.into(),
            },
        });
        app.pump_collab();
        // 3. Peer leaves.
        script.borrow_mut().push_back(ScriptedStep {
            peers: Some(vec![]),
            status: None,
            event: crate::collab::CollabEvent::Peers,
        });
        app.pump_collab();
        // 4. Connection drops and reconnects.
        script.borrow_mut().push_back(ScriptedStep {
            peers: None,
            status: Some(crate::collab::CollabStatus::Reconnecting("dropped".into())),
            event: crate::collab::CollabEvent::Status(crate::collab::CollabStatus::Reconnecting(
                "dropped".into(),
            )),
        });
        app.pump_collab();
        script.borrow_mut().push_back(ScriptedStep {
            peers: None,
            status: Some(crate::collab::CollabStatus::Connected),
            event: crate::collab::CollabEvent::Status(crate::collab::CollabStatus::Connected),
        });
        app.pump_collab();

        let shared = app.collab_sessions.get(&scene_id).expect("shared");
        let texts: Vec<&str> = shared.activity.iter().map(|e| e.text.as_str()).collect();
        assert_eq!(
            texts,
            [
                "connected to Flok",
                "alice joined",
                "alice ran the score",
                "alice left",
                "reconnecting…",
                "reconnected to Flok",
            ]
        );
        // alice's colour is preserved on join, eval, and leave.
        let alice_rgb = crate::theme::parse_color("#ee6352");
        assert_eq!(shared.activity[1].colour, alice_rgb);
        assert_eq!(shared.activity[2].colour, alice_rgb);
        assert_eq!(shared.activity[3].colour, alice_rgb);

        // Bounded capacity: pushing beyond MAX_ACTIVITY_ENTRIES caps at MAX_ACTIVITY_ENTRIES.
        for i in 0..(crate::collab_panel::MAX_ACTIVITY_ENTRIES + 25) {
            script.borrow_mut().push_back(ScriptedStep {
                peers: None,
                status: None,
                event: crate::collab::CollabEvent::Evaluated {
                    user: format!("u{i}"),
                    body: "silence".into(),
                },
            });
        }
        app.pump_collab();
        let shared = app.collab_sessions.get(&scene_id).expect("shared");
        assert_eq!(
            shared.activity.len(),
            crate::collab_panel::MAX_ACTIVITY_ENTRIES
        );
        assert_eq!(
            shared.activity.back().expect("tail").text,
            format!(
                "u{} ran the score",
                crate::collab_panel::MAX_ACTIVITY_ENTRIES + 24
            )
        );
    }

    #[test]
    fn scene_collab_menu_has_clean_heading_items_and_no_server_or_web_compat_strings() {
        use crate::menu::{MenuAction, MenuItemKind};
        let dir = tempfile::tempdir().expect("temp dir");
        let mut app = app_over(dir.path());

        let scene_menu = |app: &crate::app::App| {
            app.menus()
                .into_iter()
                .find(|menu| menu.title == "Scene")
                .expect("Scene menu")
        };
        let view_menu = |app: &crate::app::App| {
            app.menus()
                .into_iter()
                .find(|menu| menu.title == "View")
                .expect("View menu")
        };

        // 1. Default (1 server configured, not in session):
        // heading dynamically reflects the single configured server (`Collab (Flok)`),
        // while individual action rows stay platform-agnostic and Web-Strudel compat is gone.
        let menu = scene_menu(&app);
        for item in &menu.items {
            assert!(
                !item.label.contains("Web-Strudel"),
                "Web-Strudel compat must not appear in Scene menu: {:?}",
                item.label
            );
            if item.kind != MenuItemKind::Separator {
                assert!(
                    !item.label.contains("Flok"),
                    "Scene menu action items must stay platform-agnostic: {:?}",
                    item.label
                );
            }
            assert!(
                item.id() != Some(MenuAction::CollabPanel),
                "Collab panel toggle belongs in View menu, not Scene menu"
            );
        }
        assert!(
            menu.items
                .iter()
                .any(|i| i.kind == MenuItemKind::Separator && i.label == "Collab (Flok)"),
            "expected dynamic `Collab (Flok)` heading when 1 server is configured"
        );
        let find = |menu: &crate::menu::Menu, action: MenuAction| {
            menu.items
                .iter()
                .find(|i| i.id() == Some(action))
                .cloned()
                .unwrap_or_else(|| panic!("missing {action:?}"))
        };
        assert!(find(&menu, MenuAction::HostCollab).enabled);
        assert!(find(&menu, MenuAction::JoinCollab).enabled);
        assert!(!find(&menu, MenuAction::LeaveCollab).enabled);

        let view = view_menu(&app);
        let collab_toggle = find(&view, MenuAction::CollabPanel);
        assert_eq!(collab_toggle.label, "Collab panel");
        assert!(
            !collab_toggle.enabled,
            "View > Collab panel must be disabled on non-collab scenes"
        );

        // 2. When 2+ servers are configured: heading reverts to plain `Collab`.
        app.add_collab_server_entry(
            "Studio Jam",
            "relay",
            "wss://jam.example.org",
            crate::collab::CollabDialect::Strudel,
        )
        .expect("add second server");
        let menu_two = scene_menu(&app);
        assert!(
            menu_two
                .items
                .iter()
                .any(|i| i.kind == MenuItemKind::Separator && i.label == "Collab"),
            "expected plain `Collab` heading when 2+ servers are configured"
        );
        assert!(find(&menu_two, MenuAction::HostCollab).enabled);
        assert!(find(&menu_two, MenuAction::JoinCollab).enabled);

        // 3. When 0 servers are configured: plain `Collab` heading, Host… and Join… grayed out.
        app.remove_collab_server(1);
        app.remove_collab_server(0);
        assert!(app.prefs.collab_servers().is_empty());
        let menu_zero = scene_menu(&app);
        assert!(
            menu_zero
                .items
                .iter()
                .any(|i| i.kind == MenuItemKind::Separator && i.label == "Collab"),
            "expected plain `Collab` heading when 0 servers are configured"
        );
        assert!(!find(&menu_zero, MenuAction::HostCollab).enabled);
        assert!(!find(&menu_zero, MenuAction::JoinCollab).enabled);

        // 4. When in a shared session: View > Collab panel and Scene > Collab > Leave are enabled.
        let _left = in_a_room(&mut app);
        let menu_in = scene_menu(&app);
        assert!(find(&menu_in, MenuAction::LeaveCollab).enabled);
        let view_in = view_menu(&app);
        let collab_toggle_in = find(&view_in, MenuAction::CollabPanel);
        assert!(collab_toggle_in.enabled);
        assert_eq!(
            collab_toggle_in.kind,
            MenuItemKind::Toggle {
                id: MenuAction::CollabPanel,
                on: true,
            }
        );
    }

    #[test]
    fn remote_peer_movement_and_edits_do_not_drag_local_caret_or_viewport() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut app = app_over(dir.path());
        replace_current_source(&mut app, "s(\"bd\")\nnote(\"c3 e3 g3\")\n");
        let (_left, script) =
            in_a_room_with(&mut app, crate::collab::CollabDialect::Strudel, vec![]);

        // Place local caret at byte 8 (start of line 2: `note(...)`).
        app.scenes
            .current_mut()
            .editor
            .set_selection(crate::editor::Selection::caret(ByteOffset(8)))
            .expect("place local caret");
        let _ = paint_frame(&mut app, 120, 24);
        let scroll_before = app.scenes.current().editor.viewport().top_row;

        // 1. Remote peer moves around repeatedly (including onto our exact byte 8):
        // local caret, selection, and viewport must stay completely undisturbed,
        // and our own PeerMark remains first.
        for pos in [0usize, 5, 8, 18, 8] {
            script.borrow_mut().push_back(ScriptedStep {
                peers: Some(vec![crate::collab::Peer {
                    client: 42,
                    name: "bob".into(),
                    colour: "#ee6352".into(),
                    caret: Some((pos, pos)),
                }]),
                status: None,
                event: crate::collab::CollabEvent::Peers,
            });
            app.pump_collab();
            assert_eq!(
                app.scenes.current().editor.primary_selection().head,
                ByteOffset(8),
                "peer moving to {pos} must not move local caret"
            );
            assert_eq!(
                app.scenes.current().editor.viewport().top_row,
                scroll_before
            );
        }
        let marks = app.peer_marks_for(app.scenes.current().id);
        assert!(
            marks.first().is_some_and(|m| m.own),
            "local PeerMark must stay first so remote peers cannot push it sideways"
        );

        // 2. Remote peer inserts text AT our exact byte offset (8):
        // local caret must STAY at 8 instead of riding along to the end of bob's edit!
        script.borrow_mut().push_back(ScriptedStep {
            peers: None,
            status: None,
            event: crate::collab::CollabEvent::Edits(vec![crate::collab::ByteEdit {
                at: 8,
                delete: 0,
                insert: "// bob\n".into(),
            }]),
        });
        app.pump_collab();
        assert_eq!(
            app.scenes.current().editor.primary_selection().head,
            ByteOffset(8),
            "remote insertion at local caret must not drag local caret forward"
        );

        // 3. Remote peer inserts text AFTER our caret (at byte 20): local caret stays at 8.
        script.borrow_mut().push_back(ScriptedStep {
            peers: None,
            status: None,
            event: crate::collab::CollabEvent::Edits(vec![crate::collab::ByteEdit {
                at: 20,
                delete: 0,
                insert: ".lpf(800)".into(),
            }]),
        });
        app.pump_collab();
        assert_eq!(
            app.scenes.current().editor.primary_selection().head,
            ByteOffset(8),
            "remote insertion after local caret must not move local caret"
        );

        // 4. Remote peer inserts text strictly BEFORE our caret (at byte 0, len 3):
        // local caret shifts by +3 so it stays anchored on the same character.
        script.borrow_mut().push_back(ScriptedStep {
            peers: None,
            status: None,
            event: crate::collab::CollabEvent::Edits(vec![crate::collab::ByteEdit {
                at: 0,
                delete: 0,
                insert: "$: ".into(),
            }]),
        });
        app.pump_collab();
        assert_eq!(
            app.scenes.current().editor.primary_selection().head,
            ByteOffset(11),
            "remote insertion before local caret must shift by exact prefix delta"
        );
    }

    #[test]
    fn local_user_can_evaluate_unchanged_collab_score_after_peer_evaluated() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut app = app_over(dir.path());
        let score = r#"$: s("bd")"#;
        replace_current_source(&mut app, score);
        let (_left, script, published) = in_a_room_full(
            &mut app,
            crate::collab::CollabDialect::Strudel,
            vec![],
            true,
        );
        let scene_id = app.scenes.current().id;

        // 1. Remote peer (bob) evaluates the score -> plays locally on our machine.
        script.borrow_mut().push_back(ScriptedStep {
            peers: Some(vec![crate::collab::Peer {
                client: 99,
                name: "bob".into(),
                colour: "#ee6352".into(),
                caret: None,
            }]),
            status: None,
            event: crate::collab::CollabEvent::Peers,
        });
        app.pump_collab();
        script.borrow_mut().push_back(ScriptedStep {
            peers: None,
            status: None,
            event: crate::collab::CollabEvent::Evaluated {
                user: "bob".into(),
                body: score.into(),
            },
        });
        app.pump_collab();

        // Simulate that bob's evaluation has finished installing on the engine
        // (the condition that normally triggers "unchanged - already playing").
        app.inflight.clear();
        app.audible_scene = Some(scene_id);
        app.installed_revision = Some(crate::app::source_revision(score));
        app.evaluated_source = Some(std::sync::Arc::from(score));
        app.snapshot = Some(crate::engine::StudioSnapshot {
            playing: true,
            ..Default::default()
        });
        assert!(
            app.install_would_be_redundant(scene_id, score),
            "precondition: normal non-collab path would consider this redundant"
        );

        // 2. Local user (sam) explicitly evaluates the unchanged score -> MUST evaluate
        // locally (never blocked as "unchanged - already playing"), and MUST NOT
        // re-broadcast an eval flash to peers since the room already evaluated this text!
        let before_inflight = app.inflight.len();
        app.evaluate_with(crate::app::LaunchRequest::default())
            .expect("explicit collab resume");
        assert!(
            !app.status.contains("unchanged - already playing"),
            "collab scene must not block local user after peer evaluated: {}",
            app.status
        );
        assert!(
            app.inflight.len() > before_inflight,
            "local evaluation must actually queue on the engine"
        );
        assert!(
            published.borrow().is_empty(),
            "resuming the room's already-evaluated score locally must not spam peers: {:?}",
            published.borrow()
        );

        // 3. Editing the score and evaluating DOES broadcast to peers and logs in Activity!
        let updated = r#"$: s("bd sd")"#;
        replace_current_source(&mut app, updated);
        app.evaluate_with(crate::app::LaunchRequest::default())
            .expect("explicit collab evaluation of changed score");
        assert_eq!(
            published.borrow().as_slice(),
            [updated],
            "evaluating changed collab score must publish to peers"
        );
        let shared = app.collab_sessions.get(&scene_id).expect("shared");
        assert!(
            shared
                .activity
                .iter()
                .any(|e| e.text == "sam ran the score"),
            "activity feed must log local user's new evaluation"
        );

        // 4. Switching to and playing a DIFFERENT local scene: a remote peer's
        // evaluation updates last_room_source and Activity without hijacking speakers!
        app.new_scene(false);
        let other_id = app.scenes.current().id;
        app.audible_scene = Some(other_id);
        app.snapshot = Some(crate::engine::StudioSnapshot {
            playing: true,
            ..Default::default()
        });
        let inflight_before = app.inflight.len();
        let peer_new_score = r#"$: s("hh*4")"#;
        script.borrow_mut().push_back(ScriptedStep {
            peers: None,
            status: None,
            event: crate::collab::CollabEvent::Evaluated {
                user: "bob".into(),
                body: peer_new_score.into(),
            },
        });
        app.pump_collab();
        assert_eq!(
            app.inflight.len(),
            inflight_before,
            "remote eval on background collab scene must not hijack audio from playing local scene"
        );
        let shared = app.collab_sessions.get(&scene_id).expect("shared");
        assert_eq!(shared.last_room_source.as_deref(), Some(peer_new_score));
        assert_eq!(
            shared.activity.back().expect("tail").text,
            "bob ran the score"
        );
    }

    #[test]
    fn collab_scene_disables_auto_evaluate_without_changing_global_setting() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut app = app_over(dir.path());
        app.ui_settings.auto_evaluate = true;
        replace_current_source(&mut app, r#"$: s("bd")"#);
        let (_left, _script, published) = in_a_room_full(
            &mut app,
            crate::collab::CollabDialect::Strudel,
            vec![],
            true,
        );
        let scene_id = app.scenes.current().id;

        // Pretend the scene is currently playing.
        app.audible_scene = Some(scene_id);
        app.snapshot = Some(crate::engine::StudioSnapshot {
            playing: true,
            ..Default::default()
        });
        app.inflight.clear();

        // Typing into the collab scene must NOT arm auto_evaluate_due or
        // trigger auto_evaluate/publish_evaluation, while keeping global setting true.
        app.auto_evaluate_due = false;
        let before_rev = app.scenes.current().editor.revision();
        replace_current_source(&mut app, r#"$: s("bd hh")"#);
        app.after_edit(scene_id, before_rev, false);
        assert!(
            !app.auto_evaluate_due,
            "editing a collab scene must not arm auto-evaluate"
        );
        app.auto_evaluate();
        assert!(
            app.inflight.is_empty(),
            "auto_evaluate must not queue evaluation on a collab scene"
        );
        assert!(
            published.borrow().is_empty(),
            "auto_evaluate must not broadcast to peers on a collab scene"
        );
        assert!(
            app.ui_settings.auto_evaluate,
            "global auto_evaluate preference must remain untouched"
        );

        // Explicit evaluate still runs and publishes cleanly.
        app.evaluate_with(crate::app::LaunchRequest::default())
            .expect("explicit collab evaluate");
        assert!(!app.inflight.is_empty());
        assert_eq!(published.borrow().as_slice(), [r#"$: s("bd hh")"#]);
    }

    #[test]
    fn collaboration_settings_tab_manages_zero_one_two_servers_dialects_and_persistence() {
        use crossterm::event::KeyCode;
        let dir = tempfile::tempdir().expect("temp dir");
        let mut app = app_over(dir.path());

        // Default list has 1 entry: Flok / wss://flok.cc / Strudel.
        let defaults = app.prefs.collab_servers();
        assert_eq!(defaults.len(), 1);
        assert_eq!(defaults[0].display_name(), "Flok");
        assert_eq!(defaults[0].platform, "relay");
        assert_eq!(defaults[0].server, "wss://flok.cc");
        assert_eq!(defaults[0].dialect, crate::collab::CollabDialect::Strudel);

        // Open Settings -> Collaboration tab and verify rendering: no actions box, footer hints present.
        app.toggle_settings_sheet();
        app.settings_sheet
            .as_mut()
            .expect("sheet")
            .show_page(crate::settings::SettingsPage::Collab);
        let frame = paint_frame(&mut app, 120, 32);
        assert!(frame.contains("collab"), "{frame}");
        assert!(frame.contains("display name"), "{frame}");
        assert!(frame.contains("wss://flok.cc"), "{frame}");
        assert!(frame.contains("subset: strudel"), "{frame}");
        assert!(frame.contains("a adds"), "{frame}");
        assert!(frame.contains("r resets"), "{frame}");
        assert!(!frame.contains("+ add"), "{frame}");
        assert!(!frame.contains("reset defaults"), "{frame}");

        // Move down to server 0 and toggle dialect with Space -> rustel.
        press(&mut app, KeyCode::Down, false);
        press(&mut app, KeyCode::Char(' '), false);
        assert_eq!(
            app.prefs.collab_servers()[0].dialect,
            crate::collab::CollabDialect::Rustel
        );

        // Duplicate name and duplicate URL (even with trailing slash / case difference) are rejected.
        assert!(app.submit_add_collab_server_name("flok").is_err());
        app.start_add_collab_server();
        assert!(matches!(
            app.set_prompt,
            Some((SetPrompt::PickCollabPlatform, _))
        ));
        app.choose_collab_platform_for_add("relay");
        assert!(matches!(
            app.set_prompt,
            Some((SetPrompt::AddCollabServerName, _))
        ));
        app.submit_add_collab_server_name("Studio Jam")
            .expect("accept distinct name");
        assert!(matches!(
            app.set_prompt,
            Some((SetPrompt::AddCollabServerUrl, _))
        ));
        assert!(
            app.submit_add_collab_server_url("WSS://FLOK.CC/").is_err(),
            "duplicate URL must be rejected"
        );
        app.submit_add_collab_server_url("wss://jam.example.org")
            .expect("accept distinct url");
        assert!(matches!(
            app.set_prompt,
            Some((SetPrompt::AddCollabServerDialect, _))
        ));
        app.finish_add_collab_server_dialect(crate::collab::CollabDialect::Rustel)
            .expect("finish add server");
        app.close_set_prompt();
        if let Some(sheet) = app.settings_sheet.as_mut() {
            sheet.collab_server_count = app.prefs.collab_servers().len();
        }
        assert_eq!(app.prefs.collab_servers().len(), 2);
        assert_eq!(app.prefs.collab_servers()[1].display_name(), "Studio Jam");
        assert_eq!(
            app.prefs.collab_servers()[1].dialect,
            crate::collab::CollabDialect::Rustel
        );

        // Renaming rejects collision with another entry, accepts a fresh name.
        assert!(app.finish_rename_collab_server(1, "Flok").is_err());
        app.finish_rename_collab_server(1, "Rustel Jam")
            .expect("rename server");
        assert_eq!(app.prefs.collab_servers()[1].display_name(), "Rustel Jam");

        // `d` on a server row asks for confirmation first; Esc cancels without deleting.
        press(&mut app, KeyCode::Char('d'), false);
        assert!(matches!(
            app.set_prompt,
            Some((SetPrompt::ConfirmRemoveCollabServer(0), _))
        ));
        press(&mut app, KeyCode::Esc, false);
        assert_eq!(app.prefs.collab_servers().len(), 2);

        // `r` asks for confirmation before resetting; Esc cancels without resetting.
        press(&mut app, KeyCode::Char('r'), false);
        assert!(matches!(
            app.set_prompt,
            Some((SetPrompt::ConfirmResetCollabServers, _))
        ));
        press(&mut app, KeyCode::Esc, false);
        assert_eq!(app.prefs.collab_servers().len(), 2);

        // With 2 entries, Create / Join opens a server picker.
        app.close_settings_sheet();
        app.new_collab_session();
        assert!(matches!(
            app.set_prompt,
            Some((
                SetPrompt::PickCollabServer(super::CollabPickIntent::Host),
                _
            ))
        ));
        app.close_set_prompt();
        app.start_join_collab_session();
        assert!(matches!(
            app.set_prompt,
            Some((
                SetPrompt::PickCollabServer(super::CollabPickIntent::Join),
                _
            ))
        ));
        app.close_set_prompt();

        // Remove both entries down to 0, serialize & deserialize -> 0 entries persist!
        app.remove_collab_server(1);
        app.remove_collab_server(0);
        assert!(app.prefs.collab_servers().is_empty());
        let json = serde_json::to_string(&app.prefs).expect("serialize prefs");
        let reloaded: crate::prefs::StudioPrefs =
            serde_json::from_str(&json).expect("deserialize prefs");
        assert!(
            reloaded.collab_servers().is_empty(),
            "0 configured servers must survive persistence"
        );

        // Confirmed reset via Settings > `r` -> Enter restores default Flok.
        app.toggle_settings_sheet();
        app.settings_sheet
            .as_mut()
            .expect("sheet")
            .show_page(crate::settings::SettingsPage::Collab);
        press(&mut app, KeyCode::Char('r'), false);
        assert!(matches!(
            app.set_prompt,
            Some((SetPrompt::ConfirmResetCollabServers, _))
        ));
        press(&mut app, KeyCode::Enter, false);
        let restored = app.prefs.collab_servers();
        assert_eq!(restored.len(), 1);
        assert_eq!(restored[0].display_name(), "Flok");
        assert_eq!(restored[0].server, "wss://flok.cc");
        assert_eq!(restored[0].dialect, crate::collab::CollabDialect::Strudel);
    }

    #[test]
    fn per_server_dialect_enforces_strudel_subset_or_allows_full_rustel() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut app = app_over(dir.path());

        let pure = std::sync::Arc::<str>::from(
            "register('myGain', (g, pat) => pat.gain(g))\n$: s(\"bd sd\").myGain(0.5)",
        );
        let rustel_only = std::sync::Arc::<str>::from(r#"loadCSound("instr 1\nendin")"#);

        // 1. Strudel-subset session refuses Rustel-only calls and allows pure web-Strudel.
        let (_left, _) = in_a_room_with(&mut app, crate::collab::CollabDialect::Strudel, vec![]);
        assert!(app.is_current_web_strudel_compat());
        let rev = app.scenes.current().editor.revision();
        assert!(!app.refuse_unclean(rev, &pure));
        assert!(app.refuse_unclean(rev, &rustel_only));
        assert!(
            app.status.contains("Rustel-only"),
            "refusal status should explain Rustel-only incompatibility: {}",
            app.status
        );

        // 2. Rustel-subset session allows Rustel-only calls!
        app.leave_current_collab_session();
        let (_left2, _) = in_a_room_with(&mut app, crate::collab::CollabDialect::Rustel, vec![]);
        assert!(!app.is_current_web_strudel_compat());
        let rev2 = app.scenes.current().editor.revision();
        assert!(
            !app.refuse_unclean(rev2, &rustel_only),
            "Rustel-subset session must allow Rustel-only features"
        );
    }

    #[test]
    fn top_right_dialect_flips_between_strudel_and_rustel_and_keeps_register_as_strudel() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut app = app_over(dir.path());

        // 1. Pure web-Strudel score shows `· strudel`.
        replace_current_source(&mut app, r#"$: note("c3 e3 g3").s("sawtooth").lpf(1200)"#);
        assert!(!app.current_scene_uses_rustel_dialect());
        let mut terminal = Terminal::new(TestBackend::new(120, 24)).expect("test terminal");
        let started = Instant::now();
        terminal
            .draw(|frame| app.paint_into(frame, started).expect("paint frame"))
            .expect("draw frame");
        let text = buffer_text(terminal.backend().buffer());
        assert!(
            text.contains("· strudel"),
            "expected `· strudel` in header:\n{text}"
        );

        // 2. Score using `register(...)` and calling its custom helper STILL shows `· strudel`.
        replace_current_source(
            &mut app,
            "register('warm', (x, pat) => pat.lpf(x))\n$: note(\"c3\").s(\"sawtooth\").warm(800)",
        );
        assert!(!app.current_scene_uses_rustel_dialect());

        // 3. Score calling a Rustel-only feature (`loadCSound` / `vsti` / `limit`) flips to `· rustel`.
        replace_current_source(&mut app, r#"$: note("c3 e3").vsti("Surge XT")"#);
        assert!(app.current_scene_uses_rustel_dialect());
        terminal
            .draw(|frame| app.paint_into(frame, started).expect("paint frame"))
            .expect("draw frame");
        let text = buffer_text(terminal.backend().buffer());
        assert!(
            text.contains("· rustel"),
            "expected `· rustel` in header:\n{text}"
        );
    }

    #[test]
    fn reference_and_autocomplete_dim_and_strikethrough_rustel_only_entries_in_compat_mode() {
        let reference = Reference::load(|_| true);
        let theme = Theme::built_in_default();
        let area = Rect::new(0, 0, 72, 20);

        // 1. In Web-Strudel compat mode: `loadCSound` is dimmed + crossed out with `[Rustel only]`.
        let mut compat_panel = ReferencePanel::browse_for(&reference, "loadCSound");
        compat_panel.web_strudel_compat = true;
        compat_panel.refresh(&reference);

        let mut compat_buf = Buffer::empty(area);
        ReferenceView::test_default(&reference, &compat_panel, &theme)
            .render(area, &mut compat_buf);
        let text = buffer_text(&compat_buf);
        assert!(
            text.contains("[Rustel only]"),
            "expected [Rustel only] tag in compat reference view:\n{text}"
        );

        // Locate the list row drawing `loadCSound` (skipping the `search:` row) and assert DIM + CROSSED_OUT.
        let mut found_crossed_out = false;
        for y in 3..area.height {
            let row: String = (0..area.width)
                .map(|x| compat_buf.cell((x, y)).expect("cell").symbol())
                .collect();
            if let Some(col) = row.find("loadCSound") {
                let cell = compat_buf.cell((col as u16, y)).expect("name cell");
                assert!(
                    cell.modifier.contains(Modifier::CROSSED_OUT),
                    "loadCSound should be CROSSED_OUT in compat mode"
                );
                assert!(
                    cell.modifier.contains(Modifier::DIM),
                    "loadCSound should be DIM in compat mode"
                );
                assert_eq!(cell.fg, theme.muted);
                found_crossed_out = true;
                break;
            }
        }
        assert!(found_crossed_out, "did not find loadCSound row in:\n{text}");

        // 2. Standard web-Strudel entries (`lpf`) are NOT crossed out in compat mode,
        //    and rank ahead of Rustel-only entries (like `limit`) when querying `"l"`.
        let mut sorted_panel = ReferencePanel::browse_for(&reference, "l");
        sorted_panel.web_strudel_compat = true;
        sorted_panel.refresh(&reference);
        let first_rustel = sorted_panel
            .results
            .iter()
            .position(|&idx| reference.entry(idx).is_some_and(|e| e.is_rustel_only()));
        let last_compat_before_extended = sorted_panel
            .results
            .iter()
            .take(first_rustel.unwrap_or(sorted_panel.results.len()))
            .all(|&idx| reference.entry(idx).is_some_and(|e| !e.is_rustel_only()));
        assert!(
            last_compat_before_extended,
            "web-Strudel entries must rank ahead of Rustel-only entries"
        );

        // 3. In normal Rustel mode (`web_strudel_compat == false`), `loadCSound` is NOT crossed out.
        let normal_panel = ReferencePanel::browse_for(&reference, "loadCSound");
        let mut normal_buf = Buffer::empty(area);
        ReferenceView::test_default(&reference, &normal_panel, &theme)
            .render(area, &mut normal_buf);
        let normal_text = buffer_text(&normal_buf);
        assert!(
            !normal_text.contains("[Rustel only]"),
            "normal Rustel mode should not show [Rustel only]:\n{normal_text}"
        );
        for y in 3..area.height {
            let row: String = (0..area.width)
                .map(|x| normal_buf.cell((x, y)).expect("cell").symbol())
                .collect();
            if let Some(col) = row.find("loadCSound") {
                let cell = normal_buf.cell((col as u16, y)).expect("name cell");
                assert!(
                    !cell.modifier.contains(Modifier::CROSSED_OUT),
                    "loadCSound must not be crossed out in normal Rustel mode"
                );
                break;
            }
        }
    }

    #[test]
    fn strudel_subset_collab_blocks_eval_restart_and_rewind_on_play() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut app = app_over(dir.path());
        replace_current_source(&mut app, r#"$: s("bd")"#);

        // Local scene allows rewind on play and rewind update.
        assert!(app.current_scene_capabilities().allow_eval_restart);
        app.toggle_scene_rewind();
        assert!(app.scenes.current().rewind);

        // Joining a strudel-subset collab session disables both menu actions,
        // refuses toggling rewind, and refuses explicit rewind updates.
        let (_left, _) = in_a_room_with(&mut app, crate::collab::CollabDialect::Strudel, vec![]);
        assert!(!app.current_scene_capabilities().allow_eval_restart);
        let menus = app.menus();
        let scene_menu = menus.iter().find(|m| m.title == "Scene").expect("Scene");
        let transport_menu = menus
            .iter()
            .find(|m| m.title == "Transport")
            .expect("Transport");
        assert!(
            !scene_menu
                .items
                .iter()
                .find(|i| i.id() == Some(crate::menu::MenuAction::SceneRewind))
                .expect("Rewind on play")
                .enabled
        );
        assert!(
            !transport_menu
                .items
                .iter()
                .find(|i| i.id() == Some(crate::menu::MenuAction::RewindUpdate))
                .expect("Rewind update")
                .enabled
        );

        let inflight_before = app.inflight.len();
        app.evaluate_with(crate::app::evaluation::LaunchRequest {
            rewind: true,
            ..Default::default()
        })
        .expect("evaluate_with");
        assert_eq!(app.inflight.len(), inflight_before);
        assert!(
            app.status.contains("unavailable"),
            "unexpected status: {}",
            app.status
        );

        // Even with scene.rewind set from before joining, normal eval does not rewind.
        app.evaluate_with(crate::app::evaluation::LaunchRequest::default())
            .expect("normal eval");
        assert!(
            !app.pending_evaluation.as_ref().is_some_and(|p| p.rewind),
            "strudel-subset collab eval must not inherit scene.rewind"
        );

        // Rustel-subset collab keeps eval restart enabled.
        app.leave_current_collab_session();
        let (_left_r, _) = in_a_room_with(&mut app, crate::collab::CollabDialect::Rustel, vec![]);
        assert!(app.current_scene_capabilities().allow_eval_restart);
    }

    /// Hosting starts a session in the scene's language, and a language a
    /// session does not play asks nobody for a name.
    #[test]
    fn hosting_refuses_a_language_a_session_does_not_play() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut app = app_over(dir.path());
        app.set_scene_language(Language::Tidal);
        app.new_collab_session();
        assert!(app.pending_session.is_none());
        assert_eq!(app.status, "shared sessions play Strudel for now");

        app.set_scene_language(Language::Strudel);
        app.new_collab_session();
        assert!(matches!(
            app.pending_session,
            Some(super::PendingSession::New {
                language: Language::Strudel,
                ..
            })
        ));
    }

    #[test]
    fn leaving_a_session_withdraws_its_score_while_setup_finishes() {
        use crate::app::tests::support::settle;
        use crate::collab::{CollabDialect, CollabEvent};
        use crate::prebake::{PrebakeScope, PrebakeVerdict};

        let dir = tempfile::tempdir().expect("temp dir");
        let mut app = app_over(dir.path());
        app.scenes
            .set_local_prebake("globalThis.pulse = () => note('c3')");
        let score = "$: pulse()";
        replace_current_source(&mut app, score);
        let (_, script) = in_a_room_with(&mut app, CollabDialect::Rustel, vec![]);
        script.borrow_mut().push_back(ScriptedStep {
            peers: None,
            status: None,
            event: CollabEvent::Evaluated {
                user: "peer".into(),
                body: score.into(),
            },
        });
        app.pump_collab();
        assert!(app.deferred_score_update.is_none());
        app.leave_current_collab_session();
        settle(&mut app);

        assert_eq!(
            app.prebake_rows()[PrebakeScope::Local.index()].verdict,
            PrebakeVerdict::Unchecked
        );
        assert_eq!(app.scenes.current().editor.source(), score);
    }

    #[test]
    fn setup_reuses_shared_permissions_after_leaving_until_the_player_evaluates() {
        use crate::app::tests::support::sounding;
        use crate::app::{LaunchRequest, PrebakeRequest, StudioControlEvent};
        use crate::prebake::PrebakeScope;
        use crate::worker::PrebakeOutcome;
        use rustel_runtime::ScoreOrigin;
        use rustel_runtime::ui_events::visual_layout_with_live_numbers;

        let dir = tempfile::tempdir().expect("temp dir");
        let mut app = app_over(dir.path());
        let score = "note(60)";
        replace_current_source(&mut app, score);
        in_a_room(&mut app);
        app.evaluate_with(LaunchRequest::default()).unwrap();
        let layout = visual_layout_with_live_numbers(score, Language::Strudel, 4, &[]).unwrap();
        app.handle_control(StudioControlEvent::Layout(layout, ScoreOrigin::Shared));
        app.inflight.clear();
        app.snapshot = Some(sounding(true, false));
        app.leave_current_collab_session();

        app.prebake_inflight = Some(PrebakeRequest {
            request_id: 42,
            scope: PrebakeScope::Global,
            source: "globalThis.g = 1".into(),
            reinstall_after: true,
        });
        app.handle_prebake(PrebakeOutcome {
            request_id: 42,
            scope: PrebakeScope::Global,
            result: Ok(()),
            defined_names: None,
        });
        let sent_origin = |app: &crate::app::App| {
            app.pending_evaluation
                .iter()
                .chain(app.inflight.values())
                .max_by_key(|sent| sent.request_id)
                .unwrap()
                .origin
        };
        assert_eq!(sent_origin(&app), ScoreOrigin::Shared);
        app.inflight.clear();
        app.pending_evaluation = None;
        app.evaluate_with(LaunchRequest::default()).unwrap();
        assert_eq!(sent_origin(&app), ScoreOrigin::Own);
    }

    #[test]
    fn a_peer_evaluation_plays_only_text_the_session_has() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut app = app_over(dir.path());
        replace_current_source(&mut app, "$: s(\"bd\")");
        let (_left, _) = in_a_room_with(&mut app, crate::collab::CollabDialect::Rustel, vec![]);
        let id = app.scenes.current().id;
        let waited = Instant::now() - super::TEXT_WAIT;
        let plays = |app: &mut crate::app::App, body: &str| {
            app.inflight.clear();
            app.pending_evaluation = None;
            let shared = app.collab_sessions.get_mut(&id).expect("shared");
            shared.played = None;
            shared.heard = Some(("mallory".into(), body.into(), waited));
            app.play_heard_evaluation(id);
            !app.inflight.is_empty() || app.pending_evaluation.is_some()
        };
        assert!(!plays(&mut app, "await loadCsound(`instr 1\nendin`)"));
        assert!(plays(&mut app, "$: s(\"bd\")"));
    }

    #[test]
    fn a_room_scene_evaluates_as_shared_text_whatever_the_dialect() {
        let origin_sent = |app: &mut crate::app::App| {
            app.inflight.clear();
            app.evaluate_with(crate::app::LaunchRequest::default())
                .expect("evaluate");
            app.inflight
                .values()
                .next()
                .map(|sent| sent.origin)
                .expect("sent to the engine")
        };
        for dialect in [
            crate::collab::CollabDialect::Strudel,
            crate::collab::CollabDialect::Rustel,
        ] {
            let dir = tempfile::tempdir().expect("temp dir");
            let mut app = app_over(dir.path());
            replace_current_source(&mut app, "$: s(\"bd\")");
            assert_eq!(origin_sent(&mut app), rustel_runtime::ScoreOrigin::Own);
            app.new_scene(false);
            replace_current_source(&mut app, "$: s(\"bd sd\")");
            let (_left, _) = in_a_room_with(&mut app, dialect, vec![]);
            assert_eq!(origin_sent(&mut app), rustel_runtime::ScoreOrigin::Shared);
        }
    }

    #[test]
    fn samples_tab_dims_tags_sorts_last_and_refuses_local_only_sounds_in_rooms() {
        use crate::reference::{PanelAction, Reference, ReferencePanel, ReferenceView, Tab};
        use ratatui::buffer::Buffer;
        use ratatui::layout::Rect;
        use ratatui::style::Modifier;
        use ratatui::widgets::Widget;
        use rustel_runtime::samples::{SoundCategory, SoundEntry, SoundOrigin};

        let reference = Reference::load(|_| true);
        let theme = crate::theme::Theme::built_in_default();
        let mut panel = ReferencePanel::browse(&reference);
        panel.tab = Tab::Samples;
        panel.sounds = vec![
            SoundEntry {
                name: "mykick".into(),
                variants: 1,
                variant_names: Vec::new(),
                origin: SoundOrigin::Global,
                category: SoundCategory::Mine,
                location: None,
                import: Some("github:user/kit".into()),
            },
            SoundEntry {
                name: "bd".into(),
                variants: 4,
                variant_names: Vec::new(),
                origin: SoundOrigin::Default,
                category: SoundCategory::Drums,
                location: None,
                import: None,
            },
        ];

        // In a room with no score imports: `mykick` is local-only and cannot be inserted.
        panel.set_room(Some(Vec::new()));
        assert!(panel.sound_local_only(&panel.sounds[0]));
        assert!(!panel.sound_local_only(&panel.sounds[1]));

        // Search puts `bd` or room-playable sounds before local-only ones, renders `[local only]`
        // with DIM + CROSSED_OUT, and refuses Enter insert on `mykick`.
        panel.sound_query = "mykick".into();
        panel.refresh_sounds();
        let area = Rect::new(0, 0, 80, 18);
        let mut buf = Buffer::empty(area);
        ReferenceView::test_default(&reference, &panel, &theme).render(area, &mut buf);
        let rendered = buffer_text(&buf);
        assert!(
            rendered.contains("[local only]"),
            "expected [local only] tag in Samples tab:\n{rendered}"
        );
        let mut found_crossed = false;
        for y in 3..area.height {
            let row: String = (0..area.width)
                .map(|x| buf.cell((x, y)).expect("cell").symbol())
                .collect();
            if row.contains("[local only]")
                && let Some(col) = row.find("mykick")
            {
                let cell = buf.cell((col as u16, y)).expect("cell");
                assert!(cell.modifier.contains(Modifier::CROSSED_OUT));
                found_crossed = true;
                break;
            }
        }
        assert!(found_crossed, "mykick row not found:\n{rendered}");
        assert_eq!(panel.confirm(&reference), PanelAction::Nothing);

        // Once the room score explicitly imports `github:user/kit`, `mykick` unlocks!
        let imports = rustel_runtime::sounds::samples_imports("samples('github:user/kit')");
        panel.set_room(Some(imports));
        assert!(!panel.sound_local_only(&panel.sounds[0]));
        assert_eq!(
            panel.confirm(&reference),
            PanelAction::Copy("mykick".into())
        );
    }
}
