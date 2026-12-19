//! Pairing wording is projected afresh; request identity and drafts live elsewhere.
use super::{
    bluez::{
        pair_worker::Failure,
        pairing::{Kind, Prompt},
    },
    pair_panel::Labels,
};
use crate::service_locale::{self as locale, DeferredText};

pub fn labels(device: &str, address: &str, prompt: Option<&Prompt>) -> Labels {
    let (instruction, invalid, accept) = match prompt.map(|p| &p.kind) {
        Some(Kind::Pin) => (
            "Enter the PIN shown on the other device.",
            "That PIN is empty, too long, or contains unsupported characters.",
            "Send code",
        ),
        Some(Kind::Passkey) => (
            "Enter the passkey shown on the other device.",
            "Use one to six digits, from 0 to 9.",
            "Send code",
        ),
        Some(Kind::Compare(_)) => (
            "Do both devices show this number? Confirm only when all six digits match.",
            "",
            "Numbers match",
        ),
        Some(Kind::DisplayPin(_) | Kind::DisplayPasskey { .. }) => (
            "Type this six-digit code on the other device, then press Enter there.",
            "",
            "Numbers match",
        ),
        None => (
            "Keep the device in pairing mode. Waiting for Bluetooth…",
            "",
            "Numbers match",
        ),
    };
    let progress = match prompt.map(|p| &p.kind) {
        Some(Kind::DisplayPasskey { entered, .. }) => locale::format(
            "Keys entered: {entered} of 6.",
            &[(
                "entered",
                &seeddesk_app_services::regional::integer(usize::from(*entered)),
            )],
        ),
        _ => String::new(),
    };
    Labels {
        title: locale::text("Pair Bluetooth device").into(),
        // Both are opaque device facts, outside the catalog's argument bound.
        device: format!("{device} · {address}"),
        instruction: locale::text(instruction).into(),
        progress,
        field: locale::text("Pairing code").into(),
        code: locale::text("Pairing code").into(),
        invalid: if invalid.is_empty() {
            String::new()
        } else {
            locale::text(invalid).into()
        },
        cancel: locale::text("Cancel").into(),
        reject: locale::text("Numbers differ").into(),
        accept: locale::text(accept).into(),
        accept_room: locale::text("Numbers match").into(),
    }
}

pub fn failure(failure: Failure, label: &str) -> DeferredText {
    let named = [("label", label)];
    let key = match failure {
        Failure::Link(trouble) => return trouble.sentence(label).into(),
        Failure::RemoteCanceled => {
            return locale::deferred("{label} cancelled the pairing.", &named)
        }
        Failure::Ended => {
            return locale::deferred(
                "Pairing with {label} ended before it finished. Try again.",
                &named,
            )
        }
        Failure::Unavailable => "This machine is not running a Bluetooth service.",
        Failure::Connection => "The Bluetooth connection ended. Try pairing again.",
        Failure::Registration => "Bluetooth refused the pairing agent. Try again.",
        Failure::DeviceGone => "The Bluetooth device or adapter is no longer available. Try again.",
        Failure::Canceled => "You cancelled the pairing.",
        Failure::Left => "Pairing stopped because you left the Bluetooth page.",
        Failure::Closing => "Pairing stopped because Settings was asked to close.",
        Failure::Rejected => "The pairing request was rejected.",
        Failure::Authentication => "The pairing code was not accepted. Try pairing again.",
        Failure::Timeout => "The pairing request timed out. Try again.",
        Failure::Pairing => "The Bluetooth device could not be paired. Try again.",
        Failure::Trust => "The device was paired, but automatic reconnection could not be enabled. Use “Let it connect on its own” to try again.",
    };
    locale::deferred(key, &[])
}
