//! Compose native and media adapters without adding routing or feature policy.
//! Controller leases own disjoint internal service interests; setup work runs
//! on the host's shared pool and failures remain attached to their controller.

use std::{
    any::Any,
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use anyhow::{bail, ensure, Context, Result};
use seeddesk_core::application_cooperation::CooperationRegistry;

use crate::{
    application_cooperation::{
        discovery::PeerIdentity,
        native::{NativeDomain, NativeSetupResult},
        registry::{Domain, LeaseId, Registry, SourceEvent, Transport},
    },
    application_cooperation_host::HostDomains,
    application_cooperation_startup as startup,
    media_relay_runtime::{MediaDomain, TargetSetupResult},
};

#[cfg(test)]
#[path = "application_cooperation_domains_tests.rs"]
mod tests;

struct Controller {
    bus: PeerIdentity,
    declaration: CooperationRegistry,
    application: String,
    native: LeaseId,
    media: LeaseId,
    installed: bool,
    failure: Option<String>,
}

enum SetupResult {
    Native(NativeSetupResult),
    Media(TargetSetupResult),
}

#[derive(Default)]
pub struct Domains {
    native: NativeDomain,
    media: MediaDomain,
    controllers: BTreeMap<LeaseId, Controller>,
    media_next: bool,
}

impl Domains {
    fn ids(base: LeaseId) -> Result<(LeaseId, LeaseId)> {
        let native = base
            .0
            .checked_mul(2)
            .context("cooperation lease identity exhausted")?;
        let media = native
            .checked_add(1)
            .context("cooperation lease identity exhausted")?;
        Ok((LeaseId(native), LeaseId(media)))
    }

    /// Registration has no transport argument. Reserve registry interests
    /// transactionally, then install adapters before the next turn/event.
    /// That phase has the real transport available for independent rollback.
    fn install_pending(&mut self, registry: &mut Registry, transport: &mut Transport) {
        let pending = self
            .controllers
            .iter()
            .filter(|(_, controller)| !controller.installed && controller.failure.is_none())
            .map(|(lease, _)| *lease)
            .collect::<Vec<_>>();
        for lease in pending {
            let controller = &self.controllers[&lease];
            let (native, media) = (controller.native, controller.media);
            let result = self
                .native
                .register(
                    native,
                    controller.bus.clone(),
                    controller.declaration.clone(),
                    controller.application.clone(),
                )
                .and_then(|()| self.media.register(media, controller.bus.clone()));
            if let Err(error) = result {
                let _ = self.native.deregister(native, transport);
                let _ = self.media.deregister(media, registry, transport);
                registry.release(native);
                registry.release(media);
                self.controllers
                    .get_mut(&lease)
                    .expect("the pending controller exists")
                    .failure = Some(format!("{error:#}"));
            } else {
                self.controllers
                    .get_mut(&lease)
                    .expect("the pending controller exists")
                    .installed = true;
            }
        }
    }

    fn fail_bus(&mut self, bus: &PeerIdentity, error: &str) -> Vec<LeaseId> {
        self.controllers
            .iter_mut()
            .filter_map(|(lease, controller)| {
                if &controller.bus != bus {
                    return None;
                }
                if controller.failure.is_none() {
                    controller.failure = Some(error.to_owned());
                }
                Some(*lease)
            })
            .collect()
    }

    fn media_failures(&mut self, transport: &Transport) -> Vec<LeaseId> {
        let failures = self
            .controllers
            .iter()
            .filter(|(_, controller)| controller.installed && controller.failure.is_none())
            .filter_map(|(lease, controller)| {
                self.media
                    .ready(controller.media, transport)
                    .err()
                    .map(|error| (*lease, format!("{error:#}")))
            })
            .collect::<Vec<_>>();
        for (lease, error) in &failures {
            self.controllers
                .get_mut(lease)
                .expect("the failed controller exists")
                .failure = Some(error.clone());
        }
        failures.into_iter().map(|(lease, _)| lease).collect()
    }

    fn event_bus(event: &SourceEvent) -> &PeerIdentity {
        match event {
            SourceEvent::Added { bus, .. }
            | SourceEvent::Batch { bus, .. }
            | SourceEvent::Removed { bus } => bus,
        }
    }
}

impl HostDomains for Domains {
    fn register(
        &mut self,
        lease: LeaseId,
        bus: PeerIdentity,
        declaration: CooperationRegistry,
        application: String,
        registry: &mut Registry,
    ) -> Result<()> {
        declaration.validate()?;
        let (native, media) = Self::ids(lease)?;
        if let Some(current) = self.controllers.get(&lease) {
            ensure!(
                current.bus == bus
                    && current.declaration == declaration
                    && current.application == application,
                "a cooperation controller cannot change its bus, declaration or application"
            );
            if let Some(error) = &current.failure {
                bail!("prepare application cooperation: {error}");
            }
            return Ok(());
        }
        ensure!(
            self.controllers
                .values()
                .all(|current| current.bus != bus || current.declaration == declaration),
            "a live cooperation bus cannot change its declaration"
        );
        let services = declaration
            .native_routes
            .iter()
            .map(|route| route.service.clone())
            .collect();
        registry.register(native, bus.clone(), services)?;
        if let Err(error) = registry.register(media, bus.clone(), BTreeSet::new()) {
            registry.release(native);
            return Err(error);
        }
        self.controllers.insert(
            lease,
            Controller {
                bus,
                declaration,
                application,
                native,
                media,
                installed: false,
                failure: None,
            },
        );
        Ok(())
    }

    fn ready(&self, lease: LeaseId, transport: &Transport) -> Result<bool> {
        let controller = self
            .controllers
            .get(&lease)
            .context("the cooperation controller ended")?;
        if let Some(error) = &controller.failure {
            bail!("prepare application cooperation: {error}");
        }
        if !controller.installed {
            return Ok(false);
        }
        // Inspect media errors even while native is still awaiting an ACK.
        let media = self.media.ready(controller.media, transport)?;
        Ok(self.native.ready(controller.native) && media)
    }

    fn deregister(
        &mut self,
        lease: LeaseId,
        registry: &mut Registry,
        transport: &mut Transport,
    ) -> Result<()> {
        let Some(controller) = self.controllers.remove(&lease) else {
            return Ok(());
        };
        let native = if controller.installed {
            self.native.deregister(controller.native, transport)
        } else {
            Ok(())
        };
        let media = if controller.installed {
            self.media.deregister(controller.media, registry, transport)
        } else {
            Ok(())
        };
        registry.release(controller.native);
        registry.release(controller.media);
        if let Err(error) = native {
            eprintln!("native_domain_cleanup_failed: {error:#}");
        }
        if let Err(error) = media {
            eprintln!("media_domain_cleanup_failed: {error:#}");
        }
        Ok(())
    }

    fn turn(&mut self, registry: &mut Registry, transport: &mut Transport) -> Result<()> {
        self.install_pending(registry, transport);
        if let Err(error) = self.native.reconcile(registry, transport) {
            eprintln!("native_domain_reconcile_failed: {error:#}");
        }
        if let Err(error) = self.native.turn_remote(transport) {
            eprintln!("native_domain_conversation_failed: {error:#}");
        }
        if let Err(error) = self.media.turn_targets(registry, transport) {
            eprintln!("media_domain_turn_failed: {error:#}");
        }
        self.media_failures(transport);
        Ok(())
    }

    fn poll_entries(&self) -> Vec<libc::pollfd> {
        let mut entries = self.native.poll_entries();
        entries.extend(self.media.poll_entries());
        entries
    }

    fn has_buffered_messages(&self) -> bool {
        self.native.has_buffered_messages() || self.media.has_buffered_messages()
    }

    fn take_setup(&mut self, token: u64, transport: &Transport) -> Result<Option<startup::Job>> {
        for media in [self.media_next, !self.media_next] {
            if media {
                if let Some(setup) = self.media.take_setups_up_to(1).pop() {
                    let cancel = setup.cancel_handle();
                    self.media_next = false;
                    return Ok(Some(startup::Job::new(
                        token,
                        move || SetupResult::Media(setup.open()),
                        Arc::new(move || cancel.cancel()),
                    )));
                }
            } else if let Some(setup) = self.native.take_setups_up_to(1).pop() {
                let cancel = setup.cancel_handle();
                self.media_next = true;
                return Ok(Some(startup::Job::new(
                    token,
                    move || SetupResult::Native(setup.open()),
                    Arc::new(move || cancel.cancel()),
                )));
            }
        }
        self.media_failures(transport);
        Ok(None)
    }

    fn complete_setup(
        &mut self,
        result: Box<dyn Any + Send>,
        registry: &mut Registry,
        transport: &mut Transport,
    ) -> Vec<LeaseId> {
        let Ok(result) = result.downcast::<SetupResult>() else {
            eprintln!("cooperation_domain_setup_result_unrecognized");
            return Vec::new();
        };
        match *result {
            SetupResult::Native(result) => {
                if let Err(error) = self.native.complete_setup(result, transport) {
                    eprintln!("native_domain_conversation_failed: {error:#}");
                }
                Vec::new()
            }
            SetupResult::Media(result) => {
                let bus = result.controller().clone();
                let mut failed = BTreeSet::new();
                if let Err(error) = self.media.complete_setup(result, registry, transport) {
                    failed.extend(self.fail_bus(&bus, &format!("{error:#}")));
                }
                failed.extend(self.media_failures(transport));
                failed.into_iter().collect()
            }
        }
    }
}

impl Domain for Domains {
    fn source_event(
        &mut self,
        event: &SourceEvent,
        registry: &mut Registry,
        transport: &mut Transport,
    ) -> Result<()> {
        self.install_pending(registry, transport);
        let native = self.native.source_event(event, registry, transport);
        let media = self.media.source_event(event, registry, transport);
        if let Err(error) = native {
            self.fail_bus(Self::event_bus(event), &format!("{error:#}"));
        }
        if let Err(error) = media {
            if self.media_failures(transport).is_empty() {
                self.fail_bus(Self::event_bus(event), &format!("{error:#}"));
            }
        }
        if let SourceEvent::Removed { bus } = event {
            self.fail_bus(bus, "The application cooperation bus ended.");
        }
        self.media_failures(transport);
        Ok(())
    }
}
