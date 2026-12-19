//! Pool keys + immutable preference isolate direct vs proxied connections; DNS stays at proxy with
//! no error-to-direct fallback.

use std::sync::Arc;

use ureq::config::Config;
use ureq::http::Uri;
use ureq::unversioned::resolver::{DefaultResolver, ResolvedSocketAddrs, Resolver};
use ureq::unversioned::transport::{ConnectionDetails, Connector, NextTimeout, Transport};
use ureq::{Agent, Error, Proxy};

use super::{deadline, Builder};
use crate::proxy::{Preference, Selection};

#[derive(Debug)]
struct Routes {
    preference: Preference,
    resolver: Arc<dyn Resolver>,
    direct: Config,
    http: Option<Config>,
    https: Option<Config>,
}
impl Routes {
    fn config(&self, uri: &Uri) -> &Config {
        match self.preference.select(
            uri.scheme_str().unwrap_or_default(),
            uri.host().unwrap_or_default(),
        ) {
            Selection::Proxy(_) if uri.scheme_str() == Some("https") => {
                self.https.as_ref().unwrap()
            }
            Selection::Proxy(_) => self.http.as_ref().unwrap(),
            _ => &self.direct,
        }
    }
}

pub(super) fn agent(builder: &Builder, preference: Preference) -> Agent {
    agent_with_resolver(builder, preference, Arc::new(DefaultResolver::default()))
}

pub(super) fn agent_with_resolver(
    builder: &Builder,
    preference: Preference,
    resolver: Arc<dyn Resolver>,
) -> Agent {
    let Preference::Manual { http, https, .. } = &preference else {
        unreachable!()
    };
    let proxy_config = |endpoint: &Option<crate::proxy::Endpoint>| {
        endpoint.as_ref().map(|e| {
            // Endpoint's parser accepts a strict subset of ureq's http Uri syntax.
            builder.config(Some(
                Proxy::new(e.as_str()).expect("validated proxy endpoint"),
            ))
        })
    };
    let routes = Arc::new(Routes {
        direct: builder.config(None),
        http: proxy_config(http),
        https: proxy_config(https),
        preference,
        resolver,
    });
    Agent::with_parts(
        routes.direct.clone(),
        RoutedConnector(routes.clone()),
        RoutedResolver(routes),
    )
}

#[derive(Debug)]
struct RoutedResolver(Arc<Routes>);
impl Resolver for RoutedResolver {
    fn resolve(
        &self,
        uri: &Uri,
        config: &Config,
        timeout: NextTimeout,
    ) -> Result<ResolvedSocketAddrs, Error> {
        if self.0.config(uri).proxy().is_some() {
            // Same empty-address representation ureq uses for proxy-side DNS.
            Ok(self.empty())
        } else {
            self.0.resolver.resolve(uri, config, timeout)
        }
    }
}

#[derive(Debug)]
struct RoutedConnector(Arc<Routes>);
impl Connector for RoutedConnector {
    type Out = Box<dyn Transport>;
    fn connect(
        &self,
        details: &ConnectionDetails,
        chained: Option<()>,
    ) -> Result<Option<Self::Out>, Error> {
        let config = self.0.config(details.uri);
        let mut addrs = self.0.resolver.empty();
        for address in &details.addrs {
            addrs.push(*address);
        }
        // CONNECT recursively opens the proxy endpoint using the ordinary
        // deadline chain, without selecting a proxy for the proxy itself.
        let routed = ConnectionDetails {
            uri: details.uri,
            addrs,
            config,
            request_level: details.request_level,
            resolver: self.0.resolver.as_ref(),
            now: details.now,
            timeout: details.timeout,
            current_time: details.current_time.clone(),
            run_connector: Arc::new(|proxy_details| {
                deadline::connector()
                    .connect(proxy_details, None)?
                    .map(Transport::boxed)
                    .ok_or(Error::ConnectionFailed)
            }),
            register_shutdown: details.register_shutdown.clone(),
        };
        deadline::connector()
            .connect(&routed, chained)
            .map(|transport| transport.map(Transport::boxed))
    }
}
