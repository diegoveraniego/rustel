//! The network side of a relay session: a thread for the document socket and
//! one for the evaluation socket, each passing its messages to and from
//! the interface over bounded channels. They know the framing, not the
//! document.

use std::io::ErrorKind;
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TryRecvError, TrySendError, sync_channel};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tungstenite::client::IntoClientRequest;
use tungstenite::stream::MaybeTlsStream;
use tungstenite::{Message as Frame, WebSocket};

/// Room for typing bursts and a slow frame, without unbounded growth.
const CAPACITY: usize = 256;
/// How long one read waits, so the outbox stays responsive.
const POLL: Duration = Duration::from_millis(10);
/// A server that does not answer within this long is retried later.
const CONNECT_WAIT: Duration = Duration::from_secs(5);
/// A send that cannot finish within this long means the socket is dead.
const WRITE_WAIT: Duration = Duration::from_secs(1);
/// The Yjs client's backoff: 100 ms doubling, at most 2.5 s.
const FIRST_RETRY: Duration = Duration::from_millis(100);
const LAST_RETRY: Duration = Duration::from_millis(2500);
/// A socket that has said nothing for this long is gone. A relay server
/// pings every 30 s.
const SILENT_LIMIT: Duration = Duration::from_secs(45);
/// The largest message a server may send, in bytes. A whole document of a
/// score fits many times over, and a server that sends more is cut off
/// before the bytes reach the decoder.
const MAX_MESSAGE: usize = 1024 * 1024;

type Socket = WebSocket<MaybeTlsStream<TcpStream>>;

/// From the network.
pub enum Down {
    /// The document socket is open: the room owes its opening frames.
    DocOpened,
    Doc(Vec<u8>),
    Refused(String),
    Notice {
        mode: String,
        text: String,
    },
    /// The document socket dropped or could not open; it is retried.
    DocClosed(String),
    /// A message on a subscribed topic.
    Published {
        topic: String,
        message: Value,
        from_me: bool,
    },
}

pub struct Link {
    doc: SyncSender<Outgoing>,
    pubsub: Option<SyncSender<Outgoing>>,
    down: Receiver<Down>,
    stop: Arc<AtomicBool>,
}

enum Outgoing {
    Frame(Frame),
    /// Send this frame, close, and end the thread.
    Leave(Option<Vec<u8>>),
}

impl Link {
    /// Start the threads. `topics` are subscribed on every evaluation
    /// connection.
    pub fn start(
        doc_url: String,
        pubsub_url: Option<String>,
        topics: Vec<String>,
    ) -> std::io::Result<Self> {
        let (inbox, down) = sync_channel(CAPACITY);
        let stop = Arc::new(AtomicBool::new(false));
        let doc = spawn(doc_url, Kind::Doc, inbox.clone(), stop.clone())?;
        let pubsub = match pubsub_url {
            Some(url) => Some(spawn(url, Kind::PubSub(topics), inbox, stop.clone())?),
            None => None,
        };
        Ok(Self {
            doc,
            pubsub,
            down,
            stop,
        })
    }

    /// A full document queue hands the frame back to retry.
    pub fn start_local(url: String) -> std::io::Result<Self> {
        let (inbox, down) = sync_channel(CAPACITY);
        let stop = Arc::new(AtomicBool::new(false));
        let doc = spawn(url, Kind::Local, inbox, stop.clone())?;
        Ok(Self {
            pubsub: Some(doc.clone()),
            doc,
            down,
            stop,
        })
    }

    pub fn send_doc(&self, frame: Vec<u8>) -> Result<(), Vec<u8>> {
        match self
            .doc
            .try_send(Outgoing::Frame(Frame::Binary(frame.into())))
        {
            Err(TrySendError::Full(Outgoing::Frame(Frame::Binary(bytes)))) => Err(bytes.into()),
            _ => Ok(()),
        }
    }

    /// A live play request expires if the evaluation channel cannot accept it.
    pub fn publish(&self, topic: &str, message: Value) -> bool {
        if let Some(pubsub) = &self.pubsub {
            let publish =
                json!({ "type": "publish", "payload": { "topic": topic, "msg": message } });
            return pubsub
                .try_send(Outgoing::Frame(Frame::Text(publish.to_string().into())))
                .is_ok();
        }
        false
    }

    pub fn try_recv(&self) -> Option<Down> {
        self.down.try_recv().ok()
    }

    /// Say goodbye and let the threads end. They are not waited for: a
    /// connect in progress can take as long as its timeout.
    pub fn close(&mut self, farewell: Option<Vec<u8>>) {
        if self.stop.swap(true, Ordering::AcqRel) {
            return;
        }
        let _ = self.doc.try_send(Outgoing::Leave(farewell));
        if let Some(pubsub) = &self.pubsub {
            let _ = pubsub.try_send(Outgoing::Leave(None));
        }
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        self.close(None);
    }
}

#[derive(Clone)]
enum Kind {
    Doc,
    Local,
    /// The evaluation channel, with the topics it subscribes to.
    PubSub(Vec<String>),
}

fn spawn(
    url: String,
    kind: Kind,
    inbox: SyncSender<Down>,
    stop: Arc<AtomicBool>,
) -> std::io::Result<SyncSender<Outgoing>> {
    let (outbox_sender, outbox) = sync_channel(CAPACITY);
    let name = match kind {
        Kind::Doc | Kind::Local => "studio-room-doc",
        Kind::PubSub(_) => "studio-room-eval",
    };
    thread::Builder::new()
        .name(name.into())
        .spawn(move || run(&url, &kind, &outbox, &inbox, &stop))?;
    Ok(outbox_sender)
}

/// One socket's life: connect with backoff, carry frames both ways, and
/// report when it drops.
fn run(
    url: &str,
    kind: &Kind,
    outbox: &Receiver<Outgoing>,
    inbox: &SyncSender<Down>,
    stop: &AtomicBool,
) {
    let mut socket: Option<Socket> = None;
    let mut failures = 0u32;
    let mut retry_at = Instant::now();
    let mut heard = Instant::now();
    // A drop is said once, until the next connection.
    let mut said_down = false;
    loop {
        if socket.is_none() {
            // Nothing can go out: frames meant for this connection are
            // dropped, and the next one starts from a resync.
            loop {
                match outbox.try_recv() {
                    Ok(Outgoing::Frame(_)) => {}
                    Ok(Outgoing::Leave(_)) | Err(TryRecvError::Disconnected) => return,
                    Err(TryRecvError::Empty) => break,
                }
            }
            if stop.load(Ordering::Acquire) {
                return;
            }
            if Instant::now() < retry_at {
                thread::sleep(POLL);
                continue;
            }
            match open(url, kind) {
                Ok(opened) => {
                    failures = 0;
                    heard = Instant::now();
                    said_down = false;
                    if matches!(kind, Kind::Doc | Kind::Local)
                        && inbox.send(Down::DocOpened).is_err()
                    {
                        return;
                    }
                    socket = Some(opened);
                }
                Err(reason) => {
                    failures = failures.saturating_add(1);
                    retry_at = Instant::now() + backoff(failures);
                    if !said_down && matches!(kind, Kind::Doc | Kind::Local) {
                        said_down = true;
                        if inbox.send(Down::DocClosed(reason)).is_err() {
                            return;
                        }
                    }
                }
            }
            continue;
        }
        let Some(open_socket) = socket.as_mut() else {
            continue;
        };

        let mut dropped: Option<String> = None;
        loop {
            match outbox.try_recv() {
                Ok(Outgoing::Frame(frame)) => {
                    if let Err(error) = open_socket.send(frame) {
                        dropped = Some(error.to_string());
                        break;
                    }
                }
                Ok(Outgoing::Leave(farewell)) => {
                    if let Some(frame) = farewell {
                        let _ = open_socket.send(Frame::Binary(frame.into()));
                    }
                    let _ = open_socket.close(None);
                    let _ = open_socket.flush();
                    return;
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    let _ = open_socket.close(None);
                    let _ = open_socket.flush();
                    return;
                }
            }
        }

        if dropped.is_none() {
            let result = open_socket.read();
            // A pong the library queued goes out now.
            let _ = open_socket.flush();
            match result {
                Ok(Frame::Binary(bytes)) => {
                    heard = Instant::now();
                    // A full inbox waits here: the interface drains it every
                    // frame, and a document frame must never be dropped.
                    if matches!(kind, Kind::Doc | Kind::Local)
                        && inbox.send(Down::Doc(bytes.to_vec())).is_err()
                    {
                        return;
                    }
                }
                Ok(Frame::Text(text)) => {
                    heard = Instant::now();
                    if matches!(kind, Kind::PubSub(_) | Kind::Local)
                        && let Some(down) = published(&text)
                        && inbox.send(down).is_err()
                    {
                        return;
                    }
                }
                Ok(Frame::Close(_)) => dropped = Some("closed by the server".into()),
                Ok(_) => heard = Instant::now(),
                Err(tungstenite::Error::Io(error))
                    if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) =>
                {
                    if heard.elapsed() > SILENT_LIMIT {
                        dropped = Some("no answer for 45 s".into());
                    }
                }
                Err(error) => dropped = Some(error.to_string()),
            }
        }

        if let Some(reason) = dropped {
            socket = None;
            failures = failures.saturating_add(1);
            retry_at = Instant::now() + backoff(failures);
            if matches!(kind, Kind::Doc | Kind::Local) {
                said_down = true;
                if inbox.send(Down::DocClosed(reason)).is_err() {
                    return;
                }
            }
        }
    }
}

/// Connect with a time limit on every step: the TCP connect, the TLS and
/// WebSocket handshake, and each send after it.
fn open(url: &str, kind: &Kind) -> Result<Socket, String> {
    let request = url
        .into_client_request()
        .map_err(|error| error.to_string())?;
    let uri = request.uri();
    let host = uri.host().ok_or("the address has no host")?.to_owned();
    let port = uri
        .port_u16()
        .unwrap_or(if uri.scheme_str() == Some("wss") {
            443
        } else {
            80
        });
    let addresses = (host.trim_matches(['[', ']']), port)
        .to_socket_addrs()
        .map_err(|error| format!("{host}: {error}"))?;
    let mut last = format!("{host}: no address");
    let mut stream = None;
    for address in addresses {
        match TcpStream::connect_timeout(&address, CONNECT_WAIT) {
            Ok(connected) => {
                stream = Some(connected);
                break;
            }
            Err(error) => last = format!("{host}: {error}"),
        }
    }
    let stream = stream.ok_or(last)?;
    let timeouts = |stream: &TcpStream, read: Duration| {
        stream
            .set_read_timeout(Some(read))
            .and_then(|()| stream.set_write_timeout(Some(WRITE_WAIT)))
            .map_err(|error| error.to_string())
    };
    timeouts(&stream, CONNECT_WAIT)?;
    let limits = tungstenite::protocol::WebSocketConfig::default()
        .max_message_size(Some(MAX_MESSAGE))
        .max_frame_size(Some(MAX_MESSAGE));
    let (mut socket, _) = tungstenite::client_tls_with_config(request, stream, Some(limits), None)
        .map_err(|error| error.to_string())?;
    if let Kind::PubSub(topics) = kind {
        let state = json!({ "type": "state", "payload": { "topics": topics } });
        socket
            .send(Frame::Text(state.to_string().into()))
            .map_err(|error| error.to_string())?;
    }
    let tcp = match socket.get_mut() {
        MaybeTlsStream::Plain(tcp) => tcp,
        MaybeTlsStream::Rustls(tls) => &mut tls.sock,
        _ => return Ok(socket),
    };
    timeouts(tcp, POLL)?;
    Ok(socket)
}

fn backoff(failures: u32) -> Duration {
    FIRST_RETRY
        .saturating_mul(1 << failures.min(5))
        .min(LAST_RETRY)
}

/// `{"type":"publish","payload":{"topic","message","publisher","fromMe"}}`.
fn published(text: &str) -> Option<Down> {
    let value: Value = serde_json::from_str(text).ok()?;
    if value.get("type")?.as_str()? == "lan-refused" {
        return Some(Down::Refused(value.get("reason")?.as_str()?.into()));
    }
    if value.get("type")?.as_str()? == "lan-notice" {
        return Some(Down::Notice {
            mode: value.get("mode")?.as_str()?.into(),
            text: value.get("text")?.as_str()?.into(),
        });
    }
    if value.get("type")?.as_str()? != "publish" {
        return None;
    }
    let payload = value.get("payload")?;
    Some(Down::Published {
        topic: payload.get("topic")?.as_str()?.to_owned(),
        message: payload.get("message")?.clone(),
        from_me: payload
            .get("fromMe")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stalled_peer_receives_every_edit_and_the_current_caret() {
        use super::super::client::CollabSession;
        use super::super::room::{PaneWish, Room};
        use super::super::target::parse_target;

        let (doc, sent) = sync_channel(1);
        let (inbox, down) = sync_channel(1);
        let link = Link {
            doc,
            pubsub: None,
            down,
            stop: Arc::new(AtomicBool::new(false)),
        };
        let target = parse_target("https://relay.invalid", "session").unwrap();
        let mut host = CollabSession::with_link(target, None, "host".into(), link);
        let mut peer = Room::new(
            "guest".into(),
            PaneWish {
                target: None,
                subset: None,
                doc_id: None,
            },
        );
        let empty = peer.receive(&peer.opening()[0]).replies.pop().unwrap();
        peer.receive(&empty);
        inbox.send(Down::Doc(empty)).unwrap();
        host.poll();

        let mut score = String::from("bd");
        host.push_text(&score);
        host.push_caret(0, 1);
        for _ in 0..1_300 {
            score.push('x');
            host.push_text(&score);
        }
        while let Ok(Outgoing::Frame(Frame::Binary(frame))) = sent.try_recv() {
            peer.receive(&frame);
            host.poll();
        }
        assert_eq!(peer.text(), score);
        assert_eq!(peer.peers()[0].caret, Some((0, 1)));
    }

    #[test]
    fn a_publish_reads_its_topic_message_and_sender() {
        let text = r#"{"type":"publish","payload":{"topic":"session:jam:target:strudel:eval","message":{"docId":"1","body":"s(\"bd\")","user":"ana","mode":"web","from":0,"to":7},"publisher":"x","fromMe":false}}"#;
        let Some(Down::Published {
            topic,
            message,
            from_me,
        }) = published(text)
        else {
            panic!("a publish");
        };
        assert_eq!(topic, "session:jam:target:strudel:eval");
        assert_eq!(message["user"], "ana");
        assert!(!from_me);
        assert!(published(r#"{"type":"id","payload":{"id":"x"}}"#).is_none());
    }
}
