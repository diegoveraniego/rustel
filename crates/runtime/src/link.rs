//! Ableton Link sync: one session on the local network, its tempo and
//! its transport, shared with whatever else speaks the protocol.
//!
//! The participant is an actor thread behind a cheap handle. It keeps
//! one UDP socket on the multicast group every participant listens on,
//! joined on every interface the machine has, loopback included, says
//! it is alive once a second, and answers everyone else's
//! announcements. Tempo is the session's own beat grid, carried in every
//! announcement; the grid a participant changes outranks the one it
//! heard, so a tempo someone sets reaches everyone. Transport is a
//! playing flag with a timestamp, and the newer decision wins. When
//! another session appears, its founder is measured with pings until
//! the two session clocks are known well enough to say which one to
//! stand in, and a participant that changes session takes the grid and
//! the clock of the one it joins.
//!
//! Shared by the live command and the studio, because both steer the
//! same scheduler with what the session says.

mod core;
mod wire;

use std::collections::HashMap;
use std::io;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// How often a participant says it is alive.
const ALIVE_INTERVAL: Duration = Duration::from_secs(1);
/// A peer not heard from for this long has gone.
const PEER_LIFETIME: Duration = Duration::from_secs(5);
/// The least time between two responses, so an arrival burst cannot
/// flood the network with replies.
const RESPONSE_LIMIT: Duration = Duration::from_millis(50);
/// How long a measurement waits for a pong before it sends its ping
/// again. The ping after a pong goes out at once; this is only for loss.
const RETRY_INTERVAL: Duration = Duration::from_millis(100);
/// Pings gone unanswered before a target is given up on.
const MEASURE_RETRIES: u32 = 5;
/// Samples enough for a session clock to be decided on.
const MEASURE_SAMPLES: usize = 24;
/// How long a measured session waits before it is measured again: a
/// foreign session not joined, and the founder of the session stood in.
const REMEASURE_AFTER: Duration = Duration::from_secs(10);
/// How long a member waits for the founder of its session before it
/// re-founds the session where the grid stands. A founder announces
/// once a second and a peer is gone after [`PEER_LIFETIME`], so a
/// founder silent this long has left. The session needs a founder: it
/// is the founder a member measures its clock against, and the one a
/// new participant measures to join.
const FOUNDER_GRACE: Duration = Duration::from_secs(10);
/// How long a target that never answered waits before it is asked
/// again. Loss is common and cheap to retry, unlike a decline.
const SILENT_RETRY_AFTER: Duration = Duration::from_secs(1);
/// How long a pacer may sleep between wake-ups. Every deadline in the
/// actor is far longer than this, so no deadline waits for another.
const WAKE: Duration = Duration::from_millis(100);
/// Upper bound on tracked peers and foreign session state maps so spoofed
/// multicast traffic on the local network cannot grow memory unboundedly.
const MAX_TRACKED_ENTRIES: usize = 256;
/// Burst and steady refill cap for answering incoming measurement pings so an
/// unauthenticated UDP flood cannot trigger unbounded Pong traffic. A Link
/// peer's measurement asks for about 51 pongs back to back: it wants more
/// than 100 data points, two per pong, and gives up after 5 unanswered
/// pings. The burst answers two whole measurements at once.
const PING_REPLY_BURST: u32 = 128;
const PING_REPLY_REFILL_PER_SEC: u64 = 64;

/// Insert into a bounded map, pruning stale entries and evicting the oldest
/// key first when at capacity.
fn insert_bounded<V>(
    map: &mut HashMap<[u8; 8], V>,
    key: [u8; 8],
    value: V,
    is_live: impl Fn(&V) -> bool,
    timestamp: impl Fn(&V) -> Instant,
) -> Option<V> {
    if !map.contains_key(&key) && map.len() >= MAX_TRACKED_ENTRIES {
        map.retain(|_, entry| is_live(entry));
        if map.len() >= MAX_TRACKED_ENTRIES
            && let Some(oldest) = map
                .iter()
                .min_by_key(|(_, entry)| timestamp(entry))
                .map(|(id, _)| *id)
        {
            map.remove(&oldest);
        }
    }
    map.insert(key, value)
}

/// What the session says, as the poller reads it. `cycle` is where the
/// four-beat grid stands at the moment of the read.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LinkStatus {
    /// Other participants heard lately.
    pub peers: usize,
    /// The session's tempo in beats per minute.
    pub bpm: f64,
    /// Whether the session's transport runs.
    pub playing: bool,
    /// Cycles of four beats on the session grid, right now.
    pub cycle: f64,
}

/// The part of the status the actor writes and every reader computes
/// the rest from.
#[derive(Clone, Copy, Debug, Default)]
struct Shared {
    peers: usize,
    timeline: wire::Timeline,
    playing: bool,
    host_offset: i64,
}

enum Command {
    Tempo(f64),
    Playing(bool),
    Shutdown,
}

/// A handle on the actor thread. Dropping it tells the session goodbye.
pub struct Link {
    shared: Arc<Mutex<Shared>>,
    commands: Sender<Command>,
}

impl Link {
    /// Join the network's session, starting one of our own at `bpm` with
    /// the grid already standing at `cycle`. Fails only where the socket
    /// could not be had at all.
    pub fn start(bpm: f64, cycle: f64) -> io::Result<Self> {
        let socket = bind_socket()?;
        // Pings and pongs run on a port of this participant's own, not
        // the one every participant shares: two of them on one machine
        // would otherwise have their unicast shared out from under them.
        let measure_socket = UdpSocket::bind(("0.0.0.0", 0))?;
        // Local peers still need the timing port when there is no default route.
        let measure_v4 = measure_socket.local_addr().ok().map(|bound| {
            (
                local_address().unwrap_or(Ipv4Addr::LOCALHOST.octets()),
                bound.port(),
            )
        });
        let (commands, inbox) = channel();
        let node_id = random_id();
        let session = found_session(node_id, bpm, cycle);
        let shared = Arc::new(Mutex::new(Shared {
            peers: 0,
            timeline: session.timeline,
            playing: session.start_stop.playing,
            host_offset: session.host_offset,
        }));
        let actor_shared = Arc::clone(&shared);
        let started = thread::Builder::new()
            .name("rustel-link".into())
            .spawn(move || {
                Actor::new(
                    socket,
                    measure_socket,
                    inbox,
                    actor_shared,
                    node_id,
                    measure_v4,
                    session,
                )
                .run();
            })
            .map_err(|error| {
                let _ = error;
                io::Error::other("the Link thread could not start")
            })?;
        let _ = started;
        Ok(Self { shared, commands })
    }

    /// What the session says now.
    pub fn status(&self) -> LinkStatus {
        let shared = *self
            .shared
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let ghost = host_micros(Instant::now()).saturating_add(shared.host_offset);
        LinkStatus {
            peers: shared.peers,
            bpm: wire::bpm(shared.timeline.micros_per_beat),
            playing: shared.playing,
            cycle: core::cycle_of(&shared.timeline, ghost),
        }
    }

    /// Change the session's tempo from here.
    pub fn set_tempo(&self, bpm: f64) {
        let _ = self.commands.send(Command::Tempo(bpm));
    }

    /// Tell the session this machine started or stopped.
    pub fn set_playing(&self, playing: bool) {
        let _ = self.commands.send(Command::Playing(playing));
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        let _ = self.commands.send(Command::Shutdown);
    }
}

/// One other participant, as its announcements left it.
struct Peer {
    addr: SocketAddr,
    session_id: [u8; 8],
    timeline: Option<wire::Timeline>,
    start_stop: Option<wire::StartStop>,
    measure_v4: Option<([u8; 4], u16)>,
    last_seen: Instant,
}

impl Peer {
    /// Where this peer answers a ping: its advertised IPv4 endpoint when
    /// well-formed and belonging to the same sender (or this machine), else
    /// the address its announcement came from.
    fn measure_endpoint(&self, local_interfaces: &[Ipv4Addr]) -> SocketAddr {
        if let Some((octets, port)) = self.measure_v4
            && port != 0
        {
            let ip = Ipv4Addr::from(octets);
            let valid_unicast = !ip.is_unspecified() && !ip.is_broadcast() && !ip.is_multicast();
            let same_host = match self.addr {
                SocketAddr::V4(sender) => {
                    *sender.ip() == ip
                        || (local_interfaces.contains(sender.ip())
                            && local_interfaces.contains(&ip))
                }
                SocketAddr::V6(_) => false,
            };
            if valid_unicast && same_host {
                return SocketAddrV4::new(ip, port).into();
            }
        }
        self.addr
    }

    fn is_founder_of(&self, session_id: [u8; 8]) -> bool {
        self.session_id == session_id
    }
}

/// The measurement under way: pings to one peer, and the clock samples
/// its pongs gave back.
struct Measure {
    peer: [u8; 8],
    session_id: [u8; 8],
    endpoint: SocketAddr,
    samples: Vec<i64>,
    /// Pings sent since the last pong came back.
    retries: u32,
    /// When an unanswered ping is sent again.
    next_ping: Instant,
}

struct Actor {
    socket: UdpSocket,
    measure_socket: UdpSocket,
    /// Every interface the session lives on: loopback for the other
    /// participants on this machine, and the network's route for the
    /// rest of the session.
    interfaces: Vec<Ipv4Addr>,
    group: SocketAddr,
    inbox: Receiver<Command>,
    shared: Arc<Mutex<Shared>>,
    node_id: [u8; 8],
    measure_v4: Option<([u8; 4], u16)>,
    session: core::Session,
    peers: HashMap<[u8; 8], Peer>,
    /// A foreign session measured lately and not joined.
    measured_elsewhere: HashMap<[u8; 8], Instant>,
    /// When the founder of the session stood in was last measured.
    ours_measured: Option<Instant>,
    /// When the founder of the session stood in was last heard. A member
    /// whose founder stays silent past [`FOUNDER_GRACE`] re-founds the
    /// session where the grid stands.
    founder_seen: Option<Instant>,
    /// A session whose target stayed quiet, and when it may be asked
    /// again. Silence is lost packets or a busy wire, not a decision,
    /// so it comes due far sooner than a session declined.
    silent_until: HashMap<[u8; 8], Instant>,
    measure: Option<Measure>,
    next_alive: Instant,
    last_announce: Option<Instant>,
    /// Token bucket throttling Pong replies to incoming measurement Pings.
    ping_reply_tokens: u32,
    ping_reply_refill_at: Instant,
    /// Set whenever the state changed, so the next announcement goes out
    /// at once instead of waiting for the second hand.
    announce_now: bool,
}

impl Actor {
    fn new(
        socket: UdpSocket,
        measure_socket: UdpSocket,
        inbox: Receiver<Command>,
        shared: Arc<Mutex<Shared>>,
        node_id: [u8; 8],
        measure_v4: Option<([u8; 4], u16)>,
        session: core::Session,
    ) -> Self {
        let interfaces = session_interfaces();
        for interface in &interfaces {
            socket
                .join_multicast_v4(&Ipv4Addr::from(wire::GROUP), interface)
                .ok();
        }
        socket.set_multicast_loop_v4(true).ok();
        socket.set_read_timeout(Some(Duration::from_millis(1))).ok();
        Self {
            group: SocketAddrV4::new(Ipv4Addr::from(wire::GROUP), wire::PORT).into(),
            socket,
            interfaces,
            measure_socket,
            inbox,
            shared,
            node_id,
            measure_v4,
            session,
            peers: HashMap::new(),
            measured_elsewhere: HashMap::new(),
            ours_measured: None,
            founder_seen: None,
            silent_until: HashMap::new(),
            measure: None,
            next_alive: Instant::now(),
            last_announce: None,
            ping_reply_tokens: PING_REPLY_BURST,
            ping_reply_refill_at: Instant::now(),
            announce_now: true,
        }
    }

    fn run(mut self) {
        while self.turn() {}
        self.say_bye_bye();
    }

    /// One wake-up: whatever arrived, whatever came in from the handle,
    /// and whatever is due. False when the session is over.
    fn turn(&mut self) -> bool {
        let now = Instant::now();
        let next_deadline = [
            Some(self.next_alive),
            self.measure.as_ref().map(|m| m.next_ping),
        ]
        .into_iter()
        .flatten()
        .min()
        .unwrap_or(now + ALIVE_INTERVAL);
        // Sleep only as long as the next deadline allows, minus a
        // wake-up's worth so a deadline is never slept past.
        let wait = next_deadline
            .saturating_duration_since(now)
            .min(WAKE)
            .max(Duration::from_millis(1));
        let mut buffer = [0u8; wire::MAX_MESSAGE];
        // Discovery is read without waiting long: its timing is not
        // precise, and the turn must get to the measurement socket.
        self.socket
            .set_read_timeout(Some(Duration::from_millis(1)))
            .ok();
        if let Ok((len, from)) = self.socket.recv_from(&mut buffer) {
            self.hear(&buffer[..len], from, Instant::now());
        }
        // The measurement socket holds the rest of the wait, and a pong
        // wakes it the moment it lands.
        self.measure_socket.set_read_timeout(Some(wait)).ok();
        if let Ok((len, from)) = self.measure_socket.recv_from(&mut buffer) {
            self.hear(&buffer[..len], from, Instant::now());
        }
        while let Ok(command) = self.inbox.try_recv() {
            match command {
                Command::Tempo(bpm) => {
                    self.session.initiate_tempo(bpm, self.ghost_now());
                    self.announce_now = true;
                }
                Command::Playing(playing) => {
                    self.session.set_playing(playing, self.ghost_now());
                    self.announce_now = true;
                }
                Command::Shutdown => return false,
            }
        }
        self.maintain(Instant::now());
        true
    }

    fn hear(&mut self, datagram: &[u8], from: SocketAddr, at: Instant) {
        let Some(packet) = wire::decode(datagram) else {
            return;
        };
        match packet {
            wire::DiscoveryOrState::Discovery(message) => {
                self.hear_discovery(message, from, at);
            }
            wire::DiscoveryOrState::State(message) => match message.kind {
                wire::StateKind::Ping => self.answer_ping(message, from, at),
                wire::StateKind::Pong => self.hear_pong(message, from, at),
            },
        }
    }

    fn hear_discovery(&mut self, message: wire::Discovery, from: SocketAddr, at: Instant) {
        let state = message.state;
        if state.node_id == self.node_id || from.port() == 0 {
            return;
        }
        if message.kind == wire::DiscoveryKind::ByeBye {
            self.peers.remove(&state.node_id);
            self.publish();
            return;
        }
        let changed = insert_bounded(
            &mut self.peers,
            state.node_id,
            Peer {
                addr: from,
                session_id: state.session_id,
                timeline: state.timeline,
                start_stop: state.start_stop,
                measure_v4: state.measure_v4,
                last_seen: at,
            },
            |peer| at.saturating_duration_since(peer.last_seen) < PEER_LIFETIME,
            |peer| peer.last_seen,
        )
        .is_none();
        let adopted = if state.session_id == self.session.id {
            let timeline = state
                .timeline
                .is_some_and(|timeline| self.session.adopt_timeline(timeline));
            let start_stop = state
                .start_stop
                .is_some_and(|start_stop| self.session.observe_start_stop(start_stop));
            timeline || start_stop
        } else {
            false
        };
        self.announce_now |= adopted;
        // The founder of the session stood in announcing it: the session
        // still has the clock its members measure against.
        if state.session_id == self.session.id && state.session_id == state.node_id {
            self.founder_seen = Some(at);
        }
        // An announcement gets a reply to its author alone, so a crowded
        // network still hears from a participant that arrived last.
        if message.kind == wire::DiscoveryKind::Alive
            && (changed || adopted)
            && self.quiet_long_enough(at)
        {
            self.send_discovery(from, wire::DiscoveryKind::Response);
        }
        self.publish();
    }

    /// Whether enough time has passed since the last thing this
    /// participant put on the network.
    fn quiet_long_enough(&self, at: Instant) -> bool {
        self.last_announce
            .is_none_or(|sent| at.saturating_duration_since(sent) >= RESPONSE_LIMIT)
    }

    /// Answer a ping with the session, this machine's ghost now, and the
    /// ping's own validated times echoed back.
    fn answer_ping(&mut self, message: wire::StateMessage, from: SocketAddr, at: Instant) {
        if from.port() == 0 || message.host_time.is_none_or(|time| time == 0) {
            return;
        }
        let elapsed = at.saturating_duration_since(self.ping_reply_refill_at);
        let added = ((elapsed.as_millis() as u64).saturating_mul(PING_REPLY_REFILL_PER_SEC) / 1000)
            .min(u64::from(PING_REPLY_BURST)) as u32;
        if added > 0 {
            self.ping_reply_tokens = (self.ping_reply_tokens + added).min(PING_REPLY_BURST);
            self.ping_reply_refill_at = at;
        }
        if self.ping_reply_tokens == 0 {
            return;
        }
        self.ping_reply_tokens -= 1;
        let reply = wire::encode_state(
            &wire::StateMessage {
                kind: wire::StateKind::Pong,
                session_id: Some(self.session.id),
                ghost_time: Some(self.ghost_now()),
                host_time: message.host_time,
                prev_ghost_time: message.prev_ghost_time,
            },
            &[],
        );
        if let Some(reply) = reply {
            let _ = self.measure_socket.send_to(&reply, from);
        }
    }

    /// A pong from the target of the measurement. The times it echoes
    /// back are the pairing the samples need: the host time and ghost
    /// time of the ping that asked, and the ghost time of the pong before
    /// it. Answering a pong with the next ping at once is what keeps the
    /// pairing tight; the interval is only for a ping that went missing.
    fn hear_pong(&mut self, message: wire::StateMessage, from: SocketAddr, at: Instant) {
        let Some((target_session, peer_id, endpoint)) = self
            .measure
            .as_ref()
            .map(|measure| (measure.session_id, measure.peer, measure.endpoint))
        else {
            return;
        };
        if from != endpoint {
            return;
        }
        if message.session_id != Some(target_session) {
            // The target moved to another session: measure that instead
            // of dropping its answers on the floor.
            if message.session_id.is_some() {
                self.measure = None;
            }
            return;
        }
        let (Some(ghost_time), Some(host_time)) = (message.ghost_time, message.host_time) else {
            return;
        };
        if ghost_time == 0 || host_time == 0 {
            return;
        }
        let host_now = host_micros(at);
        let decided = if let Some(measure) = self.measure.as_mut() {
            // Every operand but host_now is peer-supplied, so each
            // step saturates: an absurd answer is a sample like any
            // other, not an unwind.
            // Both means are exact: a saturated add of two extremes
            // halves to the wrong value, and the offset and the beat
            // grid follow it.
            measure
                .samples
                .push(ghost_time.saturating_sub(core::mean(host_now, host_time)));
            if let Some(prev_ghost) = message.prev_ghost_time.filter(|time| *time != 0) {
                measure
                    .samples
                    .push(core::mean(ghost_time, prev_ghost).saturating_sub(host_time));
            }
            measure.samples.truncate(MEASURE_SAMPLES * 2);
            let done = measure.samples.len() >= MEASURE_SAMPLES;
            if !done {
                measure.retries = 0;
                measure.next_ping = at + RETRY_INTERVAL;
                let ping = wire::encode_state(
                    &wire::StateMessage {
                        kind: wire::StateKind::Ping,
                        session_id: None,
                        ghost_time: None,
                        host_time: Some(host_now),
                        prev_ghost_time: Some(ghost_time),
                    },
                    &[],
                );
                if let Some(ping) = ping {
                    let _ = self.measure_socket.send_to(&ping, measure.endpoint);
                }
            }
            done
        } else {
            return;
        };
        if !decided {
            return;
        }
        let Some(offset) = self
            .measure
            .as_mut()
            .and_then(|measure| core::median(&mut measure.samples))
        else {
            return;
        };
        if target_session == self.session.id {
            // The session this machine stands in, measured against its
            // founder: the offset tracks the founder's clock.
            self.session.host_offset = offset;
            self.ours_measured = Some(at);
            self.founder_seen = Some(at);
        } else {
            let their_session = core::Session {
                id: target_session,
                timeline: self
                    .peers
                    .get(&peer_id)
                    .and_then(|peer| peer.timeline)
                    .filter(|timeline| wire::valid_micros_per_beat(timeline.micros_per_beat))
                    .unwrap_or(self.session.timeline),
                start_stop: self
                    .peers
                    .get(&peer_id)
                    .and_then(|peer| peer.start_stop)
                    .unwrap_or(self.session.start_stop),
                host_offset: offset,
            };
            let join = core::should_join(
                self.session.id,
                self.session.host_offset,
                their_session.id,
                their_session.host_offset,
            );
            if join {
                self.session.join(&their_session);
                self.ours_measured = Some(at);
                self.founder_seen = Some(at);
                self.announce_now = true;
            } else {
                insert_bounded(
                    &mut self.measured_elsewhere,
                    target_session,
                    at,
                    |measured| at.saturating_duration_since(*measured) < REMEASURE_AFTER,
                    |measured| *measured,
                );
            }
        }
        self.measure = None;
        self.publish();
    }

    /// The periodic work: announcements, peer expiry, the measurement.
    fn maintain(&mut self, now: Instant) {
        self.refound_without_a_founder(now);
        self.peers
            .retain(|_, peer| now.saturating_duration_since(peer.last_seen) < PEER_LIFETIME);
        self.measured_elsewhere
            .retain(|_, measured| now.saturating_duration_since(*measured) < REMEASURE_AFTER);
        self.silent_until.retain(|_, until| now < *until);
        self.maintain_measurement(now);
        if self.announce_now || (now >= self.next_alive && self.quiet_long_enough(now)) {
            self.send_discovery(self.group, wire::DiscoveryKind::Alive);
            self.next_alive = now + ALIVE_INTERVAL;
            self.announce_now = false;
        }
        self.publish();
    }

    /// Stand as the founder of the session again when its founder is
    /// gone. A session lives on its founder's clock: the members measure
    /// themselves against it, and a new participant measures it to join.
    /// A founder can leave, and two participants that join each other's
    /// sessions at once leave both sessions without one - a member of
    /// either is left with no founder to measure and no way back to one
    /// grid. Each member then re-founds the session where the grid
    /// stands, keeping its tempo, its phase and its clock, so a founder
    /// is announcing it again and the participants merge.
    fn refound_without_a_founder(&mut self, now: Instant) {
        if self.session.id == self.node_id {
            return;
        }
        let founder_gone = self
            .founder_seen
            .is_none_or(|seen| now.duration_since(seen) >= FOUNDER_GRACE);
        if !founder_gone {
            return;
        }
        self.session.refound(self.node_id);
        self.announce_now = true;
    }

    /// Keep one peer measured at a time: the founder of the session stood
    /// in, else the founder of another session, each when not measured
    /// lately. A ping the target never answered is sent again, and a
    /// target that stays quiet is given up on until its session comes due
    /// again.
    fn maintain_measurement(&mut self, now: Instant) {
        self.maintain_target(now);
        let Some(measure) = self.measure.as_ref() else {
            return;
        };
        if now < measure.next_ping {
            return;
        }
        let (endpoint, session_id, retries) =
            (measure.endpoint, measure.session_id, measure.retries);
        if retries >= MEASURE_RETRIES {
            insert_bounded(
                &mut self.silent_until,
                session_id,
                now + SILENT_RETRY_AFTER,
                |until| now < *until,
                |until| *until,
            );
            self.measure = None;
            return;
        }
        let host_time = host_micros(now);
        if let Some(measure) = self.measure.as_mut() {
            measure.retries = retries + 1;
            measure.next_ping = now + RETRY_INTERVAL;
        }
        let ping = wire::encode_state(
            &wire::StateMessage {
                kind: wire::StateKind::Ping,
                session_id: None,
                ghost_time: None,
                host_time: Some(host_time),
                prev_ghost_time: None,
            },
            &[],
        );
        if let Some(ping) = ping {
            let _ = self.measure_socket.send_to(&ping, endpoint);
        }
    }

    fn maintain_target(&mut self, now: Instant) {
        if self.measure.is_some() {
            return;
        }
        let local_interfaces = machine_interfaces();
        let mut ours = None;
        let mut other = None;
        for (id, peer) in &self.peers {
            if *id == self.node_id || !peer.is_founder_of(*id) {
                continue;
            }
            if peer.session_id == self.session.id {
                let measured_lately = self.ours_measured.is_some_and(|measured| {
                    now.saturating_duration_since(measured) < REMEASURE_AFTER
                });
                if !measured_lately {
                    ours = Some((
                        *id,
                        peer.session_id,
                        peer.measure_endpoint(&local_interfaces),
                    ));
                    break;
                }
                continue;
            }
            let declined_lately = self
                .measured_elsewhere
                .get(&peer.session_id)
                .is_some_and(|measured| now.saturating_duration_since(*measured) < REMEASURE_AFTER);
            let silent_lately = self
                .silent_until
                .get(&peer.session_id)
                .is_some_and(|until| now < *until);
            if !declined_lately && !silent_lately {
                other = other.or(Some((
                    *id,
                    peer.session_id,
                    peer.measure_endpoint(&local_interfaces),
                )));
            }
        }
        let Some((peer, session_id, endpoint)) = ours.or(other) else {
            return;
        };
        self.silent_until.remove(&session_id);
        self.measure = Some(Measure {
            peer,
            session_id,
            endpoint: same_machine_endpoint(endpoint, &local_interfaces),
            samples: Vec::new(),
            retries: 0,
            next_ping: now,
        });
    }

    /// One announcement: to the group when leaving it unsaid, and to one
    /// address when answering it.
    fn send_discovery(&mut self, to: SocketAddr, kind: wire::DiscoveryKind) {
        #[cfg(feature = "test-support")]
        if off_the_wire() {
            return;
        }
        self.last_announce = Some(Instant::now());
        let state = wire::PeerState {
            node_id: self.node_id,
            session_id: self.session.id,
            timeline: Some(self.session.timeline),
            start_stop: Some(self.session.start_stop),
            measure_v4: match kind {
                wire::DiscoveryKind::Alive | wire::DiscoveryKind::Response => self.measure_v4,
                wire::DiscoveryKind::ByeBye => None,
            },
        };
        let message = wire::Discovery {
            kind,
            ttl: 1,
            state,
        };
        if let Some(bytes) = wire::encode_discovery(&message) {
            if to.ip().is_multicast() {
                // The announcement goes out once per interface, so the
                // participants on this machine and on the network both
                // hear it.
                for interface in &self.interfaces {
                    set_multicast_interface(&self.socket, *interface);
                    let _ = self.socket.send_to(&bytes, to);
                }
            } else {
                let _ = self.socket.send_to(&bytes, to);
            }
        }
    }

    fn say_bye_bye(&mut self) {
        self.send_discovery(self.group, wire::DiscoveryKind::ByeBye);
    }

    fn ghost_now(&self) -> i64 {
        self.session.ghost_at(host_micros(Instant::now()))
    }

    fn publish(&self) {
        let mut shared = self
            .shared
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        shared.peers = self.peers.len();
        shared.timeline = self.session.timeline;
        shared.playing = self.session.start_stop.playing;
        shared.host_offset = self.session.host_offset;
    }
}

/// Host time in microseconds: the wall clock, read through a monotonic
/// step, so it never runs backwards between reads.
fn host_micros(at: Instant) -> i64 {
    static ANCHOR: std::sync::OnceLock<(Instant, u128)> = std::sync::OnceLock::new();
    let (start, wall) = ANCHOR.get_or_init(|| {
        (
            Instant::now(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|since| since.as_micros())
                .unwrap_or(0),
        )
    });
    let micros = wall + at.saturating_duration_since(*start).as_micros();
    micros.min(i64::MAX as u128) as i64
}

/// A session founded here. As in Link, its ghost time starts at 0 now,
/// so a session founded earlier elsewhere is ahead, and this one joins it.
fn found_session(id: [u8; 8], bpm: f64, cycle: f64) -> core::Session {
    let mut session = core::Session::found(id, bpm, cycle, 0);
    session.host_offset = -host_micros(Instant::now());
    session
}

/// An id no other participant on this network is likely to hold.
fn random_id() -> [u8; 8] {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let count = COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|since| since.as_nanos() as u64)
        .unwrap_or(0);
    let mixed = nanos ^ count.rotate_left(32) ^ u64::from(std::process::id()).rotate_left(17);
    mixed.to_be_bytes()
}

/// The address this machine sends multicast from, found without sending
/// anything: a connect only asks the routing table which interface would
/// carry it.
fn local_address() -> Option<[u8; 4]> {
    let probe = UdpSocket::bind("0.0.0.0:0").ok()?;
    probe.connect("8.8.8.8:80").ok()?;
    match probe.local_addr().ok()? {
        SocketAddr::V4(address) => Some(address.ip().octets()),
        SocketAddr::V6(_) => None,
    }
}

/// Test hook: set once by a test before its first `Link::start`, and
/// every session of the process speaks only on loopback, joining no
/// interface the OS may ask permission for.
#[cfg(feature = "test-support")]
static LOOPBACK_ONLY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Keep every session of this process on loopback. A test installs this
/// once, before its first `Link::start`.
#[cfg(feature = "test-support")]
pub fn speak_only_on_loopback() {
    LOOPBACK_ONLY.store(true, Ordering::Relaxed);
}

/// Test hook: set once by a test before its first `Link::start`, and
/// every session of the process stays off the wire: no group joined,
/// nothing said, so no packet arrives that the OS would ask consent to.
#[cfg(feature = "test-support")]
static OFF_THE_WIRE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Keep every session of this process off the wire. A test installs this
/// once, before its first `Link::start`: the session's tempo, transport
/// and steering still work, only unheard and unsaid.
#[cfg(feature = "test-support")]
pub fn keep_the_session_off_the_wire() {
    OFF_THE_WIRE.store(true, Ordering::Relaxed);
}

/// Whether every session of this process stays off the wire.
#[cfg(feature = "test-support")]
fn off_the_wire() -> bool {
    OFF_THE_WIRE.load(Ordering::Relaxed)
}

/// Every interface the session lives on. Loopback is always there: two
/// participants on one machine find each other on it, with or without a
/// network.
fn session_interfaces() -> Vec<Ipv4Addr> {
    #[cfg(feature = "test-support")]
    if off_the_wire() {
        return Vec::new();
    }
    #[cfg(feature = "test-support")]
    if LOOPBACK_ONLY.load(Ordering::Relaxed) {
        return vec![Ipv4Addr::LOCALHOST];
    }
    machine_interfaces()
}

/// The addresses this machine holds, whatever the session speaks on: a
/// peer whose endpoint sits on one of them is a peer on this machine.
fn machine_interfaces() -> Vec<Ipv4Addr> {
    let mut interfaces = vec![Ipv4Addr::LOCALHOST];
    if let Some(address) = local_address().map(Ipv4Addr::from)
        && !interfaces.contains(&address)
    {
        interfaces.push(address);
    }
    interfaces
}

/// Where a peer on this machine answers its pings. An endpoint on one of
/// our own interfaces is this machine's address, and loopback reaches it
/// with no network: the OS may refuse that network, and same-machine
/// participants merge all the same.
fn same_machine_endpoint(endpoint: SocketAddr, interfaces: &[Ipv4Addr]) -> SocketAddr {
    match endpoint {
        SocketAddr::V4(address) if interfaces.contains(address.ip()) => {
            SocketAddrV4::new(Ipv4Addr::LOCALHOST, address.port()).into()
        }
        other => other,
    }
}

/// Bind the shared port, allowing the other participants on this machine
/// to keep theirs: two Link apps on one desk are two participants.
#[cfg(unix)]
fn bind_socket() -> io::Result<UdpSocket> {
    use std::os::fd::FromRawFd;
    let fd = unsafe { libc::socket(libc::AF_INET, libc::SOCK_DGRAM, 0) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    for option in [libc::SO_REUSEADDR, libc::SO_REUSEPORT] {
        let one: libc::c_int = 1;
        let set = unsafe {
            libc::setsockopt(
                fd,
                libc::SOL_SOCKET,
                option,
                &one as *const _ as *const libc::c_void,
                std::mem::size_of::<libc::c_int>() as libc::socklen_t,
            )
        };
        if set < 0 {
            let error = io::Error::last_os_error();
            unsafe { libc::close(fd) };
            return Err(error);
        }
    }
    // Only macOS and the BSDs have `sin_len`, so zero the struct and set the
    // fields that every Unix has.
    let mut address: libc::sockaddr_in = unsafe { std::mem::zeroed() };
    address.sin_family = libc::AF_INET as libc::sa_family_t;
    address.sin_port = wire::PORT.to_be();
    // The wildcard address, not loopback: macOS delivers the group only
    // to a socket bound to every interface.
    address.sin_addr.s_addr = libc::INADDR_ANY;
    let bound = unsafe {
        libc::bind(
            fd,
            &address as *const _ as *const libc::sockaddr,
            std::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t,
        )
    };
    if bound < 0 {
        let error = io::Error::last_os_error();
        unsafe { libc::close(fd) };
        return Err(error);
    }
    Ok(unsafe { UdpSocket::from_raw_fd(fd) })
}

#[cfg(windows)]
fn bind_socket() -> io::Result<UdpSocket> {
    use std::os::windows::io::FromRawSocket;
    use windows_sys::Win32::Networking::WinSock::{
        AF_INET, IN_ADDR, IN_ADDR_0, IPPROTO_UDP, SO_REUSEADDR, SOCK_DGRAM, SOCKADDR, SOCKADDR_IN,
        SOCKET_ERROR, SOL_SOCKET, bind, closesocket, setsockopt, socket,
    };

    // Winsock starts on demand with the first std socket; a raw socket
    // made before any std one would find it never started.
    drop(UdpSocket::bind(("0.0.0.0", 0))?);
    let handle = unsafe { socket(AF_INET as i32, SOCK_DGRAM, IPPROTO_UDP) };
    if handle == usize::MAX {
        return Err(winsock_error("socket"));
    }
    let one: u32 = 1;
    let set = unsafe {
        setsockopt(
            handle,
            SOL_SOCKET,
            SO_REUSEADDR,
            &one as *const u32 as *const u8,
            std::mem::size_of::<u32>() as i32,
        )
    };
    if set == SOCKET_ERROR {
        let error = winsock_error("setsockopt");
        unsafe { closesocket(handle) };
        return Err(error);
    }
    let address = SOCKADDR_IN {
        sin_family: AF_INET,
        sin_port: wire::PORT.to_be(),
        sin_addr: IN_ADDR {
            S_un: IN_ADDR_0 { S_addr: 0 },
        },
        sin_zero: [0; 8],
    };
    let bound = unsafe {
        bind(
            handle,
            &address as *const SOCKADDR_IN as *const SOCKADDR,
            std::mem::size_of::<SOCKADDR_IN>() as i32,
        )
    };
    if bound == SOCKET_ERROR {
        let error = winsock_error("bind");
        unsafe { closesocket(handle) };
        return Err(error);
    }
    Ok(unsafe { UdpSocket::from_raw_socket(handle as u64) })
}

/// The last Winsock failure, as an error that names the call.
#[cfg(windows)]
fn winsock_error(call: &str) -> io::Error {
    use windows_sys::Win32::Networking::WinSock::WSAGetLastError;
    let code = unsafe { WSAGetLastError() };
    io::Error::other(format!("Winsock {call} failed: {code}"))
}

#[cfg(not(any(unix, windows)))]
fn bind_socket() -> io::Result<UdpSocket> {
    UdpSocket::bind(("0.0.0.0", wire::PORT))
}

/// Name the interface multicast leaves by. Left unsaid, the first send
/// can stall for seconds while the kernel looks for a route, which a
/// session that has just begun cannot wait out.
#[cfg(unix)]
fn set_multicast_interface(socket: &UdpSocket, interface: Ipv4Addr) {
    use std::os::fd::AsRawFd;
    // IP_MULTICAST_IF: a different number on the BSDs than on Linux.
    let option = if cfg!(any(target_os = "macos", target_os = "ios")) {
        9
    } else {
        32
    };
    let address = libc::in_addr {
        s_addr: u32::from_ne_bytes(interface.octets()),
    };
    let set = unsafe {
        libc::setsockopt(
            socket.as_raw_fd(),
            libc::IPPROTO_IP,
            option,
            &address as *const _ as *const libc::c_void,
            std::mem::size_of::<libc::in_addr>() as libc::socklen_t,
        )
    };
    let _ = set;
}

#[cfg(windows)]
fn set_multicast_interface(socket: &UdpSocket, interface: Ipv4Addr) {
    use std::os::windows::io::AsRawSocket;
    use windows_sys::Win32::Networking::WinSock::{
        IN_ADDR, IN_ADDR_0, IP_MULTICAST_IF, IPPROTO_IP, setsockopt,
    };

    let address = IN_ADDR {
        S_un: IN_ADDR_0 {
            S_addr: u32::from_ne_bytes(interface.octets()),
        },
    };
    let set = unsafe {
        setsockopt(
            socket.as_raw_socket() as usize,
            IPPROTO_IP,
            IP_MULTICAST_IF,
            &address as *const IN_ADDR as *const u8,
            std::mem::size_of::<IN_ADDR>() as i32,
        )
    };
    let _ = set;
}

#[cfg(not(any(unix, windows)))]
fn set_multicast_interface(socket: &UdpSocket, interface: Ipv4Addr) {
    let _ = (socket, interface);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_session_speaks_on_loopback_whatever_the_network() {
        assert!(session_interfaces().contains(&Ipv4Addr::LOCALHOST));
    }

    #[test]
    fn a_peer_on_this_machine_is_measured_over_loopback() {
        let lan = Ipv4Addr::new(192, 168, 1, 5);
        let interfaces = vec![Ipv4Addr::LOCALHOST, lan];
        let same = same_machine_endpoint(SocketAddrV4::new(lan, 41000).into(), &interfaces);
        assert_eq!(same, SocketAddrV4::new(Ipv4Addr::LOCALHOST, 41000).into());
        let away = Ipv4Addr::new(192, 168, 1, 9);
        assert_eq!(
            same_machine_endpoint(SocketAddrV4::new(away, 41000).into(), &interfaces),
            SocketAddrV4::new(away, 41000).into()
        );
    }

    /// Two participants on this machine, both with the port they share:
    /// the bind every participant makes.
    #[test]
    fn two_participants_can_hold_the_same_port() {
        let Ok(first) = bind_socket() else {
            return;
        };
        let second = bind_socket();
        assert!(
            second.is_ok(),
            "the second bind failed: {}",
            second.unwrap_err()
        );
        drop(first);
    }

    /// An actor on loopback sockets, standing in a session of its own.
    fn actor() -> Actor {
        let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).expect("socket");
        let measure_socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).expect("measure socket");
        let (_, inbox) = channel();
        let node_id = random_id();
        let session = found_session(node_id, 120.0, 0.0);
        let shared = Arc::new(Mutex::new(Shared {
            peers: 0,
            timeline: session.timeline,
            playing: false,
            host_offset: session.host_offset,
        }));
        Actor::new(
            socket,
            measure_socket,
            inbox,
            shared,
            node_id,
            None,
            session,
        )
    }

    #[test]
    fn a_session_founded_here_joins_an_older_one() {
        let ours = found_session(random_id(), 120.0, 0.0);
        // A session founded a minute ago is a minute into its ghost time.
        let theirs = 60_000_000 - host_micros(Instant::now());
        assert!(core::should_join(
            ours.id,
            ours.host_offset,
            random_id(),
            theirs
        ));
    }

    #[test]
    fn the_founder_of_our_session_is_measured_again_only_after_a_rest() {
        let mut actor = actor();
        let founder = random_id();
        actor.session.id = founder;
        actor.peers.insert(
            founder,
            Peer {
                addr: SocketAddrV4::new(Ipv4Addr::LOCALHOST, 9).into(),
                session_id: founder,
                timeline: None,
                start_stop: None,
                measure_v4: None,
                last_seen: Instant::now(),
            },
        );
        let now = Instant::now();
        actor.maintain_target(now);
        let endpoint = actor
            .measure
            .as_ref()
            .expect("the founder is measured")
            .endpoint;
        for _ in 0..MEASURE_SAMPLES {
            let pong = wire::StateMessage {
                kind: wire::StateKind::Pong,
                session_id: Some(founder),
                ghost_time: Some(1_000_000),
                host_time: Some(host_micros(now)),
                prev_ghost_time: None,
            };
            actor.hear_pong(pong, endpoint, now);
        }
        assert!(actor.measure.is_none(), "the decision ends the measurement");
        actor.maintain_target(now + Duration::from_secs(1));
        assert!(actor.measure.is_none(), "no ping before the rest ends");
        actor.maintain_target(now + REMEASURE_AFTER);
        assert!(actor.measure.is_some(), "the founder is measured again");
    }

    #[test]
    fn a_pong_with_absurd_times_is_sampled_without_unwinding() {
        let mut actor = actor();
        let founder = random_id();
        actor.session.id = founder;
        actor.peers.insert(
            founder,
            Peer {
                addr: SocketAddrV4::new(Ipv4Addr::LOCALHOST, 9).into(),
                session_id: founder,
                timeline: None,
                start_stop: None,
                measure_v4: None,
                last_seen: Instant::now(),
            },
        );
        let now = Instant::now();
        actor.maintain_target(now);
        let endpoint = actor
            .measure
            .as_ref()
            .expect("the founder is measured")
            .endpoint;
        for _ in 0..MEASURE_SAMPLES {
            actor.hear_pong(
                wire::StateMessage {
                    kind: wire::StateKind::Pong,
                    session_id: Some(founder),
                    ghost_time: Some(i64::MAX),
                    host_time: Some(i64::MIN),
                    prev_ghost_time: Some(i64::MAX),
                },
                endpoint,
                now,
            );
        }
        assert!(
            actor.measure.is_none(),
            "extreme offset measurement finishes"
        );
        assert_eq!(actor.session.host_offset, i64::MAX);
        // Computing ghost time with an extreme peer offset saturates instead of
        // overflowing `i64`.
        assert_eq!(actor.ghost_now(), i64::MAX);
    }

    #[test]
    fn tracked_peer_and_session_maps_prune_and_stay_bounded() {
        let mut actor = actor();
        let now = Instant::now();
        let from = SocketAddrV4::new(Ipv4Addr::LOCALHOST, 20808).into();
        for i in 0..(MAX_TRACKED_ENTRIES + 32) {
            let mut id = [0u8; 8];
            id[..4].copy_from_slice(&(i as u32).to_le_bytes());
            actor.hear_discovery(
                wire::Discovery {
                    kind: wire::DiscoveryKind::Alive,
                    ttl: 1,
                    state: wire::PeerState {
                        node_id: id,
                        session_id: id,
                        timeline: None,
                        start_stop: None,
                        measure_v4: None,
                    },
                },
                from,
                now,
            );
            actor.measured_elsewhere.insert(id, now);
            actor.silent_until.insert(id, now + SILENT_RETRY_AFTER);
        }
        assert_eq!(actor.peers.len(), MAX_TRACKED_ENTRIES);

        actor.maintain(now + REMEASURE_AFTER + PEER_LIFETIME);
        assert!(actor.peers.is_empty());
        assert!(actor.measured_elsewhere.is_empty());
        assert!(actor.silent_until.is_empty());
    }

    /// Two participants that joined each other's sessions stand without
    /// a founder, each announcing a session its own founder no longer
    /// speaks for. The member re-founds the session where the grid
    /// stands, so the two have a founder to merge on again.
    #[test]
    fn a_member_whose_founder_is_gone_refounds_where_the_grid_stands() {
        let mut actor = actor();
        let founder = random_id();
        actor.session.join(&found_session(founder, 90.0, 3.0));
        actor.founder_seen = Some(Instant::now());
        let timeline = actor.session.timeline;
        actor.refound_without_a_founder(Instant::now() + FOUNDER_GRACE - Duration::from_secs(1));
        assert_eq!(actor.session.id, founder, "the founder's grace holds");
        actor.refound_without_a_founder(Instant::now() + FOUNDER_GRACE);
        assert_eq!(
            actor.session.id, actor.node_id,
            "the member stands as founder"
        );
        assert_eq!(actor.session.timeline, timeline, "the grid does not move");
    }

    #[test]
    fn peer_tempo_out_of_range_is_rejected_and_simultaneous_start_stop_is_adopted() {
        let mut actor = actor();
        let initial_timeline = actor.session.timeline;
        let now = Instant::now();
        let from = SocketAddrV4::new(Ipv4Addr::LOCALHOST, 20808).into();

        // Out-of-range tempos (1 us/beat = 60M BPM, 0, i64::MAX) are rejected.
        for bad_micros in [0, 1, 10_000, 10_000_000, i64::MAX] {
            let bad_timeline = wire::Timeline {
                micros_per_beat: bad_micros,
                beat_origin: initial_timeline.beat_origin + 10_000_000,
                time_origin: 0,
            };
            assert!(!actor.session.adopt_timeline(bad_timeline));
            let mut foreign = found_session(random_id(), 120.0, 0.0);
            foreign.timeline = bad_timeline;
            let mut joined = actor.session;
            joined.join(&foreign);
            assert_eq!(joined.timeline, initial_timeline);
        }

        // A valid timeline update paired with a newer start/stop adopts BOTH.
        let newer_timeline = wire::Timeline {
            micros_per_beat: wire::micros_per_beat(140.0),
            beat_origin: initial_timeline.beat_origin + 1_000_000,
            time_origin: 0,
        };
        let newer_start_stop = wire::StartStop {
            playing: true,
            beat: 4_000_000,
            timestamp: actor.session.start_stop.timestamp + 100,
        };
        actor.hear_discovery(
            wire::Discovery {
                kind: wire::DiscoveryKind::Alive,
                ttl: 1,
                state: wire::PeerState {
                    node_id: random_id(),
                    session_id: actor.session.id,
                    timeline: Some(newer_timeline),
                    start_stop: Some(newer_start_stop),
                    measure_v4: None,
                },
            },
            from,
            now,
        );
        assert_eq!(actor.session.timeline, newer_timeline);
        assert_eq!(actor.session.start_stop, newer_start_stop);
    }

    #[test]
    fn malformed_pongs_do_not_reset_retries_and_measure_endpoint_rejects_redirection() {
        let mut actor = actor();
        let founder = random_id();
        actor.session.id = founder;
        let peer_sock: SocketAddr = SocketAddrV4::new(Ipv4Addr::LOCALHOST, 41234).into();
        let local_ifaces = vec![Ipv4Addr::LOCALHOST, Ipv4Addr::new(192, 168, 1, 5)];

        // Off-host, broadcast, multicast, unspecified, and port-0 endpoints fall back to sender.
        for bad in [
            ([10, 0, 0, 99], 41000),
            ([255, 255, 255, 255], 41000),
            ([224, 76, 78, 75], 41000),
            ([0, 0, 0, 0], 41000),
            ([127, 0, 0, 1], 0),
        ] {
            let peer = Peer {
                addr: peer_sock,
                session_id: founder,
                timeline: None,
                start_stop: None,
                measure_v4: Some(bad),
                last_seen: Instant::now(),
            };
            assert_eq!(peer.measure_endpoint(&local_ifaces), peer_sock);
        }
        // Same-machine LAN advertisement from a loopback sender is accepted.
        let same_host_peer = Peer {
            addr: peer_sock,
            session_id: founder,
            timeline: None,
            start_stop: None,
            measure_v4: Some(([192, 168, 1, 5], 41000)),
            last_seen: Instant::now(),
        };
        assert_eq!(
            same_host_peer.measure_endpoint(&local_ifaces),
            SocketAddrV4::new(Ipv4Addr::new(192, 168, 1, 5), 41000).into()
        );

        // A pong missing/zeroing timestamps must not reset retries or keep looping.
        actor.peers.insert(
            founder,
            Peer {
                addr: peer_sock,
                session_id: founder,
                timeline: None,
                start_stop: None,
                measure_v4: None,
                last_seen: Instant::now(),
            },
        );
        let now = Instant::now();
        actor.maintain_target(now);
        let endpoint = actor.measure.as_ref().expect("measure").endpoint;
        actor.measure.as_mut().unwrap().retries = 3;
        actor.hear_pong(
            wire::StateMessage {
                kind: wire::StateKind::Pong,
                session_id: Some(founder),
                ghost_time: Some(0),
                host_time: Some(0),
                prev_ghost_time: None,
            },
            endpoint,
            now,
        );
        assert_eq!(actor.measure.as_ref().unwrap().retries, 3);
        assert!(actor.measure.as_ref().unwrap().samples.is_empty());
    }
}
