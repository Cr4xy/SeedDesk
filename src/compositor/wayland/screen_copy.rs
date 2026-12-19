//! `ext_image_copy_capture_manager_v1` with its capture sources, and
//! `zwlr_screencopy_manager_v1`: copying a display, part of one, or one
//! window into a program's own buffer — what `grim`, `wf-recorder`,
//! `wl-screenrec` and colour pickers are built on.
//!
//! The pixels are the ones an application capture through the portal gets:
//! the desktop's capture scene, without consent prompts or sharing
//! indicators, composed by the same renderer at the display's own scale.
//! Nothing is copied while an exclusive scene — the lock screen or a consent
//! prompt — stands; a copy asked for then waits until it is gone, and
//! locking stops every program copying. A copy finishes when the display it
//! comes from next refreshes, and one that asked to wait for new content
//! only when the display actually drew something new, so a recorder asking
//! again the moment it is answered is paced by the display rather than
//! spinning the broker.
//!
//! Copies go into the client's own `wl_shm` buffers in the four 32-bit
//! formats every such tool accepts. A program with no launch never sees
//! either global; one whose launch may not yet use [`DesktopTool::ScreenCopy`]
//! is told nothing about the buffer it needs until the person answers, and
//! one refused is told its copy failed.
use super::*;
use crate::desktop_protocol::{capture_device_size, DesktopCaptureCursorMode, DesktopTool};
use smithay::reexports::wayland_protocols::ext::{
    image_capture_source::v1::server::{
        ext_foreign_toplevel_image_capture_source_manager_v1::{
            self, ExtForeignToplevelImageCaptureSourceManagerV1,
        },
        ext_image_capture_source_v1::{self, ExtImageCaptureSourceV1},
        ext_output_image_capture_source_manager_v1::{self, ExtOutputImageCaptureSourceManagerV1},
    },
    image_copy_capture::v1::server::{
        ext_image_copy_capture_cursor_session_v1::{self, ExtImageCopyCaptureCursorSessionV1},
        ext_image_copy_capture_frame_v1::{self, ExtImageCopyCaptureFrameV1},
        ext_image_copy_capture_manager_v1::{self, ExtImageCopyCaptureManagerV1},
        ext_image_copy_capture_session_v1::{self, ExtImageCopyCaptureSessionV1},
    },
};
use smithay::reexports::wayland_protocols_wlr::screencopy::v1::server::{
    zwlr_screencopy_frame_v1::{self, ZwlrScreencopyFrameV1},
    zwlr_screencopy_manager_v1::{self, ZwlrScreencopyManagerV1},
};
use smithay::reexports::wayland_server::{backend::ObjectId, protocol::wl_shm, WEnum};
use std::sync::Mutex;
use wayland_desktop_tools::{desktop_tool_owner, ToolAccess};
use wayland_window_lists::ListedWindowData;

const EXT_SOURCE_MANAGER_VERSION: u32 = 1;
const EXT_COPY_MANAGER_VERSION: u32 = 1;
const WLR_SCREENCOPY_VERSION: u32 = 3;

/// The formats a copy may be written in, in the order offered.
const COPY_FORMATS: [wl_shm::Format; 4] = [
    wl_shm::Format::Xrgb8888,
    wl_shm::Format::Argb8888,
    wl_shm::Format::Xbgr8888,
    wl_shm::Format::Abgr8888,
];

/// What one capture source names. A window is named by its canonical
/// identity, so a source outlives nothing it names: a closed window copies
/// nothing more.
#[derive(Clone, Debug)]
pub(super) enum CopySource {
    Output(Output),
    Window(u64),
    Nothing,
}

#[derive(Debug)]
struct CopySession {
    resource: ExtImageCopyCaptureSessionV1,
    client: Client,
    source: CopySource,
    cursor: DesktopCaptureCursorMode,
    /// The launch may copy; until then no constraints are sent.
    allowed: bool,
    /// The buffer size the client was last told.
    size: Option<(i32, i32)>,
    /// Whether a frame was already delivered: only the first copy of a
    /// session is taken at once, later ones wait for new content.
    delivered: bool,
}

#[derive(Debug)]
struct WlrCopy {
    resource: ZwlrScreencopyFrameV1,
    client: Client,
    output: Output,
    /// The part of the output asked for, in logical desktop coordinates.
    region: Option<Rect>,
    cursor: DesktopCaptureCursorMode,
    allowed: bool,
    /// The buffer size the client was told.
    size: Option<(i32, i32)>,
}

#[derive(Clone, Debug)]
enum CopyReply {
    Ext {
        frame: ExtImageCopyCaptureFrameV1,
        session: ObjectId,
    },
    Wlr {
        frame: ZwlrScreencopyFrameV1,
        damage: bool,
    },
}

#[derive(Debug)]
struct PendingCopy {
    reply: CopyReply,
    client: Client,
    buffer: wl_buffer::WlBuffer,
    source: CopySource,
    region: Option<Rect>,
    cursor: DesktopCaptureCursorMode,
    /// Wait for the display to draw something new rather than its next
    /// refresh alone.
    wait_for_damage: bool,
}

#[derive(Debug, Default)]
pub(super) struct ScreenCopies {
    sessions: Vec<CopySession>,
    wlr: Vec<WlrCopy>,
    pending: Vec<PendingCopy>,
}

#[derive(Debug, Default)]
pub(super) struct CopyFrameData {
    session: Option<ObjectId>,
    state: Mutex<CopyFrameState>,
}

#[derive(Debug, Default)]
struct CopyFrameState {
    buffer: Option<wl_buffer::WlBuffer>,
    captured: bool,
}

/// Creates every screen-copy global, offered to launched connections only.
pub(super) fn create_screen_copy_globals(display_handle: &DisplayHandle) {
    display_handle.create_global::<WaylandState, ExtOutputImageCaptureSourceManagerV1, _>(
        EXT_SOURCE_MANAGER_VERSION,
        (),
    );
    display_handle.create_global::<WaylandState, ExtForeignToplevelImageCaptureSourceManagerV1, _>(
        EXT_SOURCE_MANAGER_VERSION,
        (),
    );
    display_handle.create_global::<WaylandState, ExtImageCopyCaptureManagerV1, _>(
        EXT_COPY_MANAGER_VERSION,
        (),
    );
    display_handle
        .create_global::<WaylandState, ZwlrScreencopyManagerV1, _>(WLR_SCREENCOPY_VERSION, ());
}

/// Writes top-down RGBA pixels into a client's shm buffer of the same size.
fn write_copy(buffer: &wl_buffer::WlBuffer, width: u32, height: u32, pixels: &[u8]) -> bool {
    smithay::wayland::shm::with_buffer_contents_mut(buffer, |pointer, length, data| {
        let (Ok(offset), Ok(stride), Ok(rows), Ok(columns)) = (
            usize::try_from(data.offset),
            usize::try_from(data.stride),
            usize::try_from(data.height),
            usize::try_from(data.width),
        ) else {
            return false;
        };
        if columns != width as usize
            || rows != height as usize
            || stride < columns * 4
            || pixels.len() < columns * rows * 4
            || offset
                .checked_add(stride.saturating_mul(rows))
                .is_none_or(|end| end > length)
        {
            return false;
        }
        let swap = matches!(
            data.format,
            wl_shm::Format::Xrgb8888 | wl_shm::Format::Argb8888
        );
        let opaque = matches!(
            data.format,
            wl_shm::Format::Xrgb8888 | wl_shm::Format::Xbgr8888
        );
        for row in 0..rows {
            // SAFETY: the pool is at least `offset + stride * rows` bytes
            // long, checked above, and each row is `columns * 4 <= stride`
            // bytes starting `stride` bytes after the previous one.
            let target = unsafe {
                std::slice::from_raw_parts_mut(pointer.add(offset + row * stride), columns * 4)
            };
            let source = &pixels[row * columns * 4..(row + 1) * columns * 4];
            for (into, from) in target
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(source.as_chunks::<4>().0)
            {
                *into = if swap {
                    [from[2], from[1], from[0], from[3]]
                } else {
                    *from
                };
                if opaque {
                    into[3] = 0xff;
                }
            }
        }
        true
    })
    .unwrap_or(false)
}

fn buffer_fits(buffer: &wl_buffer::WlBuffer, size: (i32, i32)) -> bool {
    smithay::wayland::shm::with_buffer_contents(buffer, |_, _, data| {
        data.width == size.0 && data.height == size.1 && COPY_FORMATS.contains(&data.format)
    })
    .unwrap_or(false)
}

fn presentation_time() -> (u32, u32, u32) {
    let now: Duration = crate::clock::behaviour_monotonic();
    let seconds = now.as_secs();
    ((seconds >> 32) as u32, seconds as u32, now.subsec_nanos())
}

impl WaylandState {
    /// The logical box and render scale a source copies now, or `None`
    /// when it names nothing the desktop shows.
    fn copy_extent(&self, source: &CopySource, region: Option<Rect>) -> Option<(Rect, u32)> {
        let (rectangle, index) = match source {
            CopySource::Output(output) => {
                let index = self
                    .desktop_output_globals
                    .iter()
                    .position(|global| global == output)?;
                (*self.desktop_outputs.get(index)?, index)
            }
            CopySource::Window(window) => {
                let record = self
                    .windows
                    .iter()
                    .find(|record| record.id == *window && record.shell.alive() && record.mapped)?;
                let index = output_for_window_index(record.rectangle, &self.desktop_outputs)?;
                (record.rectangle, index)
            }
            CopySource::Nothing => return None,
        };
        let scale = self
            .desktop_displays
            .get(index)
            .map_or(100, |display| display.scale_percent);
        let rectangle = match region {
            None => rectangle,
            Some(region) => {
                let x = region.x.max(rectangle.x);
                let y = region.y.max(rectangle.y);
                let right = region.right().min(rectangle.right());
                let bottom = region.bottom().min(rectangle.bottom());
                if right <= x || bottom <= y {
                    return None;
                }
                Rect {
                    x,
                    y,
                    width: right - x,
                    height: bottom - y,
                }
            }
        };
        Some((rectangle, scale))
    }

    fn copy_size(&self, source: &CopySource, region: Option<Rect>) -> Option<(i32, i32)> {
        self.copy_extent(source, region)
            .map(|(rectangle, scale)| capture_device_size(rectangle, scale))
    }

    fn send_session_constraints(&mut self, id: &ObjectId) {
        let Some(index) = self
            .screen_copies
            .sessions
            .iter()
            .position(|session| session.resource.id() == *id)
        else {
            return;
        };
        let size = self.copy_size(&self.screen_copies.sessions[index].source, None);
        let session = &mut self.screen_copies.sessions[index];
        let Some(size) = size else {
            session.resource.stopped();
            self.screen_copies.sessions.remove(index);
            return;
        };
        session.size = Some(size);
        session
            .resource
            .buffer_size(size.0.unsigned_abs(), size.1.unsigned_abs());
        for format in COPY_FORMATS {
            session.resource.shm_format(format);
        }
        session.resource.done();
    }

    fn send_wlr_buffer(&mut self, id: &ObjectId) {
        let Some(index) = self
            .screen_copies
            .wlr
            .iter()
            .position(|copy| copy.resource.id() == *id)
        else {
            return;
        };
        let copy = &self.screen_copies.wlr[index];
        let size = self.copy_size(&CopySource::Output(copy.output.clone()), copy.region);
        let copy = &mut self.screen_copies.wlr[index];
        let Some(size) = size else {
            copy.resource.failed();
            self.screen_copies.wlr.remove(index);
            return;
        };
        copy.size = Some(size);
        let (width, height) = (size.0.unsigned_abs(), size.1.unsigned_abs());
        copy.resource
            .buffer(wl_shm::Format::Xrgb8888, width, height, width * 4);
        if copy.resource.version() >= 3 {
            copy.resource.buffer_done();
        }
    }

    /// The person answered for one launch: its waiting sessions and copies
    /// are told the buffer they need, or that they are stopped.
    pub(super) fn screen_copies_decided(&mut self, instance: DesktopApplicationInstance) {
        let of_launch = |client: &Client| {
            desktop_tool_owner(client).is_some_and(|(owner, _)| owner.instance == instance)
        };
        let sessions = self
            .screen_copies
            .sessions
            .iter()
            .filter(|session| !session.allowed && of_launch(&session.client))
            .map(|session| (session.resource.id(), session.client.clone()))
            .collect::<Vec<_>>();
        for (id, client) in sessions {
            match self.desktop_tool_access(&client, DesktopTool::ScreenCopy) {
                ToolAccess::Allowed => {
                    if let Some(session) = self
                        .screen_copies
                        .sessions
                        .iter_mut()
                        .find(|session| session.resource.id() == id)
                    {
                        session.allowed = true;
                    }
                    self.send_session_constraints(&id);
                }
                ToolAccess::Waiting => {}
                ToolAccess::Refused => self.stop_copy_session(&id),
            }
        }
        let copies = self
            .screen_copies
            .wlr
            .iter()
            .filter(|copy| !copy.allowed && of_launch(&copy.client))
            .map(|copy| (copy.resource.id(), copy.client.clone()))
            .collect::<Vec<_>>();
        for (id, client) in copies {
            match self.desktop_tool_access(&client, DesktopTool::ScreenCopy) {
                ToolAccess::Allowed => {
                    if let Some(copy) = self
                        .screen_copies
                        .wlr
                        .iter_mut()
                        .find(|copy| copy.resource.id() == id)
                    {
                        copy.allowed = true;
                    }
                    self.send_wlr_buffer(&id);
                }
                ToolAccess::Waiting => {}
                ToolAccess::Refused => {
                    if let Some(index) = self
                        .screen_copies
                        .wlr
                        .iter()
                        .position(|copy| copy.resource.id() == id)
                    {
                        let copy = self.screen_copies.wlr.remove(index);
                        copy.resource.failed();
                    }
                }
            }
        }
    }

    fn stop_copy_session(&mut self, id: &ObjectId) {
        if let Some(index) = self
            .screen_copies
            .sessions
            .iter()
            .position(|session| session.resource.id() == *id)
        {
            let session = self.screen_copies.sessions.remove(index);
            session.resource.stopped();
        }
        let pending = std::mem::take(&mut self.screen_copies.pending);
        for copy in pending {
            match &copy.reply {
                CopyReply::Ext { frame, session } if session == id => {
                    frame.failed(ext_image_copy_capture_frame_v1::FailureReason::Stopped);
                }
                _ => self.screen_copies.pending.push(copy),
            }
        }
    }

    pub(super) fn fail_screen_copies_of(&mut self, client: &ClientId) {
        let sessions = self
            .screen_copies
            .sessions
            .iter()
            .filter(|session| session.client.id() == *client)
            .map(|session| session.resource.id())
            .collect::<Vec<_>>();
        for session in sessions {
            self.stop_copy_session(&session);
        }
        let copies = &mut self.screen_copies;
        copies.wlr.retain(|copy| {
            let keep = copy.client.id() != *client;
            if !keep {
                copy.resource.failed();
            }
            keep
        });
        copies.pending.retain(|copy| {
            let keep = copy.client.id() != *client;
            if !keep {
                if let CopyReply::Wlr { frame, .. } = &copy.reply {
                    frame.failed();
                }
            }
            keep
        });
    }

    /// Queues one copy with its buffer, to be made at its display's next
    /// refresh. A copy that need not wait for new content asks for that
    /// refresh, so it is not left waiting on a display with nothing to draw.
    fn queue_copy(&mut self, copy: PendingCopy) {
        if !copy.wait_for_damage {
            if let Some((rectangle, _)) = self.copy_extent(&copy.source, copy.region) {
                self.redraw_requested.region(rectangle);
            }
        }
        self.screen_copies.pending.push(copy);
    }

    fn pending_copy_output(&self, copy: &PendingCopy) -> Option<usize> {
        let (rectangle, _) = self.copy_extent(&copy.source, copy.region)?;
        output_for_window_index(rectangle, &self.desktop_outputs)
    }
}

impl Runtime {
    /// Makes every copy waiting on the display that just refreshed. `drew`
    /// says whether it drew something new, which a copy waiting for new
    /// content needs.
    pub(in crate::compositor) fn complete_screen_copies(&mut self, output: &Output, drew: bool) {
        if self.wayland.screen_copies.pending.is_empty()
            || self.wayland.desktop_appearance.scene_plane == ScenePlane::Exclusive
            || self.wayland.desktop_capture_scene_plane == ScenePlane::Exclusive
        {
            return;
        }
        let Some(index) = self
            .wayland
            .desktop_output_globals
            .iter()
            .position(|global| global == output)
        else {
            return;
        };
        let pending = std::mem::take(&mut self.wayland.screen_copies.pending);
        let mut waiting = Vec::new();
        for copy in pending {
            if !copy.buffer.is_alive() {
                continue;
            }
            match self.wayland.pending_copy_output(&copy) {
                Some(at) if at == index && (drew || !copy.wait_for_damage) => {
                    self.make_screen_copy(copy);
                }
                Some(_) => waiting.push(copy),
                None => fail_copy(&copy.reply),
            }
        }
        waiting.append(&mut self.wayland.screen_copies.pending);
        self.wayland.screen_copies.pending = waiting;
    }

    fn make_screen_copy(&mut self, copy: PendingCopy) {
        let Some((rectangle, scale)) = self.wayland.copy_extent(&copy.source, copy.region) else {
            fail_copy(&copy.reply);
            return;
        };
        let composed = match copy.source {
            CopySource::Window(window) => {
                self.compose_application_window_copy(window, rectangle, scale, copy.cursor)
            }
            _ => self.compose_application_region_copy(rectangle, scale, copy.cursor),
        };
        let composed = match composed {
            Ok(composed) => composed,
            Err(error) => {
                debug!(event = "screen_copy_failed", error = %format!("{error:#}"));
                fail_copy(&copy.reply);
                return;
            }
        };
        if !write_copy(
            &copy.buffer,
            composed.width,
            composed.height,
            &composed.pixels,
        ) {
            // The client's buffer no longer fits what it was told: a resized
            // window or a rescaled display. An ext session hears the new size.
            match &copy.reply {
                CopyReply::Ext { frame, session } => {
                    frame.failed(ext_image_copy_capture_frame_v1::FailureReason::BufferConstraints);
                    let session = session.clone();
                    self.wayland.send_session_constraints(&session);
                }
                CopyReply::Wlr { frame, .. } => frame.failed(),
            }
            return;
        }
        let (high, low, nanos) = presentation_time();
        let (width, height) = (composed.width, composed.height);
        match &copy.reply {
            CopyReply::Ext { frame, session } => {
                frame.transform(wl_output::Transform::Normal);
                frame.damage(0, 0, width as i32, height as i32);
                frame.presentation_time(high, low, nanos);
                frame.ready();
                if let Some(session) = self
                    .wayland
                    .screen_copies
                    .sessions
                    .iter_mut()
                    .find(|held| held.resource.id() == *session)
                {
                    session.delivered = true;
                }
            }
            CopyReply::Wlr { frame, damage } => {
                frame.flags(zwlr_screencopy_frame_v1::Flags::empty());
                if *damage && frame.version() >= 2 {
                    frame.damage(0, 0, width, height);
                }
                frame.ready(high, low, nanos);
            }
        }
        self.wayland.note_screen_copier(&copy.client);
    }
}

fn fail_copy(reply: &CopyReply) {
    match reply {
        CopyReply::Ext { frame, .. } => {
            frame.failed(ext_image_copy_capture_frame_v1::FailureReason::Stopped);
        }
        CopyReply::Wlr { frame, .. } => frame.failed(),
    }
}

fn cursor_mode(paint: bool) -> DesktopCaptureCursorMode {
    if paint {
        DesktopCaptureCursorMode::Embedded
    } else {
        DesktopCaptureCursorMode::Hidden
    }
}

fn launched(client: &Client) -> bool {
    desktop_tool_owner(client).is_some()
}

impl GlobalDispatch<ExtOutputImageCaptureSourceManagerV1, ()> for WaylandState {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<ExtOutputImageCaptureSourceManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }

    fn can_view(client: Client, _global_data: &()) -> bool {
        launched(&client)
    }
}

impl Dispatch<ExtOutputImageCaptureSourceManagerV1, ()> for WaylandState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &ExtOutputImageCaptureSourceManagerV1,
        request: ext_output_image_capture_source_manager_v1::Request,
        _data: &(),
        _handle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let ext_output_image_capture_source_manager_v1::Request::CreateSource {
            source,
            output,
        } = request
        {
            let named =
                Output::from_resource(&output).map_or(CopySource::Nothing, CopySource::Output);
            data_init.init(source, named);
        }
    }
}

impl GlobalDispatch<ExtForeignToplevelImageCaptureSourceManagerV1, ()> for WaylandState {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<ExtForeignToplevelImageCaptureSourceManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }

    fn can_view(client: Client, _global_data: &()) -> bool {
        launched(&client)
    }
}

impl Dispatch<ExtForeignToplevelImageCaptureSourceManagerV1, ()> for WaylandState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &ExtForeignToplevelImageCaptureSourceManagerV1,
        request: ext_foreign_toplevel_image_capture_source_manager_v1::Request,
        _data: &(),
        _handle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let ext_foreign_toplevel_image_capture_source_manager_v1::Request::CreateSource {
            source,
            toplevel_handle,
        } = request
        {
            // Only a handle a window list handed this client names a window,
            // so a program can copy only a window it was allowed to see.
            let named = toplevel_handle
                .data::<ListedWindowData>()
                .map_or(CopySource::Nothing, |data| CopySource::Window(data.0));
            data_init.init(source, named);
        }
    }
}

impl Dispatch<ExtImageCaptureSourceV1, CopySource> for WaylandState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &ExtImageCaptureSourceV1,
        _request: ext_image_capture_source_v1::Request,
        _data: &CopySource,
        _handle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        // The only request is the destructor; a session keeps its own copy
        // of what the source named.
    }
}

impl GlobalDispatch<ExtImageCopyCaptureManagerV1, ()> for WaylandState {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<ExtImageCopyCaptureManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }

    fn can_view(client: Client, _global_data: &()) -> bool {
        launched(&client)
    }
}

impl Dispatch<ExtImageCopyCaptureManagerV1, ()> for WaylandState {
    fn request(
        state: &mut Self,
        client: &Client,
        _resource: &ExtImageCopyCaptureManagerV1,
        request: ext_image_copy_capture_manager_v1::Request,
        _data: &(),
        _handle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            ext_image_copy_capture_manager_v1::Request::CreateSession {
                session,
                source,
                options,
            } => {
                let session = data_init.init(session, ());
                let named = source
                    .data::<CopySource>()
                    .cloned()
                    .unwrap_or(CopySource::Nothing);
                let paint = match options {
                    WEnum::Value(options) => {
                        options.contains(ext_image_copy_capture_manager_v1::Options::PaintCursors)
                    }
                    WEnum::Unknown(bits) => bits & 1 != 0,
                };
                if matches!(named, CopySource::Nothing) {
                    session.stopped();
                    return;
                }
                let allowed = match state.desktop_tool_access(client, DesktopTool::ScreenCopy) {
                    ToolAccess::Allowed => true,
                    ToolAccess::Waiting => false,
                    ToolAccess::Refused => {
                        session.stopped();
                        return;
                    }
                };
                let id = session.id();
                state.screen_copies.sessions.push(CopySession {
                    resource: session,
                    client: client.clone(),
                    source: named,
                    cursor: cursor_mode(paint),
                    allowed,
                    size: None,
                    delivered: false,
                });
                if allowed {
                    state.send_session_constraints(&id);
                }
            }
            ext_image_copy_capture_manager_v1::Request::CreatePointerCursorSession {
                session,
                ..
            } => {
                // Cursors are painted into the copy when asked for; a cursor
                // of its own is not offered, so its session ends at once.
                data_init.init(session, ());
            }
            _ => {}
        }
    }
}

impl Dispatch<ExtImageCopyCaptureCursorSessionV1, ()> for WaylandState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &ExtImageCopyCaptureCursorSessionV1,
        request: ext_image_copy_capture_cursor_session_v1::Request,
        _data: &(),
        _handle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let ext_image_copy_capture_cursor_session_v1::Request::GetCaptureSession { session } =
            request
        {
            let session = data_init.init(session, ());
            session.stopped();
        }
    }
}

impl Dispatch<ExtImageCopyCaptureSessionV1, ()> for WaylandState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &ExtImageCopyCaptureSessionV1,
        request: ext_image_copy_capture_session_v1::Request,
        _data: &(),
        _handle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let ext_image_copy_capture_session_v1::Request::CreateFrame { frame } = request {
            let known = state
                .screen_copies
                .sessions
                .iter()
                .any(|session| session.resource.id() == resource.id());
            let frame = data_init.init(
                frame,
                CopyFrameData {
                    session: known.then(|| resource.id()),
                    state: Mutex::default(),
                },
            );
            if !known {
                frame.failed(ext_image_copy_capture_frame_v1::FailureReason::Stopped);
            }
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        resource: &ExtImageCopyCaptureSessionV1,
        _data: &(),
    ) {
        let id = resource.id();
        state
            .screen_copies
            .sessions
            .retain(|session| session.resource.id() != id);
        state.screen_copies.pending.retain(
            |copy| !matches!(&copy.reply, CopyReply::Ext { session, .. } if *session == id),
        );
    }
}

impl Dispatch<ExtImageCopyCaptureFrameV1, CopyFrameData> for WaylandState {
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &ExtImageCopyCaptureFrameV1,
        request: ext_image_copy_capture_frame_v1::Request,
        data: &CopyFrameData,
        _handle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        use ext_image_copy_capture_frame_v1::{Error, FailureReason, Request};
        let mut frame = data
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match request {
            Request::AttachBuffer { buffer } => {
                if frame.captured {
                    resource.post_error(Error::AlreadyCaptured, "the frame was already captured");
                    return;
                }
                frame.buffer = Some(buffer);
            }
            // The whole buffer is written every time.
            Request::DamageBuffer { .. } => {}
            Request::Capture => {
                if frame.captured {
                    resource.post_error(Error::AlreadyCaptured, "the frame was already captured");
                    return;
                }
                let Some(buffer) = frame.buffer.clone() else {
                    resource.post_error(Error::NoBuffer, "capture needs an attached buffer");
                    return;
                };
                frame.captured = true;
                drop(frame);
                let Some(session_id) = data.session.clone() else {
                    resource.failed(FailureReason::Stopped);
                    return;
                };
                let Some(session) = state
                    .screen_copies
                    .sessions
                    .iter()
                    .find(|session| session.resource.id() == session_id)
                else {
                    resource.failed(FailureReason::Stopped);
                    return;
                };
                if !session.allowed
                    || state.desktop_tool_access(client, DesktopTool::ScreenCopy)
                        != ToolAccess::Allowed
                {
                    resource.failed(FailureReason::Stopped);
                    return;
                }
                let Some(session) = state
                    .screen_copies
                    .sessions
                    .iter()
                    .find(|session| session.resource.id() == session_id)
                else {
                    return;
                };
                if !session.size.is_some_and(|size| buffer_fits(&buffer, size)) {
                    resource.failed(FailureReason::BufferConstraints);
                    return;
                }
                let copy = PendingCopy {
                    reply: CopyReply::Ext {
                        frame: resource.clone(),
                        session: session_id,
                    },
                    client: client.clone(),
                    buffer,
                    source: session.source.clone(),
                    region: None,
                    cursor: session.cursor,
                    wait_for_damage: session.delivered,
                };
                state.queue_copy(copy);
            }
            _ => {}
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        resource: &ExtImageCopyCaptureFrameV1,
        _data: &CopyFrameData,
    ) {
        let id = resource.id();
        state.screen_copies.pending.retain(
            |copy| !matches!(&copy.reply, CopyReply::Ext { frame, .. } if frame.id() == id),
        );
    }
}

impl GlobalDispatch<ZwlrScreencopyManagerV1, ()> for WaylandState {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<ZwlrScreencopyManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }

    fn can_view(client: Client, _global_data: &()) -> bool {
        launched(&client)
    }
}

impl Dispatch<ZwlrScreencopyManagerV1, ()> for WaylandState {
    fn request(
        state: &mut Self,
        client: &Client,
        _resource: &ZwlrScreencopyManagerV1,
        request: zwlr_screencopy_manager_v1::Request,
        _data: &(),
        _handle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        let (frame, overlay_cursor, output, region) = match request {
            zwlr_screencopy_manager_v1::Request::CaptureOutput {
                frame,
                overlay_cursor,
                output,
            } => (frame, overlay_cursor, output, None),
            zwlr_screencopy_manager_v1::Request::CaptureOutputRegion {
                frame,
                overlay_cursor,
                output,
                x,
                y,
                width,
                height,
            } => (frame, overlay_cursor, output, Some((x, y, width, height))),
            _ => return,
        };
        let frame = data_init.init(frame, ());
        let Some(output) = Output::from_resource(&output) else {
            frame.failed();
            return;
        };
        // A region is given in the output's own logical coordinates.
        let region = match region {
            None => None,
            Some((x, y, width, height)) => {
                let Some(origin) = state
                    .desktop_output_globals
                    .iter()
                    .position(|global| *global == output)
                    .and_then(|index| state.desktop_outputs.get(index))
                else {
                    frame.failed();
                    return;
                };
                if width <= 0 || height <= 0 {
                    frame.failed();
                    return;
                }
                Some(Rect {
                    x: origin.x.saturating_add(x),
                    y: origin.y.saturating_add(y),
                    width,
                    height,
                })
            }
        };
        let allowed = match state.desktop_tool_access(client, DesktopTool::ScreenCopy) {
            ToolAccess::Allowed => true,
            ToolAccess::Waiting => false,
            ToolAccess::Refused => {
                frame.failed();
                return;
            }
        };
        let id = frame.id();
        state.screen_copies.wlr.push(WlrCopy {
            resource: frame,
            client: client.clone(),
            output,
            region,
            cursor: cursor_mode(overlay_cursor != 0),
            allowed,
            size: None,
        });
        if allowed {
            state.send_wlr_buffer(&id);
        }
    }
}

impl Dispatch<ZwlrScreencopyFrameV1, ()> for WaylandState {
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &ZwlrScreencopyFrameV1,
        request: zwlr_screencopy_frame_v1::Request,
        _data: &(),
        _handle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        let (buffer, damage) = match request {
            zwlr_screencopy_frame_v1::Request::Copy { buffer } => (buffer, false),
            zwlr_screencopy_frame_v1::Request::CopyWithDamage { buffer } => (buffer, true),
            _ => return,
        };
        let id = resource.id();
        let Some(index) = state
            .screen_copies
            .wlr
            .iter()
            .position(|copy| copy.resource.id() == id && copy.size.is_some())
        else {
            resource.post_error(
                zwlr_screencopy_frame_v1::Error::AlreadyUsed,
                "the frame was already used or was never offered a buffer",
            );
            return;
        };
        let copy = state.screen_copies.wlr.remove(index);
        if state.desktop_tool_access(client, DesktopTool::ScreenCopy) != ToolAccess::Allowed {
            resource.failed();
            return;
        }
        if !copy.size.is_some_and(|size| buffer_fits(&buffer, size)) {
            resource.post_error(
                zwlr_screencopy_frame_v1::Error::InvalidBuffer,
                "the buffer does not match the one offered",
            );
            return;
        }
        state.queue_copy(PendingCopy {
            reply: CopyReply::Wlr {
                frame: resource.clone(),
                damage,
            },
            client: client.clone(),
            buffer,
            source: CopySource::Output(copy.output),
            region: copy.region,
            cursor: copy.cursor,
            // A copy with damage waits for the display to draw something new,
            // which is how a recorder asks for its next frame. Its first one
            // is made at once, or a still screen would never give it one.
            wait_for_damage: damage && state.is_screen_copier(&client.id()),
        });
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        resource: &ZwlrScreencopyFrameV1,
        _data: &(),
    ) {
        let id = resource.id();
        state
            .screen_copies
            .wlr
            .retain(|copy| copy.resource.id() != id);
        state.screen_copies.pending.retain(
            |copy| !matches!(&copy.reply, CopyReply::Wlr { frame, .. } if frame.id() == id),
        );
    }
}
