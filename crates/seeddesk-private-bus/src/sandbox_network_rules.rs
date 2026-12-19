//! This computer's own addresses, closed to a sandbox with internet access.
//!
//! Pasta connects such a sandbox to the internet and to the local network of
//! the interface this computer's default route leaves through. The program
//! inside could otherwise still reach this computer itself at any of its
//! other addresses (a container bridge, a VPN or Tailscale address, a second
//! network card) and the networks of the interfaces that carry no default
//! route. The holder therefore writes an nf_tables chain into the sandbox's
//! own network namespace that refuses every address of this computer and
//! every such network ([`rules`]). The chain hangs on the output hook, which
//! sees every packet the program sends, whatever route and interface the
//! kernel chose for it. Packets leaving through the namespace's loopback are
//! accepted first, so the sandbox's own addresses keep working, pasta's copy
//! of this computer's address among them, and the sandbox's nameserver
//! ([`app_sandbox_launch::NAMESERVER`]) is accepted ahead of every refusal,
//! also on a computer with a link-local network of its own. Everything else
//! addressed to `127.0.0.0/8` or `::1` is refused, because it can only be
//! meant for this computer's loopback. A refused
//! destination fails at once: a TCP connection with "connection refused",
//! anything else sent with "operation not permitted".
//!
//! The table, its two chains and all their rules are written as one
//! nf_tables batch ([`batch`]), which the kernel applies as one transaction:
//! the chain is never half written, and writing it again replaces the old
//! set at once. The batch goes to the kernel in one send, which bounds how
//! many refusals a computer can have; past that every internet app's start
//! fails closed with the kernel's reason.
//!
//! A short-lived helper writes the chain: this executable started with
//! [`SANDBOX_NETWORK_RULES_ARGUMENT`](crate::app_sandbox_bus::SANDBOX_NETWORK_RULES_ARGUMENT), which joins the user namespace owning
//! the sandbox's network namespace and then that network namespace, and keeps
//! `CAP_NET_ADMIN` there across `exec` as an ambient capability. The holder
//! computes the refusals on the host and keeps them current while the program
//! runs ([`NetworkGuard`]): it listens for the host's address and route
//! changes, and whenever the set changed it tells the helper the whole new
//! set. It is the only writer, so the set it last applied is the namespace's.

use crate::app_sandbox_bus::{START, START_TIMEOUT};
use seeddesk_core::{
    app_sandbox_launch,
    egress_proxy::{local_networks, LocalNetwork},
};
use std::{
    collections::BTreeSet,
    ffi::OsString,
    fmt,
    io::{self, Read, Write},
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    os::{
        fd::{AsFd, AsRawFd, FromRawFd, OwnedFd, RawFd},
        unix::process::CommandExt,
    },
    path::PathBuf,
    process::{Command, Stdio},
    sync::Arc,
    thread::JoinHandle,
};

const MAX_REFUSALS_BYTES: u64 = 64 * 1024;

// From `linux/capability.h`, which `libc` does not carry.
const CAP_NET_ADMIN: u32 = 12;
const LINUX_CAPABILITY_VERSION_3: u32 = 0x2008_0522;

// From `linux/netfilter/nf_tables.h`, whose attribute numbers `libc` does
// not carry.
const NFTA_TABLE_NAME: u16 = 1;
const NFTA_CHAIN_TABLE: u16 = 1;
const NFTA_CHAIN_NAME: u16 = 3;
const NFTA_CHAIN_HOOK: u16 = 4;
const NFTA_CHAIN_POLICY: u16 = 5;
const NFTA_CHAIN_TYPE: u16 = 7;
const NFTA_HOOK_HOOKNUM: u16 = 1;
const NFTA_HOOK_PRIORITY: u16 = 2;
const NFTA_RULE_TABLE: u16 = 1;
const NFTA_RULE_CHAIN: u16 = 2;
const NFTA_RULE_EXPRESSIONS: u16 = 4;
const NFTA_LIST_ELEM: u16 = 1;
const NFTA_EXPR_NAME: u16 = 1;
const NFTA_EXPR_DATA: u16 = 2;
const NFTA_META_DREG: u16 = 1;
const NFTA_META_KEY: u16 = 2;
const NFTA_PAYLOAD_DREG: u16 = 1;
const NFTA_PAYLOAD_BASE: u16 = 2;
const NFTA_PAYLOAD_OFFSET: u16 = 3;
const NFTA_PAYLOAD_LEN: u16 = 4;
const NFTA_BITWISE_SREG: u16 = 1;
const NFTA_BITWISE_DREG: u16 = 2;
const NFTA_BITWISE_LEN: u16 = 3;
const NFTA_BITWISE_MASK: u16 = 4;
const NFTA_BITWISE_XOR: u16 = 5;
const NFTA_CMP_SREG: u16 = 1;
const NFTA_CMP_OP: u16 = 2;
const NFTA_CMP_DATA: u16 = 3;
const NFTA_DATA_VALUE: u16 = 1;
const NFTA_DATA_VERDICT: u16 = 2;
const NFTA_VERDICT_CODE: u16 = 1;
const NFTA_VERDICT_CHAIN: u16 = 2;
const NFTA_IMMEDIATE_DREG: u16 = 1;
const NFTA_IMMEDIATE_DATA: u16 = 2;
const NFTA_REJECT_TYPE: u16 = 1;

/// The table every sandbox with internet access holds, its chain on the
/// output hook and the chain that refuses what that one sends it.
const TABLE: &str = "seeddesk";
const OUT_CHAIN: &str = "out";
const REFUSE_CHAIN: &str = "refuse";
/// Loopback is the first interface of every network namespace.
const LOOPBACK_INDEX: u32 = 1;
const IPV4_DESTINATION_OFFSET: u32 = 16;
const IPV6_DESTINATION_OFFSET: u32 = 24;

/// Netlink flags: a request; one that creates or keeps what it names; and a
/// rule put at the end of its chain, so the batch's order is the chain's.
const REQUEST: u16 = libc::NLM_F_REQUEST as u16;
const CREATE: u16 = (libc::NLM_F_REQUEST | libc::NLM_F_CREATE) as u16;
const APPEND: u16 = (libc::NLM_F_REQUEST | libc::NLM_F_CREATE | libc::NLM_F_APPEND) as u16;
const ACKNOWLEDGE: u16 = libc::NLM_F_ACK as u16;

const NETLINK_HEADER_BYTES: usize = 16;
const RTMSG_BYTES: usize = 12;
const IFADDRMSG_BYTES: usize = 8;
const RECEIVE_BYTES: usize = 32 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Rule {
    /// The destination network's first address.
    pub(crate) destination: IpAddr,
    pub(crate) prefix_len: u8,
}

fn width(ip: IpAddr) -> u8 {
    if ip.is_ipv4() {
        32
    } else {
        128
    }
}

fn mask(ip: IpAddr, prefix_len: u8) -> Vec<u8> {
    match ip {
        IpAddr::V4(_) => u32::MAX
            .checked_shl(32 - u32::from(prefix_len.min(32)))
            .unwrap_or(0)
            .to_be_bytes()
            .to_vec(),
        IpAddr::V6(_) => u128::MAX
            .checked_shl(128 - u32::from(prefix_len.min(128)))
            .unwrap_or(0)
            .to_be_bytes()
            .to_vec(),
    }
}

fn masked(ip: IpAddr, prefix_len: u8) -> IpAddr {
    let mask = mask(ip, prefix_len);
    match ip {
        IpAddr::V4(v4) => {
            let mut octets = v4.octets();
            for (octet, mask) in octets.iter_mut().zip(mask) {
                *octet &= mask;
            }
            IpAddr::V4(Ipv4Addr::from(octets))
        }
        IpAddr::V6(v6) => {
            let mut octets = v6.octets();
            for (octet, mask) in octets.iter_mut().zip(mask) {
                *octet &= mask;
            }
            IpAddr::V6(Ipv6Addr::from(octets))
        }
    }
}

impl Rule {
    pub(crate) fn refuse(address: IpAddr, prefix_len: u8) -> Self {
        let prefix_len = prefix_len.min(width(address));
        Self {
            destination: masked(address, prefix_len),
            prefix_len,
        }
    }
}

impl fmt::Display for Rule {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}/{}", self.destination, self.prefix_len)
    }
}

/// Refuses every host address and network except loopback (handled in [`chain_rules`] for non-lo
/// oif) and main-table default-route interface prefixes (including `fe80::/64`), which pasta
/// assigns to the sandbox for internet access.
pub(crate) fn rules(
    host: &[LocalNetwork],
    default_route_prefixes: &[LocalNetwork],
) -> BTreeSet<Rule> {
    let open = default_route_prefixes
        .iter()
        .map(|network| Rule::refuse(network.address(), network.prefix_len()))
        .collect::<BTreeSet<_>>();
    let mut rules = BTreeSet::new();
    for network in host {
        let address = network.address();
        if address.is_loopback() {
            continue;
        }
        // Refuse the host's own IP even if its single-address prefix belongs to a default-route
        // interface.
        rules.insert(Rule::refuse(address, width(address)));
        let network = Rule::refuse(address, network.prefix_len());
        if !open.contains(&network) {
            rules.insert(network);
        }
    }
    rules
}

pub(crate) type HostReader = Arc<dyn Fn() -> io::Result<BTreeSet<Rule>> + Send + Sync>;

pub(crate) fn host_rules() -> io::Result<BTreeSet<Rule>> {
    Ok(rules(&local_networks()?, &default_route_prefixes()?))
}

fn align(length: usize) -> usize {
    (length + 3) & !3
}

fn push_attribute(message: &mut Vec<u8>, kind: u16, value: &[u8]) {
    let length = u16::try_from(4 + value.len()).expect("a netlink attribute fits its length");
    message.extend_from_slice(&length.to_ne_bytes());
    message.extend_from_slice(&kind.to_ne_bytes());
    message.extend_from_slice(value);
    message.resize(align(message.len()), 0);
}

fn push_nested(message: &mut Vec<u8>, kind: u16, fill: impl FnOnce(&mut Vec<u8>)) {
    let start = message.len();
    message.extend_from_slice(&[0; 4]);
    fill(message);
    let length = u16::try_from(message.len() - start).expect("a netlink attribute fits its length");
    message[start..start + 2].copy_from_slice(&length.to_ne_bytes());
    let kind = kind | libc::NLA_F_NESTED as u16;
    message[start + 2..start + 4].copy_from_slice(&kind.to_ne_bytes());
}

fn push_be32(message: &mut Vec<u8>, kind: u16, value: u32) {
    push_attribute(message, kind, &value.to_be_bytes());
}

fn push_string(message: &mut Vec<u8>, kind: u16, text: &str) {
    let mut value = text.as_bytes().to_vec();
    value.push(0);
    push_attribute(message, kind, &value);
}

fn netlink_message(kind: u16, flags: u16, sequence: u32, body: &[u8]) -> Vec<u8> {
    let length = u32::try_from(NETLINK_HEADER_BYTES + body.len())
        .expect("a netlink message fits its length");
    let mut message = Vec::with_capacity(NETLINK_HEADER_BYTES + body.len());
    message.extend_from_slice(&length.to_ne_bytes());
    message.extend_from_slice(&kind.to_ne_bytes());
    message.extend_from_slice(&flags.to_ne_bytes());
    message.extend_from_slice(&sequence.to_ne_bytes());
    message.extend_from_slice(&0_u32.to_ne_bytes());
    message.extend_from_slice(body);
    message
}

fn ip_octets(ip: IpAddr) -> Vec<u8> {
    match ip {
        IpAddr::V4(v4) => v4.octets().to_vec(),
        IpAddr::V6(v6) => v6.octets().to_vec(),
    }
}

fn nftables(message: libc::c_int) -> u16 {
    ((libc::NFNL_SUBSYS_NFTABLES << 8) | message) as u16
}

fn nfgenmsg(family: libc::c_int, resource: u16) -> Vec<u8> {
    let mut body = vec![family as u8, libc::NFNETLINK_V0 as u8];
    body.extend_from_slice(&resource.to_be_bytes());
    body
}

fn expression(expressions: &mut Vec<u8>, name: &str, data: impl FnOnce(&mut Vec<u8>)) {
    push_nested(expressions, NFTA_LIST_ELEM, |element| {
        push_string(element, NFTA_EXPR_NAME, name);
        push_nested(element, NFTA_EXPR_DATA, data);
    });
}

fn meta(expressions: &mut Vec<u8>, key: libc::c_int) {
    expression(expressions, "meta", |data| {
        push_be32(data, NFTA_META_KEY, key as u32);
        push_be32(data, NFTA_META_DREG, libc::NFT_REG_1 as u32);
    });
}

fn payload(expressions: &mut Vec<u8>, offset: u32, length: u32) {
    expression(expressions, "payload", |data| {
        push_be32(data, NFTA_PAYLOAD_DREG, libc::NFT_REG_1 as u32);
        push_be32(
            data,
            NFTA_PAYLOAD_BASE,
            libc::NFT_PAYLOAD_NETWORK_HEADER as u32,
        );
        push_be32(data, NFTA_PAYLOAD_OFFSET, offset);
        push_be32(data, NFTA_PAYLOAD_LEN, length);
    });
}

fn bitwise(expressions: &mut Vec<u8>, mask: &[u8]) {
    let length = u32::try_from(mask.len()).expect("a mask fits a register");
    expression(expressions, "bitwise", |data| {
        push_be32(data, NFTA_BITWISE_SREG, libc::NFT_REG_1 as u32);
        push_be32(data, NFTA_BITWISE_DREG, libc::NFT_REG_1 as u32);
        push_be32(data, NFTA_BITWISE_LEN, length);
        push_nested(data, NFTA_BITWISE_MASK, |value| {
            push_attribute(value, NFTA_DATA_VALUE, mask);
        });
        push_nested(data, NFTA_BITWISE_XOR, |value| {
            push_attribute(value, NFTA_DATA_VALUE, &vec![0; mask.len()]);
        });
    });
}

fn equals(expressions: &mut Vec<u8>, value: &[u8]) {
    expression(expressions, "cmp", |data| {
        push_be32(data, NFTA_CMP_SREG, libc::NFT_REG_1 as u32);
        push_be32(data, NFTA_CMP_OP, libc::NFT_CMP_EQ as u32);
        push_nested(data, NFTA_CMP_DATA, |data| {
            push_attribute(data, NFTA_DATA_VALUE, value);
        });
    });
}

fn verdict(expressions: &mut Vec<u8>, code: libc::c_int, chain: Option<&str>) {
    expression(expressions, "immediate", |data| {
        push_be32(data, NFTA_IMMEDIATE_DREG, libc::NFT_REG_VERDICT as u32);
        push_nested(data, NFTA_IMMEDIATE_DATA, |data| {
            push_nested(data, NFTA_DATA_VERDICT, |verdict| {
                push_be32(verdict, NFTA_VERDICT_CODE, code as u32);
                if let Some(chain) = chain {
                    push_string(verdict, NFTA_VERDICT_CHAIN, chain);
                }
            });
        });
    });
}

fn reject_with_tcp_reset(expressions: &mut Vec<u8>) {
    expression(expressions, "reject", |data| {
        push_be32(data, NFTA_REJECT_TYPE, libc::NFT_REJECT_TCP_RST as u32);
    });
}

fn refusal(rule: &Rule) -> Vec<u8> {
    let (family, offset) = match rule.destination {
        IpAddr::V4(_) => (libc::NFPROTO_IPV4, IPV4_DESTINATION_OFFSET),
        IpAddr::V6(_) => (libc::NFPROTO_IPV6, IPV6_DESTINATION_OFFSET),
    };
    let network = ip_octets(rule.destination);
    let length = u32::try_from(network.len()).expect("an address fits a register");
    let mut expressions = Vec::new();
    meta(&mut expressions, libc::NFT_META_NFPROTO);
    equals(&mut expressions, &[family as u8]);
    payload(&mut expressions, offset, length);
    if rule.prefix_len < width(rule.destination) {
        bitwise(&mut expressions, &mask(rule.destination, rule.prefix_len));
    }
    equals(&mut expressions, &network);
    verdict(&mut expressions, libc::NFT_JUMP, Some(REFUSE_CHAIN));
    expressions
}

fn chain_rules(refusals: &[Rule]) -> Vec<(&'static str, Vec<u8>)> {
    let mut rules = Vec::new();
    // What reaches the refusing chain: a TCP connection is reset, so it fails
    // at once with "connection refused"; everything else is dropped, so its
    // send fails with "operation not permitted".
    let mut tcp = Vec::new();
    meta(&mut tcp, libc::NFT_META_L4PROTO);
    equals(&mut tcp, &[libc::IPPROTO_TCP as u8]);
    reject_with_tcp_reset(&mut tcp);
    rules.push((REFUSE_CHAIN, tcp));
    let mut rest = Vec::new();
    verdict(&mut rest, libc::NF_DROP, None);
    rules.push((REFUSE_CHAIN, rest));
    // Accept loopback first so sandbox-local and pasta-copied host addresses keep working.
    let mut loopback = Vec::new();
    meta(&mut loopback, libc::NFT_META_OIF);
    equals(&mut loopback, &LOOPBACK_INDEX.to_ne_bytes());
    verdict(&mut loopback, libc::NF_ACCEPT, None);
    rules.push((OUT_CHAIN, loopback));
    // Accept the sandbox nameserver before refusals in case it falls in a refused host link-local
    // prefix.
    let nameserver = app_sandbox_launch::NAMESERVER
        .parse::<Ipv4Addr>()
        .expect("the sandbox's nameserver is an IPv4 address");
    let mut resolver = Vec::new();
    meta(&mut resolver, libc::NFT_META_NFPROTO);
    equals(&mut resolver, &[libc::NFPROTO_IPV4 as u8]);
    payload(&mut resolver, IPV4_DESTINATION_OFFSET, 4);
    equals(&mut resolver, &nameserver.octets());
    verdict(&mut resolver, libc::NF_ACCEPT, None);
    rules.push((OUT_CHAIN, resolver));
    // Refuse remaining loopback traffic because not all pasta releases drop it.
    rules.push((
        OUT_CHAIN,
        refusal(&Rule::refuse(Ipv4Addr::new(127, 0, 0, 0).into(), 8)),
    ));
    rules.push((
        OUT_CHAIN,
        refusal(&Rule::refuse(Ipv6Addr::LOCALHOST.into(), 128)),
    ));
    rules.extend(refusals.iter().map(|rule| (OUT_CHAIN, refusal(rule))));
    rules
}

pub(crate) struct Batch {
    pub(crate) bytes: Vec<u8>,
    /// The sequence number of the batch's last rule, the only message that
    /// asks for an acknowledgement.
    pub(crate) last_rule: u32,
}

const BEGIN_SEQUENCE: u32 = 1;

/// Only the last rule requests NLM_F_ACK; errors arrive regardless, and acking every rule overflows
/// the recv buffer.
pub(crate) fn batch(refusals: &[Rule]) -> Batch {
    let table = || {
        let mut body = nfgenmsg(libc::NFPROTO_INET, 0);
        push_string(&mut body, NFTA_RULE_TABLE, TABLE);
        body
    };
    let named_chain = |chain: &str| {
        let mut body = table();
        push_string(&mut body, NFTA_RULE_CHAIN, chain);
        body
    };
    let subsystem = libc::NFNL_SUBSYS_NFTABLES as u16;
    let mut messages = vec![(
        libc::NFNL_MSG_BATCH_BEGIN as u16,
        REQUEST,
        nfgenmsg(libc::AF_UNSPEC, subsystem),
    )];
    let mut new_table = nfgenmsg(libc::NFPROTO_INET, 0);
    push_string(&mut new_table, NFTA_TABLE_NAME, TABLE);
    messages.push((nftables(libc::NFT_MSG_NEWTABLE), CREATE, new_table));
    // A chain message names its chain with NFTA_CHAIN_NAME, a rule message
    // with NFTA_RULE_CHAIN, whose numbers differ.
    let chain = |name: &str| {
        let mut body = nfgenmsg(libc::NFPROTO_INET, 0);
        push_string(&mut body, NFTA_CHAIN_TABLE, TABLE);
        push_string(&mut body, NFTA_CHAIN_NAME, name);
        body
    };
    messages.push((
        nftables(libc::NFT_MSG_NEWCHAIN),
        CREATE,
        chain(REFUSE_CHAIN),
    ));
    let mut out = chain(OUT_CHAIN);
    push_nested(&mut out, NFTA_CHAIN_HOOK, |hook| {
        push_be32(hook, NFTA_HOOK_HOOKNUM, libc::NF_INET_LOCAL_OUT as u32);
        push_be32(hook, NFTA_HOOK_PRIORITY, 0);
    });
    push_be32(&mut out, NFTA_CHAIN_POLICY, libc::NF_ACCEPT as u32);
    push_string(&mut out, NFTA_CHAIN_TYPE, "filter");
    messages.push((nftables(libc::NFT_MSG_NEWCHAIN), CREATE, out));
    // A rule deletion naming its chain and no handle empties the chain.
    for emptied in [REFUSE_CHAIN, OUT_CHAIN] {
        messages.push((
            nftables(libc::NFT_MSG_DELRULE),
            REQUEST,
            named_chain(emptied),
        ));
    }
    for (chain, expressions) in chain_rules(refusals) {
        let mut body = named_chain(chain);
        push_nested(&mut body, NFTA_RULE_EXPRESSIONS, |list| {
            list.extend_from_slice(&expressions);
        });
        messages.push((nftables(libc::NFT_MSG_NEWRULE), APPEND, body));
    }
    let last = messages.len() - 1;
    messages[last].1 |= ACKNOWLEDGE;
    messages.push((
        libc::NFNL_MSG_BATCH_END as u16,
        REQUEST,
        nfgenmsg(libc::AF_UNSPEC, subsystem),
    ));
    let mut bytes = Vec::new();
    for (sequence, (kind, flags, body)) in (BEGIN_SEQUENCE..).zip(&messages) {
        bytes.extend_from_slice(&netlink_message(*kind, *flags, sequence, body));
    }
    Batch {
        bytes,
        last_rule: BEGIN_SEQUENCE
            + u32::try_from(last).expect("a batch's messages fit their count"),
    }
}

fn netlink_socket(protocol: libc::c_int, groups: u32) -> io::Result<OwnedFd> {
    // SAFETY: socket has no memory preconditions; the result is checked.
    let raw = unsafe {
        libc::socket(
            libc::AF_NETLINK,
            libc::SOCK_RAW | libc::SOCK_CLOEXEC,
            protocol,
        )
    };
    if raw < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `raw` is a fresh descriptor this function alone owns.
    let socket = unsafe { OwnedFd::from_raw_fd(raw) };
    if groups != 0 {
        // SAFETY: an all-zero sockaddr_nl is a valid value of the type.
        let mut address: libc::sockaddr_nl = unsafe { std::mem::zeroed() };
        address.nl_family = libc::AF_NETLINK as libc::sa_family_t;
        address.nl_groups = groups;
        // SAFETY: the address points at a live sockaddr_nl of the given size.
        let bound = unsafe {
            libc::bind(
                socket.as_raw_fd(),
                std::ptr::from_ref(&address).cast(),
                std::mem::size_of::<libc::sockaddr_nl>() as libc::socklen_t,
            )
        };
        if bound < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(socket)
}

fn set_option(
    socket: &OwnedFd,
    level: libc::c_int,
    name: libc::c_int,
    value: libc::c_int,
) -> io::Result<()> {
    // SAFETY: the value is a live c_int of the given size.
    let set = unsafe {
        libc::setsockopt(
            socket.as_raw_fd(),
            level,
            name,
            std::ptr::from_ref(&value).cast(),
            std::mem::size_of::<libc::c_int>() as libc::socklen_t,
        )
    };
    if set < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn send_to_kernel(socket: &OwnedFd, message: &[u8]) -> io::Result<()> {
    // SAFETY: an all-zero sockaddr_nl is a valid value of the type; nl_pid 0
    // addresses the kernel.
    let mut kernel: libc::sockaddr_nl = unsafe { std::mem::zeroed() };
    kernel.nl_family = libc::AF_NETLINK as libc::sa_family_t;
    loop {
        // SAFETY: the message and the address are live for their given lengths.
        let sent = unsafe {
            libc::sendto(
                socket.as_raw_fd(),
                message.as_ptr().cast(),
                message.len(),
                0,
                std::ptr::from_ref(&kernel).cast(),
                std::mem::size_of::<libc::sockaddr_nl>() as libc::socklen_t,
            )
        };
        if sent >= 0 {
            return if sent as usize == message.len() {
                Ok(())
            } else {
                Err(io::Error::other(
                    "the kernel took part of a netlink request",
                ))
            };
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

fn receive(socket: &OwnedFd, buffer: &mut [u8]) -> io::Result<usize> {
    loop {
        // SAFETY: the buffer is live and writable for its whole length.
        let read = unsafe {
            libc::recv(
                socket.as_raw_fd(),
                buffer.as_mut_ptr().cast(),
                buffer.len(),
                libc::MSG_TRUNC,
            )
        };
        if read >= 0 {
            let read = read as usize;
            return if read > buffer.len() {
                Err(io::Error::other("a netlink answer did not fit"))
            } else {
                Ok(read)
            };
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

struct Message<'a> {
    kind: u16,
    sequence: u32,
    body: &'a [u8],
}

fn malformed() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "a netlink answer is malformed")
}

fn messages(mut bytes: &[u8]) -> io::Result<Vec<Message<'_>>> {
    let mut messages = Vec::new();
    while !bytes.is_empty() {
        let header = bytes.get(..NETLINK_HEADER_BYTES).ok_or_else(malformed)?;
        let length = u32::from_ne_bytes(header[0..4].try_into().expect("four bytes")) as usize;
        if length < NETLINK_HEADER_BYTES || length > bytes.len() {
            return Err(malformed());
        }
        messages.push(Message {
            kind: u16::from_ne_bytes([header[4], header[5]]),
            sequence: u32::from_ne_bytes(header[8..12].try_into().expect("four bytes")),
            body: &bytes[NETLINK_HEADER_BYTES..length],
        });
        bytes = &bytes[align(length).min(bytes.len())..];
    }
    Ok(messages)
}

/// The error number in an `NLMSG_ERROR` body: 0 for an acknowledgement.
fn error_number(body: &[u8]) -> io::Result<i32> {
    body.get(..4)
        .map(|value| i32::from_ne_bytes(value.try_into().expect("four bytes")))
        .ok_or_else(malformed)
}

fn attributes(mut bytes: &[u8]) -> io::Result<Vec<(u16, &[u8])>> {
    let mut attributes = Vec::new();
    while bytes.len() >= 4 {
        let length = usize::from(u16::from_ne_bytes([bytes[0], bytes[1]]));
        if length < 4 || length > bytes.len() {
            return Err(malformed());
        }
        let kind = u16::from_ne_bytes([bytes[2], bytes[3]]) & 0x3fff;
        attributes.push((kind, &bytes[4..length]));
        bytes = &bytes[align(length).min(bytes.len())..];
    }
    Ok(attributes)
}

fn attribute_u32(value: &[u8]) -> io::Result<u32> {
    Ok(u32::from_ne_bytes(
        value
            .get(..4)
            .ok_or_else(malformed)?
            .try_into()
            .expect("four bytes"),
    ))
}

fn dump(kind: u16, body: &[u8]) -> io::Result<Vec<(u16, Vec<u8>)>> {
    const SEQUENCE: u32 = 1;
    let socket = netlink_socket(libc::NETLINK_ROUTE, 0)?;
    let flags = (libc::NLM_F_REQUEST | libc::NLM_F_DUMP) as u16;
    send_to_kernel(&socket, &netlink_message(kind, flags, SEQUENCE, body))?;
    let mut buffer = vec![0_u8; RECEIVE_BYTES];
    let mut answers = Vec::new();
    loop {
        let read = receive(&socket, &mut buffer)?;
        for message in messages(&buffer[..read])? {
            if message.sequence != SEQUENCE {
                continue;
            }
            match i32::from(message.kind) {
                libc::NLMSG_DONE => return Ok(answers),
                libc::NLMSG_ERROR => {
                    return Err(io::Error::from_raw_os_error(-error_number(message.body)?));
                }
                _ => answers.push((message.kind, message.body.to_vec())),
            }
        }
    }
}

fn default_route_interfaces(routes: &[(u16, Vec<u8>)]) -> io::Result<BTreeSet<u32>> {
    let mut interfaces = BTreeSet::new();
    for (kind, body) in routes {
        if *kind != libc::RTM_NEWROUTE {
            continue;
        }
        let header = body.get(..RTMSG_BYTES).ok_or_else(malformed)?;
        let mut table = u32::from(header[4]);
        let mut found = Vec::new();
        let attributes = attributes(&body[RTMSG_BYTES..])?;
        for (attribute, value) in &attributes {
            match *attribute {
                libc::RTA_TABLE => table = attribute_u32(value)?,
                libc::RTA_OIF => found.push(attribute_u32(value)?),
                libc::RTA_MULTIPATH => {
                    // struct rtnexthop: length, flags, hops, interface index,
                    // then the nexthop's own attributes.
                    let mut hops = *value;
                    while hops.len() >= 8 {
                        let length = usize::from(u16::from_ne_bytes([hops[0], hops[1]]));
                        if length < 8 || length > hops.len() {
                            return Err(malformed());
                        }
                        found.push(attribute_u32(&hops[4..8])?);
                        hops = &hops[align(length).min(hops.len())..];
                    }
                }
                _ => {}
            }
        }
        if header[1] == 0 && table == u32::from(libc::RT_TABLE_MAIN) {
            interfaces.extend(found);
        }
    }
    Ok(interfaces)
}

fn interface_networks(
    addresses: &[(u16, Vec<u8>)],
    interfaces: &BTreeSet<u32>,
) -> io::Result<Vec<LocalNetwork>> {
    let mut networks = Vec::new();
    for (kind, body) in addresses {
        if *kind != libc::RTM_NEWADDR {
            continue;
        }
        // ifaddrmsg: family, prefix length, flags, scope, interface index.
        let header = body.get(..IFADDRMSG_BYTES).ok_or_else(malformed)?;
        if !interfaces.contains(&attribute_u32(&header[4..8])?) {
            continue;
        }
        let mut address = None;
        let mut local = None;
        for (attribute, value) in attributes(&body[IFADDRMSG_BYTES..])? {
            let ip = match value.len() {
                4 => IpAddr::V4(Ipv4Addr::from(
                    <[u8; 4]>::try_from(value).expect("four bytes"),
                )),
                16 => IpAddr::V6(Ipv6Addr::from(
                    <[u8; 16]>::try_from(value).expect("sixteen bytes"),
                )),
                _ => continue,
            };
            match attribute {
                libc::IFA_ADDRESS => address = Some(ip),
                libc::IFA_LOCAL => local = Some(ip),
                _ => {}
            }
        }
        // On a point-to-point link the address is the far end's; the local
        // one is this computer's.
        if let Some(ip) = local.or(address) {
            networks.push(LocalNetwork::new(ip, header[1]));
        }
    }
    Ok(networks)
}

pub(crate) fn default_route_prefixes() -> io::Result<Vec<LocalNetwork>> {
    let request = [0_u8; RTMSG_BYTES];
    let interfaces = default_route_interfaces(&dump(libc::RTM_GETROUTE, &request)?)?;
    if interfaces.is_empty() {
        return Ok(Vec::new());
    }
    let request = [0_u8; IFADDRMSG_BYTES];
    interface_networks(&dump(libc::RTM_GETADDR, &request)?, &interfaces)
}

#[cfg(test)]
fn acknowledgement(socket: &OwnedFd, sequence: u32, buffer: &mut [u8]) -> io::Result<()> {
    loop {
        let read = receive(socket, buffer)?;
        for message in messages(&buffer[..read])? {
            if i32::from(message.kind) == libc::NLMSG_ERROR && message.sequence == sequence {
                return match error_number(message.body)? {
                    0 => Ok(()),
                    error => Err(io::Error::from_raw_os_error(-error)),
                };
            }
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Step {
    GoOn,
    Written,
    Refused(i32),
}

/// Only last_rule's zero ack confirms the batch; kernel errors arrive under the failing message,
/// table, or batch-begin seq.
pub(crate) fn judge(kind: u16, sequence: u32, body: &[u8], last_rule: u32) -> io::Result<Step> {
    if i32::from(kind) != libc::NLMSG_ERROR {
        return Ok(Step::GoOn);
    }
    Ok(match error_number(body)? {
        0 if sequence == last_rule => Step::Written,
        0 => Step::GoOn,
        error => Step::Refused(error.saturating_neg()),
    })
}

/// Stop reading immediately once decided; after some refusals the kernel sends nothing further.
pub(crate) fn read_answers(
    mut next: impl FnMut(&mut [u8]) -> io::Result<usize>,
    last_rule: u32,
) -> io::Result<()> {
    let mut buffer = vec![0_u8; RECEIVE_BYTES];
    loop {
        let read = next(&mut buffer)?;
        for message in messages(&buffer[..read])? {
            match judge(message.kind, message.sequence, message.body, last_rule)? {
                Step::GoOn => {}
                Step::Written => return Ok(()),
                Step::Refused(error) => return Err(io::Error::from_raw_os_error(error)),
            }
        }
    }
}

/// Writes the sandbox's chain with `refusals` in the network namespace this
/// process is in, replacing what it held, in one transaction.
pub(crate) fn apply(refusals: &[Rule]) -> Result<(), String> {
    write_batch(&batch(refusals))
        .map_err(|error| format!("the sandbox's refusals could not be written ({error})"))
}

fn write_batch(batch: &Batch) -> io::Result<()> {
    let socket = netlink_socket(libc::NETLINK_NETFILTER, 0)?;
    // Errors come back without the request they answer.
    set_option(&socket, libc::SOL_NETLINK, libc::NETLINK_CAP_ACK, 1)?;
    // Kernel doubles SO_SNDBUF (capped at 2*wmem_max); larger sends minus 32 bytes fail with
    // EMSGSIZE.
    let length = libc::c_int::try_from(batch.bytes.len())
        .map_err(|_| io::Error::from_raw_os_error(libc::EMSGSIZE))?;
    set_option(&socket, libc::SOL_SOCKET, libc::SO_SNDBUF, length)?;
    send_to_kernel(&socket, &batch.bytes)?;
    read_answers(|buffer| receive(&socket, buffer), batch.last_rule)
}

pub(crate) fn refusals_text(refusals: &[Rule]) -> String {
    refusals
        .iter()
        .map(|rule| format!("refuse {rule}\n"))
        .collect()
}

fn parse_refusals(text: &str) -> Result<Vec<Rule>, String> {
    text.lines()
        .map(|line| {
            line.strip_prefix("refuse ")
                .and_then(|network| {
                    let (address, prefix_len) = network.split_once('/')?;
                    let address = address.parse::<IpAddr>().ok()?;
                    let prefix_len = prefix_len.parse::<u8>().ok()?;
                    (prefix_len <= width(address)).then(|| Rule::refuse(address, prefix_len))
                })
                .ok_or_else(|| format!("the rules helper was told something else: {line:?}"))
        })
        .collect()
}

/// The helper ([`SANDBOX_NETWORK_RULES_ARGUMENT`](crate::app_sandbox_bus::SANDBOX_NETWORK_RULES_ARGUMENT)): writes the chain with the
/// refusals its input names in the network namespace it was started in. Its
/// exit status says whether it did; the refusal goes to its error output.
pub(crate) fn run_helper() -> i32 {
    let mut text = String::new();
    let read = io::stdin()
        .take(MAX_REFUSALS_BYTES + 1)
        .read_to_string(&mut text);
    let outcome = match read {
        Err(error) => Err(format!(
            "the rules helper could not read its input ({error})"
        )),
        Ok(read) if read as u64 > MAX_REFUSALS_BYTES => {
            Err("the rules helper was told too much".to_owned())
        }
        Ok(_) => parse_refusals(&text).and_then(|refusals| apply(&refusals)),
    };
    match outcome {
        Ok(()) => 0,
        Err(reason) => {
            eprintln!("{reason}");
            1
        }
    }
}

/// The sandbox's network namespace and the user namespace that owns it.
pub(crate) struct Namespaces {
    pub(crate) network: OwnedFd,
    pub(crate) owner: OwnedFd,
}

/// `struct __user_cap_header_struct`.
#[repr(C)]
struct CapabilityHeader {
    version: u32,
    pid: libc::c_int,
}

/// `struct __user_cap_data_struct`.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct CapabilityData {
    effective: u32,
    permitted: u32,
    inheritable: u32,
}

/// Runs raw syscalls in a single-threaded pre_exec child because CLONE_NEWUSER setns requires a
/// single-threaded process.
fn join_namespaces(owner: RawFd, network: RawFd) -> io::Result<()> {
    // SAFETY: setns, capget, capset and prctl read only the descriptors and
    // the live structures passed to them, and allocate nothing.
    unsafe {
        if libc::setns(owner, libc::CLONE_NEWUSER) != 0
            || libc::setns(network, libc::CLONE_NEWNET) != 0
        {
            return Err(io::Error::last_os_error());
        }
        let mut header = CapabilityHeader {
            version: LINUX_CAPABILITY_VERSION_3,
            pid: 0,
        };
        let mut data = [CapabilityData::default(); 2];
        if libc::syscall(
            libc::SYS_capget,
            std::ptr::from_mut(&mut header),
            data.as_mut_ptr(),
        ) != 0
        {
            return Err(io::Error::last_os_error());
        }
        data[0].inheritable |= 1 << CAP_NET_ADMIN;
        if libc::syscall(
            libc::SYS_capset,
            std::ptr::from_mut(&mut header),
            data.as_ptr(),
        ) != 0
            || libc::prctl(
                libc::PR_CAP_AMBIENT,
                libc::PR_CAP_AMBIENT_RAISE as libc::c_ulong,
                libc::c_ulong::from(CAP_NET_ADMIN),
                0 as libc::c_ulong,
                0 as libc::c_ulong,
            ) != 0
        {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

/// Runs the helper `program` (with any arguments in front) in `namespaces`,
/// telling it the whole set of `refusals` to write, and waits for it as for
/// pasta. The reason it gives when it fails comes back.
pub(crate) fn run_rules_helper(
    program: &[OsString],
    namespaces: &Namespaces,
    refusals: &[Rule],
) -> Result<(), String> {
    let (program, leading) = program
        .split_first()
        .ok_or_else(|| "no program writes the sandbox's network rules".to_owned())?;
    let owner = namespaces.owner.as_raw_fd();
    let network = namespaces.network.as_raw_fd();
    let mut command = Command::new(program);
    command
        .args(leading)
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    // SAFETY: the closure makes only raw, async-signal-safe system calls on
    // descriptors `namespaces` keeps open until the helper has ended.
    unsafe {
        command.pre_exec(move || join_namespaces(owner, network));
    }
    let mut child = command
        .spawn()
        .map_err(|error| format!("the rules helper could not be started ({error})"))?;
    if let Some(mut input) = child.stdin.take() {
        // A helper that ended early is waited for and reported below.
        let _ = input.write_all(refusals_text(refusals).as_bytes());
    }
    let deadline = START.deadline(START_TIMEOUT);
    let status = match seeddesk_wait::child_exit(&mut child, &START.until(deadline)) {
        Ok(Some(status)) => status,
        Ok(None) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err("the rules helper did not finish in time".to_owned());
        }
        Err(error) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!(
                "the rules helper could not be waited for ({error})"
            ));
        }
    };
    if status.success() {
        return Ok(());
    }
    let mut said = Vec::new();
    if let Some(stderr) = child.stderr.take() {
        let _ = stderr
            .take(app_sandbox_launch::MAX_NETWORK_FAILURE_BYTES as u64 * 8)
            .read_to_end(&mut said);
    }
    let said = String::from_utf8_lossy(&said);
    let lines = said
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>();
    Err(if lines.is_empty() {
        format!("the rules helper ended without writing them ({status})")
    } else {
        lines.join("; ")
    })
}

pub(crate) fn host_changes() -> io::Result<OwnedFd> {
    netlink_socket(
        libc::NETLINK_ROUTE,
        (libc::RTMGRP_IPV4_IFADDR
            | libc::RTMGRP_IPV6_IFADDR
            | libc::RTMGRP_IPV4_ROUTE
            | libc::RTMGRP_IPV6_ROUTE) as u32,
    )
}

/// Treat ENOBUFS overflow as a change rather than an error since announcements were dropped.
fn drain(wake: &OwnedFd) -> io::Result<()> {
    let mut buffer = vec![0_u8; RECEIVE_BYTES];
    loop {
        // SAFETY: the buffer is live and writable for its whole length.
        let read = unsafe {
            libc::recv(
                wake.as_raw_fd(),
                buffer.as_mut_ptr().cast(),
                buffer.len(),
                libc::MSG_DONTWAIT,
            )
        };
        if read > 0 {
            continue;
        }
        if read == 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        match error.raw_os_error() {
            Some(libc::EAGAIN) => return Ok(()),
            Some(libc::EINTR | libc::ENOBUFS) => {}
            _ => return Err(error),
        }
    }
}

pub(crate) struct Refresh {
    /// The helper ([`SANDBOX_NETWORK_RULES_ARGUMENT`](crate::app_sandbox_bus::SANDBOX_NETWORK_RULES_ARGUMENT)) and its arguments.
    pub(crate) program: Vec<OsString>,
    pub(crate) namespaces: Namespaces,
    pub(crate) applied: BTreeSet<Rule>,
    pub(crate) host: HostReader,
    /// The sandbox's first process, ended when its refusals cannot be kept.
    pub(crate) sandbox: seeddesk_wait::Process,
    /// The launch's private folder, where a failure's reason is recorded.
    pub(crate) directory: PathBuf,
}

impl Refresh {
    fn refresh(&mut self) -> Result<(), String> {
        let wanted = (self.host)()
            .map_err(|error| format!("this computer's addresses could not be read ({error})"))?;
        if wanted == self.applied {
            return Ok(());
        }
        let refusals = wanted.iter().copied().collect::<Vec<_>>();
        run_rules_helper(&self.program, &self.namespaces, &refusals)?;
        self.applied = wanted;
        Ok(())
    }

    /// Ends the sandbox, whose program must not run on without its rules,
    /// and records why.
    fn fail(&self, reason: &str) {
        let _ = app_sandbox_launch::write_network_failure(
            &self.directory,
            &format!(
                "this computer's own addresses could not be kept closed to the app ({reason})"
            ),
        );
        // SAFETY: pidfd_send_signal reads only the pinned process's open
        // descriptor; the signal information pointer may be null.
        unsafe {
            libc::syscall(
                libc::SYS_pidfd_send_signal,
                self.sandbox.as_fd().as_raw_fd(),
                libc::SIGKILL,
                std::ptr::null::<libc::siginfo_t>(),
                0,
            );
        }
    }

    fn run(mut self, wake: &OwnedFd, stop: &io::PipeReader) {
        loop {
            let ready = seeddesk_wait::first_ready(
                &[
                    (stop.as_fd(), seeddesk_wait::Interest::Readable),
                    (wake.as_fd(), seeddesk_wait::Interest::Readable),
                ],
                &seeddesk_wait::Forever,
            );
            let outcome = match ready {
                Ok(Some(0)) => return,
                Ok(_) => drain(wake)
                    .map_err(|error| {
                        format!("this computer's changes could not be followed ({error})")
                    })
                    .and_then(|()| self.refresh()),
                Err(error) => Err(format!(
                    "this computer's changes could not be waited for ({error})"
                )),
            };
            if let Err(reason) = outcome {
                self.fail(&reason);
                return;
            }
        }
    }
}

/// Keeps a running sandbox's refusals current until it is dropped.
pub(crate) struct NetworkGuard {
    stop: Option<io::PipeWriter>,
    thread: Option<JoinHandle<()>>,
}

impl NetworkGuard {
    pub(crate) fn start(refresh: Refresh, wake: OwnedFd) -> io::Result<Self> {
        let (stop_reader, stop) = io::pipe()?;
        let thread = std::thread::Builder::new()
            .name("seeddesk-sandbox-network-rules".to_owned())
            .spawn(move || refresh.run(&wake, &stop_reader))?;
        Ok(Self {
            stop: Some(stop),
            thread: Some(thread),
        })
    }
}

impl Drop for NetworkGuard {
    fn drop(&mut self) {
        if let Some(mut stop) = self.stop.take() {
            let _ = stop.write_all(&[1]);
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// The dummy link the real-chain tests send their probes through, standing
/// in for the interface pasta gives a sandbox.
#[cfg(test)]
pub(crate) const TEST_LINK: &str = "seeddesk0";

#[cfg(test)]
pub(crate) fn test_link_index() -> Option<u32> {
    let name = std::ffi::CString::new(TEST_LINK).expect("a link name without a zero byte");
    // SAFETY: the name is a live, zero-terminated string.
    let index = unsafe { libc::if_nametoindex(name.as_ptr()) };
    (index != 0).then_some(index)
}

/// Creates up dummy link [`TEST_LINK`] without DAD (`IFA_F_NODAD`), assigns `address`/`prefix_len`
/// and `address_v6`/`prefix_len_v6`, and adds IPv4 `routes` plus `::/0` over it so probes reach the
/// output hook unless refused.
#[cfg(test)]
pub(crate) fn add_test_link(
    address: Ipv4Addr,
    prefix_len: u8,
    routes: &[(Ipv4Addr, u8)],
    address_v6: Ipv6Addr,
    prefix_len_v6: u8,
) -> io::Result<()> {
    // From `linux/if_link.h`.
    const IFLA_IFNAME: u16 = 3;
    const IFLA_LINKINFO: u16 = 18;
    const IFLA_INFO_KIND: u16 = 1;
    // From `linux/if_addr.h`.
    const IFA_F_NODAD: u8 = 0x02;
    let socket = netlink_socket(libc::NETLINK_ROUTE, 0)?;
    let mut buffer = vec![0_u8; RECEIVE_BYTES];
    let create =
        (libc::NLM_F_REQUEST | libc::NLM_F_ACK | libc::NLM_F_CREATE | libc::NLM_F_EXCL) as u16;
    let mut sequence = 1_u32;
    let mut send = |kind: u16, body: &[u8]| -> io::Result<()> {
        let current = sequence;
        sequence += 1;
        send_to_kernel(&socket, &netlink_message(kind, create, current, body))?;
        acknowledgement(&socket, current, &mut buffer)
    };
    // ifinfomsg: family, padding, type, index, flags, the flags changed.
    let mut body = vec![libc::AF_UNSPEC as u8, 0, 0, 0];
    body.extend_from_slice(&0_i32.to_ne_bytes());
    body.extend_from_slice(&(libc::IFF_UP as u32).to_ne_bytes());
    body.extend_from_slice(&(libc::IFF_UP as u32).to_ne_bytes());
    push_string(&mut body, IFLA_IFNAME, TEST_LINK);
    push_nested(&mut body, IFLA_LINKINFO, |info| {
        push_attribute(info, IFLA_INFO_KIND, b"dummy");
    });
    send(libc::RTM_NEWLINK, &body)?;
    let index = test_link_index().ok_or_else(io::Error::last_os_error)?;
    // ifaddrmsg: family, prefix length, flags, scope, interface index.
    let mut body = vec![libc::AF_INET as u8, prefix_len, 0, libc::RT_SCOPE_UNIVERSE];
    body.extend_from_slice(&index.to_ne_bytes());
    push_attribute(&mut body, libc::IFA_LOCAL, &address.octets());
    push_attribute(&mut body, libc::IFA_ADDRESS, &address.octets());
    send(libc::RTM_NEWADDR, &body)?;
    let mut body = vec![
        libc::AF_INET6 as u8,
        prefix_len_v6,
        IFA_F_NODAD,
        libc::RT_SCOPE_UNIVERSE,
    ];
    body.extend_from_slice(&index.to_ne_bytes());
    push_attribute(&mut body, libc::IFA_LOCAL, &address_v6.octets());
    push_attribute(&mut body, libc::IFA_ADDRESS, &address_v6.octets());
    send(libc::RTM_NEWADDR, &body)?;
    for (destination, prefix_len) in routes {
        // rtmsg: family, destination length, source length, tos, table,
        // protocol (boot), scope (link), type (unicast), flags.
        let mut body = vec![
            libc::AF_INET as u8,
            *prefix_len,
            0,
            0,
            libc::RT_TABLE_MAIN,
            libc::RTPROT_BOOT,
            libc::RT_SCOPE_LINK,
            libc::RTN_UNICAST,
        ];
        body.extend_from_slice(&0_u32.to_ne_bytes());
        push_attribute(&mut body, libc::RTA_DST, &destination.octets());
        push_attribute(&mut body, libc::RTA_OIF, &index.to_ne_bytes());
        send(libc::RTM_NEWROUTE, &body)?;
    }
    // IPv6 default route `::/0` over the dummy link so sends tied to the link
    // reach the output hook instead of failing with ENETUNREACH.
    let mut body = vec![
        libc::AF_INET6 as u8,
        0,
        0,
        0,
        libc::RT_TABLE_MAIN,
        libc::RTPROT_BOOT,
        libc::RT_SCOPE_UNIVERSE,
        libc::RTN_UNICAST,
    ];
    body.extend_from_slice(&0_u32.to_ne_bytes());
    push_attribute(&mut body, libc::RTA_OIF, &index.to_ne_bytes());
    send(libc::RTM_NEWROUTE, &body)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    fn network(text: &str) -> LocalNetwork {
        let (address, prefix_len) = text.split_once('/').unwrap();
        LocalNetwork::new(address.parse().unwrap(), prefix_len.parse().unwrap())
    }

    fn networks(texts: &[&str]) -> Vec<LocalNetwork> {
        texts.iter().map(|text| network(text)).collect()
    }

    fn refused(rules: &BTreeSet<Rule>) -> BTreeSet<String> {
        rules.iter().map(ToString::to_string).collect()
    }

    fn texts(texts: &[&str]) -> BTreeSet<String> {
        texts.iter().map(|text| (*text).to_owned()).collect()
    }

    /// A laptop on Wi-Fi with a default route through `wlan0`.
    fn laptop() -> (Vec<LocalNetwork>, Vec<LocalNetwork>) {
        let wlan = networks(&["192.168.1.10/24", "fe80::aa:1/64"]);
        let mut host = networks(&["127.0.0.1/8", "::1/128"]);
        host.extend(wlan.iter().copied());
        (host, wlan)
    }

    #[test]
    fn an_address_on_another_interface_and_its_network_are_refused() {
        seeddesk_test_seal::seal_test!();
        let (mut host, open) = laptop();
        host.push(network("100.101.102.103/32"));
        host.push(network("10.8.0.6/24"));
        let rules = rules(&host, &open);
        assert_eq!(
            refused(&rules),
            texts(&[
                "100.101.102.103/32",
                "10.8.0.6/32",
                "10.8.0.0/24",
                "192.168.1.10/32",
                "fe80::aa:1/128",
            ])
        );
    }

    #[test]
    fn a_second_cards_address_on_the_local_network_is_refused_but_not_the_network() {
        seeddesk_test_seal::seal_test!();
        let (mut host, open) = laptop();
        host.push(network("192.168.1.20/24"));
        let refused = refused(&rules(&host, &open));
        assert!(refused.contains("192.168.1.20/32"), "{refused:?}");
        assert!(!refused.contains("192.168.1.0/24"), "{refused:?}");
    }

    #[test]
    fn a_container_network_is_refused() {
        seeddesk_test_seal::seal_test!();
        let (mut host, open) = laptop();
        host.extend(networks(&["172.17.0.1/16", "fe80::42:1/64"]));
        let refused = refused(&rules(&host, &open));
        for expected in ["172.17.0.1/32", "172.17.0.0/16", "fe80::42:1/128"] {
            assert!(refused.contains(expected), "{expected} {refused:?}");
        }
    }

    #[test]
    fn the_default_routes_network_and_link_local_prefix_stay_open_and_loopback_is_no_host_refusal()
    {
        seeddesk_test_seal::seal_test!();
        let (mut host, open) = laptop();
        host.push(network("fe80::42:1/64"));
        let refused = refused(&rules(&host, &open));
        for open in [
            "192.168.1.0/24",
            "fe80::/64",
            "127.0.0.1/32",
            "127.0.0.0/8",
            "::1/128",
        ] {
            assert!(!refused.contains(open), "{open} {refused:?}");
        }
    }

    #[test]
    fn a_single_address_network_of_a_default_route_interface_is_refused() {
        seeddesk_test_seal::seal_test!();
        // A DHCPv6 address and a point-to-point link with a default route:
        // the sandbox holds neither when pasta copied another interface.
        let (mut host, mut open) = laptop();
        let single = networks(&["2001:db8:1::10/128", "10.64.0.2/32"]);
        host.extend(single.iter().copied());
        open.extend(single);
        let refused = refused(&rules(&host, &open));
        for expected in ["2001:db8:1::10/128", "10.64.0.2/32"] {
            assert!(refused.contains(expected), "{expected} {refused:?}");
        }
    }

    #[test]
    fn a_point_to_point_peer_is_refused_once() {
        seeddesk_test_seal::seal_test!();
        let (mut host, open) = laptop();
        // `local_networks` reports a point-to-point link's own address and
        // its peer's.
        host.extend(networks(&["10.64.0.2/32", "10.64.0.1/32"]));
        let rules = rules(&host, &open);
        let refused = refused(&rules);
        assert!(refused.contains("10.64.0.1/32"), "{refused:?}");
        assert!(refused.contains("10.64.0.2/32"), "{refused:?}");
        assert_eq!(
            rules
                .iter()
                .filter(|rule| rule.to_string() == "10.64.0.1/32")
                .count(),
            1
        );
    }

    #[test]
    fn a_host_without_ipv6_gets_no_ipv6_rules() {
        seeddesk_test_seal::seal_test!();
        let host = networks(&["127.0.0.1/8", "192.168.1.10/24", "172.17.0.1/16"]);
        let open = networks(&["192.168.1.10/24"]);
        let rules = rules(&host, &open);
        assert!(
            rules.iter().all(|rule| rule.destination.is_ipv4()),
            "{rules:?}"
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

    /// An attribute holding `parts`, marked nested (`NLA_F_NESTED`).
    fn nested(kind: u16, parts: &[Vec<u8>]) -> Vec<u8> {
        attribute(kind | 0x8000, &parts.concat())
    }

    fn be32(kind: u16, value: u32) -> Vec<u8> {
        attribute(kind, &value.to_be_bytes())
    }

    fn string(text: &str) -> Vec<u8> {
        let mut bytes = text.as_bytes().to_vec();
        bytes.push(0);
        bytes
    }

    fn header(length: u32, kind: u16, flags: u16, sequence: u32) -> Vec<u8> {
        let mut bytes = length.to_ne_bytes().to_vec();
        bytes.extend_from_slice(&kind.to_ne_bytes());
        bytes.extend_from_slice(&flags.to_ne_bytes());
        bytes.extend_from_slice(&sequence.to_ne_bytes());
        bytes.extend_from_slice(&0_u32.to_ne_bytes());
        bytes
    }

    fn message(
        kind: u16,
        flags: u16,
        sequence: u32,
        family: u8,
        resource: u16,
        attributes: &[Vec<u8>],
    ) -> Vec<u8> {
        let mut body = vec![family, 0];
        body.extend_from_slice(&resource.to_be_bytes());
        body.extend(attributes.concat());
        let mut bytes = header((16 + body.len()) as u32, kind, flags, sequence);
        bytes.extend(body);
        bytes
    }

    fn expression(name: &str, data: &[Vec<u8>]) -> Vec<u8> {
        nested(1, &[attribute(1, &string(name)), nested(2, data)])
    }

    /// `meta`: the packet's `key` into register 1.
    fn meta_of(key: u32) -> Vec<u8> {
        expression("meta", &[be32(2, key), be32(1, 1)])
    }

    /// `cmp`: register 1 equals `value`.
    fn cmp_of(value: &[u8]) -> Vec<u8> {
        expression(
            "cmp",
            &[be32(1, 1), be32(2, 0), nested(3, &[attribute(1, value)])],
        )
    }

    /// `payload`: `length` bytes of the network header at `offset` into
    /// register 1.
    fn payload_of(offset: u32, length: u32) -> Vec<u8> {
        expression(
            "payload",
            &[be32(1, 1), be32(2, 1), be32(3, offset), be32(4, length)],
        )
    }

    fn bitwise_of(mask: &[u8]) -> Vec<u8> {
        expression(
            "bitwise",
            &[
                be32(1, 1),
                be32(2, 1),
                be32(3, mask.len() as u32),
                nested(4, &[attribute(1, mask)]),
                nested(5, &[attribute(1, &vec![0; mask.len()])]),
            ],
        )
    }

    fn verdict_of(code: u32, chain: Option<&str>) -> Vec<u8> {
        let mut verdict = vec![be32(1, code)];
        verdict.extend(chain.map(|chain| attribute(2, &string(chain))));
        expression(
            "immediate",
            &[be32(1, 0), nested(2, &[nested(2, &verdict)])],
        )
    }

    fn split(mut bytes: &[u8]) -> Vec<(u16, u16, u32, Vec<u8>)> {
        let mut messages = Vec::new();
        while !bytes.is_empty() {
            let length = u32::from_ne_bytes(bytes[0..4].try_into().unwrap()) as usize;
            messages.push((
                u16::from_ne_bytes([bytes[4], bytes[5]]),
                u16::from_ne_bytes([bytes[6], bytes[7]]),
                u32::from_ne_bytes(bytes[8..12].try_into().unwrap()),
                bytes[16..length].to_vec(),
            ));
            bytes = &bytes[length..];
        }
        messages
    }

    #[test]
    fn the_chain_is_written_in_one_batch_with_these_exact_bytes() {
        seeddesk_test_seal::seal_test!();
        let refusals = [
            Rule::refuse("10.8.0.6".parse().unwrap(), 24),
            Rule::refuse("fe80::42:1".parse().unwrap(), 128),
        ];
        let batch = batch(&refusals);
        // NFPROTO_INET for the table's messages; AF_UNSPEC with the nf_tables
        // subsystem (10) as resource for the batch's beginning and end.
        const INET: u8 = 1;
        const REQUEST: u16 = 0x1;
        const ACKNOWLEDGE: u16 = 0x4;
        const CREATE: u16 = REQUEST | 0x400;
        const APPEND: u16 = CREATE | 0x800;
        let table = || attribute(1, &string("seeddesk"));
        let rule = |sequence: u32, flags: u16, chain: &str, expressions: &[Vec<u8>]| {
            // NFT_MSG_NEWRULE: table, chain, expressions.
            message(
                0x0a06,
                flags,
                sequence,
                INET,
                0,
                &[
                    table(),
                    attribute(2, &string(chain)),
                    nested(4, expressions),
                ],
            )
        };
        let accept = verdict_of(1, None);
        let jump = verdict_of(0xffff_fffd, Some("refuse"));
        let fe80 = "fe80::42:1".parse::<Ipv6Addr>().unwrap().octets();
        let expected = [
            // NFNL_MSG_BATCH_BEGIN.
            message(0x10, REQUEST, 1, 0, 10, &[]),
            // NFT_MSG_NEWTABLE `seeddesk`.
            message(0x0a00, CREATE, 2, INET, 0, &[table()]),
            // NFT_MSG_NEWCHAIN `refuse`, a regular chain.
            message(
                0x0a03,
                CREATE,
                3,
                INET,
                0,
                &[table(), attribute(3, &string("refuse"))],
            ),
            // NFT_MSG_NEWCHAIN `out`: output hook (3), priority 0, policy
            // accept (1), type filter.
            message(
                0x0a03,
                CREATE,
                4,
                INET,
                0,
                &[
                    table(),
                    attribute(3, &string("out")),
                    nested(4, &[be32(1, 3), be32(2, 0)]),
                    be32(5, 1),
                    attribute(7, &string("filter")),
                ],
            ),
            // NFT_MSG_DELRULE without a handle empties each chain.
            message(
                0x0a08,
                REQUEST,
                5,
                INET,
                0,
                &[table(), attribute(2, &string("refuse"))],
            ),
            message(
                0x0a08,
                REQUEST,
                6,
                INET,
                0,
                &[table(), attribute(2, &string("out"))],
            ),
            // `refuse`: meta l4proto (16) tcp reject with tcp reset; drop.
            rule(
                7,
                APPEND,
                "refuse",
                &[
                    meta_of(16),
                    cmp_of(&[6]),
                    expression("reject", &[be32(1, 1)]),
                ],
            ),
            rule(8, APPEND, "refuse", &[verdict_of(0, None)]),
            // `out`: meta oif (5) loopback accept.
            rule(
                9,
                APPEND,
                "out",
                &[meta_of(5), cmp_of(&1_u32.to_ne_bytes()), accept.clone()],
            ),
            // meta nfproto (15) ipv4, ip daddr 169.254.1.1 accept.
            rule(
                10,
                APPEND,
                "out",
                &[
                    meta_of(15),
                    cmp_of(&[2]),
                    payload_of(16, 4),
                    cmp_of(&[169, 254, 1, 1]),
                    accept,
                ],
            ),
            // ip daddr 127.0.0.0/8 jump refuse.
            rule(
                11,
                APPEND,
                "out",
                &[
                    meta_of(15),
                    cmp_of(&[2]),
                    payload_of(16, 4),
                    bitwise_of(&[255, 0, 0, 0]),
                    cmp_of(&[127, 0, 0, 0]),
                    jump.clone(),
                ],
            ),
            // ip6 daddr ::1 jump refuse.
            rule(
                12,
                APPEND,
                "out",
                &[
                    meta_of(15),
                    cmp_of(&[10]),
                    payload_of(24, 16),
                    cmp_of(&Ipv6Addr::LOCALHOST.octets()),
                    jump.clone(),
                ],
            ),
            // ip daddr 10.8.0.0/24 jump refuse.
            rule(
                13,
                APPEND,
                "out",
                &[
                    meta_of(15),
                    cmp_of(&[2]),
                    payload_of(16, 4),
                    bitwise_of(&[255, 255, 255, 0]),
                    cmp_of(&[10, 8, 0, 0]),
                    jump.clone(),
                ],
            ),
            // ip6 daddr fe80::42:1 jump refuse, the last rule, acknowledged.
            rule(
                14,
                APPEND | ACKNOWLEDGE,
                "out",
                &[
                    meta_of(15),
                    cmp_of(&[10]),
                    payload_of(24, 16),
                    cmp_of(&fe80),
                    jump,
                ],
            ),
            // NFNL_MSG_BATCH_END.
            message(0x11, REQUEST, 15, 0, 10, &[]),
        ]
        .concat();
        assert_eq!(batch.last_rule, 14);
        assert_eq!(batch.bytes, expected);
    }

    #[test]
    fn each_refusal_takes_the_bytes_the_send_limit_is_reckoned_with() {
        seeddesk_test_seal::seal_test!();
        let fixed = batch(&[]).bytes.len();
        assert_eq!(fixed, 1656);
        for (address, prefix_len, bytes) in [
            ("192.0.2.55", 32, 284),
            ("198.51.100.0", 24, 352),
            ("2001:db8::7", 128, 296),
            ("2001:db8::", 64, 388),
        ] {
            let refusal = Rule::refuse(address.parse().unwrap(), prefix_len);
            assert_eq!(
                batch(&[refusal]).bytes.len() - fixed,
                bytes,
                "{address}/{prefix_len}"
            );
        }
    }

    #[test]
    fn only_the_last_rule_of_a_batch_asks_for_an_acknowledgement() {
        seeddesk_test_seal::seal_test!();
        let first = u32::from(Ipv4Addr::new(198, 18, 0, 1));
        let refusals = (0..1000)
            .map(|n| Rule::refuse(IpAddr::V4(Ipv4Addr::from(first + n)), 32))
            .collect::<Vec<_>>();
        let batch = batch(&refusals);
        let messages = split(&batch.bytes);
        // Beginning, table, two chains, two emptied chains, six fixed rules,
        // the refusals and the end.
        assert_eq!(messages.len(), 12 + 1000 + 1);
        let acknowledged = messages
            .iter()
            .filter(|(_, flags, _, _)| flags & 0x4 != 0)
            .map(|(_, _, sequence, _)| *sequence)
            .collect::<Vec<_>>();
        assert_eq!(acknowledged, [batch.last_rule]);
        let last_rule = &messages[messages.len() - 2];
        assert_eq!((last_rule.0, last_rule.2), (0x0a06, batch.last_rule));
        let (begin, end) = (&messages[0], &messages[messages.len() - 1]);
        assert_eq!((begin.0, begin.1), (0x10, 0x1));
        assert_eq!((end.0, end.1), (0x11, 0x1));
    }

    /// The kernel's answer to message `sequence` with `error` (0 for an
    /// acknowledgement), capped as `NETLINK_CAP_ACK` has it.
    fn answer(sequence: u32, error: i32) -> Vec<u8> {
        let mut bytes = header(36, 2, 0x100, sequence);
        bytes.extend_from_slice(&error.to_ne_bytes());
        bytes.extend(header(16, 0x0a06, 0x1, sequence));
        bytes
    }

    /// Feeds `answers` datagrams into `read_answers`; fails if the loop reads past the script
    /// because it must stop once decided. Returns refusal errno outcome and unread answer count.
    fn read(answers: &[Vec<u8>], last_rule: u32) -> (Result<(), Option<i32>>, usize) {
        let mut script = answers.iter().collect::<VecDeque<_>>();
        let outcome = read_answers(
            |buffer| {
                let answer = script
                    .pop_front()
                    .expect("the reading loop asked for an answer after the batch was decided");
                buffer[..answer.len()].copy_from_slice(answer);
                Ok(answer.len())
            },
            last_rule,
        );
        (outcome.map_err(|error| error.raw_os_error()), script.len())
    }

    #[test]
    fn the_kernels_answers_are_judged_one_at_a_time_and_reading_stops_once_decided() {
        seeddesk_test_seal::seal_test!();
        const BEGIN: u32 = 1;
        const TABLE: u32 = 2;
        const LAST_RULE: u32 = 12;
        assert_eq!(read(&[answer(LAST_RULE, 0)], LAST_RULE), (Ok(()), 0));
        // A refused commit answers under the table message's number ahead of
        // the last rule's acknowledgement: refused at the first answer.
        assert_eq!(
            read(
                &[answer(TABLE, -libc::EINVAL), answer(LAST_RULE, 0)],
                LAST_RULE
            ),
            (Err(Some(libc::EINVAL)), 1)
        );
        // A refusal before the batch was read answers alone, under the
        // beginning's number, and nothing more is asked for.
        assert_eq!(
            read(&[answer(BEGIN, -libc::EPERM)], LAST_RULE),
            (Err(Some(libc::EPERM)), 0)
        );
        // A refused rule's error, then the last rule's acknowledgement:
        // refused at the first.
        assert_eq!(
            read(
                &[answer(7, -libc::EOPNOTSUPP), answer(LAST_RULE, 0)],
                LAST_RULE
            ),
            (Err(Some(libc::EOPNOTSUPP)), 1)
        );
        assert_eq!(
            judge(2, 5, &0_i32.to_ne_bytes(), LAST_RULE).unwrap(),
            Step::GoOn
        );
        assert_eq!(
            read(&[answer(5, 0), answer(LAST_RULE, 0)], LAST_RULE),
            (Ok(()), 0)
        );
        assert_eq!(
            read_answers(
                |_| Err(io::Error::from_raw_os_error(libc::ENOBUFS)),
                LAST_RULE
            )
            .unwrap_err()
            .raw_os_error(),
            Some(libc::ENOBUFS)
        );
    }

    struct ReadRule {
        flags: u16,
        chain: Vec<u8>,
        compared: Vec<Vec<u8>>,
        verdict: Option<i32>,
        placed: bool,
    }

    fn value(attributes: &[(u16, &[u8])], kind: u16) -> Vec<u8> {
        attributes
            .iter()
            .find(|(found, _)| *found == kind)
            .map(|(_, value)| value.to_vec())
            .unwrap()
    }

    fn read_rules(bytes: &[u8]) -> Vec<ReadRule> {
        split(bytes)
            .into_iter()
            .filter(|(kind, ..)| *kind == 0x0a06)
            .map(|(_, flags, _, body)| {
                let mut rule = ReadRule {
                    flags,
                    chain: Vec::new(),
                    compared: Vec::new(),
                    verdict: None,
                    placed: false,
                };
                for (kind, attribute) in attributes(&body[4..]).unwrap() {
                    match kind {
                        2 => rule.chain = attribute.to_vec(),
                        // NFTA_RULE_HANDLE, NFTA_RULE_POSITION.
                        3 | 6 => rule.placed = true,
                        4 => {
                            for (_, element) in attributes(attribute).unwrap() {
                                let parts = attributes(element).unwrap();
                                let data = value(&parts, 2);
                                let data = attributes(&data).unwrap();
                                match value(&parts, 1).as_slice() {
                                    b"cmp\0" => {
                                        let compared = value(&data, 3);
                                        let compared = attributes(&compared).unwrap();
                                        rule.compared.push(value(&compared, 1));
                                    }
                                    b"immediate\0" => {
                                        let data = value(&data, 2);
                                        let data = attributes(&data).unwrap();
                                        let verdict = value(&data, 2);
                                        let verdict = attributes(&verdict).unwrap();
                                        let code = value(&verdict, 1);
                                        rule.verdict =
                                            Some(i32::from_be_bytes(code[..4].try_into().unwrap()));
                                    }
                                    _ => {}
                                }
                            }
                        }
                        _ => {}
                    }
                }
                rule
            })
            .collect()
    }

    #[test]
    fn the_nameserver_stays_reachable_beside_a_link_local_network_of_this_computer() {
        seeddesk_test_seal::seal_test!();
        let (mut host, open) = laptop();
        host.push(network("169.254.7.7/16"));
        let rules = rules(&host, &open);
        assert!(refused(&rules).contains("169.254.0.0/16"), "{rules:?}");
        let refusals = rules.into_iter().collect::<Vec<_>>();
        let written = read_rules(&batch(&refusals).bytes);
        let out = written
            .iter()
            .filter(|rule| rule.chain == b"out\0")
            .collect::<Vec<_>>();
        let nameserver = out
            .iter()
            .position(|rule| {
                rule.compared.contains(&vec![169, 254, 1, 1]) && rule.verdict == Some(1)
            })
            .expect("the nameserver is accepted");
        let jumps = out
            .iter()
            .enumerate()
            .filter(|(_, rule)| rule.verdict == Some(-3))
            .map(|(at, _)| at)
            .collect::<Vec<_>>();
        assert_eq!(jumps.len(), refusals.len() + 2);
        assert!(jumps.iter().all(|&at| nameserver < at), "{jumps:?}");
        assert!(out
            .iter()
            .any(|rule| rule.verdict == Some(-3) && rule.compared.contains(&vec![169, 254, 0, 0])));
        // Every rule is appended and names no handle or position, so the
        // chain holds them in the batch's order.
        for rule in &written {
            assert_eq!(rule.flags & !0x4, 0x1 | 0x400 | 0x800);
            assert!(!rule.placed);
        }
    }

    #[test]
    fn loopback_is_refused_after_the_loopback_accept_whatever_the_host_lists() {
        seeddesk_test_seal::seal_test!();
        let (host, open) = laptop();
        let laptop_refusals = rules(&host, &open).into_iter().collect::<Vec<_>>();
        assert!(!laptop_refusals.is_empty());
        let loopback_index = LOOPBACK_INDEX.to_ne_bytes().to_vec();
        let v6_loopback = Ipv6Addr::LOCALHOST.octets().to_vec();
        for refusals in [Vec::new(), laptop_refusals] {
            let written = read_rules(&batch(&refusals).bytes);
            let out = written
                .iter()
                .filter(|rule| rule.chain == b"out\0")
                .collect::<Vec<_>>();
            let loopback_accept = out
                .iter()
                .position(|rule| rule.compared.contains(&loopback_index) && rule.verdict == Some(1))
                .expect("loopback leaving through lo is accepted");
            let nameserver_accept = out
                .iter()
                .position(|rule| {
                    rule.compared.contains(&vec![169, 254, 1, 1]) && rule.verdict == Some(1)
                })
                .expect("the nameserver is accepted");
            let v4_refusal = out
                .iter()
                .position(|rule| {
                    rule.compared.contains(&vec![127, 0, 0, 0]) && rule.verdict == Some(-3)
                })
                .expect("IPv4 loopback is refused");
            let v6_refusal = out
                .iter()
                .position(|rule| rule.compared.contains(&v6_loopback) && rule.verdict == Some(-3))
                .expect("IPv6 loopback is refused");
            assert!(loopback_accept < nameserver_accept);
            assert!(nameserver_accept < v4_refusal);
            assert!(nameserver_accept < v6_refusal);
            let host_jumps = out
                .iter()
                .enumerate()
                .filter(|&(at, rule)| {
                    rule.verdict == Some(-3) && at != v4_refusal && at != v6_refusal
                })
                .map(|(at, _)| at)
                .collect::<Vec<_>>();
            assert_eq!(host_jumps.len(), refusals.len());
            if let Some(&first_host_refusal) = host_jumps.first() {
                assert!(v4_refusal < first_host_refusal);
                assert!(v6_refusal < first_host_refusal);
            }
        }
    }

    #[test]
    fn the_helper_is_told_its_changes_as_lines_it_reads_back() {
        seeddesk_test_seal::seal_test!();
        let refusals = vec![
            Rule::refuse("192.0.2.55".parse().unwrap(), 32),
            Rule::refuse("2001:db8::7".parse().unwrap(), 64),
        ];
        let text = refusals_text(&refusals);
        assert_eq!(text, "refuse 192.0.2.55/32\nrefuse 2001:db8::/64\n");
        assert_eq!(parse_refusals(&text).unwrap(), refusals);
        assert!(parse_refusals("refuse 192.0.2.55/33\n").is_err());
        assert!(parse_refusals("add 192.0.2.55/32\n").is_err());
        assert!(parse_refusals("flush all\n").is_err());
    }

    #[test]
    fn the_default_route_interfaces_and_their_networks_are_read_from_the_dumps() {
        seeddesk_test_seal::seal_test!();
        let route = |dst_len: u8, table: u8, attributes: &[Vec<u8>]| {
            let mut body = vec![2, dst_len, 0, 0, table, 3, 0, 1];
            body.extend_from_slice(&0_u32.to_ne_bytes());
            for attribute in attributes {
                body.extend_from_slice(attribute);
            }
            (libc::RTM_NEWROUTE, body)
        };
        let mut multipath = Vec::new();
        for interface in [4_u32, 5] {
            multipath.extend_from_slice(&16_u16.to_ne_bytes());
            multipath.extend_from_slice(&[0, 0]);
            multipath.extend_from_slice(&interface.to_ne_bytes());
            multipath.extend(attribute(5, &[10, 0, 0, 1]));
        }
        let routes = vec![
            // The default route through interface 2.
            route(0, 254, &[attribute(4, &2_u32.to_ne_bytes())]),
            // Another table's default route, and a main table network route.
            route(0, 100, &[attribute(4, &3_u32.to_ne_bytes())]),
            route(24, 254, &[attribute(4, &6_u32.to_ne_bytes())]),
            // A multipath default named by RTA_TABLE.
            route(
                0,
                252,
                &[
                    attribute(15, &254_u32.to_ne_bytes()),
                    attribute(9, &multipath),
                ],
            ),
        ];
        let interfaces = default_route_interfaces(&routes).unwrap();
        assert_eq!(interfaces, BTreeSet::from([2, 4, 5]));

        let address = |family: u8, prefix_len: u8, index: u32, attributes: &[Vec<u8>]| {
            let mut body = vec![family, prefix_len, 0, 0];
            body.extend_from_slice(&index.to_ne_bytes());
            for attribute in attributes {
                body.extend_from_slice(attribute);
            }
            (libc::RTM_NEWADDR, body)
        };
        let fe80: Ipv6Addr = "fe80::aa:1".parse().unwrap();
        let addresses = vec![
            address(2, 24, 2, &[attribute(1, &[192, 168, 1, 10])]),
            address(10, 64, 2, &[attribute(1, &fe80.octets())]),
            // A point-to-point link: the local address is this computer's.
            address(
                2,
                32,
                4,
                &[attribute(1, &[10, 64, 0, 1]), attribute(2, &[10, 64, 0, 2])],
            ),
            address(2, 16, 6, &[attribute(1, &[172, 17, 0, 1])]),
        ];
        assert_eq!(
            interface_networks(&addresses, &interfaces).unwrap(),
            networks(&["192.168.1.10/24", "fe80::aa:1/64", "10.64.0.2/32"])
        );
    }
}
