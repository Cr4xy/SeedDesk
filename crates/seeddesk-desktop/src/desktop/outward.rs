//! What an app approved without network, or with only a list of domains, may
//! not make another program send for it.
//!
//! The broker hands every desktop-service request the network its caller is
//! held to (`confined_network`): the approval of its SeedDesk sandbox launch,
//! or a Flatpak's own `/.flatpak-info`. An app without network that could ask
//! a browser to open a link, hand its own file to another program, start an
//! email or take over the keyboard and pointer would send its data out
//! through a program that is not in on it. Every such request is refused
//! here, once, before it reaches the service that would carry it out:
//!
//! - opening a link of any scheme (a domain app keeps `https` links to its own
//!   domains, read as a browser reads their host) and handing any file to
//!   another program; showing a folder or an item in File Explorer stays;
//! - beginning an email draft;
//! - asking for remote control of the keyboard and pointer.
//!
//! Unconfined programs, apps with internet access and launches approved for
//! Control Desktop (which can operate other apps and send through them anyway)
//! carry no rule. What a sandbox cannot stop at all, such as the clipboard or a
//! second app with network that wants the data, the approval page names.
use super::*;
use seeddesk_core::desktop_protocol::NetworkCapability;
use seeddesk_core::egress_proxy::{DomainEgressPolicy, EgressDecision};
use seeddesk_core::resource_choice::{self as wire, PortalCall, PortalOperation, Resource};

pub(super) const OFFLINE_REASON: &str = "This app was approved without internet access, so SeedDesk does not let it open links, hand files to other programs, start emails or control the keyboard and pointer.";
pub(super) const DOMAINS_REASON: &str =
    "This app may reach only the websites it declared, so SeedDesk opened nothing else.";

/// Whether a request of a caller held to `network` would make another
/// program send for it.
pub(super) fn refused(
    network: Option<&NetworkCapability>,
    service: Option<&str>,
    body: &[u8],
) -> bool {
    let domains = match network {
        None | Some(NetworkCapability::Internet) => return false,
        Some(NetworkCapability::None) => None,
        Some(NetworkCapability::Domains { domains }) => Some(domains.as_slice()),
    };
    match service {
        Some(wire::PORTAL_SERVICE) => serde_json::from_slice::<PortalCall>(body)
            .is_ok_and(|call| prepare_refused(&call.operation, domains)),
        Some(crate::portal_dbus::email_compose::wire::SERVICE) => {
            crate::portal_dbus::email_compose::wire::Call::decode(body, false).is_ok_and(|call| {
                matches!(
                    call.operation,
                    crate::portal_dbus::email_compose::wire::Operation::Begin { .. }
                )
            })
        }
        None => crate::portal::decode_policy_call(body).is_ok_and(|call| {
            matches!(call, crate::portal::PolicyCall::CreateRemoteSession { .. })
        }),
        Some(_) => false,
    }
}

/// Whether one resource operation opens something outside the app. Only a
/// `Prepare` starts an opening; every later operation of the same request
/// follows one.
fn prepare_refused(operation: &PortalOperation, domains: Option<&[String]>) -> bool {
    let PortalOperation::Prepare {
        resource, reveal, ..
    } = operation
    else {
        return false;
    };
    match resource {
        // Showing a folder, or an item in its folder, opens File Explorer on
        // it and hands nothing to another program.
        Resource::File {
            directory: true, ..
        } => false,
        Resource::File { .. } => !reveal,
        Resource::Uri { .. } if *reveal => true,
        Resource::Uri { uri } => domains.is_none_or(|domains| !declared_https(uri, domains)),
    }
}

/// Whether `uri` is an `https` address whose host, read as a browser reads
/// it, is one of `domains` on the default port, by the rule the app's own
/// connections follow. Anything that cannot be read that way is not.
fn declared_https(uri: &[u8], domains: &[String]) -> bool {
    let Ok(uri) = std::str::from_utf8(uri) else {
        return false;
    };
    let Some(scheme) = uri.get(..8) else {
        return false;
    };
    if !scheme.eq_ignore_ascii_case("https://") {
        return false;
    }
    let rest = &uri[8..];
    // A browser ends the authority at the first of these, and reads `\` as
    // `/` in an `https` address.
    let authority = rest
        .find(['/', '\\', '?', '#'])
        .map_or(rest, |end| &rest[..end]);
    // A user part could hide the real host.
    if authority.contains('@') {
        return false;
    }
    let host = match authority.split_once(':') {
        None => authority,
        Some((host, port)) => {
            if port.is_empty()
                || !port.bytes().all(|byte| byte.is_ascii_digit())
                || port.trim_start_matches('0') != "443"
            {
                return false;
            }
            host
        }
    };
    DomainEgressPolicy::allow_only(domains.iter().cloned())
        .is_ok_and(|policy| policy.evaluate_host_port(host, 443) == EgressDecision::Allow)
}

/// The answer a refused request gets, in its own service's shape.
pub(super) fn refusal(
    request: u64,
    network: Option<&NetworkCapability>,
    service: Option<&str>,
) -> DesktopAction {
    let reason = match network {
        Some(NetworkCapability::Domains { .. }) => DOMAINS_REASON,
        _ => OFFLINE_REASON,
    };
    match service {
        Some(wire::PORTAL_SERVICE) => json_service_reply(
            request,
            &wire::PortalReply::Unavailable {
                reason: reason.to_owned(),
            },
        ),
        Some(crate::portal_dbus::email_compose::wire::SERVICE) => {
            email_compose::service::refused(request)
        }
        _ => portal_refusal(request, crate::portal::Refusal::Unsupported),
    }
}

/// The programs a refusal was shown for, per launch: the person learns once
/// per launch and program that it was stopped, so an app that keeps trying
/// cannot fill the screen, and an attempt is still seen.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct OutwardRefusals {
    shown: Vec<(DesktopApplicationInstance, String)>,
}

/// The most launch and program pairs remembered; the oldest go first.
const MAX_SHOWN: usize = 256;

impl OutwardRefusals {
    pub(super) fn launch_ended(&mut self, instance: DesktopApplicationInstance) {
        self.shown.retain(|(shown, _)| *shown != instance);
    }
}

/// Never include the refused address in the notice; it may contain exfiltrated data.
pub(super) fn notify(
    state: &mut DesktopState,
    application_id: &str,
    instance: DesktopApplicationInstance,
    network: Option<&NetworkCapability>,
    origin: &DesktopServiceOrigin,
) {
    let name = confined_program_name(application_id, origin);
    let mut first = false;
    update_generation_state(state, |generation| {
        let refusals = &mut generation.outward_refusals;
        if !refusals
            .shown
            .iter()
            .any(|(shown, program)| *shown == instance && *program == name)
        {
            if refusals.shown.len() >= MAX_SHOWN {
                refusals.shown.remove(0);
            }
            refusals.shown.push((instance, name.clone()));
            first = true;
        }
    });
    if !first {
        return;
    }
    let unread = network == Some(&NetworkCapability::None) && origin.confined_application.is_none();
    let (summary, body) = if unread {
        (
            "SeedDesk opened nothing".to_owned(),
            "SeedDesk could not check the program that asked to open something, because it had already ended, so it opened nothing.".to_owned(),
        )
    } else if matches!(network, Some(NetworkCapability::Domains { .. })) {
        (
            format!("{name} cannot open this"),
            format!("{name} may reach only the websites it declared, so SeedDesk did not let it open anything else or hand something to another program."),
        )
    } else {
        (
            format!("{name} cannot open this"),
            format!("{name} was approved without internet access, so SeedDesk did not let it open a link or hand something to another program."),
        )
    };
    report_direct_notice(state, summary, body, None);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prepare(resource: Resource, reveal: bool) -> Vec<u8> {
        let mime_type = match &resource {
            Resource::File {
                directory: true, ..
            } => "inode/directory".to_owned(),
            Resource::File { .. } => "text/plain".to_owned(),
            Resource::Uri { uri } => format!(
                "x-scheme-handler/{}",
                wire::uri_scheme(uri).unwrap_or("x").to_ascii_lowercase()
            ),
        };
        serde_json::to_vec(&PortalCall {
            service: wire::PORTAL_SERVICE.to_owned(),
            version: wire::VERSION,
            handle: "/org/freedesktop/portal/desktop/request/1_1/t".to_owned(),
            operation: PortalOperation::Prepare {
                resource,
                mime_type,
                default: None,
                ask: false,
                writable: false,
                reveal,
                activation_token: None,
                caller: None,
                runs_when_opened: false,
                remember_file: false,
            },
        })
        .unwrap()
    }

    fn link(uri: &str) -> Vec<u8> {
        prepare(
            Resource::Uri {
                uri: uri.as_bytes().to_vec(),
            },
            false,
        )
    }

    fn file(directory: bool, reveal: bool) -> Vec<u8> {
        prepare(
            Resource::File {
                path: b"/home/person/notes.txt".to_vec(),
                directory,
            },
            reveal,
        )
    }

    fn email_begin() -> Vec<u8> {
        use crate::portal_dbus::email_compose::{wire, Fields};
        wire::encode(&wire::Call::new(
            wire::Scope {
                bus: seeddesk_core::service_principal::DelegatedProcessIdentity {
                    pid: 7,
                    start_ticks: 9,
                },
                sender: ":1.7".to_owned(),
                handle: "/org/freedesktop/portal/desktop/request/1_7/t".to_owned(),
            },
            wire::Operation::Begin {
                fields: Fields::default(),
                attachments: 0,
                parent: String::new(),
                activation_token: None,
                association_hint: None,
            },
        ))
        .unwrap()
    }

    fn remote_session() -> Vec<u8> {
        crate::portal::encode_policy_call(crate::portal::PolicyCall::CreateRemoteSession {
            request_handle: "/org/freedesktop/portal/desktop/request/1_7/r".to_owned(),
            session_handle: "/org/freedesktop/portal/desktop/session/1_7/s".to_owned(),
        })
        .unwrap()
    }

    const OPEN: Option<&str> = Some(wire::PORTAL_SERVICE);
    const EMAIL: Option<&str> = Some(crate::portal_dbus::email_compose::wire::SERVICE);

    #[test]
    fn unconfined_programs_and_apps_with_internet_keep_every_way_out() {
        seeddesk_test_seal::seal_test!();
        for network in [None, Some(&NetworkCapability::Internet)] {
            for (service, body) in [
                (OPEN, link("https://example.com/")),
                (OPEN, link("mailto:someone@example.com")),
                (OPEN, file(false, false)),
                (EMAIL, email_begin()),
                (None, remote_session()),
            ] {
                assert!(!refused(network, service, &body), "{network:?} {service:?}");
            }
        }
    }

    #[test]
    fn an_app_without_network_opens_no_link_or_file_but_shows_folders() {
        seeddesk_test_seal::seal_test!();
        let offline = Some(&NetworkCapability::None);
        for body in [
            link("https://example.com/"),
            link("mailto:someone@example.com?body=secret"),
            link("magnet:?xt=urn:btih:0123&tr=https://tracker.example/announce"),
            link("webcal://calendar.example/feed"),
            file(false, false),
            prepare(
                Resource::Uri {
                    uri: b"https://example.com/".to_vec(),
                },
                true,
            ),
        ] {
            assert!(refused(offline, OPEN, &body));
        }
        assert!(!refused(offline, OPEN, &file(true, false)));
        assert!(!refused(offline, OPEN, &file(false, true)));
        assert!(!refused(offline, OPEN, &file(true, true)));
        // The later steps of a request only follow its `Prepare`.
        let cancel = serde_json::to_vec(&PortalCall {
            service: wire::PORTAL_SERVICE.to_owned(),
            version: wire::VERSION,
            handle: "/org/freedesktop/portal/desktop/request/1_1/t".to_owned(),
            operation: PortalOperation::Cancel,
        })
        .unwrap();
        assert!(!refused(offline, OPEN, &cancel));
        // Asking whether a scheme has a program carries nothing out.
        let supported = serde_json::to_vec(&PortalCall {
            service: wire::PORTAL_SERVICE.to_owned(),
            version: wire::VERSION,
            handle: "/org/freedesktop/portal/desktop/request/1_1/t".to_owned(),
            operation: PortalOperation::SchemeSupported {
                scheme: "https".to_owned(),
                default: None,
            },
        })
        .unwrap();
        assert!(!refused(offline, OPEN, &supported));
        assert!(!refused(offline, Some("file_question"), b"{}"));
    }

    #[test]
    fn a_domain_app_opens_only_https_links_to_its_own_domains() {
        seeddesk_test_seal::seal_test!();
        let network = NetworkCapability::Domains {
            domains: vec!["api.example.com".to_owned()],
        };
        let domains = Some(&network);
        for uri in [
            "https://api.example.com/x",
            "HTTPS://API.example.com",
            "https://api.example.com:443/",
            "https://api.example.com\\x",
            "https://api.example.com?q=1",
            "https://api.example.com#top",
        ] {
            assert!(!refused(domains, OPEN, &link(uri)), "{uri}");
        }
        for uri in [
            "https://api.example.com:8443/",
            "https://api.example.com:/",
            "https://user@api.example.com/",
            "https://api.example.com@evil.example/",
            "https://evil.example\\.api.example.com/",
            "https://api.example.com%2eevil.example/",
            "https://api.example.com./",
            "https:api.example.com",
            "http://api.example.com/",
            "https://example.com/",
            "mailto:someone@api.example.com",
        ] {
            assert!(refused(domains, OPEN, &link(uri)), "{uri}");
        }
        assert!(refused(domains, OPEN, &file(false, false)));
        assert!(!refused(domains, OPEN, &file(true, false)));
    }

    #[test]
    fn neither_an_offline_nor_a_domain_app_starts_an_email_or_remote_control() {
        seeddesk_test_seal::seal_test!();
        let domains = NetworkCapability::Domains {
            domains: vec!["api.example.com".to_owned()],
        };
        for network in [&NetworkCapability::None, &domains] {
            assert!(refused(Some(network), EMAIL, &email_begin()));
            assert!(refused(Some(network), None, &remote_session()));
        }
    }

    /// One request event of `application` in `instance`, asked by a
    /// confined `flatpak` (named by its id) or, without one, by a caller the
    /// broker could not read.
    fn ask(
        state: DesktopState,
        request: u64,
        instance: DesktopApplicationInstance,
        network: NetworkCapability,
        flatpak: Option<&str>,
    ) -> (DesktopState, DesktopAction) {
        let mut origin = super::super::portal_test_support::service_origin(
            (400, 40),
            Some((501, 51)),
            Some("seedterm"),
            BTreeMap::new(),
        );
        origin.confined_application = flatpak.map(|application_id| {
            Box::new(ConfinedApplication::Flatpak {
                application_id: application_id.to_owned(),
            })
        });
        let DesktopResponse::Updated { state, action, .. } = handle_request(
            BrokerRequest::Event {
                state,
                event: DesktopEvent::DesktopServiceRequest {
                    request,
                    confined_network: Some(Box::new(network)),
                    principal: None,
                    authenticated_relay: true,
                    authenticated_image: None,
                    source: DesktopServiceRequestSource::Application,
                    application_id: "seedterm".to_owned(),
                    application_instance: instance,
                    origin,
                    body: link("https://example.com/?secret=1"),
                    descriptor: false,
                },
            },
            &DesktopPolicy::default(),
        ) else {
            panic!("the desktop answers")
        };
        (state, action)
    }

    fn notices(state: &DesktopState) -> Vec<(String, String)> {
        generation_state(state)
            .notifications
            .items
            .iter()
            .map(|record| {
                (
                    record.notification.summary.clone(),
                    record.notification.body.clone(),
                )
            })
            .collect()
    }

    fn exited(state: DesktopState, instance: DesktopApplicationInstance) -> DesktopState {
        let DesktopResponse::Updated { state, .. } = handle_request(
            BrokerRequest::Event {
                state,
                event: DesktopEvent::ApplicationExited {
                    application_id: "seedterm".to_owned(),
                    application_instance: instance,
                    launch_context: 0,
                    outcome: seeddesk_core::application_crash::ApplicationExitOutcome::Success {},
                    process_role: seeddesk_core::application_crash::ApplicationProcessRole::Window,
                    build_id: None,
                    incident_id: None,
                    occurred_unix_ms: 0,
                    lifetime_millis: 0,
                },
            },
            &DesktopPolicy::default(),
        ) else {
            panic!("the desktop answers")
        };
        state
    }

    #[test]
    fn the_person_is_told_once_per_launch_and_program_and_never_the_address() {
        seeddesk_test_seal::seal_test!();
        let terminal = DesktopApplicationInstance::Launch { serial: 501 };
        let state = super::super::portal_test_support::active_desk_state();
        let (state, action) = ask(
            state,
            1,
            terminal,
            NetworkCapability::None,
            Some("org.example.Ledger"),
        );
        let reply = match desktop_actions([action]) {
            DesktopAction::AnswerDesktopServiceRequest { request: 1, body } => Some(body),
            DesktopAction::Batch { actions } => {
                actions.into_iter().find_map(|action| match action {
                    DesktopAction::AnswerDesktopServiceRequest { request: 1, body } => Some(body),
                    _ => None,
                })
            }
            _ => None,
        };
        assert_eq!(
            serde_json::from_slice::<wire::PortalReply>(&reply.expect("answered")).unwrap(),
            wire::PortalReply::Unavailable {
                reason: OFFLINE_REASON.to_owned()
            }
        );
        assert_eq!(
            notices(&state),
            [(
                "org.example.Ledger cannot open this".to_owned(),
                "org.example.Ledger was approved without internet access, so SeedDesk did not let it open a link or hand something to another program.".to_owned()
            )]
        );
        let (state, _) = ask(
            state,
            2,
            terminal,
            NetworkCapability::None,
            Some("org.example.Ledger"),
        );
        assert_eq!(notices(&state).len(), 1);
        // A second Flatpak the same terminal started is its own program.
        let (state, _) = ask(
            state,
            3,
            terminal,
            NetworkCapability::Domains {
                domains: vec!["api.example.com".to_owned()],
            },
            Some("org.example.Mail"),
        );
        let shown = notices(&state);
        assert_eq!(shown.len(), 2);
        assert!(shown.iter().any(|(_, body)| body
            == "org.example.Mail may reach only the websites it declared, so SeedDesk did not let it open anything else or hand something to another program."));
        assert!(shown
            .iter()
            .all(|(summary, body)| !summary.contains("example.com/") && !body.contains("secret")));
        // Once the launch has ended, a new one is told again.
        let state = exited(state, terminal);
        let (state, _) = ask(
            state,
            4,
            terminal,
            NetworkCapability::None,
            Some("org.example.Ledger"),
        );
        assert_eq!(notices(&state).len(), 3);
    }

    #[test]
    fn a_caller_that_could_not_be_read_is_named_as_such() {
        seeddesk_test_seal::seal_test!();
        let state = super::super::portal_test_support::active_desk_state();
        let (state, _) = ask(
            state,
            1,
            DesktopApplicationInstance::Launch { serial: 9 },
            NetworkCapability::None,
            None,
        );
        assert_eq!(
            notices(&state),
            [(
                "SeedDesk opened nothing".to_owned(),
                "SeedDesk could not check the program that asked to open something, because it had already ended, so it opened nothing.".to_owned()
            )]
        );
    }

    #[test]
    fn a_refusal_answers_in_its_service_s_own_shape() {
        seeddesk_test_seal::seal_test!();
        let DesktopAction::AnswerDesktopServiceRequest { request, body } =
            refusal(5, Some(&NetworkCapability::None), OPEN)
        else {
            panic!("a resource request is answered");
        };
        assert_eq!(request, 5);
        assert_eq!(
            serde_json::from_slice::<wire::PortalReply>(&body).unwrap(),
            wire::PortalReply::Unavailable {
                reason: OFFLINE_REASON.to_owned()
            }
        );
        let DesktopAction::AnswerDesktopServiceRequest { body, .. } =
            refusal(6, Some(&NetworkCapability::None), None)
        else {
            panic!("a portal call is answered");
        };
        assert!(matches!(
            crate::portal::decode_policy_reply(&body).unwrap(),
            crate::portal::PolicyReply::Refused {
                reason: crate::portal::Refusal::Unsupported
            }
        ));
    }
}
