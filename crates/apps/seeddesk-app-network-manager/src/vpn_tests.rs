use super::super::number;
use super::*;
use std::path::Path;

const UUID: &str = "12345678-1234-4234-8234-123456789abc";
const OTHER_UUID: &str = "87654321-1234-4234-8234-123456789abc";
const PATH: &str = "/org/freedesktop/NetworkManager/Settings/8";
const KEY: &str = "AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE=";
const PSK: &str = "AgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgI=";

fn draft() -> WireGuardDraft {
    WireGuardDraft {
        name: "Work tunnel".into(),
        interface: "wg0".into(),
        private_key: Secret(KEY.into()),
        addresses: vec!["10.4.0.2/24".into(), "fd42::2/64".into()],
        dns: vec!["10.4.0.1".into(), "fd42::1".into()],
        listen_port: 51820,
        mtu: 1420,
        peers: vec![PeerDraft {
            public_key: KEY.into(),
            preshared_key: Secret(PSK.into()),
            endpoint: "[2001:db8::1]:51820".into(),
            allowed_ips: vec!["0.0.0.0/0".into(), "::/0".into()],
            persistent_keepalive: 25,
        }],
    }
}
fn import_text(name: &str, interface: &str, source: &str) -> Result<WireGuardDraft, String> {
    import_wireguard(name, interface, source.as_bytes()).map_err(|e| match e {
        WireGuardFileError::Invalid(reason) => reason,
        WireGuardFileError::Unreadable => "unreadable".into(),
    })
}
fn source() -> String {
    format!("[Interface]\nPrivateKey = {KEY}\nAddress = 10.4.0.2/24, fd42::2/64\nDNS = 10.4.0.1, fd42::1\nListenPort = 51820\nMTU = 1420\nTable = auto\n[Peer]\nPublicKey = {KEY}\nPresharedKey = {PSK}\nEndpoint = [2001:db8::1]:51820\nAllowedIPs = 0.0.0.0/0, ::/0\nPersistentKeepalive = 25\n")
}

#[test]
fn wireguard_import_and_manual_build_have_the_same_settings_and_exact_secrets() {
    let imported = import_text("Work tunnel", "wg0", &source()).unwrap();
    assert_eq!(imported, draft());
    let settings = imported.settings(UUID).unwrap();
    let connection = settings.entry("connection").unwrap();
    assert_eq!(text(connection, "uuid"), UUID);
    assert_eq!(super::super::flag(connection, "autoconnect"), Some(false));
    let wg = settings.entry("wireguard").unwrap();
    assert_eq!(text(wg, "private-key"), KEY);
    assert_eq!(number(wg, "private-key-flags"), 0);
    let peers = wg.entry("peers").unwrap().as_items().unwrap();
    assert_eq!(text(&peers[0], "preshared-key"), PSK);
    assert_eq!(number(&peers[0], "preshared-key-flags"), 0);
    assert_eq!(number(&peers[0], "persistent-keepalive"), 25);
    for (family, dns) in [("ipv4", "10.4.0.1"), ("ipv6", "fd42::1")] {
        let section = settings.entry(family).unwrap();
        assert_eq!(text(section, "method"), "manual");
        assert_eq!(super::super::strings(section, "dns-data"), [dns]);
        assert_eq!(
            section
                .entry("address-data")
                .unwrap()
                .as_items()
                .unwrap()
                .len(),
            1
        );
    }
}

#[test]
fn scripts_and_unknown_semantics_are_refused_without_echoing_file_content() {
    for option in [
        "PreUp",
        "PostUp",
        "PreDown",
        "PostDown",
        "SaveConfig",
        "FwMark",
        "Table",
        "UnknownSecret",
    ] {
        let source = source().replace("Table = auto", &format!("{option} = private-user-content"));
        let error = import_text("Work tunnel", "wg0", &source).unwrap_err();
        assert!(!error.contains("private-user-content"));
        assert!(!error.contains(KEY));
        assert!(!error.contains(PSK));
    }
    let error = import_text(
        "Work",
        "wg0",
        &source().replace("DNS = 10.4.0.1, fd42::1", "DNS = internal.example"),
    )
    .unwrap_err();
    assert!(!error.contains("internal.example"));
}

#[test]
fn wireguard_rejects_bad_keys_padding_and_lengths_without_credential_disclosure() {
    for key in [
        "",
        "AAAA",
        "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=",
        "AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEB=",
        "AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEA",
        "AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE= ",
    ] {
        let mut d = draft();
        d.private_key = Secret(key.into());
        assert!(d.validate().is_err());
    }
    let mut d = draft();
    d.private_key = Secret("sensitive-invalid-private-key".into());
    d.peers[0].preshared_key = Secret("sensitive-invalid-peer-key".into());
    let said = format!("{d:?} {:?}", d.validate());
    assert!(!said.contains("sensitive-invalid-private-key"));
    assert!(!said.contains("sensitive-invalid-peer-key"));
    assert!(!format!("{:?}", draft()).contains(PSK));
}

#[test]
fn endpoints_and_interface_ip_families_are_validated_before_building() {
    let mut d = draft();
    for endpoint in [
        "vpn.example:443",
        "192.0.2.8:51820",
        "[2001:db8::8]:51820",
        "",
    ] {
        d.peers[0].endpoint = endpoint.into();
        assert!(d.validate().is_ok(), "{endpoint}");
    }
    for endpoint in [
        "2001:db8::8:51820",
        "https://vpn.example:443",
        "user@vpn.example:443",
        "vpn.example:0",
        "vpn.example:65536",
        "0.0.0.0:443",
        "[::]:443",
        "999.1.2.3:443",
        " vpn.example:443",
    ] {
        d.peers[0].endpoint = endpoint.into();
        assert!(d.validate().is_err(), "{endpoint}");
    }
    for address in [
        "10.0.0.1/33",
        "fd42::1/129",
        "10.0.0.1",
        "0.0.0.0/24",
        "224.1.1.1/24",
    ] {
        d = draft();
        d.addresses = vec![address.into()];
        assert!(d.validate().is_err());
    }
    d = draft();
    d.mtu = 1200;
    assert!(d.validate().is_err());
    d = draft();
    d.addresses = vec!["10.4.0.2/24".into()];
    assert!(d.validate().is_err());
}

#[test]
fn optional_peer_key_is_not_required_and_ranges_are_canonicalized() {
    let mut d = draft();
    d.peers[0].preshared_key = Secret::default();
    d.peers[0].allowed_ips = vec!["10.4.0.17/24".into(), "fd42::1234/64".into()];
    let settings = d.settings(UUID).unwrap();
    let peer = &settings
        .entry("wireguard")
        .unwrap()
        .entry("peers")
        .unwrap()
        .as_items()
        .unwrap()[0];
    assert_eq!(number(peer, "preshared-key-flags"), 4);
    assert!(peer.entry("preshared-key").is_none());
    assert_eq!(
        super::super::strings(peer, "allowed-ips"),
        ["10.4.0.0/24", "fd42::/64"]
    );
    d.peers[0].allowed_ips.push("10.4.0.1/24".into());
    assert!(d.validate().is_err());
}

#[test]
fn repeated_or_misplaced_sections_and_required_fields_are_not_silently_discarded() {
    for input in [
        source().replace("PrivateKey =", &format!("PrivateKey = {KEY}\nPrivateKey =")),
        format!("[Peer]\nPublicKey = {KEY}\n{}", source()),
        format!("{}\n[Interface]\nPrivateKey = {KEY}\n", source()),
        source().replace("[Peer]", "[Unrecognized]"),
        source().replace("[Peer]", "[Peer]\nEmpty = "),
    ] {
        assert!(import_text("Work", "wg0", &input).is_err());
    }
    assert!(import_text("Work", "wg0", "[Interface]\n").is_err());
    let repeated = source().replace(
        "Address = 10.4.0.2/24, fd42::2/64",
        "Address = 10.4.0.2/24\nAddress = fd42::2/64",
    );
    assert!(import_text("Work", "wg0", &repeated).is_ok());
}

#[test]
fn form_retains_invalid_text_and_credentials_on_failure_and_ignores_late_events() {
    let mut form = Form::new(WireGuardTextDraft::from(draft()));
    form.edit().unwrap().listen_port = "unfinished".into();
    assert!(form.submit(3, UUID).is_err());
    assert_eq!(form.draft().listen_port, "unfinished");
    form.edit().unwrap().listen_port = "51820".into();
    form.submit(4, UUID).unwrap();
    assert!(form.edit().is_none());
    assert!(form.submit(5, UUID).is_err());
    assert!(!form.complete(3, CreationResult::Failed("stale".into())));
    assert!(form.complete(4, CreationResult::Failed("Not authorized".into())));
    assert_eq!(form.draft().private_key.0, KEY);
    assert_eq!(form.draft().peers[0].preshared_key.0, PSK);
    form.submit(6, UUID).unwrap();
    form.cancel();
    assert!(form.draft().private_key.0.is_empty());
    assert!(form.draft().peers[0].preshared_key.0.is_empty());
    assert!(form.complete(
        6,
        CreationResult::Saved {
            path: PATH.into(),
            uuid: UUID.into()
        }
    ));
    assert!(form.saved.is_some());
    assert!(form
        .status
        .as_ref()
        .unwrap()
        .contains("before cancellation"));
}

#[test]
fn form_verifies_created_uuid_and_locks_uncertain_outcomes_and_saved_profiles() {
    let mut form = Form::new(WireGuardTextDraft::from(draft()));
    form.submit(1, UUID).unwrap();
    form.complete(
        1,
        CreationResult::Saved {
            path: PATH.into(),
            uuid: OTHER_UUID.into(),
        },
    );
    assert!(form.edit().is_none());
    assert!(form.saved.is_none());
    assert!(form.submit(2, UUID).is_err());
    assert_eq!(form.draft().private_key.0, KEY);
    form.complete(
        1,
        CreationResult::Saved {
            path: PATH.into(),
            uuid: UUID.into(),
        },
    );
    assert_eq!(form.saved, Some((PATH.into(), UUID.into())));
    assert!(form.draft().private_key.0.is_empty());
    assert!(form.edit().is_none());
}

#[test]
fn tunnel_guard_rejects_changed_uuid_kind_and_path() {
    let identity = TunnelIdentity {
        connection: PATH.into(),
        uuid: UUID.into(),
        kind: TunnelKind::WireGuard,
    };
    let settings = draft().settings(UUID).unwrap();
    identity.verify(&settings).unwrap();
    assert!(identity
        .verify(&draft().settings(OTHER_UUID).unwrap())
        .is_err());
    let wrong_kind = TunnelIdentity {
        kind: TunnelKind::Vpn,
        ..identity.clone()
    };
    assert!(wrong_kind.verify(&settings).is_err());
    let invalid_path = TunnelIdentity {
        connection: "/another/service/8".into(),
        ..identity
    };
    assert!(invalid_path.verify(&settings).is_err());
}

#[test]
fn profile_name_byte_limit_matches_generic_transport() {
    assert!(validate_name(&"x".repeat(255)).is_ok());
    assert!(validate_name(&"x".repeat(256)).is_err());
    assert!(validate_name(&"界".repeat(85)).is_ok());
    assert!(validate_name(&"界".repeat(86)).is_err());
}

/// Distinct canonical 32-byte keys: the final sextet stays 'A', so its unused
/// bits are zero, and the leading sextets encode the index.
fn key(n: usize) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut value = n + 1;
    let mut key = String::new();
    for _ in 0..4 {
        key.push(char::from(ALPHABET[value % 64]));
        value /= 64;
    }
    key + &"A".repeat(39) + "="
}

/// A finite profile past every count the importer and form used to refuse:
/// 65 addresses, 33 DNS servers, 129 peers and 257 ranges on one peer.
fn large_draft() -> WireGuardDraft {
    let mut d = draft();
    d.addresses = (0..65).map(|n| format!("10.4.{n}.2/24")).collect();
    d.dns = (0..33).map(|n| format!("10.4.{n}.1")).collect();
    d.peers = (0..129)
        .map(|n| PeerDraft {
            public_key: key(n),
            preshared_key: Secret::default(),
            endpoint: format!("192.0.2.{}:51820", n % 250 + 1),
            allowed_ips: if n == 0 {
                (0..257)
                    .map(|r| format!("10.{}.{}.0/24", 100 + r / 256, r % 256))
                    .collect()
            } else {
                vec![format!("172.16.{n}.0/24")]
            },
            persistent_keepalive: 0,
        })
        .collect();
    d
}
fn large_source(d: &WireGuardDraft) -> String {
    let mut source = format!(
        "[Interface]\nPrivateKey = {KEY}\nAddress = {}\nDNS = {}\nListenPort = 51820\nMTU = 1420\n",
        d.addresses.join(", "),
        d.dns.join(", ")
    );
    for peer in &d.peers {
        source += &format!(
            "[Peer]\nPublicKey = {}\nEndpoint = {}\nAllowedIPs = {}\nPersistentKeepalive = 0\n",
            peer.public_key,
            peer.endpoint,
            peer.allowed_ips.join(", ")
        );
    }
    source
}

#[test]
fn finite_profiles_past_former_fixed_counts_validate_import_and_build() {
    let d = large_draft();
    assert_eq!(d.validate(), Ok(()));
    assert_eq!(
        import_text("Work tunnel", "wg0", &large_source(&d)),
        Ok(d.clone())
    );
    assert_eq!(WireGuardTextDraft::from(d.clone()).parse(), Ok(d.clone()));
    let settings = d.settings(UUID).unwrap();
    let wg = settings.entry("wireguard").unwrap();
    let peers = wg.entry("peers").unwrap().as_items().unwrap();
    assert_eq!(peers.len(), 129);
    assert_eq!(super::super::strings(&peers[0], "allowed-ips").len(), 257);
    let ipv4 = settings.entry("ipv4").unwrap();
    assert_eq!(
        ipv4.entry("address-data")
            .unwrap()
            .as_items()
            .unwrap()
            .len(),
        65
    );
    assert_eq!(super::super::strings(ipv4, "dns-data").len(), 33);
    // Real validation still applies at any count.
    let mut duplicate = d.clone();
    duplicate.peers[128].public_key = key(0);
    assert!(duplicate.validate().is_err());
    let mut empty = d;
    empty.peers[128].allowed_ips.clear();
    assert_eq!(
        empty.validate(),
        Err("Enter at least one allowed IP range for each peer.".into())
    );
}

#[test]
fn add_peer_has_no_fixed_count_and_stops_only_while_saving() {
    let mut form = Form::new(WireGuardTextDraft::default());
    for _ in 0..200 {
        assert!(form.add_peer());
    }
    assert_eq!(form.draft().peers.len(), 201);
    assert!(form.remove_peer(200));
    assert!(form.remove_peer(0));
    assert_eq!(form.draft().peers.len(), 199);
    form.submit(1, UUID).unwrap_err();
    let mut form = Form::new(WireGuardTextDraft::from(large_draft()));
    form.submit(2, UUID).unwrap();
    assert!(!form.add_peer());
    assert_eq!(form.draft().peers.len(), 129);
}

#[test]
fn streamed_import_discards_comments_across_chunks_and_has_no_size_cap() {
    let padding = format!("# {}\n", "x".repeat(300_000));
    let padded = format!(
        "{padding}{}{padding}{}",
        source()
            .replace("\n", "\r\n")
            .replace("Table = auto", "Table = auto # keep"),
        "\n".repeat(1_100_000)
    );
    assert!(padded.len() > 1_048_576 + 262_144);
    for capacity in [1, 7, 4096, 1 << 20] {
        let reader = std::io::BufReader::with_capacity(capacity, padded.as_bytes());
        assert_eq!(
            import_wireguard("Work tunnel", "wg0", reader),
            Ok(draft()),
            "{capacity}"
        );
    }
    // Bytes after '#' are discarded unread, so only retained lines must be UTF-8.
    let mut comment = source().into_bytes();
    comment.extend_from_slice(b"# \xff\xfe\n");
    assert_eq!(
        import_wireguard("Work tunnel", "wg0", &comment[..]),
        Ok(draft())
    );
    let mut retained = source().into_bytes();
    retained.extend_from_slice(b"\xff\n");
    assert_eq!(
        import_wireguard("Work tunnel", "wg0", &retained[..]),
        Err(WireGuardFileError::Unreadable)
    );
    for nul in [
        source().replace("MTU = 1420", "MTU = 14\x0020"),
        source() + "# comment \0\n",
    ] {
        assert_eq!(
            import_text("Work tunnel", "wg0", &nul),
            Err("Choose a WireGuard file without NUL bytes.".into())
        );
    }
}

#[test]
fn regular_file_import_streams_any_size_and_refuses_endless_sources() {
    use crate::{configuration::Failure, vpn_client::wireguard_file};
    static BUILT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let root = std::env::temp_dir().join(format!(
        "sd-settings-wireguard-{}-{}",
        std::process::id(),
        BUILT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let _ignored = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let file = root.join("large.conf");
    let d = large_draft();
    let source = format!("# {}\n{}", "x".repeat(1_100_000), large_source(&d));
    seeddesk_atomic_file::write(&file, source.as_bytes()).unwrap();
    let imported = wireguard_file(&file, "Work tunnel", "wg0").unwrap();
    assert_eq!(imported.parse(), Ok(d));
    assert_eq!(
        wireguard_file(&root, "Work tunnel", "wg0").unwrap_err(),
        Failure::InvalidProfile
    );
    assert_eq!(
        wireguard_file(Path::new("/dev/zero"), "Work tunnel", "wg0").unwrap_err(),
        Failure::InvalidProfile
    );
    std::fs::remove_dir_all(&root).unwrap();
}
