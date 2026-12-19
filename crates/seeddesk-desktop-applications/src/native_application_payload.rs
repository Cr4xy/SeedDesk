//! Bounded literal argv transported through the existing eight launch slots.
//! Executable/revision and activation authority remain outside this body. No
//! field is split as command text or passed to a shell, opener or older bus.
use crate::dbus_activation_payload as transport;
use anyhow::{ensure, Result};
use seeddesk_core::{
    desktop_protocol::MAX_APPLICATION_ARGUMENTS,
    launch_image::{ImageRevision, PinnedSystemImage},
    process_facts::{self, ProcessReference},
    spawner::{ChildCommand, Program},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    ffi::{OsStr, OsString},
    fs,
    os::unix::{
        ffi::{OsStrExt, OsStringExt},
        fs::MetadataExt,
        process::CommandExt,
    },
    path::PathBuf,
    process::{Child, Command},
};

pub const ARGUMENT: &str = "--seeddesk-native-argv-payload";

/// One bounded identity slot beside the opaque argv envelope. Combining these
/// related facts preserves the existing parameter count, including every locale
/// slot; it does not widen any launch or payload limit.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Identity {
    version: u32,
    executable: String,
    revision: ImageRevision,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    file_view: Option<crate::file_view::Reference>,
}

pub fn identity_parameter(executable: &str, revision: &ImageRevision) -> Result<Vec<u8>> {
    identity_with_view(executable, revision, None)
}

pub fn identity_with_view(
    executable: &str,
    revision: &ImageRevision,
    file_view: Option<&crate::file_view::Reference>,
) -> Result<Vec<u8>> {
    let identity = Identity {
        version: 1,
        executable: executable.into(),
        revision: revision.clone(),
        file_view: file_view.cloned(),
    };
    identity.validate()?;
    let bytes = serde_json::to_vec(&identity)
        .map_err(|_| anyhow::anyhow!("native application identity could not be encoded"))?;
    ensure!(
        bytes.len() <= seeddesk_core::desktop_protocol::MAX_LAUNCH_PARAMETER_BYTES,
        "native application identity exceeds its launch slot"
    );
    Ok(bytes)
}

impl Identity {
    fn validate(&self) -> Result<()> {
        ensure!(
            self.version == 1
                && !self.executable.contains('\0')
                && self.executable.starts_with('/')
                && self.executable.len() <= seeddesk_core::launch_image::MAX_EXECUTABLE_PATH_BYTES,
            "invalid native application identity"
        );
        if let Some(reference) = &self.file_view {
            reference.validate()?;
        }
        Ok(())
    }

    fn decode(bytes: &[u8]) -> Result<Self> {
        ensure!(
            !bytes.is_empty()
                && bytes.len() <= seeddesk_core::desktop_protocol::MAX_LAUNCH_PARAMETER_BYTES,
            "native application identity is missing or exceeds its launch slot"
        );
        let value: Self = serde_json::from_slice(bytes)
            .map_err(|_| anyhow::anyhow!("invalid native application identity"))?;
        value.validate()?;
        Ok(value)
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
enum Argument {
    Text(String),
    Bytes(Vec<u8>),
}
impl Argument {
    fn bytes(&self) -> &[u8] {
        match self {
            Self::Text(text) => text.as_bytes(),
            Self::Bytes(bytes) => bytes,
        }
    }
    fn from_bytes(bytes: Vec<u8>) -> Self {
        match String::from_utf8(bytes) {
            Ok(text) => Self::Text(text),
            Err(bytes) => Self::Bytes(bytes.into_bytes()),
        }
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Payload {
    version: u32,
    arguments: Vec<Argument>,
}
impl Payload {
    pub fn new(arguments: Vec<Vec<u8>>) -> Result<Self> {
        let value = Self {
            version: 1,
            arguments: arguments.into_iter().map(Argument::from_bytes).collect(),
        };
        value.validate()?;
        Ok(value)
    }

    fn validate(&self) -> Result<()> {
        ensure!(
            self.version == 1,
            "unsupported native application payload version"
        );
        ensure!(
            self.arguments.len() < MAX_APPLICATION_ARGUMENTS,
            "too many native application arguments"
        );
        let mut total = 0usize;
        for argument in &self.arguments {
            total = total
                .checked_add(argument.bytes().len())
                .filter(|bytes| *bytes <= transport::MAX_PAYLOAD_BYTES)
                .ok_or_else(|| anyhow::anyhow!("native application arguments are too large"))?;
            ensure!(
                !argument.bytes().contains(&0),
                "invalid native application argument"
            );
        }
        Ok(())
    }

    pub fn encode(&self) -> Result<Vec<u8>> {
        self.validate()?;
        let bytes = serde_json::to_vec(self)
            .map_err(|_| anyhow::anyhow!("native application arguments could not be encoded"))?;
        ensure!(
            bytes.len() <= transport::MAX_PAYLOAD_BYTES,
            "native application arguments are too large"
        );
        Ok(bytes)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self> {
        ensure!(
            !bytes.is_empty() && bytes.len() <= transport::MAX_PAYLOAD_BYTES,
            "native application arguments are empty or too large"
        );
        let payload: Self = serde_json::from_slice(bytes)
            .map_err(|_| anyhow::anyhow!("native application arguments are malformed"))?;
        payload.validate()?;
        Ok(payload)
    }

    pub fn parameters(&self) -> Result<BTreeMap<String, Vec<u8>>> {
        transport::launch_parameters_bytes(&self.encode()?)
    }

    /// Exact budget for one final ASCII URI containing no quotes/backslashes.
    /// The final encode still validates the whole serialized envelope.
    pub fn final_uri_budget(prefix: &[Vec<u8>]) -> Result<usize> {
        let mut arguments = prefix.to_vec();
        arguments.push(Vec::new());
        let overhead = Self::new(arguments)?.encode()?.len();
        Ok(transport::MAX_PAYLOAD_BYTES - overhead)
    }

    pub fn arguments(&self) -> Vec<OsString> {
        self.arguments
            .iter()
            .map(|arg| OsString::from_vec(arg.bytes().to_vec()))
            .collect()
    }
}

pub struct Prepared {
    executable: String,
    image: PinnedSystemImage,
    payload: Payload,
    file_view: Option<crate::file_view::Verified>,
}

impl Prepared {
    pub fn from_arguments(arguments: &[OsString]) -> Result<Self> {
        let [identity, chunks @ ..] = arguments else {
            anyhow::bail!("native application identity is missing");
        };
        let Identity {
            executable,
            revision,
            file_view,
            ..
        } = Identity::decode(identity.as_bytes())?;
        let chunks = chunks
            .iter()
            .map(|chunk| chunk.as_bytes())
            .collect::<Vec<_>>();
        let payload = Payload::decode(&transport::decode_argument_bytes(&chunks)?)?;
        let image = PinnedSystemImage::open(&executable, Some(&revision))
            .map_err(|_| anyhow::anyhow!("native application image is unavailable or changed"))?;
        let file_view = file_view
            .as_ref()
            .map(crate::file_view::Verified::for_self)
            .transpose()?;
        Ok(Self {
            executable,
            image,
            payload,
            file_view,
        })
    }

    pub fn spawn(&self, configure: impl FnOnce(&mut Command)) -> Result<Child> {
        self.image.ensure_consistent()?;
        if let Some(view) = &self.file_view {
            view.revalidate()?;
        }
        let arguments = self.payload.arguments();
        // `configure` only adds to the environment; this command collects
        // what it sets and is never started.
        let mut configured = Command::new(&self.executable);
        configured.args(&arguments);
        configure(&mut configured);
        ensure!(
            configured.get_program() == OsStr::new(&self.executable)
                && configured
                    .get_args()
                    .eq(arguments.iter().map(OsString::as_os_str))
                && configured.get_current_dir().is_none(),
            "native application command changed during configuration"
        );
        // The pinned native ELF runs from its held descriptor, so a replaced
        // path cannot retarget it. The application starts with this
        // process's environment, what `configure` set, and its directory.
        let mut launch = ChildCommand::new(Program::from(self.image.file()));
        launch.envs(std::env::vars_os()).args(&arguments);
        for (key, value) in configured.get_envs() {
            match value {
                Some(value) => launch.env(key, value),
                None => launch.env_remove(key),
            };
        }
        if let Ok(directory) = std::env::current_dir() {
            launch.current_dir(directory);
        }
        self.image.ensure_consistent()?;
        if let Some(view) = &self.file_view {
            view.revalidate()?;
        }
        let started = launch.prepare().and_then(|mut prepared| {
            prepared.command().arg0(&self.executable);
            prepared.spawn()
        });
        started.map_err(|_| anyhow::anyhow!("native application could not be started"))
    }

    pub fn pin_started(
        &self,
        pid: u32,
    ) -> Result<(ProcessReference, crate::activation_recipient::ProcessImage)> {
        let root = PathBuf::from(format!("/proc/{pid}"));
        let process = process_facts::reference(&root, pid)?
            .ok_or_else(|| anyhow::anyhow!("native application exited before observation"))?;
        let guard = crate::activation_recipient::ProcessImage::pin(process)?;
        let executable = fs::metadata(root.join("exe"))?;
        ensure!(
            executable.dev() == self.image.device() && executable.ino() == self.image.inode(),
            "native application executed another image"
        );
        self.image.ensure_consistent()?;
        guard.ensure_consistent()?;
        Ok((process, guard))
    }
}

pub fn root_arguments(program: &[OsString]) -> Option<&[OsString]> {
    match program {
        [executable, argument, rest @ ..]
            if executable == "/proc/self/exe" && argument == ARGUMENT =>
        {
            Some(rest)
        }
        _ => None,
    }
}
