//! Byte-preserving file-manager requests and validation shared by desktop policy and apps.
//! Holds data only: launch, focus, caller, and filesystem authority stay with the desktop and its
//! authenticated broker relay.

use serde::{Deserialize, Serialize};
use std::ffi::OsString;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

pub const SERVICE: &str = "file_manager";
pub const VERSION: u32 = 1;
pub const TICKET_PREFIX: &str = "file-manager-";
pub const MAX_PATHS: usize = 32;
pub const MAX_PATH_BYTES: usize = 4096;
/// The numeric byte-array JSON form still fits the relay's 64-KiB packet.
pub const MAX_TOTAL_PATH_BYTES: usize = 8192;
pub const MAX_STARTUP_BYTES: usize = 512;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Folders,
    Items,
    Properties,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Intent {
    pub correlation: u64,
    pub kind: Kind,
    pub directory: Vec<u8>,
    pub selection: Vec<Vec<u8>>,
    pub startup_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    Show {
        service: String,
        version: u32,
        kind: Kind,
        paths: Vec<Vec<u8>>,
        startup_id: String,
        #[serde(default)]
        directory_handler: Option<DirectoryHandler>,
    },
    Subscribe {
        service: String,
        version: u32,
    },
    Claim {
        service: String,
        version: u32,
        ticket: String,
    },
    Acknowledge {
        service: String,
        version: u32,
        correlation: u64,
    },
    Cancel {
        service: String,
        version: u32,
        correlation: u64,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "handler", rename_all = "snake_case", deny_unknown_fields)]
pub enum DirectoryHandler {
    App { application: String },
    Entry { desktop_id: String },
    Unavailable { reason: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case", deny_unknown_fields)]
pub enum Event {
    Ready { version: u32 },
    Files { version: u32, intent: Intent },
    Cancelled { version: u32, correlation: u64 },
    Unavailable { version: u32, reason: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case", deny_unknown_fields)]
pub enum Reply {
    Accepted {
        version: u32,
        correlations: Vec<u64>,
    },
    Intent {
        version: u32,
        intent: Intent,
    },
    Finished {
        version: u32,
    },
    Unavailable {
        version: u32,
        reason: String,
    },
}

pub fn valid_path(path: &[u8]) -> bool {
    !path.is_empty() && path.len() <= MAX_PATH_BYTES && path[0] == b'/' && !path.contains(&0)
}

pub fn path(bytes: &[u8]) -> Option<PathBuf> {
    valid_path(bytes).then(|| PathBuf::from(OsString::from_vec(bytes.to_vec())))
}

pub fn valid_startup_id(value: &str) -> bool {
    value.len() <= MAX_STARTUP_BYTES && !value.chars().any(char::is_control)
}

/// Only this shape can be submitted for ordinary xdg-activation redemption.
/// Startup-notification strings outside it remain metadata, not focus proof.
pub fn activation_token(startup_id: &str) -> Option<&str> {
    (!startup_id.is_empty()
        && startup_id.len() <= MAX_STARTUP_BYTES
        && startup_id.bytes().all(|b| b.is_ascii_graphic()))
    .then_some(startup_id)
}

pub fn valid_paths(paths: &[Vec<u8>]) -> bool {
    !paths.is_empty()
        && paths.len() <= MAX_PATHS
        && paths.iter().all(|p| valid_path(p))
        && paths.iter().map(Vec::len).sum::<usize>() <= MAX_TOTAL_PATH_BYTES
}

impl Intent {
    pub fn valid(&self) -> bool {
        self.correlation != 0
            && valid_path(&self.directory)
            && valid_startup_id(&self.startup_id)
            && (self.kind == Kind::Folders && self.selection.is_empty()
                || self.kind != Kind::Folders
                    && valid_paths(&self.selection)
                    && self.selection.iter().all(|p| {
                        path(p)
                            .and_then(|p| p.parent().map(Path::to_owned))
                            .is_some_and(|parent| parent.as_os_str().as_bytes() == self.directory)
                            || p == b"/" && self.kind == Kind::Properties && self.directory == b"/"
                    }))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UriError {
    Invalid,
    RemoteAuthority,
}

impl std::fmt::Display for UriError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Invalid => {
                "The request must name an absolute local file URI without a query or fragment."
            }
            Self::RemoteAuthority => {
                "This file manager cannot reveal files on a remote URI authority."
            }
        })
    }
}

/// Decode a named local file URI once, preserving arbitrary Unix path bytes.
/// No filesystem canonicalization, URL library normalization, or lossy text
/// conversion takes part. An encoded '%' is data and never decoded twice.
pub fn local_uri(uri: &str) -> Result<Vec<u8>, UriError> {
    let bytes = uri.as_bytes();
    let Some((scheme, rest)) = uri.split_once(':') else {
        return Err(UriError::Invalid);
    };
    if !scheme.eq_ignore_ascii_case("file")
        || bytes.len() > MAX_PATH_BYTES * 3 + 32
        || bytes
            .iter()
            .any(|b| !b.is_ascii() || *b <= b' ' || *b == 0x7f)
        || rest.contains(['?', '#'])
    {
        return Err(UriError::Invalid);
    }
    let named = if let Some(authority) = rest.strip_prefix("//") {
        let Some(slash) = authority.find('/') else {
            return Err(UriError::Invalid);
        };
        let host = &authority[..slash];
        if !host.is_empty() && !host.eq_ignore_ascii_case("localhost") {
            return Err(UriError::RemoteAuthority);
        }
        &authority[slash..]
    } else {
        rest
    };
    if !named.starts_with('/')
        || named
            .bytes()
            .any(|byte| !(byte.is_ascii_alphanumeric() || b"-._~!$&'()*+,;=:@/%".contains(&byte)))
    {
        return Err(UriError::Invalid);
    }
    let mut decoded = Vec::with_capacity(named.len().min(MAX_PATH_BYTES));
    let mut input = named.as_bytes().iter().copied();
    while let Some(byte) = input.next() {
        let byte = if byte == b'%' {
            let a = input.next().and_then(hex).ok_or(UriError::Invalid)?;
            let b = input.next().and_then(hex).ok_or(UriError::Invalid)?;
            (a << 4) | b
        } else {
            byte
        };
        if byte == 0 || decoded.len() == MAX_PATH_BYTES {
            return Err(UriError::Invalid);
        }
        decoded.push(byte);
    }
    valid_path(&decoded)
        .then_some(decoded)
        .ok_or(UriError::Invalid)
}

fn hex(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Group selected entries by their containing directory, retaining caller
/// order within each group and removing repeated exact byte names. Root has
/// no containing directory and is shown as a folder instead.
pub fn batches(kind: Kind, paths: Vec<Vec<u8>>, startup_id: &str) -> Result<Vec<Intent>, String> {
    if !valid_paths(&paths) || !valid_startup_id(startup_id) {
        return Err("The file-manager request is too large or names invalid local paths.".into());
    }
    let mut groups: Vec<Intent> = Vec::new();
    for bytes in paths {
        let named = path(&bytes).expect("validated path");
        let parent = named.parent();
        let (kind, directory, selected) =
            if kind == Kind::Folders || kind == Kind::Items && parent.is_none() {
                (Kind::Folders, bytes, None)
            } else {
                (
                    kind,
                    parent
                        .unwrap_or(Path::new("/"))
                        .as_os_str()
                        .as_bytes()
                        .to_vec(),
                    Some(bytes),
                )
            };
        if let Some(group) = groups
            .iter_mut()
            .find(|group| group.kind == kind && group.directory == directory)
        {
            if let Some(path) = selected.filter(|p| !group.selection.contains(p)) {
                group.selection.push(path);
            }
        } else {
            groups.push(Intent {
                correlation: 0,
                kind,
                directory,
                selection: selected.into_iter().collect(),
                startup_id: startup_id.into(),
            });
        }
    }
    Ok(groups)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn local_uris_preserve_arbitrary_bytes_and_decode_only_once() {
        assert_eq!(
            local_uri("file:///tmp/%FF%20%25%23%3F").unwrap(),
            b"/tmp/\xff %#?"
        );
        assert_eq!(
            local_uri("file://LOCALHOST/tmp/%252F").unwrap(),
            b"/tmp/%2F"
        );
        assert_eq!(local_uri("file:/tmp/a").unwrap(), b"/tmp/a");
        for uri in [
            "file:relative",
            "file:///a%",
            "file:///a%0",
            "file:///a%GG",
            "file:///a%00",
            "file:///a?x",
            "file:///a#x",
            "file:///a b",
            "file:///a\\b",
            "file:///a[b]",
            "file:///a{b}",
            "https://host/a",
        ] {
            assert_eq!(local_uri(uri), Err(UriError::Invalid), "{uri}");
        }
        assert_eq!(
            local_uri("file://remote/tmp/a"),
            Err(UriError::RemoteAuthority)
        );
        assert_eq!(
            local_uri("file://localhost:20/a"),
            Err(UriError::RemoteAuthority)
        );
    }
    #[test]
    fn selections_are_batched_by_exact_parent_and_never_become_execution() {
        let groups = batches(
            Kind::Items,
            vec![
                b"/a/one".to_vec(),
                b"/b/\xff".to_vec(),
                b"/a/.hidden".to_vec(),
                b"/a/one".to_vec(),
            ],
            "token",
        )
        .unwrap();
        assert_eq!(groups.len(), 2);
        assert_eq!(
            groups[0].selection,
            [b"/a/one".to_vec(), b"/a/.hidden".to_vec()]
        );
        assert_eq!(groups[1].directory, b"/b");
        assert_eq!(groups[1].selection, [b"/b/\xff".to_vec()]);
    }
    #[test]
    fn wire_intents_and_total_bounds_preserve_long_byte_paths() {
        let mut long = b"/a/".to_vec();
        long.extend(vec![0xff; 1024]);
        let mut intent = batches(Kind::Items, vec![long.clone()], "")
            .unwrap()
            .remove(0);
        intent.correlation = 9;
        assert!(intent.valid());
        let encoded = serde_json::to_vec(&Reply::Intent {
            version: VERSION,
            intent,
        })
        .unwrap();
        assert!(encoded.len() < 64 * 1024);
        let Reply::Intent { intent, .. } = serde_json::from_slice(&encoded).unwrap() else {
            panic!()
        };
        assert_eq!(intent.selection, [long]);
        assert!(!valid_paths(&vec![vec![b'/'; MAX_PATH_BYTES]; 3]));
    }
}
