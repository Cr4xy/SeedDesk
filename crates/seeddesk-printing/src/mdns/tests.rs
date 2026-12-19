use super::*;

fn encode_name(value: &str) -> Vec<u8> {
    let mut bytes = Vec::new();
    for label in value.split('.') {
        bytes.push(label.len() as u8);
        bytes.extend(label.as_bytes());
    }
    bytes.push(0);
    bytes
}

fn rr(owner: &str, kind: u16, ttl: u32, data: Vec<u8>) -> Vec<u8> {
    let mut bytes = encode_name(owner);
    bytes.extend(kind.to_be_bytes());
    bytes.extend(1u16.to_be_bytes());
    bytes.extend(ttl.to_be_bytes());
    bytes.extend((data.len() as u16).to_be_bytes());
    bytes.extend(data);
    bytes
}

fn packet(records: &[Vec<u8>]) -> Vec<u8> {
    let mut bytes = ID.to_be_bytes().to_vec();
    bytes.extend([0x84, 0, 0, 0]);
    bytes.extend((records.len() as u16).to_be_bytes());
    bytes.extend([0; 4]);
    for record in records {
        bytes.extend(record);
    }
    bytes
}

fn advertisement(secure: bool, resource: Option<&str>, port: u16) -> Vec<Vec<u8>> {
    let service = if secure {
        "_ipps._tcp.local"
    } else {
        "_ipp._tcp.local"
    };
    let instance = format!("Example Laser 100.{service}");
    let mut srv = vec![0; 4];
    srv.extend(port.to_be_bytes());
    srv.extend(encode_name("fixture-printer.local"));
    let mut txt = Vec::new();
    for field in [
        Some("ty=Generic IPP model".to_owned()),
        resource.map(|rp| format!("rp={rp}")),
    ]
    .into_iter()
    .flatten()
    {
        txt.push(field.len() as u8);
        txt.extend(field.as_bytes());
    }
    vec![
        rr(service, 12, 120, encode_name(&instance)),
        rr(&instance, 33, 120, srv),
        rr(&instance, 16, 120, txt),
        rr("fixture-printer.local", 1, 120, vec![192, 0, 2, 30]),
    ]
}

#[test]
fn advertised_address_port_and_path_replace_the_legacy_hostname_guess() {
    let now = Instant::now();
    let mut cache = Cache::default();
    // Each record may arrive separately, in any order, with missing ones queried.
    let records = advertisement(false, Some("printers/color"), 8631);
    for record in records.iter().rev() {
        cache.receive(&packet(std::slice::from_ref(record)), now);
    }
    let local = cache.discovery(now);
    let address = "ipp://192.0.2.30:8631/printers/color";
    assert_eq!(
        local.devices,
        vec![Device {
            model: "Example Laser 100".into(),
            address: address.into()
        }]
    );
    assert_eq!(crate::driverless_address("socket://fixture-printer"), None);
    let devices = crate::merge_local(
        Ok(vec![]),
        Ok(vec![Device {
            model: "Brother".into(),
            address: "ipp://fixture-printer.local.:8631/printers/color".into(),
        }]),
        Ok(local),
    )
    .unwrap();
    assert_eq!(
        devices.len(),
        1,
        "the daemon and direct search describe the same endpoint"
    );
    assert_eq!(devices[0].address, address);
    assert!(!devices[0].model.is_empty());
}

#[test]
fn missing_records_are_queried_and_never_replaced_with_a_default_resource() {
    let now = Instant::now();
    let records = advertisement(false, Some("ipp/print"), 631);
    let mut cache = Cache::default();
    cache.receive(&packet(&records[..1]), now);
    let instance = Name(vec![
        "Example Laser 100".into(),
        "_ipp".into(),
        "_tcp".into(),
        "local".into(),
    ]);
    assert!(cache.questions(now).contains(&(instance.clone(), 16)));
    assert!(cache.questions(now).contains(&(instance, 33)));
    assert!(cache.discovery(now).devices.is_empty());
    cache.receive(&packet(&records[1..3]), now);
    assert!(cache
        .questions(now)
        .contains(&(Name(vec!["fixture-printer".into(), "local".into()]), 1)));
    assert!(cache.discovery(now).devices.is_empty());
    cache.receive(&packet(&records[3..]), now);
    assert_eq!(cache.discovery(now).devices.len(), 1);
    for (resource, port) in [
        (None, 631),
        (Some(""), 631),
        (Some("ipp/print"), 0),
        (Some("../admin"), 631),
    ] {
        let mut cache = Cache::default();
        cache.receive(&packet(&advertisement(false, resource, port)), now);
        assert!(cache.discovery(now).devices.is_empty());
    }
}

#[test]
fn secure_services_retain_certificate_names_and_ipv6_is_bracketed() {
    let now = Instant::now();
    let mut cache = Cache::default();
    cache.receive(&packet(&advertisement(true, Some("ipp/print"), 443)), now);
    let found = cache.discovery(now);
    let mut device = found.devices[0].clone();
    assert_eq!(device.address, "ipps://fixture-printer.local:443/ipp/print");
    found.resolve(&mut device);
    assert_eq!(device, found.devices[0]);
    let mut records = advertisement(false, Some("ipp/print"), 631);
    records[3] = rr(
        "fixture-printer.local",
        28,
        120,
        "2001:db8::5".parse::<Ipv6Addr>().unwrap().octets().to_vec(),
    );
    let mut cache = Cache::default();
    cache.receive(&packet(&records), now);
    assert_eq!(
        cache.discovery(now).devices[0].address,
        "ipp://[2001:db8::5]:631/ipp/print"
    );
    assert!(!usable("fe80::1".parse().unwrap()));
    assert!(!usable("224.0.0.251".parse().unwrap()));
}

#[test]
fn expired_and_withdrawn_advertisements_do_not_produce_a_printer() {
    let now = Instant::now();
    let records = advertisement(false, Some("ipp/print"), 631);
    let mut cache = Cache::default();
    cache.receive(&packet(&records), now);
    assert_eq!(cache.discovery(now).devices.len(), 1);
    assert!(cache
        .discovery(now + Duration::from_secs(121))
        .devices
        .is_empty());
    cache.receive(
        &packet(&[rr(
            "_ipp._tcp.local",
            12,
            0,
            encode_name("Example Laser 100._ipp._tcp.local"),
        )]),
        now,
    );
    assert!(cache.discovery(now).devices.is_empty());
}

#[test]
fn different_links_never_complete_each_others_records_or_resolve_ambiguous_names() {
    let now = Instant::now();
    let records = advertisement(false, Some("ipp/print"), 631);
    let mut first = Cache::default();
    let mut second = Cache::default();
    first.receive(&packet(&records[..3]), now);
    second.receive(&packet(&records[3..]), now);
    assert!(combine([first.discovery(now), second.discovery(now)])
        .devices
        .is_empty());
    first.receive(&packet(&records[3..]), now);
    let mut other = advertisement(false, Some("ipp/print"), 631);
    other[3] = rr("fixture-printer.local", 1, 120, vec![198, 51, 100, 30]);
    second = Cache::default();
    second.receive(&packet(&other), now);
    let combined = combine([first.discovery(now), second.discovery(now)]);
    assert_eq!(combined.devices.len(), 2);
    let mut device = Device {
        model: "Brother".into(),
        address: "ipp://fixture-printer.local:631/ipp/print".into(),
    };
    let original = device.clone();
    combined.resolve(&mut device);
    assert_eq!(device, original);
}

#[test]
fn dns_parser_accepts_compression_and_rejects_malformed_or_unrelated_packets() {
    let bytes = packet(&advertisement(false, Some("ipp/print"), 631));
    for end in 0..bytes.len() {
        assert!(records(&bytes[..end]).is_none(), "truncated at {end}");
    }
    for (offset, value) in [(0, 0), (2, 0), (2, 0x86), (3, 3), (4, 255)] {
        let mut bad = bytes.clone();
        bad[offset] = value;
        assert!(records(&bad).is_none());
    }
    let mut compressed = encode_name("printer.local");
    let mut at = compressed.len();
    compressed.extend([0xc0, 0]);
    assert_eq!(name(&compressed, &mut at).unwrap().host(), "printer.local");
    assert_eq!(at, compressed.len());
    assert!(name(&[0xc0, 0], &mut 0).is_none());
    assert!(name(&[0xc0, 2, 0], &mut 0).is_none());
    assert!(name(&[64; 100], &mut 0).is_none());
}

#[test]
fn responses_must_come_from_the_queried_link() {
    let network = (
        "192.0.2.8".parse().unwrap(),
        "255.255.255.0".parse().unwrap(),
    );
    assert!(on_link("192.0.2.30:5353".parse().unwrap(), network, 2));
    assert!(!on_link("198.51.100.30:5353".parse().unwrap(), network, 2));
    let network = (
        "fe80::8".parse().unwrap(),
        "ffff:ffff:ffff:ffff::".parse().unwrap(),
    );
    assert!(on_link(
        SocketAddrV6::new("fe80::9".parse().unwrap(), 5353, 0, 2).into(),
        network,
        2
    ));
    assert!(!on_link(
        SocketAddrV6::new("fe80::9".parse().unwrap(), 5353, 0, 3).into(),
        network,
        2
    ));
}

#[test]
fn one_interface_combines_ipv4_ipv6_and_daemon_discovery_into_one_printer() {
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    };
    let mut v6 = advertisement(false, Some("ipp/print"), 8631);
    v6[3] = rr(
        "fixture-printer.local",
        28,
        120,
        "fec0::5054:ff:fe12:3456"
            .parse::<Ipv6Addr>()
            .unwrap()
            .octets()
            .to_vec(),
    );
    // Separate sockets stand in for the two address families on one interface.
    // DNS can carry either address record over either transport.
    let replies = [v6, advertisement(false, Some("ipp/print"), 8631)];
    let stop = Arc::new(AtomicBool::new(false));
    let mut workers = Vec::new();
    let mut links = Vec::new();
    for records in replies {
        let server = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        server
            .set_read_timeout(Some(Duration::from_millis(50)))
            .unwrap();
        let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        socket.set_nonblocking(true).unwrap();
        links.push(Link {
            socket,
            destination: server.local_addr().unwrap(),
            network: (
                IpAddr::V4(Ipv4Addr::LOCALHOST),
                IpAddr::V4(Ipv4Addr::new(255, 0, 0, 0)),
            ),
            index: 7,
            queries: BTreeMap::new(),
        });
        let stopped = stop.clone();
        workers.push(std::thread::spawn(move || {
            let reply = packet(&records);
            let deadline = Instant::now() + Duration::from_secs(10);
            let mut buffer = [0; 512];
            let mut answered = false;
            while !stopped.load(Ordering::Acquire) && Instant::now() < deadline {
                if let Ok((_, peer)) = server.recv_from(&mut buffer) {
                    server.send_to(&reply, peer).unwrap();
                    answered = true;
                }
            }
            answered
        }));
    }
    let result = search(links, DEVICE_SEARCH);
    stop.store(true, Ordering::Release);
    let answered: Vec<_> = workers
        .into_iter()
        .map(|worker| worker.join().unwrap())
        .collect();
    assert!(answered.into_iter().all(|answered| answered));
    let devices = crate::merge_local(
        Ok(vec![]),
        Ok(vec![Device {
            model: "Example Laser 100".into(),
            address: "ipp://fixture-printer.local:8631/ipp/print".into(),
        }]),
        result,
    )
    .unwrap();
    assert_eq!(
        devices,
        vec![Device {
            model: "Example Laser 100".into(),
            address: "ipp://192.0.2.30:8631/ipp/print".into(),
        }]
    );
}

#[test]
fn a_real_udp_reply_supplies_discovery_when_both_host_services_are_unavailable() {
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    };
    let server = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    server
        .set_read_timeout(Some(Duration::from_millis(50)))
        .unwrap();
    let destination = server.local_addr().unwrap();
    let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    socket.set_nonblocking(true).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let stopped = stop.clone();
    let worker = std::thread::spawn(move || {
        let records = advertisement(false, Some("ipp/print"), 631);
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut buffer = [0; 512];
        while !stopped.load(Ordering::Acquire) && Instant::now() < deadline {
            if let Ok((size, peer)) = server.recv_from(&mut buffer) {
                if size >= 12 && buffer[..2] == ID.to_be_bytes() {
                    let mut at = 12;
                    let queried = name(&buffer[..size], &mut at).unwrap();
                    let kind = word(&buffer[..size], &mut at).unwrap();
                    let record = match kind {
                        12 if queried == Name::service(false) => Some(&records[0]),
                        33 => Some(&records[1]),
                        16 => Some(&records[2]),
                        1 => Some(&records[3]),
                        _ => None,
                    };
                    if let Some(record) = record {
                        server
                            .send_to(&packet(std::slice::from_ref(record)), peer)
                            .unwrap();
                    }
                }
            }
        }
    });
    let result = search(
        vec![Link {
            socket,
            destination,
            network: (
                IpAddr::V4(Ipv4Addr::LOCALHOST),
                IpAddr::V4(Ipv4Addr::new(255, 0, 0, 0)),
            ),
            index: 0,
            queries: BTreeMap::new(),
        }],
        DEVICE_SEARCH,
    );
    stop.store(true, Ordering::Release);
    worker.join().unwrap();
    let devices =
        crate::merge_local(Err(Error::Unauthorized), Err(Error::Unavailable), result).unwrap();
    assert_eq!(
        devices,
        vec![Device {
            model: "Example Laser 100".into(),
            address: "ipp://192.0.2.30:631/ipp/print".into()
        }]
    );
}

#[test]
fn browsed_file_services_report_their_instance_host_port_addresses_and_text() {
    let now = Instant::now();
    let asked = ["_smb._tcp", "_nfs._tcp"];
    let mut cache = Cache::browsing(asked.iter().map(|s| Name::browsed(s)).collect());
    let mut srv = vec![0; 4];
    srv.extend(445u16.to_be_bytes());
    srv.extend(encode_name("nas.local"));
    let mut nfs = vec![0; 4];
    nfs.extend(2049u16.to_be_bytes());
    nfs.extend(encode_name("nas.local"));
    let path = b"path=/volume1/media";
    let mut txt = vec![path.len() as u8];
    txt.extend(path);
    // A printer on the same link is not what this search asked for.
    let mut records = advertisement(false, Some("ipp/print"), 631);
    records.extend([
        rr(
            "_smb._tcp.local",
            12,
            120,
            encode_name("Living Room NAS._smb._tcp.local"),
        ),
        rr("Living Room NAS._smb._tcp.local", 33, 120, srv),
        rr(
            "_nfs._tcp.local",
            12,
            120,
            encode_name("Media._nfs._tcp.local"),
        ),
        rr("Media._nfs._tcp.local", 33, 120, nfs),
        rr("Media._nfs._tcp.local", 16, 120, txt),
        rr("nas.local", 1, 120, vec![192, 0, 2, 40]),
    ]);
    cache.receive(&packet(&records), now);
    let mut found = cache.advertised(now, &asked);
    found.sort_by(|a, b| a.service.cmp(&b.service));
    assert_eq!(
        found,
        vec![
            Advertised {
                service: "_nfs._tcp".into(),
                instance: "Media".into(),
                host: "nas.local".into(),
                port: 2049,
                addresses: vec!["192.0.2.40".parse().unwrap()],
                text: vec![("path".into(), "/volume1/media".into())],
            },
            Advertised {
                service: "_smb._tcp".into(),
                instance: "Living Room NAS".into(),
                host: "nas.local".into(),
                port: 445,
                addresses: vec!["192.0.2.40".parse().unwrap()],
                text: Vec::new(),
            },
        ]
    );
    // Missing records are asked for; a service without an address is not reported.
    let mut partial = Cache::browsing(vec![Name::browsed("_smb._tcp")]);
    partial.receive(&packet(&records[4..6]), now);
    assert!(partial.advertised(now, &["_smb._tcp"]).is_empty());
    assert!(partial
        .questions(now)
        .contains(&(Name(vec!["nas".into(), "local".into()]), 1)));
}
