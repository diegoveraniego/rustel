//! One Studio scene joined to one pane of a relay session: the room on
//! this thread, the link on its own, and the queue between them.

use std::collections::VecDeque;
use std::time::Instant;

use super::link::{Down, Link};
use super::room::{EvalMessage, PaneWish, Room, shown_name};
use super::target::{RelayTarget, eval_topic, language_of, plays_only, targets};
use crate::collab::{ByteEdit, CollabDialect, CollabEvent, CollabStatus, Peer};

const WAITING: usize = 1024;

pub struct CollabSession {
    pub target: RelayTarget,
    pub status: CollabStatus,
    room: Room,
    link: Link,
    /// Document frames awaiting space. A full queue is replaced by a snapshot.
    waiting: VecDeque<Vec<u8>>,
    lan_mode: Option<String>,
    _host: Option<super::lan::Host>,
}

impl CollabSession {
    /// Join `target` as `name`, on a new pane of the relay target and subset
    /// `wish`, or on a pane of any target Studio plays when `wish` is `None`.
    pub fn connect(
        target: RelayTarget,
        wish: Option<(&'static str, CollabDialect)>,
        name: String,
    ) -> std::io::Result<Self> {
        // The pane's target is known only once the document arrives, so
        // the evaluations of every target Studio plays are heard.
        let topics = targets()
            .map(|relay_target| eval_topic(&target.room, relay_target))
            .collect();
        let link = Link::start(target.ws_url.clone(), target.pubsub_url.clone(), topics)?;
        Ok(Self::with_link(target, wish, name, link))
    }

    pub(super) fn with_link(
        mut target: RelayTarget,
        wish: Option<(&'static str, CollabDialect)>,
        name: String,
        link: Link,
    ) -> Self {
        let room = Room::new(
            name,
            PaneWish {
                target: wish.map(|(relay_target, _)| relay_target),
                subset: wish.map(|(_, subset)| subset),
                doc_id: target.doc_id.take(),
            },
        );
        Self {
            target,
            status: CollabStatus::Connecting,
            room,
            link,
            waiting: VecDeque::new(),
            lan_mode: None,
            _host: None,
        }
    }

    pub(super) fn attach_lan(&mut self, host: Option<super::lan::Host>) {
        self.lan_mode = Some("waiting".into());
        self._host = host;
    }

    pub fn is_lan(&self) -> bool {
        self.lan_mode.is_some()
    }

    pub fn is_lan_host(&self) -> bool {
        self._host.is_some()
    }

    pub fn lan_mode(&self) -> Option<&str> {
        self.lan_mode.as_deref()
    }

    /// The topic of the bound pane's evaluations.
    fn eval_topic(&self) -> Option<String> {
        let target = self.room.pane_target()?;
        Some(eval_topic(&self.target.room, target))
    }

    pub fn state(&self) -> &Room {
        &self.room
    }

    pub fn peers(&self) -> &[Peer] {
        self.room.peers()
    }

    pub fn is_joined(&self) -> bool {
        self.room.pane_id().is_some()
    }

    /// Take what the network brought.
    pub fn poll(&mut self) -> Vec<CollabEvent> {
        let mut events = Vec::new();
        while let Some(down) = self.link.try_recv() {
            match down {
                Down::DocOpened => {
                    // What waited was for the last connection: the resync
                    // that opens this one carries it.
                    self.waiting.clear();
                    for frame in self.room.opening() {
                        self.send(frame);
                    }
                    if self.room.pane_id().is_some() {
                        self.set_status(CollabStatus::Connected, &mut events);
                    }
                }
                Down::Doc(frame) => {
                    let received = self.room.receive(&frame);
                    for reply in received.replies {
                        self.send(reply);
                    }
                    if received.oversized {
                        events.push(CollabEvent::Refused(
                            "the session's text exceeds the editor size limit".into(),
                        ));
                        continue;
                    }
                    if let Some(text) = received.joined {
                        let target = self.room.pane_target().unwrap_or_default();
                        match language_of(target) {
                            Some(language) => {
                                if let Some(id) = self.room.pane_id() {
                                    self.target.share_pane(id);
                                }
                                self.set_status(CollabStatus::Connected, &mut events);
                                events.push(CollabEvent::Joined {
                                    text,
                                    language,
                                    subset: self.room.pane_subset().unwrap_or_default(),
                                });
                            }
                            None => events.push(CollabEvent::Refused(format!(
                                "the session's pane plays {} - {}",
                                shown_name(target),
                                plays_only()
                            ))),
                        }
                    } else if !received.edits.is_empty() {
                        events.push(CollabEvent::Edits(received.edits));
                    }
                    if let Some(subset) = received.subset {
                        events.push(CollabEvent::Subset(subset));
                    }
                    if received.peers_changed {
                        events.push(CollabEvent::Peers);
                    }
                }
                Down::DocClosed(reason) => {
                    self.set_status(CollabStatus::Reconnecting(reason), &mut events);
                    if self.room.forget_peers() {
                        events.push(CollabEvent::Peers);
                    }
                }
                Down::Refused(reason) => {
                    if self.is_lan() {
                        events.push(CollabEvent::Refused(reason));
                        break;
                    }
                }
                Down::Notice { mode, text } => {
                    if self.is_lan() {
                        self.lan_mode = Some(mode);
                        events.push(CollabEvent::Notice(text));
                    }
                }
                Down::Published {
                    topic,
                    message,
                    from_me,
                } => {
                    if (from_me && !self.is_lan()) || Some(topic) != self.eval_topic() {
                        continue;
                    }
                    let Ok(message) = serde_json::from_value::<EvalMessage>(message) else {
                        continue;
                    };
                    if Some(message.doc_id.as_str()) == self.room.pane_id() {
                        if self.is_lan() && message.mode == "stop" {
                            events.push(CollabEvent::Stopped {
                                user: shown_name(&message.user),
                            });
                        } else if self.is_lan() && from_me {
                            events.push(CollabEvent::Approved {
                                user: shown_name(&message.user),
                                body: message.body,
                            });
                        } else {
                            events.push(CollabEvent::Evaluated {
                                user: shown_name(&message.user),
                                body: message.body,
                            });
                        }
                    }
                }
            }
        }
        self.flush();
        if let Some(frame) = self.room.tick(Instant::now()) {
            self.send(frame);
        }
        events
    }

    /// The scene's text changed here.
    pub fn push_text(&mut self, text: &str) {
        if let Some(frame) = self.room.local_text(text) {
            self.send(frame);
        }
    }

    /// The scene's caret moved here.
    pub fn push_caret(&mut self, anchor: usize, head: usize) {
        if let Some(frame) = self.room.local_caret(anchor, head) {
            self.send(frame);
        }
    }

    /// Undo this Studio's own last edit. `None` when the pane is not bound.
    pub fn undo(&mut self) -> Option<Vec<ByteEdit>> {
        let (edits, frame) = self.room.undo()?;
        self.send_update(frame);
        Some(edits)
    }

    pub fn redo(&mut self) -> Option<Vec<ByteEdit>> {
        let (edits, frame) = self.room.redo()?;
        self.send_update(frame);
        Some(edits)
    }

    /// Ask everyone in the room to play `body`, as the web client's Ctrl+Enter
    /// does. Returns `true` when the message was queued for delivery.
    pub fn publish_evaluation(&mut self, body: &str) -> bool {
        let Some(message) = self.room.evaluation(body) else {
            return false;
        };
        let Ok(message) = serde_json::to_value(message) else {
            return false;
        };
        let Some(topic) = self.eval_topic() else {
            return false;
        };
        self.flush();
        if self.is_lan() && (self.status != CollabStatus::Connected || !self.waiting.is_empty()) {
            return false;
        }
        self.link.publish(&topic, message)
    }

    pub fn publish_lan_stop(&mut self) -> bool {
        if !self.is_lan() || self.status != CollabStatus::Connected {
            return false;
        }
        let Some(mut message) = self.room.evaluation("") else {
            return false;
        };
        message.mode = "stop".into();
        let Some(topic) = self.eval_topic() else {
            return false;
        };
        let Ok(message) = serde_json::to_value(message) else {
            return false;
        };
        self.link.publish(&topic, message)
    }

    /// Leave the room, saying goodbye so the others drop this caret at once.
    pub fn disconnect(self) {
        drop(self);
    }

    fn send_update(&mut self, frame: Vec<u8>) {
        if !frame.is_empty() {
            self.send(frame);
        }
    }

    fn send(&mut self, frame: Vec<u8>) {
        if !self.waiting.is_empty() {
            self.wait(frame);
            self.flush();
            return;
        }
        if let Err(frame) = self.link.send_doc(frame) {
            self.wait(frame);
        }
    }

    fn wait(&mut self, frame: Vec<u8>) {
        if self.waiting.len() >= WAITING {
            self.waiting.clear();
            self.waiting.extend(self.room.resync());
        } else {
            self.waiting.push_back(frame);
        }
    }

    fn flush(&mut self) {
        while let Some(frame) = self.waiting.pop_front() {
            if let Err(frame) = self.link.send_doc(frame) {
                self.waiting.push_front(frame);
                return;
            }
        }
    }

    fn set_status(&mut self, status: CollabStatus, events: &mut Vec<CollabEvent>) {
        if self.status != status {
            self.status = status.clone();
            events.push(CollabEvent::Status(status));
        }
    }
}

impl Drop for CollabSession {
    fn drop(&mut self) {
        let farewell = self.room.leaving();
        self.link.close(farewell);
    }
}
