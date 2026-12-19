//! Advertised services become the locations they would be saved as.
use super::*;

fn advertised(service: &str, instance: &str, port: u16, text: &[(&str, &str)]) -> Advertised {
    Advertised {
        service: service.into(),
        instance: instance.into(),
        host: "nas.local".into(),
        port,
        addresses: vec![
            "192.0.2.40".parse().unwrap(),
            "2001:db8::40".parse().unwrap(),
        ],
        text: text
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect(),
    }
}

fn found_with(services: &[Advertised], resolvable: bool) -> Vec<(String, String)> {
    found(services, &|_, _| resolvable)
        .into_iter()
        .map(|found| (found.name, found.server))
        .collect()
}

#[test]
fn each_protocol_becomes_its_own_location_with_default_ports_left_out() {
    let services = [
        advertised("_smb._tcp", "Living Room NAS", 445, &[]),
        advertised("_nfs._tcp", "Media", 2049, &[("path", "/volume1/media")]),
        advertised("_webdavs._tcp", "Files", 5006, &[("path", "/dav")]),
        advertised("_sftp-ssh._tcp", "Shell", 22, &[]),
    ];
    assert_eq!(
        found_with(&services, true),
        [
            ("Files".into(), "https://nas.local:5006/dav".into()),
            ("Living Room NAS".into(), "smb://nas.local/".into()),
            ("Media".into(), "nfs://nas.local/volume1/media".into()),
            ("Shell".into(), "nas.local".into()),
        ]
    );
}

#[test]
fn a_name_the_system_cannot_resolve_is_replaced_by_its_address_except_for_https() {
    let services = [
        advertised("_smb._tcp", "NAS", 1445, &[]),
        advertised("_webdavs._tcp", "Files", 443, &[]),
    ];
    // IPv4 is preferred; a certificate needs the name, so HTTPS is left out.
    assert_eq!(
        found_with(&services, false),
        [("NAS".into(), "smb://192.0.2.40:1445/".into())]
    );
    let mut only_v6 = advertised("_smb._tcp", "NAS", 445, &[]);
    only_v6.addresses.remove(0);
    assert_eq!(
        found_with(&[only_v6], false),
        [("NAS".into(), "smb://[2001:db8::40]/".into())]
    );
}

#[test]
fn services_a_location_cannot_reach_are_left_out_and_repeats_are_shown_once() {
    let services = [
        // NFS without its exported folder, SSH on another port.
        advertised("_nfs._tcp", "Media", 2049, &[]),
        advertised("_sftp-ssh._tcp", "Shell", 2222, &[]),
        // The same share answering on two links.
        advertised("_smb._tcp", "NAS", 445, &[]),
        advertised("_smb._tcp", "NAS", 445, &[]),
        // A folder name that would leave its root.
        advertised("_nfs._tcp", "Escape", 2049, &[("path", "/a/../b")]),
    ];
    assert_eq!(
        found_with(&services, true),
        [("NAS".into(), "smb://nas.local/".into())]
    );
}

#[test]
fn only_a_bare_smb_server_is_asked_for_its_shares() {
    for server in ["smb://nas/share", "https://nas/", "nas", "smb://user@nas/"] {
        let shares = shares(server);
        assert!(shares.names.is_empty(), "{server}");
        assert_eq!(
            shares.note.as_deref(),
            Some("Enter an SMB server as smb://server/."),
            "{server}"
        );
    }
}
