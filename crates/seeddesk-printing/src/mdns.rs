//! Read-only bounded DNS-SD over ordinary UDP sockets using RFC 6762 section 5.1 unicast replies
//! (no listening daemon). Each interface keeps its own cache so equal .local names on different
//! links never merge; used for printers and [`browse`].
use crate::{device_label, valid_address, Device, Error, DEVICE_SEARCH, MAX_PRINTERS};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV6, UdpSocket},
    os::fd::AsRawFd,
    time::{Duration, Instant},
};

const ID: u16 = 0x5344;
const MAX_RECORDS: usize = 512;
const MAX_BYTES: usize = 2 * 1024 * 1024;
const MAX_LINKS: usize = 32;

#[cfg(test)]
mod tests;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Name(Vec<String>);
impl Name {
    fn service(secure: bool) -> Self {
        Self::browsed(if secure { "_ipps._tcp" } else { "_ipp._tcp" })
    }
    fn browsed(service: &str) -> Self {
        Self(
            service
                .split('.')
                .chain(["local"])
                .map(str::to_owned)
                .collect(),
        )
    }
    fn key(&self) -> Self {
        Self(
            self.0
                .iter()
                .map(|label| label.to_ascii_lowercase())
                .collect(),
        )
    }
    fn host(&self) -> String {
        self.0.join(".")
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Data {
    Pointer(Name),
    Service(u16, Name),
    Text(Vec<(String, String)>),
    Address(IpAddr),
}
#[derive(Clone, Debug)]
struct Record {
    name: Name,
    data: Data,
    ttl: u32,
}

fn word(bytes: &[u8], at: &mut usize) -> Option<u16> {
    let value = u16::from_be_bytes(bytes.get(*at..*at + 2)?.try_into().ok()?);
    *at += 2;
    Some(value)
}

// Compression pointers must point backwards; the hop and expanded-length
// bounds also reject cycles and oversized names before allocating unboundedly.
fn name(bytes: &[u8], at: &mut usize) -> Option<Name> {
    let mut cursor = *at;
    let mut end = None;
    let mut labels = Vec::new();
    let mut size = 0;
    for _ in 0..128 {
        let start = cursor;
        let length = *bytes.get(cursor)?;
        cursor += 1;
        if length == 0 {
            *at = end.unwrap_or(cursor);
            return Some(Name(labels));
        }
        if length & 0xc0 == 0xc0 {
            let target = (((length & 0x3f) as usize) << 8) | *bytes.get(cursor)? as usize;
            if target >= start {
                return None;
            }
            end.get_or_insert(cursor + 1);
            cursor = target;
        } else {
            if length > 63 {
                return None;
            }
            let length = length as usize;
            size += length + 1;
            if size > 255 {
                return None;
            }
            labels.push(
                std::str::from_utf8(bytes.get(cursor..cursor + length)?)
                    .ok()?
                    .to_owned(),
            );
            cursor += length;
        }
    }
    None
}

fn records(bytes: &[u8]) -> Option<Vec<Record>> {
    let mut at = 0;
    if word(bytes, &mut at)? != ID {
        return None;
    }
    let flags = word(bytes, &mut at)?;
    // A complete, successful standard response, never a query or a fragment.
    if flags & 0xfa0f != 0x8000 {
        return None;
    }
    let questions = word(bytes, &mut at)? as usize;
    let count = (0..3)
        .map(|_| word(bytes, &mut at).map(usize::from))
        .collect::<Option<Vec<_>>>()?
        .into_iter()
        .sum::<usize>();
    if questions > MAX_RECORDS || count > MAX_RECORDS {
        return None;
    }
    for _ in 0..questions {
        name(bytes, &mut at)?;
        word(bytes, &mut at)?;
        word(bytes, &mut at)?;
    }
    let mut result = Vec::new();
    for _ in 0..count {
        let owner = name(bytes, &mut at)?;
        let kind = word(bytes, &mut at)?;
        let class = word(bytes, &mut at)? & 0x7fff;
        let ttl = u32::from_be_bytes(bytes.get(at..at + 4)?.try_into().ok()?);
        at += 4;
        let length = word(bytes, &mut at)? as usize;
        let end = at.checked_add(length)?;
        let data = bytes.get(at..end)?;
        let value = if class != 1 {
            None
        } else {
            match kind {
                1 if length == 4 => Some(Data::Address(IpAddr::V4(Ipv4Addr::from(
                    <[u8; 4]>::try_from(data).ok()?,
                )))),
                28 if length == 16 => Some(Data::Address(IpAddr::V6(Ipv6Addr::from(
                    <[u8; 16]>::try_from(data).ok()?,
                )))),
                12 => {
                    let target = name(bytes, &mut at)?;
                    if at != end {
                        return None;
                    }
                    Some(Data::Pointer(target))
                }
                33 if length >= 7 => {
                    word(bytes, &mut at)?;
                    word(bytes, &mut at)?;
                    let port = word(bytes, &mut at)?;
                    let target = name(bytes, &mut at)?;
                    if at != end {
                        return None;
                    }
                    Some(Data::Service(port, target))
                }
                16 => {
                    let mut fields = Vec::new();
                    while at < end {
                        let length = *bytes.get(at)? as usize;
                        at += 1;
                        let field = bytes.get(at..at.checked_add(length)?)?;
                        at += length;
                        if at > end {
                            return None;
                        }
                        // Unknown TXT values may be binary. Only textual keys
                        // used by IPP participate in constructing an address.
                        let Ok(field) = std::str::from_utf8(field) else {
                            continue;
                        };
                        if let Some((key, value)) = field.split_once('=') {
                            // TXT keys are case-insensitive and first value wins.
                            if !fields
                                .iter()
                                .any(|(k, _): &(String, String)| k.eq_ignore_ascii_case(key))
                            {
                                fields.push((key.to_ascii_lowercase(), value.to_owned()));
                            }
                        }
                    }
                    Some(Data::Text(fields))
                }
                _ => None,
            }
        };
        if let Some(data) = value {
            result.push(Record {
                name: owner,
                data,
                ttl,
            });
        }
        at = end;
    }
    (at == bytes.len()).then_some(result)
}

struct Cache {
    records: Vec<(Record, Instant)>,
    /// The service types this search browses, each a `Name::browsed` name.
    services: Vec<Name>,
}
impl Default for Cache {
    fn default() -> Self {
        Self::browsing(vec![Name::service(false), Name::service(true)])
    }
}
impl Cache {
    fn browsing(services: Vec<Name>) -> Self {
        Self {
            records: Vec::new(),
            services,
        }
    }
    fn receive(&mut self, bytes: &[u8], now: Instant) {
        let Some(records) = records(bytes) else {
            return;
        };
        self.records.retain(|(_, expires)| *expires > now);
        for record in records {
            self.records
                .retain(|(old, _)| old.name.key() != record.name.key() || old.data != record.data);
            if record.ttl != 0 && self.records.len() < MAX_RECORDS {
                let expires = now + Duration::from_secs(record.ttl.min(120) as u64);
                self.records.push((record, expires));
            }
        }
    }
    fn values(&self, owner: &Name, now: Instant) -> impl Iterator<Item = &Data> {
        let owner = owner.key();
        self.records
            .iter()
            .filter(move |(record, expires)| record.name.key() == owner && *expires > now)
            .map(|(record, _)| &record.data)
    }
    /// Each advertised instance, with the index of the service it offers.
    fn instances(&self, now: Instant) -> Vec<(usize, Name)> {
        self.services
            .iter()
            .enumerate()
            .flat_map(|(index, service)| {
                let length = service.0.len() + 1;
                self.values(service, now)
                    .filter_map(move |data| match data {
                        Data::Pointer(instance)
                            if instance.0.len() == length
                                && instance.key().0[1..] == service.key().0 =>
                        {
                            Some((index, instance.clone()))
                        }
                        _ => None,
                    })
            })
            .take(MAX_PRINTERS)
            .collect()
    }
    fn questions(&self, now: Instant) -> Vec<(Name, u16)> {
        let mut questions: BTreeSet<_> = self
            .services
            .iter()
            .map(|service| (service.clone(), 12))
            .collect();
        for (_, instance) in self.instances(now) {
            let values: Vec<_> = self.values(&instance, now).collect();
            if !values.iter().any(|d| matches!(d, Data::Text(_))) {
                questions.insert((instance.clone(), 16));
            }
            let services: Vec<_> = values
                .iter()
                .filter_map(|d| match d {
                    Data::Service(_, target) => Some(target),
                    _ => None,
                })
                .collect();
            if services.is_empty() {
                questions.insert((instance, 33));
            }
            for target in services {
                if !self
                    .values(target, now)
                    .any(|d| matches!(d, Data::Address(_)))
                {
                    questions.insert((target.clone(), 1));
                    questions.insert((target.clone(), 28));
                }
            }
        }
        questions.into_iter().collect()
    }
    fn discovery(&self, now: Instant) -> Discovery {
        let mut discovery = Discovery::default();
        for (index, instance) in self.instances(now) {
            let secure = self.services[index] == Name::service(true);
            let values: Vec<_> = self.values(&instance, now).collect();
            let Some(fields) = values.iter().find_map(|data| match data {
                Data::Text(fields) => Some(fields),
                _ => None,
            }) else {
                continue;
            };
            // The print resource comes from the advertisement, never a guessed
            // /ipp/print path derived from an unrelated transport.
            let Some(resource) = fields
                .iter()
                .find(|(key, _)| key == "rp")
                .map(|(_, value)| value.trim_start_matches('/'))
            else {
                continue;
            };
            // The service instance is the person's printer name (for example
            // its room), while TXT's ty may be a generic model shared by many.
            let model = instance.0[0].as_str();
            for (port, target) in values.iter().filter_map(|data| match data {
                Data::Service(port, target) => Some((*port, target)),
                _ => None,
            }) {
                if port == 0 || target.0.is_empty() {
                    continue;
                }
                let addresses: BTreeSet<_> = self
                    .values(target, now)
                    .filter_map(|data| match data {
                        Data::Address(ip) if usable(*ip) => Some(*ip),
                        _ => None,
                    })
                    .collect();
                let Some(ip) = addresses.first() else {
                    continue;
                };
                let host = if secure { target.host() } else { uri_host(*ip) };
                let address = format!(
                    "{}://{host}:{port}/{resource}",
                    if secure { "ipps" } else { "ipp" }
                );
                if !valid_address(&address) {
                    continue;
                }
                discovery
                    .hosts
                    .insert(target.host().to_ascii_lowercase(), *ip);
                discovery.devices.push(Device {
                    model: device_label(model),
                    address,
                });
            }
        }
        discovery
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Advertised {
    /// The browsed service type, as asked, such as `_smb._tcp`.
    pub service: String,
    pub instance: String,
    /// The advertised host name, without the trailing dot.
    pub host: String,
    pub port: u16,
    /// Usable addresses for `host` on the link it was found on, never empty.
    pub addresses: Vec<IpAddr>,
    /// Text attributes with lower-case keys, first value per key.
    pub text: Vec<(String, String)>,
}

impl Cache {
    fn advertised(&self, now: Instant, asked: &[&str]) -> Vec<Advertised> {
        let mut found = Vec::new();
        for (index, instance) in self.instances(now) {
            let values: Vec<_> = self.values(&instance, now).collect();
            let text = values
                .iter()
                .find_map(|data| match data {
                    Data::Text(fields) => Some(fields.clone()),
                    _ => None,
                })
                .unwrap_or_default();
            for (port, target) in values.iter().filter_map(|data| match data {
                Data::Service(port, target) => Some((*port, target)),
                _ => None,
            }) {
                if port == 0 || target.0.is_empty() {
                    continue;
                }
                let addresses: BTreeSet<_> = self
                    .values(target, now)
                    .filter_map(|data| match data {
                        Data::Address(ip) if usable(*ip) => Some(*ip),
                        _ => None,
                    })
                    .collect();
                if addresses.is_empty() {
                    continue;
                }
                found.push(Advertised {
                    service: asked[index].to_owned(),
                    instance: instance.0[0].clone(),
                    host: target.host(),
                    port,
                    addresses: addresses.into_iter().collect(),
                    text: text.clone(),
                });
            }
        }
        found
    }
}

/// One-shot browse for `services` over `duration` without listening on a fixed port; each link
/// answers independently (multi-link instances appear twice). Returns [`Error::Unavailable`] if no
/// interface can send a question.
pub fn browse(services: &[&str], duration: Duration) -> Result<Vec<Advertised>, Error> {
    let browsed: Vec<_> = services
        .iter()
        .map(|service| Name::browsed(service))
        .collect();
    let caches = gather(links()?, duration, || Cache::browsing(browsed.clone()))?;
    let now = Instant::now();
    Ok(caches
        .into_iter()
        .flat_map(|cache| cache.advertised(now, services))
        .collect())
}

fn usable(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => !ip.is_unspecified() && !ip.is_multicast() && !ip.is_broadcast(),
        // A link-local IPv6 address needs a zone; leave those to ippfind/CUPS
        // rather than present an ambiguous address that cannot be connected to.
        IpAddr::V6(ip) => !ip.is_unspecified() && !ip.is_multicast() && !ip.is_unicast_link_local(),
    }
}
fn uri_host(ip: IpAddr) -> String {
    match ip {
        IpAddr::V4(ip) => ip.to_string(),
        IpAddr::V6(ip) => format!("[{ip}]"),
    }
}

#[derive(Default)]
pub(crate) struct Discovery {
    pub devices: Vec<Device>,
    hosts: BTreeMap<String, IpAddr>,
}
impl Discovery {
    pub fn resolve(&self, device: &mut Device) {
        // Retain IPPS's advertised name for certificate verification. Never
        // change its scheme or make a numeric address bypass certificate policy.
        let Some(rest) = device.address.strip_prefix("ipp://") else {
            return;
        };
        let Some((authority, resource)) = rest.split_once('/') else {
            return;
        };
        if authority.starts_with('[') {
            return;
        }
        let (host, port) = authority.split_once(':').unwrap_or((authority, "631"));
        let host = host.trim_end_matches('.').to_ascii_lowercase();
        let Some(ip) = self.hosts.get(&host) else {
            return;
        };
        let address = format!("ipp://{}:{port}/{resource}", uri_host(*ip));
        if valid_address(&address) {
            device.address = address;
        }
    }
}

fn question(name: &Name, kind: u16) -> Vec<u8> {
    let mut bytes = Vec::from(ID.to_be_bytes());
    bytes.extend([0, 0, 0, 1, 0, 0, 0, 0, 0, 0]);
    for label in &name.0 {
        bytes.push(label.len() as u8);
        bytes.extend(label.as_bytes());
    }
    bytes.push(0);
    bytes.extend(kind.to_be_bytes());
    bytes.extend(1u16.to_be_bytes());
    bytes
}

struct Link {
    socket: UdpSocket,
    destination: SocketAddr,
    network: (IpAddr, IpAddr),
    index: u32,
    queries: BTreeMap<(Name, u16), (Instant, Duration)>,
}

fn on_link(source: SocketAddr, network: (IpAddr, IpAddr), index: u32) -> bool {
    match (source, network) {
        (SocketAddr::V4(source), (IpAddr::V4(address), IpAddr::V4(mask))) => {
            u32::from(*source.ip()) & u32::from(mask) == u32::from(address) & u32::from(mask)
        }
        (SocketAddr::V6(source), (IpAddr::V6(address), IpAddr::V6(mask))) => {
            if source.ip().is_unicast_link_local() {
                source.scope_id() == index
            } else {
                u128::from(*source.ip()) & u128::from(mask)
                    == u128::from(address) & u128::from(mask)
            }
        }
        _ => false,
    }
}
impl Link {
    fn send(&mut self, cache: &Cache, now: Instant) -> bool {
        let questions: BTreeSet<_> = cache.questions(now).into_iter().collect();
        self.queries.retain(|key, _| questions.contains(key));
        let mut sent = false;
        for key in questions {
            let (next, spacing) = self
                .queries
                .entry(key.clone())
                .or_insert((now, Duration::from_secs(1)));
            if *next <= now {
                sent |= self
                    .socket
                    .send_to(&question(&key.0, key.1), self.destination)
                    .is_ok();
                *next = now + *spacing;
                *spacing *= 2;
            }
        }
        sent
    }
    fn next_query(&self) -> Option<Instant> {
        self.queries.values().map(|(next, _)| *next).min()
    }
    fn receive(&self, cache: &mut Cache, buffer: &mut [u8], now: Instant) -> io::Result<usize> {
        let (size, source) = self.socket.recv_from(buffer)?;
        if source.port() == self.destination.port() && on_link(source, self.network, self.index) {
            cache.receive(&buffer[..size], now);
        }
        Ok(size)
    }
}

fn links() -> Result<Vec<Link>, Error> {
    let mut head = std::ptr::null_mut();
    // SAFETY: getifaddrs initializes head on success; the list stays alive until
    // freeifaddrs below, and every sockaddr is checked before its family cast.
    if unsafe { libc::getifaddrs(&mut head) } != 0 {
        return Err(Error::Unavailable);
    }
    let mut result = Vec::new();
    let mut seen = BTreeSet::new();
    let mut current = head;
    while !current.is_null() && result.len() < MAX_LINKS {
        // SAFETY: current is a member of the live getifaddrs list.
        let interface = unsafe { &*current };
        current = interface.ifa_next;
        if interface.ifa_addr.is_null()
            || interface.ifa_netmask.is_null()
            || interface.ifa_flags & (libc::IFF_UP | libc::IFF_MULTICAST) as u32
                != (libc::IFF_UP | libc::IFF_MULTICAST) as u32
        {
            continue;
        }
        // SAFETY: the non-null address and NUL-terminated name belong to this entry.
        let family = unsafe { (*interface.ifa_addr).sa_family as i32 };
        let index = unsafe { libc::if_nametoindex(interface.ifa_name) };
        if index == 0 || !seen.insert((index, family)) {
            continue;
        }
        let pair = match family {
            libc::AF_INET => {
                // SAFETY: AF_INET guarantees a sockaddr_in of the right size.
                let address = unsafe { &*interface.ifa_addr.cast::<libc::sockaddr_in>() };
                let ip = Ipv4Addr::from(address.sin_addr.s_addr.to_ne_bytes());
                // SAFETY: this entry's netmask has the same AF_INET family.
                let mask = unsafe { &*interface.ifa_netmask.cast::<libc::sockaddr_in>() };
                let mask = Ipv4Addr::from(mask.sin_addr.s_addr.to_ne_bytes());
                UdpSocket::bind((ip, 0)).ok().and_then(|socket| {
                    let value = libc::in_addr {
                        s_addr: u32::from_ne_bytes(ip.octets()),
                    };
                    // SAFETY: value is an initialized in_addr with its exact size.
                    let ok = unsafe {
                        libc::setsockopt(
                            socket.as_raw_fd(),
                            libc::IPPROTO_IP,
                            libc::IP_MULTICAST_IF,
                            (&value as *const libc::in_addr).cast(),
                            std::mem::size_of_val(&value) as _,
                        )
                    } == 0;
                    ok.then_some((
                        socket,
                        SocketAddr::from(([224, 0, 0, 251], 5353)),
                        (IpAddr::V4(ip), IpAddr::V4(mask)),
                    ))
                })
            }
            libc::AF_INET6 => {
                // SAFETY: AF_INET6 guarantees a sockaddr_in6 of the right size.
                let address = unsafe { &*interface.ifa_addr.cast::<libc::sockaddr_in6>() };
                let ip = Ipv6Addr::from(address.sin6_addr.s6_addr);
                // SAFETY: this entry's netmask has the same AF_INET6 family.
                let mask = unsafe { &*interface.ifa_netmask.cast::<libc::sockaddr_in6>() };
                let mask = Ipv6Addr::from(mask.sin6_addr.s6_addr);
                UdpSocket::bind(SocketAddrV6::new(ip, 0, 0, index))
                    .ok()
                    .map(|socket| {
                        (
                            socket,
                            SocketAddr::V6(SocketAddrV6::new(
                                "ff02::fb".parse().expect("fixed multicast address"),
                                5353,
                                0,
                                index,
                            )),
                            (IpAddr::V6(ip), IpAddr::V6(mask)),
                        )
                    })
            }
            _ => None,
        };
        if let Some((socket, destination, network)) = pair {
            if socket.set_nonblocking(true).is_ok() {
                result.push(Link {
                    socket,
                    destination,
                    network,
                    index,
                    queries: BTreeMap::new(),
                });
            }
        }
    }
    // SAFETY: head is exactly the allocation returned by getifaddrs.
    unsafe {
        libc::freeifaddrs(head);
    }
    if result.is_empty() {
        Err(Error::Unavailable)
    } else {
        Ok(result)
    }
}

pub(crate) fn discover() -> Result<Discovery, Error> {
    search(links()?, DEVICE_SEARCH)
}
fn search(links: Vec<Link>, duration: Duration) -> Result<Discovery, Error> {
    let caches = gather(links, duration, Cache::default)?;
    Ok(combine(
        caches
            .into_iter()
            .map(|cache| cache.discovery(Instant::now())),
    ))
}

fn gather(
    mut links: Vec<Link>,
    duration: Duration,
    new_cache: impl Fn() -> Cache,
) -> Result<Vec<Cache>, Error> {
    let started = Instant::now();
    let deadline = started + duration;
    let mut consumed = 0;
    let mut sent = false;
    let mut buffer = vec![0; 65536];
    // IPv4 and IPv6 on one interface share a DNS namespace. Keeping one cache
    // per socket splits a dual-stack service into duplicate printers and makes
    // its hostname look ambiguous. Different interfaces remain isolated.
    let mut caches: BTreeMap<u32, Cache> = BTreeMap::new();
    while Instant::now() < deadline && consumed < MAX_BYTES {
        let now = Instant::now();
        // New PTR/SRV answers introduce questions immediately, even late in
        // the search; each outstanding question has its own retry schedule.
        for link in &mut links {
            sent |= link.send(caches.entry(link.index).or_insert_with(&new_cache), now);
        }
        let next_send = links
            .iter()
            .filter_map(Link::next_query)
            .min()
            .unwrap_or(deadline);
        let mut poll: Vec<_> = links
            .iter()
            .map(|link| libc::pollfd {
                fd: link.socket.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            })
            .collect();
        let wait = deadline
            .min(next_send)
            .saturating_duration_since(Instant::now())
            .as_millis()
            .min(i32::MAX as u128) as i32;
        // SAFETY: poll has exactly the declared initialized entries, whose fds
        // remain owned by links for this whole call.
        if unsafe { libc::poll(poll.as_mut_ptr(), poll.len() as _, wait) } < 0
            && io::Error::last_os_error().kind() != io::ErrorKind::Interrupted
        {
            return Err(Error::Unavailable);
        }
        for (link, ready) in links.iter_mut().zip(poll) {
            if ready.revents & libc::POLLIN != 0 {
                if let Ok(size) = link.receive(
                    caches.entry(link.index).or_insert_with(&new_cache),
                    &mut buffer,
                    Instant::now(),
                ) {
                    consumed += size;
                }
            }
        }
    }
    if !sent {
        return Err(Error::Unavailable);
    }
    Ok(caches.into_values().collect())
}

fn combine(discoveries: impl IntoIterator<Item = Discovery>) -> Discovery {
    let mut result = Discovery::default();
    for found in discoveries {
        result.devices.extend(found.devices);
        // An ambiguous hostname across links must not redirect a daemon result
        // to the last link visited. The numeric direct results remain usable.
        for (host, ip) in found.hosts {
            result
                .hosts
                .entry(host)
                .and_modify(|old| {
                    if *old != ip {
                        *old = IpAddr::V4(Ipv4Addr::UNSPECIFIED);
                    }
                })
                .or_insert(ip);
        }
    }
    result.hosts.retain(|_, ip| usable(*ip));
    result.devices.truncate(MAX_PRINTERS);
    result
}
