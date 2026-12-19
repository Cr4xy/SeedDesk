//! Source-aware SDR color-management server, published after renderer preparation.
//!
//! Wire authority: wayland-protocols 0.32.13 color-management-v1.xml (v3),
//! byte-identical to upstream wayland-protocols 1.49, and its normative appendix:
//! https://gitlab.freedesktop.org/wayland/wayland-protocols/-/blob/1.49/staging/color-management/appendix.md
//! CompoundPower24 means the restricted IEC piecewise curve, never gamma 2.2.
//!
//! Integration must prepare every nominal output record BEFORE adopting it,
//! supply it for every live output, and publish only once source-aware FP16
//! composition is guaranteed. Temporary renderer failure cannot revoke ready
//! descriptions. Compare committed revisions during the normal synchronized
//! surface traversal to invalidate content/effect/held caches on color-only
//! commits; do not manufacture buffer arrivals. Call flush_pending after each
//! display dispatch, before flushing clients (see its backend lifetime contract). Unset means the parent's nominal
//! assumed-sRGB/Perceptual default. Calibration/tint is never nominal encoding.
use seeddesk_core::color::{SdrImageDescription, SdrPrimaries, SdrTransfer};
pub use smithay::reexports::wayland_protocols::wp::color_management::v1::server as protocol;
use smithay::{
    output::Output,
    reexports::{
        wayland_protocols::wp::color_management::v1::server::{
            wp_color_management_output_v1::{self as output, WpColorManagementOutputV1},
            wp_color_management_surface_feedback_v1::{
                self as feedback, WpColorManagementSurfaceFeedbackV1,
            },
            wp_color_management_surface_v1::{self as surface, WpColorManagementSurfaceV1},
            wp_color_manager_v1::{self as manager, WpColorManagerV1},
            wp_image_description_creator_icc_v1::WpImageDescriptionCreatorIccV1,
            wp_image_description_creator_params_v1::{
                self as params, WpImageDescriptionCreatorParamsV1,
            },
            wp_image_description_info_v1::WpImageDescriptionInfoV1,
            wp_image_description_reference_v1::{self as reference, WpImageDescriptionReferenceV1},
            wp_image_description_v1::{self as image, WpImageDescriptionV1},
        },
        wayland_server::{
            backend::GlobalId,
            protocol::{wl_output::WlOutput, wl_surface::WlSurface},
            Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, WEnum,
            Weak as ResourceWeak,
        },
    },
    utils::SealedFile,
    wayland::compositor::{self, Cacheable},
};
use std::{
    fs::File,
    io,
    os::fd::{AsFd, AsRawFd},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, Weak,
    },
};

// Do not cap object counts with no_memory: abandoned params have no destroy request and local proxy
// drops are unobservable.
fn no_memory(client: &Client, dh: &DisplayHandle, message: &str) {
    // Client::kill immediately destroys system-backend resources, including
    // newly-created children whose userdata the dispatcher has yet to install.
    // Post wl_display.no_memory instead: libwayland delivers the wire error and
    // retires the connection safely after the creation callback has returned.
    let backend = dh.backend_handle();
    let interface =
        <::wayland_client::protocol::wl_display::WlDisplay as ::wayland_client::Proxy>::interface();
    if let Ok(display) = backend.object_for_protocol_id(client.id(), interface, 1) {
        backend.post_error(display, 1, std::ffi::CString::new(message).unwrap());
    }
}

/// Immutable shared authority for rendering and information. No imported tags,
/// calibration curves, profile provenance, or temperature adjustment live here.
#[derive(Debug)]
pub struct ImageDescriptionRecord {
    identity: u32,
    description: SdrImageDescription,
    icc: File,
    icc_size: u32,
    parametric: Option<ParametricInformation>,
}
impl ImageDescriptionRecord {
    pub fn identity(&self) -> u64 {
        u64::from(self.identity)
    }
    pub fn description(&self) -> &SdrImageDescription {
        &self.description
    }
    fn open_icc(&self) -> io::Result<File> {
        // Unlike dup, reopening gives each response its OWN file offset. The
        // sealed backing cannot change, and RDONLY is an actual access mode.
        // descriptor-path: in-process the broker reopens its own sealed profile for a separate
        // offset
        File::open(format!("/proc/self/fd/{}", self.icc.as_raw_fd()))
    }
    fn parametric(&self, version: u32) -> Option<&ParametricInformation> {
        self.parametric
            .as_ref()
            .filter(|info| version >= 2 || info.transfer == manager::TransferFunction::Gamma22)
    }
}

/// Values are prepared once. Request dispatch only selects the version-correct
/// representation and writes events; it does not derive profile information.
#[derive(Debug)]
struct ParametricInformation {
    primaries: manager::Primaries,
    transfer: manager::TransferFunction,
    coordinates: [i32; 8],
}
impl ParametricInformation {
    fn prepare(description: &SdrImageDescription) -> Option<Self> {
        let SdrImageDescription::Named {
            primaries,
            transfer,
        } = description
        else {
            return None;
        };
        let primaries = match primaries {
            SdrPrimaries::Srgb => manager::Primaries::Srgb,
            SdrPrimaries::DisplayP3 => manager::Primaries::DisplayP3,
        };
        let transfer = match transfer {
            SdrTransfer::Gamma22 => manager::TransferFunction::Gamma22,
            SdrTransfer::CompoundPower24 => manager::TransferFunction::CompoundPower24,
        };
        Some(Self {
            primaries,
            transfer,
            coordinates: coordinates(primaries),
        })
    }
}

/// Constructing state allocates no global. Four bounded named records remain
/// resident; historical monitor records have only weak dedup entries, pruned on
/// preparation. Live output/surface/protocol objects own their immutable records.
#[derive(Debug)]
pub struct ColorManagementState {
    named: Vec<Arc<ImageDescriptionRecord>>,
    records: Vec<Weak<ImageDescriptionRecord>>,
    next_identity: u64,
    outputs: Vec<ResourceWeak<WpColorManagementOutputV1>>,
    pending_information: Vec<(WpImageDescriptionInfoV1, Arc<ImageDescriptionRecord>)>,
}
impl ColorManagementState {
    pub fn new() -> io::Result<Self> {
        let mut state = Self {
            named: Vec::new(),
            records: Vec::new(),
            next_identity: 1,
            outputs: Vec::new(),
            pending_information: Vec::new(),
        };
        for primaries in [SdrPrimaries::Srgb, SdrPrimaries::DisplayP3] {
            for transfer in [SdrTransfer::CompoundPower24, SdrTransfer::Gamma22] {
                let record =
                    state.prepare_description(SdrImageDescription::named(primaries, transfer))?;
                state.named.push(record);
            }
        }
        Ok(state)
    }
    pub fn preferred(&self) -> Arc<ImageDescriptionRecord> {
        self.named[0].clone()
    }
    /// Call before output adoption/publication, never as a fallback in a getter.
    /// Rejection leaves the previous nominal output record valid and unchanged.
    pub fn prepare_description(
        &mut self,
        description: SdrImageDescription,
    ) -> io::Result<Arc<ImageDescriptionRecord>> {
        self.records.retain(|r| r.strong_count() != 0);
        if let Some(record) = self
            .records
            .iter()
            .filter_map(Weak::upgrade)
            .find(|r| r.description == description)
        {
            return Ok(record);
        }
        // Conservatively exhaust the v1 namespace rather than recycle ANY id.
        let identity = u32::try_from(self.next_identity)
            .map_err(|_| io::Error::other("Image description identities exhausted"))?;
        let generated = description.generated_icc().map_err(io::Error::other)?;
        let backing = SealedFile::with_data(c"seeddesk-nominal-icc", generated.as_bytes())?;
        // descriptor-path: in-process the broker reopens its own sealed profile read-only
        let icc = File::open(format!("/proc/self/fd/{}", backing.as_raw_fd()))?;
        let record = Arc::new(ImageDescriptionRecord {
            identity,
            parametric: ParametricInformation::prepare(&description),
            description,
            icc,
            icc_size: generated.as_bytes().len() as u32,
        });
        self.next_identity += 1;
        self.records.push(Arc::downgrade(&record));
        Ok(record)
    }
    /// Explicit integration step. No production caller exists until the parent
    /// proves the entire source-aware composition path and adopts exact records.
    pub fn publish<D: ColorManagementHandler + 'static>(dh: &DisplayHandle) -> GlobalId {
        dh.create_global::<D, WpColorManagerV1, _>(3, ())
    }
    /// Call AFTER dispatch_clients and BEFORE flush_clients: wayland-backend 0.3.17 installs child
    /// userdata after the creating callback returns, so sending info.done inside it frees userdata
    /// prematurely.
    pub fn flush_pending(&mut self) {
        for (information, _record) in std::mem::take(&mut self.pending_information) {
            if information.is_alive() && information.client().is_some() {
                information.done();
            }
        }
    }
    /// Notify ALL color objects associated with the same underlying output,
    /// then send one version-guarded done per still-live wl_output resource.
    /// Pass any retained wl_output of that output (even one client destroyed).
    pub fn notify_output_changed(&mut self, wl_output: &WlOutput) {
        let Some(changed) = Output::from_resource(wl_output) else {
            return;
        };
        self.notify_output_encoding_changed(&changed);
    }
    /// The broker need not retain a client's wl_output object to notify its
    /// still-live color extension; underlying native output identity suffices.
    pub fn notify_output_encoding_changed(&mut self, changed: &Output) {
        let mut done = Vec::<WlOutput>::new();
        self.outputs.retain(|r| {
            let Ok(resource) = r.upgrade() else {
                return false;
            };
            let data = resource.data::<OutputData>().unwrap();
            if data.lifetime.as_ref().is_some_and(|l| l.is_live())
                && Output::from_resource(&data.output).as_ref() == Some(changed)
            {
                resource.image_description_changed();
                if data.output.is_alive()
                    && data.output.version() >= 2
                    && !done.contains(&data.output)
                {
                    done.push(data.output.clone());
                }
            }
            true
        });
        for output in done {
            output.done();
        }
    }
}

/// None means ONLY removed/inert. Every live output, including unknown hardware,
/// must resolve to its already prepared exact nominal record. The retained
/// wl_output's data is usable after the client destroys that wl_output object.
pub trait ColorManagementHandler:
    GlobalDispatch<WpColorManagerV1, ()>
    + Dispatch<WpColorManagerV1, ()>
    + Dispatch<WpColorManagementOutputV1, OutputData>
    + Dispatch<WpColorManagementSurfaceV1, SurfaceData>
    + Dispatch<WpColorManagementSurfaceFeedbackV1, SurfaceData>
    + Dispatch<WpImageDescriptionCreatorParamsV1, ParamsData>
    + Dispatch<WpImageDescriptionV1, ImageData>
    + Dispatch<WpImageDescriptionInfoV1, ()>
    + Dispatch<WpImageDescriptionCreatorIccV1, ()>
    + Dispatch<WpImageDescriptionReferenceV1, ReferenceData>
{
    fn color_management_state(&mut self) -> &mut ColorManagementState;
    /// Resolve the exact native global to which this wl_output was bound,
    /// including old still-live objects after that global has been removed.
    fn output_color_lifetime(&self, output: &WlOutput) -> Option<Arc<OutputColorLifetime>>;
    fn output_image_description(&self, output: &WlOutput) -> Option<Arc<ImageDescriptionRecord>>;
}
#[derive(Debug)]
pub struct OutputData {
    output: WlOutput,
    lifetime: Option<Arc<OutputColorLifetime>>,
}
/// A native output GLOBAL incarnation. Client-side wl_output destruction does
/// not retire it; removing that global does, permanently, even if the broker
/// later publishes the same Smithay Output again.
#[derive(Debug)]
pub struct OutputColorLifetime(AtomicBool);
impl OutputColorLifetime {
    pub fn new() -> Arc<Self> {
        Arc::new(Self(AtomicBool::new(true)))
    }
    pub fn is_live(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
    pub fn retire(&self) {
        self.0.store(false, Ordering::Relaxed);
    }
}
#[derive(Debug)]
pub struct SurfaceData {
    surface: ResourceWeak<WlSurface>,
}
#[derive(Debug)]
pub struct ImageData {
    record: Option<Arc<ImageDescriptionRecord>>,
    information: bool,
    parametric_only: bool,
}
/// For later protocols which create immutable image-description references.
/// Permission belongs to the reference/object, never to the deduplicated record.
#[derive(Debug)]
pub struct ReferenceData {
    pub record: Arc<ImageDescriptionRecord>,
    pub information: bool,
}
#[derive(Debug, Default)]
struct Parameters {
    primaries: Option<SdrPrimaries>,
    transfer: Option<SdrTransfer>,
    max_cll: Option<u32>,
    max_fall: Option<u32>,
}
#[derive(Debug)]
pub struct ParamsData {
    parameters: Mutex<Parameters>,
}
#[derive(Debug, Default)]
struct SurfaceAttachment(AtomicBool);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenderingIntent {
    Perceptual,
}
#[derive(Debug, Clone, Default)]
pub struct CommittedSurfaceColor {
    pub description: Option<Arc<ImageDescriptionRecord>>,
    pub intent: Option<RenderingIntent>,
    pub revision: u64,
}
/// Pending None = unchanged; Some(None) = explicit unset. Cacheable carries these
/// updates through synchronized subsurface transactions without early application.
#[derive(Debug, Default)]
pub struct SurfaceColorState {
    update: Option<Option<Arc<ImageDescriptionRecord>>>,
    current: CommittedSurfaceColor,
}
impl Cacheable for SurfaceColorState {
    fn commit(&mut self, _: &DisplayHandle) -> Self {
        Self {
            update: self.update.take(),
            current: CommittedSurfaceColor::default(),
        }
    }
    fn merge_into(self, into: &mut Self, _: &DisplayHandle) {
        if let Some(update) = self.update {
            let old = into.current.description.as_ref().map(|r| r.identity);
            let new = update.as_ref().map(|r| r.identity);
            if old != new {
                into.current.revision = into
                    .current
                    .revision
                    .checked_add(1)
                    .expect("Surface color revision exhausted");
            }
            into.current.intent = update.as_ref().map(|_| RenderingIntent::Perceptual);
            into.current.description = update.clone();
            // Also retain the latest delta when merging two cached transactions.
            into.update = Some(update);
        }
    }
}
pub fn committed_surface_color(surface: &WlSurface) -> CommittedSurfaceColor {
    compositor::with_states(surface, committed_surface_color_from_states)
}
/// Read within a native tree traversal, which already holds the surface lock.
pub fn committed_surface_color_from_states(
    states: &compositor::SurfaceData,
) -> CommittedSurfaceColor {
    states
        .cached_state
        .get::<SurfaceColorState>()
        .current()
        .current
        .clone()
}
fn pending(surface: &WlSurface, description: Option<Arc<ImageDescriptionRecord>>) {
    compositor::with_states(surface, |states| {
        states
            .cached_state
            .get::<SurfaceColorState>()
            .pending()
            .update = Some(description)
    });
}
#[cfg(test)]
pub fn set_pending_surface_color(
    surface: &WlSurface,
    description: Option<Arc<ImageDescriptionRecord>>,
) {
    pending(surface, description);
}
fn send_ready(resource: &WpImageDescriptionV1, record: &ImageDescriptionRecord) {
    if resource.version() >= 2 {
        resource.ready2(0, record.identity);
    } else {
        resource.ready(record.identity);
    }
}
fn new_image<D: ColorManagementHandler + 'static>(
    init: &mut DataInit<'_, D>,
    id: New<WpImageDescriptionV1>,
    record: Option<Arc<ImageDescriptionRecord>>,
    information: bool,
    parametric_only: bool,
) {
    let object = init.init(
        id,
        ImageData {
            record,
            information,
            parametric_only,
        },
    );
    let data = object.data::<ImageData>().unwrap();
    match &data.record {
        None => object.failed(image::Cause::NoOutput, "The output was removed".into()),
        Some(record) if parametric_only && record.parametric(object.version()).is_none() => object
            .failed(
                image::Cause::LowVersion,
                "Exact parametric encoding needs version 2".into(),
            ),
        Some(record) => send_ready(&object, record),
    }
}
impl<D: ColorManagementHandler + 'static> GlobalDispatch<WpColorManagerV1, (), D>
    for ColorManagementState
{
    fn bind(
        _: &mut D,
        _: &DisplayHandle,
        _: &Client,
        resource: New<WpColorManagerV1>,
        _: &(),
        init: &mut DataInit<'_, D>,
    ) {
        let manager = init.init(resource, ());
        manager.supported_intent(manager::RenderIntent::Perceptual);
        manager.supported_feature(manager::Feature::Parametric);
        manager.supported_tf_named(manager::TransferFunction::Gamma22);
        // Advertise legacy v1 Srgb (requested by Chromium) alongside v2 CompoundPower24 and
        // normalize to IEC piecewise; v1 output info still uses exact ICC.
        manager.supported_tf_named(manager::TransferFunction::Srgb);
        if manager.version() >= 2 {
            manager.supported_tf_named(manager::TransferFunction::CompoundPower24);
        }
        manager.supported_primaries_named(manager::Primaries::Srgb);
        manager.supported_primaries_named(manager::Primaries::DisplayP3);
        manager.done();
    }
}
impl<D: ColorManagementHandler + 'static> Dispatch<WpColorManagerV1, (), D>
    for ColorManagementState
{
    fn request(
        state: &mut D,
        _: &Client,
        object: &WpColorManagerV1,
        request: manager::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, D>,
    ) {
        match request {
            manager::Request::Destroy => (),
            manager::Request::GetOutput { id, output } => {
                let lifetime = state.output_color_lifetime(&output);
                let obj = init.init(id, OutputData { output, lifetime });
                let outputs = &mut state.color_management_state().outputs;
                outputs.retain(|r| r.is_alive());
                outputs.push(obj.downgrade());
            }
            manager::Request::GetSurface { id, surface } => {
                let duplicate = compositor::with_states(&surface, |s| {
                    s.data_map
                        .insert_if_missing_threadsafe(SurfaceAttachment::default);
                    s.data_map
                        .get::<SurfaceAttachment>()
                        .unwrap()
                        .0
                        .swap(true, Ordering::Relaxed)
                });
                init.init(
                    id,
                    SurfaceData {
                        surface: surface.downgrade(),
                    },
                );
                if duplicate {
                    object.post_error(
                        manager::Error::SurfaceExists,
                        "Surface already has a color-management object",
                    );
                }
            }
            manager::Request::GetSurfaceFeedback { id, surface } => {
                // Canonical sRGB preferred is fixed policy, independent of output.
                let feedback = init.init(
                    id,
                    SurfaceData {
                        surface: surface.downgrade(),
                    },
                );
                let id = state.color_management_state().preferred().identity;
                if feedback.version() >= 2 {
                    feedback.preferred_changed2(0, id);
                } else {
                    feedback.preferred_changed(id);
                }
            }
            manager::Request::CreateParametricCreator { obj } => {
                init.init(
                    obj,
                    ParamsData {
                        parameters: Mutex::new(Parameters::default()),
                    },
                );
            }
            manager::Request::GetImageDescription {
                image_description,
                reference,
            } => {
                let data = reference
                    .data::<ReferenceData>()
                    .expect("References are server-owned");
                new_image(
                    init,
                    image_description,
                    Some(data.record.clone()),
                    data.information,
                    false,
                );
            }
            // Initialize the rejected new id by posting its parent protocol error.
            manager::Request::CreateIccCreator { obj } => {
                init.init(obj, ());
                object.post_error(
                    manager::Error::UnsupportedFeature,
                    "Incoming ICC profiles are not supported",
                );
            }
            manager::Request::CreateWindowsScrgb { image_description }
            | manager::Request::CreateWindowsBt2100 { image_description } => {
                init.init(
                    image_description,
                    ImageData {
                        record: None,
                        information: false,
                        parametric_only: false,
                    },
                );
                object.post_error(
                    manager::Error::UnsupportedFeature,
                    "HDR encodings are not supported",
                );
            }
            _ => unreachable!(),
        }
    }
}
impl<D: ColorManagementHandler + 'static> Dispatch<WpColorManagementOutputV1, OutputData, D>
    for ColorManagementState
{
    fn request(
        state: &mut D,
        _: &Client,
        _: &WpColorManagementOutputV1,
        request: output::Request,
        data: &OutputData,
        _: &DisplayHandle,
        init: &mut DataInit<'_, D>,
    ) {
        match request {
            output::Request::Destroy => (),
            output::Request::GetImageDescription { image_description } => new_image(
                init,
                image_description,
                data.lifetime
                    .as_ref()
                    .filter(|l| l.is_live())
                    .and_then(|_| state.output_image_description(&data.output)),
                true,
                false,
            ),
            _ => unreachable!(),
        }
    }
}
impl<D: ColorManagementHandler + 'static> Dispatch<WpColorManagementSurfaceV1, SurfaceData, D>
    for ColorManagementState
{
    fn request(
        _: &mut D,
        _: &Client,
        object: &WpColorManagementSurfaceV1,
        request: surface::Request,
        data: &SurfaceData,
        _: &DisplayHandle,
        _: &mut DataInit<'_, D>,
    ) {
        let surface = data.surface.upgrade().ok();
        if matches!(request, surface::Request::Destroy) {
            if let Some(surface) = surface {
                compositor::with_states(&surface, |s| {
                    s.data_map
                        .get::<SurfaceAttachment>()
                        .unwrap()
                        .0
                        .store(false, Ordering::Relaxed)
                });
                pending(&surface, None);
            }
            return;
        }
        let Some(surface) = surface else {
            object.post_error(surface::Error::Inert, "The surface was destroyed");
            return;
        };
        match request {
            surface::Request::SetImageDescription {
                image_description,
                render_intent,
            } => {
                let data = image_description.data::<ImageData>().unwrap();
                let Some(record) = &data.record else {
                    object.post_error(
                        surface::Error::ImageDescription,
                        "Image description is not ready",
                    );
                    return;
                };
                if data.parametric_only && record.parametric(image_description.version()).is_none()
                {
                    object.post_error(
                        surface::Error::ImageDescription,
                        "Image description is not ready",
                    );
                    return;
                }
                if render_intent != WEnum::Value(manager::RenderIntent::Perceptual) {
                    object.post_error(
                        surface::Error::RenderIntent,
                        "Rendering intent is not supported",
                    );
                    return;
                }
                pending(&surface, Some(record.clone()));
            }
            surface::Request::UnsetImageDescription => pending(&surface, None),
            _ => unreachable!(),
        }
    }
}
impl<D: ColorManagementHandler + 'static>
    Dispatch<WpColorManagementSurfaceFeedbackV1, SurfaceData, D> for ColorManagementState
{
    fn request(
        state: &mut D,
        _: &Client,
        object: &WpColorManagementSurfaceFeedbackV1,
        request: feedback::Request,
        data: &SurfaceData,
        _: &DisplayHandle,
        init: &mut DataInit<'_, D>,
    ) {
        if matches!(request, feedback::Request::Destroy) {
            return;
        }
        if data.surface.upgrade().is_err() {
            // New ids must be accounted for even on a fatal protocol error.
            match request {
                feedback::Request::GetPreferred { image_description }
                | feedback::Request::GetPreferredParametric { image_description } => {
                    init.init(
                        image_description,
                        ImageData {
                            record: None,
                            information: false,
                            parametric_only: false,
                        },
                    );
                    object.post_error(feedback::Error::Inert, "The surface was destroyed");
                }
                _ => unreachable!(),
            }
            return;
        }
        let record = state.color_management_state().preferred();
        match request {
            feedback::Request::GetPreferred { image_description } => {
                new_image(init, image_description, Some(record), true, false)
            }
            feedback::Request::GetPreferredParametric { image_description } => {
                new_image(init, image_description, Some(record), true, true)
            }
            _ => unreachable!(),
        }
    }
}
impl<D: ColorManagementHandler + 'static> Dispatch<WpImageDescriptionCreatorParamsV1, ParamsData, D>
    for ColorManagementState
{
    fn request(
        state: &mut D,
        _: &Client,
        object: &WpImageDescriptionCreatorParamsV1,
        request: params::Request,
        data: &ParamsData,
        _: &DisplayHandle,
        init: &mut DataInit<'_, D>,
    ) {
        let mut p = data.parameters.lock().unwrap();
        match request {
            params::Request::SetTfNamed { tf } => {
                if p.transfer.is_some() {
                    object.post_error(params::Error::AlreadySet, "Transfer function already set");
                    return;
                }
                p.transfer = match tf {
                    WEnum::Value(manager::TransferFunction::Srgb) => {
                        Some(SdrTransfer::CompoundPower24)
                    }
                    WEnum::Value(manager::TransferFunction::Gamma22) => Some(SdrTransfer::Gamma22),
                    WEnum::Value(manager::TransferFunction::CompoundPower24)
                        if object.version() >= 2 =>
                    {
                        Some(SdrTransfer::CompoundPower24)
                    }
                    _ => {
                        object.post_error(
                            params::Error::InvalidTf,
                            "Transfer function was not advertised",
                        );
                        return;
                    }
                };
            }
            params::Request::SetPrimariesNamed { primaries } => {
                if p.primaries.is_some() {
                    object.post_error(params::Error::AlreadySet, "Primaries already set");
                    return;
                }
                p.primaries = match primaries {
                    WEnum::Value(manager::Primaries::Srgb) => Some(SdrPrimaries::Srgb),
                    WEnum::Value(manager::Primaries::DisplayP3) => Some(SdrPrimaries::DisplayP3),
                    _ => {
                        object.post_error(
                            params::Error::InvalidPrimariesNamed,
                            "Primaries were not advertised",
                        );
                        return;
                    }
                };
            }
            params::Request::Create { image_description } => {
                let (Some(primaries), Some(transfer)) = (p.primaries, p.transfer) else {
                    init.init(
                        image_description,
                        ImageData {
                            record: None,
                            information: false,
                            parametric_only: false,
                        },
                    );
                    object.post_error(
                        params::Error::IncompleteSet,
                        "Primaries and transfer function are required",
                    );
                    return;
                };
                if matches!((p.max_cll,p.max_fall),(Some(a),Some(b)) if b>a)
                    || (object.version() == 1
                        && [p.max_cll, p.max_fall]
                            .into_iter()
                            .flatten()
                            .any(|v| v == 0 || v > 80))
                {
                    init.init(
                        image_description,
                        ImageData {
                            record: None,
                            information: false,
                            parametric_only: false,
                        },
                    );
                    object.post_error(
                        params::Error::InvalidLuminance,
                        "Content luminance is outside the permitted range",
                    );
                    return;
                }
                let record = state
                    .color_management_state()
                    .named
                    .iter()
                    .find(|r| r.description == SdrImageDescription::named(primaries, transfer))
                    .unwrap()
                    .clone();
                let resource = init.init(
                    image_description,
                    ImageData {
                        record: if p.max_cll.is_some() || p.max_fall.is_some() {
                            None
                        } else {
                            Some(record.clone())
                        },
                        information: false,
                        parametric_only: false,
                    },
                );
                if p.max_cll.is_some() || p.max_fall.is_some() {
                    resource.failed(
                        image::Cause::Unsupported,
                        "Content luminance metadata is not supported".into(),
                    );
                } else {
                    send_ready(&resource, &record);
                }
            }
            params::Request::SetMaxCll { max_cll } => {
                if p.max_cll.replace(max_cll).is_some() {
                    object.post_error(
                        params::Error::AlreadySet,
                        "Maximum content light level already set",
                    );
                }
            }
            params::Request::SetMaxFall { max_fall } => {
                if p.max_fall.replace(max_fall).is_some() {
                    object.post_error(
                        params::Error::AlreadySet,
                        "Maximum frame-average light level already set",
                    );
                }
            }
            params::Request::SetTfPower { .. }
            | params::Request::SetPrimaries { .. }
            | params::Request::SetLuminances { .. }
            | params::Request::SetMasteringDisplayPrimaries { .. }
            | params::Request::SetMasteringLuminance { .. } => object.post_error(
                params::Error::UnsupportedFeature,
                "Parametric feature was not advertised",
            ),
            _ => unreachable!(),
        }
    }
}
impl<D: ColorManagementHandler + 'static> Dispatch<WpImageDescriptionV1, ImageData, D>
    for ColorManagementState
{
    fn request(
        state: &mut D,
        client: &Client,
        object: &WpImageDescriptionV1,
        request: image::Request,
        data: &ImageData,
        dh: &DisplayHandle,
        init: &mut DataInit<'_, D>,
    ) {
        match request {
            image::Request::Destroy => (),
            image::Request::GetInformation { information } => {
                let Some(record) = data
                    .record
                    .as_ref()
                    .filter(|r| !data.parametric_only || r.parametric(object.version()).is_some())
                else {
                    init.init(information, ());
                    object.post_error(image::Error::NotReady, "Image description is not ready");
                    return;
                };
                if !data.information {
                    init.init(information, ());
                    object.post_error(
                        image::Error::NoInformation,
                        "This image-description object does not allow information",
                    );
                    return;
                }
                let info = init.init(information, ());
                if let Some(parameters) = record.parametric(object.version()) {
                    let primaries = parameters.primaries;
                    let tf = parameters.transfer;
                    let [rx, ry, gx, gy, bx, by, wx, wy] = parameters.coordinates;
                    info.primaries(rx, ry, gx, gy, bx, by, wx, wy);
                    info.primaries_named(primaries);
                    info.tf_named(tf);
                    if tf == manager::TransferFunction::Gamma22 {
                        info.tf_power(22000);
                    }
                    info.luminances(2000, 80, 80);
                    info.target_primaries(rx, ry, gx, gy, bx, by, wx, wy);
                    info.target_luminance(2000, 80);
                } else {
                    match record.open_icc() {
                        Ok(file) => info.icc_file(file.as_fd(), record.icc_size),
                        Err(_) => {
                            no_memory(client, dh, "Could not open image-description information");
                            return;
                        }
                    }
                }
                state
                    .color_management_state()
                    .pending_information
                    .push((info, record.clone()));
            }
            _ => unreachable!(),
        }
    }
}
fn coordinates(primaries: manager::Primaries) -> [i32; 8] {
    match primaries {
        manager::Primaries::Srgb => [
            640000, 330000, 300000, 600000, 150000, 60000, 312700, 329000,
        ],
        manager::Primaries::DisplayP3 => [
            680000, 320000, 265000, 690000, 150000, 60000, 312700, 329000,
        ],
        _ => unreachable!(),
    }
}
impl<D> Dispatch<WpImageDescriptionCreatorIccV1, (), D> for ColorManagementState {
    fn request(
        _: &mut D,
        _: &Client,
        _: &WpImageDescriptionCreatorIccV1,
        _: <WpImageDescriptionCreatorIccV1 as Resource>::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, D>,
    ) {
        unreachable!("ICC creators are never admitted");
    }
}
impl<D> Dispatch<WpImageDescriptionInfoV1, (), D> for ColorManagementState {
    fn request(
        _: &mut D,
        _: &Client,
        _: &WpImageDescriptionInfoV1,
        _: <WpImageDescriptionInfoV1 as Resource>::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, D>,
    ) {
        unreachable!("Information objects have no requests");
    }
}
impl<D> Dispatch<WpImageDescriptionReferenceV1, ReferenceData, D> for ColorManagementState {
    fn request(
        _: &mut D,
        _: &Client,
        _: &WpImageDescriptionReferenceV1,
        request: reference::Request,
        _: &ReferenceData,
        _: &DisplayHandle,
        _: &mut DataInit<'_, D>,
    ) {
        match request {
            reference::Request::Destroy => (),
            _ => unreachable!(),
        }
    }
}

/// Apply in the integrating state, never to WaylandState until rendering is ready.
macro_rules! delegate_color_management {
    ($state:ty) => {
        smithay::reexports::wayland_server::delegate_global_dispatch!($state: [$crate::compositor::wayland_color_management::protocol::wp_color_manager_v1::WpColorManagerV1: ()] => $crate::compositor::wayland_color_management::ColorManagementState);
        smithay::reexports::wayland_server::delegate_dispatch!($state: [$crate::compositor::wayland_color_management::protocol::wp_color_manager_v1::WpColorManagerV1: ()] => $crate::compositor::wayland_color_management::ColorManagementState);
        smithay::reexports::wayland_server::delegate_dispatch!($state: [$crate::compositor::wayland_color_management::protocol::wp_color_management_output_v1::WpColorManagementOutputV1: $crate::compositor::wayland_color_management::OutputData] => $crate::compositor::wayland_color_management::ColorManagementState);
        smithay::reexports::wayland_server::delegate_dispatch!($state: [$crate::compositor::wayland_color_management::protocol::wp_color_management_surface_v1::WpColorManagementSurfaceV1: $crate::compositor::wayland_color_management::SurfaceData] => $crate::compositor::wayland_color_management::ColorManagementState);
        smithay::reexports::wayland_server::delegate_dispatch!($state: [$crate::compositor::wayland_color_management::protocol::wp_color_management_surface_feedback_v1::WpColorManagementSurfaceFeedbackV1: $crate::compositor::wayland_color_management::SurfaceData] => $crate::compositor::wayland_color_management::ColorManagementState);
        smithay::reexports::wayland_server::delegate_dispatch!($state: [$crate::compositor::wayland_color_management::protocol::wp_image_description_creator_params_v1::WpImageDescriptionCreatorParamsV1: $crate::compositor::wayland_color_management::ParamsData] => $crate::compositor::wayland_color_management::ColorManagementState);
        smithay::reexports::wayland_server::delegate_dispatch!($state: [$crate::compositor::wayland_color_management::protocol::wp_image_description_v1::WpImageDescriptionV1: $crate::compositor::wayland_color_management::ImageData] => $crate::compositor::wayland_color_management::ColorManagementState);
        smithay::reexports::wayland_server::delegate_dispatch!($state: [$crate::compositor::wayland_color_management::protocol::wp_image_description_info_v1::WpImageDescriptionInfoV1: ()] => $crate::compositor::wayland_color_management::ColorManagementState);
        smithay::reexports::wayland_server::delegate_dispatch!($state: [$crate::compositor::wayland_color_management::protocol::wp_image_description_creator_icc_v1::WpImageDescriptionCreatorIccV1: ()] => $crate::compositor::wayland_color_management::ColorManagementState);
        smithay::reexports::wayland_server::delegate_dispatch!($state: [$crate::compositor::wayland_color_management::protocol::wp_image_description_reference_v1::WpImageDescriptionReferenceV1: $crate::compositor::wayland_color_management::ReferenceData] => $crate::compositor::wayland_color_management::ColorManagementState);
    };
}
pub(crate) use delegate_color_management;

#[cfg(test)]
#[path = "color_management_tests.rs"]
mod tests;
