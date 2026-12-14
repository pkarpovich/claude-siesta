use std::path::PathBuf;

use serde::Deserialize;

use crate::ccmap::ConvId;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NameSource {
    Derived,
    Settled,
}

/// One live Claude Code session as it registers itself for ListAgents and SendMessage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Peer {
    pub pid: i32,
    pub conv: ConvId,
    pub name: String,
    pub name_source: NameSource,
    pub socket: Option<PathBuf>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct WirePeer {
    pid: i32,
    session_id: String,
    name: Option<String>,
    name_source: Option<String>,
    messaging_socket_path: Option<String>,
}

impl Peer {
    pub fn parse(text: &str) -> Option<Peer> {
        let WirePeer {
            pid,
            session_id,
            name,
            name_source,
            messaging_socket_path,
        } = serde_json::from_str(text).ok()?;
        let name = name.unwrap_or_default();
        let name_source = match name_source.as_deref() {
            Some("derived") | None => NameSource::Derived,
            Some(_) if name.is_empty() => NameSource::Derived,
            Some(_) => NameSource::Settled,
        };
        Some(Peer {
            pid,
            conv: ConvId::new(&session_id),
            name,
            name_source,
            socket: messaging_socket_path.map(PathBuf::from),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PEER: &str = include_str!("../tests/fixtures/peer.json");

    #[test]
    fn registry_entry_from_fixture() {
        assert_eq!(
            Peer::parse(PEER),
            Some(Peer {
                pid: 68237,
                conv: ConvId::new("c0acdbe6-d414-4622-a394-ee560f5b2646"),
                name: "local_claude_env".to_string(),
                name_source: NameSource::Settled,
                socket: Some(PathBuf::from("/tmp/cc-socks/68237.sock")),
            })
        );
    }

    #[test]
    fn derived_name_is_not_settled() {
        let text = PEER
            .replace(r#""nameSource":"user""#, r#""nameSource":"derived""#)
            .replace("local_claude_env", "claude-siesta-69");
        let peer = Peer::parse(&text).unwrap();
        assert_eq!(peer.name, "claude-siesta-69");
        assert_eq!(peer.name_source, NameSource::Derived);
    }

    #[test]
    fn auto_and_collision_names_are_settled() {
        for source in ["auto", "collision"] {
            let text = PEER.replace(
                r#""nameSource":"user""#,
                &format!(r#""nameSource":"{source}""#),
            );
            assert_eq!(Peer::parse(&text).unwrap().name_source, NameSource::Settled);
        }
    }

    #[test]
    fn minimal_entry_has_no_name_and_no_socket() {
        let peer = Peer::parse(r#"{"pid":7,"sessionId":"c1"}"#).unwrap();
        assert_eq!(peer.name, "");
        assert_eq!(peer.name_source, NameSource::Derived);
        assert_eq!(peer.socket, None);
    }

    #[test]
    fn malformed_entry_is_none() {
        assert_eq!(Peer::parse("not json"), None);
        assert_eq!(Peer::parse(r#"{"sessionId":"c1"}"#), None);
    }
}
