use super::{domain::*, *};

fn request(serial: u64) -> RequestId {
    RequestId { owner: 1, serial }
}
fn provider() -> ProviderId {
    ProviderId {
        bus_epoch: 1,
        unique_owner: ":1.42".into(),
    }
}
fn device() -> DeviceId {
    DeviceId {
        bluez: ProviderId {
            bus_epoch: 1,
            unique_owner: ":1.3".into(),
        },
        adapter_path: "/org/bluez/hci0".into(),
        device_path: "/org/bluez/hci0/dev_AA_BB_CC_DD_EE_FF".into(),
        address: "AA:BB:CC:DD:EE:FF".into(),
    }
}
fn identity(serial: u64) -> TransferId {
    TransferId {
        request: request(serial),
        provider: provider(),
        device: device(),
        session_path: "/org/bluez/obex/server/session0".into(),
        transfer_path: "/org/bluez/obex/server/session0/transfer0".into(),
        incarnation: serial,
    }
}
fn directory() -> DirectoryId {
    DirectoryId {
        lease: 9,
        device: 2,
        inode: 55,
    }
}
fn source() -> SourceId {
    SourceId {
        lease: 7,
        device: 2,
        inode: 44,
        display_name: "chosen.txt".into(),
        size: None,
    }
}
fn model() -> Model {
    let mut model = Model::for_transport(Support {
        send_unavailable: None,
        receive_unavailable: None,
    });
    model.provider_changed(Some(provider())).unwrap();
    model
}
fn send(model: &mut Model) -> TransferId {
    let effects = model
        .request(Request::Send {
            id: request(1),
            provider: provider(),
            device: device(),
            source: source(),
        })
        .unwrap();
    assert!(
        matches!(&effects[..], [Effect::StartSend { source: bound, .. }] if *bound == source())
    );
    let id = identity(1);
    assert!(model.bound(id.clone()).unwrap().is_empty());
    id
}
fn consent() -> ReceiveConsent {
    ReceiveConsent {
        id: request(1),
        provider: provider(),
        directory: directory(),
    }
}
fn receive(model: &mut Model) -> IncomingOffer {
    model.request(Request::EnableReceive(consent())).unwrap();
    model.agent_ready(&consent()).unwrap();
    let offer = offer(2);
    assert!(model.incoming(offer.clone()).unwrap().is_empty());
    offer
}
fn offer(serial: u64) -> IncomingOffer {
    IncomingOffer {
        transfer: identity(serial),
        authorization_serial: serial as u32,
        consent: request(1),
        remote_name: "gift.txt".into(),
        size: None,
    }
}
fn approve(model: &mut Model, offer: &IncomingOffer) -> Destination {
    let destination = Destination {
        directory: directory(),
        name: "approved.txt".into(),
    };
    let effects = model
        .request(Request::Approve {
            offer: offer.clone(),
            destination: destination.clone(),
        })
        .unwrap();
    assert_eq!(
        effects,
        vec![Effect::Authorize {
            offer: offer.clone(),
            destination: destination.clone()
        }]
    );
    destination
}
fn ticket(effects: &[Effect]) -> CleanupId {
    effects
        .iter()
        .find_map(|effect| match effect {
            Effect::Cleanup { ticket, .. }
            | Effect::RetainStage { ticket, .. }
            | Effect::KeepStage { ticket, .. } => Some(*ticket),
            _ => None,
        })
        .unwrap()
}

fn data() -> ReceivedData {
    ReceivedData {
        stage: StageId {
            lease: 11,
            device: 2,
            inode: 88,
            bytes: 5,
        },
        completeness: Completeness::Confirmed,
    }
}

#[test]
fn default_model_refuses_unproven_transport_capabilities() {
    let mut model = Model::default();
    model.provider_changed(Some(provider())).unwrap();
    assert!(matches!(
        model.request(Request::Send {
            id: request(1),
            provider: provider(),
            device: device(),
            source: source()
        }),
        Err(Refusal::Unavailable(_))
    ));
    assert!(matches!(
        model.request(Request::EnableReceive(consent())),
        Err(Refusal::Unavailable(_))
    ));
    assert!(!model.has_native_work());
}

#[test]
fn ordered_reservations_allow_later_native_readiness_before_earlier_send_or_receive() {
    for first_is_receive in [false, true] {
        let mut model = model();
        model.reserve_request(request(1)).unwrap();
        model.reserve_request(request(2)).unwrap();
        assert!(
            !model.has_native_work(),
            "identity reservation owns no native lease"
        );
        assert!(model.snapshot().transfers.is_empty());
        model
            .request(Request::Send {
                id: request(2),
                provider: provider(),
                device: device(),
                source: SourceId {
                    lease: 22,
                    ..source()
                },
            })
            .unwrap();
        let first = if first_is_receive {
            Request::EnableReceive(consent())
        } else {
            Request::Send {
                id: request(1),
                provider: provider(),
                device: device(),
                source: source(),
            }
        };
        assert!(model.request(first.clone()).is_ok());
        assert!(model.request(first).is_err());
        assert_eq!(
            model.reserve_request(request(1)),
            Err(Refusal::DuplicateRequest)
        );
        assert!(!model.retire_request_reservation(request(1)));
        assert!(!model.retire_request_reservation(request(2)));
    }
}

#[test]
fn abandoned_identity_cannot_return_as_late_native_admission_or_new_reservation() {
    let mut model = model();
    model.reserve_request(request(1)).unwrap();
    model.reserve_request(request(2)).unwrap();
    assert!(model.retire_request_reservation(request(1)));
    assert!(!model.retire_request_reservation(request(1)));
    assert_eq!(
        model.reserve_request(request(1)),
        Err(Refusal::DuplicateRequest)
    );
    assert_eq!(
        model.request(Request::Send {
            id: request(1),
            provider: provider(),
            device: device(),
            source: source(),
        }),
        Err(Refusal::DuplicateRequest)
    );
    assert!(model.snapshot().transfers.is_empty());
    model
        .request(Request::Send {
            id: request(2),
            provider: provider(),
            device: device(),
            source: source(),
        })
        .unwrap();
    assert_eq!(
        model.reserve_request(RequestId {
            owner: 0,
            serial: 3
        }),
        Err(Refusal::InvalidIdentity)
    );
}

#[test]
fn unknown_size_and_large_progress_never_become_zero_or_a_content_cap() {
    let mut model = model();
    let id = send(&mut model);
    let bytes = u64::from(u32::MAX) + 100;
    model
        .progress(
            &id,
            Progress {
                transferred: bytes,
                total: None,
            },
        )
        .unwrap();
    assert_eq!(
        model.snapshot().transfers[0].progress,
        Progress {
            transferred: bytes,
            total: None
        }
    );
    let effects = model
        .provider_result(&id, ProviderResult::Complete { bytes })
        .unwrap();
    assert!(
        matches!(model.snapshot().transfers[0].phase, Phase::Cleaning { outcome: Outcome::Sent { bytes: n }, .. } if n == bytes)
    );
    model.cleaned(ticket(&effects), Ok(())).unwrap();
    assert!(!model.has_native_work());
}

#[test]
fn exact_stop_does_not_finish_on_dispatch_or_cancel_ack() {
    let mut model = model();
    let id = send(&mut model);
    let mut stale = id.clone();
    stale.incarnation += 1;
    assert_eq!(
        model.request(Request::Stop { transfer: stale }),
        Err(Refusal::Stale)
    );
    assert_eq!(
        model
            .request(Request::Stop {
                transfer: id.clone()
            })
            .unwrap(),
        vec![Effect::Cancel(id.clone())]
    );
    assert_eq!(model.snapshot().transfers[0].phase, Phase::Stopping);
    assert!(model.has_native_work());
    let effects = model
        .provider_result(&id, ProviderResult::Cancelled)
        .unwrap();
    assert!(model
        .request(Request::Acknowledge {
            request: id.request
        })
        .is_err());
    model.cleaned(ticket(&effects), Ok(())).unwrap();
    assert!(matches!(
        model.snapshot().transfers[0].phase,
        Phase::Finished(Outcome::Cancelled { .. })
    ));
}

#[test]
fn cancelling_start_retains_source_until_exact_start_settles() {
    let mut model = model();
    model
        .request(Request::Send {
            id: request(1),
            provider: provider(),
            device: device(),
            source: source(),
        })
        .unwrap();
    assert!(model
        .request(Request::StopStarting {
            request: request(1)
        })
        .unwrap()
        .is_empty());
    let id = identity(1);
    assert_eq!(model.bound(id.clone()).unwrap(), vec![Effect::Cancel(id)]);
    assert!(model.has_native_work());
}

#[test]
fn provider_replacement_cannot_retarget_or_complete_old_work() {
    let mut model = model();
    let id = send(&mut model);
    let new_provider = ProviderId {
        bus_epoch: 2,
        unique_owner: provider().unique_owner,
    };
    let effects = model.provider_changed(Some(new_provider)).unwrap();
    assert!(model
        .provider_result(&id, ProviderResult::Complete { bytes: 7 })
        .is_err());
    model.cleaned(ticket(&effects), Ok(())).unwrap();
    assert!(matches!(
        model.snapshot().transfers[0].phase,
        Phase::Finished(Outcome::Failed {
            reason: Failure::ProviderLost,
            ..
        })
    ));
}

#[test]
fn receive_needs_ready_consent_and_exact_offer_destination_approval() {
    let mut model = model();
    assert_eq!(
        model.incoming(offer(2)).unwrap(),
        vec![Effect::Reject(offer(2))]
    );
    model.request(Request::EnableReceive(consent())).unwrap();
    assert_eq!(
        model.incoming(offer(2)).unwrap(),
        vec![Effect::Reject(offer(2))]
    );
    model.agent_ready(&consent()).unwrap();
    model.incoming(offer(2)).unwrap();
    let mut stale = offer(2);
    stale.remote_name = "different.txt".into();
    assert_eq!(
        model.request(Request::Approve {
            offer: stale,
            destination: Destination {
                directory: directory(),
                name: "approved.txt".into()
            }
        }),
        Err(Refusal::Stale)
    );
    let mut other_directory = directory();
    other_directory.lease += 1;
    assert_eq!(
        model.request(Request::Approve {
            offer: offer(2),
            destination: Destination {
                directory: other_directory,
                name: "approved.txt".into()
            }
        }),
        Err(Refusal::Stale)
    );
    approve(&mut model, &offer(2));
}

#[test]
fn malicious_names_are_explicitly_rejected_without_destination_effects() {
    let mut model = model();
    model.request(Request::EnableReceive(consent())).unwrap();
    model.agent_ready(&consent()).unwrap();
    for name in [
        "",
        ".",
        "..",
        "/outside",
        "../outside",
        "a/b",
        "a\\b",
        "nul\0.txt",
        "hide\u{202e}txt",
    ] {
        let mut incoming = offer(2);
        incoming.remote_name = name.into();
        assert_eq!(
            model.incoming(incoming.clone()).unwrap(),
            vec![Effect::Reject(incoming)]
        );
    }
    assert!(model.snapshot().transfers.is_empty());
    assert!(valid_file_name("photo 風景.jpg"));
}

#[test]
fn a_received_file_is_offered_under_any_name_but_never_gets_a_hidden_one() {
    for hidden in [".bash_login", "..x", "..."] {
        assert!(valid_file_name(hidden));
        assert!(!valid_received_name(hidden), "{hidden}");
    }
    for plain in ["bash_login", "photo 風景.jpg"] {
        assert!(valid_received_name(plain), "{plain}");
        assert_eq!(suggested_received_name(plain), plain);
    }
    assert_eq!(suggested_received_name(".bash_login"), "bash_login");
    assert_eq!(suggested_received_name("..."), "");

    let hidden = Destination {
        directory: directory(),
        name: ".bash_login".into(),
    };
    let mut model = model();
    model.request(Request::EnableReceive(consent())).unwrap();
    model.agent_ready(&consent()).unwrap();
    let mut incoming = offer(2);
    incoming.remote_name = ".bash_login".into();
    assert!(model.incoming(incoming.clone()).unwrap().is_empty());
    assert_eq!(
        model.request(Request::Approve {
            offer: incoming.clone(),
            destination: hidden.clone(),
        }),
        Err(Refusal::InvalidName)
    );
    approve(&mut model, &incoming);

    let mut model = self::model();
    let (incoming, received) = retained(&mut model);
    assert_eq!(
        model.request(Request::SaveReceivedData {
            transfer: incoming.transfer,
            stage: received.stage,
            destination: hidden,
        }),
        Err(Refusal::InvalidName)
    );
}

#[test]
fn receive_publication_committed_before_stop_keeps_exact_success() {
    let mut model = model();
    let incoming = receive(&mut model);
    let destination = approve(&mut model, &incoming);
    assert_eq!(
        model.receive_data(&incoming.transfer, data()).unwrap(),
        vec![Effect::Publish {
            transfer: incoming.transfer.clone(),
            destination: destination.clone(),
            data: data()
        }]
    );
    assert_eq!(
        model
            .request(Request::Stop {
                transfer: incoming.transfer.clone()
            })
            .unwrap(),
        vec![Effect::CancelPublication(incoming.transfer.clone())]
    );
    let effects = model
        .publication_result(
            &incoming.transfer,
            PublicationResult::Published { bytes: 5 },
        )
        .unwrap();
    model.cleaned(ticket(&effects), Ok(())).unwrap();
    assert!(
        matches!(&model.snapshot().transfers[0].phase, Phase::Finished(Outcome::Received { bytes: 5, destination: actual }) if *actual == destination)
    );
}

#[test]
fn stop_before_receive_completion_retains_stage_without_publication() {
    let mut model = model();
    let incoming = receive(&mut model);
    approve(&mut model, &incoming);
    model
        .request(Request::Stop {
            transfer: incoming.transfer.clone(),
        })
        .unwrap();
    let effects = model.receive_data(&incoming.transfer, data()).unwrap();
    assert!(!effects.iter().any(|e| matches!(e, Effect::Publish { .. })));
    assert!(matches!(
        model.snapshot().transfers[0].phase,
        Phase::Retaining {
            reason: RetainedReason::Stopped,
            error: None,
        }
    ));
    assert_eq!(model.snapshot().transfers[0].received, Some(data()));
    assert!(model.snapshot().transfers[0].stop_requested);
    assert!(!effects.iter().any(|e| matches!(e, Effect::Cleanup { .. })));
    model.cleaned(ticket(&effects), Ok(())).unwrap();
    assert!(matches!(
        model.snapshot().transfers[0].phase,
        Phase::Retained {
            reason: RetainedReason::Stopped,
        }
    ));
}

#[test]
fn no_overwrite_or_partial_publication_failure_is_never_success() {
    for result in [
        PublicationResult::Exists,
        PublicationResult::Failed("The destination drive is full.".into()),
        PublicationResult::Cancelled,
    ] {
        let mut model = model();
        let incoming = receive(&mut model);
        approve(&mut model, &incoming);
        model.receive_data(&incoming.transfer, data()).unwrap();
        let effects = model
            .publication_result(&incoming.transfer, result)
            .unwrap();
        model.cleaned(ticket(&effects), Ok(())).unwrap();
        assert!(matches!(
            model.snapshot().transfers[0].phase,
            Phase::Retained {
                reason: RetainedReason::PublicationFailed(_) | RetainedReason::Stopped
            }
        ));
        assert_eq!(model.snapshot().transfers[0].received, Some(data()));
    }
}

#[test]
fn close_and_reload_keep_admitted_work_until_cleanup_and_agent_release() {
    let mut model = model();
    let incoming = receive(&mut model);
    let destination = approve(&mut model, &incoming);
    assert!(model.detach().is_empty());
    assert!(model.snapshot().receive.is_none());
    assert!(model.snapshot().retiring_receive.is_some());
    // A reload obtains this exact observation from the same operation owner.
    let encoded = serde_json::to_value(model.snapshot()).unwrap();
    assert_eq!(
        encoded["transfers"][0]["file"],
        serde_json::json!({"Receive": {"offer": &incoming, "destination": destination}}),
        "receive offer indirection must preserve the existing wire shape"
    );
    let decoded: File = serde_json::from_value(encoded["transfers"][0]["file"].clone()).unwrap();
    assert_eq!(decoded, model.snapshot().transfers[0].file);
    let restored: Snapshot =
        serde_json::from_slice(&serde_json::to_vec(&model.snapshot()).unwrap()).unwrap();
    assert_eq!(restored, model.snapshot());
    let extra = offer(3);
    assert_eq!(
        model.incoming(extra.clone()).unwrap(),
        vec![Effect::Reject(extra)]
    );
    let mut received = data();
    received.completeness = Completeness::Unconfirmed {
        reason: "The device disconnected.".into(),
    };
    let effects = model
        .receive_data(&incoming.transfer, received.clone())
        .unwrap();
    let release = model.cleaned(ticket(&effects), Ok(())).unwrap();
    assert_eq!(
        release,
        vec![Effect::UnregisterAgent { consent: consent() }]
    );
    assert!(model.has_native_work());
    model.agent_unregistered(&consent(), Ok(())).unwrap();
    assert!(
        model.has_native_work(),
        "closed data is still actually held"
    );
    let effects = model
        .request(Request::KeepReceivedData {
            transfer: incoming.transfer.clone(),
            stage: received.stage.clone(),
        })
        .unwrap();
    model
        .kept(ticket(&effects), Ok(custody(&incoming, &received)))
        .unwrap();
    assert!(!model.has_native_work());
}

#[test]
fn generic_receive_terminal_results_cannot_erase_possible_data() {
    let mut model = model();
    let incoming = receive(&mut model);
    approve(&mut model, &incoming);
    for result in [
        ProviderResult::Cancelled,
        ProviderResult::Failed(Failure::ProviderLost),
        ProviderResult::Complete { bytes: 0 },
    ] {
        let before = model.snapshot();
        assert_eq!(
            model.provider_result(&incoming.transfer, result),
            Err(Refusal::WrongPhase)
        );
        assert_eq!(model.snapshot(), before);
    }
    let mut stale = incoming.clone();
    stale.authorization_serial += 1;
    assert_eq!(
        model.authorization_failed(&stale, Failure::Refused),
        Err(Refusal::Stale)
    );
    let effects = model
        .authorization_failed(&incoming, Failure::Refused)
        .unwrap();
    model.cleaned(ticket(&effects), Ok(())).unwrap();
    assert!(matches!(
        model.snapshot().transfers[0].phase,
        Phase::Finished(Outcome::Failed {
            reason: Failure::Refused,
            transferred: 0
        })
    ));
}

#[test]
fn observed_incoming_bytes_cannot_be_reclassified_as_ungranted_authorization() {
    let mut model = model();
    let incoming = receive(&mut model);
    approve(&mut model, &incoming);
    model
        .progress(
            &incoming.transfer,
            Progress {
                transferred: 1,
                total: None,
            },
        )
        .unwrap();
    assert_eq!(
        model.authorization_failed(&incoming, Failure::Refused),
        Err(Refusal::WrongPhase)
    );
    assert_eq!(model.snapshot().transfers[0].phase, Phase::Transferring);
}

#[test]
fn replaced_provider_cannot_erase_or_retarget_the_old_closed_receive() {
    let mut model = model();
    let incoming = receive(&mut model);
    approve(&mut model, &incoming);
    let mut replacement = provider();
    replacement.bus_epoch += 1;
    assert_eq!(
        model.provider_changed(Some(replacement.clone())).unwrap(),
        vec![Effect::Cancel(incoming.transfer.clone())]
    );
    assert_eq!(model.snapshot().transfers[0].phase, Phase::Stopping);
    let mut wrong_owner = incoming.transfer.clone();
    wrong_owner.provider = replacement.clone();
    assert_eq!(
        model.receive_data(&wrong_owner, data()),
        Err(Refusal::Stale)
    );
    let effects = model.receive_data(&incoming.transfer, data()).unwrap();
    assert!(matches!(
        model.snapshot().transfers[0].phase,
        Phase::Retaining {
            reason: RetainedReason::ProviderLost,
            error: None
        }
    ));
    assert!(!effects
        .iter()
        .any(|e| matches!(e, Effect::Cleanup { .. } | Effect::Publish { .. })));
    model.cleaned(ticket(&effects), Ok(())).unwrap();
    assert_eq!(model.snapshot().provider, Some(replacement));
    assert_eq!(model.snapshot().transfers[0].received, Some(data()));
    assert!(model.has_native_work());
}

#[test]
fn cleanup_error_stays_visible_and_late_receipt_cannot_finish_retry() {
    let mut model = model();
    let id = send(&mut model);
    let effects = model
        .provider_result(&id, ProviderResult::Complete { bytes: 5 })
        .unwrap();
    let first = ticket(&effects);
    model
        .cleaned(
            first,
            Err("The temporary file could not be removed.".into()),
        )
        .unwrap();
    assert!(model.has_native_work());
    let retry = model
        .request(Request::RetryCleanup {
            request: id.request,
        })
        .unwrap();
    assert_eq!(model.cleaned(first, Ok(())), Err(Refusal::Stale));
    model.cleaned(ticket(&retry), Ok(())).unwrap();
    model
        .request(Request::Acknowledge {
            request: id.request,
        })
        .unwrap();
    assert_eq!(
        model.request(Request::Send {
            id: id.request,
            provider: provider(),
            device: device(),
            source: source()
        }),
        Err(Refusal::DuplicateRequest)
    );
}

#[test]
fn agent_unregister_error_prevents_idle_and_requires_exact_retry() {
    let mut model = model();
    model.request(Request::EnableReceive(consent())).unwrap();
    model.agent_ready(&consent()).unwrap();
    let release = model.detach();
    assert_eq!(
        release,
        vec![Effect::UnregisterAgent { consent: consent() }]
    );
    model
        .agent_unregistered(
            &consent(),
            Err("The transfer service did not answer.".into()),
        )
        .unwrap();
    assert!(model.has_native_work());
    assert!(model.snapshot().agent_error.is_some());
    assert_eq!(
        model.request(Request::RetryReceiveCleanup {
            consent: request(99)
        }),
        Err(Refusal::Stale)
    );
    assert_eq!(
        model
            .request(Request::RetryReceiveCleanup {
                consent: request(1)
            })
            .unwrap(),
        release
    );
    model.agent_unregistered(&consent(), Ok(())).unwrap();
    assert!(!model.has_native_work());
}

#[test]
fn reused_incoming_path_is_fenced_by_authorization_and_attempt_identity() {
    let mut model = model();
    let incoming = receive(&mut model);
    assert_eq!(
        model.incoming(offer(3)).unwrap(),
        vec![Effect::Reject(offer(3))]
    );
    let effects = model
        .request(Request::Refuse {
            offer: incoming.clone(),
        })
        .unwrap();
    assert_eq!(effects[0], Effect::Reject(incoming.clone()));
    model.cleaned(ticket(&effects), Ok(())).unwrap();
    assert!(model.incoming(offer(3)).unwrap().is_empty());
    assert_eq!(
        model.request(Request::Stop {
            transfer: incoming.transfer
        }),
        Ok(vec![])
    );
    assert_eq!(model.snapshot().transfers[1].phase, Phase::AwaitingApproval);
}

#[test]
fn known_total_and_provider_final_accounting_must_agree() {
    let mut model = model();
    let id = send(&mut model);
    model
        .progress(
            &id,
            Progress {
                transferred: 2,
                total: Some(5),
            },
        )
        .unwrap();
    assert_eq!(
        model.progress(
            &id,
            Progress {
                transferred: 1,
                total: None
            }
        ),
        Err(Refusal::InvalidProgress)
    );
    assert_eq!(
        model.progress(
            &id,
            Progress {
                transferred: 4,
                total: Some(6)
            }
        ),
        Err(Refusal::InvalidProgress)
    );
    assert_eq!(
        model.progress(
            &id,
            Progress {
                transferred: 6,
                total: None
            }
        ),
        Err(Refusal::InvalidProgress)
    );
    let effects = model
        .provider_result(&id, ProviderResult::Complete { bytes: 4 })
        .unwrap();
    model.cleaned(ticket(&effects), Ok(())).unwrap();
    assert!(matches!(
        model.snapshot().transfers[0].phase,
        Phase::Finished(Outcome::Failed {
            reason: Failure::InvalidProgress,
            ..
        })
    ));
}

#[test]
fn ambiguous_receive_keeps_exact_data_until_deliberate_save() {
    let mut model = model();
    let incoming = receive(&mut model);
    let mut destination = approve(&mut model, &incoming);
    assert_eq!(
        model.provider_result(&incoming.transfer, ProviderResult::Complete { bytes: 5 }),
        Err(Refusal::WrongPhase)
    );
    let mut data = data();
    data.completeness = Completeness::Unconfirmed {
        reason: "The device disconnected before completion could be confirmed.".into(),
    };
    let effects = model
        .receive_data(&incoming.transfer, data.clone())
        .unwrap();
    assert!(effects
        .iter()
        .all(|effect| !matches!(effect, Effect::Publish { .. })));
    model.cleaned(ticket(&effects), Ok(())).unwrap();
    assert!(matches!(
        model.snapshot().transfers[0].phase,
        Phase::Retained {
            reason: RetainedReason::CompletenessUnconfirmed
        }
    ));
    assert!(model.has_native_work());
    assert_eq!(
        model.request(Request::Stop {
            transfer: incoming.transfer.clone()
        }),
        Err(Refusal::WrongPhase)
    );
    let mut stale = data.stage.clone();
    stale.lease += 1;
    assert_eq!(
        model.request(Request::SaveReceivedData {
            transfer: incoming.transfer.clone(),
            stage: stale,
            destination: destination.clone()
        }),
        Err(Refusal::Stale)
    );
    destination.name = "saved data.txt".into();
    assert_eq!(
        model
            .request(Request::SaveReceivedData {
                transfer: incoming.transfer.clone(),
                stage: data.stage.clone(),
                destination: destination.clone()
            })
            .unwrap(),
        vec![Effect::Publish {
            transfer: incoming.transfer.clone(),
            destination: destination.clone(),
            data: data.clone()
        }]
    );
    let effects = model
        .publication_result(
            &incoming.transfer,
            PublicationResult::Published { bytes: 5 },
        )
        .unwrap();
    model.cleaned(ticket(&effects), Ok(())).unwrap();
    assert_eq!(
        model.snapshot().transfers[0].phase,
        Phase::Finished(Outcome::SavedReceivedData {
            bytes: 5,
            destination,
            completeness: data.completeness
        })
    );
}

#[test]
fn failed_publication_keeps_complete_data_for_retry_in_same_held_directory() {
    let mut model = model();
    let incoming = receive(&mut model);
    let mut destination = approve(&mut model, &incoming);
    model.receive_data(&incoming.transfer, data()).unwrap();
    let effects = model
        .publication_result(&incoming.transfer, PublicationResult::Exists)
        .unwrap();
    model.cleaned(ticket(&effects), Ok(())).unwrap();
    let mut other_directory = destination.clone();
    other_directory.directory.inode += 1;
    assert_eq!(
        model.request(Request::SaveReceivedData {
            transfer: incoming.transfer.clone(),
            stage: data().stage,
            destination: other_directory
        }),
        Err(Refusal::Stale)
    );
    destination.name = "another name.txt".into();
    let effects = model
        .request(Request::SaveReceivedData {
            transfer: incoming.transfer.clone(),
            stage: data().stage,
            destination: destination.clone(),
        })
        .unwrap();
    assert!(
        matches!(&effects[..], [Effect::Publish { destination: actual, .. }] if *actual == destination)
    );
    let effects = model
        .publication_result(
            &incoming.transfer,
            PublicationResult::Published { bytes: 5 },
        )
        .unwrap();
    model.cleaned(ticket(&effects), Ok(())).unwrap();
    assert_eq!(
        model.snapshot().transfers[0].phase,
        Phase::Finished(Outcome::Received {
            bytes: 5,
            destination
        })
    );
}

#[test]
fn retained_data_discard_is_explicit_and_does_not_finish_before_cleanup() {
    let mut model = model();
    let incoming = receive(&mut model);
    approve(&mut model, &incoming);
    let mut data = data();
    data.completeness = Completeness::Unconfirmed {
        reason: "The transfer result could not be confirmed.".into(),
    };
    let effects = model
        .receive_data(&incoming.transfer, data.clone())
        .unwrap();
    model.cleaned(ticket(&effects), Ok(())).unwrap();
    model.detach();
    let effects = model
        .request(Request::DiscardReceivedData {
            transfer: incoming.transfer.clone(),
            stage: data.stage.clone(),
        })
        .unwrap();
    assert!(model
        .request(Request::Acknowledge {
            request: incoming.transfer.request
        })
        .is_err());
    model.cleaned(ticket(&effects), Ok(())).unwrap();
    assert!(matches!(
        model.snapshot().transfers[0].phase,
        Phase::Finished(Outcome::DiscardedReceivedData { bytes: 5, .. })
    ));
}

#[test]
fn reported_send_success_does_not_invent_a_final_measured_count() {
    let mut model = model();
    let id = send(&mut model);
    model
        .progress(
            &id,
            Progress {
                transferred: 4,
                total: Some(5),
            },
        )
        .unwrap();
    let effects = model
        .provider_result(
            &id,
            ProviderResult::CompleteReported {
                advertised_size: 5,
                observed_transferred: 4,
            },
        )
        .unwrap();
    model.cleaned(ticket(&effects), Ok(())).unwrap();
    let transfer = &model.snapshot().transfers[0];
    assert_eq!(
        transfer.progress,
        Progress {
            transferred: 4,
            total: Some(5)
        }
    );
    assert_eq!(
        transfer.phase,
        Phase::Finished(Outcome::SentReported {
            advertised_size: 5,
            observed_transferred: 4
        })
    );
}

fn profile_unconfirmed(actor: RequestId) -> ProviderSettlement {
    ProviderSettlement {
        actor,
        provider: Some(provider()),
        profile: ProfileFinalization::Unconfirmed {
            reason: "The provider gave no profile unregister acknowledgement.".into(),
        },
    }
}

#[test]
fn external_profile_uncertainty_is_terminal_without_changing_file_accounting() {
    let mut model = model();
    let id = send(&mut model);
    let effects = model
        .provider_result(&id, ProviderResult::Complete { bytes: 5 })
        .unwrap();
    model.cleaned(ticket(&effects), Ok(())).unwrap();
    let before = model.snapshot().transfers;
    let observation = profile_unconfirmed(id.request);
    model.provider_settled(observation.clone()).unwrap();
    let snapshot = model.snapshot();
    assert_eq!(snapshot.transfers, before);
    assert_eq!(snapshot.provider_settlements, vec![observation]);
    assert_eq!(snapshot.provider, None);
    assert!(!model.has_native_work());
    model.detach();
    assert_eq!(model.snapshot(), snapshot);
}

#[test]
fn provider_settlement_cannot_replace_actual_transfer_or_cleanup_receipts() {
    let mut model = model();
    let id = send(&mut model);
    let observation = profile_unconfirmed(id.request);
    assert_eq!(
        model.provider_settled(observation.clone()),
        Err(Refusal::WrongPhase)
    );
    let effects = model
        .provider_result(&id, ProviderResult::Cancelled)
        .unwrap();
    model
        .cleaned(
            ticket(&effects),
            Err("The source alias still exists.".into()),
        )
        .unwrap();
    assert_eq!(
        model.provider_settled(observation.clone()),
        Err(Refusal::WrongPhase)
    );
    let effects = model
        .request(Request::RetryCleanup {
            request: id.request,
        })
        .unwrap();
    model.cleaned(ticket(&effects), Ok(())).unwrap();
    model.provider_settled(observation).unwrap();
    assert!(!model.has_native_work());
}

#[test]
fn provider_settlement_waits_for_agent_and_retained_received_data() {
    let mut model = model();
    let incoming = receive(&mut model);
    approve(&mut model, &incoming);
    let mut received = data();
    received.completeness = Completeness::Unconfirmed {
        reason: "No authoritative final protocol receipt.".into(),
    };
    let effects = model
        .receive_data(&incoming.transfer, received.clone())
        .unwrap();
    model.cleaned(ticket(&effects), Ok(())).unwrap();
    let observation = profile_unconfirmed(consent().id);
    let effects = model.detach();
    assert!(effects
        .iter()
        .any(|e| matches!(e, Effect::UnregisterAgent { .. })));
    assert_eq!(
        model.provider_settled(observation.clone()),
        Err(Refusal::WrongPhase)
    );
    model.agent_unregistered(&consent(), Ok(())).unwrap();
    assert_eq!(
        model.provider_settled(observation.clone()),
        Err(Refusal::WrongPhase)
    );
    let effects = model
        .request(Request::DiscardReceivedData {
            transfer: incoming.transfer,
            stage: received.stage,
        })
        .unwrap();
    model.cleaned(ticket(&effects), Ok(())).unwrap();
    model.provider_settled(observation).unwrap();
    assert!(!model.has_native_work());
}

#[test]
fn old_settlement_and_exact_acknowledgement_cannot_retarget_new_admission() {
    let mut model = model();
    let id = send(&mut model);
    let effects = model
        .provider_result(&id, ProviderResult::Cancelled)
        .unwrap();
    model.cleaned(ticket(&effects), Ok(())).unwrap();
    let mut replacement = provider();
    replacement.bus_epoch += 1; // Even with a reused unique name.
    model.provider_changed(Some(replacement.clone())).unwrap();
    model
        .request(Request::Send {
            id: request(2),
            provider: replacement.clone(),
            device: device(),
            source: source(),
        })
        .unwrap();
    let old = profile_unconfirmed(id.request);
    model.provider_settled(old.clone()).unwrap();
    assert_eq!(model.snapshot().provider, Some(replacement.clone()));
    assert!(model.has_native_work());
    assert_eq!(
        model.request(Request::AcknowledgeProvider {
            actor: id.request,
            provider: Some(replacement),
        }),
        Err(Refusal::Stale)
    );
    model
        .request(Request::AcknowledgeProvider {
            actor: id.request,
            provider: old.provider.clone(),
        })
        .unwrap();
    assert!(model.snapshot().provider_settlements.is_empty());
    assert_eq!(model.provider_settled(old), Err(Refusal::Stale));
    let partial_start = ProviderSettlement {
        actor: request(3),
        provider: None,
        profile: ProfileFinalization::NotAcquired,
    };
    assert_eq!(
        model.provider_settled(partial_start.clone()),
        Err(Refusal::WrongPhase)
    );
    let effects = model
        .start_failed(
            request(2),
            &model.snapshot().provider.unwrap(),
            Failure::Refused,
        )
        .unwrap();
    model.cleaned(ticket(&effects), Ok(())).unwrap();
    model.provider_settled(partial_start).unwrap();
    assert!(!model.has_native_work());
}

fn retained(model: &mut Model) -> (IncomingOffer, ReceivedData) {
    let incoming = receive(model);
    approve(model, &incoming);
    let mut received = data();
    received.completeness = Completeness::Unconfirmed {
        reason: "The provider has no authoritative final receipt.".into(),
    };
    let effects = model
        .receive_data(&incoming.transfer, received.clone())
        .unwrap();
    model.cleaned(ticket(&effects), Ok(())).unwrap();
    (incoming, received)
}

fn custody(offer: &IncomingOffer, data: &ReceivedData) -> RetainedDataReceipt {
    RetainedDataReceipt {
        transfer: offer.transfer.clone(),
        data: data.clone(),
        recovery: RecoveryId {
            launch: request(1),
            scope_device: 2,
            scope_inode: 99,
            record: "private-attempt.json".into(),
            // An unlinked original may need a newly named durable copy.
            payload_device: 3,
            payload_inode: 100,
            bytes: data.stage.bytes,
        },
    }
}

#[test]
fn short_or_zero_unconfirmed_data_keeps_its_exact_native_custody_receipt() {
    for (bytes, observed) in [(0, 0), (3, 4)] {
        let mut model = model();
        let offer = receive(&mut model);
        approve(&mut model, &offer);
        model
            .progress(
                &offer.transfer,
                Progress {
                    transferred: observed,
                    total: Some(5),
                },
            )
            .unwrap();
        let mut received = data();
        received.stage.bytes = bytes;
        received.completeness = Completeness::Unconfirmed {
            reason: "Exact native close evidence remains unconfirmed.".into(),
        };
        let effects = model
            .receive_data(&offer.transfer, received.clone())
            .unwrap();
        assert!(!effects
            .iter()
            .any(|effect| matches!(effect, Effect::Publish { .. })));
        model.cleaned(ticket(&effects), Ok(())).unwrap();
        let snapshot = model.snapshot();
        assert!(snapshot.transfers[0].receive_size_conflict);
        assert_eq!(snapshot.transfers[0].received.as_ref(), Some(&received));
        let effects = model
            .request(Request::KeepReceivedData {
                transfer: offer.transfer.clone(),
                stage: received.stage.clone(),
            })
            .unwrap();
        let receipt = custody(&offer, &received);
        model.kept(ticket(&effects), Ok(receipt.clone())).unwrap();
        assert_eq!(
            model.snapshot().transfers[0].phase,
            Phase::Finished(Outcome::KeptReceivedData {
                data: received,
                recovery: receipt.recovery,
            })
        );
    }
}

#[test]
fn contradictory_confirmed_receipt_requires_a_decision_and_never_reports_full_receipt() {
    for save in [true, false] {
        let mut model = model();
        let offer = receive(&mut model);
        let destination = approve(&mut model, &offer);
        model
            .progress(
                &offer.transfer,
                Progress {
                    transferred: 5,
                    total: Some(5),
                },
            )
            .unwrap();
        let mut received = data();
        received.stage.bytes = 3;
        let effects = model
            .receive_data(&offer.transfer, received.clone())
            .unwrap();
        assert!(!effects
            .iter()
            .any(|effect| matches!(effect, Effect::Publish { .. })));
        model.cleaned(ticket(&effects), Ok(())).unwrap();
        assert!(model.snapshot().transfers[0].receive_size_conflict);
        assert_eq!(
            model.snapshot().transfers[0].received,
            Some(received.clone())
        );
        let effects = if save {
            let effects = model
                .request(Request::SaveReceivedData {
                    transfer: offer.transfer.clone(),
                    stage: received.stage.clone(),
                    destination,
                })
                .unwrap();
            assert!(matches!(&effects[0], Effect::Publish { data, .. } if data == &received));
            model
                .publication_result(&offer.transfer, PublicationResult::Published { bytes: 3 })
                .unwrap()
        } else {
            model
                .request(Request::DiscardReceivedData {
                    transfer: offer.transfer.clone(),
                    stage: received.stage.clone(),
                })
                .unwrap()
        };
        model.cleaned(ticket(&effects), Ok(())).unwrap();
        assert!(matches!(
            model.snapshot().transfers[0].phase,
            Phase::Finished(
                Outcome::SavedReceivedData {
                    bytes: 3,
                    completeness: Completeness::Unconfirmed { .. },
                    ..
                } | Outcome::DiscardedReceivedData {
                    bytes: 3,
                    completeness: Completeness::Unconfirmed { .. },
                }
            )
        ));
    }
}

#[test]
fn keep_received_data_waits_for_durable_custody_and_retries_exactly() {
    let mut model = model();
    let (offer, received) = retained(&mut model);
    model.detach();
    model.agent_unregistered(&consent(), Ok(())).unwrap();
    let effects = model
        .request(Request::KeepReceivedData {
            transfer: offer.transfer.clone(),
            stage: received.stage.clone(),
        })
        .unwrap();
    let first = ticket(&effects);
    assert!(model.has_native_work());
    assert_eq!(model.cleaned(first, Ok(())), Err(Refusal::WrongPhase));
    model
        .kept(
            first,
            Err("The recovery directory could not be synced.".into()),
        )
        .unwrap();
    assert!(matches!(
        model.snapshot().transfers[0].phase,
        Phase::Keeping { error: Some(_) }
    ));
    let receipt = custody(&offer, &received);
    assert_eq!(
        model.provider_settled(profile_unconfirmed(request(1))),
        Err(Refusal::WrongPhase)
    );
    let effects = model
        .request(Request::RetryCleanup {
            request: offer.transfer.request,
        })
        .unwrap();
    assert_eq!(model.kept(first, Ok(receipt.clone())), Err(Refusal::Stale));
    model.kept(ticket(&effects), Ok(receipt.clone())).unwrap();
    assert_eq!(
        model.snapshot().transfers[0].phase,
        Phase::Finished(Outcome::KeptReceivedData {
            data: received,
            recovery: receipt.recovery,
        })
    );
    model
        .provider_settled(profile_unconfirmed(request(1)))
        .unwrap();
    assert!(!model.has_native_work());
}

#[test]
fn keep_custody_never_rebinds_the_original_stage_or_upgrades_completeness() {
    let mut model = model();
    let (offer, received) = retained(&mut model);
    let mut wrong_stage = received.stage.clone();
    wrong_stage.lease += 1;
    assert_eq!(
        model.request(Request::KeepReceivedData {
            transfer: offer.transfer.clone(),
            stage: wrong_stage,
        }),
        Err(Refusal::Stale)
    );
    let effects = model
        .request(Request::KeepReceivedData {
            transfer: offer.transfer.clone(),
            stage: received.stage.clone(),
        })
        .unwrap();
    let expected = custody(&offer, &received);
    let changed = (0..6).map(|field| {
        let mut receipt = expected.clone();
        match field {
            0 => receipt.transfer.incarnation += 1,
            1 => receipt.data.stage.inode += 1,
            2 => receipt.data.completeness = Completeness::Confirmed,
            3 => receipt.recovery.record = "../another.json".into(),
            4 => receipt.recovery.bytes += 1,
            _ => receipt.recovery.launch.owner = 0,
        }
        receipt
    });
    for receipt in changed {
        assert_eq!(
            model.kept(ticket(&effects), Ok(receipt)),
            Err(Refusal::Stale)
        );
        assert!(matches!(
            model.snapshot().transfers[0].phase,
            Phase::Keeping { error: None }
        ));
    }
    model.kept(ticket(&effects), Ok(expected.clone())).unwrap();
    assert_eq!(expected.data, received);
    assert_ne!(expected.recovery.payload_inode, expected.data.stage.inode);
}

#[test]
fn provider_loss_cannot_discard_or_finish_pending_recovery_custody() {
    let mut model = model();
    let (offer, received) = retained(&mut model);
    let effects = model
        .request(Request::KeepReceivedData {
            transfer: offer.transfer.clone(),
            stage: received.stage.clone(),
        })
        .unwrap();
    assert!(model.provider_changed(None).unwrap().is_empty());
    assert!(matches!(
        model.snapshot().transfers[0].phase,
        Phase::Keeping { error: None }
    ));
    assert!(model.has_native_work());
    assert_eq!(
        model.request(Request::Stop {
            transfer: offer.transfer.clone()
        }),
        Err(Refusal::WrongPhase)
    );
    model
        .kept(ticket(&effects), Ok(custody(&offer, &received)))
        .unwrap();
    assert!(!model.has_native_work());
    assert!(matches!(
        model.snapshot().transfers[0].phase,
        Phase::Finished(Outcome::KeptReceivedData { .. })
    ));
}

fn announced_receive(model: &mut Model, size: Option<u64>) -> IncomingOffer {
    model.request(Request::EnableReceive(consent())).unwrap();
    model.agent_ready(&consent()).unwrap();
    let mut incoming = offer(2);
    incoming.size = size;
    assert!(model.incoming(incoming.clone()).unwrap().is_empty());
    approve(model, &incoming);
    incoming
}

fn overrun_data() -> ReceivedData {
    let mut received = data();
    received.stage.bytes = 9;
    received.completeness = Completeness::Unconfirmed {
        reason: "The transfer was cancelled.".into(),
    };
    received
}

#[test]
fn receive_past_the_announced_size_is_stopped_exactly_like_the_persons_stop() {
    // Announced in the offer, or first by a later Size property.
    for (offered, first) in [(Some(5), None), (None, Some(5))] {
        let mut m = model();
        let incoming = announced_receive(&mut m, offered);
        assert_eq!(
            m.progress(
                &incoming.transfer,
                Progress {
                    transferred: 5,
                    total: first,
                },
            ),
            Ok(vec![])
        );
        let effects = m
            .progress(
                &incoming.transfer,
                Progress {
                    transferred: 6,
                    total: None,
                },
            )
            .unwrap();
        assert_eq!(effects, vec![Effect::Cancel(incoming.transfer.clone())]);
        let t = &m.snapshot().transfers[0];
        assert_eq!(t.phase, Phase::Stopping);
        assert!(t.stop_requested && t.exceeded_announced_size);
        assert_eq!(
            t.progress,
            Progress {
                transferred: 6,
                total: Some(5),
            }
        );
        // Later progress while stopping is recorded once, never cancelled again.
        assert_eq!(
            m.progress(
                &incoming.transfer,
                Progress {
                    transferred: 9,
                    total: Some(5),
                },
            ),
            Ok(vec![])
        );

        let mut stopped = model();
        let person = announced_receive(&mut stopped, offered);
        stopped
            .progress(
                &person.transfer,
                Progress {
                    transferred: 5,
                    total: first,
                },
            )
            .unwrap();
        assert_eq!(
            stopped.request(Request::Stop {
                transfer: person.transfer.clone(),
            }),
            Ok(vec![Effect::Cancel(person.transfer.clone())])
        );
        let overrun = m.receive_data(&incoming.transfer, overrun_data()).unwrap();
        let person_stop = stopped
            .receive_data(&person.transfer, overrun_data())
            .unwrap();
        // Identical retention; only the recorded reason for the stop differs.
        assert!(matches!(&overrun[..], [Effect::RetainStage { .. }]));
        let mut normalized = overrun.clone();
        for effect in &mut normalized {
            if let Effect::RetainStage { transfer, .. } = effect {
                assert!(transfer.exceeded_announced_size);
                transfer.exceeded_announced_size = false;
            }
        }
        assert_eq!(normalized, person_stop);
        assert!(!overrun.iter().any(|e| matches!(e, Effect::Publish { .. })));
        m.cleaned(ticket(&overrun), Ok(())).unwrap();
        let t = &m.snapshot().transfers[0];
        assert_eq!(
            t.phase,
            Phase::Retained {
                reason: RetainedReason::Stopped,
            }
        );
        assert_eq!(t.received, Some(overrun_data()));
        assert!(t.exceeded_announced_size);
    }
}

#[test]
fn unknown_size_or_a_persons_earlier_stop_is_never_marked_as_an_overrun() {
    let mut m = model();
    let incoming = announced_receive(&mut m, None);
    let bytes = u64::from(u32::MAX) + 100;
    assert_eq!(
        m.progress(
            &incoming.transfer,
            Progress {
                transferred: bytes,
                total: None,
            },
        ),
        Ok(vec![])
    );
    let t = &m.snapshot().transfers[0];
    assert_eq!(t.phase, Phase::Transferring);
    assert!(!t.stop_requested && !t.exceeded_announced_size);

    let mut m = model();
    let incoming = announced_receive(&mut m, Some(5));
    m.request(Request::Stop {
        transfer: incoming.transfer.clone(),
    })
    .unwrap();
    assert_eq!(
        m.progress(
            &incoming.transfer,
            Progress {
                transferred: 7,
                total: None,
            },
        ),
        Ok(vec![])
    );
    let t = &m.snapshot().transfers[0];
    assert_eq!(t.phase, Phase::Stopping);
    assert!(t.stop_requested && !t.exceeded_announced_size);
}

#[test]
fn receive_progress_going_backwards_or_changing_size_is_refused_as_inconsistent() {
    let mut m = model();
    let incoming = announced_receive(&mut m, None);
    m.progress(
        &incoming.transfer,
        Progress {
            transferred: 3,
            total: Some(5),
        },
    )
    .unwrap();
    let before = m.snapshot();
    for progress in [
        Progress {
            transferred: 2,
            total: None,
        },
        Progress {
            transferred: 4,
            total: Some(8),
        },
    ] {
        assert_eq!(
            m.progress(&incoming.transfer, progress),
            Err(Refusal::InvalidProgress)
        );
        assert_eq!(m.snapshot(), before);
    }
}
