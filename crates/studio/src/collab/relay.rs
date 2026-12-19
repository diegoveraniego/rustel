//! A relay server: it shares a session's text and people as a Yjs document
//! over WebSocket, and passes evaluations between clients on a pubsub
//! channel. It runs no code. Flok servers are relays, and a rustel server
//! can be one.

mod client;
pub(super) mod lan;
mod link;
mod room;
mod target;

use super::{ByteEdit, CollabEvent, CollabStatus, NewSession, Peer, Platform, Session};
use client::CollabSession;
use rustel_transpiler::Language;
use target::{parse_target, plays_only, target_of};

pub struct Relay;

impl Platform for Relay {
    fn id(&self) -> &'static str {
        "relay"
    }

    fn name(&self) -> &'static str {
        "relay"
    }

    fn new_room(&self) -> String {
        format!("rustel-{}", super::room_suffix())
    }

    fn check(&self, server: &str, room: &str) -> Result<(), String> {
        parse_target(server, room)
            .map(|_| ())
            .map_err(|error| error.to_string())
    }

    fn plays(&self, language: Language) -> Result<(), String> {
        target_of(language).map(|_| ()).ok_or_else(plays_only)
    }

    fn join(
        &self,
        server: &str,
        room: &str,
        start: Option<NewSession>,
        name: String,
    ) -> Result<Box<dyn Session>, String> {
        let wish = match start {
            Some(start) => Some((
                target_of(start.language).ok_or_else(plays_only)?,
                start.subset,
            )),
            None => None,
        };
        let target = parse_target(server, room).map_err(|error| error.to_string())?;
        let session = CollabSession::connect(target, wish, name)
            .map_err(|error| format!("could not reach the server: {error}"))?;
        Ok(Box::new(session))
    }
}

impl Session for CollabSession {
    fn poll(&mut self) -> Vec<CollabEvent> {
        CollabSession::poll(self)
    }

    fn push_text(&mut self, text: &str) {
        CollabSession::push_text(self, text);
    }

    fn push_caret(&mut self, anchor: usize, head: usize) {
        CollabSession::push_caret(self, anchor, head);
    }

    fn undo(&mut self) -> Option<Vec<ByteEdit>> {
        CollabSession::undo(self)
    }

    fn redo(&mut self) -> Option<Vec<ByteEdit>> {
        CollabSession::redo(self)
    }

    fn publish_evaluation(&mut self, body: &str) -> bool {
        CollabSession::publish_evaluation(self, body)
    }

    fn publish_stop(&mut self) -> bool {
        self.publish_lan_stop()
    }

    fn server_evaluates(&self) -> bool {
        self.is_lan()
    }

    fn is_lan_host(&self) -> bool {
        CollabSession::is_lan_host(self)
    }

    fn leave(self: Box<Self>) {
        CollabSession::disconnect(*self);
    }

    fn status(&self) -> &CollabStatus {
        &self.status
    }

    fn is_joined(&self) -> bool {
        CollabSession::is_joined(self)
    }

    fn peers(&self) -> &[Peer] {
        CollabSession::peers(self)
    }

    fn me(&self) -> (&str, &str) {
        let room = self.state();
        (room.name(), room.colour())
    }

    fn room(&self) -> &str {
        &self.target.room
    }

    fn link(&self) -> &str {
        &self.target.share_url
    }

    fn text(&self) -> &str {
        self.state().text()
    }

    fn details(&self) -> Vec<(&'static str, String)> {
        let mut details = vec![(
            "pane",
            self.state()
                .pane_id()
                .map(room::shown_name)
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| "…".to_owned()),
        )];
        if let Some(mode) = self.lan_mode() {
            details.push(("evaluation", mode.to_owned()));
        } else if self.target.pubsub_url.is_none() {
            details.push(("server", "y-websocket only, with no evaluations".to_owned()));
        }
        details
    }
}
