//! Session links and names, and where they lead on a relay server.
//!
//! The paths, the target name and the evaluation topic follow the Flok web
//! client, so a person on its page and a person in Studio share one session.

use std::fmt;

use rustel_transpiler::Language;
use url::Url;

/// The relay target each scene language plays, one row each, by the names
/// the web client gives its targets. The first row is the target of a pane
/// that nothing asks for. A language with no row shares no session yet.
const TARGETS: &[(Language, &str)] = &[(Language::Strudel, "strudel")];

/// The relay target that plays `language`, if a relay carries it.
pub fn target_of(language: Language) -> Option<&'static str> {
    TARGETS
        .iter()
        .find(|(row, _)| *row == language)
        .map(|(_, target)| *target)
}

/// The language that plays the relay target `target`, if Studio plays it.
pub fn language_of(target: &str) -> Option<Language> {
    TARGETS
        .iter()
        .find(|(_, row)| row.eq_ignore_ascii_case(target))
        .map(|(language, _)| *language)
}

/// The target of a pane that nothing asks for.
pub fn default_target() -> &'static str {
    TARGETS[0].1
}

/// Every relay target Studio plays.
pub fn targets() -> impl Iterator<Item = &'static str> {
    TARGETS.iter().map(|(_, target)| *target)
}

/// What a session refuses a language with: the languages it plays.
pub fn plays_only() -> String {
    let labels: Vec<&str> = TARGETS
        .iter()
        .map(|(language, _)| language.label())
        .collect();
    format!("shared sessions play {} for now", labels.join(" and "))
}

/// The path segment of a session's shared document on the server.
const DOC_PATH: &str = "doc";

/// The path segment of a session's page in the browser.
const PAGE_PATH: &str = "s";

/// The path of the server's evaluation channel.
const PUBSUB_PATH: &str = "pubsub";

/// The channel topic that carries the evaluations of `target` panes in
/// `room`.
pub fn eval_topic(room: &str, target: &str) -> String {
    format!("session:{room}:target:{target}:eval")
}

/// Where one session lives on a relay server.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RelayTarget {
    /// Full WebSocket URL including the `y-websocket` room path
    /// (e.g. `wss://flok.cc/doc/my-jam`).
    pub ws_url: String,
    /// The server's evaluation channel (`wss://flok.cc/pubsub`); `None` for
    /// a bare `y-websocket` server, which has no such channel.
    pub pubsub_url: Option<String>,
    /// The link to copy, with the pane selector separate from the socket address.
    pub share_url: String,
    /// Room / session identifier (e.g. `my-jam`).
    pub room: String,
    /// Optional explicit pane document ID (e.g. `"1"` or `"2"`).
    /// When `None`, the client selects a pane of a target it plays or
    /// creates one once synced.
    pub doc_id: Option<String>,
}

impl RelayTarget {
    pub fn share_pane(&mut self, id: &str) {
        if let Some((base, _)) = self.share_url.split_once('#') {
            self.share_url.truncate(base.len());
        }
        self.share_url.push_str("#doc=");
        self.share_url
            .extend(url::form_urlencoded::byte_serialize(id.as_bytes()));
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ParseTargetError {
    Empty,
    InvalidRoom(String),
    InvalidUrl(String),
    UnsupportedScheme(String),
    MissingRoom,
}

impl fmt::Display for ParseTargetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => write!(f, "enter a session name or link"),
            Self::InvalidRoom(room) => write!(
                f,
                "invalid session name '{room}' (use letters, digits, '-', '_' or '.')"
            ),
            Self::InvalidUrl(err) => write!(f, "invalid session link: {err}"),
            Self::UnsupportedScheme(scheme) => {
                write!(
                    f,
                    "unsupported URL scheme '{scheme}' (use https, http, wss, or ws)"
                )
            }
            Self::MissingRoom => {
                write!(f, "the link is missing a session name (expected /s/<name>)")
            }
        }
    }
}

impl std::error::Error for ParseTargetError {}

/// Parse a session name, browser session URL (`https://flok.cc/s/<room>`),
/// or direct `y-websocket` endpoint (`wss://host/doc/<room>` or `ws://...`).
/// A bare session name is a session on `server`, such as `https://flok.cc`.
pub fn parse_target(server: &str, raw: &str) -> Result<RelayTarget, ParseTargetError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ParseTargetError::Empty);
    }

    if trimmed.contains("://") {
        return parse_url_target(trimmed);
    }

    // Support shorthand `flok.cc/s/my-jam` without explicit scheme.
    if trimmed.contains('/') {
        let authority = trimmed.split('/').next().unwrap_or(trimmed);
        let is_loopback = matches!(authority, "localhost" | "127.0.0.1" | "[::1]")
            || authority.starts_with("localhost:")
            || authority.starts_with("127.0.0.1:")
            || authority.starts_with("[::1]:");
        let with_scheme = if is_loopback {
            format!("http://{trimmed}")
        } else {
            format!("https://{trimmed}")
        };
        return parse_url_target(&with_scheme);
    }

    // A bare room name, optionally with `#doc=2`, is a room on the server.
    let room = trimmed.split_once('#').map_or(trimmed, |(room, _)| room);
    validate_room_name(room)?;
    parse_url_target(&format!(
        "{}/{PAGE_PATH}/{trimmed}",
        server.trim().trim_end_matches('/')
    ))
}

fn parse_url_target(raw: &str) -> Result<RelayTarget, ParseTargetError> {
    let parsed = Url::parse(raw).map_err(|err| ParseTargetError::InvalidUrl(err.to_string()))?;
    let ws_scheme = match parsed.scheme() {
        "https" | "wss" => "wss",
        "http" | "ws" => "ws",
        other => return Err(ParseTargetError::UnsupportedScheme(other.to_owned())),
    };
    let host = parsed
        .host_str()
        .ok_or_else(|| ParseTargetError::InvalidUrl("missing host".to_owned()))?;
    let host_port = match parsed.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_owned(),
    };

    let segments: Vec<&str> = parsed
        .path_segments()
        .map(|s| s.filter(|seg| !seg.is_empty()).collect())
        .unwrap_or_default();

    // `relay` is a server with an evaluation channel and a page, unlike a
    // bare `y-websocket` server.
    let (room, relay) = match segments.as_slice() {
        // Incomplete paths without a room segment
        [PAGE_PATH] | [DOC_PATH] => return Err(ParseTargetError::MissingRoom),
        // Browser URL: https://flok.cc/s/<room>, or the document URL:
        // wss://flok.cc/doc/<room>
        [PAGE_PATH | DOC_PATH, room, ..] => (*room, true),
        // Generic y-websocket URL: ws://host:1234/<room>
        [room] if matches!(parsed.scheme(), "ws" | "wss") => (*room, false),
        // Bare host with room path under http(s), e.g. https://flok.cc/<room>
        [room] => (*room, true),
        _ => return Err(ParseTargetError::MissingRoom),
    };
    validate_room_name(room)?;
    let room = room.to_owned();
    let ws_path = if relay {
        format!("/{DOC_PATH}/{room}")
    } else {
        format!("/{room}")
    };

    let fragment = parsed.fragment().unwrap_or_default();
    let doc_id = parsed
        .query_pairs()
        .chain(url::form_urlencoded::parse(fragment.as_bytes()))
        .find(|(key, value)| matches!(key.as_ref(), "doc" | "pane") && !value.is_empty())
        .map(|(_, value)| value.into_owned());

    let ws_url = format!("{ws_scheme}://{host_port}{ws_path}");
    let share_url = if relay {
        let scheme = if ws_scheme == "wss" { "https" } else { "http" };
        format!("{scheme}://{host_port}/{PAGE_PATH}/{room}")
    } else {
        // The share link takes a pane fragment. The socket keeps its original address.
        ws_url.clone()
    };
    let mut target = RelayTarget {
        ws_url,
        pubsub_url: relay.then(|| format!("{ws_scheme}://{host_port}/{PUBSUB_PATH}")),
        share_url,
        room,
        doc_id: None,
    };
    if let Some(id) = doc_id.as_deref() {
        target.share_pane(id);
    }
    target.doc_id = doc_id;
    Ok(target)
}

fn validate_room_name(room: &str) -> Result<(), ParseTargetError> {
    if room.is_empty()
        || room.len() > 128
        || !room
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        return Err(ParseTargetError::InvalidRoom(room.to_owned()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_a_session_page_url() {
        let target =
            parse_target("https://flok.cc", "https://flok.cc/s/my-jam").expect("valid session URL");
        assert_eq!(target.ws_url, "wss://flok.cc/doc/my-jam");
        assert_eq!(target.room, "my-jam");
        assert_eq!(target.doc_id, None);
    }

    /// Strudel shares through the target the web client names `strudel`,
    /// and a target or a language with no row shares nothing.
    #[test]
    fn a_language_shares_through_its_relay_target() {
        assert_eq!(target_of(Language::Strudel), Some("strudel"));
        assert_eq!(language_of("Strudel"), Some(Language::Strudel));
        assert_eq!(language_of("hydra"), None);
        assert_eq!(target_of(Language::Tidal), None);
        assert_eq!(plays_only(), "shared sessions play Strudel for now");
    }

    #[test]
    fn parses_a_bare_session_name_on_the_server() {
        let target = parse_target("https://flok.cc", "late_night-01").expect("valid bare room");
        assert_eq!(target.ws_url, "wss://flok.cc/doc/late_night-01");
        assert_eq!(target.room, "late_night-01");
    }

    #[test]
    fn parses_custom_ws_server_and_explicit_doc_id() {
        let target = parse_target("https://flok.cc", "ws://127.0.0.1:3000/doc/local-jam?doc=2")
            .expect("valid ws URL");
        assert_eq!(target.ws_url, "ws://127.0.0.1:3000/doc/local-jam");
        assert_eq!(target.room, "local-jam");
        assert_eq!(target.doc_id.as_deref(), Some("2"));
        assert_eq!(target.share_url, "http://127.0.0.1:3000/s/local-jam#doc=2");

        let generic = parse_target(
            "https://flok.cc",
            "ws://127.0.0.1:1234/test-room#pane=a%26b",
        )
        .expect("generic ws URL");
        assert_eq!(generic.ws_url, "ws://127.0.0.1:1234/test-room");
        assert_eq!(generic.room, "test-room");
        assert_eq!(generic.doc_id.as_deref(), Some("a&b"));
        assert_eq!(parse_target("", &generic.share_url).unwrap(), generic);
    }

    #[test]
    fn parses_shorthand_host_path_and_fragment_doc() {
        let target = parse_target("https://flok.cc", "flok.cc/s/synth-club#doc=3")
            .expect("valid shorthand with fragment");
        assert_eq!(target.ws_url, "wss://flok.cc/doc/synth-club");
        assert_eq!(target.room, "synth-club");
        assert_eq!(target.doc_id.as_deref(), Some("3"));
        assert_eq!(target.share_url, "https://flok.cc/s/synth-club#doc=3");
    }

    #[test]
    fn rejects_empty_and_invalid_inputs() {
        assert_eq!(
            parse_target("https://flok.cc", "   "),
            Err(ParseTargetError::Empty)
        );
        assert!(matches!(
            parse_target("https://flok.cc", "ftp://flok.cc/s/jam"),
            Err(ParseTargetError::UnsupportedScheme(_))
        ));
        assert!(matches!(
            parse_target("https://flok.cc", "https://flok.cc/s/"),
            Err(ParseTargetError::MissingRoom)
        ));
        assert!(matches!(
            parse_target("https://flok.cc", "bad room name"),
            Err(ParseTargetError::InvalidRoom(_))
        ));
    }
}
