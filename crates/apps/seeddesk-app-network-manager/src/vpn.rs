//! WireGuard creation/import and exact saved-tunnel control.
//! Settings values contain credentials: callers must never log or inspect them.
use super::text;
use crate::dbus_util;
use crate::enterprise::Secret;
use seeddesk_app_services::dbus::Value;
use std::collections::BTreeSet;
use std::net::{IpAddr, Ipv6Addr};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PeerDraft {
    pub public_key: String,
    pub preshared_key: Secret,
    /// Empty means this peer may initiate a connection without a fixed endpoint.
    pub endpoint: String,
    pub allowed_ips: Vec<String>,
    /// Seconds; zero disables keepalive.
    pub persistent_keepalive: u16,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WireGuardDraft {
    pub name: String,
    pub interface: String,
    pub private_key: Secret,
    /// IP/prefix pairs, including both families.
    pub addresses: Vec<String>,
    /// Literal IP addresses; search domains are outside this importer.
    pub dns: Vec<String>,
    /// Zero asks NetworkManager to choose the port or MTU.
    pub listen_port: u16,
    pub mtu: u32,
    pub peers: Vec<PeerDraft>,
}

pub(super) fn validate_name(name: &str) -> Result<(), String> {
    if name.trim().is_empty() || name.len() > 255 || name.chars().any(char::is_control) {
        return Err("Enter a profile name of at most 255 bytes without control characters.".into());
    }
    Ok(())
}

pub(super) fn validate_interface(interface: &str) -> Result<(), String> {
    if interface.is_empty()
        || interface.len() > 15
        || matches!(interface, "." | ".." | "lo")
        || !interface
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.'))
    {
        return Err(
            "Enter an interface name of at most 15 letters, digits, dots, dashes or underscores."
                .into(),
        );
    }
    Ok(())
}

/// Validates canonical 32-byte base64 (43 chars + '=') by checking the final sextet's unused bits.
fn key_valid(key: &str) -> bool {
    fn sextet(c: u8) -> Option<u8> {
        match c {
            b'A'..=b'Z' => Some(c - b'A'),
            b'a'..=b'z' => Some(c - b'a' + 26),
            b'0'..=b'9' => Some(c - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }
    let bytes = key.as_bytes();
    bytes.len() == 44
        && bytes[43] == b'='
        && bytes[..43].iter().all(|c| sextet(*c).is_some())
        && sextet(bytes[42]).is_some_and(|last| last & 3 == 0)
        && bytes[..43].iter().any(|c| *c != b'A')
}

fn cidr(value: &str, host: bool) -> Result<(IpAddr, u32), String> {
    let failure = || {
        "Enter an IP address followed by its prefix length, such as 10.0.0.2/24 or fd00::2/64."
            .to_owned()
    };
    let (address, prefix) = value.split_once('/').ok_or_else(failure)?;
    let address: IpAddr = address.parse().map_err(|_| failure())?;
    let prefix: u32 = prefix.parse().map_err(|_| failure())?;
    if prefix > if address.is_ipv4() { 32 } else { 128 }
        || (host && (prefix == 0 || address.is_unspecified() || address.is_multicast()))
    {
        return Err(failure());
    }
    Ok((address, prefix))
}

fn network_cidr(address: IpAddr, prefix: u32) -> String {
    let network = match address {
        IpAddr::V4(a) => {
            IpAddr::V4((u32::from(a) & u32::MAX.checked_shl(32 - prefix).unwrap_or(0)).into())
        }
        IpAddr::V6(a) => {
            IpAddr::V6((u128::from(a) & u128::MAX.checked_shl(128 - prefix).unwrap_or(0)).into())
        }
    };
    format!("{network}/{prefix}")
}

fn hostname(host: &str) -> bool {
    let host = host.strip_suffix('.').unwrap_or(host);
    !host.is_empty() && host.len() <= 253 && host.split('.').all(dbus_util::valid_dns_label)
}

fn endpoint_valid(endpoint: &str) -> bool {
    let Some((host, port)) = endpoint.rsplit_once(':') else {
        return false;
    };
    if !port.bytes().all(|c| c.is_ascii_digit()) || !port.parse::<u16>().is_ok_and(|p| p != 0) {
        return false;
    }
    if let Some(host) = host.strip_prefix('[').and_then(|h| h.strip_suffix(']')) {
        return host
            .parse::<Ipv6Addr>()
            .is_ok_and(|ip| !ip.is_unspecified() && !ip.is_multicast());
    }
    if host.contains(':') {
        return false;
    }
    match host.parse::<IpAddr>() {
        Ok(ip) => !ip.is_unspecified() && !ip.is_multicast(),
        Err(_) => hostname(host) && !host.bytes().all(|c| c.is_ascii_digit() || c == b'.'),
    }
}

impl WireGuardDraft {
    pub fn validate(&self) -> Result<(), String> {
        validate_name(&self.name)?;
        validate_interface(&self.interface)?;
        if !key_valid(&self.private_key.0) {
            return Err("Enter a WireGuard private key encoded as 32 bytes of base64.".into());
        }
        if self.addresses.is_empty() {
            return Err("Enter at least one interface address.".into());
        }
        if self.mtu != 0 && !(576..=65535).contains(&self.mtu) {
            return Err("Enter an MTU from 576 to 65535, or zero for automatic.".into());
        }
        let mut addresses = BTreeSet::new();
        let (mut ipv4, mut ipv6) = (false, false);
        for value in &self.addresses {
            let (ip, prefix) = cidr(value, true)?;
            ipv4 |= ip.is_ipv4();
            ipv6 |= ip.is_ipv6();
            if self.mtu != 0 && self.mtu < 1280 && ip.is_ipv6() {
                return Err("IPv6 requires an MTU of at least 1280.".into());
            }
            if !addresses.insert((ip, prefix)) {
                return Err("Remove the duplicate interface address.".into());
            }
        }
        let mut dns = BTreeSet::new();
        for value in &self.dns {
            let ip: IpAddr = value.parse().map_err(|_| {
                "Enter DNS servers as IP addresses; search domains are not supported here."
                    .to_owned()
            })?;
            if ip.is_unspecified() || ip.is_multicast() || !dns.insert(ip) {
                return Err("Enter distinct, usable DNS server addresses.".into());
            }
            if !(if ip.is_ipv4() { ipv4 } else { ipv6 }) {
                return Err(
                    "A DNS server needs an interface address of the same IP family.".into(),
                );
            }
        }
        if self.peers.is_empty() {
            return Err("Enter at least one WireGuard peer.".into());
        }
        let mut keys = BTreeSet::new();
        let mut routes = BTreeSet::new();
        for peer in &self.peers {
            if !key_valid(&peer.public_key) || !keys.insert(&peer.public_key) {
                return Err("Enter a distinct 32-byte base64 public key for each peer.".into());
            }
            if !peer.preshared_key.0.is_empty() && !key_valid(&peer.preshared_key.0) {
                return Err("Enter a 32-byte base64 preshared key, or leave it empty.".into());
            }
            if !peer.endpoint.is_empty() && !endpoint_valid(&peer.endpoint) {
                return Err(
                    "Enter an endpoint as host:port or [IPv6]:port, or leave it empty.".into(),
                );
            }
            if peer.allowed_ips.is_empty() {
                return Err("Enter at least one allowed IP range for each peer.".into());
            }
            for value in &peer.allowed_ips {
                let (ip, prefix) = cidr(value, false)?;
                if !routes.insert(network_cidr(ip, prefix)) {
                    return Err("An allowed IP range may belong to only one peer; remove the duplicate range.".into());
                }
            }
        }
        Ok(())
    }

    /// Credentials are stored by NetworkManager (secret flags 0), never in argv; saving never
    /// starts or enables autoconnect.
    pub fn settings(&self, uuid: &str) -> Result<Value, String> {
        self.validate()?;
        if !uuid_valid(uuid) {
            return Err("A new profile needs a valid unique identity. Reopen the editor.".into());
        }
        let peers = self
            .peers
            .iter()
            .map(|peer| {
                let mut fields = vec![
                    ("public-key", Value::Str(peer.public_key.clone())),
                    (
                        "allowed-ips",
                        dbus_util::str_array(peer.allowed_ips.iter().map(|range| {
                            let (ip, prefix) = cidr(range, false).expect("validated range");
                            network_cidr(ip, prefix)
                        })),
                    ),
                    (
                        "persistent-keepalive",
                        Value::U32(u32::from(peer.persistent_keepalive)),
                    ),
                    (
                        "preshared-key-flags",
                        Value::U32(if peer.preshared_key.0.is_empty() {
                            4
                        } else {
                            0
                        }),
                    ),
                ];
                if !peer.endpoint.is_empty() {
                    fields.push(("endpoint", Value::Str(peer.endpoint.clone())));
                }
                if !peer.preshared_key.0.is_empty() {
                    fields.push(("preshared-key", Value::Str(peer.preshared_key.0.clone())));
                }
                dbus_util::props(fields)
            })
            .collect();
        let ip_section = |v4: bool| {
            let addresses: Vec<_> = self
                .addresses
                .iter()
                .filter_map(|range| {
                    let (ip, prefix) = cidr(range, true).expect("validated address");
                    (ip.is_ipv4() == v4).then(|| {
                        dbus_util::props([
                            ("address", Value::Str(ip.to_string())),
                            ("prefix", Value::U32(prefix)),
                        ])
                    })
                })
                .collect();
            let method = if addresses.is_empty() {
                "disabled"
            } else {
                "manual"
            };
            dbus_util::props([
                ("method", Value::Str(method.into())),
                ("address-data", dbus_util::dict_array(addresses)),
                (
                    "dns-data",
                    dbus_util::str_array(self.dns.iter().filter_map(|value| {
                        let ip: IpAddr = value.parse().expect("validated DNS");
                        (ip.is_ipv4() == v4).then(|| ip.to_string())
                    })),
                ),
            ])
        };
        Ok(dbus_util::sections([
            (
                "connection",
                dbus_util::props([
                    ("id", Value::Str(self.name.clone())),
                    ("uuid", Value::Str(uuid.into())),
                    ("type", Value::Str("wireguard".into())),
                    ("interface-name", Value::Str(self.interface.clone())),
                    ("autoconnect", Value::Bool(false)),
                ]),
            ),
            (
                "wireguard",
                dbus_util::props([
                    ("private-key", Value::Str(self.private_key.0.clone())),
                    ("private-key-flags", Value::U32(0)),
                    ("listen-port", Value::U32(u32::from(self.listen_port))),
                    ("mtu", Value::U32(self.mtu)),
                    ("peer-routes", Value::Bool(true)),
                    ("peers", dbus_util::dict_array(peers)),
                ]),
            ),
            ("ipv4", ip_section(true)),
            ("ipv6", ip_section(false)),
        ]))
    }
}

/// Shared pure create-form policy. The UI paints drafts and calls these methods;
/// it never decides whether a late completion should affect another form.
pub trait CreationDraft: Default {
    fn clear_secrets(&mut self);
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CreationResult {
    Saved {
        path: String,
        uuid: String,
    },
    /// Only a sanitized service message belongs here.
    Failed(String),
    Uncertain,
}

#[derive(Clone, Debug)]
pub struct Form<D> {
    draft: D,
    pending: Option<u64>,
    expected_uuid: Option<String>,
    cancelled: bool,
    pub status: Option<String>,
    pub saved: Option<(String, String)>,
}
impl<D: CreationDraft> Default for Form<D> {
    fn default() -> Self {
        Self {
            draft: D::default(),
            pending: None,
            expected_uuid: None,
            cancelled: false,
            status: None,
            saved: None,
        }
    }
}
impl<D: CreationDraft> Form<D> {
    pub fn new(draft: D) -> Self {
        Self {
            draft,
            ..Self::default()
        }
    }
    pub fn draft(&self) -> &D {
        &self.draft
    }
    pub fn edit(&mut self) -> Option<&mut D> {
        if self.pending.is_some() || self.saved.is_some() {
            None
        } else {
            Some(&mut self.draft)
        }
    }
    pub fn pending(&self) -> Option<u64> {
        self.pending
    }
    pub(super) fn begin(
        &mut self,
        token: u64,
        settings: Result<Value, String>,
    ) -> Result<Value, String> {
        if self.pending.is_some() || self.saved.is_some() {
            return Err("This profile is already being saved or has been saved.".into());
        }
        match settings {
            Ok(settings) => {
                self.expected_uuid = settings.entry("connection").map(|p| text(p, "uuid"));
                self.pending = Some(token);
                self.cancelled = false;
                self.status = None;
                Ok(settings)
            }
            Err(reason) => {
                self.status = Some(reason.clone());
                Err(reason)
            }
        }
    }
    /// Success clears credentials; definite failure retains every draft byte.
    /// An uncertain write prevents another submission until the form is reset
    /// after the controller refreshes saved profiles and resolves the outcome.
    pub fn complete(&mut self, token: u64, result: CreationResult) -> bool {
        if self.pending != Some(token) {
            return false;
        }
        match result {
            CreationResult::Saved { path, uuid }
                if saved_path_valid(&path)
                    && uuid_valid(&uuid)
                    && self.expected_uuid.as_deref() == Some(uuid.as_str()) =>
            {
                self.pending = None;
                self.expected_uuid = None;
                self.status = self.cancelled.then(|| "The profile was saved before cancellation. It remains in saved profiles; it has not been started.".into());
                self.saved = Some((path, uuid));
                self.draft.clear_secrets();
            }
            CreationResult::Failed(reason) => {
                self.pending = None;
                self.expected_uuid = None;
                self.status = if self.cancelled { None } else { Some(reason) };
            }
            CreationResult::Saved { .. } | CreationResult::Uncertain => {
                self.status = Some(
                    "The save result is uncertain. Refresh saved profiles before trying again."
                        .into(),
                );
            }
        }
        true
    }
    /// Closing removes credentials. Keep the form until the worker acknowledges
    /// cancellation: a late saved identity is partial success, not rollback.
    pub fn cancel(&mut self) {
        self.draft.clear_secrets();
        self.cancelled = true;
        self.status = self.pending.map(|_| "Cancellation requested. A profile already saved by NetworkManager will remain in saved profiles.".into());
    }
}
/// Text fields retain malformed or unfinished input until submission. Numeric
/// parsing and comma/newline list handling belong here, never in the painter.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WireGuardTextDraft {
    pub name: String,
    pub interface: String,
    pub private_key: Secret,
    pub addresses: String,
    pub dns: String,
    pub listen_port: String,
    pub mtu: String,
    pub peers: Vec<PeerTextDraft>,
}
impl Default for WireGuardTextDraft {
    fn default() -> Self {
        Self {
            name: "WireGuard".into(),
            interface: "wg0".into(),
            private_key: Secret::default(),
            addresses: String::new(),
            dns: String::new(),
            listen_port: String::new(),
            mtu: String::new(),
            peers: vec![PeerTextDraft::default()],
        }
    }
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PeerTextDraft {
    pub public_key: String,
    pub preshared_key: Secret,
    pub endpoint: String,
    pub allowed_ips: String,
    pub persistent_keepalive: String,
}
fn field_list(source: &str) -> Vec<String> {
    source
        .split([',', '\n'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}
impl CreationDraft for WireGuardTextDraft {
    fn clear_secrets(&mut self) {
        self.private_key.0.clear();
        for peer in &mut self.peers {
            peer.preshared_key.0.clear();
        }
    }
}
impl WireGuardTextDraft {
    pub fn parse(&self) -> Result<WireGuardDraft, String> {
        let number = |text: &str| {
            if text.trim().is_empty() {
                Ok(0)
            } else {
                text.trim()
                    .parse::<u32>()
                    .map_err(|_| "Enter a whole number for the port, keepalive or MTU.".to_owned())
            }
        };
        let short = |text: &str| {
            u16::try_from(number(text)?)
                .map_err(|_| "The port or keepalive must be between 0 and 65535.".to_owned())
        };
        let draft = WireGuardDraft {
            name: self.name.clone(),
            interface: self.interface.clone(),
            private_key: self.private_key.clone(),
            addresses: field_list(&self.addresses),
            dns: field_list(&self.dns),
            listen_port: short(&self.listen_port)?,
            mtu: number(&self.mtu)?,
            peers: self
                .peers
                .iter()
                .map(|peer| {
                    Ok(PeerDraft {
                        public_key: peer.public_key.clone(),
                        preshared_key: peer.preshared_key.clone(),
                        endpoint: peer.endpoint.clone(),
                        allowed_ips: field_list(&peer.allowed_ips),
                        persistent_keepalive: short(&peer.persistent_keepalive)?,
                    })
                })
                .collect::<Result<_, String>>()?,
        };
        draft.validate()?;
        Ok(draft)
    }
}
impl From<WireGuardDraft> for WireGuardTextDraft {
    fn from(d: WireGuardDraft) -> Self {
        Self {
            name: d.name,
            interface: d.interface,
            private_key: d.private_key,
            addresses: d.addresses.join(", "),
            dns: d.dns.join(", "),
            listen_port: d.listen_port.to_string(),
            mtu: d.mtu.to_string(),
            peers: d
                .peers
                .into_iter()
                .map(|p| PeerTextDraft {
                    public_key: p.public_key,
                    preshared_key: p.preshared_key,
                    endpoint: p.endpoint,
                    allowed_ips: p.allowed_ips.join(", "),
                    persistent_keepalive: p.persistent_keepalive.to_string(),
                })
                .collect(),
        }
    }
}
impl Form<WireGuardTextDraft> {
    pub fn submit(&mut self, token: u64, uuid: &str) -> Result<Value, String> {
        self.begin(token, self.draft.parse().and_then(|d| d.settings(uuid)))
    }
    pub fn add_peer(&mut self) -> bool {
        let Some(draft) = self.edit() else {
            return false;
        };
        draft.peers.push(PeerTextDraft::default());
        true
    }
    pub fn remove_peer(&mut self, index: usize) -> bool {
        let Some(draft) = self.edit() else {
            return false;
        };
        if index >= draft.peers.len() {
            return false;
        }
        draft.peers.remove(index);
        true
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WireGuardFileError {
    /// The source could not be read, or a retained line is not UTF-8.
    Unreadable,
    /// Only fixed product text belongs here, never file content.
    Invalid(String),
}

/// Streams wg-quick subset; refuses unknown options, hooks, Table, and SaveConfig, and never echoes
/// file content or credentials.
pub fn import_wireguard(
    name: &str,
    interface: &str,
    mut source: impl std::io::BufRead,
) -> Result<WireGuardDraft, WireGuardFileError> {
    let mut parser = WireGuardImport::new(name, interface);
    let mut line = Vec::new();
    let mut comment = false;
    loop {
        let chunk = match source.fill_buf() {
            Ok(chunk) => chunk,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return Err(WireGuardFileError::Unreadable),
        };
        if chunk.is_empty() {
            parser.line(&line)?;
            break;
        }
        let end = chunk.iter().position(|b| *b == b'\n');
        let part = &chunk[..end.unwrap_or(chunk.len())];
        if part.contains(&0) {
            return Err(WireGuardFileError::Invalid(
                "Choose a WireGuard file without NUL bytes.".into(),
            ));
        }
        if !comment {
            let kept = part.iter().position(|b| *b == b'#');
            comment = kept.is_some();
            let kept = &part[..kept.unwrap_or(part.len())];
            line.try_reserve(kept.len()).map_err(|_| {
                WireGuardFileError::Invalid(
                    "There is not enough memory to read this WireGuard file.".into(),
                )
            })?;
            line.extend_from_slice(kept);
        }
        let used = part.len() + usize::from(end.is_some());
        source.consume(used);
        if end.is_some() {
            parser.line(&line)?;
            line.clear();
            comment = false;
        }
    }
    parser.finish().map_err(WireGuardFileError::Invalid)
}

struct WireGuardImport {
    draft: WireGuardDraft,
    section: Option<bool>,
    seen: BTreeSet<String>,
    had_interface: bool,
}
impl WireGuardImport {
    fn new(name: &str, interface: &str) -> Self {
        Self {
            draft: WireGuardDraft {
                name: name.into(),
                interface: interface.into(),
                ..Default::default()
            },
            section: None,
            seen: BTreeSet::new(),
            had_interface: false,
        }
    }
    /// One line with its comment already removed.
    fn line(&mut self, line: &[u8]) -> Result<(), WireGuardFileError> {
        let line = std::str::from_utf8(line).map_err(|_| WireGuardFileError::Unreadable)?;
        self.text(line.trim()).map_err(WireGuardFileError::Invalid)
    }
    fn text(&mut self, line: &str) -> Result<(), String> {
        let draft = &mut self.draft;
        if line.is_empty() {
            return Ok(());
        }
        if line == "[Interface]" || line == "[Peer]" {
            let is_interface = line == "[Interface]";
            if (is_interface && (self.had_interface || !draft.peers.is_empty()))
                || (!is_interface && !self.had_interface)
            {
                return Err(
                    "The WireGuard file must have one Interface section before its peers.".into(),
                );
            }
            if is_interface {
                self.had_interface = true;
            } else {
                draft.peers.push(PeerDraft::default());
            }
            self.section = Some(is_interface);
            self.seen.clear();
            return Ok(());
        }
        let Some((key, value)) = line.split_once('=') else {
            return Err("The WireGuard file contains an unsupported or malformed line.".into());
        };
        let (key, value) = (key.trim(), value.trim());
        let Some(is_interface) = self.section else {
            return Err("The WireGuard file must begin with an Interface section.".into());
        };
        if value.is_empty() {
            return Err("The WireGuard file contains an empty option.".into());
        }
        if !self.seen.insert(key.to_owned()) && !(is_interface && matches!(key, "Address" | "DNS"))
        {
            return Err("The WireGuard file repeats an option that may only appear once.".into());
        }
        let numeric =
            || "The WireGuard file contains an invalid port, keepalive or MTU.".to_owned();
        let csv = || value.split(',').map(|s| s.trim().into());
        if is_interface {
            match key {
                "PrivateKey" => draft.private_key = Secret(value.into()),
                "Address" => draft.addresses.extend(csv()),
                "DNS" => draft.dns.extend(csv()),
                "ListenPort" => draft.listen_port = value.parse().map_err(|_| numeric())?,
                "MTU" => draft.mtu = value.parse().map_err(|_| numeric())?,
                "Table" if value == "auto" => {},
                _ => return Err("This WireGuard importer supports addresses, IP DNS servers, keys, peers, ports, MTU and Table=auto; scripts and other options are not supported.".into()),
            }
        } else {
            let peer = draft.peers.last_mut().expect("peer section");
            match key {
                "PublicKey" => peer.public_key = value.into(),
                "PresharedKey" => peer.preshared_key = Secret(value.into()),
                "Endpoint" => peer.endpoint = value.into(),
                "AllowedIPs" => peer.allowed_ips = csv().collect(),
                "PersistentKeepalive" => {
                    peer.persistent_keepalive = value.parse().map_err(|_| numeric())?
                }
                _ => {
                    return Err(
                        "The WireGuard peer contains an option this importer does not support."
                            .into(),
                    )
                }
            }
        }
        Ok(())
    }
    fn finish(self) -> Result<WireGuardDraft, String> {
        self.draft.validate()?;
        Ok(self.draft)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TunnelKind {
    Vpn,
    WireGuard,
}
impl TunnelKind {
    fn nm_type(self) -> &'static str {
        match self {
            Self::Vpn => "vpn",
            Self::WireGuard => "wireguard",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TunnelIdentity {
    pub connection: String,
    pub uuid: String,
    pub kind: TunnelKind,
}

pub(super) fn uuid_valid(uuid: &str) -> bool {
    dbus_util::uuid_valid(uuid)
}

pub(super) fn saved_path_valid(path: &str) -> bool {
    dbus_util::numbered_path(path, "/org/freedesktop/NetworkManager/Settings/")
}

impl TunnelIdentity {
    pub fn verify(&self, current: &Value) -> Result<(), String> {
        let Some(connection) = current.entry("connection") else {
            return Err("That tunnel is no longer stored. Refresh the network list.".into());
        };
        if !saved_path_valid(&self.connection)
            || !uuid_valid(&self.uuid)
            || text(connection, "uuid") != self.uuid
            || text(connection, "type") != self.kind.nm_type()
        {
            return Err(
                "That saved tunnel changed. Refresh the network list before trying again.".into(),
            );
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "vpn_tests.rs"]
mod tests;
