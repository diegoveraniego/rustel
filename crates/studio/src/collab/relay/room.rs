//! One relay pane as Studio sees it: the shared document, the people in it,
//! and the evaluations they send.
//!
//! The room lives on the interface thread beside the editor, so the editor
//! text and the shared text always change in the same order. The network
//! thread only carries frames to and from it.

use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use serde::Deserialize;

use super::target::{default_target, language_of};
use crate::collab::{ByteEdit, CollabDialect, Peer};
use yrs::sync::{Awareness, DefaultProtocol, Message, Protocol, SyncMessage};
use yrs::types::Delta;
use yrs::types::text::TextEvent;
use yrs::undo::Options as UndoOptions;
use yrs::updates::decoder::Decode;
use yrs::updates::encoder::Encode;
use yrs::{
    Assoc, Doc, GetString, IndexedSequence, Map, MapRef, Observable, OffsetKind, Options, Origin,
    ReadTxn, StickyIndex, Text, TextRef, Transact, UndoManager,
};

/// The Flok web client's palette: each person's caret colour, and the light
/// one their selection takes.
pub const PALETTE: [&str; 8] = [
    "#30bced", "#6eeb83", "#ffbc42", "#ecd444", "#ee6352", "#9ac2c9", "#8acb88", "#1be7ff",
];

/// The origin of text this Studio typed. The change observer skips it,
/// because the editor already holds that text.
const LOCAL: &str = "rustel";

/// Presence is renewed this often: a browser forgets a person it has not
/// heard from for 30 s.
const RENEW_EVERY: Duration = Duration::from_secs(15);

/// Typing within this many milliseconds undoes as one step, as in the web
/// client.
const UNDO_CAPTURE_MS: u64 = 500;

/// An evaluation someone sent, or this Studio sends, for one pane.
#[derive(Clone, Debug, PartialEq, serde::Serialize, Deserialize)]
pub struct EvalMessage {
    #[serde(rename = "docId")]
    pub doc_id: String,
    pub body: String,
    pub user: String,
    #[serde(default)]
    pub mode: String,
    #[serde(default)]
    pub from: Option<u32>,
    #[serde(default)]
    pub to: Option<u32>,
}

/// What a frame from the server changed.
#[derive(Debug, Default)]
pub struct Received {
    /// Frames owed back to the server.
    pub replies: Vec<Vec<u8>>,
    /// Text other people typed, for the editor.
    pub edits: Vec<ByteEdit>,
    /// Who is here or where their caret is changed.
    pub peers_changed: bool,
    /// The pane was bound by this frame: its whole text, which replaces
    /// whatever the scene held.
    pub joined: Option<String>,
    /// A change to the subset of an already bound pane.
    pub subset: Option<CollabDialect>,
    /// The remote document exceeded the editor's maximum size.
    pub oversized: bool,
}

/// The pane this room asked for.
#[derive(Clone, Debug)]
pub struct PaneWish {
    /// The relay target of the language this Studio starts the session in,
    /// or `None` to take a pane of any target it plays.
    pub target: Option<&'static str>,
    /// The subset a pane this Studio makes starts with, or `None` to take
    /// the subset of the pane it finds.
    pub subset: Option<CollabDialect>,
    pub doc_id: Option<String>,
}

/// The document map that holds each pane's subset, by pane id. The Strudel
/// web page reads only its own maps, so it never sees this one.
const SUBSETS: &str = "subsets";

pub struct Room {
    awareness: Awareness,
    wish: PaneWish,
    pane: Option<(String, TextRef)>,
    /// The relay target of the bound pane.
    pane_target: Option<String>,
    undo: Option<UndoManager>,
    /// The pane text as the editor holds it.
    mirror: String,
    /// One entry per remote transaction: its walk over the text.
    changes: Receiver<Vec<Change>>,
    change_sender: Sender<Vec<Change>>,
    name: String,
    colour: &'static str,
    caret: Option<(u32, u32)>,
    renewed: Instant,
    renewals: u64,
    peers: Vec<Peer>,
    sync_bytes_since_check: usize,
}

/// A remote change in UTF-16 units, as Yjs counts them.
enum Change {
    Retain(u32),
    Insert(String),
    Delete(u32),
}

#[derive(Deserialize)]
struct PeerState {
    user: Option<PeerUser>,
    /// Read on its own, so a caret this client cannot place still leaves
    /// the person in the list.
    cursor: Option<serde_json::Value>,
    #[serde(rename = "hiddenCaret", default)]
    hidden_caret: bool,
}

#[derive(Deserialize)]
struct PeerUser {
    name: Option<String>,
    color: Option<String>,
    /// Set by Studio, which moves off a colour someone else has. A browser
    /// never does.
    #[serde(default)]
    rustel: bool,
}

#[derive(Deserialize)]
struct PeerCursor {
    anchor: StickyIndex,
    head: StickyIndex,
}

impl Room {
    pub fn new(name: String, wish: PaneWish) -> Self {
        let doc = Doc::with_options(Options {
            offset_kind: OffsetKind::Utf16,
            ..Options::default()
        });
        let colour = PALETTE[(doc.client_id().get() % PALETTE.len() as u64) as usize];
        let (change_sender, changes) = channel();
        let mut room = Self {
            awareness: Awareness::new(doc),
            wish,
            pane: None,
            pane_target: None,
            undo: None,
            mirror: String::new(),
            changes,
            change_sender,
            name,
            colour,
            caret: None,
            renewed: Instant::now(),
            renewals: 0,
            peers: Vec::new(),
            sync_bytes_since_check: 0,
        };
        room.publish_presence();
        room
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn colour(&self) -> &'static str {
        self.colour
    }

    pub fn pane_id(&self) -> Option<&str> {
        self.pane.as_ref().map(|(id, _)| id.as_str())
    }

    /// The relay target of the bound pane, once the document has arrived.
    pub fn pane_target(&self) -> Option<&str> {
        self.pane_target.as_deref()
    }

    /// The subset of the bound pane, if its host wrote one. Read from the
    /// document each time: the host's write can arrive after the bind.
    pub fn pane_subset(&self) -> Option<CollabDialect> {
        let (id, _) = self.pane.as_ref()?;
        let txn = self.awareness.doc().transact();
        let subsets = txn.get_map(SUBSETS)?;
        let subset = subsets.get(&txn, id)?;
        CollabDialect::from_label(&subset.to_string(&txn))
    }

    pub fn peers(&self) -> &[Peer] {
        &self.peers
    }

    /// The frames a fresh connection starts with: what this document has,
    /// and who this is. Only this Studio's own presence goes out: the
    /// others' is the server's to send, and a copy kept from before a drop
    /// would bring back people who left meanwhile.
    pub fn opening(&self) -> Vec<Vec<u8>> {
        let state = self.awareness.doc().transact().state_vector();
        let mut frames = vec![Message::Sync(SyncMessage::SyncStep1(state)).encode_v1()];
        frames.extend(self.presence_frame());
        frames
    }

    /// Replace missed deltas with the whole document and the current local presence.
    pub fn resync(&self) -> Vec<Vec<u8>> {
        let update = self
            .awareness
            .doc()
            .transact()
            .encode_state_as_update_v1(&yrs::StateVector::default());
        let mut frames = vec![Message::Sync(SyncMessage::Update(update)).encode_v1()];
        // A reconnect's opening request can still be in the queue we replace.
        frames.extend(self.opening());
        frames
    }

    /// The connection dropped: the people in the room are unknown until
    /// the server says again.
    pub fn forget_peers(&mut self) -> bool {
        let local = self.awareness.client_id();
        let others = self
            .awareness
            .iter()
            .map(|(client, _)| client)
            .filter(|client| *client != local)
            .collect::<Vec<_>>();
        for client in others {
            self.awareness.remove_state(client);
        }
        self.refresh_peers()
    }

    /// The pane's text as the editor should hold it.
    pub fn text(&self) -> &str {
        &self.mirror
    }

    /// Take one frame from the server.
    pub fn receive(&mut self, frame: &[u8]) -> Received {
        let mut received = Received::default();
        if frame.len() > MAX_ROOM_FRAME_BYTES {
            received.oversized = true;
            return received;
        }
        let Ok(message) = Message::decode_v1(frame) else {
            return received;
        };
        let first_sync =
            self.pane.is_none() && matches!(message, Message::Sync(SyncMessage::SyncStep2(_)));
        let previous_subset = (self.pane.is_some()
            && matches!(
                message,
                Message::Sync(SyncMessage::SyncStep2(_) | SyncMessage::Update(_))
            ))
        .then(|| self.pane_subset().unwrap_or_default());
        let presence = matches!(message, Message::Awareness(_));
        if presence && frame.len() > MAX_AWARENESS_BYTES {
            return received;
        }
        let handled = match DefaultProtocol.handle_message(&mut self.awareness, message) {
            Ok(Some(reply)) => {
                received.replies.push(reply.encode_v1());
                true
            }
            Ok(None) => true,
            Err(_) => false,
        };
        if !handled {
            return received;
        }
        if presence {
            self.trim_awareness();
        } else {
            self.sync_bytes_since_check = self.sync_bytes_since_check.saturating_add(frame.len());
            if self.sync_bytes_since_check >= MAX_ROOM_DOC_BYTES {
                self.sync_bytes_since_check = 0;
                let encoded = self
                    .awareness
                    .doc()
                    .transact()
                    .encode_state_as_update_v1(&yrs::StateVector::default());
                if encoded.len() > MAX_ROOM_FRAME_BYTES {
                    received.oversized = true;
                    return received;
                }
            }
        }
        if first_sync {
            received.replies.extend(self.bind());
            let text = self.pane_text();
            if text.len() > MAX_ROOM_DOC_BYTES {
                received.oversized = true;
                return received;
            }
            self.mirror = text;
            received.joined = Some(self.mirror.clone());
            // What arrived with the first sync is in the mirror already.
            while self.changes.try_recv().is_ok() {}
        } else {
            received.edits = self.drain_changes();
            if self.mirror.len() > MAX_ROOM_DOC_BYTES {
                received.edits.clear();
                received.oversized = true;
                return received;
            }
            if let Some(previous) = previous_subset {
                let subset = self.pane_subset().unwrap_or_default();
                received.subset = (subset != previous).then_some(subset);
            }
        }
        if presence || !received.edits.is_empty() || received.joined.is_some() {
            received.peers_changed = self.refresh_peers();
        }
        if presence && let Some(frame) = self.settle_colour() {
            received.replies.push(frame);
            received.peers_changed = true;
        }
        received
    }

    fn trim_awareness(&mut self) {
        let local = self.awareness.client_id();
        let mut others: Vec<_> = self
            .awareness
            .iter()
            .map(|(client, _)| client)
            .filter(|&client| client != local)
            .collect();
        if others.len() <= MAX_AWARENESS_CLIENTS {
            return;
        }
        others.sort_by_key(|client| client.get());
        for client in others.into_iter().skip(MAX_AWARENESS_CLIENTS) {
            self.awareness.remove_state(client);
        }
    }

    /// Two people in one colour look like one. Studio moves off a colour
    /// someone else has: always for a browser, which never moves, and for
    /// another Studio only when that one has the lower client id, so the
    /// two never chase each other. Returns the presence frame after a move.
    fn settle_colour(&mut self) -> Option<Vec<u8>> {
        let local = self.awareness.client_id().get();
        let others = self
            .awareness
            .iter()
            .filter(|(client, _)| client.get() != local)
            .filter_map(|(client, state)| {
                let state: PeerState = serde_json::from_str(state.data.as_deref()?).ok()?;
                let user = state.user?;
                Some((client.get(), user.color?, user.rustel))
            })
            .collect::<Vec<_>>();
        let clash = others.iter().any(|(client, colour, studio)| {
            colour.eq_ignore_ascii_case(self.colour) && (!studio || *client < local)
        });
        if !clash {
            return None;
        }
        self.colour = PALETTE.into_iter().find(|free| {
            !others
                .iter()
                .any(|(_, colour, _)| colour.eq_ignore_ascii_case(free))
        })?;
        self.publish_presence();
        self.presence_frame()
    }

    /// Bring the shared text up to the editor's. Returns the update frame.
    pub fn local_text(&mut self, text: &str) -> Option<Vec<u8>> {
        let (_, pane) = self.pane.as_ref()?;
        let diff = crate::collab::diff::minimal_diff(&self.mirror, text)?;
        let doc = self.awareness.doc();
        let mut txn = doc.transact_mut_with(LOCAL);
        if diff.delete_utf16 > 0 {
            pane.remove_range(&mut txn, diff.start_utf16, diff.delete_utf16);
        }
        if !diff.insert.is_empty() {
            pane.insert(&mut txn, diff.start_utf16, diff.insert);
        }
        let update = txn.encode_update_v1();
        drop(txn);
        self.mirror.replace_range(
            diff.start_byte..diff.start_byte + diff.delete_bytes,
            diff.insert,
        );
        // Text typed before someone's caret moves it.
        self.refresh_peers();
        Some(Message::Sync(SyncMessage::Update(update)).encode_v1())
    }

    /// Undo this Studio's last edit, and only its own. The text change
    /// comes back as edits, the way a remote one does.
    pub fn undo(&mut self) -> Option<(Vec<ByteEdit>, Vec<u8>)> {
        self.replay(|undo| undo.undo_blocking())
    }

    pub fn redo(&mut self) -> Option<(Vec<ByteEdit>, Vec<u8>)> {
        self.replay(|undo| undo.redo_blocking())
    }

    fn replay(
        &mut self,
        step: impl FnOnce(&mut UndoManager) -> bool,
    ) -> Option<(Vec<ByteEdit>, Vec<u8>)> {
        let before = self.awareness.doc().transact().state_vector();
        if !step(self.undo.as_mut()?) {
            return Some((Vec::new(), Vec::new()));
        }
        let update = self.awareness.doc().transact().encode_diff_v1(&before);
        let edits = self.drain_changes();
        self.refresh_peers();
        Some((
            edits,
            Message::Sync(SyncMessage::Update(update)).encode_v1(),
        ))
    }

    /// Say where this Studio's caret is. Returns the presence frame when
    /// it moved.
    pub fn local_caret(&mut self, anchor: usize, head: usize) -> Option<Vec<u8>> {
        self.pane.as_ref()?;
        let caret = (utf16_at(&self.mirror, anchor), utf16_at(&self.mirror, head));
        if self.caret == Some(caret) {
            return None;
        }
        self.caret = Some(caret);
        self.publish_presence();
        self.presence_frame()
    }

    /// Renew this Studio's presence before the browsers forget it.
    ///
    /// A relay server passes presence on only when it changes, so the
    /// renewal carries a count that does. People who go quiet are not
    /// timed out here for the same reason: their renewals never arrive,
    /// and the server says when they leave.
    pub fn tick(&mut self, now: Instant) -> Option<Vec<u8>> {
        if now.duration_since(self.renewed) < RENEW_EVERY {
            return None;
        }
        self.renewed = now;
        self.renewals = self.renewals.wrapping_add(1);
        self.publish_presence();
        self.presence_frame()
    }

    /// The frame that tells the room this Studio left.
    pub fn leaving(&mut self) -> Option<Vec<u8>> {
        let local = self.awareness.client_id();
        self.awareness.remove_state(local);
        let update = self.awareness.update_with_clients([local]).ok()?;
        Some(Message::Awareness(update).encode_v1())
    }

    /// The evaluation message for text this Studio plays, in the web
    /// client's shape.
    pub fn evaluation(&self, body: &str) -> Option<EvalMessage> {
        let id = self.pane_id()?;
        Some(EvalMessage {
            doc_id: id.to_owned(),
            body: body.to_owned(),
            user: self.name.clone(),
            mode: "web".into(),
            from: Some(0),
            to: Some(body.encode_utf16().count() as u32),
        })
    }

    fn publish_presence(&mut self) {
        let mut state = serde_json::json!({
            "user": {
                "name": self.name,
                "color": self.colour,
                "colorLight": format!("{}33", self.colour),
                "rustel": true,
            },
            "hiddenCaret": false,
            "renewal": self.renewals,
        });
        if let (Some((id, pane)), Some((anchor, head))) = (&self.pane, self.caret) {
            let txn = self.awareness.doc().transact();
            let index = |at: u32| {
                let sticky = pane.sticky_index(&txn, at, Assoc::After)?;
                Some(web_position(&sticky, id))
            };
            if let (Some(anchor), Some(head)) = (index(anchor), index(head)) {
                state["cursor"] = serde_json::json!({ "anchor": anchor, "head": head });
            }
        }
        let _ = self.awareness.set_local_state(state);
    }

    fn presence_frame(&self) -> Option<Vec<u8>> {
        let update = self
            .awareness
            .update_with_clients([self.awareness.client_id()])
            .ok()?;
        Some(Message::Awareness(update).encode_v1())
    }

    /// Choose the pane once the server's document has arrived: the one asked
    /// for, else the first of the wished target, or of any target Studio
    /// plays when none is wished, else a new one. Returns the update that
    /// creates a pane, when one was made.
    fn bind(&mut self) -> Option<Vec<u8>> {
        let doc = self.awareness.doc().clone();
        let targets: MapRef = doc.get_or_insert_map("targets");
        let subsets: MapRef = doc.get_or_insert_map(SUBSETS);
        // A new pane plays the wished target, else the default one.
        let new_target = self.wish.target.unwrap_or_else(default_target);
        let (id, target, created) = {
            let txn = doc.transact();
            let mut panes = targets
                .iter(&txn)
                .map(|(id, target)| (id.to_owned(), target.to_string(&txn)))
                .collect::<Vec<_>>();
            panes.sort_by(|a, b| pane_order(&a.0, &b.0));
            let wished = |target: &str| match self.wish.target {
                Some(wish) => target.eq_ignore_ascii_case(wish),
                None => language_of(target).is_some(),
            };
            let existing = match &self.wish.doc_id {
                Some(id) => panes.iter().find(|(pane, _)| pane == id),
                None => panes.iter().find(|(_, target)| wished(target)),
            };
            match (existing, &self.wish.doc_id) {
                (Some((id, target)), _) => (id.clone(), target.clone(), false),
                (None, Some(id)) => (id.clone(), new_target.to_owned(), true),
                // After the highest number in use: a removed pane's number
                // may be gone while a later one is still there.
                (None, None) => {
                    let highest = panes
                        .iter()
                        .filter_map(|(id, _)| id.parse::<u32>().ok())
                        .max()
                        .unwrap_or(0);
                    let id = match highest.checked_add(1) {
                        Some(next) => next.to_string(),
                        None => (1..=u32::MAX)
                            .map(|number| number.to_string())
                            .find(|id| !targets.contains_key(&txn, id))?,
                    };
                    (id, new_target.to_owned(), true)
                }
            }
        };
        let text = doc.get_or_insert_text(format!("text:{id}"));
        let sender = self.change_sender.clone();
        text.observe(LOCAL, move |txn, event: &TextEvent| {
            if txn
                .origin()
                .is_some_and(|origin| *origin == Origin::from(LOCAL))
            {
                return;
            }
            let walk = event
                .delta(txn)
                .iter()
                .map(|delta| match delta {
                    Delta::Retain(length, _) => Change::Retain(*length),
                    Delta::Deleted(length) => Change::Delete(*length),
                    Delta::Inserted(value, _) => {
                        Change::Insert(yrs::Out::to_string(value.clone(), txn))
                    }
                })
                .collect();
            let _ = sender.send(walk);
        });
        let mut undo = UndoManager::with_options(UndoOptions {
            capture_timeout_millis: UNDO_CAPTURE_MS,
            ..UndoOptions::default()
        });
        undo.expand_scope(&doc, &text);
        undo.include_origin(LOCAL);
        self.undo = Some(undo);
        self.pane = Some((id.clone(), text));
        if !created {
            self.pane_target = Some(target);
            return None;
        }
        let mut txn = doc.transact_mut();
        if let Some(subset) = self.wish.subset {
            subsets.insert(&mut txn, id.clone(), subset.label());
        }
        targets.insert(&mut txn, id, target.as_str());
        self.pane_target = Some(target);
        let update = txn.encode_update_v1();
        drop(txn);
        Some(Message::Sync(SyncMessage::Update(update)).encode_v1())
    }

    fn pane_text(&self) -> String {
        self.pane
            .as_ref()
            .map(|(_, text)| text.get_string(&self.awareness.doc().transact()))
            .unwrap_or_default()
    }

    /// Turn the observed changes into editor edits, keeping the mirror in step.
    fn drain_changes(&mut self) -> Vec<ByteEdit> {
        let mut edits = Vec::new();
        // Each walk starts at the beginning of the text as the transaction
        // before it left it.
        while let Ok(walk) = self.changes.try_recv() {
            let mut byte = 0usize;
            for change in walk {
                match change {
                    Change::Retain(units) => {
                        byte = byte_after(&self.mirror, byte, units);
                    }
                    Change::Delete(units) => {
                        let end = byte_after(&self.mirror, byte, units);
                        edits.push(ByteEdit {
                            at: byte,
                            delete: end - byte,
                            insert: String::new(),
                        });
                        self.mirror.replace_range(byte..end, "");
                    }
                    Change::Insert(text) => {
                        self.mirror.insert_str(byte, &text);
                        let length = text.len();
                        edits.push(ByteEdit {
                            at: byte,
                            delete: 0,
                            insert: text,
                        });
                        byte += length;
                    }
                }
            }
        }
        edits
    }

    fn refresh_peers(&mut self) -> bool {
        let local = self.awareness.client_id();
        let doc = self.awareness.doc();
        let txn = doc.transact();
        let pane = self.pane.as_ref().map(|(_, text)| text);
        let mut peers = self
            .awareness
            .iter()
            .filter(|(client, _)| *client != local)
            .filter_map(|(client, state)| {
                let state: PeerState = serde_json::from_str(state.data.as_deref()?).ok()?;
                let user = state.user.unwrap_or(PeerUser {
                    name: None,
                    color: None,
                    rustel: false,
                });
                let cursor = state
                    .cursor
                    .and_then(|cursor| serde_json::from_value::<PeerCursor>(cursor).ok());
                let caret = match (pane, cursor, state.hidden_caret) {
                    (Some(pane), Some(cursor), false) => {
                        let branch: &yrs::branch::Branch = pane.as_ref();
                        let branch = yrs::branch::BranchPtr::from(branch);
                        let at = |index: &StickyIndex| {
                            let offset = index.get_offset(&txn)?;
                            (offset.branch == branch).then_some(offset.index)
                        };
                        match (at(&cursor.anchor), at(&cursor.head)) {
                            (Some(anchor), Some(head)) => {
                                Some((byte_at(&self.mirror, anchor), byte_at(&self.mirror, head)))
                            }
                            _ => None,
                        }
                    }
                    _ => None,
                };
                Some(Peer {
                    client: client.get(),
                    name: user
                        .name
                        .as_deref()
                        .map(shown_name)
                        .filter(|name| !name.is_empty())
                        .unwrap_or_else(|| "someone".into()),
                    colour: user.color.unwrap_or_else(|| PALETTE[0].into()),
                    caret,
                })
            })
            .collect::<Vec<_>>();
        peers.sort_by_key(|peer| peer.client);
        peers.truncate(MAX_PEERS);
        let changed = peers != self.peers;
        self.peers = peers;
        changed
    }
}

/// A position as the web editor writes it: `type`, `tname`, `item` and
/// `assoc`, with `null` for the ones that do not apply. The web client's caret code
/// tests `item !== null`, so a missing key reads as present and throws,
/// which turns off every caret on the page.
fn web_position(sticky: &StickyIndex, pane: &str) -> serde_json::Value {
    let mut position = serde_json::json!({
        "type": null,
        "tname": format!("text:{pane}"),
        "item": null,
        "assoc": 0,
    });
    if let Ok(serde_json::Value::Object(fields)) = serde_json::to_value(sticky) {
        for (key, value) in fields {
            position[key] = value;
        }
    }
    position
}

/// The most people of a room that Studio reads. A room's server can name
/// any number, and each one costs a read on every change.
const MAX_PEERS: usize = 64;

/// Maximum retained awareness clients per room.
const MAX_AWARENESS_CLIENTS: usize = 256;

/// Maximum size of a single incoming awareness frame, in bytes.
const MAX_AWARENESS_BYTES: usize = 256 * 1024;

/// Maximum pane text length accepted from a shared room.
const MAX_ROOM_DOC_BYTES: usize = crate::editor::DEFAULT_MAX_DOCUMENT_BYTES;

/// Maximum incoming sync frame size (leaves headroom for Yjs framing metadata).
const MAX_ROOM_FRAME_BYTES: usize = MAX_ROOM_DOC_BYTES * 2;

/// The most cells a name from the room takes on screen.
const NAME_CELLS: usize = 32;

/// Maximum Unicode scalar values kept in a sanitized name (bounds combining marks).
const NAME_SCALARS: usize = 64;

/// Maximum consecutive zero-width characters (such as combining marks) per cluster.
const MAX_ZERO_WIDTH_RUN: usize = 4;

/// A name as the room may show it: one line of at most 32 cells, with no
/// control character and no invisible format character, such as a
/// direction override or a zero-width space. It comes from someone else's
/// client, and the terminal draws it.
pub(crate) fn shown_name(name: &str) -> String {
    let mut shown = String::new();
    let mut cells = 0;
    let mut scalars = 0;
    let mut zero_width_run = 0;
    for character in name
        .chars()
        .filter(|&character| !character.is_control() && !is_format(character))
    {
        if scalars >= NAME_SCALARS {
            break;
        }
        let width = unicode_width::UnicodeWidthChar::width(character).unwrap_or(0);
        if width == 0 {
            if zero_width_run >= MAX_ZERO_WIDTH_RUN {
                continue;
            }
            zero_width_run += 1;
        } else {
            zero_width_run = 0;
        }
        cells += width;
        if cells > NAME_CELLS {
            break;
        }
        shown.push(character);
        scalars += 1;
    }
    shown.trim().to_owned()
}

/// Whether `character` is a Unicode format character (category Cf): it
/// draws nothing, and can reorder or hide the text around it.
fn is_format(character: char) -> bool {
    matches!(
        character,
        '\u{ad}'
            | '\u{600}'..='\u{605}'
            | '\u{61c}'
            | '\u{6dd}'
            | '\u{70f}'
            | '\u{890}'..='\u{891}'
            | '\u{8e2}'
            | '\u{180e}'
            | '\u{200b}'..='\u{200f}'
            | '\u{2028}'..='\u{202e}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{206f}'
            | '\u{feff}'
            | '\u{fff9}'..='\u{fffb}'
            | '\u{110bd}'
            | '\u{110cd}'
            | '\u{13430}'..='\u{1343f}'
            | '\u{1bca0}'..='\u{1bca3}'
            | '\u{1d173}'..='\u{1d17a}'
            | '\u{e0001}'
            | '\u{e0020}'..='\u{e007f}'
    )
}

/// The web client numbers panes `"1".."N"`; any other id sorts after them by name.
fn pane_order(a: &str, b: &str) -> std::cmp::Ordering {
    match (a.parse::<u32>(), b.parse::<u32>()) {
        (Ok(a), Ok(b)) => a.cmp(&b),
        (Ok(_), Err(_)) => std::cmp::Ordering::Less,
        (Err(_), Ok(_)) => std::cmp::Ordering::Greater,
        _ => a.cmp(b),
    }
}

/// The UTF-16 offset of a byte offset, clamped to a character boundary.
fn utf16_at(text: &str, byte: usize) -> u32 {
    let mut units = 0u32;
    for (at, character) in text.char_indices() {
        if at >= byte {
            break;
        }
        units += character.len_utf16() as u32;
    }
    units
}

/// The byte offset of a UTF-16 offset.
fn byte_at(text: &str, units: u32) -> usize {
    byte_after(text, 0, units)
}

/// The byte offset `units` UTF-16 units after `from`.
fn byte_after(text: &str, from: usize, units: u32) -> usize {
    let mut left = units;
    let mut at = from.min(text.len());
    for character in text[at..].chars() {
        if left == 0 {
            break;
        }
        left = left.saturating_sub(character.len_utf16() as u32);
        at += character.len_utf8();
    }
    at
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_from_the_room_shows_no_hidden_text_and_fits_32_cells() {
        assert_eq!(shown_name("ev\u{202e}il\u{200b} \u{1b}[2J"), "evil [2J");
        assert_eq!(shown_name(&"名".repeat(40)), "名".repeat(16));
    }

    fn join(name: &str) -> Room {
        Room::new(
            name.into(),
            PaneWish {
                target: None,
                subset: None,
                doc_id: None,
            },
        )
    }

    /// What each side's editor holds: the edits a room hands out, applied
    /// in order.
    struct Side {
        room: Room,
        editor: String,
    }

    impl Side {
        fn new(name: &str) -> Self {
            Self {
                room: join(name),
                editor: String::new(),
            }
        }

        fn take(&mut self, edits: Vec<ByteEdit>) {
            for edit in edits {
                self.editor
                    .replace_range(edit.at..edit.at + edit.delete, &edit.insert);
            }
        }

        fn type_text(&mut self, text: &str) -> Vec<Vec<u8>> {
            self.editor = text.to_owned();
            self.room.local_text(text).into_iter().collect()
        }
    }

    /// Carry frames between the two sides until neither owes the other.
    fn exchange(a: &mut Side, b: &mut Side, mut to_b: Vec<Vec<u8>>, mut to_a: Vec<Vec<u8>>) {
        for _ in 0..16 {
            if to_a.is_empty() && to_b.is_empty() {
                return;
            }
            let mut next_a = Vec::new();
            let mut next_b = Vec::new();
            for frame in to_b.drain(..) {
                let received = b.room.receive(&frame);
                if let Some(text) = received.joined {
                    b.editor = text;
                }
                b.take(received.edits);
                next_a.extend(received.replies);
            }
            for frame in to_a.drain(..) {
                let received = a.room.receive(&frame);
                if let Some(text) = received.joined {
                    a.editor = text;
                }
                a.take(received.edits);
                next_b.extend(received.replies);
            }
            to_a = next_a;
            to_b = next_b;
        }
        panic!("the rooms kept talking");
    }

    fn meet(a: &mut Side, b: &mut Side) {
        let (to_b, to_a) = (a.room.opening(), b.room.opening());
        exchange(a, b, to_b, to_a);
    }

    /// A joiner takes a pane of a target Studio plays and never a pane of
    /// another target, unless a link names that pane. Then it is told the
    /// target, so the session can be refused.
    #[test]
    fn a_joiner_binds_a_pane_of_a_target_it_plays() {
        let server = Doc::new();
        let targets = server.get_or_insert_map("targets");
        targets.insert(&mut server.transact_mut(), "1", "hydra");
        targets.insert(&mut server.transact_mut(), u32::MAX.to_string(), "hydra");
        let state = server
            .transact()
            .encode_state_as_update_v1(&yrs::StateVector::default());
        let first_sync = Message::Sync(SyncMessage::SyncStep2(state)).encode_v1();
        let bound = |doc_id: Option<&str>| {
            let mut room = Room::new(
                "ana".into(),
                PaneWish {
                    target: None,
                    subset: None,
                    doc_id: doc_id.map(str::to_owned),
                },
            );
            assert!(room.receive(&first_sync).joined.is_some());
            (
                room.pane_id().map(str::to_owned),
                room.pane_target().map(str::to_owned),
            )
        };
        assert_eq!(
            bound(None),
            (Some("2".into()), Some(default_target().into()))
        );
        assert_eq!(bound(Some("1")), (Some("1".into()), Some("hydra".into())));
    }

    /// A joiner takes the subset that the session's host wrote with its
    /// pane, whatever its own settings say.
    #[test]
    fn a_joiner_takes_the_subset_its_host_wrote() {
        let mut host = Side {
            room: Room::new(
                "ana".into(),
                PaneWish {
                    target: Some(default_target()),
                    subset: Some(CollabDialect::Rustel),
                    doc_id: None,
                },
            ),
            editor: String::new(),
        };
        let mut guest = Side::new("ben");
        // Both bind before either receives the other's new pane.
        let to_guest = host.room.receive(&guest.room.opening()[0]).replies;
        let to_host = guest.room.receive(&host.room.opening()[0]).replies;
        let host_pane = host.room.receive(&to_host[0]).replies;
        assert!(guest.room.receive(&to_guest[0]).joined.is_some());
        guest.type_text("s(\"bd\")");
        let received = guest.room.receive(&host_pane[0]);
        assert_eq!(received.subset, Some(CollabDialect::Rustel));
        assert!(received.joined.is_none());
        assert!(received.edits.is_empty());
        assert_eq!(guest.room.text(), "s(\"bd\")");
        assert_eq!(guest.room.pane_subset(), Some(CollabDialect::Rustel));
    }

    #[test]
    fn typing_lands_where_it_was_typed_on_both_sides() {
        let mut ana = Side::new("ana");
        let mut ben = Side::new("ben");
        meet(&mut ana, &mut ben);
        assert_eq!(ana.room.pane_id(), Some("1"));
        assert_eq!(ben.room.pane_id(), Some("1"));

        let frames = ana.type_text("s(\"bd 🎵 sd\")");
        exchange(&mut ana, &mut ben, frames, Vec::new());
        assert_eq!(ben.editor, "s(\"bd 🎵 sd\")");

        // Both type at once, on either side of the emoji.
        let from_ana = ana.type_text("s(\"bd hh 🎵 sd\")");
        let from_ben = ben.type_text("s(\"bd 🎵 sd cp\")");
        exchange(&mut ana, &mut ben, from_ana, from_ben);
        assert_eq!(ana.editor, "s(\"bd hh 🎵 sd cp\")");
        assert_eq!(ben.editor, ana.editor);
    }

    #[test]
    fn a_caret_and_name_reach_the_other_side() {
        let mut ana = Side::new("ana");
        let mut ben = Side::new("ben");
        meet(&mut ana, &mut ben);
        let frames = ana.type_text("note(\"c e g\")");
        exchange(&mut ana, &mut ben, frames, Vec::new());

        let caret = ana.room.local_caret(6, 9).into_iter().collect();
        exchange(&mut ana, &mut ben, caret, Vec::new());
        let peer = &ben.room.peers()[0];
        assert_eq!(peer.name, "ana");
        assert_eq!(peer.colour, ana.room.colour());
        assert_eq!(peer.caret, Some((6, 9)));

        // Text typed before the caret carries it along.
        let frames = ben.type_text("$: note(\"c e g\")");
        exchange(&mut ana, &mut ben, Vec::new(), frames);
        assert_eq!(ben.room.peers()[0].caret, Some((9, 12)));
    }

    #[test]
    fn two_studios_in_one_colour_end_in_two() {
        let mut ana = Side::new("ana");
        let mut ben = Side::new("ben");
        for side in [&mut ana, &mut ben] {
            side.room.colour = PALETTE[0];
            side.room.publish_presence();
        }
        meet(&mut ana, &mut ben);
        assert_ne!(ana.room.colour(), ben.room.colour());
        let ana_first = ana.room.awareness.client_id() < ben.room.awareness.client_id();
        let first = if ana_first { &ana } else { &ben };
        assert_eq!(first.room.colour(), PALETTE[0], "the lower client keeps it");
        assert_eq!(ben.room.peers()[0].colour, ana.room.colour());
        assert_eq!(ana.room.peers()[0].colour, ben.room.colour());
    }

    #[test]
    fn a_caret_is_written_with_every_key_the_web_editor_reads() {
        let mut ana = Side::new("ana");
        let mut ben = Side::new("ben");
        meet(&mut ana, &mut ben);
        let _ = ana.type_text("s(\"bd\")");
        // Inside the text, then at its end, where there is no item.
        for at in [2, 7] {
            let _ = ana.room.local_caret(at, at);
            let state: serde_json::Value =
                serde_json::from_str(&ana.room.awareness.local_state_raw().expect("state"))
                    .expect("json");
            for end in ["anchor", "head"] {
                let position = &state["cursor"][end];
                for key in ["type", "tname", "item", "assoc"] {
                    assert!(position.get(key).is_some(), "{end} has no {key} at {at}");
                }
                assert_eq!(position["tname"], "text:1");
            }
        }
    }

    #[test]
    fn a_caret_from_the_web_editor_reads_with_its_type_and_tname() {
        let mut ana = Side::new("ana");
        let mut ben = Side::new("ben");
        meet(&mut ana, &mut ben);
        let frames = ana.type_text("s(\"bd\")");
        exchange(&mut ana, &mut ben, frames, Vec::new());
        let _ = ana.room.local_caret(2, 2);
        let state: serde_json::Value =
            serde_json::from_str(&ana.room.awareness.local_state_raw().expect("state"))
                .expect("json");
        // The browser writes `type` and `tname` beside `item`.
        let item = state["cursor"]["anchor"]["item"].clone();
        let browser = serde_json::json!({
            "anchor": {"type": null, "tname": "text:1", "item": item, "assoc": 0},
            "head": {"type": null, "tname": "text:1", "item": item, "assoc": 0},
        });
        let cursor: PeerCursor = serde_json::from_value(browser).expect("a browser cursor");
        let txn = ben.room.awareness.doc().transact();
        let offset = cursor.anchor.get_offset(&txn).expect("placed");
        assert_eq!(offset.index, 2);
    }

    #[test]
    fn a_quiet_person_stays_until_they_leave() {
        let mut ana = Side::new("ana");
        let mut ben = Side::new("ben");
        meet(&mut ana, &mut ben);
        let later = Instant::now() + Duration::from_secs(60);
        let _ = ben.room.tick(later);
        assert_eq!(ben.room.peers().len(), 1);

        // A relay server passes on only presence that changed.
        let before = ana.room.awareness.local_state_raw();
        let renewal = ana.room.tick(later).expect("a renewal");
        assert_ne!(ana.room.awareness.local_state_raw(), before);

        let farewell = ana.room.leaving().expect("a farewell");
        exchange(&mut ana, &mut ben, vec![renewal, farewell], Vec::new());
        assert!(ben.room.peers().is_empty());
    }

    #[test]
    fn undo_takes_back_only_your_own_edit() {
        let mut ana = Side::new("ana");
        let mut ben = Side::new("ben");
        meet(&mut ana, &mut ben);
        let frames = ana.type_text("s(\"bd\")");
        exchange(&mut ana, &mut ben, frames, Vec::new());
        let frames = ben.type_text("s(\"bd\").fast(2)");
        exchange(&mut ana, &mut ben, Vec::new(), frames);

        let (edits, frame) = ana.room.undo().expect("bound");
        ana.take(edits);
        exchange(&mut ana, &mut ben, vec![frame], Vec::new());
        assert_eq!(ana.editor, ".fast(2)");
        assert_eq!(ben.editor, ana.editor);

        let (edits, frame) = ana.room.redo().expect("bound");
        ana.take(edits);
        exchange(&mut ana, &mut ben, vec![frame], Vec::new());
        assert_eq!(ben.editor, "s(\"bd\").fast(2)");
    }

    #[test]
    fn an_evaluation_names_the_pane_and_its_range_in_utf16() {
        let mut ana = Side::new("ana");
        let mut ben = Side::new("ben");
        meet(&mut ana, &mut ben);
        let message = ana.room.evaluation("s(\"🎵\")").expect("bound");
        assert_eq!(message.doc_id, "1");
        assert_eq!(message.user, "ana");
        assert_eq!(message.mode, "web");
        assert_eq!((message.from, message.to), (Some(0), Some(7)));
    }
}
