/*
websocket.rs - Permission-gated RFC 6455 WebSocket JSON input for `websocket(url)`
API matches Strudel packages/websocket/websocket.mjs.
Copyright (C) 2026 Strudel contributors

Rust implementation and additions:
Copyright (C) 2026 Rustel contributors

This program is free software: you can redistribute it and/or modify it under
the terms of the GNU Affero General Public License as published by the Free
Software Foundation, either version 3 of the License, or (at your option) any
later version.
*/

//! Permission-gated WebSocket client behind `websocket(url)`.
//!
//! Off by default: evaluating a score never opens a network socket until the
//! host explicitly grants the address (via Studio's Settings -> Permissions or
//! `--allow-websocket <URL>`). A refused address records itself so Studio can
//! offer to allow it, and reads as `{}` until allowed.

use std::collections::HashMap;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{IpAddr, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rustel_core::host_value::WebSocketProvider;
use rustel_core::{OrderedMap, Value};
use sha2::{Digest, Sha256};
use url::{Host, Url};

const MAX_WEBSOCKET_URL_BYTES: usize = 2048;
const MAX_WEBSOCKET_CONNECTIONS: usize = 8;
/// Cap on concurrent live + retiring OS worker threads so rapid LRU churn
/// cannot spawn unbounded background threads while evicted workers wind down.
const MAX_LIVE_WEBSOCKET_WORKERS: usize = MAX_WEBSOCKET_CONNECTIONS * 2;
const MAX_REQUESTED_ADDRESSES: usize = 32;
const MAX_WS_HANDSHAKE_BYTES: usize = 8 * 1024;
const MAX_WS_FRAME_BYTES: usize = 64 * 1024;
const MAX_JSON_DEPTH: usize = 32;
const MAX_JSON_NODES: usize = 4_096;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const READ_POLL_TIMEOUT: Duration = Duration::from_millis(100);
const RECONNECT_INITIAL_DELAY: Duration = Duration::from_millis(250);
const RECONNECT_MAX_DELAY: Duration = Duration::from_secs(5);
const WS_GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";

static NONCE_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Normalize and validate a `ws://` WebSocket address.
///
/// Rejects non-`ws://` schemes, credentials, fragments, control characters,
/// missing hosts, and non-unicast IP literals (`0.0.0.0`, multicast,
/// broadcast). Strips a bare root `/` when there is no query string so
/// `ws://127.0.0.1:8080/` and `ws://127.0.0.1:8080` share one canonical form.
pub fn canonicalize_websocket_address(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("websocket address must not be empty".into());
    }
    if trimmed.len() > MAX_WEBSOCKET_URL_BYTES {
        return Err(format!(
            "websocket address exceeds {MAX_WEBSOCKET_URL_BYTES} bytes"
        ));
    }
    if trimmed.bytes().any(|byte| byte < 0x20 || byte == 0x7f) {
        return Err("websocket address must not contain control characters".into());
    }
    let parsed = Url::parse(trimmed).map_err(|error| format!("invalid websocket URL: {error}"))?;
    match parsed.scheme() {
        "ws" => {}
        "wss" => {
            return Err("websocket() supports ws:// URLs only (wss:// is not supported)".into());
        }
        other => {
            return Err(format!("websocket address must use ws:// (got {other}://)"));
        }
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("websocket address must not contain credentials".into());
    }
    if parsed.fragment().is_some() {
        return Err("websocket address must not contain a fragment".into());
    }
    let Some(host) = parsed.host() else {
        return Err("websocket address must include a host".into());
    };
    match host {
        Host::Ipv4(ip) if ip_is_unsendable(IpAddr::V4(ip)) => {
            return Err(format!("websocket host {ip} is not a unicast address"));
        }
        Host::Ipv6(ip) if ip_is_unsendable(IpAddr::V6(ip)) => {
            return Err(format!("websocket host [{ip}] is not a unicast address"));
        }
        _ => {}
    }
    let mut canonical = parsed.as_str().to_owned();
    if parsed.path() == "/" && parsed.query().is_none() && canonical.ends_with('/') {
        canonical.pop();
    }
    Ok(canonical)
}

fn ip_is_unsendable(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_unspecified() || v4.is_multicast() || v4.is_broadcast(),
        IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped() {
                mapped.is_unspecified() || mapped.is_multicast() || mapped.is_broadcast()
            } else {
                v6.is_unspecified() || v6.is_multicast()
            }
        }
    }
}

/// Refused WebSocket addresses shared across clones of a policy once enabled.
///
/// Starts as `None` so `ScoreWebSocketAccess::denied()` performs zero heap
/// allocations during session boot.
#[derive(Clone, Default)]
struct RefusedWebSockets(Option<Arc<Mutex<Vec<String>>>>);

impl RefusedWebSockets {
    const MAX: usize = 16;

    fn enable(&mut self) {
        self.0
            .get_or_insert_with(|| Arc::new(Mutex::new(Vec::new())));
    }

    fn note(&self, address: String) {
        let Some(ref list) = self.0 else {
            return;
        };
        if let Ok(mut addresses) = list.lock() {
            addresses.retain(|kept| *kept != address);
            addresses.push(address);
            if addresses.len() > Self::MAX {
                addresses.remove(0);
            }
        }
    }

    fn take(&self) -> Vec<String> {
        let Some(ref list) = self.0 else {
            return Vec::new();
        };
        list.lock()
            .map(|mut addresses| std::mem::take(&mut *addresses))
            .unwrap_or_default()
    }
}

impl PartialEq for RefusedWebSockets {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Eq for RefusedWebSockets {}

impl std::fmt::Debug for RefusedWebSockets {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RefusedWebSockets")
    }
}

/// Host-granted `ws://` addresses that score `websocket(url)` calls may open.
///
/// Empty by default: scores cannot open outbound WebSocket connections unless
/// the host grants each address.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScoreWebSocketAccess {
    addresses: Vec<String>,
    refused: RefusedWebSockets,
}

impl ScoreWebSocketAccess {
    /// Deny all WebSocket connections. Performs no heap allocation.
    pub fn denied() -> Self {
        Self::default()
    }

    /// Enable shared refusal tracking across clones of this policy.
    ///
    /// Studio calls this once before cloning the config into the engine worker
    /// so refused addresses surface in Settings -> Permissions.
    pub fn enable_refused_tracking(&mut self) {
        self.refused.enable();
    }

    /// Permit one `ws://` address (or origin/path prefix). Returns its
    /// canonical form.
    pub fn permit_address(&mut self, address: &str) -> Result<String, String> {
        let canonical = canonicalize_websocket_address(address)?;
        if !self.addresses.contains(&canonical) {
            self.addresses.push(canonical.clone());
        }
        Ok(canonical)
    }

    /// Permitted addresses in grant order.
    pub fn addresses(&self) -> &[String] {
        &self.addresses
    }

    /// Whether no WebSocket address is permitted.
    pub fn is_empty(&self) -> bool {
        self.addresses.is_empty()
    }

    /// Whether `address` is permitted by this policy.
    pub fn allows(&self, address: &str) -> bool {
        let Ok(canonical) = canonicalize_websocket_address(address) else {
            return false;
        };
        self.allows_canonical(&canonical)
    }

    pub(crate) fn allows_canonical(&self, canonical: &str) -> bool {
        self.addresses
            .iter()
            .any(|allowed| address_rule_allows(allowed, canonical))
    }

    pub(crate) fn note_refused(&self, canonical: String) {
        self.refused.note(canonical);
    }

    /// Drain addresses refused since the last call, newest last.
    pub fn take_refused_addresses(&self) -> Vec<String> {
        self.refused.take()
    }
}

fn address_rule_allows(allowed: &str, candidate: &str) -> bool {
    if allowed == candidate {
        return true;
    }
    if allowed.contains('?') {
        return false;
    }
    let Some(rest) = candidate.strip_prefix(allowed) else {
        return false;
    };
    if allowed.ends_with('/') {
        true
    } else {
        rest.starts_with('/') || rest.starts_with('?')
    }
}

struct ConnectionSlot {
    latest: RwLock<Value>,
    stop: AtomicBool,
    last_used: AtomicU64,
}

impl ConnectionSlot {
    fn new(seq: u64) -> Self {
        Self {
            latest: RwLock::new(Value::Object(OrderedMap::new())),
            stop: AtomicBool::new(false),
            last_used: AtomicU64::new(seq),
        }
    }

    fn touch(&self, seq: u64) {
        self.last_used.store(seq, Ordering::Relaxed);
    }

    fn read_latest(&self) -> Value {
        self.latest
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    fn write_latest(&self, value: Value) {
        *self
            .latest
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = value;
    }
}

struct WorkerGuard(Arc<AtomicUsize>);

impl Drop for WorkerGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Session-owned WebSocket connection pool behind `websocket(url)`.
pub(crate) struct WebSocketHub {
    access: RwLock<ScoreWebSocketAccess>,
    requested: Mutex<Vec<String>>,
    connections: RwLock<HashMap<String, Arc<ConnectionSlot>>>,
    access_seq: AtomicU64,
    changes: Arc<AtomicU64>,
    live_workers: Arc<AtomicUsize>,
}

impl WebSocketHub {
    pub(crate) fn new(access: ScoreWebSocketAccess) -> Arc<Self> {
        Arc::new(Self {
            access: RwLock::new(access),
            requested: Mutex::new(Vec::new()),
            connections: RwLock::new(HashMap::new()),
            access_seq: AtomicU64::new(1),
            changes: Arc::new(AtomicU64::new(0)),
            live_workers: Arc::new(AtomicUsize::new(0)),
        })
    }

    fn try_acquire_worker(&self) -> Option<WorkerGuard> {
        let mut current = self.live_workers.load(Ordering::Acquire);
        loop {
            if current >= MAX_LIVE_WEBSOCKET_WORKERS {
                return None;
            }
            match self.live_workers.compare_exchange_weak(
                current,
                current + 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return Some(WorkerGuard(Arc::clone(&self.live_workers))),
                Err(observed) => current = observed,
            }
        }
    }

    fn next_access_seq(&self) -> u64 {
        self.access_seq.fetch_add(1, Ordering::Relaxed)
    }

    /// Lock-free monotonic counter incremented whenever a WebSocket message
    /// updates a pattern value or a revoked connection clears its state.
    pub(crate) fn changes(&self) -> u64 {
        self.changes.load(Ordering::Acquire)
    }

    /// Replace the active access policy, disconnecting revoked addresses and
    /// starting any previously requested addresses that are now permitted.
    pub(crate) fn set_access(&self, next: ScoreWebSocketAccess) {
        {
            *self
                .access
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = next.clone();
        }
        let mut removed_any = false;
        {
            let mut connections = self
                .connections
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            connections.retain(|url, slot| {
                if next.allows_canonical(url) {
                    true
                } else {
                    slot.stop.store(true, Ordering::Release);
                    slot.write_latest(Value::Object(OrderedMap::new()));
                    removed_any = true;
                    false
                }
            });
        }
        if removed_any {
            self.changes.fetch_add(1, Ordering::Release);
        }
        let requested: Vec<String> = self
            .requested
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        for url in requested {
            if next.allows_canonical(&url) {
                self.ensure_connected(&url);
            }
        }
    }

    fn record_requested(&self, canonical: &str) {
        let mut requested = self
            .requested
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(index) = requested.iter().position(|kept| kept == canonical) {
            if index + 1 != requested.len() {
                let item = requested.remove(index);
                requested.push(item);
            }
            return;
        }
        requested.push(canonical.to_owned());
        if requested.len() > MAX_REQUESTED_ADDRESSES {
            requested.remove(0);
        }
    }

    fn ensure_connected(&self, canonical: &str) {
        let seq = self.next_access_seq();
        if let Some(existing) = self
            .connections
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(canonical)
        {
            existing.touch(seq);
            return;
        }
        let Some(worker_guard) = self.try_acquire_worker() else {
            return;
        };
        let mut evicted_any = false;
        let slot = {
            let mut connections = self
                .connections
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(existing) = connections.get(canonical) {
                existing.touch(seq);
                return;
            }
            if connections.len() >= MAX_WEBSOCKET_CONNECTIONS
                && let Some(lru_url) = connections
                    .iter()
                    .min_by_key(|(_, s)| s.last_used.load(Ordering::Relaxed))
                    .map(|(url, _)| url.clone())
                && let Some(evicted) = connections.remove(&lru_url)
            {
                evicted.stop.store(true, Ordering::Release);
                evicted.write_latest(Value::Object(OrderedMap::new()));
                evicted_any = true;
            }
            let slot = Arc::new(ConnectionSlot::new(seq));
            connections.insert(canonical.to_owned(), Arc::clone(&slot));
            slot
        };
        if evicted_any {
            self.changes.fetch_add(1, Ordering::Release);
        }
        let url = canonical.to_owned();
        let changes = Arc::clone(&self.changes);
        let worker_slot = Arc::clone(&slot);
        if std::thread::Builder::new()
            .name("rustel-ws".into())
            .spawn(move || {
                let _guard = worker_guard;
                run_connection_worker(url, worker_slot, changes);
            })
            .is_err()
        {
            let mut connections = self
                .connections
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if connections
                .get(canonical)
                .is_some_and(|existing| Arc::ptr_eq(existing, &slot))
            {
                connections.remove(canonical);
            }
        }
    }
}

impl Drop for WebSocketHub {
    fn drop(&mut self) {
        let connections = self
            .connections
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for slot in connections.values() {
            slot.stop.store(true, Ordering::Release);
        }
    }
}

impl WebSocketProvider for WebSocketHub {
    fn request(&self, url: &str) -> Result<String, String> {
        let canonical = canonicalize_websocket_address(url)?;
        self.record_requested(&canonical);
        let allowed = {
            let access = self
                .access
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if access.allows_canonical(&canonical) {
                true
            } else {
                access.note_refused(canonical.clone());
                false
            }
        };
        if allowed {
            self.ensure_connected(&canonical);
        }
        Ok(canonical)
    }

    fn latest(&self, canonical_url: &str) -> Value {
        let slot = self
            .connections
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(canonical_url)
            .cloned();
        match slot {
            Some(slot) => {
                slot.touch(self.next_access_seq());
                slot.read_latest()
            }
            None => Value::Object(OrderedMap::new()),
        }
    }
}

fn run_connection_worker(url: String, slot: Arc<ConnectionSlot>, changes: Arc<AtomicU64>) {
    let mut backoff = RECONNECT_INITIAL_DELAY;
    while !slot.stop.load(Ordering::Acquire) {
        match connect_and_pump(&url, &slot, &changes) {
            Ok(()) => {
                backoff = RECONNECT_INITIAL_DELAY;
            }
            Err(_) => {
                if slot.stop.load(Ordering::Acquire) {
                    break;
                }
            }
        }
        if !sleep_cancellable(backoff, &slot.stop) {
            break;
        }
        backoff = (backoff * 2).min(RECONNECT_MAX_DELAY);
    }
}

fn sleep_cancellable(duration: Duration, stop: &AtomicBool) -> bool {
    let deadline = Instant::now() + duration;
    while !stop.load(Ordering::Acquire) {
        let now = Instant::now();
        if now >= deadline {
            return true;
        }
        let step = (deadline - now).min(Duration::from_millis(50));
        std::thread::sleep(step);
    }
    false
}

fn connect_and_pump(
    canonical_url: &str,
    slot: &ConnectionSlot,
    changes: &AtomicU64,
) -> io::Result<()> {
    let parsed = Url::parse(canonical_url)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
    let host = parsed
        .host_str()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "missing websocket host"))?;
    let port = parsed.port_or_known_default().unwrap_or(80);
    let host_for_dns = host.trim_start_matches('[').trim_end_matches(']');

    let addrs = (host_for_dns, port).to_socket_addrs()?;
    let mut connected = None;
    for addr in addrs {
        if slot.stop.load(Ordering::Acquire) {
            return Ok(());
        }
        if ip_is_unsendable(addr.ip()) {
            continue;
        }
        if let Ok(stream) = TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT) {
            connected = Some(stream);
            break;
        }
    }
    let mut stream = connected
        .ok_or_else(|| io::Error::new(io::ErrorKind::ConnectionRefused, "could not connect"))?;
    stream.set_nodelay(true).ok();
    stream.set_read_timeout(Some(READ_POLL_TIMEOUT))?;
    stream.set_write_timeout(Some(CONNECT_TIMEOUT))?;

    let key = make_websocket_key();
    let expected_accept = websocket_accept_key(&key);
    let request_target = match parsed.query() {
        Some(query) => format!("{}?{query}", parsed.path()),
        None => parsed.path().to_owned(),
    };
    let host_header = match parsed.port() {
        Some(explicit) if explicit != 80 => format!("{host}:{explicit}"),
        _ => host.to_owned(),
    };
    let handshake = format!(
        "GET {request_target} HTTP/1.1\r\n\
         Host: {host_header}\r\n\
         Upgrade: websocket\r\n\
         Connection: Upgrade\r\n\
         Sec-WebSocket-Key: {key}\r\n\
         Sec-WebSocket-Version: 13\r\n\
         \r\n"
    );
    stream.write_all(handshake.as_bytes())?;
    stream.flush()?;

    let mut reader = BufReader::new(stream);
    let handshake_deadline = Instant::now() + CONNECT_TIMEOUT;
    verify_handshake_response(
        &mut reader,
        &expected_accept,
        &slot.stop,
        handshake_deadline,
    )?;

    let mut message_buf = Vec::new();
    let mut active_opcode: Option<u8> = None;

    while !slot.stop.load(Ordering::Acquire) {
        let mut header = [0u8; 2];
        if !read_exact_cancellable(&mut reader, &mut header, &slot.stop)? {
            let _ = write_client_frame(reader.get_mut(), 0x8, &[]);
            return Ok(());
        }
        let fin = (header[0] & 0x80) != 0;
        let rsv = header[0] & 0x70;
        let opcode = header[0] & 0x0f;
        let masked = (header[1] & 0x80) != 0;
        let len7 = header[1] & 0x7f;

        if rsv != 0 || masked {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid websocket frame header",
            ));
        }

        let payload_len: usize = match len7 {
            0..=125 => usize::from(len7),
            126 => {
                let mut ext = [0u8; 2];
                if !read_exact_cancellable(&mut reader, &mut ext, &slot.stop)? {
                    return Ok(());
                }
                usize::from(u16::from_be_bytes(ext))
            }
            127 => {
                let mut ext = [0u8; 8];
                if !read_exact_cancellable(&mut reader, &mut ext, &slot.stop)? {
                    return Ok(());
                }
                let raw = u64::from_be_bytes(ext);
                if (raw & (1u64 << 63)) != 0 || raw > MAX_WS_FRAME_BYTES as u64 {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "websocket frame exceeds maximum size",
                    ));
                }
                raw as usize
            }
            _ => unreachable!(),
        };

        if payload_len > MAX_WS_FRAME_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "websocket frame exceeds maximum size",
            ));
        }

        // Control frames (RFC 6455 section 5.5) cannot be fragmented and max out at 125 bytes.
        if opcode >= 0x8 && (!fin || payload_len > 125) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid websocket control frame",
            ));
        }

        let mut payload = vec![0u8; payload_len];
        if payload_len > 0 && !read_exact_cancellable(&mut reader, &mut payload, &slot.stop)? {
            return Ok(());
        }

        match opcode {
            0x8 => {
                let _ = write_client_frame(reader.get_mut(), 0x8, &[]);
                return Ok(());
            }
            0x9 => {
                write_client_frame(reader.get_mut(), 0xA, &payload)?;
            }
            0xA => {}
            0x1 | 0x2 => {
                if active_opcode.is_some() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "unexpected data frame during fragmented message",
                    ));
                }
                if fin {
                    if opcode == 0x1 {
                        apply_text_message(&payload, slot, changes);
                    }
                } else {
                    active_opcode = Some(opcode);
                    message_buf.clear();
                    if opcode == 0x1 {
                        message_buf.extend_from_slice(&payload);
                    }
                }
            }
            0x0 => {
                let Some(started) = active_opcode else {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "unexpected continuation frame",
                    ));
                };
                if started == 0x1 {
                    if message_buf.len().saturating_add(payload.len()) > MAX_WS_FRAME_BYTES {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "fragmented websocket message exceeds maximum size",
                        ));
                    }
                    message_buf.extend_from_slice(&payload);
                }
                if fin {
                    active_opcode = None;
                    if started == 0x1 {
                        apply_text_message(&message_buf, slot, changes);
                        message_buf.clear();
                    }
                }
            }
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "unsupported websocket opcode",
                ));
            }
        }
    }

    let _ = write_client_frame(reader.get_mut(), 0x8, &[]);
    Ok(())
}

fn apply_text_message(bytes: &[u8], slot: &ConnectionSlot, changes: &AtomicU64) {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return;
    };
    let Ok(parsed) = serde_json::from_str::<serde_json::Value>(text) else {
        return;
    };
    let mut nodes = 0usize;
    let Some(value) = json_to_core_value(&parsed, 0, &mut nodes) else {
        return;
    };
    slot.write_latest(value);
    changes.fetch_add(1, Ordering::Release);
}

fn json_to_core_value(value: &serde_json::Value, depth: usize, nodes: &mut usize) -> Option<Value> {
    if depth > MAX_JSON_DEPTH {
        return None;
    }
    *nodes = nodes.saturating_add(1);
    if *nodes > MAX_JSON_NODES {
        return None;
    }
    Some(match value {
        serde_json::Value::Null => Value::Null,
        serde_json::Value::Bool(flag) => Value::Bool(*flag),
        serde_json::Value::Number(number) => {
            let value = number.as_f64()?;
            if !value.is_finite() {
                return None;
            }
            Value::F64(value)
        }
        serde_json::Value::String(text) => Value::Str(text.as_str().into()),
        serde_json::Value::Array(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                out.push(json_to_core_value(item, depth + 1, nodes)?);
            }
            Value::list(out)
        }
        serde_json::Value::Object(entries) => {
            let mut out = Vec::with_capacity(entries.len());
            for (key, item) in entries {
                out.push((key.clone(), json_to_core_value(item, depth + 1, nodes)?));
            }
            Value::object(out)
        }
    })
}

fn read_exact_cancellable<R: Read>(
    reader: &mut R,
    mut buf: &mut [u8],
    stop: &AtomicBool,
) -> io::Result<bool> {
    while !buf.is_empty() {
        if stop.load(Ordering::Acquire) {
            return Ok(false);
        }
        match reader.read(buf) {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "websocket connection closed",
                ));
            }
            Ok(count) => {
                buf = &mut buf[count..];
            }
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock
                        | io::ErrorKind::TimedOut
                        | io::ErrorKind::Interrupted
                ) =>
            {
                continue;
            }
            Err(error) => return Err(error),
        }
    }
    Ok(true)
}

fn read_line_cancellable<R: BufRead>(
    reader: &mut R,
    raw_line: &mut Vec<u8>,
    line: &mut String,
    remaining_budget: &mut usize,
    stop: &AtomicBool,
    deadline: Instant,
) -> io::Result<bool> {
    raw_line.clear();
    line.clear();
    loop {
        if stop.load(Ordering::Acquire) {
            return Ok(false);
        }
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "websocket handshake timed out",
            ));
        }
        match reader.fill_buf() {
            Ok([]) => {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "eof during websocket handshake",
                ));
            }
            Ok(available) => {
                let (take, found_newline) = match available.iter().position(|&b| b == b'\n') {
                    Some(index) => (index + 1, true),
                    None => (available.len(), false),
                };
                if take > *remaining_budget {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "websocket handshake header exceeds limit",
                    ));
                }
                raw_line.extend_from_slice(&available[..take]);
                *remaining_budget -= take;
                reader.consume(take);
                if found_newline {
                    let decoded = std::str::from_utf8(raw_line).map_err(|_| {
                        io::Error::new(io::ErrorKind::InvalidData, "non-UTF-8 handshake header")
                    })?;
                    line.push_str(decoded);
                    return Ok(true);
                }
            }
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock
                        | io::ErrorKind::TimedOut
                        | io::ErrorKind::Interrupted
                ) =>
            {
                continue;
            }
            Err(error) => return Err(error),
        }
    }
}

fn verify_handshake_response<R: BufRead>(
    reader: &mut R,
    expected_accept: &str,
    stop: &AtomicBool,
    deadline: Instant,
) -> io::Result<()> {
    let mut budget = MAX_WS_HANDSHAKE_BYTES;
    let mut raw_line = Vec::new();
    let mut line = String::new();
    if !read_line_cancellable(
        reader,
        &mut raw_line,
        &mut line,
        &mut budget,
        stop,
        deadline,
    )? {
        return Err(io::Error::new(io::ErrorKind::Interrupted, "stopped"));
    }
    let status_line = line.trim_end_matches(['\r', '\n']);
    let mut status_parts = status_line.split_whitespace();
    let version = status_parts.next().unwrap_or("");
    let code = status_parts.next().unwrap_or("");
    if version != "HTTP/1.1" || code != "101" {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "websocket upgrade rejected",
        ));
    }

    let mut upgrade_ok = false;
    let mut connection_ok = false;
    let mut accept_ok = false;

    loop {
        if !read_line_cancellable(
            reader,
            &mut raw_line,
            &mut line,
            &mut budget,
            stop,
            deadline,
        )? {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "stopped"));
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            break;
        }
        let Some((name, value)) = trimmed.split_once(':') else {
            continue;
        };
        let value = value.trim();
        if name.eq_ignore_ascii_case("upgrade") && value.eq_ignore_ascii_case("websocket") {
            upgrade_ok = true;
        } else if name.eq_ignore_ascii_case("connection")
            && value
                .split(',')
                .any(|token| token.trim().eq_ignore_ascii_case("upgrade"))
        {
            connection_ok = true;
        } else if name.eq_ignore_ascii_case("sec-websocket-accept") && value == expected_accept {
            accept_ok = true;
        }
    }

    if upgrade_ok && connection_ok && accept_ok {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "incomplete websocket upgrade headers",
        ))
    }
}

fn write_client_frame<W: Write>(writer: &mut W, opcode: u8, payload: &[u8]) -> io::Result<()> {
    let mask = make_mask_key();
    let mut frame = Vec::with_capacity(payload.len() + 14);
    frame.push(0x80 | (opcode & 0x0f));
    match payload.len() {
        len @ 0..=125 => frame.push(0x80 | (len as u8)),
        len @ 126..=65535 => {
            frame.push(0x80 | 126);
            frame.extend_from_slice(&(len as u16).to_be_bytes());
        }
        len => {
            frame.push(0x80 | 127);
            frame.extend_from_slice(&(len as u64).to_be_bytes());
        }
    }
    frame.extend_from_slice(&mask);
    for (index, &byte) in payload.iter().enumerate() {
        frame.push(byte ^ mask[index & 3]);
    }
    writer.write_all(&frame)?;
    writer.flush()
}

fn make_entropy_block() -> [u8; 32] {
    let mut hasher = Sha256::new();
    let seq = NONCE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    hasher.update(seq.to_le_bytes());
    hasher.update(now.to_le_bytes());
    hasher.update(std::process::id().to_le_bytes());
    let stack_addr = &seq as *const u64 as usize;
    hasher.update(stack_addr.to_le_bytes());
    hasher.finalize().into()
}

fn make_websocket_key() -> String {
    let block = make_entropy_block();
    base64_encode(&block[..16])
}

fn make_mask_key() -> [u8; 4] {
    let block = make_entropy_block();
    [block[0], block[1], block[2], block[3]]
}

fn websocket_accept_key(client_key: &str) -> String {
    let mut input = Vec::with_capacity(client_key.len() + WS_GUID.len());
    input.extend_from_slice(client_key.as_bytes());
    input.extend_from_slice(WS_GUID.as_bytes());
    base64_encode(&sha1_digest(&input))
}

/// Minimal RFC 3174 SHA-1 used exclusively for the RFC 6455 Sec-WebSocket-Accept
/// handshake token.
fn sha1_digest(data: &[u8]) -> [u8; 20] {
    let mut h0: u32 = 0x6745_2301;
    let mut h1: u32 = 0xEFCD_AB89;
    let mut h2: u32 = 0x98BA_DCFE;
    let mut h3: u32 = 0x1032_5476;
    let mut h4: u32 = 0xC3D2_E1F0;

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity((data.len() + 9).div_ceil(64) * 64);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    let mut w = [0u32; 80];
    for chunk in padded.as_chunks::<64>().0 {
        for (i, word) in chunk.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes(*word);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) = (h0, h1, h2, h3, h4);
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A82_7999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC),
                _ => (b ^ c ^ d, 0xCA62_C1D6),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h0 = h0.wrapping_add(a);
        h1 = h1.wrapping_add(b);
        h2 = h2.wrapping_add(c);
        h3 = h3.wrapping_add(d);
        h4 = h4.wrapping_add(e);
    }

    let mut out = [0u8; 20];
    for (index, word) in [h0, h1, h2, h3, h4].into_iter().enumerate() {
        out[index * 4..(index + 1) * 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

fn base64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0];
        let b1 = *chunk.get(1).unwrap_or(&0);
        let b2 = *chunk.get(2).unwrap_or(&0);
        out.push(TABLE[(b0 >> 2) as usize] as char);
        out.push(TABLE[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[(((b1 & 0x0f) << 2) | (b2 >> 6)) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(b2 & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

/// Loopback RFC 6455 test server for hermetic runtime and Studio E2E tests.
#[cfg(any(test, feature = "test-support"))]
pub struct WebSocketTestServer {
    port: u16,
    stop: Arc<AtomicBool>,
    connections_seen: Arc<std::sync::atomic::AtomicUsize>,
    clients: Arc<Mutex<Vec<TcpStream>>>,
    accept_thread: Option<std::thread::JoinHandle<()>>,
}

#[cfg(any(test, feature = "test-support"))]
impl WebSocketTestServer {
    pub fn start() -> io::Result<Self> {
        let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
        let port = listener.local_addr()?.port();
        listener.set_nonblocking(true)?;
        let stop = Arc::new(AtomicBool::new(false));
        let connections_seen = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let clients: Arc<Mutex<Vec<TcpStream>>> = Arc::new(Mutex::new(Vec::new()));

        let thread_stop = Arc::clone(&stop);
        let thread_seen = Arc::clone(&connections_seen);
        let thread_clients = Arc::clone(&clients);

        let accept_thread = std::thread::Builder::new()
            .name("rustel-ws-test".into())
            .spawn(move || {
                while !thread_stop.load(Ordering::Acquire) {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            let _ = stream.set_nonblocking(false);
                            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                            let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
                            if let Ok(upgraded) = server_handshake(stream)
                                && let Ok(mut list) = thread_clients.lock()
                            {
                                list.push(upgraded);
                                // A waiter can send as soon as it sees the connection.
                                thread_seen.fetch_add(1, Ordering::Release);
                            }
                        }
                        Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(10));
                        }
                        Err(_) => break,
                    }
                }
            })?;

        Ok(Self {
            port,
            stop,
            connections_seen,
            clients,
            accept_thread: Some(accept_thread),
        })
    }

    pub fn url(&self) -> String {
        format!("ws://127.0.0.1:{}", self.port)
    }

    pub fn connection_count(&self) -> usize {
        self.connections_seen.load(Ordering::Acquire)
    }

    pub fn wait_for_client(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if self.connection_count() > 0 {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        self.connection_count() > 0
    }

    /// Broadcast one unmasked RFC 6455 text frame to all connected clients.
    pub fn send_text(&self, text: &str) {
        let payload = text.as_bytes();
        let mut frame = Vec::with_capacity(payload.len() + 10);
        frame.push(0x81);
        match payload.len() {
            len @ 0..=125 => frame.push(len as u8),
            len @ 126..=65535 => {
                frame.push(126);
                frame.extend_from_slice(&(len as u16).to_be_bytes());
            }
            len => {
                frame.push(127);
                frame.extend_from_slice(&(len as u64).to_be_bytes());
            }
        }
        frame.extend_from_slice(payload);
        if let Ok(mut clients) = self.clients.lock() {
            clients.retain_mut(|stream| {
                stream
                    .write_all(&frame)
                    .and_then(|()| stream.flush())
                    .is_ok()
            });
        }
    }

    /// Count clients still able to accept a ping (pruning closed sockets).
    pub fn live_client_count(&self) -> usize {
        let ping = [0x89u8, 0x00];
        let Ok(mut clients) = self.clients.lock() else {
            return 0;
        };
        clients.retain_mut(|stream| {
            if stream
                .write_all(&ping)
                .and_then(|()| stream.flush())
                .is_err()
            {
                return false;
            }
            let _ = stream.set_read_timeout(Some(Duration::from_millis(250)));
            let mut header = [0u8; 6];
            match stream.read_exact(&mut header) {
                Ok(()) => (header[0] & 0x0f) == 0x0A,
                Err(_) => false,
            }
        });
        clients.len()
    }
}

#[cfg(any(test, feature = "test-support"))]
impl Drop for WebSocketTestServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Ok(mut clients) = self.clients.lock() {
            for stream in clients.drain(..) {
                let _ = stream.shutdown(std::net::Shutdown::Both);
            }
        }
        if let Some(handle) = self.accept_thread.take() {
            let _ = handle.join();
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
fn server_handshake(stream: TcpStream) -> io::Result<TcpStream> {
    let mut reader = BufReader::new(stream);
    let mut key = None;
    let mut line = String::new();
    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "eof in client handshake",
            ));
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            break;
        }
        if let Some((name, value)) = trimmed.split_once(':')
            && name.eq_ignore_ascii_case("sec-websocket-key")
        {
            key = Some(value.trim().to_owned());
        }
    }
    let key =
        key.ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing Sec-WebSocket-Key"))?;
    let accept = websocket_accept_key(&key);
    let mut stream = reader.into_inner();
    let response = format!(
        "HTTP/1.1 101 Switching Protocols\r\n\
         Upgrade: websocket\r\n\
         Connection: Upgrade\r\n\
         Sec-WebSocket-Accept: {accept}\r\n\
         \r\n"
    );
    stream.write_all(response.as_bytes())?;
    stream.flush()?;
    Ok(stream)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc6455_accept_vector() {
        assert_eq!(
            websocket_accept_key("dGhlIHNhbXBsZSBub25jZQ=="),
            "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
        );
    }

    #[test]
    fn canonicalize_and_match_addresses() {
        assert_eq!(
            canonicalize_websocket_address("WS://127.0.0.1:8080/").unwrap(),
            "ws://127.0.0.1:8080"
        );
        assert_eq!(
            canonicalize_websocket_address("ws://localhost:80/").unwrap(),
            "ws://localhost"
        );
        assert!(canonicalize_websocket_address("wss://example.com").is_err());
        assert!(canonicalize_websocket_address("http://127.0.0.1:8080").is_err());
        assert!(canonicalize_websocket_address("ws://user:pass@127.0.0.1:8080").is_err());
        assert!(canonicalize_websocket_address("ws://0.0.0.0:8080").is_err());

        let mut access = ScoreWebSocketAccess::denied();
        access.permit_address("ws://127.0.0.1:8080").unwrap();
        assert!(access.allows("ws://127.0.0.1:8080"));
        assert!(access.allows("ws://127.0.0.1:8080/sensor?a=1"));
        assert!(!access.allows("ws://127.0.0.1:8081"));
        assert!(!access.allows("ws://127.0.0.1:80801"));
    }

    #[test]
    fn handshake_handles_split_utf8_headers_and_enforces_deadline() {
        struct OneByteReader<'a>(&'a [u8]);
        impl Read for OneByteReader<'_> {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                if self.0.is_empty() || buf.is_empty() {
                    return Ok(0);
                }
                buf[0] = self.0[0];
                self.0 = &self.0[1..];
                Ok(1)
            }
        }

        let key = make_websocket_key();
        let accept = websocket_accept_key(&key);
        let response = format!(
            "HTTP/1.1 101 Switching Protocols\r\n\
             Upgrade: websocket\r\n\
             Connection: Upgrade\r\n\
             X-Note: café\r\n\
             Sec-WebSocket-Accept: {accept}\r\n\r\n"
        );
        let stop = AtomicBool::new(false);
        let mut reader = BufReader::with_capacity(1, OneByteReader(response.as_bytes()));
        verify_handshake_response(
            &mut reader,
            &accept,
            &stop,
            Instant::now() + Duration::from_secs(2),
        )
        .expect("split multi-byte UTF-8 header must succeed");

        struct AlwaysWouldBlock;
        impl Read for AlwaysWouldBlock {
            fn read(&mut self, _buf: &mut [u8]) -> io::Result<usize> {
                Err(io::Error::new(io::ErrorKind::WouldBlock, "stalled"))
            }
        }
        let mut stalled = BufReader::new(AlwaysWouldBlock);
        let err = verify_handshake_response(&mut stalled, &accept, &stop, Instant::now())
            .expect_err("expired handshake deadline must fail");
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
    }

    #[test]
    fn hub_evicts_lru_slot_beyond_connection_cap() {
        let mut access = ScoreWebSocketAccess::denied();
        access.permit_address("ws://127.0.0.1:9").unwrap();
        let hub = WebSocketHub::new(access);
        for i in 0..MAX_WEBSOCKET_CONNECTIONS {
            hub.request(&format!("ws://127.0.0.1:9/s{i}")).unwrap();
        }
        // Touch s0 so s1 becomes the least-recently-used slot.
        let _ = hub.latest("ws://127.0.0.1:9/s0");
        hub.request("ws://127.0.0.1:9/newest").unwrap();

        let connections = hub.connections.read().unwrap();
        assert_eq!(connections.len(), MAX_WEBSOCKET_CONNECTIONS);
        assert!(connections.contains_key("ws://127.0.0.1:9/s0"));
        assert!(!connections.contains_key("ws://127.0.0.1:9/s1"));
        assert!(connections.contains_key("ws://127.0.0.1:9/newest"));
    }

    #[test]
    fn hub_caps_live_and_retiring_workers_under_lru_churn() {
        let mut access = ScoreWebSocketAccess::denied();
        access.permit_address("ws://127.0.0.1:9").unwrap();
        let hub = WebSocketHub::new(access);
        for i in 0..64 {
            hub.request(&format!("ws://127.0.0.1:9/churn/{i}")).unwrap();
            assert!(
                hub.live_workers.load(Ordering::Acquire) <= MAX_LIVE_WEBSOCKET_WORKERS,
                "live worker count exceeded cap on churn step {i}"
            );
        }
    }
}
