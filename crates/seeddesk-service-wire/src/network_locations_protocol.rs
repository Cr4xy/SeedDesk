//! Saved network locations and the unprivileged session service's bounded wire.
//! SSH targets remain intact; explicit SMB, HTTPS WebDAV and NFS addresses are
//! parsed without resolving hosts, accessing the network, or retaining credentials.

use serde::{Deserialize, Serialize};
use std::{
    io::{Read, Write},
    os::unix::net::{SocketAddr, UnixStream},
    path::PathBuf,
    time::Duration,
};

pub const MAX_LOCATIONS: usize = 64;
// Includes all 64 locations, bounded SSH diagnostics and authentication questions.
pub const MAX_PACKET: usize = 8 * 1024 * 1024;
pub const SERVICE_APPLICATION: &str = "network-locations-service";
pub const SERVICE_ARGUMENT: &str = "--seeddesk-network-locations-service";
// The broker and independent app build use the same filesystem policy.
pub use seeddesk_filesystem::scheduling::SESSION_FILESYSTEMS_DIRECTORY;

pub use seeddesk_filesystem::scheduling::path_needs_worker;

/// Derived from the server input, never stored as another bookmark field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Transport {
    Sshfs,
    Smb,
    WebDav,
    Nfs,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(try_from = "LocationMetadata")]
pub struct Location {
    pub id: String,
    pub name: String,
    pub server: String,
    /// SSHFS passes this intact; empty means the SSH account's home. For native
    /// transports this is literal folder text appended inside the URI's root.
    /// One leading slash is optional and never changes the selected root.
    pub folder: String,
    /// SSHFS mounts read-only on request. SMB, WebDAV and NFS shares follow
    /// the server's own permissions, so this is always false for them.
    pub read_only: bool,
    /// Native startup attempts must be noninteractive: missing credentials mean
    /// authentication is needed, never permission to prompt during session start.
    pub on_session_start: bool,
}

// Preserves the 6-field JSON schema and sanitizes URI bookmarks on deserialize.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LocationMetadata {
    id: String,
    name: String,
    server: String,
    folder: String,
    read_only: bool,
    on_session_start: bool,
}

impl TryFrom<LocationMetadata> for Location {
    type Error = String;

    fn try_from(saved: LocationMetadata) -> Result<Self, Self::Error> {
        let native = uri_shaped(&saved.server);
        let location = Self {
            id: saved.id,
            name: saved.name,
            server: saved.server,
            folder: saved.folder,
            // Native shares were once read-only by necessity, never by choice.
            read_only: saved.read_only && !native,
            on_session_start: saved.on_session_start,
        };
        if native {
            location.validate()?;
        }
        Ok(location)
    }
}

impl Serialize for Location {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        if uri_shaped(&self.server) {
            self.validate().map_err(serde::ser::Error::custom)?;
        }
        let mut fields = serializer.serialize_struct("Location", 6)?;
        fields.serialize_field("id", &self.id)?;
        fields.serialize_field("name", &self.name)?;
        fields.serialize_field("server", &self.server)?;
        fields.serialize_field("folder", &self.folder)?;
        fields.serialize_field("read_only", &self.read_only)?;
        fields.serialize_field("on_session_start", &self.on_session_start)?;
        fields.end()
    }
}

impl Location {
    pub fn validate(&self) -> Result<(), String> {
        if !crate::user_service_socket::is_lower_hex_32(&self.id) {
            return Err("This saved location has an invalid identity.".into());
        }
        if self.name.trim().is_empty()
            || self.name.chars().count() > 128
            || self.name.chars().any(char::is_control)
        {
            return Err("Enter a name of up to 128 characters.".into());
        }
        if uri_shaped(&self.server) {
            // Native shares follow the server's own permissions, so the
            // read-only flag does not apply; loading a saved share clears it.
            native_address(&self.server, &self.folder)?;
            return Ok(());
        }
        let host = self
            .server
            .rsplit_once('@')
            .map_or(self.server.as_str(), |(_, host)| host);
        let ipv6 = host
            .strip_prefix('[')
            .and_then(|s| s.strip_suffix(']'))
            .is_some_and(|s| s.parse::<std::net::Ipv6Addr>().is_ok());
        if self.server.is_empty()
            || self.server.len() > 255
            || self.server.starts_with('-')
            || self.server.chars().any(|c| {
                c.is_whitespace()
                    || c.is_control()
                    || matches!(c, '/' | '\\' | ',' | '*' | '?' | '!')
                    || (!ipv6 && matches!(c, ':' | '[' | ']'))
            })
        {
            return Err("Enter an SSH alias, hostname, or user@hostname. Use brackets around IPv6 addresses; configure custom ports in SSH configuration.".into());
        }
        if self.folder.len() > 4096 || self.folder.contains('\0') {
            return Err("The remote folder is too long or contains a NUL character.".into());
        }
        Ok(())
    }

    /// Classification alone is not validation. Call validate() before saving or
    /// dispatching; malformed and unsupported URI schemes are always refused.
    pub fn transport(&self) -> Transport {
        self.server
            .split_once("://")
            .map_or(Transport::Sshfs, |(scheme, _)| {
                if scheme.eq_ignore_ascii_case("smb") {
                    Transport::Smb
                } else if scheme.eq_ignore_ascii_case("https") {
                    Transport::WebDav
                } else if scheme.eq_ignore_ascii_case("nfs") {
                    Transport::Nfs
                } else {
                    Transport::Sshfs
                }
            })
    }

    /// Validated, escaped `smb://`, `https://` (WebDAV, backend-mappable), or `nfs://` URI (`None`
    /// for SSHFS); server and folder each <= 4096 bytes, ports 1..=65535, ASCII DNS/IPv4/bracketed
    /// IPv6.
    /// Accepts UTF-8 or single `%`-escapes in URI paths and literal `folder`; rejects traversal,
    /// ambiguous separators, IDN, IPv6 zone IDs, `//`, and nested escapes.
    pub fn native_uri(&self) -> Result<Option<String>, String> {
        self.validate()?;
        if self.transport() == Transport::Sshfs {
            Ok(None)
        } else {
            native_address(&self.server, &self.folder).map(Some)
        }
    }

    /// Preserve SSHFS targets exactly. Native targets use the same checked URI
    /// as native_uri(); an invalid URI returns empty instead of reflecting a
    /// possible password. Call validate() to obtain the reason for refusal.
    pub fn remote_address(&self) -> String {
        if uri_shaped(&self.server) {
            self.native_uri().ok().flatten().unwrap_or_default()
        } else {
            format!("{}:{}", self.server, self.folder)
        }
    }
}

const MAX_NATIVE_ENDPOINT: usize = 4096;
const MAX_NATIVE_FOLDER: usize = 4096;
const MAX_NATIVE_URI: usize = 24 * 1024;

fn uri_shaped(server: &str) -> bool {
    if server.contains("://") {
        return true;
    }
    // Preserve the legacy bracketed SSH target grammar, including its user
    // prefix. Other scheme-shaped input must not become an SSH fallback.
    let host = server.rsplit_once('@').map_or(server, |(_, host)| host);
    if host
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .is_some_and(|s| s.parse::<std::net::Ipv6Addr>().is_ok())
    {
        return false;
    }
    server.split_once(':').is_some_and(|(scheme, _)| {
        scheme.starts_with(|c: char| c.is_ascii_alphabetic())
            && scheme
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'+' | b'-' | b'.'))
    })
}

/// A deliberately narrow URI grammar, not a general URL parser. Checking each
/// decoded component before escaping avoids alternate URL interpretations of
/// the selected root. No authority or diagnostic carries userinfo.
fn native_address(server: &str, folder: &str) -> Result<String, String> {
    if server.len() > MAX_NATIVE_ENDPOINT || server.chars().any(char::is_control) {
        return Err("The server address is too long or contains a control character.".into());
    }
    if folder.len() > MAX_NATIVE_FOLDER || folder.chars().any(char::is_control) {
        return Err("The remote folder is too long or contains a control character.".into());
    }
    let (scheme, endpoint) = server.split_once("://").ok_or(
        "Enter an SSH target, smb://server/share, an https:// WebDAV address or nfs://server/export.",
    )?;
    let scheme = if scheme.eq_ignore_ascii_case("smb") {
        "smb"
    } else if scheme.eq_ignore_ascii_case("https") {
        "https"
    } else if scheme.eq_ignore_ascii_case("nfs") {
        "nfs"
    } else {
        return Err("Use smb:// for SMB, https:// for WebDAV or nfs:// for NFS.".into());
    };
    let smb = scheme == "smb";
    if endpoint.contains(['?', '#']) {
        return Err("A network location address cannot contain a query or fragment.".into());
    }
    let (authority, path) = endpoint
        .find('/')
        .map_or((endpoint, ""), |slash| endpoint.split_at(slash));
    let authority = native_authority(authority)?;
    let (mut parts, root_slash) = native_path(path, true, smb)?;
    if smb && parts.is_empty() {
        return Err("Enter one nonempty SMB share after the server name.".into());
    }
    if scheme == "nfs" && parts.is_empty() {
        return Err("Enter the exported folder after the NFS server name.".into());
    }
    let (folders, folder_slash) = native_path(folder, false, smb)?;
    let trailing_slash = if folder.is_empty() {
        root_slash
    } else {
        folder_slash
    };
    parts.extend(folders);
    let mut uri = format!("{scheme}://{authority}");
    for part in &parts {
        uri.push('/');
        escape_component(part, &mut uri);
    }
    if trailing_slash || parts.is_empty() {
        uri.push('/');
    }
    if uri.len() > MAX_NATIVE_URI {
        return Err("The escaped network location address is too long.".into());
    }
    Ok(uri)
}

fn native_authority(authority: &str) -> Result<String, String> {
    if authority.contains('@') {
        return Err("Do not put a username or password in the server address. Authenticate when connecting.".into());
    }
    let (host, port) = if let Some(bracketed) = authority.strip_prefix('[') {
        let (address, suffix) = bracketed
            .split_once(']')
            .ok_or("Use brackets around a valid IPv6 address.")?;
        let address = address
            .parse::<std::net::Ipv6Addr>()
            .map_err(|_| "Use brackets around a valid IPv6 address.")?;
        let port = if suffix.is_empty() {
            None
        } else {
            Some(
                suffix
                    .strip_prefix(':')
                    .ok_or("Enter a valid server port.")?,
            )
        };
        (format!("[{address}]"), port)
    } else {
        let (host, port) = authority
            .split_once(':')
            .map_or((authority, None), |(host, port)| (host, Some(port)));
        let dns = host.strip_suffix('.').unwrap_or(host);
        if host.len() > 253
            || dns.is_empty()
            || dns.split('.').any(|label| {
                label.is_empty()
                    || label.len() > 63
                    || label.starts_with('-')
                    || label.ends_with('-')
                    || !label
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || c == b'-')
            })
            || (dns.bytes().all(|c| c.is_ascii_digit() || c == b'.')
                && host.parse::<std::net::Ipv4Addr>().is_err())
        {
            return Err("Enter a hostname, IPv4 address, or bracketed IPv6 address.".into());
        }
        (host.to_ascii_lowercase(), port)
    };
    if let Some(port) = port {
        if port.is_empty() || !port.bytes().all(|c| c.is_ascii_digit()) {
            return Err("Enter a server port from 1 to 65535.".into());
        }
        let port = port
            .parse::<u16>()
            .ok()
            .filter(|port| *port != 0)
            .ok_or("Enter a server port from 1 to 65535.")?;
        Ok(format!("{host}:{port}"))
    } else {
        Ok(host)
    }
}

fn native_path(path: &str, escaped: bool, smb: bool) -> Result<(Vec<String>, bool), String> {
    let body = path.strip_prefix('/').unwrap_or(path);
    let trailing_slash = path.ends_with('/');
    let body = body.strip_suffix('/').unwrap_or(body);
    let mut parts = Vec::new();
    if !body.is_empty() {
        for part in body.split('/') {
            let part = if escaped {
                decode_component(part)?
            } else {
                part.to_owned()
            };
            if part.is_empty()
                || matches!(part.as_str(), "." | "..")
                || part.trim_end_matches(['.', ' ']).is_empty()
                || part.contains(['/', '\\'])
                || part.chars().any(char::is_control)
                // A second decoding must not reinterpret an escaped name.
                || part.as_bytes().windows(3).any(|bytes| {
                    bytes[0] == b'%' && bytes[1].is_ascii_hexdigit() && bytes[2].is_ascii_hexdigit()
                })
                // SMB servers may trim these and reinterpret a parent name.
                || (smb && (part.ends_with(['.', ' ']) || part.contains(':')))
            {
                return Err("Use folder names without traversal, control characters, or ambiguous separators and escapes.".into());
            }
            parts.push(part);
        }
    } else if path.starts_with("//") {
        return Err("Use a single slash between folder names.".into());
    }
    Ok((parts, trailing_slash))
}

fn decode_component(part: &str) -> Result<String, String> {
    let mut decoded = Vec::with_capacity(part.len());
    let mut bytes = part.bytes();
    while let Some(byte) = bytes.next() {
        if byte == b'%' {
            let high = bytes.next().and_then(hex_digit);
            let low = bytes.next().and_then(hex_digit);
            let (Some(high), Some(low)) = (high, low) else {
                return Err("Use valid percent escapes in the server address.".into());
            };
            decoded.push(high * 16 + low);
        } else {
            decoded.push(byte);
        }
    }
    String::from_utf8(decoded).map_err(|_| "Use valid UTF-8 folder names.".into())
}

fn hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn escape_component(part: &str, uri: &mut String) {
    const HEX: &[u8] = b"0123456789ABCDEF";
    for byte in part.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            uri.push(byte as char);
        } else {
            uri.push('%');
            uri.push(HEX[(byte >> 4) as usize] as char);
            uri.push(HEX[(byte & 15) as usize] as char);
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Disconnected,
    Connecting,
    Connected,
    NeedsAuthentication,
    Unavailable,
    Disconnecting,
}

impl State {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Disconnected => "Disconnected",
            Self::Connecting => "Connecting",
            Self::Connected => "Connected",
            Self::NeedsAuthentication => "Needs authentication",
            Self::Unavailable => "Unavailable",
            Self::Disconnecting => "Disconnecting",
        }
    }
}

/// Runtime evidence for one common-owner native connection attempt. This is
/// never part of the persisted six-field Location metadata.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NativeConnection {
    pub attempt: crate::gvfs_protocol::Handle,
    pub mount: Option<crate::gvfs_protocol::Mount>,
    pub bridge: Option<crate::gvfs_protocol::Bridge>,
    pub failure: Option<crate::gvfs_protocol::Failure>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Connection {
    pub location: Location,
    pub state: State,
    pub local_path: PathBuf,
    pub mount_identity: Option<u64>,
    #[serde(default)]
    pub native: Option<NativeConnection>,
    pub detail: String,
    /// The question is public; the answer is never part of a snapshot.
    pub question: Option<Question>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Question {
    pub serial: u64,
    pub text: String,
    pub confirmation: bool,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    /// The envelope every client wraps its request in; it is answered with
    /// every location as it is.
    Current {
        request: Box<Request>,
    },
    List,
    Hosts,
    /// Ask the local network which file servers it offers, for a few seconds.
    Servers,
    /// List the shares of the SMB server `server` (`smb://host[:port]/`)
    /// without signing in.
    Shares {
        server: String,
    },
    Save {
        location: Location,
        connect: bool,
    },
    Connect {
        id: String,
    },
    Disconnect {
        id: String,
    },
    /// Refused while mounted or connecting; the UI explains that first.
    Forget {
        id: String,
    },
    Answer {
        id: String,
        serial: u64,
        answer: Option<String>,
    },
    NativeAnswer {
        id: String,
        attempt: crate::gvfs_protocol::Handle,
        mount: crate::gvfs_protocol::MountHandle,
        serial: u64,
        answer: crate::gvfs_protocol::AuthAnswer,
    },
    Askpass {
        id: String,
        token: String,
        text: String,
        confirmation: bool,
    },
}

/// A file server one search found on the local network, as the location
/// it would be saved as.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Found {
    /// The name its owner gave the service.
    pub name: String,
    pub server: String,
    pub folder: String,
}

/// The shares one SMB server listed, or why it listed none.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Shares {
    pub server: String,
    pub names: Vec<String>,
    pub note: Option<String>,
}

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reply {
    pub connections: Vec<Connection>,
    pub hosts: Vec<String>,
    #[serde(default)]
    pub hosts_refreshed: bool,
    /// Present only in answer to `Servers`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub found: Option<Vec<Found>>,
    /// Present only in answer to `Shares`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shares: Option<Shares>,
    pub discovery_notes: Vec<String>,
    pub error: Option<String>,
    /// Only the authenticated askpass helper receives this field.
    pub answer: Option<String>,
}

impl std::fmt::Debug for Request {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("NetworkLocationRequest (contents withheld)")
    }
}
impl std::fmt::Debug for Reply {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("NetworkLocationReply (contents withheld)")
    }
}

/// The service's socket file in the account's runtime directory; see
/// [`crate::user_service_socket`] for why it is no abstract name.
pub const SOCKET_NAME: &str = "seeddesk-network-locations";

pub fn socket_address() -> std::io::Result<SocketAddr> {
    crate::user_service_socket::runtime_socket_address(SOCKET_NAME)
}

pub fn listen() -> std::io::Result<std::os::unix::net::UnixListener> {
    crate::user_service_socket::listen_runtime(SOCKET_NAME)
}

pub fn write_packet<T: Serialize>(stream: &mut impl Write, value: &T) -> Result<(), String> {
    crate::user_service_socket::write_packet(
        stream,
        value,
        MAX_PACKET,
        "The network location message is too large.",
    )
}

pub fn read_packet<T: serde::de::DeserializeOwned>(stream: &mut impl Read) -> Result<T, String> {
    crate::user_service_socket::read_packet(
        stream,
        MAX_PACKET,
        "The network location message is too large.",
    )
}

/// Set timeouts before connect: a full Unix listener backlog can otherwise
/// block before an ordinary UnixStream's timeout setters are reachable.
pub fn connect() -> std::io::Result<UnixStream> {
    crate::user_service_socket::connect_runtime(SOCKET_NAME, Duration::from_secs(3))
}

pub fn call(request: &Request) -> Result<Reply, String> {
    let current = Request::Current {
        request: Box::new(request.clone()),
    };
    let mut stream = connect().map_err(|error| connection_error(error.kind()).to_owned())?;
    write_packet(&mut stream, &current)?;
    read_packet(&mut stream)
}

fn connection_error(kind: std::io::ErrorKind) -> &'static str {
    if kind == std::io::ErrorKind::PermissionDenied {
        "Network locations are unavailable. SeedDesk refused the connection to this session's service. Restart SeedDesk and try again."
    } else {
        "Network locations are unavailable. Could not connect to this session's service. Restart SeedDesk and try again."
    }
}

#[cfg(test)]
mod tests {
    fn bookmark(server: &str, folder: &str) -> Location {
        Location {
            id: "b".repeat(32),
            name: "Projects".into(),
            server: server.into(),
            folder: folder.into(),
            read_only: false,
            on_session_start: false,
        }
    }

    #[test]
    fn bookmark_json_keeps_its_fields_and_existing_default_behavior() {
        let old_json = serde_json::json!({
            "id": "b".repeat(32),
            "name": "Projects",
            "server": "user@work-server",
            "folder": "/srv/raw folder",
            "read_only": false,
            "on_session_start": false,
        });
        let old: Location = serde_json::from_value(old_json.clone()).unwrap();
        old.validate().unwrap();
        assert_eq!(old.transport(), Transport::Sshfs);
        assert_eq!(old.native_uri().unwrap(), None);
        assert_eq!(serde_json::to_value(&old).unwrap(), old_json);
        let bookmarks = vec![
            old,
            bookmark("smb://server/team%20docs", "reports"),
            bookmark("https://server/dav", "/Café"),
        ];
        let saved = serde_json::to_string(&bookmarks).unwrap();
        assert_eq!(
            serde_json::from_str::<Vec<Location>>(&saved).unwrap(),
            bookmarks
        );
        for field in [
            "id",
            "name",
            "server",
            "folder",
            "read_only",
            "on_session_start",
        ] {
            let mut missing = old_json.clone();
            missing.as_object_mut().unwrap().remove(field);
            assert!(
                serde_json::from_value::<Location>(missing).is_err(),
                "{field}"
            );
        }
        let mut extended = old_json;
        extended["transport"] = serde_json::json!("sshfs");
        assert!(serde_json::from_value::<Location>(extended).is_err());
        let mut reply = serde_json::to_value(Reply::default()).unwrap();
        reply.as_object_mut().unwrap().remove("hosts_refreshed");
        assert!(
            !serde_json::from_value::<Reply>(reply)
                .unwrap()
                .hosts_refreshed
        );
    }

    #[test]
    fn native_addresses_select_a_root_and_escape_names_without_changing_metadata() {
        for (server, folder, transport, expected) in [
            (
                "smb://server/share",
                "",
                Transport::Smb,
                "smb://server/share",
            ),
            (
                "SMB://SERVER:00445/share/",
                "/reports",
                Transport::Smb,
                "smb://server:445/share/reports",
            ),
            (
                "smb://192.0.2.1/share/root",
                "child/",
                Transport::Smb,
                "smb://192.0.2.1/share/root/child/",
            ),
            (
                "smb://[2001:0db8::1]:65535/share",
                "",
                Transport::Smb,
                "smb://[2001:db8::1]:65535/share",
            ),
            (
                "smb://server/team%20docs/Caf%c3%a9",
                "日本",
                Transport::Smb,
                "smb://server/team%20docs/Caf%C3%A9/%E6%97%A5%E6%9C%AC",
            ),
            (
                "smb://server/admin$",
                "project's & plans",
                Transport::Smb,
                "smb://server/admin%24/project%27s%20%26%20plans",
            ),
            (
                "https://HOST.:00443/dav/root",
                "/child",
                Transport::WebDav,
                "https://host.:443/dav/root/child",
            ),
            (
                "hTtPs://[::1]:8443/dav",
                "",
                Transport::WebDav,
                "https://[::1]:8443/dav",
            ),
            (
                "https://127.0.0.1:1/dav/",
                "",
                Transport::WebDav,
                "https://127.0.0.1:1/dav/",
            ),
            (
                "https://server/dav",
                "/",
                Transport::WebDav,
                "https://server/dav/",
            ),
            ("https://server", "", Transport::WebDav, "https://server/"),
            (
                "https://server/",
                "photos",
                Transport::WebDav,
                "https://server/photos",
            ),
            (
                "https://server/dav/Café",
                "100% complete?#",
                Transport::WebDav,
                "https://server/dav/Caf%C3%A9/100%25%20complete%3F%23",
            ),
            (
                "https://server/dav/%3F%23%25",
                "",
                Transport::WebDav,
                "https://server/dav/%3F%23%25",
            ),
        ] {
            let location = bookmark(server, folder);
            location.validate().unwrap();
            assert_eq!(location.transport(), transport, "{server}");
            let uri = location.native_uri().unwrap().unwrap();
            assert_eq!(uri, expected, "{server} {folder}");
            assert_eq!(location.remote_address(), expected);
            // Canonical addresses remain valid when read back as an endpoint.
            assert_eq!(bookmark(&uri, "").native_uri().unwrap().unwrap(), expected);
            let saved = serde_json::to_value(&location).unwrap();
            assert_eq!(saved["server"], server);
            assert_eq!(saved["folder"], folder);
            assert_eq!(saved.as_object().unwrap().len(), 6);
            assert_eq!(serde_json::from_value::<Location>(saved).unwrap(), location);
        }
    }

    fn assert_uri_refused(server: &str, folder: &str) {
        let location = bookmark(server, folder);
        assert!(location.validate().is_err(), "{server} {folder}");
        assert!(location.native_uri().is_err(), "{server} {folder}");
        assert!(location.remote_address().is_empty(), "{server} {folder}");
        assert!(serde_json::to_vec(&location).is_err(), "{server} {folder}");
        // Bypass Serialize to model edited or foreign saved metadata.
        let saved = serde_json::json!({
            "id": location.id, "name": location.name,
            "server": server, "folder": folder,
            "read_only": true, "on_session_start": false,
        });
        assert!(
            serde_json::from_value::<Location>(saved).is_err(),
            "{server} {folder}"
        );
    }

    #[test]
    fn malformed_and_unsupported_native_endpoints_cannot_be_bookmarks() {
        for server in [
            "http://server/dav",
            "davs://server/dav",
            "sftp://server/home",
            "ftp://server/share",
            "file:///local",
            "smb:/server/share",
            "HTTPS:server/dav",
            "smb://",
            "https://",
            "https:///dav",
            "smb://server",
            "smb://server/",
            "smb://server//share",
            "smb://server/share//child",
            "https://server/dav//",
            "https://server/dav?token=secret",
            "smb://server/share#fragment",
            "https://user@server/dav",
            "smb://user:secret@server/share",
            "https://user%40server/dav",
            "https://%75ser%3Asecret%40server/dav",
            "https://server:0/dav",
            "smb://server:65536/share",
            "https://server:999999999999999999999/dav",
            "https://server:/dav",
            "https://server:-1/dav",
            "https://server:+443/dav",
            "https://server:44x/dav",
            "https://[::1]:0/dav",
            "https://[::1]:65536/dav",
            "https://::1/dav",
            "smb://[::1/share",
            "https://[::1]junk/dav",
            "https://[::1]:443:2/dav",
            "https://[fe80::1%25eth0]/dav",
            "https://[]/dav",
            "https://host name/dav",
            "https://host\\name/dav",
            "https://-host/dav",
            "https://host-/dav",
            "https://a..b/dav",
            "https://.host/dav",
            "https://999.1.2.3/dav",
            "https://127.1/dav",
            "https://0127.0.0.1/dav",
            "https://123/dav",
            "https://é.test/dav",
            "https://server/dav\0name",
            "https://server/dav\nname",
            "https://server/dav\u{7f}name",
            "https://server/dav/%00",
            "https://server/dav/%01",
            "https://server/dav/%7F",
            "https://server/dav/%C2%85",
            "https://server/dav/%FF",
            "https://server/dav/%C0%AF",
            "https://server/dav/%ED%A0%80",
            "https://server/dav/name%",
            "https://server/dav/name%2",
            "https://server/dav/name%ZZ",
        ] {
            assert_uri_refused(server, "");
        }
    }

    #[test]
    fn native_paths_cannot_escape_or_ambiguously_reinterpret_the_root() {
        for server in [
            "smb://server/..",
            "smb://server/%2e",
            "smb://server/%2Fshare",
            "smb://server/share/../other",
            "smb://server/share/%2E%2e",
            "https://server/dav/%2e.",
            "https://server/dav/a%2fb",
            "https://server/dav/%5Cother",
            "https://server/dav/a\\b",
            "https://server/dav/%252fother",
            "https://server/dav/%25%32%65%25%32%65",
            "https://server/dav/%25252F",
            "https://server/dav/..%20",
            "smb://server/share/..%20",
            "smb://server/share/name.",
            "smb://server/share/name%20",
            "smb://server/share/C%3Aother",
        ] {
            assert_uri_refused(server, "");
        }
        for server in ["smb://server/share/root", "https://server/dav/root"] {
            for folder in [
                ".",
                "..",
                "../other",
                "/../../other",
                "child/../other",
                "child/./other",
                "//other",
                "child//other",
                "child//",
                "a\\b",
                "%2fother",
                "%2e%2e",
                "name\0",
                "name\n",
                "name\u{85}",
                ".. ",
            ] {
                assert_uri_refused(server, folder);
            }
        }
        for folder in ["name.", "name ", "C:other"] {
            assert_uri_refused("smb://server/share", folder);
        }
    }

    #[test]
    fn native_bounds_count_bytes_and_reject_oversized_input() {
        let prefix = "https://server/";
        let endpoint = format!("{prefix}{}", "a".repeat(MAX_NATIVE_ENDPOINT - prefix.len()));
        bookmark(&endpoint, "").validate().unwrap();
        assert_uri_refused(&format!("{endpoint}a"), "");
        let folder = "é".repeat(MAX_NATIVE_FOLDER / 2);
        let location = bookmark("https://server/dav", &folder);
        location.validate().unwrap();
        assert!(location.native_uri().unwrap().unwrap().len() <= MAX_NATIVE_URI);
        assert_uri_refused("https://server/dav", &format!("{folder}a"));
        assert_uri_refused(&format!("https://{}/dav", "a".repeat(64)), "");
        let host = [
            "a".repeat(63),
            "b".repeat(63),
            "c".repeat(63),
            "d".repeat(61),
        ]
        .join(".");
        bookmark(&format!("https://{host}/dav"), "")
            .validate()
            .unwrap();
        assert_uri_refused(&format!("https://{host}d/dav"), "");
    }

    #[test]
    fn native_shares_are_writable_and_allow_noninteractive_startup_attempts() {
        for server in [
            "smb://server/share",
            "https://server/dav",
            "nfs://server/export",
        ] {
            for startup in [false, true] {
                let mut location = bookmark(server, "");
                location.on_session_start = startup;
                location.validate().unwrap();
                // A share saved while shares were read-only loads writable.
                let mut saved = serde_json::to_value(&location).unwrap();
                saved["read_only"] = serde_json::json!(true);
                let loaded: Location = serde_json::from_value(saved).unwrap();
                assert_eq!(loaded, location);
                // Windows started before still receive the shape they accept.
                let mut earlier = location.clone();
                earlier.read_only = true;
                let sent = serde_json::to_value(&earlier).unwrap();
                assert_eq!(sent["read_only"], true);
            }
        }
    }

    #[test]
    fn nfs_addresses_need_an_exported_folder_and_keep_their_scheme() {
        let location = bookmark("nfs://nas.local/volume1/media", "photos");
        assert_eq!(location.transport(), Transport::Nfs);
        assert_eq!(
            location.native_uri().unwrap().unwrap(),
            "nfs://nas.local/volume1/media/photos"
        );
        for server in ["nfs://nas.local", "nfs://nas.local/", "nfs://user@nas/x"] {
            assert_uri_refused(server, "");
        }
    }

    #[test]
    fn every_client_request_crosses_the_wire_in_the_current_envelope() {
        let mut wire = Vec::new();
        let request = Request::Current {
            request: Box::new(Request::List),
        };
        write_packet(&mut wire, &request).unwrap();
        let read: Request = read_packet(&mut &wire[..]).unwrap();
        assert!(matches!(read, Request::Current { request } if *request == Request::List));
    }

    #[test]
    fn credential_urls_are_refused_before_wire_or_persistence_and_never_reflected() {
        let secret = "isolated-uri-password-819";
        for scheme in ["smb", "https", "HTTP", "ftp"] {
            let location = bookmark(&format!("{scheme}://user:{secret}@server/root"), "");
            assert!(!location.validate().unwrap_err().contains(secret));
            assert!(!location.native_uri().unwrap_err().contains(secret));
            assert!(location.remote_address().is_empty());
            let error = serde_json::to_string(&location).unwrap_err();
            assert!(!error.to_string().contains(secret));
            let saved = serde_json::json!({
                "id": location.id, "name": location.name,
                "server": location.server, "folder": location.folder,
                "read_only": true, "on_session_start": false,
            });
            let error = serde_json::from_value::<Location>(saved).unwrap_err();
            assert!(!error.to_string().contains(secret));
            let request = Request::Save {
                location: location.clone(),
                connect: true,
            };
            let mut packet = Vec::new();
            assert!(write_packet(&mut packet, &request).is_err());
            assert!(packet.is_empty());
            let connection = Connection {
                location,
                state: State::Disconnected,
                local_path: PathBuf::new(),
                mount_identity: None,
                native: None,
                detail: String::new(),
                question: None,
            };
            assert!(serde_json::to_string(&Reply {
                connections: vec![connection],
                ..Reply::default()
            })
            .is_err());
        }
    }

    #[test]
    fn ssh_folders_and_targets_keep_the_existing_validation_and_address_semantics() {
        for server in [
            "work-server",
            "user@example.test",
            "[::1]",
            "user@[2001:db8::1]",
        ] {
            for folder in ["", "/srv/raw folder", "../relative", "a\nb", "%2f", "a\\b"] {
                let mut location = bookmark(server, folder);
                location.read_only = false;
                location.validate().unwrap();
                assert_eq!(location.transport(), Transport::Sshfs);
                assert_eq!(location.native_uri().unwrap(), None);
                assert_eq!(location.remote_address(), format!("{server}:{folder}"));
                let saved = serde_json::to_string(&location).unwrap();
                assert_eq!(serde_json::from_str::<Location>(&saved).unwrap(), location);
            }
        }
        for folder in ["name\0".to_owned(), "a".repeat(4097)] {
            assert!(bookmark("work-server", &folder).validate().is_err());
        }
    }

    #[test]
    fn an_unavailable_service_is_distinguished_from_a_refused_connection() {
        let unavailable = connection_error(std::io::ErrorKind::ConnectionRefused);
        assert!(unavailable.contains("Could not connect to this session's service."));
        assert_eq!(connection_error(std::io::ErrorKind::NotFound), unavailable);
        assert_eq!(connection_error(std::io::ErrorKind::TimedOut), unavailable);
        let refused = connection_error(std::io::ErrorKind::PermissionDenied);
        assert!(refused.contains("SeedDesk refused the connection"));
        assert_ne!(refused, unavailable);
    }

    #[test]
    fn remote_and_indirect_paths_are_deferred_before_following_them() {
        use super::path_needs_worker;
        use std::path::Path;
        assert!(path_needs_worker(Path::new(
            "/run/seeddesk-filesystems/fixture/file"
        )));
        assert!(path_needs_worker(Path::new(
            "/proc/self/a-child-that-does-not-exist"
        )));
        assert!(path_needs_worker(Path::new("../remote")));
        assert!(path_needs_worker(Path::new(
            "/home/../run/seeddesk-filesystems/fixture"
        )));
        assert!(!path_needs_worker(Path::new("/")));
    }
    use super::*;
    use std::os::linux::net::SocketAddrExt;

    #[test]
    fn the_service_is_a_socket_file_in_the_accounts_runtime_directory() {
        let address =
            crate::user_service_socket::runtime_socket_address_for(1000, SOCKET_NAME).unwrap();
        assert!(address.as_abstract_name().is_none());
        assert_eq!(
            address.as_pathname(),
            Some(std::path::Path::new(
                "/run/user/1000/seeddesk-network-locations"
            ))
        );
    }

    #[test]
    fn a_full_disposable_listener_does_not_block_connect_forever() {
        use std::os::unix::fs::MetadataExt;
        let uid = std::fs::metadata("/proc/self").unwrap().uid();
        use rustix::net::{self, AddressFamily, SocketFlags, SocketType};
        let listener = net::socket_with(
            AddressFamily::UNIX,
            SocketType::STREAM,
            SocketFlags::CLOEXEC,
            None,
        )
        .expect("a socket");
        let address =
            SocketAddr::from_abstract_name(crate::user_service_socket::autobind(&listener))
                .expect("an abstract name");
        net::listen(&listener, 0).unwrap();
        let _queued =
            crate::user_service_socket::connect_to(&address, uid, Duration::from_millis(100))
                .unwrap();
        // A hang bound. This protocol's crate is one the apps build on too, so
        // its tests reach neither the seal's hang guard nor seeddesk::clock,
        // and the bound reads the machine's clock itself.
        #[allow(clippy::disallowed_methods)]
        let started = std::time::Instant::now();
        let error =
            crate::user_service_socket::connect_to(&address, uid, Duration::from_millis(100))
                .unwrap_err();
        assert!(matches!(
            error.kind(),
            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
        ));
        #[allow(clippy::disallowed_methods)]
        let waited = started.elapsed();
        assert!(waited < Duration::from_secs(2));
    }

    #[test]
    fn authentication_wire_answers_do_not_enter_debug_output_or_snapshots() {
        let secret = "isolated-passphrase-734";
        let request = Request::Answer {
            id: "a".repeat(32),
            serial: 7,
            answer: Some(secret.into()),
        };
        let (mut writer, mut reader) = UnixStream::pair().unwrap();
        write_packet(&mut writer, &request).unwrap();
        assert_eq!(read_packet::<Request>(&mut reader).unwrap(), request);
        assert!(!format!("{request:?}").contains(secret));
        let reply = Reply {
            answer: Some(secret.into()),
            ..Reply::default()
        };
        assert!(!format!("{reply:?}").contains(secret));
        assert!(!serde_json::to_string(&Reply::default())
            .unwrap()
            .contains(secret));
    }
    #[test]
    fn typed_targets_remain_original_and_cannot_supply_ssh_options() {
        let mut location = Location {
            id: "b".repeat(32),
            name: "Projects".into(),
            server: "work-server".into(),
            folder: "/srv/raw folder".into(),
            read_only: false,
            on_session_start: false,
        };
        assert_eq!(location.remote_address(), "work-server:/srv/raw folder");
        for target in ["work-server", "user@example.test", "user@[::1]"] {
            location.server = target.into();
            assert!(location.validate().is_ok(), "{target}");
        }
        for target in [
            "-oProxyCommand=bad",
            "example.test -p 22",
            "*.test",
            "example.test:/root",
        ] {
            location.server = target.into();
            assert!(location.validate().is_err(), "{target}");
        }
    }
}
