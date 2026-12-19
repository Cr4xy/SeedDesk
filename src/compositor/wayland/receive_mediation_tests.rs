use super::*;

fn offered(bytes: &[u8]) -> OwnedFd {
    let (reader, writer) = clipboard_pipe().unwrap();
    File::from(writer).write_all(bytes).unwrap();
    reader
}

#[test]
fn source_read_accepts_exact_bound_and_refuses_a_truncated_key() {
    let cancel = seeddesk_wait::Flag::new().unwrap();
    assert_eq!(
        read_mediated_transfer(offered(b"key1"), 4, &cancel)
            .unwrap()
            .as_slice(),
        b"key1"
    );
    assert!(read_mediated_transfer(offered(b"key12"), 4, &cancel).is_err());
}

#[test]
fn retired_read_closes_without_waiting_for_an_unresponsive_source() {
    let cancel = seeddesk_wait::Flag::new().unwrap();
    cancel.raise();
    let (reader, _unresponsive_source) = clipboard_pipe().unwrap();
    assert_eq!(
        read_mediated_transfer(reader, 64, &cancel)
            .unwrap_err()
            .kind(),
        io::ErrorKind::Interrupted
    );
}

#[test]
fn successful_delivery_reports_real_bytes_and_closes_the_recipient_fd() {
    let cancel = seeddesk_wait::Flag::new().unwrap();
    let bytes = TransferBytes::new(b"recipient-key".to_vec()).unwrap();
    let (reader, writer) = clipboard_pipe().unwrap();
    assert_eq!(
        write_mediated_transfer(writer, &bytes, &cancel).unwrap(),
        bytes.len()
    );
    let mut delivered = Vec::new();
    File::from(reader).read_to_end(&mut delivered).unwrap();
    assert_eq!(delivered, b"recipient-key");
}

#[test]
fn retired_delivery_writes_nothing_and_a_closed_recipient_cannot_succeed() {
    let cancel = seeddesk_wait::Flag::new().unwrap();
    cancel.raise();
    let bytes = TransferBytes::new(b"recipient-key".to_vec()).unwrap();
    let (reader, writer) = clipboard_pipe().unwrap();
    assert_eq!(
        write_mediated_transfer(writer, &bytes, &cancel)
            .unwrap_err()
            .kind(),
        io::ErrorKind::Interrupted
    );
    let mut delivered = Vec::new();
    File::from(reader).read_to_end(&mut delivered).unwrap();
    assert!(delivered.is_empty());
    let (reader, writer) = clipboard_pipe().unwrap();
    drop(reader);
    assert!(write_mediated_transfer(writer, &bytes, &seeddesk_wait::Flag::new().unwrap()).is_err());
}

// Seed the post-admission boundary only: bus authentication has its own tests.
// All source/offer/FD resources come from the real headless clients; the real
// generic terminal wrapper and resource registry remain joined under test.
impl Runtime {
    pub(in crate::compositor) fn fixture_admit_pending_selection(
        &mut self,
    ) -> (u64, OwnedFd, Arc<seeddesk_wait::Flag>) {
        use crate::desktop_protocol::{
            TransferBusBinding, TransferEndpoint, TransferMediationRule,
        };
        let receive = self.wayland.transfer_receives.pending.pop().unwrap();
        let endpoint = |serial| TransferEndpoint {
            application_id: format!("receive-fixture-{serial}"),
            application_instance: DesktopApplicationInstance::Launch { serial },
            bus: TransferBusBinding {
                socket: format!("/run/user/1000/receive-fixture-{serial}").into_bytes(),
                socket_device: 1,
                socket_inode: serial,
                daemon: seeddesk_core::process_facts::ProcessReference {
                    pid: 1,
                    start_ticks: 1,
                },
                executable: seeddesk_core::process_facts::ExecutableIdentity {
                    device: 1,
                    inode: 1,
                    path: "/usr/bin/dbus-daemon".into(),
                },
                uid: 1000,
                guid: "0123456789abcdef0123456789abcdef".into(),
            },
        };
        let rule = TransferMediationRule {
            mime_type: receive.mime.clone(),
            input_max_bytes: 64,
            output_max_bytes: 64,
        };
        let request = self
            .transfer_mediations
            .admit(rule, endpoint(1), endpoint(2), self.wayland.desktop.pid())
            .unwrap();
        let cancel = Arc::new(seeddesk_wait::Flag::new().unwrap());
        self.wayland.transfer_receives.active.insert(
            request,
            MediatedReceive {
                fence: receive.fence.clone(),
                destination: Some(receive.destination),
                cancel: cancel.clone(),
                writing: false,
            },
        );
        self.wayland.transfer_receives.consumed.push(ConsumedOffer {
            fence: receive.fence.clone(),
            mime: receive.mime.clone(),
        });
        let (reader, writer) = clipboard_pipe().unwrap();
        self.wayland
            .send_transfer_source(&receive.fence.source, receive.mime, writer);
        (request, reader, cancel)
    }

    pub(in crate::compositor) fn fixture_admit_pending_selection_with_pins(
        &mut self,
        source: crate::compositor::service_principals::RegisteredBusIdentity,
        recipient: crate::compositor::service_principals::RegisteredBusIdentity,
    ) -> (u64, OwnedFd, Arc<seeddesk_wait::Flag>) {
        use crate::desktop_protocol::{TransferEndpoint, TransferMediationRule};
        let receive = self.wayland.transfer_receives.pending.pop().unwrap();
        let endpoint = |serial, bus| TransferEndpoint {
            application_id: format!("receive-fixture-{serial}"),
            application_instance: DesktopApplicationInstance::Launch { serial },
            bus,
        };
        let rule = TransferMediationRule {
            mime_type: receive.mime.clone(),
            input_max_bytes: 64,
            output_max_bytes: 64,
        };
        let request = self
            .transfer_mediations
            .admit(
                rule,
                endpoint(1, source.binding().clone()),
                endpoint(2, recipient.binding().clone()),
                self.wayland.desktop.pid(),
            )
            .unwrap();
        self.transfer_mediations
            .fixture_insert_pins(request, source, recipient);
        let cancel = Arc::new(seeddesk_wait::Flag::new().unwrap());
        self.wayland.transfer_receives.active.insert(
            request,
            MediatedReceive {
                fence: receive.fence.clone(),
                destination: Some(receive.destination),
                cancel: cancel.clone(),
                writing: false,
            },
        );
        self.wayland.transfer_receives.consumed.push(ConsumedOffer {
            fence: receive.fence.clone(),
            mime: receive.mime.clone(),
        });
        let (reader, writer) = clipboard_pipe().unwrap();
        self.wayland
            .send_transfer_source(&receive.fence.source, receive.mime, writer);
        (request, reader, cancel)
    }

    pub(in crate::compositor) fn fixture_has_transfer_resources(&self, request: u64) -> bool {
        self.wayland.transfer_receives.active.contains_key(&request)
    }

    pub(in crate::compositor) fn fixture_pending_receive_count(&self) -> usize {
        self.wayland.transfer_receives.pending.len()
    }
}
