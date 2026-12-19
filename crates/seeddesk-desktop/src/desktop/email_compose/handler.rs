//! Exact selected recipe qualification, with file work confined to its caller's
//! worker. Neither a profile, a catalog entry nor this result authenticates a
//! caller, proves catalog membership or authorizes a launch.

use std::collections::BTreeMap;

use seeddesk_core::{
    desktop_protocol::ApplicationSpec,
    launch_image::{
        application_recipe_revision, ApplicationRecipeRevision, LaunchImageDeclaration,
    },
};
use serde::{Deserialize, Serialize};

use super::super::constants::{
    DESKTOP_ENTRY_DBUS_OPEN_APPLICATION_ID, DESKTOP_ENTRY_NATIVE_PAYLOAD_APPLICATION_ID,
    NATIVE_IDENTITY_PARAMETER,
};
use crate::{
    dbus_activation_payload::{self, ActivationCall, ActivationPayload},
    native_application_payload::Payload,
    portal_dbus::email_compose::{Fields, Invalid},
    program::{
        self,
        installed_source::{EmailProfile, PreparedNativeApplication, SelectedApplication},
    },
};

const PROBE_URI: &[u8] = b"mailto:seeddesk-compose-probe";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Refusal {
    Unsupported,
    AttachmentsUnsupported,
    Changed,
    TransportLimit,
    Invalid(Invalid),
}

#[derive(Clone, PartialEq, Eq)]
enum Transport {
    Native {
        arguments: Vec<Vec<u8>>,
        uri_index: usize,
    },
    Dbus {
        name: String,
    },
}

pub(super) struct Candidate {
    selected: SelectedApplication,
    transport: Transport,
    attachment_capable: bool,
}

impl Candidate {
    /// Pure cached-metadata check. The explicit installed declaration covers
    /// all recipient/header/body fields; attachment support is a separate
    /// promise. Mailto associations alone supply neither promise.
    pub(super) fn qualify(
        selected: SelectedApplication,
        attachments: bool,
    ) -> Result<Self, Refusal> {
        let profile = selected
            .source()
            .email_profile()
            .ok_or(Refusal::Unsupported)?;
        let attachment_capable = profile == EmailProfile::MailtoAttachments;
        if attachments && !attachment_capable {
            return Err(Refusal::AttachmentsUnsupported);
        }
        let app = selected.application();
        if app.terminal
            || app.flatpak.is_some()
            || app.directory.is_some()
            || app.exec_arg.is_some()
            || !app
                .mime_types
                .iter()
                .any(|kind| kind == "x-scheme-handler/mailto")
            || selected.declaration_for_launch().is_none()
        {
            return Err(Refusal::Unsupported);
        }
        let transport = if let Some(name) = &app.dbus_name {
            if !program::valid_dbus_application_name(name) {
                return Err(Refusal::Unsupported);
            }
            Transport::Dbus { name: name.clone() }
        } else {
            let (arguments, used) =
                program::exec_arguments_for_uri(&app.exec, app.exec_context(), PROBE_URI);
            // One whole argv slot is required. Embedded/repeated/missing URI
            // expansion cannot drop, split or duplicate the complete draft.
            let slots = arguments
                .iter()
                .enumerate()
                .filter(|(_, value)| value.as_slice() == PROBE_URI)
                .map(|(index, _)| index)
                .collect::<Vec<_>>();
            let [uri_index] = slots.as_slice() else {
                return Err(Refusal::Unsupported);
            };
            if !used
                || *uri_index == 0
                || arguments.iter().enumerate().any(|(index, value)| {
                    index != *uri_index
                        && value
                            .windows(PROBE_URI.len())
                            .any(|window| window == PROBE_URI)
                })
            {
                return Err(Refusal::Unsupported);
            }
            Transport::Native {
                arguments,
                uri_index: *uri_index,
            }
        };
        Ok(Self {
            selected,
            transport,
            attachment_capable,
        })
    }

    pub(super) fn launcher_id(&self) -> &'static str {
        match self.transport {
            Transport::Native { .. } => DESKTOP_ENTRY_NATIVE_PAYLOAD_APPLICATION_ID,
            Transport::Dbus { .. } => DESKTOP_ENTRY_DBUS_OPEN_APPLICATION_ID,
        }
    }

    /// The owner must supply the exact spec from its currently accepted
    /// registry and compare the selected snapshot again when this returns.
    pub(super) fn prepare(self, launcher: &ApplicationSpec) -> Result<PreparedHandler, Refusal> {
        if launcher.id != self.launcher_id() {
            return Err(Refusal::Changed);
        }
        let recipe = application_recipe_revision(launcher).map_err(|_| Refusal::Changed)?;
        let native = self
            .selected
            .prepare_native()
            .map_err(|_| Refusal::Unsupported)?;
        Ok(PreparedHandler {
            native,
            transport: self.transport,
            attachment_capable: self.attachment_capable,
            recipe,
        })
    }
}

pub(super) struct PreparedHandler {
    native: PreparedNativeApplication,
    transport: Transport,
    attachment_capable: bool,
    recipe: ApplicationRecipeRevision,
}

/// Expected metadata for one operation, not a bearer credential. The owner
/// must bind this to authenticated original and recipient launch identities.
/// User compose content and activation tokens never appear here.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Target {
    pub(super) desktop_id: String,
    pub(super) declaration: LaunchImageDeclaration,
    pub(super) launcher_id: String,
    pub(super) recipe: ApplicationRecipeRevision,
    pub(super) device: u64,
    pub(super) inode: u64,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Envelope {
    pub(super) target: Target,
    pub(super) parameters: BTreeMap<String, Vec<u8>>,
}

impl Envelope {
    /// Final attachment metadata stays outside opaque user arguments. This
    /// retains the existing payload limits in both selected transports.
    pub(super) fn bind_view(
        &mut self,
        reference: Option<&crate::file_view::Reference>,
    ) -> Result<(), Refusal> {
        let seeddesk_core::launch_image::ExpectedImage::System {
            executable,
            revision: Some(revision),
        } = &self.target.declaration.expected
        else {
            return Err(Refusal::Unsupported);
        };
        if self.target.launcher_id == DESKTOP_ENTRY_NATIVE_PAYLOAD_APPLICATION_ID {
            self.parameters.insert(
                NATIVE_IDENTITY_PARAMETER.into(),
                crate::native_application_payload::identity_with_view(
                    executable, revision, reference,
                )
                .map_err(|_| Refusal::TransportLimit)?,
            );
        } else if self.target.launcher_id == DESKTOP_ENTRY_DBUS_OPEN_APPLICATION_ID {
            let identity = self
                .parameters
                .get(crate::application_open::PARAMETER)
                .and_then(|bytes| crate::application_open::Identity::decode(bytes).ok())
                .ok_or(Refusal::Unsupported)?;
            self.parameters.insert(
                crate::application_open::PARAMETER.into(),
                crate::application_open::Identity::new(identity.service(), reference)
                    .and_then(|identity| identity.encode())
                    .map_err(|_| Refusal::TransportLimit)?,
            );
        } else {
            return Err(Refusal::Unsupported);
        }
        Ok(())
    }
}

impl PreparedHandler {
    pub(super) fn selected(&self) -> &SelectedApplication {
        self.native.selected()
    }

    pub(super) fn ensure_consistent(&self) -> Result<(), Refusal> {
        self.native
            .ensure_consistent()
            .map_err(|_| Refusal::Changed)
    }

    pub(super) fn compose(
        &self,
        fields: &Fields,
        attachments: &[String],
    ) -> Result<Envelope, Refusal> {
        if !attachments.is_empty() && !self.attachment_capable {
            return Err(Refusal::AttachmentsUnsupported);
        }
        // Re-read source and image only on the same bounded preparation worker.
        self.ensure_consistent()?;
        let (launcher_id, parameters) = compose_parameters(&self.transport, fields, attachments)?;
        let mut parameters = parameters;
        if matches!(self.transport, Transport::Native { .. }) {
            let executable = self
                .native
                .executable()
                .to_str()
                .ok_or(Refusal::Unsupported)?;
            parameters.insert(
                NATIVE_IDENTITY_PARAMETER.into(),
                crate::native_application_payload::identity_parameter(
                    executable,
                    self.native.image().revision(),
                )
                .map_err(|_| Refusal::Unsupported)?,
            );
        }
        Ok(Envelope {
            target: Target {
                desktop_id: self.selected().application().desktop_id.clone(),
                declaration: self.native.declaration().clone(),
                launcher_id: launcher_id.into(),
                recipe: self.recipe.clone(),
                device: self.native.image().device(),
                inode: self.native.image().inode(),
            },
            parameters,
        })
    }
}

fn compose_parameters(
    transport: &Transport,
    fields: &Fields,
    attachments: &[String],
) -> Result<(&'static str, BTreeMap<String, Vec<u8>>), Refusal> {
    let encode_error = |_| Refusal::TransportLimit;
    let input_error = |error| {
        if error == Invalid::TransportLimit {
            Refusal::TransportLimit
        } else {
            Refusal::Invalid(error)
        }
    };
    match transport {
        Transport::Dbus { name } => {
            let uri = fields
                .mailto_for_transport(
                    attachments,
                    dbus_activation_payload::MAX_SINGLE_OPEN_URI_BYTES,
                )
                .map_err(input_error)?;
            let payload = ActivationPayload {
                call: ActivationCall::Open { uris: vec![uri] },
            };
            let mut parameters =
                dbus_activation_payload::launch_parameters(&payload).map_err(encode_error)?;
            parameters.insert(
                crate::application_open::PARAMETER.into(),
                crate::application_open::Identity::new(name, None)
                    .and_then(|identity| identity.encode())
                    .map_err(encode_error)?,
            );
            Ok((DESKTOP_ENTRY_DBUS_OPEN_APPLICATION_ID, parameters))
        }
        Transport::Native {
            arguments,
            uri_index,
        } => {
            // JSON array element order changes no serialized lengths. Removing
            // the one placeholder and measuring a final empty slot therefore
            // accounts for all original argument bytes and quoting overhead.
            let fixed = arguments
                .iter()
                .enumerate()
                .skip(1)
                .filter(|(index, _)| index != uri_index)
                .map(|(_, arg)| arg.clone())
                .collect::<Vec<_>>();
            let budget = Payload::final_uri_budget(&fixed).map_err(encode_error)?;
            let uri = fields
                .mailto_for_transport(attachments, budget)
                .map_err(input_error)?;
            let mut actual = arguments[1..].to_vec();
            actual[uri_index - 1] = uri.into_bytes();
            let payload = Payload::new(actual).map_err(encode_error)?;
            let parameters = payload.parameters().map_err(encode_error)?;
            Ok((DESKTOP_ENTRY_NATIVE_PAYLOAD_APPLICATION_ID, parameters))
        }
    }
}

#[cfg(test)]
#[path = "handler_tests.rs"]
mod tests;
