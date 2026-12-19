//! An in-process LAN relay. The host owns the document and evaluation policy;
//! the existing CRDT client owns editing, undo, colours and selections.

use std::collections::{HashMap, HashSet};
use std::io;
use std::net::{IpAddr, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{SyncSender, sync_channel};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tungstenite::http::StatusCode;
use tungstenite::protocol::WebSocketConfig;
use tungstenite::{Message as Frame, accept_hdr_with_config};
use url::Url;
use yrs::sync::{Awareness, DefaultProtocol, Message, Protocol, SyncMessage};
use yrs::updates::{decoder::Decode, encoder::Encode};
use yrs::{ClientID, Doc, GetString, Map, ReadTxn, StateVector, Transact, Update};

use super::client::CollabSession;
use super::link::Link;
use super::room::EvalMessage;
use super::target::{eval_topic, parse_target};
use crate::collab::{NewSession, Platform, Session};
use rustel_transpiler::Language;

const MAX_PEERS: usize = 8;
const MAX_FRAME: usize = 1024 * 1024;
const MAX_SCORE: usize = 256 * 1024;
// A complete sync response must fit in a single bounded WebSocket frame.
const MAX_DOC: usize = MAX_FRAME - 32;
const POLL: Duration = Duration::from_millis(25);
const VOTE_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Mode {
    #[default]
    Anarchy,
    Democracy,
    Dictatorship,
    TurnTaking,
}
impl Mode {
    fn parse(value: &str) -> Result<Self, String> {
        match value {
            "anarchy" => Ok(Self::Anarchy),
            "democracy" => Ok(Self::Democracy),
            "dictatorship" => Ok(Self::Dictatorship),
            "turn-taking" | "communism" => Ok(Self::TurnTaking),
            _ => Err("mode must be anarchy, democracy, dictatorship or turn-taking".into()),
        }
    }
    fn label(self) -> &'static str {
        match self {
            Self::Anarchy => "anarchy",
            Self::Democracy => "democracy",
            Self::Dictatorship => "dictatorship",
            Self::TurnTaking => "turn-taking",
        }
    }
}

pub struct Lan;

fn secret() -> Result<String, String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|error| format!("randomness unavailable: {error}"))?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

pub(crate) fn validate_address(server: &str) -> Result<(), String> {
    address(server).map(|_| ())
}

fn address(server: &str) -> Result<(SocketAddr, Mode), String> {
    let url = Url::parse(server).map_err(|_| "enter http://LAN-IP:57890?mode=anarchy")?;
    if !matches!(url.scheme(), "http" | "ws")
        || url.path() != "/"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return Err("LAN server address must be http://IP:PORT?mode=anarchy".into());
    }
    let ip: IpAddr = url
        .host_str()
        .unwrap_or_default()
        .trim_matches(['[', ']'])
        .parse()
        .map_err(|_| "enter a numeric IP address (0.0.0.0 listens on all IPv4 interfaces)")?;
    let port = url.port().ok_or("specify a port, e.g. 57890")?;
    if port == 0 {
        return Err("port must be nonzero".into());
    }
    let mut mode = Mode::default();
    for (key, value) in url.query_pairs() {
        if key != "mode" {
            return Err("the only LAN address option is mode".into());
        }
        mode = Mode::parse(&value)?;
    }
    Ok((SocketAddr::new(ip, port), mode))
}

fn advertise(bind: SocketAddr) -> Result<SocketAddr, String> {
    if !bind.ip().is_unspecified() {
        return Ok(bind);
    }
    // UDP connect selects a route without sending any packet.
    let (unspecified, probe) = if bind.is_ipv6() {
        ("[::]:0", "[2001:db8::1]:9")
    } else {
        ("0.0.0.0:0", "192.0.2.1:9")
    };
    let socket = UdpSocket::bind(unspecified).map_err(|e| e.to_string())?;
    socket
        .connect(probe)
        .map_err(|_| "set the LAN server address to your local IP explicitly")?;
    let ip = socket.local_addr().map_err(|e| e.to_string())?.ip();
    Ok(SocketAddr::new(ip, bind.port()))
}

impl Platform for Lan {
    fn id(&self) -> &'static str {
        "lan"
    }
    fn name(&self) -> &'static str {
        "LAN (Troop)"
    }
    fn new_room(&self) -> String {
        "new".into()
    }
    fn plays(&self, language: Language) -> Result<(), String> {
        super::Relay.plays(language)
    }
    fn check(&self, server: &str, room: &str) -> Result<(), String> {
        if room.contains("://") {
            guest_target(server, room).map(|_| ())
        } else {
            Err("paste the host's complete LAN session link".into())
        }
    }
    fn join(
        &self,
        server: &str,
        room: &str,
        start: Option<NewSession>,
        name: String,
    ) -> Result<Box<dyn Session>, String> {
        let (target, host, wish, socket_url) = if let Some(start) = start {
            self.plays(start.language)?;
            let (bind, mode) = address(server)?;
            let public = advertise(bind)?;
            let invite = secret()?;
            let admin = secret()?;
            let target = guest_target(server, &format!("http://{public}/s/{invite}"))?;
            let local = if bind.ip().is_unspecified() {
                let loopback = if bind.is_ipv6() {
                    IpAddr::V6(std::net::Ipv6Addr::LOCALHOST)
                } else {
                    IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)
                };
                SocketAddr::new(loopback, bind.port())
            } else {
                bind
            };
            let socket_url = format!("ws://{local}/host/{admin}");
            let host = Host::start(bind, invite, admin, mode, start)?;
            (
                target,
                Some(host),
                Some(("strudel", start.subset)),
                socket_url,
            )
        } else {
            let target = guest_target(server, room)?;
            let socket_url = target.ws_url.clone();
            (target, None, None, socket_url)
        };
        let link = Link::start_local(socket_url).map_err(|error| error.to_string())?;
        let mut session = CollabSession::with_link(target, wish, name, link);
        session.attach_lan(host);
        Ok(Box::new(session))
    }
}

pub(crate) fn is_invitation(raw: &str) -> bool {
    let Ok(url) = Url::parse(raw) else {
        return false;
    };
    matches!(url.scheme(), "http" | "ws")
        && url.port().is_some()
        && url
            .host_str()
            .is_some_and(|host| host.trim_matches(['[', ']']).parse::<IpAddr>().is_ok())
        && guest_target("", raw).is_ok()
}

fn guest_target(server: &str, room: &str) -> Result<super::target::RelayTarget, String> {
    let mut target = parse_target(server, room).map_err(|e| e.to_string())?;
    if !target.ws_url.starts_with("ws://")
        || target.room.len() != 32
        || !target.room.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return Err("expected a LAN invitation link http://IP:PORT/s/<session key>".into());
    }
    if target.doc_id.as_deref().is_some_and(|id| id != "1") {
        return Err("LAN sessions share one Strudel pane".into());
    }
    target.doc_id = Some("1".into());
    target.share_pane("1");
    Ok(target)
}

/// Closing the owning scene closes the listener and its client connections.
pub(super) struct Host(Arc<AtomicBool>);
impl Drop for Host {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

struct PeerConnection {
    tx: SyncSender<Frame>,
    host: bool,
    client: Option<ClientID>,
    name: String,
}
struct Vote {
    body: String,
    voters: HashSet<u64>,
    at: Instant,
}

struct State {
    awareness: Awareness,
    peers: HashMap<u64, PeerConnection>,
    next: u64,
    mode: Mode,
    topic: String,
    vote: Option<Vote>,
    last_turn: Option<u64>,
    last_play: Option<Instant>,
    document_size_estimate: usize,
}

impl State {
    fn new(invite: &str, mode: Mode, start: NewSession) -> Self {
        let doc = Doc::new();
        let targets = doc.get_or_insert_map("targets");
        let subsets = doc.get_or_insert_map("subsets");
        {
            let mut txn = doc.transact_mut();
            targets.insert(&mut txn, "1", "strudel");
            subsets.insert(&mut txn, "1", start.subset.label());
        }
        let document_size_estimate = doc
            .transact()
            .encode_state_as_update_v1(&StateVector::default())
            .len();
        Self {
            awareness: Awareness::new(doc),
            peers: HashMap::new(),
            next: 0,
            mode,
            topic: eval_topic(invite, "strudel"),
            vote: None,
            last_turn: None,
            last_play: None,
            document_size_estimate,
        }
    }

    fn send(&self, id: u64, frame: Frame) -> bool {
        self.peers
            .get(&id)
            .is_some_and(|peer| peer.tx.try_send(frame).is_ok())
    }
    fn broadcast(&mut self, except: Option<u64>, frame: Frame) {
        let stalled: Vec<_> = self
            .peers
            .keys()
            .copied()
            .filter(|id| Some(*id) != except && !self.send(*id, frame.clone()))
            .collect();
        for id in stalled {
            self.remove(id);
        }
    }
    fn notice(&self, id: u64, text: &str) {
        self.send(
            id,
            Frame::Text(
                json!({"type":"lan-notice","mode":self.mode.label(),"text":text})
                    .to_string()
                    .into(),
            ),
        );
    }
    fn notice_all(&mut self, text: &str) {
        self.broadcast(
            None,
            Frame::Text(
                json!({"type":"lan-notice","mode":self.mode.label(),"text":text})
                    .to_string()
                    .into(),
            ),
        );
    }
    fn remove(&mut self, id: u64) {
        let Some(peer) = self.peers.remove(&id) else {
            return;
        };
        if let Some(client) = peer.client {
            self.awareness.remove_state(client);
            if let Ok(update) = self.awareness.update_with_clients([client]) {
                self.broadcast(
                    None,
                    Frame::Binary(Message::Awareness(update).encode_v1().into()),
                );
            }
        }
        // A membership change invalidates the previous electorate.
        self.vote = None;
    }
    /// Count the document's encoded state, not lifetime network traffic.
    /// Away from the cap, a conservative estimate avoids copying the CRDT
    /// for ordinary typing. Near it, apply to a scratch replica first so
    /// duplicate updates and reconnects can never exhaust a byte counter.
    fn document_has_room(&mut self, update: &[u8]) -> bool {
        let estimate = self
            .document_size_estimate
            .saturating_add(update.len().saturating_mul(2));
        if estimate <= MAX_DOC {
            self.document_size_estimate = estimate;
            return true;
        }
        let snapshot = self
            .awareness
            .doc()
            .transact()
            .encode_state_as_update_v1(&StateVector::default());
        let trial = Doc::new();
        {
            let mut txn = trial.transact_mut();
            let Ok(base) = Update::decode_v1(&snapshot) else {
                return false;
            };
            let Ok(change) = Update::decode_v1(update) else {
                return false;
            };
            if txn.apply_update(base).is_err() || txn.apply_update(change).is_err() {
                return false;
            }
        }
        let size = trial
            .transact()
            .encode_state_as_update_v1(&StateVector::default())
            .len();
        if size > MAX_DOC {
            return false;
        }
        self.document_size_estimate = size;
        true
    }

    fn document(&mut self, id: u64, frame: &[u8]) -> bool {
        let Ok(message) = Message::decode_v1(frame) else {
            return false;
        };
        match message {
            Message::Sync(SyncMessage::SyncStep1(state)) => {
                let Ok(Some(reply)) = DefaultProtocol.handle_message(
                    &mut self.awareness,
                    Message::Sync(SyncMessage::SyncStep1(state)),
                ) else {
                    return false;
                };
                self.send(id, Frame::Binary(reply.encode_v1().into()))
            }
            Message::Sync(SyncMessage::SyncStep2(update) | SyncMessage::Update(update)) => {
                if !self.document_has_room(&update) {
                    // Keep the accepted document intact and let this editor
                    // leave with its unsent draft rather than retry forever.
                    self.send(id, Frame::Text(json!({
                        "type": "lan-refused",
                        "reason": "LAN document is too large to synchronize · your edits remain in the scene"
                    }).to_string().into()));
                    return true;
                }
                let message = Message::Sync(SyncMessage::Update(update));
                let encoded = message.encode_v1();
                if DefaultProtocol
                    .handle_message(&mut self.awareness, message)
                    .is_err()
                {
                    return false;
                }
                self.broadcast(Some(id), Frame::Binary(encoded.into()));
                true
            }
            Message::Awareness(update) => {
                if update.clients.len() != 1 || frame.len() > 16 * 1024 {
                    return false;
                }
                let (&client, entry) = update.clients.iter().next().unwrap();
                if self
                    .peers
                    .iter()
                    .any(|(other, peer)| *other != id && peer.client == Some(client))
                {
                    return false;
                }
                let Some(peer) = self.peers.get_mut(&id) else {
                    return false;
                };
                if peer.client.is_some_and(|previous| previous != client) {
                    return false;
                }
                peer.client = Some(client);
                if let Ok(value) = serde_json::from_str::<Value>(&entry.json)
                    && let Some(name) = value.pointer("/user/name").and_then(Value::as_str)
                {
                    peer.name = name.chars().filter(|c| !c.is_control()).take(32).collect();
                }
                let message = Message::Awareness(update);
                let encoded = message.encode_v1();
                if DefaultProtocol
                    .handle_message(&mut self.awareness, message)
                    .is_err()
                {
                    return false;
                }
                self.broadcast(Some(id), Frame::Binary(encoded.into()));
                true
            }
            _ => false,
        }
    }
    fn evaluate(&mut self, id: u64, text: &str) {
        let Ok(value) = serde_json::from_str::<Value>(text) else {
            return;
        };
        if value.get("type").and_then(Value::as_str) != Some("publish")
            || value.pointer("/payload/topic").and_then(Value::as_str) != Some(&self.topic)
        {
            return;
        }
        let Some(raw) = value.pointer("/payload/msg") else {
            return;
        };
        let Ok(mut evaluation) = serde_json::from_value::<EvalMessage>(raw.clone()) else {
            return;
        };
        let Some(peer) = self.peers.get(&id) else {
            return;
        };
        if peer.name.is_empty() || evaluation.doc_id != "1" || evaluation.body.len() > MAX_SCORE {
            return;
        }
        evaluation.user.clone_from(&peer.name);
        if evaluation.mode == "stop" {
            // Every participant can silence the room immediately.
            self.vote = None;
            self.broadcast_evaluation(evaluation, id, &HashSet::new());
            return;
        }
        if evaluation.mode != "web" {
            return;
        }
        let score = self.awareness.doc().get_or_insert_text("text:1");
        let source = score.get_string(&self.awareness.doc().transact());
        if source.trim_end() != evaluation.body.trim_end() {
            self.notice(id, "score changed · update again after synchronization");
            return;
        }
        let now = Instant::now();
        if self
            .last_play
            .is_some_and(|last| now.duration_since(last) < Duration::from_millis(250))
        {
            self.notice(id, "evaluation too soon · try again");
            return;
        }
        let mut approvers = HashSet::new();
        match self.mode {
            Mode::Dictatorship if !peer.host => {
                self.notice(id, "only the host can evaluate");
                return;
            }
            Mode::TurnTaking => {
                let eligible = || {
                    self.peers
                        .iter()
                        .filter(|(_, peer)| !peer.name.is_empty())
                        .map(|(&peer_id, _)| peer_id)
                };
                let next = eligible()
                    .filter(|candidate| self.last_turn.is_none_or(|last| *candidate > last))
                    .min()
                    .or_else(|| eligible().min());
                if next != Some(id) {
                    self.notice(id, "waiting for your turn");
                    return;
                }
            }
            Mode::Democracy => {
                let vote = self.vote.get_or_insert_with(|| Vote {
                    body: evaluation.body.clone(),
                    voters: HashSet::new(),
                    at: now,
                });
                if vote.body != evaluation.body || now.duration_since(vote.at) >= VOTE_TIMEOUT {
                    *vote = Vote {
                        body: evaluation.body.clone(),
                        voters: HashSet::new(),
                        at: now,
                    };
                }
                vote.voters.insert(id);
                let votes = vote.voters.len();
                let required = self
                    .peers
                    .values()
                    .filter(|peer| !peer.name.is_empty())
                    .count()
                    / 2
                    + 1;
                if votes < required {
                    self.notice_all(&format!("evaluation vote {votes}/{required} · press Update to approve the current score"));
                    return;
                }
                approvers = vote.voters.clone();
            }
            _ => {}
        }
        approvers.insert(id);
        self.vote = None;
        self.last_play = Some(now);
        self.last_turn = Some(id);
        self.broadcast_evaluation(evaluation, id, &approvers);
    }

    fn broadcast_evaluation(
        &mut self,
        evaluation: EvalMessage,
        sender: u64,
        approvers: &HashSet<u64>,
    ) {
        let stop = evaluation.mode == "stop";
        // Build the message with fromMe flag set correctly for each recipient
        let mut frames: Vec<String> = Vec::new();
        let recipients: Vec<u64> = self.peers.keys().copied().collect();
        for peer_id in recipients {
            if peer_id == sender || approvers.contains(&peer_id) {
                // The sender always gets fromMe=true, as does the evaluator in democracy mode
                let frame = json!({"type":"publish","payload":{"topic":self.topic,"message":evaluation,"fromMe":true}});
                frames.push(frame.to_string());
            } else {
                let frame = json!({"type":"publish","payload":{"topic":self.topic,"message":evaluation,"fromMe":false}});
                frames.push(frame.to_string());
            }
        }
        if stop {
            // For stop mode, only the sender broadcasts (no one can be stopped by someone else)
            let peer_frame = json!({"type":"publish","payload":{"topic":self.topic,"message":evaluation,"fromMe":true}});
            self.broadcast(Some(sender), Frame::Text(peer_frame.to_string().into()));
        } else {
            for frame_str in frames {
                self.broadcast(None, Frame::Text(frame_str.into()));
            }
        }
    }
}

impl Host {
    fn start(
        bind: SocketAddr,
        invite: String,
        admin: String,
        mode: Mode,
        start: NewSession,
    ) -> Result<Self, String> {
        let listener =
            TcpListener::bind(bind).map_err(|e| format!("could not host on {bind}: {e}"))?;
        listener.set_nonblocking(true).map_err(|e| e.to_string())?;
        let state = Arc::new(Mutex::new(State::new(&invite, mode, start)));
        let stop = Arc::new(AtomicBool::new(false));
        let running = stop.clone();
        let slots = Arc::new(AtomicUsize::new(0));
        let guest_path = format!("/doc/{invite}");
        let host_path = format!("/host/{admin}");
        thread::Builder::new()
            .name("studio-lan-host".into())
            .spawn(move || {
                while !running.load(Ordering::Acquire) {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            if slots.fetch_add(1, Ordering::AcqRel) >= MAX_PEERS {
                                slots.fetch_sub(1, Ordering::AcqRel);
                                continue;
                            }
                            let state = state.clone();
                            let running = running.clone();
                            let count = slots.clone();
                            let guest = guest_path.clone();
                            let host = host_path.clone();
                            if thread::Builder::new()
                                .name("studio-lan-peer".into())
                                .spawn(move || {
                                    serve(stream, &guest, &host, &state, &running);
                                    count.fetch_sub(1, Ordering::AcqRel);
                                })
                                .is_err()
                            {
                                slots.fetch_sub(1, Ordering::AcqRel);
                            }
                        }
                        Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                            thread::sleep(POLL)
                        }
                        Err(_) => break,
                    }
                }
            })
            .map_err(|e| e.to_string())?;
        Ok(Self(stop))
    }
}

fn serve(stream: TcpStream, guest: &str, host: &str, state: &Mutex<State>, stop: &AtomicBool) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(1)));
    let mut is_host = false;
    let callback = |request: &Request, response: Response| -> Result<Response, ErrorResponse> {
        let path = request.uri().path();
        if request.headers().contains_key("origin") {
            return Err(Response::builder()
                .status(StatusCode::FORBIDDEN)
                .body(Some("LAN sessions require Rustel Studio".into()))
                .unwrap());
        }
        if path == host {
            is_host = true;
        } else if path != guest {
            return Err(Response::builder()
                .status(StatusCode::FORBIDDEN)
                .body(Some("invalid LAN invitation".into()))
                .unwrap());
        }
        Ok(response)
    };
    let limits = WebSocketConfig::default()
        .max_message_size(Some(MAX_FRAME))
        .max_frame_size(Some(MAX_FRAME));
    let Ok(mut socket) = accept_hdr_with_config(stream, callback, Some(limits)) else {
        return;
    };
    let _ = socket.get_mut().set_read_timeout(Some(POLL));
    let (tx, rx) = sync_channel(128);
    let id = {
        let Ok(mut room) = state.lock() else {
            return;
        };
        let id = room.next;
        room.next += 1;
        room.vote = None;
        room.peers.insert(
            id,
            PeerConnection {
                tx,
                host: is_host,
                client: None,
                name: String::new(),
            },
        );
        room.notice(id, "LAN session connected");
        let vector = room.awareness.doc().transact().state_vector();
        room.send(
            id,
            Frame::Binary(
                Message::Sync(SyncMessage::SyncStep1(vector))
                    .encode_v1()
                    .into(),
            ),
        );
        if let Ok(presence) = room.awareness.update() {
            room.send(
                id,
                Frame::Binary(Message::Awareness(presence).encode_v1().into()),
            );
        }
        id
    };
    let mut ping = Instant::now();
    let mut heard = Instant::now();
    'connection: while !stop.load(Ordering::Acquire) {
        loop {
            match rx.try_recv() {
                Ok(frame) => {
                    if socket.send(frame).is_err() {
                        break 'connection;
                    }
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => break 'connection,
            }
        }
        if ping.elapsed() >= Duration::from_secs(10) {
            if socket.send(Frame::Ping(Vec::new().into())).is_err() {
                break;
            }
            ping = Instant::now();
        }
        if heard.elapsed() > Duration::from_secs(45) {
            break;
        }
        match socket.read() {
            Ok(Frame::Binary(frame)) => {
                heard = Instant::now();
                let Ok(mut room) = state.lock() else {
                    break;
                };
                if !room.document(id, &frame) {
                    break;
                }
            }
            Ok(Frame::Text(text)) => {
                heard = Instant::now();
                let Ok(mut room) = state.lock() else {
                    break;
                };
                room.evaluate(id, &text);
            }
            Ok(Frame::Close(_)) => break,
            Ok(_) => {
                heard = Instant::now();
                let _ = socket.flush();
            }
            Err(tungstenite::Error::Io(error))
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) => {}
            Err(_) => break,
        }
    }
    if let Ok(mut room) = state.lock() {
        room.remove(id);
    }
    let _ = socket.close(None);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::collab::{CollabDialect, CollabEvent};

    fn pair(mode: &str) -> (Box<dyn Session>, Box<dyn Session>) {
        let port = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let address = format!("http://127.0.0.1:{port}?mode={mode}");
        let mut host = Lan
            .join(
                &address,
                "new",
                Some(NewSession {
                    language: Language::Strudel,
                    subset: CollabDialect::Rustel,
                }),
                "host".into(),
            )
            .unwrap();
        wait(&mut [&mut *host], |sessions| sessions[0].is_joined());
        host.push_text("s(\"bd\")");
        let mut guest = Lan
            .join(&address, host.link(), None, "guest".into())
            .unwrap();
        wait(&mut [&mut *host, &mut *guest], |sessions| {
            sessions
                .iter()
                .all(|s| s.is_joined() && s.text() == "s(\"bd\")" && s.peers().len() == 1)
        });
        (host, guest)
    }

    fn wait(sessions: &mut [&mut dyn Session], condition: impl Fn(&[&mut dyn Session]) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            for session in sessions.iter_mut() {
                session.poll();
            }
            if condition(sessions) {
                break;
            }
            assert!(Instant::now() < deadline, "LAN synchronization timed out");
            thread::sleep(POLL);
        }
    }

    fn evaluations(sessions: &mut [&mut dyn Session], duration: Duration) -> Vec<Vec<String>> {
        let deadline = Instant::now() + duration;
        let mut seen = vec![Vec::new(); sessions.len()];
        while Instant::now() < deadline {
            for (index, session) in sessions.iter_mut().enumerate() {
                for event in session.poll() {
                    if let CollabEvent::Evaluated { body, .. }
                    | CollabEvent::Approved { body, .. } = event
                    {
                        seen[index].push(body);
                    }
                }
            }
            thread::sleep(POLL);
        }
        seen
    }

    #[test]
    fn concurrent_edits_presence_and_rejoining() {
        let (mut host, mut guest) = pair("anarchy");
        host.push_text("s(\"bd\") // host");
        guest.push_text("// guest\ns(\"bd\")");
        guest.push_caret(0, 8);
        wait(&mut [&mut *host, &mut *guest], |s| {
            s[0].text() == s[1].text()
                && s[0].text().contains("// host")
                && s[0].text().contains("// guest")
                && s[0].peers()[0].caret.is_some()
                && s[0].me().1 != s[1].me().1
        });
        let source = host.text().to_owned();
        let invite = host.link().to_owned();
        guest.leave();
        wait(&mut [&mut *host], |s| s[0].peers().is_empty());
        let mut guest = Lan.join("", &invite, None, "guest".into()).unwrap();
        wait(&mut [&mut *host, &mut *guest], |s| {
            s[1].is_joined() && s[1].text() == source
        });
        assert!(guest.publish_evaluation(&source));
        let got = evaluations(&mut [&mut *host, &mut *guest], Duration::from_millis(650));
        assert_eq!(got, vec![vec![source.clone()], vec![source]]);
    }

    #[test]
    fn democracy_requires_distinct_voters_and_dictatorship_rejects_guest() {
        let (mut host, mut guest) = pair("democracy");
        let source = host.text().to_owned();
        assert!(guest.publish_evaluation(&source));
        assert!(guest.publish_evaluation(&source));
        let got = evaluations(&mut [&mut *host, &mut *guest], Duration::from_millis(400));
        assert_eq!(got, vec![Vec::<String>::new(), Vec::new()]);
        assert!(host.publish_evaluation(&source));
        let got = evaluations(&mut [&mut *host, &mut *guest], Duration::from_millis(650));
        assert_eq!(got, vec![vec![source.clone()], vec![source]]);
        let (mut host, mut guest) = pair("dictatorship");
        let source = host.text().to_owned();
        assert!(guest.publish_evaluation(&source));
        let got = evaluations(&mut [&mut *host, &mut *guest], Duration::from_millis(400));
        assert!(got.iter().all(Vec::is_empty));
        assert!(host.publish_evaluation(&source));
        let got = evaluations(&mut [&mut *host, &mut *guest], Duration::from_millis(650));
        assert_eq!(got, vec![vec![source.clone()], vec![source]]);
    }

    #[test]
    fn alternating_turns_and_bad_invitation() {
        let (mut host, mut guest) = pair("turn-taking");
        let source = host.text().to_owned();
        assert!(guest.publish_evaluation(&source));
        assert!(
            evaluations(&mut [&mut *host, &mut *guest], Duration::from_millis(400))
                .iter()
                .all(Vec::is_empty)
        );
        assert!(host.publish_evaluation(&source));
        assert!(
            evaluations(&mut [&mut *host, &mut *guest], Duration::from_millis(650))
                .iter()
                .all(|seen| seen == &[source.clone()])
        );
        assert!(guest.publish_evaluation(&source));
        assert!(
            evaluations(&mut [&mut *host, &mut *guest], Duration::from_millis(650))
                .iter()
                .all(|seen| seen == &[source.clone()])
        );
        let invalid = host
            .link()
            .replace(host.room(), "00000000000000000000000000000000");
        let url = guest_target("", &invalid).unwrap().ws_url;
        assert!(tungstenite::connect(url).is_err());
    }

    #[test]
    fn rejects_unshared_scores_and_stops_every_peer() {
        let (mut host, mut guest) = pair("dictatorship");
        assert!(host.publish_evaluation("s(\"not-in-room\")"));
        assert!(
            evaluations(&mut [&mut *host, &mut *guest], Duration::from_millis(400))
                .iter()
                .all(Vec::is_empty)
        );
        assert!(guest.publish_stop());
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            guest.poll();
            if host
                .poll()
                .iter()
                .any(|event| matches!(event, CollabEvent::Stopped { user } if user == "guest"))
            {
                break;
            }
            assert!(Instant::now() < deadline, "stop did not reach host");
            thread::sleep(POLL);
        }
    }

    #[test]
    fn democracy_marks_every_voter_as_approved() {
        let (mut host, mut guest) = pair("democracy");
        let source = host.text().to_owned();
        assert!(guest.publish_evaluation(&source));
        assert!(
            evaluations(&mut [&mut *host, &mut *guest], Duration::from_millis(250))
                .iter()
                .all(Vec::is_empty)
        );
        assert!(host.publish_evaluation(&source));
        let deadline = Instant::now() + Duration::from_secs(3);
        let (mut host_approved, mut guest_approved) = (false, false);
        while Instant::now() < deadline && !(host_approved && guest_approved) {
            for event in host.poll() {
                if matches!(event, CollabEvent::Approved { body, .. } if body == source) {
                    host_approved = true;
                }
            }
            for event in guest.poll() {
                if matches!(event, CollabEvent::Approved { body, .. } if body == source) {
                    guest_approved = true;
                }
            }
            thread::sleep(POLL);
        }
        assert!(host_approved, "completing voter must receive Approved");
        assert!(guest_approved, "initial voter must also receive Approved");
    }
}
