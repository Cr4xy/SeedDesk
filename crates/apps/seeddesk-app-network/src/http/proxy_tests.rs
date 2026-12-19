use std::sync::{Arc, Mutex};
use std::time::Duration;

use ureq::config::Config;
use ureq::http::Uri;
use ureq::unversioned::resolver::{ResolvedSocketAddrs, Resolver};
use ureq::unversioned::transport::NextTimeout;

use super::loopback::{Reply, Server};
use super::{Builder, Client, Failure};
use crate::proxy::{Endpoint, Preference, ProxyError, Store};
use crate::test_support::Directory;

fn builder() -> Builder {
    Client::builder("SeedDesk-Proxy-Test/1").patience(Duration::from_secs(600))
}
fn endpoint(server: &Server) -> Endpoint {
    Endpoint::parse(server.url("").as_str()).unwrap()
}
fn manual(http: Option<Endpoint>, https: Option<Endpoint>, bypass: &str) -> Preference {
    Preference::Manual {
        http,
        https,
        bypass: crate::proxy::parse_bypass(bypass).unwrap(),
    }
}

/// Every lookup is deterministic and loopback-only. A direct fallback cannot
/// escape to the network even in a broken implementation, and is observable.
#[derive(Debug, Default)]
struct LoopbackDns(Mutex<Vec<String>>);
impl Resolver for LoopbackDns {
    fn resolve(
        &self,
        uri: &Uri,
        _: &Config,
        _: NextTimeout,
    ) -> Result<ResolvedSocketAddrs, ureq::Error> {
        self.0.lock().unwrap().push(uri.host().unwrap().to_owned());
        let mut result = self.empty();
        result.push(([127, 0, 0, 1], uri.port_u16().unwrap_or(80)).into());
        Ok(result)
    }
}
fn routed(preference: Preference, dns: Arc<LoopbackDns>) -> Client {
    Client {
        agent: super::proxy_transport::agent_with_resolver(&builder(), preference, dns),
        patience: Duration::from_secs(600),
        limit: super::LIMIT,
        proxy_error: None,
    }
}

#[test]
fn manual_http_uses_a_connect_tunnel_without_resolving_the_destination() {
    let proxy = Server::start(vec![
        Reply::new(200, "").kept_open(),
        Reply::new(200, "proxied"),
    ]);
    let dns = Arc::new(LoopbackDns::default());
    let client = routed(manual(Some(endpoint(&proxy)), None, ""), dns.clone());
    assert_eq!(
        client.get("http://service.invalid/document").text(),
        Ok("proxied".into())
    );
    let asked = proxy.asked();
    assert_eq!(asked[0].method, "CONNECT");
    assert_eq!(asked[0].path, "service.invalid:80");
    assert_eq!(asked[1].method, "GET");
    assert_eq!(asked[1].path, "/document");
    assert_eq!(asked[0].header("proxy-authorization"), None);
    assert_eq!(dns.0.lock().unwrap().as_slice(), ["127.0.0.1"]);
}

#[test]
fn separate_http_and_https_destinations_select_their_own_connect_proxy() {
    let http = Server::start(vec![Reply::new(502, "refused")]);
    let https = Server::start(vec![Reply::new(502, "refused")]);
    let client = routed(
        manual(Some(endpoint(&http)), Some(endpoint(&https)), ""),
        Arc::default(),
    );
    for url in ["http://service.invalid/a", "https://service.invalid/b"] {
        assert!(matches!(
            client.get(url).text(),
            Err(Failure::Unreachable(_))
        ));
    }
    assert_eq!(http.asked()[0].path, "service.invalid:80");
    assert_eq!(https.asked()[0].path, "service.invalid:443");
    assert_eq!(http.asked().len(), 1);
    assert_eq!(https.asked().len(), 1);
}

#[test]
fn bypass_redirects_reselect_routes_and_strip_authorization_without_pool_confusion() {
    let direct = Server::start(vec![Reply::redirect(302, "http://service.invalid/final")]);
    let proxy = Server::start(vec![
        Reply::new(200, "").kept_open(),
        Reply::redirect(302, &direct.url("/local")).kept_open(),
        Reply::new(200, "final"),
    ]);
    let dns = Arc::new(LoopbackDns::default());
    let client = routed(manual(Some(endpoint(&proxy)), None, ""), dns.clone());
    assert_eq!(
        client
            .get("http://service.invalid/first")
            .header("authorization", "Bearer test-fixture")
            .text(),
        Ok("final".into())
    );
    let direct_asked = direct.asked();
    assert_eq!(direct_asked.len(), 1);
    assert_eq!(direct_asked[0].path, "/local");
    assert_eq!(direct_asked[0].header("authorization"), None);
    let proxy_asked = proxy.asked();
    let gets: Vec<_> = proxy_asked.iter().filter(|r| r.method == "GET").collect();
    assert_eq!(gets.len(), 2);
    assert_eq!(gets[0].path, "/first");
    assert_eq!(gets[0].header("authorization"), Some("Bearer test-fixture"));
    assert_eq!(gets[1].path, "/final");
    assert_eq!(gets[1].header("authorization"), None);
    assert_eq!(
        gets[0].connection, gets[1].connection,
        "the redirect back reused the same tunnel"
    );
    assert_eq!(
        proxy_asked.iter().filter(|r| r.method == "CONNECT").count(),
        1
    );

    assert!(!dns.0.lock().unwrap().iter().any(|h| h == "service.invalid"));
}

#[test]
fn additional_bypass_and_an_unconfigured_scheme_use_direct_without_the_proxy() {
    let direct = Server::start(vec![Reply::new(200, "direct")]);
    let proxy = Server::start(vec![Reply::new(502, "must not be contacted")]);
    let port = direct.url("").parse::<Uri>().unwrap().port_u16().unwrap();
    let dns = Arc::new(LoopbackDns::default());
    let client = routed(
        manual(Some(endpoint(&proxy)), None, ".fixture.test"),
        dns.clone(),
    );
    assert_eq!(
        client
            .get(&format!("http://api.fixture.test:{port}/bypass"))
            .text(),
        Ok("direct".into())
    );
    assert!(proxy.asked().is_empty());
    assert_eq!(dns.0.lock().unwrap().as_slice(), ["api.fixture.test"]);
    // Missing HTTP endpoint means direct even with a proxy for HTTPS targets set.
    let client = routed(manual(None, Some(endpoint(&proxy)), ""), Arc::default());
    assert_eq!(
        client.get(&direct.url("/no-http-proxy")).text(),
        Ok("direct".into())
    );
    assert!(proxy.asked().is_empty());
}

#[test]
fn a_proxy_refusal_never_looks_up_or_connects_directly_to_the_destination() {
    let origin = Server::start(vec![Reply::new(200, "must not be reached")]);
    let proxy = Server::start(vec![Reply::new(502, "failed")]);
    let port = origin.url("").parse::<Uri>().unwrap().port_u16().unwrap();
    let dns = Arc::new(LoopbackDns::default());
    let client = routed(manual(Some(endpoint(&proxy)), None, ""), dns.clone());
    assert!(matches!(
        client.get(&format!("http://origin.test:{port}/")).text(),
        Err(Failure::Unreachable(_))
    ));
    assert!(origin.asked().is_empty());
    assert_eq!(proxy.asked().len(), 1);
    assert_eq!(dns.0.lock().unwrap().as_slice(), ["127.0.0.1"]);
}

#[test]
fn missing_preferences_retain_environment_proxy_and_saved_direct_overrides_it() {
    let dir = Directory::new("http-proxy-source");
    let store = Store::at(dir.join("proxy.json"));
    let missing = store.load().unwrap();
    let proxy = Server::start(vec![Reply::new(502, "environment proxy")]);
    let environment = ureq::Proxy::new(endpoint(&proxy).as_str()).unwrap();
    let client = builder().build_with_proxy(Ok(missing.preference()), Some(environment.clone()));
    assert_eq!(client.agent.config().proxy(), Some(&environment));
    assert!(matches!(
        client.get("http://service.invalid/").text(),
        Err(Failure::Unreachable(_))
    ));
    assert_eq!(proxy.asked().len(), 1);
    store.save(&missing, Preference::Direct).unwrap();
    let direct = Server::start(vec![Reply::new(200, "explicit direct")]);
    let client =
        builder().build_with_proxy(Ok(store.load().unwrap().preference()), Some(environment));
    assert!(client.agent.config().proxy().is_none());
    assert_eq!(
        client.get(&direct.url("/")).text(),
        Ok("explicit direct".into())
    );
    assert_eq!(proxy.asked().len(), 1);
}

#[test]
fn unreadable_preferences_fail_before_any_network_operation() {
    let server = Server::start(vec![Reply::new(200, "must not be asked")]);
    let client = builder().build_with_proxy(Err(ProxyError::Unreadable), None);
    assert!(matches!(
        client.get(&server.url("/")).text(),
        Err(Failure::Unreachable(_))
    ));
    assert!(server.asked().is_empty());
}

#[test]
fn a_saved_change_applies_to_new_clients_and_existing_clients_keep_their_snapshot() {
    let dir = Directory::new("http-proxy-activation");
    let store = Store::at(dir.join("proxy.json"));
    let proxy = Server::start(vec![Reply::new(502, "environment proxy")]);
    let environment = ureq::Proxy::new(endpoint(&proxy).as_str()).unwrap();
    let snapshot = store.load().unwrap();
    let old = builder().build_with_proxy(Ok(snapshot.preference()), Some(environment.clone()));
    store.save(&snapshot, Preference::Direct).unwrap();
    let new = builder().build_with_proxy(Ok(store.load().unwrap().preference()), Some(environment));
    assert!(old.agent.config().proxy().is_some());
    assert!(new.agent.config().proxy().is_none());
}

#[test]
fn validated_endpoint_syntax_is_accepted_by_pinned_ureq() {
    for url in ["http://proxy.example:8080", "http://[2001:db8::1]:8080"] {
        let e = Endpoint::parse(url).unwrap();
        assert!(ureq::Proxy::new(e.as_str()).is_ok());
    }
}

#[cfg(feature = "test-support")]
#[test]
fn protocol_fixture_requires_literal_loopback_and_normal_clients_keep_certificate_validation() {
    for endpoint in ["http://proxy.example:8080", "http://192.0.2.1:8080"] {
        assert!(matches!(
            builder().proxy_protocol_fixture(Endpoint::parse(endpoint).unwrap()),
            Err(ProxyError::Endpoint)
        ));
    }
    let normal = builder().build_with_proxy(Ok(Preference::Direct), None);
    assert!(!normal.agent.config().tls_config().disable_verification());
    for endpoint in ["http://127.0.0.1:8080", "http://[::1]:8080"] {
        let fixture = builder()
            .proxy_protocol_fixture(Endpoint::parse(endpoint).unwrap())
            .unwrap();
        assert!(fixture.agent.config().tls_config().disable_verification());
    }
}
