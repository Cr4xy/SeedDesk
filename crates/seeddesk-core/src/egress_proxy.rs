//! Pure-`std` HTTP `CONNECT` domain-allowlist egress proxy, anti-DNS-rebinding
//! validator, `SO_PEERCRED` Unix-socket server, and in-sandbox loopback-to-Unix
//! bridge.
//!
//! Sandboxed workloads run inside a private network namespace (`bwrap
//! --unshare-net`) where direct network egress fails with `ENETUNREACH`. The
//! only network path out is a single bind-mounted Unix domain socket owned by
//! [`HostEgressServer`] on the host:
//!
//! 1. Inside the sandbox, [`run_loopback_bridge`] (or [`maybe_run_bridge_cli`])
//!    binds `127.0.0.1:0` in the sandbox's private loopback namespace, forwards
//!    every accepted TCP stream over the Unix domain socket, and spawns the
//!    sandboxed program with standard proxy environment variables pointing at
//!    that loopback port.
//! 2. Outside the sandbox, [`HostEgressServer`] verifies `SO_PEERCRED` same-UID
//!    ownership, strictly parses each HTTP `CONNECT` request, evaluates
//!    [`DomainEgressPolicy`] (`Allow`, `SilentDeny`, `DenyAndAlarm`), resolves
//!    DNS once on the host with anti-DNS-rebinding checks across every returned
//!    IP, refuses any answer naming this computer or one of its own networks
//!    ([`local_networks`], read afresh for every request) or whose route is
//!    not the route the internet takes ([`kernel_route`]), dials the validated
//!    [`SocketAddr`] directly, and relays bytes
//!    bidirectionally with half-close (`Shutdown::Write`) propagation.

use std::{
    collections::{BTreeSet, HashMap, VecDeque},
    ffi::{OsStr, OsString},
    fs,
    io::{self, Read, Write},
    net::{
        IpAddr, Ipv4Addr, Ipv6Addr, Shutdown, SocketAddr, TcpListener, TcpStream, ToSocketAddrs,
    },
    os::{
        fd::{AsFd, AsRawFd, FromRawFd, OwnedFd, RawFd},
        unix::{
            ffi::OsStrExt,
            fs::{FileTypeExt, MetadataExt, PermissionsExt},
            net::{UnixListener, UnixStream},
            process::{CommandExt, ExitStatusExt},
        },
    },
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicBool, AtomicI32, AtomicU64, AtomicUsize, Ordering},
        Arc, Mutex,
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use anyhow::{anyhow, bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};

pub const DEFAULT_ALLOWED_PORT: u16 = 443;

pub const MAX_CONCURRENT_CONNECTIONS: usize = 64;

pub const MAX_CONNECT_HEADER_BYTES: usize = 8 * 1024;

pub const MAX_PLAIN_HTTP_HEADER_BYTES: usize = 64 * 1024;

pub const HEADER_IO_TIMEOUT: Duration = Duration::from_secs(10);

pub const UPSTREAM_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Linux `sockaddr_un.sun_path` is 108 bytes including the trailing NUL byte.
pub const MAX_UNIX_SOCKET_PATH_BYTES: usize = 107;

const RELAY_BUFFER_BYTES: usize = 16 * 1024;
const MAX_DIAGNOSTIC_FIELD_BYTES: usize = 256;
const MAX_RETAINED_EVENTS: usize = 256;

const HTTP_200_ESTABLISHED: &[u8] = b"HTTP/1.1 200 Connection Established\r\n\r\n";
const HTTP_403_FORBIDDEN: &[u8] =
    b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
const HTTP_502_BAD_GATEWAY: &[u8] =
    b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
const HTTP_503_UNAVAILABLE: &[u8] =
    b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum EgressDecision {
    Allow,
    /// Host is known harmless telemetry/background noise: blocked with
    /// `403 Forbidden` and logged without raising a security alarm.
    SilentDeny,
    /// Blocked with 403 Forbidden, logged, and alarmed for unknown hosts, raw IP literals,
    /// disallowed ports, non-CONNECT methods, malformed requests, or non-public DNS.
    DenyAndAlarm {
        reason: String,
    },
}

/// Content-free record of a single proxy policy evaluation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EgressCoreEvent {
    pub method: String,
    pub target: String,
    pub host: Option<String>,
    pub port: Option<u16>,
    pub decision: EgressDecision,
    pub observed_unix_ms: u64,
}

/// Callback invoked synchronously by [`HostEgressServer`] for every evaluated
/// request before its HTTP response is sent.
pub type EgressEventCallback = Arc<dyn Fn(EgressCoreEvent) + Send + Sync>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlainHttpRequest {
    pub method: String,
    pub target: String,
    pub version: String,
    pub headers: Vec<(String, String)>,
    pub leftover: Vec<u8>,
}

pub struct PlainHttpContext<'a> {
    shared: &'a ServerShared,
    cancel: &'a ConnectionCancel,
}

impl<'a> PlainHttpContext<'a> {
    pub fn cancel(&self) -> &'a ConnectionCancel {
        self.cancel
    }

    pub fn record_event(&self, event: EgressCoreEvent) {
        self.shared.record_event(event);
    }

    /// Resolve `host_lower:port` through the enclosing server's resolver,
    /// anti-DNS-rebinding, own-network, and kernel-route checks.
    pub fn resolve_upstream(&self, host_lower: &str, port: u16) -> UpstreamResolveOutcome {
        resolve_validated_upstream_with(
            &self.shared.upstream,
            &self.shared.local_networks,
            &self.shared.routes,
            host_lower,
            port,
            self.cancel,
        )
    }
}

/// Invoked for non-CONNECT requests; stream arrives with HEADER_IO_TIMEOUT on reads and writes.
pub type PlainHttpHandler =
    Arc<dyn Fn(PlainHttpRequest, UnixStream, &PlainHttpContext<'_>) + Send + Sync>;

/// Result of resolving an upstream host and verifying every returned address
/// against non-public ranges, this computer's own networks, and kernel routes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpstreamResolveOutcome {
    Resolved(Vec<SocketAddr>),
    DnsRebindingBlocked(IpAddr),
    OwnNetworkBlocked(IpAddr),
    LocalNetworksUnreadable(String),
    ResolveFailed,
    Cancelled,
}

pub type EgressResolver = Arc<dyn Fn(&str, u16) -> io::Result<Vec<SocketAddr>> + Send + Sync>;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EgressServerStats {
    pub allowed: u64,
    pub silent_denied: u64,
    pub alarmed: u64,
    pub active_connections: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DomainEgressPolicy {
    allow: BTreeSet<String>,
    silent_deny: BTreeSet<String>,
    allowed_ports: BTreeSet<u16>,
    /// Admit every valid host name on every port: what is refused then is
    /// decided by the addresses a name resolves to alone.
    any_public_host: bool,
}

impl DomainEgressPolicy {
    /// Constructs a fail-closed policy validating hostnames via validate_hostname (rejecting IP
    /// literals), normalizing to ASCII lowercase, and defaulting permitted ports to {443}.
    pub fn new(
        allow: impl IntoIterator<Item = String>,
        silent_deny: impl IntoIterator<Item = String>,
    ) -> Result<Self> {
        let mut normalized_allow = BTreeSet::new();
        for host in allow {
            validate_hostname(&host)
                .map_err(|reason| anyhow!("invalid allowlisted hostname {host:?}: {reason}"))?;
            normalized_allow.insert(host.to_ascii_lowercase());
        }
        let mut normalized_silent_deny = BTreeSet::new();
        for host in silent_deny {
            validate_hostname(&host)
                .map_err(|reason| anyhow!("invalid silent-deny hostname {host:?}: {reason}"))?;
            normalized_silent_deny.insert(host.to_ascii_lowercase());
        }
        Ok(Self {
            allow: normalized_allow,
            silent_deny: normalized_silent_deny,
            allowed_ports: BTreeSet::from([DEFAULT_ALLOWED_PORT]),
            any_public_host: false,
        })
    }

    /// Admits any valid hostname on any port while still blocking IP literals and any DNS answer
    /// containing non-public, local_networks, or non-internet kernel_route addresses.
    pub fn any_public_host() -> Self {
        Self {
            allow: BTreeSet::new(),
            silent_deny: BTreeSet::new(),
            allowed_ports: BTreeSet::new(),
            any_public_host: true,
        }
    }

    pub fn admits_any_public_host(&self) -> bool {
        self.any_public_host
    }

    pub fn allow_only(domains: impl IntoIterator<Item = String>) -> Result<Self> {
        Self::new(domains, std::iter::empty())
    }

    pub fn with_allowed_port(mut self, port: u16) -> Result<Self> {
        ensure!(port != 0, "port 0 is not allowed");
        ensure!(
            !self.any_public_host,
            "a policy admitting any public host admits every port"
        );
        self.allowed_ports = BTreeSet::from([port]);
        Ok(self)
    }

    pub fn with_allowed_ports(mut self, ports: impl IntoIterator<Item = u16>) -> Result<Self> {
        ensure!(
            !self.any_public_host,
            "a policy admitting any public host admits every port"
        );
        let mut allowed_ports = BTreeSet::new();
        for port in ports {
            ensure!(port != 0, "port 0 is not allowed");
            allowed_ports.insert(port);
        }
        ensure!(
            !allowed_ports.is_empty(),
            "at least one allowed port is required"
        );
        self.allowed_ports = allowed_ports;
        Ok(self)
    }

    pub fn evaluate_request_line(
        &self,
        method: &str,
        target: &str,
        version: &str,
    ) -> (Option<String>, Option<u16>, EgressDecision) {
        if version != "HTTP/1.1" && version != "HTTP/1.0" {
            return (
                None,
                None,
                EgressDecision::DenyAndAlarm {
                    reason: format!(
                        "unsupported HTTP version {}",
                        sanitize_diagnostic_field(version)
                    ),
                },
            );
        }
        if method != "CONNECT" {
            return (
                None,
                None,
                EgressDecision::DenyAndAlarm {
                    reason: format!(
                        "non-CONNECT HTTP method {} is not allowed",
                        sanitize_diagnostic_field(method)
                    ),
                },
            );
        }
        self.evaluate_connect(target)
    }

    pub fn evaluate_connect(
        &self,
        authority: &str,
    ) -> (Option<String>, Option<u16>, EgressDecision) {
        match parse_connect_authority(authority) {
            Ok((host_lower, port)) => {
                let decision = self.evaluate_host_port(&host_lower, port);
                (Some(host_lower), Some(port), decision)
            }
            Err(reason) => (None, None, EgressDecision::DenyAndAlarm { reason }),
        }
    }

    pub fn evaluate_host_port(&self, host: &str, port: u16) -> EgressDecision {
        if let Err(reason) = validate_hostname(host) {
            return EgressDecision::DenyAndAlarm { reason };
        }
        let host_lower = host.to_ascii_lowercase();
        if self.any_public_host {
            return EgressDecision::Allow;
        }
        if !self.allowed_ports.contains(&port) {
            let reason = if self.allowed_ports.len() == 1 {
                let only_port = *self.allowed_ports.iter().next().expect("non-empty ports");
                format!("port {port} is not allowed; only port {only_port} is permitted")
            } else {
                let ports = self
                    .allowed_ports
                    .iter()
                    .map(u16::to_string)
                    .collect::<Vec<_>>()
                    .join(", ");
                format!("port {port} is not allowed; only ports {ports} are permitted")
            };
            return EgressDecision::DenyAndAlarm { reason };
        }
        if self.allow.contains(&host_lower) {
            EgressDecision::Allow
        } else if self.silent_deny.contains(&host_lower) {
            EgressDecision::SilentDeny
        } else {
            EgressDecision::DenyAndAlarm {
                reason: format!("host {host_lower} is not in allowlist"),
            }
        }
    }

    pub fn allowed_hosts(&self) -> &BTreeSet<String> {
        &self.allow
    }

    pub fn silent_deny_hosts(&self) -> &BTreeSet<String> {
        &self.silent_deny
    }

    pub fn allowed_ports(&self) -> &BTreeSet<u16> {
        &self.allowed_ports
    }
}

/// Returns true only if ip is globally routable public unicast, rejecting
/// private/CGNAT/link-local/documentation/multicast/reserved ranges, Teredo/6to4/NAT64 tunnels, and
/// non-public IPv4-mapped IPv6.
pub fn is_globally_routable_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_globally_routable_ipv4(v4),
        IpAddr::V6(v6) => is_globally_routable_ipv6(v6),
    }
}

fn is_globally_routable_ipv4(v4: Ipv4Addr) -> bool {
    let [a, b, c, _d] = v4.octets();
    // 0.0.0.0/8 ("this network" / unspecified)
    if a == 0 {
        return false;
    }
    // 10.0.0.0/8 (RFC 1918 private)
    if a == 10 {
        return false;
    }
    // 100.64.0.0/10 (RFC 6598 Shared Address Space / CGNAT)
    if a == 100 && (64..=127).contains(&b) {
        return false;
    }
    // 127.0.0.0/8 (loopback)
    if a == 127 {
        return false;
    }
    // 169.254.0.0/16 (RFC 3927 link-local, including cloud metadata endpoints)
    if a == 169 && b == 254 {
        return false;
    }
    // 172.16.0.0/12 (RFC 1918 private)
    if a == 172 && (16..=31).contains(&b) {
        return false;
    }
    // 192.0.0.0/24 (IETF protocol assignments)
    if a == 192 && b == 0 && c == 0 {
        return false;
    }
    // 192.0.2.0/24 (RFC 5737 TEST-NET-1 documentation)
    if a == 192 && b == 0 && c == 2 {
        return false;
    }
    // 192.88.99.0/24 (deprecated 6to4 relay anycast)
    if a == 192 && b == 88 && c == 99 {
        return false;
    }
    // 192.168.0.0/16 (RFC 1918 private)
    if a == 192 && b == 168 {
        return false;
    }
    // 198.18.0.0/15 (RFC 2544 benchmarking)
    if a == 198 && (b == 18 || b == 19) {
        return false;
    }
    // 198.51.100.0/24 (RFC 5737 TEST-NET-2 documentation)
    if a == 198 && b == 51 && c == 100 {
        return false;
    }
    // 203.0.113.0/24 (RFC 5737 TEST-NET-3 documentation)
    if a == 203 && b == 0 && c == 113 {
        return false;
    }
    // 224.0.0.0/4 (multicast) and 240.0.0.0/4 (reserved + 255.255.255.255 broadcast)
    if a >= 224 {
        return false;
    }
    true
}

fn is_globally_routable_ipv6(v6: Ipv6Addr) -> bool {
    if let Some(mapped_v4) = v6.to_ipv4_mapped() {
        return is_globally_routable_ipv4(mapped_v4);
    }

    let s = v6.segments();
    // Only Global Unicast (2000::/3) is globally routable, rejecting ::/128, ::1, ::/96, NAT64
    // (64:ff9b::/96, 64:ff9b:1::/48), discard (100::/64), ULA (fc00::/7), link-local (fe80::/10),
    // site-local, and multicast.
    if (s[0] & 0xe000) != 0x2000 {
        return false;
    }

    // Reject special-purpose subranges carved out of `2000::/3`:
    // - `2001::/32`: Teredo tunneling (can encapsulate private IPv4)
    if s[0] == 0x2001 && s[1] == 0x0000 {
        return false;
    }
    // - `2001:2::/48`: RFC 5180 benchmarking
    if s[0] == 0x2001 && s[1] == 0x0002 && s[2] == 0x0000 {
        return false;
    }
    // - `2001:10::/28` (ORCHID) and `2001:20::/28` (ORCHIDv2)
    if s[0] == 0x2001 && ((s[1] & 0xfff0) == 0x0010 || (s[1] & 0xfff0) == 0x0020) {
        return false;
    }
    // - `2001:db8::/32`: RFC 3849 documentation
    if s[0] == 0x2001 && s[1] == 0x0db8 {
        return false;
    }
    // - `2002::/16`: 6to4 (can embed private IPv4)
    if s[0] == 0x2002 {
        return false;
    }
    // - `3fff::/20`: RFC 9637 documentation
    if s[0] == 0x3fff && (s[1] & 0xf000) == 0x0000 {
        return false;
    }

    true
}

fn validate_resolved_addrs(addrs: Vec<SocketAddr>) -> std::result::Result<Vec<SocketAddr>, IpAddr> {
    for addr in &addrs {
        if !is_globally_routable_ip(addr.ip()) {
            return Err(addr.ip());
        }
    }
    Ok(addrs)
}

/// An interface address/prefix (or point-to-point peer) on this host. Needed beyond
/// is_globally_routable_ip because directly connected public IPv4, global IPv6, VPN, or container
/// interfaces can still use public addresses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LocalNetwork {
    address: IpAddr,
    prefix_len: u8,
}

impl LocalNetwork {
    pub fn new(address: IpAddr, prefix_len: u8) -> Self {
        let address = canonical_ip(address);
        let width = if address.is_ipv4() { 32 } else { 128 };
        Self {
            address,
            prefix_len: prefix_len.min(width),
        }
    }

    pub fn address(&self) -> IpAddr {
        self.address
    }

    pub fn prefix_len(&self) -> u8 {
        self.prefix_len
    }

    pub fn contains(&self, ip: IpAddr) -> bool {
        match (self.address, canonical_ip(ip)) {
            (IpAddr::V4(network), IpAddr::V4(ip)) => {
                let mask = u32::MAX
                    .checked_shl(32 - u32::from(self.prefix_len))
                    .unwrap_or(0);
                u32::from(network) & mask == u32::from(ip) & mask
            }
            (IpAddr::V6(network), IpAddr::V6(ip)) => {
                let mask = u128::MAX
                    .checked_shl(128 - u32::from(self.prefix_len))
                    .unwrap_or(0);
                u128::from(network) & mask == u128::from(ip) & mask
            }
            _ => false,
        }
    }
}

fn canonical_ip(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(ip, IpAddr::V4),
        IpAddr::V4(_) => ip,
    }
}

pub type LocalNetworksReader = Arc<dyn Fn() -> io::Result<Vec<LocalNetwork>> + Send + Sync>;

/// Enumerates every interface (up or down, IPv4/IPv6) with its prefix and every point-to-point peer
/// via getifaddrs; read afresh per call because host networks change dynamically.
pub fn local_networks() -> io::Result<Vec<LocalNetwork>> {
    let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: getifaddrs initializes `head` on success; the list stays alive
    // until freeifaddrs below, and every sockaddr is checked for null and its
    // family before it is read as that family's structure.
    if unsafe { libc::getifaddrs(&mut head) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let mut networks = Vec::new();
    let mut current = head;
    while !current.is_null() {
        // SAFETY: `current` is a member of the live getifaddrs list.
        let interface = unsafe { &*current };
        current = interface.ifa_next;
        // SAFETY: the pointers belong to this live entry and are checked for null.
        let Some(address) = (unsafe { sockaddr_ip(interface.ifa_addr) }) else {
            continue;
        };
        let width = if address.is_ipv4() { 32 } else { 128 };
        // SAFETY: as above.
        let prefix_len = unsafe { sockaddr_ip(interface.ifa_netmask) }
            .filter(|mask| mask.is_ipv4() == address.is_ipv4())
            .map_or(width, |mask| match mask {
                IpAddr::V4(mask) => u32::from(mask).leading_ones() as u8,
                IpAddr::V6(mask) => u128::from(mask).leading_ones() as u8,
            });
        networks.push(LocalNetwork::new(address, prefix_len));
        if interface.ifa_flags & libc::IFF_POINTOPOINT as libc::c_uint != 0 {
            // SAFETY: on a point-to-point interface the union holds the peer's address.
            if let Some(peer) = unsafe { sockaddr_ip(interface.ifa_ifu) } {
                let width = if peer.is_ipv4() { 32 } else { 128 };
                networks.push(LocalNetwork::new(peer, width));
            }
        }
    }
    // SAFETY: `head` is exactly the allocation getifaddrs returned.
    unsafe { libc::freeifaddrs(head) };
    Ok(networks)
}

/// The IP address in `address`, when it is an IPv4 or IPv6 socket address.
///
/// # Safety
///
/// `address` is null or points to a valid `sockaddr` whose family matches
/// the structure behind it, as `getifaddrs` hands them out.
unsafe fn sockaddr_ip(address: *const libc::sockaddr) -> Option<IpAddr> {
    if address.is_null() {
        return None;
    }
    // SAFETY: the caller guarantees a valid sockaddr of its own family.
    unsafe {
        match i32::from((*address).sa_family) {
            libc::AF_INET => {
                let v4 = &*address.cast::<libc::sockaddr_in>();
                Some(IpAddr::V4(Ipv4Addr::from(v4.sin_addr.s_addr.to_ne_bytes())))
            }
            libc::AF_INET6 => {
                let v6 = &*address.cast::<libc::sockaddr_in6>();
                Some(IpAddr::V6(Ipv6Addr::from(v6.sin6_addr.s6_addr)))
            }
            _ => None,
        }
    }
}

/// Refuse the whole answer when any resolved address is one of this
/// computer's own or lies inside one of its networks; answers that address.
fn refuse_own_networks(
    addrs: &[SocketAddr],
    networks: &[LocalNetwork],
) -> std::result::Result<(), IpAddr> {
    for addr in addrs {
        if networks.iter().any(|network| network.contains(addr.ip())) {
            return Err(addr.ip());
        }
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RouteAnswer {
    /// No route, or an unreachable, prohibit or blackhole route: a connection
    /// to the destination fails at once.
    Unreachable,
    Route(KernelRoute),
}

/// One routing table entry, as `ip route get fibmatch` shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KernelRoute {
    /// The route's type (`rtm_type`): `RTN_UNICAST`, `RTN_LOCAL`, ...
    pub kind: u8,
    pub table: u32,
    /// Its destination prefix length: 0 for a default route.
    pub prefix_len: u8,
    pub hops: Vec<NextHop>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NextHop {
    /// Out of `interface`, through `gateway` or on-link without one.
    Via {
        interface: u32,
        gateway: Option<IpAddr>,
    },
    /// A nexthop object the kernel names by its id only.
    Object(u32),
}

pub type RouteReader = Arc<dyn Fn(IpAddr, u16) -> io::Result<RouteAnswer> + Send + Sync>;

/// RFC 5737/3849 doc IPs used to probe the host's default internet route.
const INTERNET_REFERENCE_V4: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 1);
const INTERNET_REFERENCE_V6: Ipv6Addr = Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 1);

// From `linux/rtnetlink.h`, where `libc` does not carry them on every target.
const RTM_F_FIB_MATCH: u32 = 0x2000;
const RTA_VIA: u16 = 18;
const RTA_IP_PROTO: u16 = 27;
const RTA_DPORT: u16 = 29;
const RTA_NH_ID: u16 = 30;

const NETLINK_HEADER_BYTES: usize = 16;
const RTMSG_BYTES: usize = 12;
const RTNEXTHOP_BYTES: usize = 8;
const ROUTE_REPLY_BYTES: usize = 8 * 1024;

fn netlink_align(length: usize) -> usize {
    (length + 3) & !3
}

fn push_route_attribute(message: &mut Vec<u8>, kind: u16, value: &[u8]) {
    let length = u16::try_from(4 + value.len()).expect("a route attribute fits its length");
    message.extend_from_slice(&length.to_ne_bytes());
    message.extend_from_slice(&kind.to_ne_bytes());
    message.extend_from_slice(value);
    message.resize(netlink_align(message.len()), 0);
}

fn ip_octets(ip: IpAddr) -> Vec<u8> {
    match ip {
        IpAddr::V4(v4) => v4.octets().to_vec(),
        IpAddr::V6(v6) => v6.octets().to_vec(),
    }
}

/// Builds an RTM_GETROUTE request with RTM_F_FIB_MATCH for a TCP destination; intentionally omits
/// uid and fwmark so kernel policy routing matches the calling process.
fn route_request(destination: IpAddr, port: u16, sequence: u32) -> Vec<u8> {
    let destination = canonical_ip(destination);
    let (family, width) = match destination {
        IpAddr::V4(_) => (libc::AF_INET, 32_u8),
        IpAddr::V6(_) => (libc::AF_INET6, 128_u8),
    };
    let mut message = vec![0_u8; NETLINK_HEADER_BYTES];
    message[4..6].copy_from_slice(&libc::RTM_GETROUTE.to_ne_bytes());
    message[6..8].copy_from_slice(&(libc::NLM_F_REQUEST as u16).to_ne_bytes());
    message[8..12].copy_from_slice(&sequence.to_ne_bytes());
    // rtmsg: family, destination length, source length, tos, table,
    // protocol, scope, type, flags.
    message.extend_from_slice(&[family as u8, width, 0, 0, 0, 0, 0, 0]);
    message.extend_from_slice(&RTM_F_FIB_MATCH.to_ne_bytes());
    push_route_attribute(&mut message, libc::RTA_DST, &ip_octets(destination));
    push_route_attribute(&mut message, RTA_IP_PROTO, &[libc::IPPROTO_TCP as u8]);
    push_route_attribute(&mut message, RTA_DPORT, &port.to_be_bytes());
    let length = u32::try_from(message.len()).expect("a route request fits its length");
    message[0..4].copy_from_slice(&length.to_ne_bytes());
    message
}

fn route_attributes(mut bytes: &[u8]) -> Option<Vec<(u16, &[u8])>> {
    let mut attributes = Vec::new();
    while bytes.len() >= 4 {
        let length = usize::from(u16::from_ne_bytes([bytes[0], bytes[1]]));
        // The type's top bits flag nesting and byte order, not the type.
        let kind = u16::from_ne_bytes([bytes[2], bytes[3]]) & 0x3fff;
        if length < 4 || length > bytes.len() {
            return None;
        }
        attributes.push((kind, &bytes[4..length]));
        bytes = &bytes[netlink_align(length).min(bytes.len())..];
    }
    Some(attributes)
}

fn route_u32(value: &[u8]) -> Option<u32> {
    Some(u32::from_ne_bytes(value.get(..4)?.try_into().ok()?))
}

fn route_ip(value: &[u8]) -> Option<IpAddr> {
    match value.len() {
        4 => Some(IpAddr::V4(Ipv4Addr::from(<[u8; 4]>::try_from(value).ok()?))),
        16 => Some(IpAddr::V6(Ipv6Addr::from(
            <[u8; 16]>::try_from(value).ok()?,
        ))),
        _ => None,
    }
}

/// The gateway in `RTA_GATEWAY` or `RTA_VIA` (`struct rtvia`: a family,
/// then the address) among `attributes`.
fn route_gateway(attributes: &[(u16, &[u8])]) -> Option<Option<IpAddr>> {
    let mut gateway = None;
    for (kind, value) in attributes {
        match *kind {
            libc::RTA_GATEWAY => gateway = Some(route_ip(value)?),
            RTA_VIA => gateway = Some(route_ip(value.get(2..)?)?),
            _ => {}
        }
    }
    Some(gateway)
}

/// The nexthops in an `RTA_MULTIPATH` value: `struct rtnexthop` records,
/// each followed by its own attributes.
fn multipath_hops(mut bytes: &[u8]) -> Option<Vec<NextHop>> {
    let mut hops = Vec::new();
    while bytes.len() >= RTNEXTHOP_BYTES {
        let length = usize::from(u16::from_ne_bytes([bytes[0], bytes[1]]));
        if length < RTNEXTHOP_BYTES || length > bytes.len() {
            return None;
        }
        let interface = route_u32(&bytes[4..8])?;
        let nested = route_attributes(&bytes[RTNEXTHOP_BYTES..length])?;
        hops.push(NextHop::Via {
            interface,
            gateway: route_gateway(&nested)?,
        });
        bytes = &bytes[netlink_align(length).min(bytes.len())..];
    }
    Some(hops)
}

fn malformed_route_reply() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "the kernel's route answer is malformed",
    )
}

fn parse_route_reply(reply: &[u8], sequence: u32) -> io::Result<RouteAnswer> {
    let header = reply
        .get(..NETLINK_HEADER_BYTES)
        .ok_or_else(malformed_route_reply)?;
    let length = u32::from_ne_bytes(header[0..4].try_into().expect("four bytes")) as usize;
    let kind = u16::from_ne_bytes([header[4], header[5]]);
    let answered = u32::from_ne_bytes(header[8..12].try_into().expect("four bytes"));
    if length < NETLINK_HEADER_BYTES || length > reply.len() {
        return Err(malformed_route_reply());
    }
    if answered != sequence {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "the kernel answered another route request",
        ));
    }
    let body = &reply[NETLINK_HEADER_BYTES..length];
    if i32::from(kind) == libc::NLMSG_ERROR {
        let error = body
            .get(..4)
            .map(|value| i32::from_ne_bytes(value.try_into().expect("four bytes")))
            .ok_or_else(malformed_route_reply)?;
        return match -error {
            libc::ENETUNREACH | libc::EHOSTUNREACH | libc::EACCES | libc::EINVAL => {
                Ok(RouteAnswer::Unreachable)
            }
            0 => Err(malformed_route_reply()),
            errno => Err(io::Error::from_raw_os_error(errno)),
        };
    }
    if kind != libc::RTM_NEWROUTE || body.len() < RTMSG_BYTES {
        return Err(malformed_route_reply());
    }
    let prefix_len = body[1];
    let mut table = u32::from(body[4]);
    let route_kind = body[7];
    let attributes = route_attributes(&body[RTMSG_BYTES..]).ok_or_else(malformed_route_reply)?;
    let mut interface = None;
    let mut multipath = None;
    let mut object = None;
    for (attribute, value) in &attributes {
        match *attribute {
            libc::RTA_TABLE => table = route_u32(value).ok_or_else(malformed_route_reply)?,
            libc::RTA_OIF => interface = Some(route_u32(value).ok_or_else(malformed_route_reply)?),
            libc::RTA_MULTIPATH => {
                multipath = Some(multipath_hops(value).ok_or_else(malformed_route_reply)?);
            }
            RTA_NH_ID => object = Some(route_u32(value).ok_or_else(malformed_route_reply)?),
            _ => {}
        }
    }
    let hops = if let Some(interface) = interface {
        vec![NextHop::Via {
            interface,
            gateway: route_gateway(&attributes).ok_or_else(malformed_route_reply)?,
        }]
    } else if let Some(hops) = multipath {
        hops
    } else if let Some(id) = object {
        vec![NextHop::Object(id)]
    } else {
        Vec::new()
    };
    Ok(RouteAnswer::Route(KernelRoute {
        kind: route_kind,
        table,
        prefix_len,
        hops,
    }))
}

/// The route the kernel would give a TCP connection from this process to
/// `destination` on `port`, as `ip route get fibmatch` finds it, routing
/// rules included. Asked afresh on every call, on a socket of its own.
pub fn kernel_route(destination: IpAddr, port: u16) -> io::Result<RouteAnswer> {
    // SAFETY: socket has no memory preconditions; the result is checked.
    let raw = unsafe {
        libc::socket(
            libc::AF_NETLINK,
            libc::SOCK_RAW | libc::SOCK_CLOEXEC,
            libc::NETLINK_ROUTE,
        )
    };
    if raw < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `raw` is a fresh descriptor this function alone owns.
    let socket = unsafe { OwnedFd::from_raw_fd(raw) };
    const SEQUENCE: u32 = 1;
    let request = route_request(destination, port, SEQUENCE);
    // SAFETY: an all-zero sockaddr_nl is a valid value of the type; nl_pid 0
    // addresses the kernel.
    let mut kernel: libc::sockaddr_nl = unsafe { std::mem::zeroed() };
    kernel.nl_family = libc::AF_NETLINK as libc::sa_family_t;
    // SAFETY: the request and the address are live for their given lengths.
    let sent = unsafe {
        libc::sendto(
            socket.as_raw_fd(),
            request.as_ptr().cast(),
            request.len(),
            0,
            std::ptr::from_ref(&kernel).cast(),
            std::mem::size_of::<libc::sockaddr_nl>() as libc::socklen_t,
        )
    };
    if sent < 0 {
        return Err(io::Error::last_os_error());
    }
    // The kernel queues its answer before sendto returns, so this read never
    // waits for it.
    let mut reply = vec![0_u8; ROUTE_REPLY_BYTES];
    let read = loop {
        // SAFETY: the buffer is live and writable for its whole length.
        let read = unsafe {
            libc::recv(
                socket.as_raw_fd(),
                reply.as_mut_ptr().cast(),
                reply.len(),
                libc::MSG_TRUNC,
            )
        };
        if read >= 0 {
            break read as usize;
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    };
    if read > reply.len() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "the kernel's route answer did not fit",
        ));
    }
    parse_route_reply(&reply[..read], SEQUENCE)
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum RouteRefusal {
    Own(IpAddr),
    Unreadable(String),
}

/// Matches default routes or split-tunnel full-VPN routes (0.0.0.0/1 + 128.0.0.0/1) sharing
/// reference nexthops.
fn takes_the_internets_route(route: &KernelRoute, reference: &KernelRoute) -> bool {
    (route.prefix_len == 0 && route.table == reference.table)
        || (!route.hops.is_empty() && route.hops.iter().all(|hop| reference.hops.contains(hop)))
}

/// Refuses the entire answer if any resolved address routes via a non-internet path (local
/// interface, VPN tunnel, other gateway, or self); drops unreachable addresses while preserving
/// order.
fn refuse_routed_networks(
    addrs: &[SocketAddr],
    routes: &RouteReader,
) -> std::result::Result<Vec<SocketAddr>, RouteRefusal> {
    let unreadable = |error: io::Error| RouteRefusal::Unreadable(error.to_string());
    let mut references: [Option<Option<KernelRoute>>; 2] = [None, None];
    let mut kept = Vec::with_capacity(addrs.len());
    for addr in addrs {
        let ip = canonical_ip(addr.ip());
        let (slot, reference_ip) = match ip {
            IpAddr::V4(_) => (0, IpAddr::V4(INTERNET_REFERENCE_V4)),
            IpAddr::V6(_) => (1, IpAddr::V6(INTERNET_REFERENCE_V6)),
        };
        if references[slot].is_none() {
            references[slot] = Some(
                match routes(reference_ip, addr.port()).map_err(unreadable)? {
                    RouteAnswer::Route(route) if route.kind == libc::RTN_UNICAST => Some(route),
                    _ => None,
                },
            );
        }
        let reference = references[slot].as_ref().expect("asked above");
        let route = match routes(ip, addr.port()).map_err(unreadable)? {
            RouteAnswer::Unreachable => continue,
            RouteAnswer::Route(route) => route,
        };
        let internet = route.kind == libc::RTN_UNICAST
            && reference
                .as_ref()
                .is_some_and(|reference| takes_the_internets_route(&route, reference));
        if !internet {
            return Err(RouteRefusal::Own(addr.ip()));
        }
        kept.push(*addr);
    }
    Ok(kept)
}

/// Sanitize untrusted request text for content-free diagnostics by replacing
/// control characters with `?` and bounding the UTF-8 byte length.
pub fn sanitize_diagnostic_field(raw: &str) -> String {
    let mut out = String::new();
    for ch in raw.chars() {
        let escaped_len = if ch.is_control() { 1 } else { ch.len_utf8() };
        if out.len().saturating_add(escaped_len) > MAX_DIAGNOSTIC_FIELD_BYTES {
            break;
        }
        if ch.is_control() {
            out.push('?');
        } else {
            out.push(ch);
        }
    }
    out
}

fn is_numeric_ip_shorthand(host: &str) -> bool {
    if host.is_empty() {
        return false;
    }
    host.split('.').all(|label| {
        if label.is_empty() {
            return false;
        }
        if let Some(hex) = label
            .strip_prefix("0x")
            .or_else(|| label.strip_prefix("0X"))
        {
            !hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit())
        } else {
            label.bytes().all(|b| b.is_ascii_digit())
        }
    })
}

/// Validate a DNS hostname for egress policy matching, rejecting empty names,
/// invalid labels, control/whitespace characters, and IP address literals.
pub fn validate_hostname(host: &str) -> std::result::Result<(), String> {
    if host.is_empty() {
        return Err("empty host in CONNECT authority".to_owned());
    }
    if host.len() > 253 {
        return Err("hostname exceeds 253 bytes".to_owned());
    }
    if host
        .bytes()
        .any(|b| b.is_ascii_whitespace() || b.is_ascii_control())
    {
        return Err("hostname contains whitespace or control characters".to_owned());
    }
    if host.starts_with('[') || host.ends_with(']') || host.contains(':') {
        return Err("IP address literals are not allowed".to_owned());
    }
    if host.parse::<IpAddr>().is_ok() || is_numeric_ip_shorthand(host) {
        return Err("IP address literals are not allowed".to_owned());
    }
    for label in host.split('.') {
        if label.is_empty() || label.len() > 63 {
            return Err("invalid DNS label in CONNECT authority".to_owned());
        }
        let bytes = label.as_bytes();
        if bytes[0] == b'-' || bytes[bytes.len() - 1] == b'-' {
            return Err("invalid DNS label boundary in CONNECT authority".to_owned());
        }
        if !bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || *b == b'-')
        {
            return Err("invalid character in hostname".to_owned());
        }
    }
    Ok(())
}

/// Strictly parse a `CONNECT` request-target authority (`<host>:<port>`),
/// rejecting IP literals, leading-zero or zero ports, and embedded URL syntax.
pub fn parse_connect_authority(authority: &str) -> std::result::Result<(String, u16), String> {
    if authority.is_empty() {
        return Err("empty CONNECT authority".to_owned());
    }
    if authority.len() > 260 {
        return Err("CONNECT authority is too long".to_owned());
    }
    if authority.bytes().any(|b| {
        b.is_ascii_whitespace()
            || b.is_ascii_control()
            || matches!(b, b'/' | b'?' | b'#' | b'@' | b'\\')
    }) {
        return Err("invalid characters in CONNECT authority".to_owned());
    }
    if authority.starts_with('[') {
        return Err("IP address literals are not allowed".to_owned());
    }
    let Some((host, port_str)) = authority.rsplit_once(':') else {
        return Err("CONNECT authority must specify host:port".to_owned());
    };
    if host.contains(':') {
        return Err("IP address literals are not allowed".to_owned());
    }
    if port_str.is_empty()
        || port_str.starts_with('0')
        || !port_str.bytes().all(|b| b.is_ascii_digit())
    {
        return Err("invalid port in CONNECT authority".to_owned());
    }
    let port: u16 = port_str
        .parse()
        .map_err(|_| "invalid port number in CONNECT authority".to_owned())?;
    if port == 0 {
        return Err("port 0 is not allowed".to_owned());
    }
    validate_hostname(host)?;
    Ok((host.to_ascii_lowercase(), port))
}

struct ParsedHttpRequest {
    method: String,
    target: String,
    version: String,
    headers: Vec<(String, String)>,
    leftover: Vec<u8>,
}

enum HeaderReadOutcome {
    EmptyEof,
    Request(ParsedHttpRequest),
    Malformed { reason: String },
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4)
        .position(|window| window == b"\r\n\r\n")
        .map(|pos| pos + 4)
}

fn read_http_request(
    stream: &mut UnixStream,
    allow_plain_handler: bool,
) -> io::Result<HeaderReadOutcome> {
    let max_header_bytes = if allow_plain_handler {
        MAX_PLAIN_HTTP_HEADER_BYTES
    } else {
        MAX_CONNECT_HEADER_BYTES
    };
    let mut raw = Vec::with_capacity(512);
    let mut chunk = [0_u8; 4096];

    let header_end = loop {
        if let Some(end) = find_header_end(&raw) {
            break end;
        }
        if raw.len() >= max_header_bytes {
            return Ok(HeaderReadOutcome::Malformed {
                reason: format!("request header exceeded {max_header_bytes} byte limit"),
            });
        }
        let max_read = (max_header_bytes - raw.len()).min(chunk.len());
        match stream.read(&mut chunk[..max_read]) {
            Ok(0) => {
                if raw.is_empty() {
                    return Ok(HeaderReadOutcome::EmptyEof);
                }
                return Ok(HeaderReadOutcome::Malformed {
                    reason: "unexpected EOF while reading HTTP request header".to_owned(),
                });
            }
            Ok(n) => {
                raw.extend_from_slice(&chunk[..n]);
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        }
    };

    let header_bytes = &raw[..header_end - 4];
    let leftover = raw[header_end..].to_vec();

    let Ok(header_text) = std::str::from_utf8(header_bytes) else {
        return Ok(HeaderReadOutcome::Malformed {
            reason: "request header is not valid UTF-8".to_owned(),
        });
    };

    let mut lines = header_text.split("\r\n");
    let Some(request_line) = lines.next() else {
        return Ok(HeaderReadOutcome::Malformed {
            reason: "missing HTTP request line".to_owned(),
        });
    };
    if request_line.is_empty()
        || request_line
            .bytes()
            .any(|b| b == b'\r' || b == b'\n' || b == 0 || b.is_ascii_control())
    {
        return Ok(HeaderReadOutcome::Malformed {
            reason: "malformed HTTP request line".to_owned(),
        });
    }

    let mut parts = request_line.split(' ');
    let (Some(method), Some(target), Some(version), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Ok(HeaderReadOutcome::Malformed {
            reason: "HTTP request line must contain exactly three space-separated tokens"
                .to_owned(),
        });
    };
    if method.is_empty() || target.is_empty() || version.is_empty() {
        return Ok(HeaderReadOutcome::Malformed {
            reason: "HTTP request line contains empty token".to_owned(),
        });
    }
    if method == "CONNECT" && header_end > MAX_CONNECT_HEADER_BYTES {
        return Ok(HeaderReadOutcome::Malformed {
            reason: format!("request header exceeded {MAX_CONNECT_HEADER_BYTES} byte limit"),
        });
    }

    let mut headers = Vec::new();
    for line in lines {
        if line.is_empty() {
            return Ok(HeaderReadOutcome::Malformed {
                reason: "unexpected empty line in HTTP request headers".to_owned(),
            });
        }
        let forbid_tab = allow_plain_handler && method != "CONNECT";
        if line.bytes().any(|b| {
            b == b'\r'
                || b == b'\n'
                || b == 0
                || (b.is_ascii_control() && (forbid_tab || b != b'\t'))
        }) {
            return Ok(HeaderReadOutcome::Malformed {
                reason: "control character in HTTP header line".to_owned(),
            });
        }
        let Some((name, value)) = line.split_once(':') else {
            return Ok(HeaderReadOutcome::Malformed {
                reason: "malformed HTTP header line without ':'".to_owned(),
            });
        };
        if name.is_empty()
            || name
                .bytes()
                .any(|b| b.is_ascii_whitespace() || b.is_ascii_control())
        {
            return Ok(HeaderReadOutcome::Malformed {
                reason: "invalid HTTP header field name".to_owned(),
            });
        }
        headers.push((name.to_owned(), value.trim_matches([' ', '\t']).to_owned()));
    }

    Ok(HeaderReadOutcome::Request(ParsedHttpRequest {
        method: method.to_owned(),
        target: target.to_owned(),
        version: version.to_owned(),
        headers,
        leftover,
    }))
}

struct ShutdownSignal {
    raised: AtomicBool,
    event_fd: OwnedFd,
}

impl ShutdownSignal {
    fn new() -> io::Result<Self> {
        // SAFETY: `eventfd` takes plain integer arguments and returns a fresh
        // file descriptor or -1 on error.
        let fd = unsafe { libc::eventfd(0, libc::EFD_NONBLOCK | libc::EFD_CLOEXEC) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `fd` was just created by `eventfd` and is owned solely here.
        let event_fd = unsafe { OwnedFd::from_raw_fd(fd) };
        Ok(Self {
            raised: AtomicBool::new(false),
            event_fd,
        })
    }

    fn signal(&self) {
        self.raised.store(true, Ordering::SeqCst);
        let value: [u8; 8] = 1_u64.to_ne_bytes();
        // SAFETY: `self.event_fd` is a valid open eventfd and `value` is a valid 8-byte buffer.
        let _ = unsafe { libc::write(self.event_fd.as_raw_fd(), value.as_ptr().cast(), 8) };
    }

    fn is_raised(&self) -> bool {
        self.raised.load(Ordering::SeqCst)
    }

    fn as_raw_fd(&self) -> RawFd {
        self.event_fd.as_raw_fd()
    }

    fn as_fd(&self) -> std::os::fd::BorrowedFd<'_> {
        self.event_fd.as_fd()
    }
}

/// Blocks in `poll` until either `listener_fd` is readable (`Ok(true)`) or
/// `shutdown` is raised (`Ok(false)`).
fn wait_accept_or_shutdown(listener_fd: RawFd, shutdown: &ShutdownSignal) -> io::Result<bool> {
    loop {
        if shutdown.is_raised() {
            return Ok(false);
        }
        let mut fds = [
            libc::pollfd {
                fd: listener_fd,
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: shutdown.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        // SAFETY: `fds` points to 2 valid `pollfd` entries.
        let rc = unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) };
        if rc < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err);
        }
        if shutdown.is_raised() || (fds[1].revents & libc::POLLIN) != 0 {
            return Ok(false);
        }
        if fds[0].revents != 0 {
            return Ok(true);
        }
    }
}

enum ShutdownHandle {
    Tcp(TcpStream),
    Unix(UnixStream),
}

impl ShutdownHandle {
    fn shutdown_both(&self) {
        match self {
            ShutdownHandle::Tcp(stream) => {
                let _ = stream.shutdown(Shutdown::Both);
            }
            ShutdownHandle::Unix(stream) => {
                let _ = stream.shutdown(Shutdown::Both);
            }
        }
    }
}

struct ConnectionCancelState {
    cancelled: bool,
    handles: Vec<ShutdownHandle>,
    callbacks: Vec<Box<dyn FnOnce() + Send>>,
}

pub struct ConnectionCancel {
    state: Mutex<ConnectionCancelState>,
}

impl ConnectionCancel {
    fn new() -> Self {
        Self {
            state: Mutex::new(ConnectionCancelState {
                cancelled: false,
                handles: Vec::new(),
                callbacks: Vec::new(),
            }),
        }
    }

    fn register(&self, handle: ShutdownHandle) -> bool {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.cancelled {
            handle.shutdown_both();
            return false;
        }
        guard.handles.push(handle);
        true
    }

    /// Register a callback to run once when this connection is cancelled. If
    /// already cancelled, invokes `callback` immediately and returns `false`.
    pub fn on_cancel(&self, callback: impl FnOnce() + Send + 'static) -> bool {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.cancelled {
            drop(guard);
            callback();
            return false;
        }
        guard.callbacks.push(Box::new(callback));
        true
    }

    pub fn is_cancelled(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .cancelled
    }

    fn cancel_all(&self) {
        let (handles, callbacks) = {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.cancelled = true;
            (
                std::mem::take(&mut guard.handles),
                std::mem::take(&mut guard.callbacks),
            )
        };
        for handle in handles {
            handle.shutdown_both();
        }
        for callback in callbacks {
            callback();
        }
    }

    fn clear(&self) {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.handles.clear();
        guard.callbacks.clear();
    }
}

struct WorkerEntry {
    handle: JoinHandle<()>,
    cancel: Arc<ConnectionCancel>,
}

struct WorkerRegistry {
    active_count: AtomicUsize,
    next_id: AtomicU64,
    workers: Mutex<HashMap<u64, WorkerEntry>>,
    finished_ids: Mutex<Vec<u64>>,
}

impl WorkerRegistry {
    fn new() -> Self {
        Self {
            active_count: AtomicUsize::new(0),
            next_id: AtomicU64::new(1),
            workers: Mutex::new(HashMap::new()),
            finished_ids: Mutex::new(Vec::new()),
        }
    }

    fn try_acquire_permit(self: &Arc<Self>) -> Option<ConnectionPermit> {
        let mut current = self.active_count.load(Ordering::Acquire);
        loop {
            if current >= MAX_CONCURRENT_CONNECTIONS {
                return None;
            }
            match self.active_count.compare_exchange_weak(
                current,
                current + 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => {
                    return Some(ConnectionPermit {
                        registry: Arc::clone(self),
                        worker_id: None,
                        cancel: None,
                    });
                }
                Err(actual) => current = actual,
            }
        }
    }

    fn allocate_id(&self) -> u64 {
        self.next_id.fetch_add(1, Ordering::Relaxed)
    }

    fn insert(&self, id: u64, handle: JoinHandle<()>, cancel: Arc<ConnectionCancel>) {
        self.workers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(id, WorkerEntry { handle, cancel });
    }

    fn reap_finished(&self) {
        let finished = {
            let mut guard = self
                .finished_ids
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if guard.is_empty() {
                return;
            }
            std::mem::take(&mut *guard)
        };
        let mut to_join = Vec::with_capacity(finished.len());
        {
            let mut map = self
                .workers
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for id in finished {
                if let Some(entry) = map.remove(&id) {
                    to_join.push(entry.handle);
                }
            }
        }
        for handle in to_join {
            let _ = handle.join();
        }
    }

    fn shutdown_and_join_all(&self) {
        let entries: Vec<WorkerEntry> = {
            let mut map = self
                .workers
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            map.drain().map(|(_, entry)| entry).collect()
        };
        for entry in &entries {
            entry.cancel.cancel_all();
        }
        for entry in entries {
            let _ = entry.handle.join();
        }
        self.finished_ids
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
    }

    fn active_connections(&self) -> usize {
        self.active_count.load(Ordering::Acquire)
    }
}

struct ConnectionPermit {
    registry: Arc<WorkerRegistry>,
    worker_id: Option<u64>,
    cancel: Option<Arc<ConnectionCancel>>,
}

impl ConnectionPermit {
    fn attach(&mut self, worker_id: u64, cancel: Arc<ConnectionCancel>) {
        self.worker_id = Some(worker_id);
        self.cancel = Some(cancel);
    }
}

impl Drop for ConnectionPermit {
    fn drop(&mut self) {
        if let Some(cancel) = self.cancel.take() {
            cancel.clear();
        }
        self.registry.active_count.fetch_sub(1, Ordering::AcqRel);
        if let Some(id) = self.worker_id.take() {
            self.registry
                .finished_ids
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(id);
        }
    }
}

trait RelayStream: Read + Write + Send + 'static {
    fn shutdown_side(&self, how: Shutdown);
}

impl RelayStream for TcpStream {
    fn shutdown_side(&self, how: Shutdown) {
        let _ = self.shutdown(how);
    }
}

impl RelayStream for UnixStream {
    fn shutdown_side(&self, how: Shutdown) {
        let _ = self.shutdown(how);
    }
}

fn copy_one_direction<R: RelayStream, W: RelayStream>(mut reader: R, mut writer: W) {
    let mut buf = [0_u8; RELAY_BUFFER_BYTES];
    loop {
        match reader.read(&mut buf) {
            Ok(0) => {
                writer.shutdown_side(Shutdown::Write);
                return;
            }
            Ok(n) => {
                if write_all_retry(&mut writer, &buf[..n]).is_err() {
                    writer.shutdown_side(Shutdown::Write);
                    reader.shutdown_side(Shutdown::Read);
                    return;
                }
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => {
                writer.shutdown_side(Shutdown::Write);
                reader.shutdown_side(Shutdown::Read);
                return;
            }
        }
    }
}

fn write_all_retry(writer: &mut impl Write, mut data: &[u8]) -> io::Result<()> {
    while !data.is_empty() {
        match writer.write(data) {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "zero-byte write during stream relay",
                ));
            }
            Ok(n) => data = &data[n..],
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        }
    }
    Ok(())
}

fn relay_bidirectional<A, B>(a_read: A, a_write: A, b_read: B, b_write: B, peer_thread_name: &str)
where
    A: RelayStream,
    B: RelayStream,
{
    let peer_thread = thread::Builder::new()
        .name(peer_thread_name.to_owned())
        .spawn(move || copy_one_direction(b_read, a_write));

    match peer_thread {
        Ok(handle) => {
            copy_one_direction(a_read, b_write);
            let _ = handle.join();
        }
        Err(_) => {
            a_read.shutdown_side(Shutdown::Both);
            b_write.shutdown_side(Shutdown::Both);
        }
    }
}

enum UpstreamMode {
    ProductionDns,
    FixedUpstream(SocketAddr),
    CustomResolver(EgressResolver),
}

struct ServerShared {
    policy: DomainEgressPolicy,
    on_event: Option<EgressEventCallback>,
    plain_handler: Option<PlainHttpHandler>,
    upstream: UpstreamMode,
    local_networks: LocalNetworksReader,
    routes: RouteReader,
    expected_peer_uid: libc::uid_t,
    allowed_count: AtomicU64,
    silent_denied_count: AtomicU64,
    alarmed_count: AtomicU64,
    retained_events: Mutex<VecDeque<EgressCoreEvent>>,
    workers: Arc<WorkerRegistry>,
}

impl ServerShared {
    fn record_event(&self, event: EgressCoreEvent) {
        match &event.decision {
            EgressDecision::Allow => {
                self.allowed_count.fetch_add(1, Ordering::Relaxed);
            }
            EgressDecision::SilentDeny => {
                self.silent_denied_count.fetch_add(1, Ordering::Relaxed);
            }
            EgressDecision::DenyAndAlarm { .. } => {
                self.alarmed_count.fetch_add(1, Ordering::Relaxed);
            }
        }
        {
            let mut guard = self
                .retained_events
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if guard.len() >= MAX_RETAINED_EVENTS {
                guard.pop_front();
            }
            guard.push_back(event.clone());
        }
        if let Some(callback) = &self.on_event {
            callback(event);
        }
    }
}

/// Host-side HTTP CONNECT proxy on a 0600 Unix domain socket. shutdown() and Drop deterministically
/// wake and join the accept thread, join all worker threads, and remove the socket path.
pub struct HostEgressServer {
    socket_path: PathBuf,
    shutdown: Arc<ShutdownSignal>,
    shared: Arc<ServerShared>,
    accept_thread: Option<JoinHandle<()>>,
    stopped: bool,
}

impl HostEgressServer {
    /// Start a production [`HostEgressServer`] listening on a `0600` Unix
    /// domain socket at `socket_path` with live DNS resolution and
    /// anti-DNS-rebinding verification.
    pub fn start(
        socket_path: &Path,
        policy: DomainEgressPolicy,
        on_event: Option<EgressEventCallback>,
    ) -> Result<Self> {
        Self::start_with_mode(
            socket_path,
            policy,
            UpstreamMode::ProductionDns,
            Arc::new(local_networks),
            Arc::new(kernel_route),
            on_event,
            None,
            effective_uid(),
        )
    }

    /// Start a production [`HostEgressServer`] that delegates non-`CONNECT`
    /// HTTP requests to `plain_handler` while enforcing `policy` on `CONNECT`.
    pub fn start_with_plain_handler(
        socket_path: &Path,
        policy: DomainEgressPolicy,
        on_event: Option<EgressEventCallback>,
        plain_handler: PlainHttpHandler,
    ) -> Result<Self> {
        Self::start_with_mode(
            socket_path,
            policy,
            UpstreamMode::ProductionDns,
            Arc::new(local_networks),
            Arc::new(kernel_route),
            on_event,
            Some(plain_handler),
            effective_uid(),
        )
    }

    /// Start a HostEgressServer routing allowlisted CONNECT tunnels to a fixed upstream_addr
    /// instead of live DNS, for deterministic loopback integration tests.
    pub fn start_with_fixed_upstream(
        socket_path: &Path,
        policy: DomainEgressPolicy,
        upstream_addr: SocketAddr,
        on_event: Option<EgressEventCallback>,
    ) -> Result<Self> {
        Self::start_with_mode(
            socket_path,
            policy,
            UpstreamMode::FixedUpstream(upstream_addr),
            Arc::new(local_networks),
            Arc::new(kernel_route),
            on_event,
            None,
            effective_uid(),
        )
    }

    /// Start a [`HostEgressServer`] using a custom DNS `resolver` while still
    /// enforcing anti-DNS-rebinding validation across every resolved IP.
    pub fn start_with_resolver(
        socket_path: &Path,
        policy: DomainEgressPolicy,
        resolver: EgressResolver,
        on_event: Option<EgressEventCallback>,
    ) -> Result<Self> {
        Self::start_with_mode(
            socket_path,
            policy,
            UpstreamMode::CustomResolver(resolver),
            Arc::new(local_networks),
            Arc::new(kernel_route),
            on_event,
            None,
            effective_uid(),
        )
    }

    pub fn start_with_resolver_and_plain_handler(
        socket_path: &Path,
        policy: DomainEgressPolicy,
        resolver: EgressResolver,
        on_event: Option<EgressEventCallback>,
        plain_handler: PlainHttpHandler,
    ) -> Result<Self> {
        Self::start_with_mode(
            socket_path,
            policy,
            UpstreamMode::CustomResolver(resolver),
            Arc::new(local_networks),
            Arc::new(kernel_route),
            on_event,
            Some(plain_handler),
            effective_uid(),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn start_with_mode(
        socket_path: &Path,
        policy: DomainEgressPolicy,
        upstream: UpstreamMode,
        local_networks: LocalNetworksReader,
        routes: RouteReader,
        on_event: Option<EgressEventCallback>,
        plain_handler: Option<PlainHttpHandler>,
        expected_peer_uid: libc::uid_t,
    ) -> Result<Self> {
        let listener = bind_private_unix_socket(socket_path)?;
        let shutdown =
            Arc::new(ShutdownSignal::new().context("create shutdown signal for HostEgressServer")?);
        let workers = Arc::new(WorkerRegistry::new());
        let shared = Arc::new(ServerShared {
            policy,
            on_event,
            plain_handler,
            upstream,
            local_networks,
            routes,
            expected_peer_uid,
            allowed_count: AtomicU64::new(0),
            silent_denied_count: AtomicU64::new(0),
            alarmed_count: AtomicU64::new(0),
            retained_events: Mutex::new(VecDeque::new()),
            workers: Arc::clone(&workers),
        });

        let accept_shutdown = Arc::clone(&shutdown);
        let accept_shared = Arc::clone(&shared);
        let accept_thread = thread::Builder::new()
            .name("seeddesk-egress-proxy-accept".to_owned())
            .spawn(move || {
                run_proxy_accept_loop(listener, accept_shutdown, accept_shared);
            })
            .context("spawn HostEgressServer accept thread")?;

        Ok(Self {
            socket_path: socket_path.to_path_buf(),
            shutdown,
            shared,
            accept_thread: Some(accept_thread),
            stopped: false,
        })
    }

    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    /// Deterministically signal shutdown, join the accept and worker threads,
    /// and remove the Unix socket file. Safe to call more than once.
    pub fn shutdown(&mut self) {
        if self.stopped {
            return;
        }
        self.stopped = true;
        self.shutdown.signal();
        if let Some(handle) = self.accept_thread.take() {
            let _ = handle.join();
        }
        self.shared.workers.shutdown_and_join_all();
        if let Ok(meta) = fs::symlink_metadata(&self.socket_path) {
            if meta.file_type().is_socket() {
                let _ = fs::remove_file(&self.socket_path);
            }
        }
    }

    /// Return a snapshot of the bounded retained policy events (newest last).
    pub fn events(&self) -> Vec<EgressCoreEvent> {
        self.shared
            .retained_events
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .cloned()
            .collect()
    }

    pub fn stats(&self) -> EgressServerStats {
        EgressServerStats {
            allowed: self.shared.allowed_count.load(Ordering::Relaxed),
            silent_denied: self.shared.silent_denied_count.load(Ordering::Relaxed),
            alarmed: self.shared.alarmed_count.load(Ordering::Relaxed),
            active_connections: self.shared.workers.active_connections(),
        }
    }
}

impl Drop for HostEgressServer {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn effective_uid() -> libc::uid_t {
    // SAFETY: `geteuid` is always safe to call and has no preconditions.
    unsafe { libc::geteuid() }
}

fn require_owned_real_directory(path: &Path, label: &str) -> Result<()> {
    let metadata = fs::symlink_metadata(path)
        .with_context(|| format!("inspect {label} {}", path.display()))?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        bail!("{label} {} must be a real directory", path.display());
    }
    let uid = effective_uid();
    if metadata.uid() != uid {
        bail!("{label} {} must be owned by uid {uid}", path.display());
    }
    Ok(())
}

fn bind_private_unix_socket(socket_path: &Path) -> Result<UnixListener> {
    ensure!(
        socket_path.as_os_str().as_bytes().len() <= MAX_UNIX_SOCKET_PATH_BYTES,
        "egress proxy socket path {} exceeds the AF_UNIX path limit",
        socket_path.display()
    );
    let parent = socket_path.parent().with_context(|| {
        format!(
            "egress proxy socket path {} has no parent directory",
            socket_path.display()
        )
    })?;
    require_owned_real_directory(parent, "egress proxy socket parent directory")?;

    let uid = effective_uid();
    match fs::symlink_metadata(socket_path) {
        Ok(meta) => {
            if !meta.file_type().is_socket() {
                bail!(
                    "refusing to replace non-socket path {} for egress proxy",
                    socket_path.display()
                );
            }
            if meta.uid() != uid {
                bail!(
                    "refusing to replace stale socket {} not owned by uid {uid}",
                    socket_path.display()
                );
            }
            fs::remove_file(socket_path).with_context(|| {
                format!("remove stale egress proxy socket {}", socket_path.display())
            })?;
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => {
            return Err(err).with_context(|| {
                format!(
                    "inspect existing egress proxy path {}",
                    socket_path.display()
                )
            });
        }
    }

    let listener = UnixListener::bind(socket_path)
        .with_context(|| format!("bind egress proxy socket {}", socket_path.display()))?;
    fs::set_permissions(socket_path, fs::Permissions::from_mode(0o600))
        .with_context(|| format!("restrict egress proxy socket {}", socket_path.display()))?;
    listener
        .set_nonblocking(true)
        .context("set egress proxy listener non-blocking")?;
    Ok(listener)
}

fn peer_uid(stream: &UnixStream) -> io::Result<libc::uid_t> {
    // SAFETY: zero-initialized `libc::ucred` is valid as an output buffer for `getsockopt`.
    let mut cred: libc::ucred = unsafe { std::mem::zeroed() };
    let expected_len = libc::socklen_t::try_from(std::mem::size_of_val(&cred))
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "ucred size overflow"))?;
    let mut len = expected_len;
    // SAFETY: `stream` is an open Unix stream socket and `cred`/`len` are valid out-pointers.
    let rc = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            std::ptr::addr_of_mut!(cred).cast(),
            &mut len,
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    if len != expected_len {
        return Err(io::Error::other("unexpected SO_PEERCRED payload length"));
    }
    Ok(cred.uid)
}

fn verify_peer_uid(stream: &UnixStream, expected_uid: libc::uid_t) -> bool {
    peer_uid(stream).is_ok_and(|uid| uid == expected_uid)
}

fn run_proxy_accept_loop(
    listener: UnixListener,
    shutdown: Arc<ShutdownSignal>,
    shared: Arc<ServerShared>,
) {
    use seeddesk_wait::descriptor_limit::{AcceptRefusals, Accepted};
    let mut refusals = AcceptRefusals::new();
    while !shutdown.is_raised() {
        shared.workers.reap_finished();
        match wait_accept_or_shutdown(listener.as_raw_fd(), &shutdown) {
            Ok(true) => {}
            Ok(false) | Err(_) => break,
        }
        while !shutdown.is_raised() {
            match crate::descriptor_limit::accept_for_listener(
                &mut refusals,
                || listener.accept(),
                Some(shutdown.as_fd()),
            ) {
                Accepted::Connection {
                    value: (mut stream, _),
                    ..
                } => {
                    shared.workers.reap_finished();
                    if stream.set_nonblocking(false).is_err() {
                        continue;
                    }
                    if !verify_peer_uid(&stream, shared.expected_peer_uid) {
                        let _ = stream.shutdown(Shutdown::Both);
                        continue;
                    }
                    let Some(mut permit) = shared.workers.try_acquire_permit() else {
                        let _ = stream.set_write_timeout(Some(HEADER_IO_TIMEOUT));
                        let _ = write_all_retry(&mut stream, HTTP_503_UNAVAILABLE);
                        let _ = stream.shutdown(Shutdown::Both);
                        continue;
                    };
                    let cancel = Arc::new(ConnectionCancel::new());
                    let Ok(client_cancel_clone) = stream.try_clone() else {
                        continue;
                    };
                    if !cancel.register(ShutdownHandle::Unix(client_cancel_clone)) {
                        continue;
                    }
                    let worker_id = shared.workers.allocate_id();
                    permit.attach(worker_id, Arc::clone(&cancel));
                    let worker_shared = Arc::clone(&shared);
                    let worker_cancel = Arc::clone(&cancel);
                    let spawned = thread::Builder::new()
                        .name(format!("seeddesk-egress-conn-{worker_id}"))
                        .spawn(move || {
                            let _permit = permit;
                            handle_proxy_connection(stream, &worker_shared, &worker_cancel);
                        });
                    if let Ok(handle) = spawned {
                        shared.workers.insert(worker_id, handle, cancel);
                    }
                }
                // Out of descriptors: the step paused, and the outer loop
                // looks at the shutdown signal before it tries again.
                Accepted::Paused { .. } => break,
                Accepted::Failed(_) => break,
            }
        }
    }
}

fn handle_proxy_connection(
    mut client: UnixStream,
    shared: &ServerShared,
    cancel: &ConnectionCancel,
) {
    if client.set_read_timeout(Some(HEADER_IO_TIMEOUT)).is_err()
        || client.set_write_timeout(Some(HEADER_IO_TIMEOUT)).is_err()
    {
        return;
    }

    let request = match read_http_request(&mut client, shared.plain_handler.is_some()) {
        Ok(HeaderReadOutcome::EmptyEof) => return,
        Ok(HeaderReadOutcome::Malformed { reason }) => {
            shared.record_event(EgressCoreEvent {
                method: String::new(),
                target: String::new(),
                host: None,
                port: None,
                decision: EgressDecision::DenyAndAlarm { reason },
                observed_unix_ms: crate::clock::wall_unix_millis(),
            });
            let _ = write_all_retry(&mut client, HTTP_403_FORBIDDEN);
            let _ = client.shutdown(Shutdown::Both);
            return;
        }
        Ok(HeaderReadOutcome::Request(req)) => req,
        Err(_) => return,
    };

    if request.method != "CONNECT" {
        if let Some(handler) = &shared.plain_handler {
            let plain_request = PlainHttpRequest {
                method: request.method,
                target: request.target,
                version: request.version,
                headers: request.headers,
                leftover: request.leftover,
            };
            let context = PlainHttpContext { shared, cancel };
            handler(plain_request, client, &context);
            return;
        }
    }

    let observed_unix_ms = crate::clock::wall_unix_millis();
    let method_clean = sanitize_diagnostic_field(&request.method);
    let target_clean = sanitize_diagnostic_field(&request.target);
    let (host, port, decision) =
        shared
            .policy
            .evaluate_request_line(&request.method, &request.target, &request.version);

    match decision {
        EgressDecision::SilentDeny => {
            shared.record_event(EgressCoreEvent {
                method: method_clean,
                target: target_clean,
                host,
                port,
                decision: EgressDecision::SilentDeny,
                observed_unix_ms,
            });
            let _ = write_all_retry(&mut client, HTTP_403_FORBIDDEN);
            let _ = client.shutdown(Shutdown::Both);
            return;
        }
        EgressDecision::DenyAndAlarm { reason } => {
            shared.record_event(EgressCoreEvent {
                method: method_clean,
                target: target_clean,
                host,
                port,
                decision: EgressDecision::DenyAndAlarm { reason },
                observed_unix_ms,
            });
            let _ = write_all_retry(&mut client, HTTP_403_FORBIDDEN);
            let _ = client.shutdown(Shutdown::Both);
            return;
        }
        EgressDecision::Allow => {}
    }

    let (Some(host_lower), Some(port_num)) = (host, port) else {
        let _ = write_all_retry(&mut client, HTTP_403_FORBIDDEN);
        let _ = client.shutdown(Shutdown::Both);
        return;
    };

    let upstream = match connect_validated_upstream(
        &shared.upstream,
        &shared.local_networks,
        &shared.routes,
        &host_lower,
        port_num,
        cancel,
    ) {
        UpstreamConnectOutcome::Connected(stream) => stream,
        UpstreamConnectOutcome::DnsRebindingBlocked(bad_ip) => {
            shared.record_event(EgressCoreEvent {
                method: method_clean,
                target: target_clean,
                host: Some(host_lower.clone()),
                port: Some(port_num),
                decision: EgressDecision::DenyAndAlarm {
                    reason: format!(
                        "DNS resolution for {host_lower} returned non-public IP {bad_ip}"
                    ),
                },
                observed_unix_ms: crate::clock::wall_unix_millis(),
            });
            let _ = write_all_retry(&mut client, HTTP_403_FORBIDDEN);
            let _ = client.shutdown(Shutdown::Both);
            return;
        }
        UpstreamConnectOutcome::OwnNetworkBlocked(own_ip) => {
            shared.record_event(EgressCoreEvent {
                method: method_clean,
                target: target_clean,
                host: Some(host_lower.clone()),
                port: Some(port_num),
                decision: EgressDecision::DenyAndAlarm {
                    reason: format!(
                        "DNS resolution for {host_lower} returned {own_ip}, an address of this computer or one of its own networks"
                    ),
                },
                observed_unix_ms: crate::clock::wall_unix_millis(),
            });
            let _ = write_all_retry(&mut client, HTTP_403_FORBIDDEN);
            let _ = client.shutdown(Shutdown::Both);
            return;
        }
        UpstreamConnectOutcome::LocalNetworksUnreadable(error) => {
            shared.record_event(EgressCoreEvent {
                method: method_clean,
                target: target_clean,
                host: Some(host_lower.clone()),
                port: Some(port_num),
                decision: EgressDecision::DenyAndAlarm {
                    reason: format!(
                        "this computer's own network addresses could not be read ({}), so {host_lower} was not reached",
                        sanitize_diagnostic_field(&error)
                    ),
                },
                observed_unix_ms: crate::clock::wall_unix_millis(),
            });
            let _ = write_all_retry(&mut client, HTTP_403_FORBIDDEN);
            let _ = client.shutdown(Shutdown::Both);
            return;
        }
        UpstreamConnectOutcome::UpstreamFailed => {
            let _ = write_all_retry(&mut client, HTTP_502_BAD_GATEWAY);
            let _ = client.shutdown(Shutdown::Both);
            return;
        }
        UpstreamConnectOutcome::Cancelled => return,
    };

    let Ok(upstream_cancel_clone) = upstream.try_clone() else {
        return;
    };
    if !cancel.register(ShutdownHandle::Tcp(upstream_cancel_clone)) {
        return;
    }

    shared.record_event(EgressCoreEvent {
        method: method_clean,
        target: target_clean,
        host: Some(host_lower),
        port: Some(port_num),
        decision: EgressDecision::Allow,
        observed_unix_ms,
    });

    if write_all_retry(&mut client, HTTP_200_ESTABLISHED).is_err() {
        return;
    }

    let mut upstream = upstream;
    if !request.leftover.is_empty() && write_all_retry(&mut upstream, &request.leftover).is_err() {
        return;
    }

    // Clear header deadlines before entering the long-lived TLS stream tunnel.
    let _ = client.set_read_timeout(None);
    let _ = client.set_write_timeout(None);
    let _ = upstream.set_read_timeout(None);
    let _ = upstream.set_write_timeout(None);

    let (Ok(client_write), Ok(upstream_write)) = (client.try_clone(), upstream.try_clone()) else {
        return;
    };
    relay_bidirectional(
        client,
        client_write,
        upstream,
        upstream_write,
        "seeddesk-egress-relay",
    );
}

enum UpstreamConnectOutcome {
    Connected(TcpStream),
    DnsRebindingBlocked(IpAddr),
    /// An answer named this computer or one of its own networks.
    OwnNetworkBlocked(IpAddr),
    /// This computer's networks could not be read, so nothing was reached.
    LocalNetworksUnreadable(String),
    UpstreamFailed,
    Cancelled,
}

/// Resolve `host_lower:port` via system DNS and verify every returned IP is
/// globally routable, outside this computer's own networks, and routed via the
/// internet's route.
pub fn resolve_validated_upstream(
    host_lower: &str,
    port: u16,
    cancel: &ConnectionCancel,
) -> UpstreamResolveOutcome {
    let local_networks: LocalNetworksReader = Arc::new(local_networks);
    let routes: RouteReader = Arc::new(kernel_route);
    resolve_validated_upstream_with(
        &UpstreamMode::ProductionDns,
        &local_networks,
        &routes,
        host_lower,
        port,
        cancel,
    )
}

fn resolve_validated_upstream_with(
    mode: &UpstreamMode,
    local_networks: &LocalNetworksReader,
    routes: &RouteReader,
    host_lower: &str,
    port: u16,
    cancel: &ConnectionCancel,
) -> UpstreamResolveOutcome {
    if cancel.is_cancelled() {
        return UpstreamResolveOutcome::Cancelled;
    }
    let resolved = match mode {
        UpstreamMode::ProductionDns => {
            let Ok(iter) = (host_lower, port).to_socket_addrs() else {
                return UpstreamResolveOutcome::ResolveFailed;
            };
            let addrs: Vec<SocketAddr> = iter.collect();
            if addrs.is_empty() {
                return UpstreamResolveOutcome::ResolveFailed;
            }
            match validate_resolved_addrs(addrs) {
                Ok(valid) => valid,
                Err(bad_ip) => return UpstreamResolveOutcome::DnsRebindingBlocked(bad_ip),
            }
        }
        // Deterministic tests name their loopback upstream themselves.
        UpstreamMode::FixedUpstream(addr) => return UpstreamResolveOutcome::Resolved(vec![*addr]),
        UpstreamMode::CustomResolver(resolver) => {
            let Ok(addrs) = resolver(host_lower, port) else {
                return UpstreamResolveOutcome::ResolveFailed;
            };
            if addrs.is_empty() {
                return UpstreamResolveOutcome::ResolveFailed;
            }
            match validate_resolved_addrs(addrs) {
                Ok(valid) => valid,
                Err(bad_ip) => return UpstreamResolveOutcome::DnsRebindingBlocked(bad_ip),
            }
        }
    };
    // Read for every request rather than kept: interfaces, VPNs and
    // containers come and go while a proxy runs.
    let networks = match local_networks() {
        Ok(networks) => networks,
        Err(error) => return UpstreamResolveOutcome::LocalNetworksUnreadable(error.to_string()),
    };
    if let Err(own_ip) = refuse_own_networks(&resolved, &networks) {
        return UpstreamResolveOutcome::OwnNetworkBlocked(own_ip);
    }
    // Asked for every request too: routes, VPN tunnels and routing rules
    // change while a proxy runs.
    let kept = match refuse_routed_networks(&resolved, routes) {
        Ok(kept) => kept,
        Err(RouteRefusal::Own(own_ip)) => return UpstreamResolveOutcome::OwnNetworkBlocked(own_ip),
        Err(RouteRefusal::Unreadable(error)) => {
            return UpstreamResolveOutcome::LocalNetworksUnreadable(format!(
                "routing table: {error}"
            ))
        }
    };
    if kept.is_empty() {
        return UpstreamResolveOutcome::ResolveFailed;
    }
    UpstreamResolveOutcome::Resolved(kept)
}

fn connect_validated_upstream(
    mode: &UpstreamMode,
    local_networks: &LocalNetworksReader,
    routes: &RouteReader,
    host_lower: &str,
    port: u16,
    cancel: &ConnectionCancel,
) -> UpstreamConnectOutcome {
    match resolve_validated_upstream_with(mode, local_networks, routes, host_lower, port, cancel) {
        UpstreamResolveOutcome::Resolved(kept) => connect_first(&kept, cancel),
        UpstreamResolveOutcome::DnsRebindingBlocked(bad_ip) => {
            UpstreamConnectOutcome::DnsRebindingBlocked(bad_ip)
        }
        UpstreamResolveOutcome::OwnNetworkBlocked(own_ip) => {
            UpstreamConnectOutcome::OwnNetworkBlocked(own_ip)
        }
        UpstreamResolveOutcome::LocalNetworksUnreadable(error) => {
            UpstreamConnectOutcome::LocalNetworksUnreadable(error)
        }
        UpstreamResolveOutcome::ResolveFailed => UpstreamConnectOutcome::UpstreamFailed,
        UpstreamResolveOutcome::Cancelled => UpstreamConnectOutcome::Cancelled,
    }
}

fn connect_first(resolved: &[SocketAddr], cancel: &ConnectionCancel) -> UpstreamConnectOutcome {
    for addr in resolved {
        if cancel.is_cancelled() {
            return UpstreamConnectOutcome::Cancelled;
        }
        if let Ok(stream) = TcpStream::connect_timeout(addr, UPSTREAM_CONNECT_TIMEOUT) {
            let _ = stream.set_nodelay(true);
            return UpstreamConnectOutcome::Connected(stream);
        }
    }
    UpstreamConnectOutcome::UpstreamFailed
}

/// Loopback TCP listener that forwards every accepted stream to a Unix domain
/// socket (typically the bind-mounted [`HostEgressServer`] socket inside a
/// `bwrap --unshare-net` sandbox).
pub struct LoopbackBridge {
    local_addr: SocketAddr,
    shutdown: Arc<ShutdownSignal>,
    workers: Arc<WorkerRegistry>,
    accept_thread: Option<JoinHandle<()>>,
    stopped: bool,
}

impl LoopbackBridge {
    pub fn start(unix_socket_path: PathBuf) -> Result<Self> {
        Self::start_on_port(unix_socket_path, 0)
    }

    pub fn start_on_port(unix_socket_path: PathBuf, port: u16) -> Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).with_context(|| {
            format!("bind in-sandbox loopback egress bridge on 127.0.0.1:{port}")
        })?;
        let local_addr = listener
            .local_addr()
            .context("read local address of loopback egress bridge")?;
        listener
            .set_nonblocking(true)
            .context("set loopback egress bridge listener non-blocking")?;

        let shutdown =
            Arc::new(ShutdownSignal::new().context("create shutdown signal for LoopbackBridge")?);
        let workers = Arc::new(WorkerRegistry::new());
        let accept_shutdown = Arc::clone(&shutdown);
        let accept_workers = Arc::clone(&workers);
        let accept_thread = thread::Builder::new()
            .name("seeddesk-egress-bridge-accept".to_owned())
            .spawn(move || {
                run_bridge_accept_loop(listener, unix_socket_path, accept_shutdown, accept_workers);
            })
            .context("spawn LoopbackBridge accept thread")?;

        Ok(Self {
            local_addr,
            shutdown,
            workers,
            accept_thread: Some(accept_thread),
            stopped: false,
        })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    pub fn proxy_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.local_addr.port())
    }

    pub fn shutdown(&mut self) {
        if self.stopped {
            return;
        }
        self.stopped = true;
        self.shutdown.signal();
        if let Some(handle) = self.accept_thread.take() {
            let _ = handle.join();
        }
        self.workers.shutdown_and_join_all();
    }
}

impl Drop for LoopbackBridge {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn run_bridge_accept_loop(
    listener: TcpListener,
    unix_socket_path: PathBuf,
    shutdown: Arc<ShutdownSignal>,
    workers: Arc<WorkerRegistry>,
) {
    while !shutdown.is_raised() {
        workers.reap_finished();
        match wait_accept_or_shutdown(listener.as_raw_fd(), &shutdown) {
            Ok(true) => {}
            Ok(false) | Err(_) => break,
        }
        while !shutdown.is_raised() {
            match listener.accept() {
                Ok((tcp, _)) => {
                    workers.reap_finished();
                    if tcp.set_nonblocking(false).is_err() {
                        continue;
                    }
                    let _ = tcp.set_nodelay(true);
                    let Some(mut permit) = workers.try_acquire_permit() else {
                        let _ = tcp.shutdown(Shutdown::Both);
                        continue;
                    };
                    let cancel = Arc::new(ConnectionCancel::new());
                    let Ok(tcp_cancel_clone) = tcp.try_clone() else {
                        continue;
                    };
                    if !cancel.register(ShutdownHandle::Tcp(tcp_cancel_clone)) {
                        continue;
                    }
                    let worker_id = workers.allocate_id();
                    permit.attach(worker_id, Arc::clone(&cancel));
                    let socket_path = unix_socket_path.clone();
                    let worker_cancel = Arc::clone(&cancel);
                    let spawned = thread::Builder::new()
                        .name(format!("seeddesk-egress-bridge-{worker_id}"))
                        .spawn(move || {
                            let _permit = permit;
                            handle_bridge_connection(tcp, &socket_path, &worker_cancel);
                        });
                    if let Ok(handle) = spawned {
                        workers.insert(worker_id, handle, cancel);
                    }
                }
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => break,
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
    }
}

fn handle_bridge_connection(tcp: TcpStream, unix_socket_path: &Path, cancel: &ConnectionCancel) {
    if cancel.is_cancelled() {
        return;
    }
    let Ok(unix) = UnixStream::connect(unix_socket_path) else {
        let _ = tcp.shutdown(Shutdown::Both);
        return;
    };
    let Ok(unix_cancel_clone) = unix.try_clone() else {
        return;
    };
    if !cancel.register(ShutdownHandle::Unix(unix_cancel_clone)) {
        return;
    }
    let (Ok(tcp_write), Ok(unix_write)) = (tcp.try_clone(), unix.try_clone()) else {
        return;
    };
    relay_bidirectional(
        tcp,
        tcp_write,
        unix,
        unix_write,
        "seeddesk-egress-bridge-io",
    );
}

static BRIDGE_SIGNAL_PIPE_WRITE_FD: AtomicI32 = AtomicI32::new(-1);

extern "C" fn bridge_signal_handler(sig: libc::c_int) {
    let fd = BRIDGE_SIGNAL_PIPE_WRITE_FD.load(Ordering::Relaxed);
    if fd >= 0 {
        let byte = [sig as u8];
        // SAFETY: `write` is async-signal-safe per POSIX and `byte` is valid for 1 byte.
        let _ = unsafe { libc::write(fd, byte.as_ptr().cast(), 1) };
    }
}

struct SignalForwarder {
    read_fd: OwnedFd,
    _write_fd: OwnedFd,
    prev_term: libc::sigaction,
    prev_int: libc::sigaction,
}

impl SignalForwarder {
    fn install() -> io::Result<Self> {
        let mut fds = [-1_i32; 2];
        // SAFETY: `fds` is a writable 2-element array of file descriptors.
        if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_NONBLOCK | libc::O_CLOEXEC) } != 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `pipe2` succeeded and returned two newly owned file descriptors.
        let read_fd = unsafe { OwnedFd::from_raw_fd(fds[0]) };
        let write_fd = unsafe { OwnedFd::from_raw_fd(fds[1]) };

        BRIDGE_SIGNAL_PIPE_WRITE_FD.store(write_fd.as_raw_fd(), Ordering::SeqCst);

        // SAFETY: zero-initialized `sigaction` is valid before setting handler fields.
        let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
        action.sa_sigaction = bridge_signal_handler as *const () as usize;
        action.sa_flags = libc::SA_RESTART;

        // SAFETY: zero-initialized `sigaction` structs hold the prior dispositions.
        let mut prev_term: libc::sigaction = unsafe { std::mem::zeroed() };
        let mut prev_int: libc::sigaction = unsafe { std::mem::zeroed() };

        // SAFETY: `action` and `prev_term` are valid `sigaction` pointers.
        if unsafe { libc::sigaction(libc::SIGTERM, &action, &mut prev_term) } != 0 {
            BRIDGE_SIGNAL_PIPE_WRITE_FD.store(-1, Ordering::SeqCst);
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `action` and `prev_int` are valid `sigaction` pointers.
        if unsafe { libc::sigaction(libc::SIGINT, &action, &mut prev_int) } != 0 {
            // SAFETY: restore `SIGTERM` before returning error.
            let _ = unsafe { libc::sigaction(libc::SIGTERM, &prev_term, std::ptr::null_mut()) };
            BRIDGE_SIGNAL_PIPE_WRITE_FD.store(-1, Ordering::SeqCst);
            return Err(io::Error::last_os_error());
        }

        Ok(Self {
            read_fd,
            _write_fd: write_fd,
            prev_term,
            prev_int,
        })
    }

    fn drain_signals(&self) -> Vec<libc::c_int> {
        let mut out = Vec::new();
        let mut buf = [0_u8; 32];
        loop {
            // SAFETY: `self.read_fd` is a valid pipe read end and `buf` is writable.
            let n =
                unsafe { libc::read(self.read_fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
            if n > 0 {
                for &b in &buf[..n as usize] {
                    out.push(libc::c_int::from(b));
                }
            } else {
                break;
            }
        }
        out
    }
}

impl Drop for SignalForwarder {
    fn drop(&mut self) {
        BRIDGE_SIGNAL_PIPE_WRITE_FD.store(-1, Ordering::SeqCst);
        // SAFETY: restoring the exact `sigaction` values captured at installation.
        let _ = unsafe { libc::sigaction(libc::SIGTERM, &self.prev_term, std::ptr::null_mut()) };
        let _ = unsafe { libc::sigaction(libc::SIGINT, &self.prev_int, std::ptr::null_mut()) };
    }
}

fn open_child_pidfd(child: &Child) -> io::Result<OwnedFd> {
    let pid = libc::pid_t::try_from(child.id())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "child pid out of range"))?;
    // SAFETY: `child` has not been waited/reaped yet, so `pid` still names this exact child.
    let fd = unsafe {
        libc::syscall(
            libc::SYS_pidfd_open,
            pid,
            libc::PIDFD_NONBLOCK as libc::c_uint,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `pidfd_open` returned a fresh file descriptor owned solely here.
    Ok(unsafe { OwnedFd::from_raw_fd(fd as RawFd) })
}

fn send_pidfd_signal(pidfd: &OwnedFd, sig: libc::c_int) {
    // SAFETY: `pidfd` is a valid pidfd for the unreaped child; null siginfo is permitted.
    let _ = unsafe {
        libc::syscall(
            libc::SYS_pidfd_send_signal,
            pidfd.as_raw_fd(),
            sig,
            std::ptr::null::<libc::siginfo_t>(),
            0_u32,
        )
    };
}

fn wait_child_with_signal_forwarding(
    child: &mut Child,
    forwarder: &SignalForwarder,
) -> io::Result<std::process::ExitStatus> {
    let pidfd = match open_child_pidfd(child) {
        Ok(fd) => fd,
        Err(_) => {
            // Fallback for kernels lacking `pidfd_open`: forward any already-queued
            // signals directly to the unreaped child PID and wait.
            let pid = child.id() as libc::pid_t;
            for sig in forwarder.drain_signals() {
                // SAFETY: child is unreaped, so `pid` cannot be reused.
                let _ = unsafe { libc::kill(pid, sig) };
            }
            return child.wait();
        }
    };

    // Forward any signal that arrived between installing the handler and spawning.
    for sig in forwarder.drain_signals() {
        send_pidfd_signal(&pidfd, sig);
    }

    loop {
        let mut fds = [
            libc::pollfd {
                fd: pidfd.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: forwarder.read_fd.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        // SAFETY: `fds` points to 2 valid `pollfd` entries.
        let rc = unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) };
        if rc < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                for sig in forwarder.drain_signals() {
                    send_pidfd_signal(&pidfd, sig);
                }
                continue;
            }
            return Err(err);
        }
        if (fds[1].revents & libc::POLLIN) != 0 {
            for sig in forwarder.drain_signals() {
                send_pidfd_signal(&pidfd, sig);
            }
        }
        if (fds[0].revents & (libc::POLLIN | libc::POLLERR | libc::POLLHUP)) != 0 {
            return child.wait();
        }
    }
}

fn exit_status_to_code(status: std::process::ExitStatus) -> i32 {
    if let Some(code) = status.code() {
        code
    } else if let Some(sig) = status.signal() {
        128 + sig
    } else {
        1
    }
}

/// Bind a 127.0.0.1:0 loopback-to-Unix-socket proxy, spawn program with proxy env vars, forward
/// SIGTERM/SIGINT, tear down relays, and return its exit code.
pub fn run_loopback_bridge(socket_path: &Path, program: &OsStr, args: &[OsString]) -> Result<i32> {
    run_loopback_bridge_on_port_with_signal_forwarding(socket_path, None, program, args, true)
}

/// Same as [`run_loopback_bridge`], allowing callers (such as in-process unit
/// tests) to opt out of modifying process-global `SIGTERM`/`SIGINT` handlers.
pub fn run_loopback_bridge_with_signal_forwarding(
    socket_path: &Path,
    program: &OsStr,
    args: &[OsString],
    install_signal_forwarding: bool,
) -> Result<i32> {
    run_loopback_bridge_on_port_with_signal_forwarding(
        socket_path,
        None,
        program,
        args,
        install_signal_forwarding,
    )
}

/// Same as run_loopback_bridge_with_signal_forwarding, optionally pinning port (which sets
/// NO_PROXY/no_proxy to 127.0.0.1 so direct gateway requests bypass proxy env vars).
pub fn run_loopback_bridge_on_port_with_signal_forwarding(
    socket_path: &Path,
    port: Option<u16>,
    program: &OsStr,
    args: &[OsString],
    install_signal_forwarding: bool,
) -> Result<i32> {
    let meta = fs::metadata(socket_path)
        .with_context(|| format!("inspect host egress proxy socket {}", socket_path.display()))?;
    ensure!(
        meta.file_type().is_socket(),
        "egress bridge target {} is not a Unix domain socket",
        socket_path.display()
    );

    let bridge = LoopbackBridge::start_on_port(socket_path.to_path_buf(), port.unwrap_or(0))?;
    let proxy_url = bridge.proxy_url();
    let no_proxy = if port.is_some() { "127.0.0.1" } else { "" };

    let signal_forwarder = if install_signal_forwarding {
        Some(SignalForwarder::install().context("install bridge signal forwarding")?)
    } else {
        None
    };

    let parent_pid = libc::pid_t::try_from(std::process::id())
        .context("current process id exceeds pid_t range")?;

    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .env("HTTPS_PROXY", &proxy_url)
        .env("HTTP_PROXY", &proxy_url)
        .env("https_proxy", &proxy_url)
        .env("http_proxy", &proxy_url)
        .env("ALL_PROXY", &proxy_url)
        .env("all_proxy", &proxy_url)
        .env("NODE_USE_ENV_PROXY", "1")
        .env("NO_PROXY", no_proxy)
        .env("no_proxy", no_proxy);

    // Arm PR_SET_PDEATHSIG on the child so abrupt death of the bridge never
    // orphans the sandboxed process. The spawning thread stays alive until
    // `child.wait()` finishes.
    // SAFETY: `pre_exec` closure executes only async-signal-safe syscalls
    // (`prctl`, `getppid`, `raise`).
    unsafe {
        command.pre_exec(move || {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) != 0 {
                return Err(io::Error::last_os_error());
            }
            if libc::getppid() != parent_pid {
                libc::raise(libc::SIGTERM);
            }
            Ok(())
        });
    }

    let mut child = command
        .spawn()
        .with_context(|| format!("spawn bridged program {}", Path::new(program).display()))?;

    let status = match &signal_forwarder {
        Some(forwarder) => wait_child_with_signal_forwarding(&mut child, forwarder),
        None => child.wait(),
    }
    .context("wait for bridged program")?;

    drop(signal_forwarder);
    drop(bridge);
    Ok(exit_status_to_code(status))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ParsedBridgeCliArgs<'a> {
    pub socket_path: &'a Path,
    pub port: Option<u16>,
    pub program: &'a OsStr,
    pub program_args: &'a [OsString],
}

/// Parse the argument slice following a bridge CLI `flag`:
/// `<unix-socket-path> [--port <port>] -- <program> [args...]`.
pub fn parse_bridge_cli_args<'a>(
    flag: &str,
    args: &'a [OsString],
) -> std::result::Result<ParsedBridgeCliArgs<'a>, String> {
    if args.len() < 3 {
        return Err(format!(
            "usage: <executable> {flag} <unix-socket-path> [--port <port>] -- <program> [args...]"
        ));
    }
    let socket_path = args[0].as_os_str();
    if socket_path.is_empty() {
        return Err("egress bridge unix socket path must not be empty".to_owned());
    }
    let (port, sep_index) = if args[1].as_os_str() == OsStr::new("--port") {
        if args.len() < 5 {
            return Err(format!(
                "usage: <executable> {flag} <unix-socket-path> [--port <port>] -- <program> [args...]"
            ));
        }
        let Some(port_text) = args[2].to_str() else {
            return Err("egress bridge --port must be a valid UTF-8 port number".to_owned());
        };
        if port_text.is_empty()
            || port_text.starts_with('0')
            || !port_text.bytes().all(|b| b.is_ascii_digit())
        {
            return Err(format!("invalid egress bridge port {port_text:?}"));
        }
        let port: u16 = port_text
            .parse()
            .map_err(|_| format!("invalid egress bridge port {port_text:?}"))?;
        if port == 0 {
            return Err("egress bridge port 0 is not allowed".to_owned());
        }
        (Some(port), 3)
    } else {
        (None, 1)
    };
    if args[sep_index].as_os_str() != OsStr::new("--") {
        return Err(
            "egress bridge expects '--' between <unix-socket-path> and <program>".to_owned(),
        );
    }
    let program = args[sep_index + 1].as_os_str();
    if program.is_empty() {
        return Err("egress bridge program must not be empty".to_owned());
    }
    Ok(ParsedBridgeCliArgs {
        socket_path: Path::new(socket_path),
        port,
        program,
        program_args: &args[sep_index + 2..],
    })
}

/// Dispatch helper for binaries invoked as <bin> <flag> <unix-socket-path> [--port <port>] --
/// <program> [args...] (args excludes argv[0]); returns None if args does not start with flag.
pub fn maybe_run_bridge_cli(flag: &str, args: &[OsString]) -> Option<Result<i32>> {
    if args.first().map(OsString::as_os_str) != Some(OsStr::new(flag)) {
        return None;
    }
    let parsed = match parse_bridge_cli_args(flag, &args[1..]) {
        Ok(parsed) => parsed,
        Err(message) => return Some(Err(anyhow!(message))),
    };
    Some(run_loopback_bridge_on_port_with_signal_forwarding(
        parsed.socket_path,
        parsed.port,
        parsed.program,
        parsed.program_args,
        true,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};

    const BRIDGE_CLI_SOCKET_ENV: &str = "SEEDDESK_CORE_TEST_EGRESS_BRIDGE_SOCKET";
    const BRIDGE_CLI_CHILD_ENV: &str = "SEEDDESK_CORE_TEST_EGRESS_BRIDGE_CHILD";
    const BRIDGE_CLI_FLAG: &str = "--seeddesk-core-test-egress-bridge";
    const API_CONNECT: &[u8] =
        b"CONNECT api.example.com:443 HTTP/1.1\r\nHost: api.example.com:443\r\n\r\n";
    const HTTP_200: &str = "HTTP/1.1 200 Connection Established\r\n\r\n";
    const HTTP_403_PREFIX: &str = "HTTP/1.1 403 Forbidden\r\n";

    struct EchoUpstream {
        addr: SocketAddr,
        stop: Arc<ShutdownSignal>,
        thread: Option<JoinHandle<()>>,
    }

    impl Drop for EchoUpstream {
        fn drop(&mut self) {
            self.stop.signal();
            if let Some(thread) = self.thread.take() {
                if std::thread::panicking() {
                    let _ = thread.join();
                } else {
                    thread.join().unwrap();
                }
            }
        }
    }

    #[track_caller]
    fn start_local_echo_upstream() -> EchoUpstream {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        listener.set_nonblocking(true).unwrap();
        let stop = Arc::new(ShutdownSignal::new().unwrap());
        let accept_shutdown = Arc::clone(&stop);
        let thread = thread::spawn(move || {
            let mut conn_handles = Vec::new();
            while !accept_shutdown.is_raised() {
                match wait_accept_or_shutdown(listener.as_raw_fd(), &accept_shutdown) {
                    Ok(true) => {}
                    Ok(false) | Err(_) => break,
                }
                loop {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            stream.set_nonblocking(false).unwrap();
                            conn_handles.push(thread::spawn(move || {
                                let mut incoming = Vec::new();
                                let _ = stream.read_to_end(&mut incoming);
                                let mut reply = b"echo:".to_vec();
                                reply.extend_from_slice(&incoming);
                                let _ = write_all_retry(&mut stream, &reply);
                                let _ = stream.shutdown(Shutdown::Write);
                            }));
                        }
                        Err(err) if err.kind() == io::ErrorKind::WouldBlock => break,
                        Err(_) => break,
                    }
                }
            }
            for conn in conn_handles {
                let _ = conn.join();
            }
        });
        EchoUpstream {
            addr,
            stop,
            thread: Some(thread),
        }
    }

    #[track_caller]
    fn allow_api() -> DomainEgressPolicy {
        DomainEgressPolicy::allow_only(["api.example.com".to_owned()]).unwrap()
    }

    #[track_caller]
    fn via(interface: u32, gateway: Option<&str>) -> NextHop {
        NextHop::Via {
            interface,
            gateway: gateway.map(|ip| ip.parse().unwrap()),
        }
    }

    #[track_caller]
    fn send_connect(sock_path: &Path, payload: &[u8]) -> (UnixStream, String) {
        let mut client = UnixStream::connect(sock_path).unwrap();
        client.write_all(payload).unwrap();
        let head = read_http_response_head(&mut client);
        (client, head)
    }

    fn read_http_response_head(stream: &mut impl Read) -> String {
        let mut buf = Vec::new();
        let mut byte = [0_u8; 1];
        while !buf.ends_with(b"\r\n\r\n") && buf.len() < 4096 {
            match stream.read(&mut byte) {
                Ok(0) => break,
                Ok(1) => buf.push(byte[0]),
                Ok(_) => unreachable!(),
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
        String::from_utf8_lossy(&buf).into_owned()
    }

    fn collecting_events() -> (Arc<Mutex<Vec<EgressCoreEvent>>>, EgressEventCallback) {
        let events = Arc::new(Mutex::new(Vec::new()));
        let events_cb = Arc::clone(&events);
        let callback: EgressEventCallback = Arc::new(move |event| {
            events_cb
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(event);
        });
        (events, callback)
    }

    #[test]
    fn is_globally_routable_ip_classifies_public_and_non_public_addresses() {
        let public_ips = [
            "1.1.1.1",
            "8.8.8.8",
            "142.250.185.206",
            "104.18.32.47",
            "100.63.255.255",
            "100.128.0.0",
            "172.15.255.255",
            "172.32.0.0",
            "198.17.255.255",
            "198.20.0.0",
            "2606:4700:4700::1111",
            "2001:4860:4860::8888",
            "2a00:1450:4001:82a::200e",
            "::ffff:8.8.8.8",
        ];
        for text in public_ips {
            let ip: IpAddr = text.parse().unwrap();
            assert!(
                is_globally_routable_ip(ip),
                "expected public IP {text} to be globally routable"
            );
        }

        let non_public_ips = [
            "0.0.0.0",
            "0.1.2.3",
            "10.0.0.1",
            "10.255.255.255",
            "172.16.0.1",
            "172.31.255.254",
            "192.168.0.1",
            "192.168.255.254",
            "100.64.0.1",
            "100.127.255.254",
            "127.0.0.1",
            "127.255.255.254",
            "169.254.0.1",
            "169.254.169.254",
            "192.0.0.1",
            "192.0.2.1",
            "192.88.99.1",
            "198.18.0.1",
            "198.19.255.254",
            "198.51.100.1",
            "203.0.113.1",
            "224.0.0.1",
            "239.255.255.255",
            "240.0.0.1",
            "255.255.255.255",
            "::",
            "::1",
            "::127.0.0.1",
            "64:ff9b::10.0.0.1",
            "100::1",
            "fc00::1",
            "fd12:3456:789a::1",
            "fe80::1",
            "fec0::1",
            "ff02::1",
            "2001:db8::1",
            "2001::1",
            "2001:2::1",
            "2001:10::1",
            "2001:20::1",
            "2002:0a00:0001::1",
            "3fff::1",
            "::ffff:127.0.0.1",
            "::ffff:10.0.0.1",
            "::ffff:169.254.169.254",
            "::ffff:172.16.0.1",
            "::ffff:192.168.1.1",
            "::ffff:100.64.0.1",
            "::ffff:0.0.0.0",
        ];
        for text in non_public_ips {
            let ip: IpAddr = text.parse().unwrap();
            assert!(
                !is_globally_routable_ip(ip),
                "expected non-public IP {text} to be rejected"
            );
        }
    }

    #[test]
    fn domain_egress_policy_allow_only_validation_and_ports() {
        let policy = DomainEgressPolicy::allow_only([
            "API.Example.COM".to_owned(),
            "cdn.example.org".to_owned(),
        ])
        .unwrap();
        assert_eq!(
            policy.allowed_hosts(),
            &BTreeSet::from(["api.example.com".to_owned(), "cdn.example.org".to_owned()])
        );
        assert!(policy.silent_deny_hosts().is_empty());
        assert_eq!(
            policy.allowed_ports(),
            &BTreeSet::from([DEFAULT_ALLOWED_PORT])
        );

        assert_eq!(
            policy.evaluate_connect("API.EXAMPLE.COM:443"),
            (
                Some("api.example.com".to_owned()),
                Some(443),
                EgressDecision::Allow
            )
        );
        assert!(matches!(
            policy.evaluate_host_port("unknown.example.com", 443),
            EgressDecision::DenyAndAlarm { .. }
        ));
        assert!(matches!(
            policy.evaluate_host_port("api.example.com", 80),
            EgressDecision::DenyAndAlarm { .. }
        ));

        // Empty allowlist is valid and fail-closed.
        let empty = DomainEgressPolicy::allow_only(Vec::<String>::new()).unwrap();
        assert!(matches!(
            empty.evaluate_host_port("api.example.com", 443),
            EgressDecision::DenyAndAlarm { .. }
        ));

        for bad_host in [
            "",
            "1.1.1.1",
            "127.0.0.1",
            "0x7f000001",
            "127.1",
            "::1",
            "[::1]",
            "-bad.example.com",
            "bad-.example.com",
            "trailing.example.com.",
            "has space.example.com",
            "bad\tchar.example.com",
        ] {
            assert!(
                DomainEgressPolicy::allow_only([bad_host.to_owned()]).is_err(),
                "expected invalid host {bad_host:?} to be rejected"
            );
        }

        assert!(policy.clone().with_allowed_port(0).is_err());
        assert!(policy.clone().with_allowed_ports([]).is_err());
        assert!(policy.clone().with_allowed_ports([443, 0]).is_err());

        let multi = policy.clone().with_allowed_ports([443, 8443]).unwrap();
        assert_eq!(
            multi.evaluate_host_port("api.example.com", 443),
            EgressDecision::Allow
        );
        assert_eq!(
            multi.evaluate_host_port("api.example.com", 8443),
            EgressDecision::Allow
        );
        assert!(matches!(
            multi.evaluate_host_port("api.example.com", 8080),
            EgressDecision::DenyAndAlarm { ref reason } if reason.contains("443, 8443")
        ));

        let with_silent = DomainEgressPolicy::new(
            ["api.example.com".to_owned()],
            ["TELEMETRY.EXAMPLE.COM".to_owned()],
        )
        .unwrap();
        assert_eq!(
            with_silent.evaluate_host_port("telemetry.example.com", 443),
            EgressDecision::SilentDeny
        );
        assert_eq!(sanitize_diagnostic_field("a\r\nb\0c"), "a??b?c");
        assert!(sanitize_diagnostic_field(&"x".repeat(512)).len() <= MAX_DIAGNOSTIC_FIELD_BYTES);
    }

    #[test]
    fn host_server_enforces_allowlist_methods_ips_and_header_smuggling() {
        let upstream = start_local_echo_upstream();
        let dir = tempfile::tempdir().unwrap();
        let sock_path = dir.path().join("core-proxy.sock");
        let (events, callback) = collecting_events();
        let mut server = HostEgressServer::start_with_fixed_upstream(
            &sock_path,
            allow_api(),
            upstream.addr,
            Some(callback),
        )
        .unwrap();

        let mut ok_client = UnixStream::connect(&sock_path).unwrap();
        ok_client
            .write_all(&[API_CONNECT, b"hello-"].concat())
            .unwrap();
        assert_eq!(read_http_response_head(&mut ok_client), HTTP_200);
        ok_client.write_all(b"world").unwrap();
        ok_client.shutdown(Shutdown::Write).unwrap();
        let mut echoed = Vec::new();
        ok_client.read_to_end(&mut echoed).unwrap();
        assert_eq!(echoed, b"echo:hello-world");

        let send_expect_403 = |payload: &[u8]| {
            let (_, head) = send_connect(&sock_path, payload);
            assert!(
                head.starts_with(HTTP_403_PREFIX),
                "expected 403 for {:?}, got {head:?}",
                String::from_utf8_lossy(&payload[..payload.len().min(64)])
            );
        };

        send_expect_403(
            b"CONNECT blocked.example.com:443 HTTP/1.1\r\nHost: blocked.example.com:443\r\n\r\n",
        );
        send_expect_403(b"CONNECT 1.1.1.1:443 HTTP/1.1\r\nHost: 1.1.1.1:443\r\n\r\n");
        send_expect_403(b"GET http://api.example.com/ HTTP/1.1\r\nHost: api.example.com\r\n\r\n");
        send_expect_403(
            b"CONNECT api.example.com:443 HTTP/1.1\r\nSmuggledLineWithoutColon\r\n\r\n",
        );
        send_expect_403(
            b"CONNECT api.example.com:443 HTTP/1.1\r\nHost : api.example.com:443\r\n\r\n",
        );
        send_expect_403(b"CONNECT api.example.com:443 HTTP/1.1\r\nX-Evil: a\x07b\r\n\r\n");
        let mut oversized = b"CONNECT api.example.com:443 HTTP/1.1\r\n".to_vec();
        oversized.extend(std::iter::repeat_n(b'A', MAX_CONNECT_HEADER_BYTES + 128));
        let mut oversized_client = UnixStream::connect(&sock_path).unwrap();
        let _ = oversized_client.write_all(&oversized);
        let head = read_http_response_head(&mut oversized_client);
        assert!(
            head.starts_with(HTTP_403_PREFIX),
            "expected 403 for oversized header, got {head:?}"
        );
        drop(oversized_client);

        let stats = server.stats();
        assert_eq!(stats.allowed, 1);
        assert_eq!(stats.silent_denied, 0);
        assert_eq!(stats.alarmed, 7);
        assert_eq!(server.events().len(), 8);
        assert_eq!(events.lock().unwrap().len(), 8);

        server.shutdown();
        assert!(!sock_path.exists());
    }

    #[test]
    fn host_server_blocks_dns_rebinding_for_loopback_rfc1918_ula_and_link_local() {
        let rebinding_cases: [(&str, Vec<IpAddr>); 5] = [
            ("loopback", vec!["127.0.0.1".parse().unwrap()]),
            ("rfc1918", vec!["10.0.0.1".parse().unwrap()]),
            ("ula", vec!["fd12:3456:789a::1".parse().unwrap()]),
            ("link_local_v4", vec!["169.254.169.254".parse().unwrap()]),
            (
                "split_public_and_link_local_v6",
                vec![
                    "2606:4700:4700::1111".parse().unwrap(),
                    "fe80::1".parse().unwrap(),
                ],
            ),
        ];

        for (label, ips) in rebinding_cases {
            let dir = tempfile::tempdir().unwrap();
            let sock_path = dir.path().join(format!("{label}.sock"));
            let resolver: EgressResolver = Arc::new(move |_host, port| {
                Ok(ips.iter().map(|ip| SocketAddr::new(*ip, port)).collect())
            });
            let server =
                HostEgressServer::start_with_resolver(&sock_path, allow_api(), resolver, None)
                    .unwrap();
            let (_, head) = send_connect(&sock_path, API_CONNECT);
            assert!(
                head.starts_with(HTTP_403_PREFIX),
                "case {label}: expected 403 Forbidden, got {head:?}"
            );

            let recorded = server.events();
            assert_eq!(recorded.len(), 1, "case {label}");
            assert!(
                matches!(
                    &recorded[0].decision,
                    EgressDecision::DenyAndAlarm { reason } if reason.contains("non-public IP")
                ),
                "case {label}: unexpected decision {:?}",
                recorded[0].decision
            );
        }
    }

    const ROUTER: NextHop = NextHop::Via {
        interface: 2,
        gateway: Some(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 1))),
    };

    fn unicast(prefix_len: u8, hops: Vec<NextHop>) -> RouteAnswer {
        RouteAnswer::Route(KernelRoute {
            kind: libc::RTN_UNICAST,
            table: u32::from(libc::RT_TABLE_MAIN),
            prefix_len,
            hops,
        })
    }

    fn internet_routes() -> RouteReader {
        Arc::new(|_, _| Ok(unicast(0, vec![ROUTER])))
    }

    /// A computer whose documentation addresses take the default route and
    /// whose other destinations take `route`.
    fn routes_with(route: fn(IpAddr) -> io::Result<RouteAnswer>) -> RouteReader {
        Arc::new(move |ip, _| {
            if ip == IpAddr::V4(INTERNET_REFERENCE_V4) || ip == IpAddr::V6(INTERNET_REFERENCE_V6) {
                Ok(unicast(0, vec![ROUTER]))
            } else {
                route(ip)
            }
        })
    }

    /// Start a proxy resolving api.example.com to answer using networks and routes, request a
    /// tunnel, and return (response_head, events).
    #[track_caller]
    fn connect_on_computer(
        answer: Vec<IpAddr>,
        networks: LocalNetworksReader,
        routes: RouteReader,
    ) -> (String, Vec<EgressCoreEvent>) {
        let dir = tempfile::tempdir().unwrap();
        let sock_path = dir.path().join("own-network.sock");
        let resolver: EgressResolver = Arc::new(move |_host, port| {
            Ok(answer.iter().map(|ip| SocketAddr::new(*ip, port)).collect())
        });
        let server = HostEgressServer::start_with_mode(
            &sock_path,
            allow_api(),
            UpstreamMode::CustomResolver(resolver),
            networks,
            routes,
            None,
            None,
            effective_uid(),
        )
        .unwrap();
        let (_, head) = send_connect(&sock_path, API_CONNECT);
        (head, server.events())
    }

    #[track_caller]
    fn connect_on_computer_with_networks(
        answer: Vec<IpAddr>,
        networks: Vec<LocalNetwork>,
        routes: RouteReader,
    ) -> (String, Vec<EgressCoreEvent>) {
        connect_on_computer(answer, Arc::new(move || Ok(networks.clone())), routes)
    }

    fn refused_as_own_network(events: &[EgressCoreEvent]) -> bool {
        events.len() == 1
            && matches!(
                &events[0].decision,
                EgressDecision::DenyAndAlarm { reason } if reason.contains("this computer or one of its own networks")
            )
    }

    #[test]
    fn host_server_refuses_an_answer_equal_to_one_of_this_computers_addresses() {
        // Public addresses, so only the own-network check can refuse them:
        // this computer holds a public address directly.
        let own: IpAddr = "8.8.4.4".parse().unwrap();
        // Also cover the same address written as an IPv4-mapped IPv6 answer.
        for answer in [
            vec!["1.1.1.1".parse().unwrap(), own],
            vec!["::ffff:8.8.4.4".parse().unwrap()],
        ] {
            let (head, events) = connect_on_computer_with_networks(
                answer,
                vec![LocalNetwork::new(own, 32)],
                internet_routes(),
            );
            assert!(head.starts_with(HTTP_403_PREFIX), "{head:?}");
            assert!(refused_as_own_network(&events), "{events:?}");
        }
    }

    #[test]
    fn host_server_refuses_an_answer_inside_one_of_this_computers_networks() {
        let v4_network = LocalNetwork::new("8.8.4.1".parse().unwrap(), 24);
        let v6_network = LocalNetwork::new("2606:4700:4700::1".parse().unwrap(), 64);
        for answer in ["8.8.4.200", "2606:4700:4700::1111"] {
            let (head, events) = connect_on_computer_with_networks(
                vec![answer.parse().unwrap()],
                vec![v4_network, v6_network],
                internet_routes(),
            );
            assert!(head.starts_with(HTTP_403_PREFIX), "{answer}: {head:?}");
            assert!(refused_as_own_network(&events), "{answer}: {events:?}");
        }
    }

    #[test]
    fn host_server_refuses_every_answer_when_this_computers_networks_cannot_be_read() {
        let (head, events) = connect_on_computer(
            vec!["1.1.1.1".parse().unwrap()],
            Arc::new(|| Err(io::Error::other("no interfaces"))),
            internet_routes(),
        );
        assert!(head.starts_with(HTTP_403_PREFIX), "{head:?}");
        assert!(
            matches!(
                &events[..],
                [EgressCoreEvent { decision: EgressDecision::DenyAndAlarm { reason }, .. }]
                    if reason.contains("could not be read")
            ),
            "{events:?}"
        );
    }

    /// A proxy on a computer whose kernel answers `routes` for `answer`, with
    /// no interface network holding it: whether it refused the tunnel as an
    /// own network.
    #[track_caller]
    fn refused_by_route(answer: &str, routes: RouteReader) {
        let (head, events) =
            connect_on_computer_with_networks(vec![answer.parse().unwrap()], Vec::new(), routes);
        assert!(head.starts_with(HTTP_403_PREFIX), "{answer}: {head:?}");
        assert!(refused_as_own_network(&events), "{answer}: {events:?}");
    }

    #[test]
    fn host_server_refuses_a_neighbour_known_only_by_an_on_link_route() {
        // A DHCPv6 network: this computer's address is a /128, and the /64 it
        // lies in is known only as an on-link route.
        let own = LocalNetwork::new("2a01:4f8:aaaa:1::10".parse().unwrap(), 128);
        let routes = routes_with(|_| Ok(unicast(64, vec![via(2, None)])));
        let (head, events) = connect_on_computer_with_networks(
            vec!["2a01:4f8:aaaa:1::5".parse().unwrap()],
            vec![own],
            routes,
        );
        assert!(head.starts_with(HTTP_403_PREFIX), "{head:?}");
        assert!(refused_as_own_network(&events), "{events:?}");
    }

    #[test]
    fn host_server_refuses_a_public_range_routed_through_another_interface() {
        // A VPN routing a public range through its tunnel.
        refused_by_route(
            "9.9.9.9",
            routes_with(|_| Ok(unicast(8, vec![via(7, None)]))),
        );
    }

    #[test]
    fn host_server_refuses_a_range_routed_through_another_gateway() {
        refused_by_route(
            "9.9.9.9",
            routes_with(|_| Ok(unicast(16, vec![via(2, Some("192.168.1.254"))]))),
        );
    }

    #[test]
    fn host_server_refuses_a_routed_address_of_a_family_with_no_route_to_the_internet() {
        refused_by_route(
            "9.9.9.9",
            Arc::new(|ip, _| {
                if ip == IpAddr::V4(INTERNET_REFERENCE_V4) {
                    Ok(RouteAnswer::Unreachable)
                } else {
                    Ok(unicast(24, vec![ROUTER]))
                }
            }),
        );
    }

    #[test]
    fn host_server_refuses_an_address_with_a_local_route() {
        refused_by_route(
            "9.9.9.9",
            routes_with(|_| {
                Ok(RouteAnswer::Route(KernelRoute {
                    kind: libc::RTN_LOCAL,
                    table: 255,
                    prefix_len: 32,
                    hops: vec![via(1, None)],
                }))
            }),
        );
    }

    #[test]
    fn host_server_refuses_every_answer_when_a_route_cannot_be_read() {
        let (head, events) = connect_on_computer_with_networks(
            vec!["9.9.9.9".parse().unwrap()],
            Vec::new(),
            Arc::new(|_, _| Err(io::Error::other("no routing socket"))),
        );
        assert!(head.starts_with(HTTP_403_PREFIX), "{head:?}");
        assert!(
            matches!(
                &events[..],
                [EgressCoreEvent { decision: EgressDecision::DenyAndAlarm { reason }, .. }]
                    if reason.contains("could not be read") && reason.contains("routing table")
            ),
            "{events:?}"
        );
    }

    fn socket_addrs(addresses: &[&str]) -> Vec<SocketAddr> {
        addresses
            .iter()
            .map(|address| SocketAddr::new(address.parse().unwrap(), 443))
            .collect()
    }

    #[test]
    fn an_address_on_the_default_route_is_kept() {
        let addrs = socket_addrs(&["9.9.9.9"]);
        assert_eq!(
            refuse_routed_networks(&addrs, &internet_routes()),
            Ok(addrs.clone())
        );
    }

    #[test]
    fn a_full_tunnel_vpns_two_half_routes_through_one_gateway_count_as_the_internets() {
        // OpenVPN's `def1`: 0.0.0.0/1 and 128.0.0.0/1 through the tunnel,
        // with the documentation address in the upper half.
        let tunnel = via(7, Some("10.8.0.1"));
        let routes: RouteReader = Arc::new(move |_, _| Ok(unicast(1, vec![tunnel])));
        let addrs = socket_addrs(&["1.1.1.1", "203.0.113.9"]);
        assert_eq!(refuse_routed_networks(&addrs, &routes), Ok(addrs.clone()));
    }

    #[test]
    fn every_default_route_of_the_main_table_counts_as_the_internets() {
        let second = via(3, Some("192.168.2.1"));
        let other = via(4, Some("10.0.0.1"));
        let routes: RouteReader = Arc::new(move |ip, _| {
            if ip == IpAddr::V4(INTERNET_REFERENCE_V4) {
                Ok(unicast(0, vec![ROUTER, second]))
            } else {
                Ok(unicast(0, vec![other]))
            }
        });
        let addrs = socket_addrs(&["9.9.9.9"]);
        assert_eq!(refuse_routed_networks(&addrs, &routes), Ok(addrs.clone()));
    }

    #[test]
    fn an_address_with_no_route_is_left_out_of_the_dial_list() {
        let routes: RouteReader = Arc::new(|ip, _| {
            Ok(if ip.is_ipv4() {
                unicast(0, vec![ROUTER])
            } else {
                RouteAnswer::Unreachable
            })
        });
        let addrs = socket_addrs(&["2606:4700:4700::1111", "9.9.9.9"]);
        assert_eq!(
            refuse_routed_networks(&addrs, &routes),
            Ok(socket_addrs(&["9.9.9.9"]))
        );
    }

    fn attribute(kind: u16, value: &[u8]) -> Vec<u8> {
        let mut bytes = ((4 + value.len()) as u16).to_ne_bytes().to_vec();
        bytes.extend_from_slice(&kind.to_ne_bytes());
        bytes.extend_from_slice(value);
        while !bytes.len().is_multiple_of(4) {
            bytes.push(0);
        }
        bytes
    }

    /// A kernel `RTM_NEWROUTE` answer to request 1.
    fn route_reply(family: u8, prefix_len: u8, kind: u8, attributes: &[Vec<u8>]) -> Vec<u8> {
        let mut body = vec![family, prefix_len, 0, 0, 254, 2, 0, kind];
        body.extend_from_slice(&0_u32.to_ne_bytes());
        for attribute in attributes {
            body.extend_from_slice(attribute);
        }
        let mut reply = ((16 + body.len()) as u32).to_ne_bytes().to_vec();
        reply.extend_from_slice(&24_u16.to_ne_bytes());
        reply.extend_from_slice(&0_u16.to_ne_bytes());
        reply.extend_from_slice(&1_u32.to_ne_bytes());
        reply.extend_from_slice(&0_u32.to_ne_bytes());
        reply.extend_from_slice(&body);
        reply
    }

    #[test]
    fn a_route_request_asks_for_the_whole_table_entry_of_a_tcp_connection() {
        let request = route_request("::ffff:9.9.9.9".parse().unwrap(), 443, 7);
        let mut expected = 52_u32.to_ne_bytes().to_vec();
        expected.extend_from_slice(&26_u16.to_ne_bytes());
        expected.extend_from_slice(&1_u16.to_ne_bytes());
        expected.extend_from_slice(&7_u32.to_ne_bytes());
        expected.extend_from_slice(&0_u32.to_ne_bytes());
        expected.extend_from_slice(&[2, 32, 0, 0, 0, 0, 0, 0]);
        expected.extend_from_slice(&0x2000_u32.to_ne_bytes());
        expected.extend(attribute(1, &[9, 9, 9, 9]));
        expected.extend(attribute(27, &[6]));
        expected.extend(attribute(29, &[1, 187]));
        assert_eq!(request, expected);
    }

    #[test]
    fn a_unicast_default_route_with_a_gateway_is_read() {
        let reply = route_reply(
            2,
            0,
            1,
            &[
                attribute(15, &254_u32.to_ne_bytes()),
                attribute(5, &[192, 168, 1, 1]),
                attribute(4, &2_u32.to_ne_bytes()),
            ],
        );
        assert_eq!(
            parse_route_reply(&reply, 1).unwrap(),
            unicast(0, vec![ROUTER])
        );
        // The answer to another request is not taken for this one's.
        assert!(parse_route_reply(&reply, 2).is_err());
    }

    #[test]
    fn an_on_link_ipv6_route_is_read() {
        let destination: Ipv6Addr = "2a01:4f8:aaaa:1::".parse().unwrap();
        let reply = route_reply(
            10,
            64,
            1,
            &[
                attribute(1, &destination.octets()),
                attribute(4, &3_u32.to_ne_bytes()),
            ],
        );
        assert_eq!(
            parse_route_reply(&reply, 1).unwrap(),
            unicast(64, vec![via(3, None)])
        );
    }

    #[test]
    fn every_nexthop_of_a_multipath_route_is_read() {
        let mut hops = Vec::new();
        for (interface, gateway) in [(2_i32, [192, 168, 1, 1]), (3, [10, 0, 0, 1])] {
            hops.extend_from_slice(&16_u16.to_ne_bytes());
            hops.extend_from_slice(&[0, 0]);
            hops.extend_from_slice(&interface.to_ne_bytes());
            hops.extend(attribute(5, &gateway));
        }
        let reply = route_reply(2, 0, 1, &[attribute(9, &hops)]);
        assert_eq!(
            parse_route_reply(&reply, 1).unwrap(),
            unicast(0, vec![ROUTER, via(3, Some("10.0.0.1"))])
        );
    }

    #[test]
    fn a_route_naming_only_its_nexthop_object_is_read() {
        let reply = route_reply(2, 0, 1, &[attribute(30, &42_u32.to_ne_bytes())]);
        assert_eq!(
            parse_route_reply(&reply, 1).unwrap(),
            unicast(0, vec![NextHop::Object(42)])
        );
    }

    #[test]
    fn an_unreachable_answer_is_read() {
        let mut reply = 36_u32.to_ne_bytes().to_vec();
        reply.extend_from_slice(&2_u16.to_ne_bytes());
        reply.extend_from_slice(&0_u16.to_ne_bytes());
        reply.extend_from_slice(&1_u32.to_ne_bytes());
        reply.extend_from_slice(&0_u32.to_ne_bytes());
        reply.extend_from_slice(&(-libc::ENETUNREACH).to_ne_bytes());
        reply.extend_from_slice(&[0; 16]);
        assert_eq!(
            parse_route_reply(&reply, 1).unwrap(),
            RouteAnswer::Unreachable
        );
    }

    #[test]
    fn the_kernel_answers_a_local_route_for_loopback() {
        match kernel_route("127.0.0.1".parse().unwrap(), 443).unwrap() {
            RouteAnswer::Route(route) => assert_eq!(route.kind, libc::RTN_LOCAL, "{route:?}"),
            answer => panic!("{answer:?}"),
        }
    }

    #[test]
    fn local_network_contains_its_address_and_prefix_only() {
        let v4 = LocalNetwork::new("192.0.2.10".parse().unwrap(), 24);
        assert!(v4.contains("192.0.2.10".parse().unwrap()));
        assert!(v4.contains("192.0.2.255".parse().unwrap()));
        assert!(v4.contains("::ffff:192.0.2.1".parse().unwrap()));
        assert!(!v4.contains("192.0.3.1".parse().unwrap()));
        assert!(!v4.contains("2001:db8::1".parse().unwrap()));
        let host = LocalNetwork::new("203.0.113.5".parse().unwrap(), 32);
        assert!(host.contains("203.0.113.5".parse().unwrap()));
        assert!(!host.contains("203.0.113.6".parse().unwrap()));
        let v6 = LocalNetwork::new("2001:db8:1::1".parse().unwrap(), 48);
        assert!(v6.contains("2001:db8:1:ffff::9".parse().unwrap()));
        assert!(!v6.contains("2001:db8:2::1".parse().unwrap()));
        assert_eq!(
            LocalNetwork::new("2001:db8::1".parse().unwrap(), 200).prefix_len(),
            128
        );
    }

    #[test]
    fn any_public_host_policy_admits_every_name_and_port_but_no_literal() {
        let policy = DomainEgressPolicy::any_public_host();
        assert!(policy.admits_any_public_host());
        assert_eq!(
            policy.evaluate_host_port("lfs.example.org", 443),
            EgressDecision::Allow
        );
        assert_eq!(
            policy.evaluate_host_port("git.example.net", 22),
            EgressDecision::Allow
        );
        assert!(matches!(
            policy.evaluate_connect("192.0.2.1:443").2,
            EgressDecision::DenyAndAlarm { .. }
        ));
        assert!(DomainEgressPolicy::any_public_host()
            .with_allowed_port(443)
            .is_err());
        assert!(
            !DomainEgressPolicy::allow_only(["a.example.com".to_owned()])
                .unwrap()
                .admits_any_public_host()
        );
    }

    #[test]
    fn host_server_enforces_so_peercred_permissions_and_idempotent_shutdown() {
        let (a, _b) = UnixStream::pair().unwrap();
        let uid = effective_uid();
        assert_eq!(peer_uid(&a).unwrap(), uid);
        assert!(verify_peer_uid(&a, uid));
        assert!(!verify_peer_uid(&a, uid.wrapping_add(1)));

        let dir = tempfile::tempdir().unwrap();
        let regular_file = dir.path().join("keep.txt");
        seeddesk_atomic_file::write(&regular_file, b"intact").unwrap();
        let policy = allow_api();
        assert!(HostEgressServer::start(&regular_file, policy.clone(), None).is_err());
        assert_eq!(fs::read(&regular_file).unwrap(), b"intact");

        // Mismatched SO_PEERCRED UID in accept loop closes peer without answering HTTP.
        let mismatch_sock = dir.path().join("mismatch.sock");
        let mismatch_server = HostEgressServer::start_with_mode(
            &mismatch_sock,
            policy.clone(),
            UpstreamMode::ProductionDns,
            Arc::new(local_networks),
            Arc::new(kernel_route),
            None,
            None,
            uid.wrapping_add(1),
        )
        .unwrap();
        assert_eq!(
            fs::symlink_metadata(&mismatch_sock).unwrap().mode() & 0o7777,
            0o600
        );
        let mut peer = UnixStream::connect(&mismatch_sock).unwrap();
        let _ = peer.write_all(API_CONNECT);
        let mut reply = Vec::new();
        let _ = peer.read_to_end(&mut reply);
        assert!(
            reply.is_empty(),
            "mismatched SO_PEERCRED peer must receive no HTTP reply, got {:?}",
            String::from_utf8_lossy(&reply)
        );
        assert!(mismatch_server.events().is_empty());
        drop(mismatch_server);
        assert!(!mismatch_sock.exists());

        // Active tunnel is torn down deterministically on explicit shutdown, and
        // subsequent Drop does not unlink a replacement socket at the same path.
        let upstream = start_local_echo_upstream();
        let sock_path = dir.path().join("shutdown.sock");
        let mut server =
            HostEgressServer::start_with_fixed_upstream(&sock_path, policy, upstream.addr, None)
                .unwrap();
        let (mut idle, head) = send_connect(&sock_path, API_CONNECT);
        assert_eq!(head, HTTP_200);

        server.shutdown();
        assert!(!sock_path.exists());
        let mut buf = [0_u8; 16];
        assert_eq!(idle.read(&mut buf).unwrap_or(0), 0);

        let replacement = UnixListener::bind(&sock_path).unwrap();
        drop(server);
        assert!(
            sock_path.exists(),
            "Drop after explicit shutdown must not unlink a newer socket at the same path"
        );
        drop(replacement);
        let _ = fs::remove_file(&sock_path);
    }

    #[test]
    fn loopback_bridge_and_maybe_run_bridge_cli_end_to_end_and_sigterm() {
        // Subprocess stage 1: invoke `maybe_run_bridge_cli` directly.
        if let Some(socket_os) = std::env::var_os(BRIDGE_CLI_SOCKET_ENV) {
            let exe = std::env::current_exe().unwrap();
            std::env::remove_var(BRIDGE_CLI_SOCKET_ENV);
            std::env::set_var(BRIDGE_CLI_CHILD_ENV, "1");
            let args = vec![
                OsString::from(BRIDGE_CLI_FLAG),
                socket_os,
                OsString::from("--"),
                exe.into_os_string(),
                OsString::from("--exact"),
                OsString::from("egress_proxy::tests::loopback_bridge_and_maybe_run_bridge_cli_end_to_end_and_sigterm"),
                OsString::from("--nocapture"),
            ];
            let code = maybe_run_bridge_cli(BRIDGE_CLI_FLAG, &args)
                .expect("flag matched")
                .expect("bridge ran");
            std::process::exit(code);
        }

        // Subprocess stage 2: bridged child verifies proxy env vars, relays an
        // allowed tunnel and a denied request, then blocks on stdin for SIGTERM.
        if std::env::var_os(BRIDGE_CLI_CHILD_ENV).is_some() {
            let proxy_url = std::env::var("HTTPS_PROXY").expect("HTTPS_PROXY missing");
            assert!(proxy_url.starts_with("http://127.0.0.1:"));
            for var in [
                "HTTP_PROXY",
                "https_proxy",
                "http_proxy",
                "ALL_PROXY",
                "all_proxy",
            ] {
                assert_eq!(std::env::var(var).as_deref(), Ok(proxy_url.as_str()));
            }
            assert_eq!(std::env::var("NO_PROXY").as_deref(), Ok(""));
            assert_eq!(std::env::var("no_proxy").as_deref(), Ok(""));

            let proxy_addr: SocketAddr =
                proxy_url.strip_prefix("http://").unwrap().parse().unwrap();

            let mut allowed = TcpStream::connect(proxy_addr).unwrap();
            allowed.write_all(API_CONNECT).unwrap();
            assert_eq!(read_http_response_head(&mut allowed), HTTP_200);
            allowed.write_all(b"core-bridge").unwrap();
            allowed.shutdown(Shutdown::Write).unwrap();
            let mut body = Vec::new();
            allowed.read_to_end(&mut body).unwrap();
            assert_eq!(body, b"echo:core-bridge");

            let mut denied = TcpStream::connect(proxy_addr).unwrap();
            denied
                .write_all(
                    b"CONNECT denied.example.com:443 HTTP/1.1\r\nHost: denied.example.com:443\r\n\r\n",
                )
                .unwrap();
            assert!(read_http_response_head(&mut denied).starts_with(HTTP_403_PREFIX));

            println!("CORE_BRIDGE_CHILD_READY:{}", std::process::id());
            let _ = io::stdout().flush();
            let mut buf = [0_u8; 16];
            let _ = io::stdin().read(&mut buf);
            panic!("bridged child exited stdin wait without forwarded SIGTERM");
        }

        assert!(maybe_run_bridge_cli(BRIDGE_CLI_FLAG, &[OsString::from("--other")]).is_none());
        assert!(
            maybe_run_bridge_cli(BRIDGE_CLI_FLAG, &[OsString::from(BRIDGE_CLI_FLAG)])
                .unwrap()
                .is_err()
        );
        assert!(maybe_run_bridge_cli(
            BRIDGE_CLI_FLAG,
            &[
                OsString::from(BRIDGE_CLI_FLAG),
                OsString::from("/tmp/s.sock"),
                OsString::from("bad-sep"),
                OsString::from("/bin/true"),
            ]
        )
        .unwrap()
        .is_err());

        let upstream = start_local_echo_upstream();
        let dir = tempfile::tempdir().unwrap();
        let sock_path = dir.path().join("bridge-e2e.sock");
        let server = HostEgressServer::start_with_fixed_upstream(
            &sock_path,
            allow_api(),
            upstream.addr,
            None,
        )
        .unwrap();

        let code = run_loopback_bridge_with_signal_forwarding(
            &sock_path,
            OsStr::new("/bin/sh"),
            &[OsString::from("-c"), OsString::from("exit 42")],
            false,
        )
        .unwrap();
        assert_eq!(code, 42);

        let mut bridge_proc = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "egress_proxy::tests::loopback_bridge_and_maybe_run_bridge_cli_end_to_end_and_sigterm",
                "--nocapture",
            ])
            .env(BRIDGE_CLI_SOCKET_ENV, &sock_path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap();

        let _keep_stdin_open = bridge_proc.stdin.take().unwrap();
        let mut reader = BufReader::new(bridge_proc.stdout.take().unwrap());
        let mut child_pid: Option<libc::pid_t> = None;
        let mut line = String::new();
        while reader.read_line(&mut line).unwrap() > 0 {
            if let Some(pid_text) = line.trim().strip_prefix("CORE_BRIDGE_CHILD_READY:") {
                child_pid = Some(pid_text.parse().unwrap());
                break;
            }
            line.clear();
        }
        let child_pid = child_pid.expect("bridged child never signaled readiness");

        // SAFETY: `bridge_proc` has not been waited yet, so its PID is valid.
        assert_eq!(
            unsafe { libc::kill(bridge_proc.id() as libc::pid_t, libc::SIGTERM) },
            0
        );
        let status = bridge_proc.wait().unwrap();
        assert_eq!(status.code(), Some(128 + libc::SIGTERM));

        // SAFETY: `kill(pid, 0)` only probes process existence.
        assert_ne!(unsafe { libc::kill(child_pid, 0) }, 0);
        assert_eq!(io::Error::last_os_error().raw_os_error(), Some(libc::ESRCH));

        let stats = server.stats();
        assert_eq!(stats.allowed, 1);
        assert_eq!(stats.alarmed, 1);
    }

    /// Fills this process's table, whose limit it lowers first, and returns
    /// what fills it. Each test runs in a process of its own, so the lowered
    /// limit is the test's alone.
    fn fill_descriptors() -> Vec<OwnedFd> {
        let mut limit = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        // SAFETY: both calls read or fill exactly this structure.
        unsafe {
            assert_eq!(libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit), 0);
            limit.rlim_cur = 256.min(limit.rlim_max);
            assert_eq!(libc::setrlimit(libc::RLIMIT_NOFILE, &limit), 0);
        }
        let mut held = vec![OwnedFd::from(fs::File::open("/dev/null").unwrap())];
        loop {
            // SAFETY: fcntl returns one new descriptor, owned here.
            let copy = unsafe { libc::fcntl(held[0].as_raw_fd(), libc::F_DUPFD_CLOEXEC, 0) };
            if copy < 0 {
                let error = io::Error::last_os_error();
                assert!(crate::descriptor_limit::is_exhaustion(&error), "{error}");
                return held;
            }
            // SAFETY: fcntl just returned it, and nothing else owns it.
            held.push(unsafe { OwnedFd::from_raw_fd(copy) });
        }
    }

    #[test]
    fn the_proxy_pauses_on_a_full_table_and_serves_once_a_descriptor_frees() {
        let dir = tempfile::tempdir().unwrap();
        let sock_path = dir.path().join("full-table.sock");
        let listener = bind_private_unix_socket(&sock_path).unwrap();
        let shutdown = Arc::new(ShutdownSignal::new().unwrap());
        let shared = Arc::new(ServerShared {
            policy: allow_api(),
            on_event: None,
            plain_handler: None,
            upstream: UpstreamMode::CustomResolver(Arc::new(|_host, _port| {
                panic!("a malformed request reached name resolution")
            })),
            local_networks: Arc::new(local_networks),
            routes: Arc::new(kernel_route),
            expected_peer_uid: effective_uid(),
            allowed_count: AtomicU64::new(0),
            silent_denied_count: AtomicU64::new(0),
            alarmed_count: AtomicU64::new(0),
            retained_events: Mutex::new(VecDeque::new()),
            workers: Arc::new(WorkerRegistry::new()),
        });
        let mut caller = UnixStream::connect(&sock_path).unwrap();
        // Not UTF-8, so refused before any name is looked up.
        caller.write_all(b"\xff\r\n\r\n").unwrap();
        let held = fill_descriptors();
        let accept_shutdown = Arc::clone(&shutdown);
        let accept_shared = Arc::clone(&shared);
        // Started only now, so its first accept finds the table full.
        let accepting = thread::Builder::new()
            .name("seeddesk-egress-proxy-accept".to_owned())
            .spawn(move || run_proxy_accept_loop(listener, accept_shutdown, accept_shared))
            .unwrap();
        let guard = seeddesk_test_seal::hang_guard::deadline(Duration::from_secs(120));
        assert!(
            crate::descriptor_limit::listener_pauses::await_pause(&|| {
                seeddesk_test_seal::hang_guard::remaining(guard)
            }),
            "the proxy never paused for want of descriptors"
        );
        drop(held);
        caller
            .set_read_timeout(Some(Duration::from_secs(120)))
            .unwrap();
        let mut answer = String::new();
        caller.read_to_string(&mut answer).unwrap();
        assert!(answer.starts_with(HTTP_403_PREFIX), "{answer:?}");

        shutdown.signal();
        accepting.join().unwrap();
        shared.workers.shutdown_and_join_all();
    }

    #[test]
    fn plain_http_handler_receives_large_head_and_leftover_while_connect_keeps_8k_limit() {
        let dir = tempfile::tempdir().unwrap();
        let sock_path = dir.path().join("plain-handler.sock");
        let handler: PlainHttpHandler = Arc::new(|req, mut stream, _ctx| {
            let reply = format!(
                "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n{} {} {} {}",
                req.method,
                req.target,
                req.headers.len(),
                String::from_utf8_lossy(&req.leftover),
            );
            let _ = write_all_retry(&mut stream, reply.as_bytes());
            let _ = stream.shutdown(Shutdown::Both);
        });
        let server =
            HostEgressServer::start_with_plain_handler(&sock_path, allow_api(), None, handler)
                .unwrap();

        // A 12 KiB plain HTTP header exceeds the 8 KiB CONNECT limit and passes
        // through to the plain handler with its leftover body bytes intact.
        let long_header = "a".repeat(12 * 1024);
        let plain_request = format!(
            "POST /v1/responses HTTP/1.1\r\nHost: 127.0.0.1:3128\r\nAuthorization: Bearer {long_header}\r\nContent-Length: 4\r\n\r\nbody"
        );
        let mut client = UnixStream::connect(&sock_path).unwrap();
        client.write_all(plain_request.as_bytes()).unwrap();
        let mut response = String::new();
        client.read_to_string(&mut response).unwrap();
        assert!(
            response.ends_with("\r\n\r\nPOST /v1/responses 3 body"),
            "{response:?}"
        );

        // CONNECT still enforces the 8 KiB header limit even with a plain handler.
        let oversized_connect = format!(
            "CONNECT api.example.com:443 HTTP/1.1\r\nHost: api.example.com:443\r\nX-Pad: {}\r\n\r\n",
            "x".repeat(MAX_CONNECT_HEADER_BYTES)
        );
        let (_, head) = send_connect(&sock_path, oversized_connect.as_bytes());
        assert!(head.starts_with(HTTP_403_PREFIX), "{head:?}");
        assert_eq!(server.stats().alarmed, 1);
    }

    #[test]
    fn parse_bridge_cli_args_supports_optional_port_and_no_proxy_loopback() {
        let with_port = [
            OsString::from("/run/egress.sock"),
            OsString::from("--port"),
            OsString::from("3128"),
            OsString::from("--"),
            OsString::from("/usr/bin/env"),
            OsString::from("arg1"),
        ];
        let parsed = parse_bridge_cli_args(BRIDGE_CLI_FLAG, &with_port).unwrap();
        assert_eq!(parsed.socket_path, Path::new("/run/egress.sock"));
        assert_eq!(parsed.port, Some(3128));
        assert_eq!(parsed.program, OsStr::new("/usr/bin/env"));
        assert_eq!(parsed.program_args, &[OsString::from("arg1")]);

        let without_port = [
            OsString::from("/run/egress.sock"),
            OsString::from("--"),
            OsString::from("/bin/true"),
        ];
        let parsed_default = parse_bridge_cli_args(BRIDGE_CLI_FLAG, &without_port).unwrap();
        assert_eq!(parsed_default.port, None);

        for invalid in [
            vec!["/run/egress.sock", "--port", "0", "--", "/bin/true"],
            vec!["/run/egress.sock", "--port", "03128", "--", "/bin/true"],
            vec!["/run/egress.sock", "--port", "abc", "--", "/bin/true"],
            vec!["/run/egress.sock", "--port", "3128", "/bin/true"],
        ] {
            let os: Vec<OsString> = invalid.into_iter().map(OsString::from).collect();
            assert!(
                parse_bridge_cli_args(BRIDGE_CLI_FLAG, &os).is_err(),
                "expected invalid bridge args to be rejected: {os:?}"
            );
        }

        let dir = tempfile::tempdir().unwrap();
        let sock_path = dir.path().join("fixed-port.sock");
        let _listener = UnixListener::bind(&sock_path).unwrap();
        let mut last_error = None;
        let mut code = None;
        for _ in 0..8 {
            let probe = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
            let chosen_port = probe.local_addr().unwrap().port();
            drop(probe);
            match run_loopback_bridge_on_port_with_signal_forwarding(
                &sock_path,
                Some(chosen_port),
                OsStr::new("/bin/sh"),
                &[
                    OsString::from("-c"),
                    OsString::from(format!(
                        "test \"$HTTPS_PROXY\" = \"http://127.0.0.1:{chosen_port}\" && test \"$NO_PROXY\" = \"127.0.0.1\" && test \"$no_proxy\" = \"127.0.0.1\""
                    )),
                ],
                false,
            ) {
                Ok(status) => {
                    code = Some(status);
                    break;
                }
                Err(error)
                    if error
                        .chain()
                        .any(|cause| {
                            cause
                                .downcast_ref::<io::Error>()
                                .is_some_and(|io_err| io_err.kind() == io::ErrorKind::AddrInUse)
                        }) =>
                {
                    last_error = Some(error);
                }
                Err(error) => panic!("unexpected fixed-port bridge error: {error:#}"),
            }
        }
        assert_eq!(
            code.unwrap_or_else(|| panic!("could not bind a free port: {last_error:?}")),
            0
        );
    }
}
