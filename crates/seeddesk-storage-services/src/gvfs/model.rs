//! Fold only evidence belonging to the current service and logical mount.
use super::*;
impl Service {
    pub fn event(&mut self, event: Event) -> Vec<Effect> {
        let mut effects = Vec::new();
        match event {
            Event::Starting { phase } => {
                self.native_receipt.phase = phase;
            }
            Event::Ready { owner } => {
                if let Some(bridge) = &mut self.bridge {
                    self.native_receipt.phase = lifecycle::Phase::Serving;
                    self.native_receipt.ever_ready = true;
                    bridge.owner = Some(owner);
                    self.readiness = Readiness::Ready;
                }
            }
            Event::Failed(failure) => {
                self.native_failed(failure, None);
            }
            Event::ChildFailed { failure, component } => {
                self.native_failed(failure, Some(component));
            }
            Event::Devices {
                devices,
                completeness,
            } => {
                let complete = matches!(completeness, Completeness::Complete);
                if complete {
                    let removed = self
                        .devices
                        .iter()
                        .filter(|(key, _)| !devices.iter().any(|d| &d.key == *key))
                        .map(|(_, d)| d.view.handle.clone())
                        .collect::<Vec<_>>();
                    self.devices
                        .retain(|key, _| devices.iter().any(|d| &d.key == key));
                    let gone = self
                        .mounts
                        .iter()
                        .filter(|(_, m)| {
                            m.view.device.as_ref().is_some_and(|d| removed.contains(d))
                        })
                        .map(|(h, _)| h.clone())
                        .collect::<Vec<_>>();
                    for h in gone {
                        self.gone(&h);
                    }
                }
                for facts in devices.into_iter().take(MAX_DEVICES) {
                    if !self.devices.contains_key(&facts.key) && self.devices.len() < MAX_DEVICES {
                        let handle = self.identity();
                        self.devices.insert(
                            facts.key.clone(),
                            DeviceRecord {
                                view: Device {
                                    handle,
                                    title: facts.title.clone(),
                                    transport: facts.transport,
                                    can_mount: facts.can_mount,
                                    usb: facts.usb.clone(),
                                    capabilities: facts.capabilities.clone(),
                                    failure: None,
                                },
                                facts,
                            },
                        );
                    } else if let Some(d) = self.devices.get_mut(&facts.key) {
                        d.view.can_mount = facts.can_mount;
                        d.facts = facts;
                    }
                }
                self.discovery = completeness;
            }
            Event::Mounted {
                handle,
                advertised_root,
                capabilities,
            } => {
                let revoked = self.mounts.get(&handle).is_some_and(|m| m.revoked);
                if self.mounts.contains_key(&handle) {
                    let m = self.mounts.get_mut(&handle).unwrap();
                    m.native_exported = true;
                    m.view.challenge = None;
                    m.view.capabilities = capabilities;
                    if revoked {
                        m.view.actual_root = None;
                    } else if !m.view.capabilities.read_only_projection {
                        m.view.actual_root = None;
                        m.view.readiness = Readiness::Ready;
                    } else if let Some(bridge) = self.bridge.clone() {
                        effects.push(Effect::Confirm {
                            handle: handle.clone(),
                            advertised: advertised_root,
                            bridge,
                        });
                    } else {
                        m.view.actual_root = None;
                        m.view.readiness = Readiness::Failed { failure: stale() };
                    }
                }
                if revoked {
                    self.cleanup_revoked(&handle);
                }
            }
            Event::MountFailed {
                handle,
                retained,
                failure,
            } => {
                let revoked = self.mounts.get(&handle).is_some_and(|m| m.revoked);
                if let Some(m) = self.mounts.get_mut(&handle) {
                    m.native_exported |= retained;
                    m.view.readiness = Readiness::Failed { failure };
                    m.view.actual_root = None;
                    m.view.challenge = None;
                }
                if revoked {
                    if self.mounts.get(&handle).is_some_and(|m| m.native_exported) {
                        self.cleanup_revoked(&handle);
                    } else {
                        self.gone(&handle);
                    }
                }
            }
            Event::Gone { handle } => self.gone(&handle),
            Event::Unmounted {
                ticket,
                handle,
                failure,
                ..
            } => {
                if !matches!(self.pending.get(&ticket), Some(Pending::Unmount { handle: expected, .. }) if expected == &handle)
                {
                    return effects;
                }
                if let Some(Pending::Unmount {
                    handle: expected,
                    reply,
                }) = self.pending.remove(&ticket)
                {
                    if expected == handle {
                        if failure.is_none() {
                            self.gone(&handle);
                        } else if let Some(m) = self.mounts.get_mut(&handle) {
                            m.unmounting = false;
                        }
                        if let Some(reply) = reply {
                            let _ = reply.send(failure);
                        }
                    } else {
                        if let Some(reply) = reply {
                            let _ = reply.send(Some(stale()));
                        }
                    }
                }
            }
            Event::EnumeratedPart { ticket, entries } => {
                self.listing_part(ticket, entries);
                // A listing is no part of the snapshot observers follow.
                return effects;
            }
            Event::Enumerated {
                ticket,
                mut enumeration,
            } => {
                if let Some(Pending::Enumeration {
                    object,
                    reply,
                    lease,
                    abandoned,
                    listing,
                }) = self.pending.remove(&ticket)
                {
                    self.lease_signal.notify();
                    if let Some(handle) = listing {
                        if let Some(listing) = self.listings.get_mut(&handle) {
                            listing.entries.append(&mut enumeration.entries);
                            listing.ended = Some(enumeration.completeness);
                            self.answer_waiting(&handle);
                        }
                        return effects;
                    }
                    if abandoned
                        || lease
                            .as_ref()
                            .is_some_and(|lease| runtime::lease_ended(lease))
                    {
                        return effects;
                    }
                    if object != enumeration.object || !self.mounts.contains_key(&object.mount) {
                        enumeration = Enumeration {
                            object,
                            entries: Vec::new(),
                            cursor: None,
                            completeness: Completeness::Failed { failure: stale() },
                        };
                    }
                    let enumeration = self.retain_leased_listing(enumeration, lease);
                    if let Err(failed) = reply.send(enumeration) {
                        if let Some(cursor) = failed.0.cursor {
                            self.listings.remove(&cursor.handle);
                            self.listing_leases.remove(&cursor.handle);
                            self.lease_signal.notify();
                        }
                    }
                }
            }
            Event::Changed { ticket, failure } => {
                if let Some((_, reply)) = self.changes.remove(&ticket) {
                    let _ = reply.send(failure);
                }
            }
            Event::Progress {
                handle,
                bytes,
                total,
            } => {
                if let Some(import) = self.imports.get_mut(&handle) {
                    if matches!(import.state, ImportState::Running | ImportState::Cancelling) {
                        import.bytes = bytes;
                        import.total = total;
                    }
                }
            }
            Event::Pulled {
                handle,
                bytes,
                total,
                failure,
            } => {
                if let Some(import) = self.imports.get_mut(&handle) {
                    if matches!(import.state, ImportState::Running | ImportState::Cancelling) {
                        import.bytes = bytes;
                        import.total = total;
                        let cancelled = matches!(import.state, ImportState::Cancelling)
                            || failure
                                .as_ref()
                                .is_some_and(|f| f.kind == FailureKind::Cancelled);
                        if cancelled {
                            import.state = ImportState::Cancelled;
                        } else if let Some(failure) = failure {
                            import.state = ImportState::Failed { failure };
                        } else if !self.mounts.contains_key(&import.source.mount) {
                            import.state = ImportState::Failed { failure: stale() };
                        } else if total.is_some_and(|n| n != bytes) {
                            import.state = ImportState::Failed { failure: Failure::new(FailureKind::Io, "The device did not deliver the complete file. The partial local file was kept.") };
                        } else if let Some(sink) = self.sinks.get(&handle) {
                            import.state = ImportState::Finishing;
                            effects.push(Effect::Finish {
                                handle,
                                import: import.clone(),
                                sink: Arc::clone(sink),
                            });
                        } else {
                            import.state = ImportState::Failed { failure: stale() };
                        }
                    }
                }
            }
            Event::RootConfirmed { handle, root } => {
                if let Some(m) = self.mounts.get_mut(&handle).filter(|m| !m.revoked) {
                    m.view.actual_root = Some(root);
                    m.view.readiness = Readiness::Ready;
                    if !self.metadata_fits(self.preparing.len() * 76 * 1024) {
                        let m = self.mounts.get_mut(&handle).unwrap();
                        m.view.actual_root = None;
                        m.view.readiness = Readiness::Failed {
                            failure: Failure::new(
                                FailureKind::Limit,
                                "The connection folder metadata reached its size limit.",
                            ),
                        };
                    }
                }
            }
            Event::ImportFinished {
                handle,
                published,
                failure,
            } => {
                if let Some(import) = self.imports.get_mut(&handle) {
                    if matches!(import.state, ImportState::Finishing) {
                        import.published = published;
                        import.state = match failure {
                            Some(failure) => ImportState::Failed { failure },
                            None => ImportState::Complete,
                        };
                    }
                }
            }
            Event::Challenge { handle, challenge } => {
                if let Some(m) = self.mounts.get_mut(&handle) {
                    if !m.revoked && matches!(m.view.readiness, Readiness::Starting) {
                        m.view.challenge = Some(challenge);
                    }
                }
            }
        }
        self.changed();
        effects
    }
    pub fn cleanup_revoked(&mut self, handle: &Handle) {
        if self.mounts.get(handle).is_none_or(|m| m.unmounting) {
            return;
        }
        let ticket = self.ticket();
        if self
            .host
            .send(Command::Unmount {
                ticket,
                handle: handle.clone(),
            })
            .is_ok()
        {
            self.mounts.get_mut(handle).unwrap().unmounting = true;
            self.pending.insert(
                ticket,
                Pending::Unmount {
                    handle: handle.clone(),
                    reply: None,
                },
            );
        }
    }
    fn gone(&mut self, handle: &Handle) {
        if self
            .mounts
            .remove(handle)
            .is_some_and(|m| matches!(m.view.readiness, Readiness::Starting))
        {
            let _ = self.host.send(Command::Cancel {
                handle: handle.clone(),
            });
        }
        self.listings
            .retain(|_, listing| &listing.object.mount != handle);
        self.listing_leases
            .retain(|cursor, _| self.listings.contains_key(cursor));
        for pending in self.pending.values_mut() {
            if let Pending::Enumeration {
                object,
                lease,
                abandoned,
                ..
            } = pending
            {
                if &object.mount == handle {
                    *abandoned = true;
                    lease.take();
                }
            }
        }
        self.retire_mount_attempts(handle);
        self.lease_signal.notify();
        for import in self
            .imports
            .values_mut()
            .filter(|i| &i.source.mount == handle)
        {
            if matches!(import.state, ImportState::Running | ImportState::Cancelling) {
                let _ = self.host.send(Command::Cancel {
                    handle: import.handle.clone(),
                });
                // Keep the import owned until native completion, even on unplug.
                import.state = ImportState::Cancelling;
            }
        }
    }
    pub fn lost(&mut self, failure: Failure) {
        self.readiness = Readiness::Failed {
            failure: failure.clone(),
        };
        self.bridge = None;
        self.devices.clear();
        self.mounts.clear();
        self.reserved_attempts.clear();
        self.listings.clear();
        self.listing_leases.clear();
        self.lease_signal.notify();
        self.discovery = Completeness::Failed {
            failure: failure.clone(),
        };
        for import in self.imports.values_mut() {
            if matches!(import.state, ImportState::Running | ImportState::Cancelling) {
                import.state = ImportState::Failed {
                    failure: failure.clone(),
                };
            }
        }
        for (_, (_, reply)) in std::mem::take(&mut self.changes) {
            let _ = reply.send(Some(failure.clone()));
        }
        for (_, p) in std::mem::take(&mut self.pending) {
            match p {
                Pending::Unmount { reply, .. } => {
                    if let Some(reply) = reply {
                        let _ = reply.send(Some(failure.clone()));
                    }
                }
                // Its caller has pages already and hears of the loss with the
                // next one it asks for.
                Pending::Enumeration {
                    listing: Some(_), ..
                } => {}
                Pending::Enumeration { object, reply, .. } => {
                    let _ = reply.send(Enumeration {
                        object,
                        entries: Vec::new(),
                        cursor: None,
                        completeness: Completeness::Failed {
                            failure: failure.clone(),
                        },
                    });
                }
            }
        }
    }
}
