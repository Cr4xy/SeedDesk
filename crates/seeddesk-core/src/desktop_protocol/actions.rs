use super::*;

/// Maximum atomic operations one response may ask the broker to apply.  A
/// lock transition uses this to end every bounded capture and cancel a pending
/// user-intent request in the same adopted state.
pub const MAX_DESKTOP_ACTIONS: usize = 32;

/// A reference to original local-input evidence retained only in the broker.
/// Constructing or decoding an identifier grants no authority. The broker
/// accepts it once, for its original generation, epoch and deadline.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DesktopIntentId([u8; 32]);

impl DesktopIntentId {
    pub fn allocate() -> Self {
        let mut value = [0; 32];
        uuid::Uuid::new_v4().simple().encode_lower(&mut value);
        Self(value)
    }

    pub fn as_str(&self) -> &str {
        std::str::from_utf8(&self.0).expect("desktop intent identity is canonical ASCII")
    }
}

impl std::fmt::Debug for DesktopIntentId {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("DesktopIntentId(..)")
    }
}

impl Serialize for DesktopIntentId {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for DesktopIntentId {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = String::deserialize(deserializer)?;
        if value.len() != 32
            || !value.bytes().any(|byte| byte != b'0')
            || !value
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        {
            return Err(serde::de::Error::custom("invalid desktop intent identity"));
        }
        let mut encoded = [0; 32];
        encoded.copy_from_slice(value.as_bytes());
        Ok(Self(encoded))
    }
}

/// Deferred intent cannot wrap a batch, another wrapper, input synthesis or
/// token minting. Keep this shared check on response adoption and dispatch.
pub fn accepts_retained_desktop_intent(action: &DesktopAction) -> bool {
    matches!(
        action,
        DesktopAction::LaunchApplication { .. } | DesktopAction::SendDesktopServiceEvent { .. }
    )
}

#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_false(value: &bool) -> bool {
    !*value
}

/// Maximum logical pixels per [`DesktopAction::ScrollWindow`] step along either axis.
/// 4096 px already spans several screens; larger values indicate a mistake rather than a per-frame
/// scroll gesture.
pub const MAX_SCROLL_STEP: f64 = 4096.0;

/// An exact live process authenticated by a desktop-owned service. The broker
/// independently verifies its user, birth and tracked application instance;
/// neither a title nor an application ID can substitute for this identity.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "target", rename_all = "snake_case", deny_unknown_fields)]
pub enum ActivationTokenTarget {
    Process { pid: u32, start_ticks: u64 },
}

pub fn valid_scroll_step(horizontal: f64, vertical: f64) -> bool {
    let bounded = |value: f64| value.is_finite() && value.abs() <= MAX_SCROLL_STEP;
    bounded(horizontal) && bounded(vertical) && (horizontal != 0.0 || vertical != 0.0)
}

/// Correlation ID for an explicit opaque-preferences write, not a preference value or read
/// revision.
/// Allocate when policy admits the request and retain until the matching writer result arrives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PersistentWriteId([u8; 32]);

impl PersistentWriteId {
    pub fn allocate() -> Self {
        let mut encoded = [0; 32];
        uuid::Uuid::new_v4().simple().encode_lower(&mut encoded);
        Self(encoded)
    }

    pub fn as_str(&self) -> &str {
        std::str::from_utf8(&self.0).expect("persistent write identity is canonical ASCII")
    }
}

impl Serialize for PersistentWriteId {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for PersistentWriteId {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = String::deserialize(deserializer)?;
        if value.len() != 32
            || value
                .bytes()
                .any(|byte| !byte.is_ascii_digit() && !(b'a'..=b'f').contains(&byte))
            || value.bytes().all(|byte| byte == b'0')
        {
            return Err(serde::de::Error::custom(
                "invalid persistent write identity",
            ));
        }
        let mut encoded = [0; 32];
        encoded.copy_from_slice(value.as_bytes());
        Ok(Self(encoded))
    }
}

/// The window-management state changes an xdg-shell client can ask for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowStateRequest {
    Minimize,
    Maximize,
    Unmaximize,
    /// Claims the entire screen including desktop chrome (used by games/video players), unlike
    /// `Maximize` which only fills the usable window area.
    Fullscreen,
    Unfullscreen,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DesktopPointerButtonState {
    Pressed,
    Released,
}

/// Launch actions always specify window position; this controls whether the desktop or the program
/// dictates initial size.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LaunchSize {
    /// Forces the launch rectangle's size and sends it to the client before its first draw (used
    /// when the desktop decides size or the program pre-declared it).
    Desktop,
    /// Client chooses its own size (reported as [`DesktopWindow::client_size`], falling back to the
    /// launch rectangle's size if omitted).
    /// Because initial size is unknown at launch, the generation still receives placement
    /// responsibility once the window arrives.
    Program,
}

/// Scope of authenticated windows permitted to redeem a launch's single-use activation token.
/// The broker still mints and validates every token; this only declares where that capability is
/// delegated.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "target", rename_all = "snake_case", deny_unknown_fields)]
pub enum LaunchActivationTarget {
    /// The launched registry entry and its descendants. This is the safe
    /// default for applications whose target identity is already known to the
    /// broker.
    #[default]
    RegisteredApplication,
    /// A client surface carrying this case-sensitive Desktop Entry app ID.
    /// This lets a standard D-Bus activation reach an existing instance even
    /// when a short-lived launcher delivered the method call.
    ApplicationId { app_id: String },
    /// Any authenticated application window. File and URI openers need this
    /// because the user's MIME association, not the desktop generation,
    /// chooses the handler after the launch action has been sent.
    SystemSelectedApplication,
}

/// Declares which authority backs a launch's foreground intent while the broker enforces
/// cross-process credentials.
/// App-service requests must name a still-pending broker call bound to recent physical input;
/// [`Self::Background`] grants no focus capability.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "source", rename_all = "snake_case", deny_unknown_fields)]
pub enum LaunchActivationSource {
    #[default]
    Desktop,
    /// Correlation handle for a pending call from a broker-authenticated app instance; grants
    /// nothing alone.
    /// The broker only accepts it when bound to the focused surface and fresh, unused
    /// physical-input evidence.
    DesktopServiceRequest { request: u64 },
    /// Forwards an existing bearer token; invalid tokens must never fall back to minting from
    /// recent input.
    DesktopServiceRequestWithToken { request: u64, token: String },
    /// Start the process without a token or foreground arrival classification.
    Background,
}

impl std::fmt::Debug for LaunchActivationSource {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Desktop => formatter.write_str("Desktop"),
            Self::Background => formatter.write_str("Background"),
            Self::DesktopServiceRequest { request } => formatter
                .debug_struct("DesktopServiceRequest")
                .field("request", request)
                .finish(),
            Self::DesktopServiceRequestWithToken { request, .. } => formatter
                .debug_struct("DesktopServiceRequestWithToken")
                .field("request", request)
                .field("token", &"<redacted>")
                .finish(),
        }
    }
}

pub fn validate_launch_activation_source(source: &LaunchActivationSource) -> Result<()> {
    if matches!(
        source,
        LaunchActivationSource::DesktopServiceRequest { request: 0 }
            | LaunchActivationSource::DesktopServiceRequestWithToken { request: 0, .. }
    ) {
        bail!("launch activation service request is zero");
    }
    if let LaunchActivationSource::DesktopServiceRequestWithToken { token, .. } = source {
        if token.is_empty()
            || token.len() > 512
            || token.bytes().any(|byte| !byte.is_ascii_graphic())
        {
            bail!("launch activation token is invalid");
        }
    }
    Ok(())
}

/// Rejects an activation target which could not be compared safely with a
/// client's standard app ID. The system-selected variant still requires an
/// authenticated canonical target when the broker redeems it.
pub fn validate_launch_activation_target(target: &LaunchActivationTarget) -> Result<()> {
    let LaunchActivationTarget::ApplicationId { app_id } = target else {
        return Ok(());
    };
    if app_id.is_empty()
        || app_id.len() > MAX_CLIENT_APP_ID_BYTES
        || app_id.contains('\0')
        || app_id.chars().any(char::is_control)
    {
        bail!("launch activation application ID is malformed");
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum DesktopAction {
    /// Retains local input evidence for async policy work; never extends expiry.
    RetainDesktopIntent {
        request: u64,
    },
    /// Redeem one original gesture for one launch or directed service event.
    /// The broker still validates the complete inner action and its resources.
    WithDesktopIntent {
        intent: DesktopIntentId,
        operation: Box<DesktopAction>,
    },
    /// Atomically refresh the active worker's declared runtime discovery.
    RefreshRuntimeExports,
    /// Refresh content-free resource counters for a current observer. Kernel
    /// accounting continues while nobody reads; census work runs on request.
    SampleResourceAccounting,
    /// Ask for one token while adopting this deliberate local shell input's
    /// response. A later event, remote input or service callback has no such
    /// authority. The result echoes the exact target and correlation handle.
    RequestActivationToken {
        request: u64,
        target: ActivationTokenTarget,
    },
    Power {
        operation: PowerOperation,
    },
    None,
    /// Only honored while locked so an unlocked desktop is never left behind the greeter.
    SwitchUser,
    /// Prepare an exact bundled executable for later consumption by another process.
    PrepareExecutable {
        request: ExecutableRequestId,
        application_id: String,
        expires_monotonic_micros: u64,
    },
    /// Retire this exact allocation; this is not command completion.
    ReleaseExecutable {
        reference: ExecutableLeaseRef,
    },
    /// The person's answer to one [`OpenPathLinkQuestion`]: open the place
    /// the path leads to, or open nothing.
    AnswerOpenPathLink {
        question: u64,
        open: bool,
    },
    LaunchApplication {
        /// Optional expected native image, prepared and retained by this exact launch.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        image_declaration: Option<crate::launch_image::LaunchImageDeclaration>,
        /// One-use broker resource precondition, consumed before launch side effects.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        required_executable: Option<ExecutableLeaseRef>,
        application_id: String,
        rectangle: Rect,
        /// Opaque generation correlation tag propagated to produced windows; 0 means none.
        #[serde(default)]
        launch_context: u64,
        /// Immutable bounded data to return on this launch's authenticated
        /// application-service requests, including after generation reload.
        #[serde(default)]
        service_context: ApplicationServiceContext,
        size: LaunchSize,
        /// Values for required [`ApplicationValue::LaunchParameter`] entries and any filled
        /// optional parameters.
        /// Stored as raw bytes (`Vec<u8>`) because Linux filenames and arguments need not decode as
        /// valid UTF-8.
        parameters: BTreeMap<String, Vec<u8>>,
        /// The target to which the launch's standard one-use activation token
        /// is delegated. Omitted values from an older serialized fixture keep
        /// the conservative registered-application scope.
        #[serde(default)]
        activation_target: LaunchActivationTarget,
        /// The authority whose foreground intent this launch carries. Older
        /// fixtures describe direct desktop launches, which was the only
        /// source the preceding protocol could express.
        #[serde(default)]
        activation_source: LaunchActivationSource,
        /// Allows data-control clipboard read/write when no window of this launch has keyboard
        /// focus (unlike focused `wl-paste`).
        /// Explicitly recorded by the broker per policy and never inferred.
        #[serde(default, skip_serializing_if = "is_false")]
        clipboard_without_focus: bool,
        /// Grants third-party desktop tool protocols (window lists, panels/overlays, screen copy)
        /// without a [`DesktopToolRequest`] prompt.
        /// Explicitly recorded by the broker per policy and never inferred.
        #[serde(default, skip_serializing_if = "is_false")]
        desktop_tools: bool,
        /// Kept "Always allow" places for this sandboxed repository app so a
        /// covered opening proceeds without asking and keeps launch activation.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        kept_open_paths: Vec<KeptOpenPath>,
    },
    /// Executes a closed broker-owned session transition (the broker owns VT9 and the
    /// machine-facing session).
    /// Which user interaction triggers a directive remains generation policy.
    SessionDirective {
        directive: SessionDirective,
    },
    /// Moves end-session participants on each app-private bus to `phase`; private services emit
    /// D-Bus signals and report via [`DesktopState::application_session_control`].
    /// Whether to prompt, cancel, or proceed remains generation policy.
    SetEndSessionPhase {
        transaction: u64,
        phase: EndSessionPhase,
    },
    /// Transient orientation on exact live hardware. This never starts a
    /// display trial or saves an observed orientation as a human layout.
    OrientDisplay {
        request: u64,
        target: PhysicalOutputTarget,
        orientation: DisplayOrientation,
    },
    /// Applies a full DRM/KMS display configuration as a temporary lease after revalidating against
    /// live hardware inventory.
    /// Only a matching Keep commits the configuration and its opaque generation preferences.
    ConfigureDisplays {
        displays: Vec<DisplayConfiguration>,
        /// None keeps current color for mode-only trials; Some(vec![]) resets to unadjusted
        /// outputs.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output_colors: Option<Vec<OutputColorDeclaration>>,
        /// Expiry is enforced by the broker even if the generation stops.
        timeout_seconds: u32,
        /// Opaque generation preferences committed atomically with the hardware
        /// configuration. Until then the durable state remains unchanged.
        persistent_state: serde_json::Value,
    },
    ResolveDisplayConfiguration {
        id: u64,
        keep: bool,
    },
    /// Asynchronous, read-only enumeration on the owning input thread.
    QueryPointerDevices {
        request: u64,
    },
    /// Declare shell interception regions without changing application focus.
    ConfigureShellInput {
        policy: ShellInputPolicy,
    },
    /// Generation-origin keys and accepted-keymap descriptions; neither
    /// confers physical input provenance or input-method authority.
    InputRouting {
        input: InputRoutingAction,
    },
    TabletInput {
        input: TabletInputAction,
    },
    /// Reread preserved unreadable settings off the event loop.
    RetryPersistentStateRead,
    /// Re-validate and adopt background-work resource control off the event loop.
    RetryBackgroundWork,
    /// Admit a reread only after its opaque generation part was validated.
    FinishPersistentStateRead {
        accepted: bool,
    },
    /// Coalesces with the response's automatic write if state changed; unchanged state still writes
    /// once.
    SavePersistentState {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request: Option<PersistentWriteId>,
    },
    /// Transactional per-connection configuration; replies with actual readings.
    ConfigurePointerDevices {
        request: u64,
        serial: u64,
        configurations: Vec<PointerDeviceConfiguration>,
    },
    ConfigureKeyboard {
        keyboard: KeyboardPolicy,
    },
    /// Selects an existing group without replacing the keymap or modifiers, only on canonical focus
    /// for `epoch` when no protected shell surface owns input.
    /// KeyboardChanged reports the accepted facts on both success and refusal.
    SetKeyboardGroup {
        window: u64,
        epoch: u64,
        group: u32,
    },
    /// Changes the generation-owned editable target; send only when its context changes.
    SetTextInput {
        context: Option<DesktopTextInput>,
    },
    ConfigureInputMethod {
        input_method: InputMethodPolicy,
    },
    /// Replaces the seat's clipboard selection, served directly by the broker while it owns the
    /// selection.
    /// Screen captures are taken once when the action arrives and never re-read as the display
    /// changes.
    SetClipboard {
        contents: Vec<ClipboardContent>,
        /// Whether the clipboard history may keep this copy, under the same
        /// rules it applies to every program's copies. Off unless the
        /// generation says so, so a copy nobody decided about is never kept.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        remember: bool,
    },
    /// Configures which clipboard copies the broker retains (nothing new is kept until configured).
    /// Previously kept copies remain until forgotten.
    ConfigureClipboardHistory {
        policy: ClipboardHistoryPolicy,
    },
    /// Put one kept copy back on the clipboard, in every form it was kept in,
    /// and move it to the top of the history. A copy that is no longer kept
    /// leaves the clipboard as it was.
    RestoreClipboardHistory {
        entry: u64,
    },
    /// Forget kept copies: remove them from the history and from disk. What
    /// the clipboard holds right now is left as it is.
    ForgetClipboardHistory {
        forget: ClipboardHistoryForget,
    },
    /// Asynchronously reads the first matching `mime_types` entry as text, returning
    /// [`DesktopEvent::ClipboardRead`] with `request` unchanged so pipe I/O does not block
    /// rendering.
    /// Unoffered types, stalled owners, non-text selections, and invalid text all return nothing
    /// rather than an error.
    ReadClipboard {
        request: u64,
        mime_types: Vec<String>,
    },
    /// Paces and pipes headerless top-down 8-bit RGBA frames (fixed by [`capture_device_size`] and
    /// `scale_percent`, passed via registry args) to the launched app's stdin.
    /// Window captures isolate the surface tree; on scanout blackout or VT switch, repeats the
    /// previous frame to keep A/V wall-clock alignment without reading hidden pixels.
    StartDesktopCapture {
        /// The generation's own handle for this stream, which every later
        /// mention of it uses. One already in [`DesktopState::captures`] is
        /// refused rather than replacing the stream holding it.
        capture: u64,
        /// The registered application the frames are handed to, launched by
        /// this action and ended with the stream.
        application_id: String,
        parameters: BTreeMap<String, Vec<u8>>,
        source: DesktopCaptureSource,
        /// Fixes the stream's render scale for its entire lifetime.
        /// Must fit within [`MAX_CAPTURE_STREAM_PIXELS`] (see [`capture_fitting_scale`]) or the
        /// action is refused.
        scale_percent: u32,
        frames_per_second: u32,
    },
    /// Revoke one keyboard delivery capability and fence old approvals.
    RevokeKeyboardDelivery {
        request: u64,
    },
    /// Stops composing frames, closes consumer input, and emits `DesktopEvent::DesktopCaptureEnded`
    /// once the consumer finishes. Stale handles (e.g. a stream whose program already exited) are
    /// ignored as a no-op.
    StopDesktopCapture {
        capture: u64,
    },
    /// Answer one [`DesktopToolRequest`]. Allowing lets that launch use the
    /// tool until it ends; refusing tells its programs the tool is gone. A
    /// request that is no longer pending is ordinary and does nothing.
    AnswerDesktopTool {
        request: u64,
        allow: bool,
    },
    /// Stops every `ScreenCopier` of that launch, fails in-flight copies, and revokes copying until
    /// re-approved via `DesktopToolRequest` (even if started with `desktop_tools`). Missing copiers
    /// are a no-op.
    StopScreenCopy {
        copier: u64,
    },
    /// Runs a registered non-interactive app off the desktop request loop with a broker-bounded
    /// deadline. Executable and arg slots come only from the registry; parameter values are never
    /// shell-interpreted.
    StartBackgroundJob {
        job: u64,
        application_id: String,
        parameters: BTreeMap<String, Vec<u8>>,
        timeout_millis: u64,
    },
    /// Streams raw RGBA frames from a generic source to a registered sink or service-request
    /// descriptor. Source selection and consent live in generation policy; the broker only
    /// validates and resolves canonical renderer objects.
    StartCaptureStream {
        capture: u64,
        source: DesktopCaptureSource,
        destination: DesktopCaptureDestination,
        cursor_mode: DesktopCaptureCursorMode,
        scale_percent: u32,
        frames_per_second: u32,
    },
    /// Captures one still image into a pending service request's descriptor, supplied by the
    /// unprivileged service process (normally an `O_EXCL` temp file exposed only on success).
    CaptureImage {
        capture: u64,
        source: DesktopCaptureSource,
        request: u64,
        format: ClipboardImageFormat,
        cursor_mode: DesktopCaptureCursorMode,
        scale_percent: u32,
    },
    /// Copies a bounded native-device crop from a retained output raster held by `frame` (never a
    /// new render target) to a pending request's private file, without composing or scaling.
    CaptureHeldImage {
        capture: u64,
        frame: u64,
        output: String,
        region: NativeCaptureRegion,
        request: u64,
        format: ClipboardImageFormat,
    },
    /// Composes a desktop-coordinate region (including multi-display) from an exact retained frame
    /// into a pending request's private file using clipboard composition; reads only stored held
    /// pixels, never the live desktop.
    CaptureHeldRegion {
        capture: u64,
        frame: u64,
        region: Rect,
        request: u64,
        format: ClipboardImageFormat,
    },
    /// Atomically stops exact capture IDs from an adopted desktop state regardless of action queue
    /// size, used on lock-curtain transition to cover both running captures and approved work not
    /// yet queued at the broker.
    StopDesktopCaptures {
        captures: Vec<u64>,
    },
    /// Binds the exact supplied socket from `request` to this caller and `devices` mask.
    StartInputStream {
        input: u64,
        request: u64,
        devices: u32,
        required_capture: Option<u64>,
        body: Vec<u8>,
    },
    StopInputStreams {
        inputs: Vec<u64>,
    },
    InvokeWindow {
        request: u64,
        window: u64,
        body: Vec<u8>,
    },
    AnswerDesktopServiceRequest {
        request: u64,
        body: Vec<u8>,
    },
    /// Hand the active registered executable to a generation-authorized caller
    /// on its existing service connection, without granting runtime paths.
    ExportApplicationExecutable {
        request: u64,
        application: String,
    },
    /// Converts an authenticated call into a passive subscription, sends its initial message, and
    /// frees its pending-request slot (separate capacity cap; unconsumed descriptors fail). Failure
    /// closes the call with `DesktopServiceRequestClosed`; re-establishing after
    /// `DesktopServiceSubscriptionRestored` acks new policy (unsupported streams close afterward).
    EstablishDesktopServiceSubscription {
        request: u64,
        body: Vec<u8>,
    },
    /// Sends one bounded message without retiring the call or subscription lease. During restore
    /// revalidation only `Establish` may resume output; peer closure or a full/broken socket
    /// retires it and reports closure.
    SendDesktopServiceEvent {
        request: u64,
        body: Vec<u8>,
    },
    /// Complete exactly one admitted opaque preparation. The broker retains
    /// the recipient descriptor and performs its only write off the loop.
    CompleteTransferMediation {
        request: u64,
        result: TransferMediationResult,
    },
    /// Retire the exact preparation/delivered lease after its helper ends.
    ReleaseTransferMediation {
        request: u64,
    },
    /// Retains the pending request's Unix stream descriptor if owner equals the
    /// broker-authenticated instance. The request becomes its persistent registration: answering or
    /// losing it revokes the socket and all duplicates.
    AdoptServiceSocket {
        request: u64,
        application_instance: DesktopApplicationInstance,
    },
    /// Synchronously shuts down up to `MAX_SERVICE_SOCKET_LEASES` socket leases; every field must
    /// match broker custody so foreign owners cannot revoke an ID. Already-revoked IDs are a no-op;
    /// used before a lock curtain.
    RevokeServiceSockets {
        leases: Vec<DesktopServiceSocketLease>,
    },
    /// Apply a bounded user-filesystem operation on the session's shared
    /// subtree. The optional FUSE descriptor comes from this exact call;
    /// transport, authentication and connection policy stay unprivileged.
    SessionFilesystem {
        request: u64,
        operation: crate::session_filesystems::Operation,
    },
    /// Apply several independent broker operations from one generation
    /// response.  Nested batches are rejected and the list is bounded by
    /// [`MAX_DESKTOP_ACTIONS`].
    Batch {
        actions: Vec<DesktopAction>,
    },
    /// Counterpart of `DesktopEvent::WindowStateRequested`: asks a client to act over its
    /// broker-owned shell handle when only the client can decide. Requests for missing windows or
    /// unoffered entries are silently dropped (e.g. closing mid-menu).
    RequestWindow {
        window: u64,
        request: WindowRequest,
    },
    /// Continuous scroll in logical pixels; positive values scroll down and right.
    ScrollWindow {
        window: u64,
        horizontal: f64,
        vertical: f64,
    },
    /// Acknowledges an accepted local keystroke (even if shell-consumed; rejected strokes are
    /// ignored). Validates the still-held original stroke and input context before consuming any
    /// one-shot modifier intent.
    AcceptKey {
        evdev_code: u32,
        press_serial: u64,
    },
    /// Slow-keys delivery: injects a key press only once if the key is still physically held, was
    /// desktop-consumed, and `InputAccess::slow_keys` is active (never synthetic). Its release then
    /// passes normally.
    DeliverHeldKey {
        evdev_code: u32,
        press_serial: u64,
    },
    /// Moves pointer by `(dx, dy)` logical pixels for mouse keys only while
    /// `InputAccess::mouse_keys` is active and a desktop-consumed keypad key remains held, within
    /// `MAX_KEYPAD_POINTER_STEP` per axis; otherwise ignored.
    MovePointerByKeys {
        dx: f64,
        dy: f64,
    },
    /// Mouse-keys button press/release for evdev left (272), right (273), or middle (274). Presses
    /// require `MovePointerByKeys` conditions and releases only target mouse-keys-pressed buttons;
    /// `key_press` ties the press to `PointerButtonOrigin::MouseKeys`.
    PointerButtonByKeys {
        button: u32,
        pressed: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        key_press: Option<u64>,
    },
    /// Atomically reconfirms and executes a pointer-assist op on the current surface owner after
    /// validating generation, observation, local motion, and protection context. Assisted leases
    /// never release physical holds or grant physical activation serials.
    AssistPointer {
        request: PointerAssistRequest,
    },
    /// Replays a click claimed in `DesktopState::claimed_pointer_buttons` (held until release
    /// distinguishes drag vs click) at the current pointer position. Delivered once only if both
    /// press and release were kept for `button` over `window`, with no subsequent button press and
    /// pointer still on `window` (never synthetic).
    ReturnPointerClick {
        window: u64,
        button: u32,
    },
    /// Queries the widget inspection provider under the current pointer in `window`. Compositor
    /// owns surface/popup/subsurface coordinates and provider resources; generation policy decides
    /// when to query.
    QueryWidget {
        picker: u64,
        query: u32,
        window: u64,
    },
    /// Ask one canonical window's opt-in provider for its bounded semantic
    /// inventory. The opaque request belongs to the trusted harness exchange;
    /// query distinguishes the individual window answer inside it.
    QueryWidgetInventory {
        request: u64,
        query: u32,
        window: u64,
    },
    /// Finish one trusted inventory request with the generation-owned shell
    /// source. The broker appends the authenticated application-window
    /// answers it mediated and fences the final snapshot to its session.
    CompleteUiInventory {
        request: u64,
        desktop: WidgetInventoryPayload,
        sources_total: usize,
        sources_complete: bool,
        windows: Vec<WidgetInventoryWindowReply>,
    },
    /// End a client-requested pick.  `Some` delivers the complete hierarchy
    /// and deliberately selected depth; `None` reports cancellation.
    CompleteWidgetPick {
        picker: u64,
        #[serde(deserialize_with = "Option::deserialize")]
        selection: Option<WidgetSelection>,
    },
    /// End a client-requested window-process pick. `Some` names the canonical
    /// window the person selected; `None` reports cancellation. The broker
    /// alone resolves the process behind a live named window.
    CompleteWindowProcessPick {
        picker: u64,
        #[serde(deserialize_with = "Option::deserialize")]
        window: Option<u64>,
    },
    /// The person pressed the badge a chat-controlled window wears. The broker
    /// tells that window's controlling chat, whose Mutator brings the chat
    /// forward; a window no chat controls counts for nothing.
    PressWindowBadge {
        window: u64,
    },
    /// Starts an async Linux-PAM conversation in a supervised child for the session's own account
    /// using a fixed per-credential service (deliberately carries no secret, user, or service
    /// name). Allows one in-flight attempt per credential so fingerprint and password don't block
    /// each other or desktop rendering.
    AuthenticateSession {
        /// The generation's own name for this attempt, returned unchanged.
        /// Unique across credentials: a response or cancellation names it
        /// alone.
        attempt: u64,
        /// Which credential this attempt checks. A generation that names none
        /// asks for the password, the only check older generations make.
        #[serde(default)]
        credential: SessionCredential,
    },
    /// Must match current prompt serial; info/error messages also require an empty response to ack.
    RespondSession {
        attempt: u64,
        prompt: u64,
        response: SessionResponse,
    },
    /// Abandons the PAM attempt while keeping the session locked: late module success is
    /// immediately invalidated, but the PAM child still unwinds its failure accounting/delays and
    /// blocks new attempts for that credential until exit to prevent parallel guessing.
    CancelSessionAuthentication {
        attempt: u64,
    },
}
/// Closed set of client requests sent over the broker-owned shell object; new client asks belong
/// here rather than as new `DesktopAction` capabilities.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "request", rename_all = "snake_case", deny_unknown_fields)]
pub enum WindowRequest {
    /// Ping this window's client once. The answer retains this token and the
    /// original canonical window/connection; it says nothing about redraws.
    Probe { token: u64 },
    /// Deliberately terminate only the native socket peer of this still-live
    /// window and connection. Never a launch group or an X server.
    ForceQuit { client_connection: u64 },
    /// Advisory close request: a client may ignore it or show an unsaved-work dialog; the broker
    /// never forcefully withdraws the window.
    Close,
    /// Tell the client the user picked one of the entries it contributed to
    /// this window's menu, by the tag it declared that entry under.
    ActivateMenuEntry { tag: u32 },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktop_actions_intents_tokens_persistent_writes_and_activation_bounds() {
        let intent = DesktopIntentId::allocate();
        let with_intent = DesktopAction::WithDesktopIntent {
            intent,
            operation: Box::new(DesktopAction::SendDesktopServiceEvent {
                request: 17,
                body: vec![1, 2],
            }),
        };
        assert_eq!(
            serde_json::from_value::<DesktopAction>(serde_json::to_value(&with_intent).unwrap())
                .unwrap(),
            with_intent
        );
        for opt in [None, Some(intent)] {
            let ev = DesktopEvent::DesktopIntentRetained {
                request: 17,
                intent: opt,
            };
            assert_eq!(
                serde_json::from_value::<DesktopEvent>(serde_json::to_value(&ev).unwrap()).unwrap(),
                ev
            );
        }
        for invalid in [
            String::new(),
            "0".repeat(32),
            "a".repeat(31),
            "a".repeat(33),
            "A".repeat(32),
            "g".repeat(32),
        ] {
            assert!(serde_json::from_value::<DesktopIntentId>(serde_json::json!(invalid)).is_err());
        }
        assert!(!format!("{intent:?}").contains(intent.as_str()));
        assert!(serde_json::from_value::<DesktopAction>(
            serde_json::json!({"action":"retain_desktop_intent","request":17,"deadline":999})
        )
        .is_err());

        let target = ActivationTokenTarget::Process {
            pid: 42,
            start_ticks: 1234,
        };
        let req_tok = DesktopAction::RequestActivationToken {
            request: 17,
            target,
        };
        assert_eq!(
            serde_json::from_value::<DesktopAction>(serde_json::to_value(&req_tok).unwrap())
                .unwrap(),
            req_tok
        );
        for token in [None, Some("opaque-test-proof".into())] {
            let ev = DesktopEvent::ActivationTokenReady {
                request: 17,
                target,
                token,
            };
            assert_eq!(
                serde_json::from_value::<DesktopEvent>(serde_json::to_value(&ev).unwrap()).unwrap(),
                ev
            );
        }
        assert!(serde_json::from_value::<ActivationTokenTarget>(serde_json::json!({"target":"process","pid":42,"start_ticks":1234,"application_id":"other"})).is_err());
        assert!(serde_json::from_value::<ActivationTokenTarget>(
            serde_json::json!({"target":"process","pid":42})
        )
        .is_err());

        let (first, second) = (PersistentWriteId::allocate(), PersistentWriteId::allocate());
        assert_ne!(first, second);
        let save = DesktopAction::SavePersistentState {
            request: Some(first),
        };
        let save_val = serde_json::to_value(&save).unwrap();
        assert_eq!(save_val["request"], first.as_str());
        assert_eq!(
            serde_json::from_value::<DesktopAction>(save_val).unwrap(),
            save
        );
        let saved_ev = DesktopEvent::PersistentStateSaved {
            request: Some(first),
            state: serde_json::json!({"unchanged":true}),
            error: None,
        };
        let DesktopEvent::PersistentStateSaved { request, error, .. } =
            serde_json::from_value::<DesktopEvent>(serde_json::to_value(&saved_ev).unwrap())
                .unwrap()
        else {
            panic!("lost event");
        };
        assert_eq!((request, error), (Some(first), None));
        for invalid in [
            String::new(),
            "0".repeat(32),
            "a".repeat(31),
            "a".repeat(33),
            "A".repeat(32),
            "é".repeat(16),
            "\n".repeat(32),
        ] {
            assert!(serde_json::from_value::<DesktopAction>(
                serde_json::json!({"action":"save_persistent_state","request":invalid})
            )
            .is_err());
        }

        let untagged = serde_json::json!({"action":"save_persistent_state"});
        let decoded = serde_json::from_value::<DesktopAction>(untagged.clone()).unwrap();
        assert_eq!(
            decoded,
            DesktopAction::SavePersistentState { request: None }
        );
        assert_eq!(serde_json::to_value(decoded).unwrap(), untagged);
        let untagged_ev = serde_json::to_value(DesktopEvent::PersistentStateSaved {
            request: None,
            state: serde_json::json!({"choice":"saved"}),
            error: Some("Preferences could not be saved.".to_owned()),
        })
        .unwrap();
        assert!(untagged_ev.get("request").is_none());
        assert!(matches!(
            serde_json::from_value::<DesktopEvent>(untagged_ev).unwrap(),
            DesktopEvent::PersistentStateSaved { request: None, .. }
        ));

        for target in [
            LaunchActivationTarget::RegisteredApplication,
            LaunchActivationTarget::SystemSelectedApplication,
            LaunchActivationTarget::ApplicationId {
                app_id: "org.example.Editor".into(),
            },
        ] {
            validate_launch_activation_target(&target).unwrap();
        }
        for app_id in [
            String::new(),
            "org.example.\nEditor".into(),
            "x".repeat(MAX_CLIENT_APP_ID_BYTES + 1),
        ] {
            assert!(
                validate_launch_activation_target(&LaunchActivationTarget::ApplicationId {
                    app_id
                })
                .is_err()
            );
        }
        for src in [
            LaunchActivationSource::Desktop,
            LaunchActivationSource::Background,
            LaunchActivationSource::DesktopServiceRequest { request: 7 },
            LaunchActivationSource::DesktopServiceRequestWithToken {
                request: 7,
                token: "opaque-capability".into(),
            },
        ] {
            validate_launch_activation_source(&src).unwrap();
        }
        assert!(validate_launch_activation_source(
            &LaunchActivationSource::DesktopServiceRequest { request: 0 }
        )
        .is_err());
        for (request, token) in [
            (0, "token".into()),
            (7, String::new()),
            (7, "x".repeat(513)),
            (7, "bad\ntoken".into()),
        ] {
            assert!(validate_launch_activation_source(
                &LaunchActivationSource::DesktopServiceRequestWithToken { request, token }
            )
            .is_err());
        }
    }
}
