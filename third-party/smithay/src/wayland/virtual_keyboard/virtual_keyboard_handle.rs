use std::os::unix::io::{AsFd, BorrowedFd, OwnedFd};
use std::{
    collections::BTreeSet,
    fmt,
    sync::{Arc, Mutex},
};

use tracing::debug;
use wayland_protocols_misc::zwp_virtual_keyboard_v1::server::zwp_virtual_keyboard_v1::Error::NoKeymap;
use wayland_protocols_misc::zwp_virtual_keyboard_v1::server::zwp_virtual_keyboard_v1::{
    self, ZwpVirtualKeyboardV1,
};
use wayland_server::{
    backend::ClientId,
    protocol::wl_keyboard::{KeyState, KeymapFormat},
    Client, DataInit, Dispatch, DisplayHandle, Resource,
};
use xkbcommon::xkb;

use crate::input::keyboard::{KeyboardTarget, KeymapFile, ModifiersState};
use crate::{
    input::{Seat, SeatHandler},
    utils::SERIAL_COUNTER,
    wayland::seat::{keyboard::for_each_focused_kbds, WaylandFocus},
};

use super::VirtualKeyboardManagerState;

#[derive(Debug, Default)]
pub(crate) struct VirtualKeyboard {
    state: Option<VirtualKeyboardState>,
    // A consumed press belongs to this resource even after its local target
    // ends. Neither its release nor held modifiers may reach retained focus.
    intercepted_keys: BTreeSet<u32>,
    intercepted_epoch: bool,
}

struct VirtualKeyboardState {
    keymap: KeymapFile,
    mods: ModifiersState,
    state: xkb::State,
}

impl fmt::Debug for VirtualKeyboardState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VirtualKeyboardState")
            .field("keymap", &self.keymap)
            .field("mods", &self.mods)
            .field("state", &self.state.get_raw_ptr())
            .finish()
    }
}

// This is OK because all parts of `xkb` will remain on the
// same thread
unsafe impl Send for VirtualKeyboard {}

/// Handle to a virtual keyboard instance
#[derive(Debug, Clone, Default)]
pub(crate) struct VirtualKeyboardHandle {
    pub(crate) inner: Arc<Mutex<VirtualKeyboard>>,
}

/// User data of ZwpVirtualKeyboardV1 object
pub struct VirtualKeyboardUserData<D: SeatHandler> {
    pub(super) handle: VirtualKeyboardHandle,
    pub(crate) seat: Seat<D>,
    pub(super) filter: Arc<dyn for<'c> Fn(&'c Client) -> bool + Send + Sync>,
    pub(super) admitted: bool,
}

impl<D: SeatHandler> fmt::Debug for VirtualKeyboardUserData<D> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VirtualKeyboardUserData")
            .field("handle", &self.handle)
            .field("seat", &self.seat.arc)
            .finish()
    }
}

impl<D> Dispatch<ZwpVirtualKeyboardV1, VirtualKeyboardUserData<D>, D> for VirtualKeyboardManagerState
where
    D: Dispatch<ZwpVirtualKeyboardV1, VirtualKeyboardUserData<D>>,
    D: SeatHandler + 'static,
    <D as SeatHandler>::KeyboardFocus: WaylandFocus,
{
    fn request(
        user_data: &mut D,
        client: &Client,
        virtual_keyboard: &ZwpVirtualKeyboardV1,
        request: zwp_virtual_keyboard_v1::Request,
        data: &VirtualKeyboardUserData<D>,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, D>,
    ) {
        // Check authority before locking state or parsing a supplied keymap descriptor.
        if !matches!(request, zwp_virtual_keyboard_v1::Request::Destroy)
            && (!data.admitted || !(data.filter)(client))
        {
            return;
        }
        match request {
            zwp_virtual_keyboard_v1::Request::Keymap { format, fd, size } => {
                update_keymap(data, format, fd, size as usize);
            }
            zwp_virtual_keyboard_v1::Request::Key { time, key, state } => {
                // Ensure keymap was initialized.
                let mut virtual_data = data.handle.inner.lock().unwrap();
                let VirtualKeyboard { state: keyboard_state, intercepted_keys, intercepted_epoch } = &mut *virtual_data;
                let vk_state = match keyboard_state.as_mut() {
                    Some(vk_state) => vk_state,
                    None => {
                        virtual_keyboard.post_error(NoKeymap, "`key` sent before keymap.");
                        return;
                    }
                };

                let Some(code) = key.checked_add(8).map(xkb::Keycode::new) else { return; };
                if state > 1 || vk_state.state.get_keymap().key_get_name(code).is_none() { return; }
                let typed = vk_state.state.key_get_utf8(code).chars().next();
                let intercepted = user_data.virtual_keyboard_input(&data.seat, client, Some((key, state == 1, typed)), vk_state.mods);
                let mods = vk_state.mods.serialized;
                let modifiers_held = mods.depressed != 0 || mods.latched != 0 || mods.locked != 0;
                let draining = *intercepted_epoch && (!intercepted_keys.is_empty() || modifiers_held);
                if state == 1 {
                    if intercepted || draining {
                        intercepted_keys.insert(key);
                        *intercepted_epoch = true;
                        return;
                    }
                    // A fresh press after the old keys/modifiers drained starts
                    // an ordinary application epoch even without a redundant reset.
                    *intercepted_epoch = false;
                } else if intercepted_keys.remove(&key) || intercepted || draining {
                    return;
                }
                // Ensure virtual keyboard's keymap is active.
                let keyboard_handle = data.seat.get_keyboard().unwrap();
                let mut internal = keyboard_handle.arc.internal.lock().unwrap();
                let focus = internal.focus.as_mut().map(|(focus, _)| focus);
                keyboard_handle.send_keymap(user_data, &focus, &vk_state.keymap, vk_state.mods);

                let focused = focus.and_then(|f| f.wl_surface()).map(|s| s.into_owned());
                // SeedDesk patch: one key is one event with one serial, whichever of
                // the client's keyboards hear it, and the compositor is told it.
                let serial = SERIAL_COUNTER.next_serial();
                let mut delivered = false;
                if let Some(wl_surface) = focused.as_ref() {
                    for_each_focused_kbds(&data.seat, wl_surface, |kbd| {
                        // This should be wl_keyboard::KeyState, but the protocol does not state
                        // the parameter is an enum.
                        let key_state = if state == 1 {
                            KeyState::Pressed
                        } else {
                            KeyState::Released
                        };

                        kbd.key(serial.0, time, key, key_state);
                        delivered = true;
                    });
                }
                drop(internal);
                user_data.virtual_keyboard_key_delivered(
                    &data.seat,
                    focused.as_ref().filter(|_| delivered),
                    serial,
                    state == 1,
                );
            }
            zwp_virtual_keyboard_v1::Request::Modifiers {
                mods_depressed,
                mods_latched,
                mods_locked,
                group,
            } => {
                // Ensure keymap was initialized.
                let mut virtual_data = data.handle.inner.lock().unwrap();
                let VirtualKeyboard { state: keyboard_state, intercepted_keys, intercepted_epoch } = &mut *virtual_data;
                let state = match keyboard_state.as_mut() {
                    Some(state) => state,
                    None => {
                        virtual_keyboard.post_error(NoKeymap, "`modifiers` sent before keymap.");
                        return;
                    }
                };

                let previous = state.mods.serialized;
                let previous_held = previous.depressed != 0 || previous.latched != 0 || previous.locked != 0;
                // Update virtual keyboard's modifier state.
                state
                    .state
                    .update_mask(mods_depressed, mods_latched, mods_locked, 0, 0, group);
                state.mods.update_with(&state.state);
                let intercepted = user_data.virtual_keyboard_input(&data.seat, client, None, state.mods);
                let modifiers_held = mods_depressed != 0 || mods_latched != 0 || mods_locked != 0;
                // After a plain local key drained, only a possible final zero
                // still belongs to that epoch. A new nonzero modifier begins
                // an application epoch without requiring a redundant reset.
                let draining = *intercepted_epoch && (previous_held || !modifiers_held);
                if intercepted || draining || !intercepted_keys.is_empty() {
                    // Consume the final Modifiers{0} cleanup too: it must not
                    // install a local field's map or clear physical app modifiers.
                    *intercepted_epoch = !intercepted_keys.is_empty() || modifiers_held;
                    return;
                }
                *intercepted_epoch = false;

                // Ensure virtual keyboard's keymap is active.
                let keyboard_handle = data.seat.get_keyboard().unwrap();
                let mut internal = keyboard_handle.arc.internal.lock().unwrap();
                let focus = internal.focus.as_mut().map(|(focus, _)| focus);
                let keymap_changed =
                    keyboard_handle.send_keymap(user_data, &focus, &state.keymap, state.mods);

                // Report modifiers change to all keyboards.
                if !keymap_changed {
                    if let Some(focus) = focus {
                        focus.modifiers(&data.seat, user_data, state.mods, SERIAL_COUNTER.next_serial());
                    }
                }
            }
            zwp_virtual_keyboard_v1::Request::Destroy => {
                // Nothing to do
            }
            _ => unreachable!(),
        }
    }

    fn destroyed(
        _state: &mut D,
        _client: ClientId,
        _virtual_keyboard: &ZwpVirtualKeyboardV1,
        _data: &VirtualKeyboardUserData<D>,
    ) {
    }
}

/// Upper bound on a client-supplied virtual-keyboard XKB keymap (4 MiB).
const MAX_KEYMAP_SIZE: usize = 4 * 1024 * 1024;
/// Bounded stack chunk size used while copying a keymap into broker-owned memory.
const KEYMAP_READ_CHUNK_BYTES: usize = 16 * 1024;

#[derive(Debug)]
enum KeymapLoadError {
    InvalidSize,
    NotRegularFile,
    Truncated,
    InteriorNul,
    InvalidUtf8,
    InvalidKeymap,
    Io(std::io::Error),
}

fn read_keymap_bytes_with<F>(size: usize, mut read_at: F) -> Result<Vec<u8>, KeymapLoadError>
where
    F: FnMut(&mut [u8], u64) -> Result<usize, rustix::io::Errno>,
{
    if size == 0 || size > MAX_KEYMAP_SIZE {
        return Err(KeymapLoadError::InvalidSize);
    }

    let mut bytes = Vec::with_capacity(size.min(64 * 1024));
    let mut scratch = [0u8; KEYMAP_READ_CHUNK_BYTES];
    while bytes.len() < size {
        let remaining = size - bytes.len();
        let to_read = remaining.min(scratch.len());
        let offset = u64::try_from(bytes.len()).map_err(|_| KeymapLoadError::InvalidSize)?;
        match read_at(&mut scratch[..to_read], offset) {
            Ok(0) => return Err(KeymapLoadError::Truncated),
            Ok(n) => {
                if n > to_read {
                    return Err(KeymapLoadError::Truncated);
                }
                bytes.extend_from_slice(&scratch[..n]);
            }
            Err(rustix::io::Errno::INTR) => continue,
            Err(err) => return Err(KeymapLoadError::Io(std::io::Error::from(err))),
        }
    }
    Ok(bytes)
}

fn decode_keymap_bytes(mut bytes: Vec<u8>) -> Result<String, KeymapLoadError> {
    // Wayland keymap buffers (`zwp_virtual_keyboard_v1::keymap`) normally
    // include trailing NUL termination matching libxkbcommon's buffer format.
    while bytes.last() == Some(&0) {
        bytes.pop();
    }
    if bytes.is_empty() {
        return Err(KeymapLoadError::InvalidSize);
    }
    if bytes.contains(&0) {
        return Err(KeymapLoadError::InteriorNul);
    }
    String::from_utf8(bytes).map_err(|_| KeymapLoadError::InvalidUtf8)
}

/// Safely copies a client-supplied keymap file descriptor into broker-owned
/// memory using `fstat` and bounded `pread` from offset 0 without `mmap` and
/// without mutating the descriptor's file offset.
fn read_keymap_string_from_fd(fd: BorrowedFd<'_>, size: usize) -> Result<String, KeymapLoadError> {
    if size == 0 || size > MAX_KEYMAP_SIZE {
        return Err(KeymapLoadError::InvalidSize);
    }

    let stat = rustix::fs::fstat(fd).map_err(|err| KeymapLoadError::Io(std::io::Error::from(err)))?;
    if rustix::fs::FileType::from_raw_mode(stat.st_mode) != rustix::fs::FileType::RegularFile {
        return Err(KeymapLoadError::NotRegularFile);
    }
    let file_size = u64::try_from(stat.st_size).map_err(|_| KeymapLoadError::Truncated)?;
    if file_size < size as u64 {
        return Err(KeymapLoadError::Truncated);
    }

    let bytes = read_keymap_bytes_with(size, |buf, offset| rustix::io::pread(fd, buf, offset))?;
    decode_keymap_bytes(bytes)
}

fn load_keymap_from_fd(
    context: &xkb::Context,
    fd: BorrowedFd<'_>,
    size: usize,
) -> Result<xkb::Keymap, KeymapLoadError> {
    let text = read_keymap_string_from_fd(fd, size)?;
    xkb::Keymap::new_from_string(
        context,
        text,
        xkb::KEYMAP_FORMAT_TEXT_V1,
        xkb::KEYMAP_COMPILE_NO_FLAGS,
    )
    .ok_or(KeymapLoadError::InvalidKeymap)
}

/// Handle the zwp_virtual_keyboard_v1::keymap request.
fn update_keymap<D>(data: &VirtualKeyboardUserData<D>, format: u32, fd: OwnedFd, size: usize)
where
    D: SeatHandler + 'static,
{
    // Only libxkbcommon compatible keymaps are supported.
    if format != KeymapFormat::XkbV1 as u32 {
        debug!("Unsupported keymap format: {format:?}");
        return;
    }

    let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
    let new_keymap = match load_keymap_from_fd(&context, fd.as_fd(), size) {
        Ok(new_keymap) => new_keymap,
        Err(err) => {
            debug!("Could not load virtual keyboard keymap: {err:?}");
            return;
        }
    };

    // Store active virtual keyboard map.
    let mut inner = data.handle.inner.lock().unwrap();
    inner.intercepted_keys.retain(|key| key.checked_add(8)
        .is_some_and(|code| new_keymap.key_get_name(xkb::Keycode::new(code)).is_some()));
    let mods = inner.state.take().map(|state| state.mods).unwrap_or_default();
    inner.state = Some(VirtualKeyboardState {
        mods,
        keymap: KeymapFile::new(&new_keymap),
        state: xkb::State::new(&new_keymap),
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Seek, SeekFrom, Write};

    fn sample_keymap_text() -> String {
        let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        let keymap = xkb::Keymap::new_from_names(
            &context,
            "",
            "",
            "us",
            "",
            None,
            xkb::KEYMAP_COMPILE_NO_FLAGS,
        )
        .expect("default us keymap compiles");
        keymap.get_as_string(xkb::KEYMAP_FORMAT_TEXT_V1)
    }

    fn temp_keymap_file(contents: &[u8]) -> std::fs::File {
        let mut file = tempfile::tempfile().expect("create temporary keymap file");
        file.write_all(contents).expect("write temporary keymap file");
        file.flush().expect("flush temporary keymap file");
        file
    }

    fn expect_keymap_err(
        result: Result<xkb::Keymap, KeymapLoadError>,
        context: &str,
    ) -> KeymapLoadError {
        match result {
            Ok(_) => panic!("{context}: unexpectedly compiled keymap"),
            Err(err) => err,
        }
    }

    #[test]
    fn valid_nul_terminated_and_non_nul_terminated_keymaps_parse_without_moving_fd_offset() {
        let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        let text = sample_keymap_text();

        // Standard Wayland NUL-terminated buffer with a non-zero initial offset.
        let mut nul_terminated = text.as_bytes().to_vec();
        nul_terminated.push(0);
        let mut file = temp_keymap_file(&nul_terminated);
        file.seek(SeekFrom::Start(17)).expect("seek before keymap read");
        let parsed = load_keymap_from_fd(&context, file.as_fd(), nul_terminated.len())
            .expect("NUL-terminated keymap must parse");
        assert!(parsed.key_get_name(xkb::Keycode::new(24)).is_some());
        assert_eq!(
            file.stream_position().expect("read fd position after keymap load"),
            17,
            "loading a keymap via pread must not mutate the client fd offset"
        );

        // Non-NUL-terminated buffer, including when the backing file is larger than `size`.
        let mut padded = text.as_bytes().to_vec();
        padded.extend_from_slice(b"\xff\x00trailing-unreferenced-bytes");
        let mut file = temp_keymap_file(&padded);
        file.seek(SeekFrom::Start(9)).expect("seek before non-NUL read");
        let parsed = load_keymap_from_fd(&context, file.as_fd(), text.len())
            .expect("non-NUL-terminated keymap must parse");
        assert!(parsed.key_get_name(xkb::Keycode::new(24)).is_some());
        assert_eq!(
            file.stream_position().expect("read fd position after non-NUL load"),
            9,
            "loading a non-NUL keymap must not mutate the client fd offset"
        );
    }

    #[test]
    fn non_regular_fds_are_rejected_cleanly() {
        let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        let (read_end, write_end) = rustix::pipe::pipe().expect("create pipe");
        rustix::io::write(&write_end, b"xkb_keymap {}\0").expect("write to pipe");
        let err = expect_keymap_err(
            load_keymap_from_fd(&context, read_end.as_fd(), 14),
            "pipes are not regular files",
        );
        assert!(matches!(err, KeymapLoadError::NotRegularFile), "got {err:?}");
    }

    #[test]
    fn zero_and_oversized_keymaps_are_rejected_cleanly() {
        let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        let file = temp_keymap_file(b"xkb_keymap {}\0");

        let zero_err = expect_keymap_err(
            load_keymap_from_fd(&context, file.as_fd(), 0),
            "zero-size keymap must be rejected",
        );
        assert!(matches!(zero_err, KeymapLoadError::InvalidSize), "got {zero_err:?}");

        let oversized_err = expect_keymap_err(
            load_keymap_from_fd(&context, file.as_fd(), MAX_KEYMAP_SIZE + 1),
            "oversized keymap must be rejected",
        );
        assert!(
            matches!(oversized_err, KeymapLoadError::InvalidSize),
            "got {oversized_err:?}"
        );

        let only_nul = temp_keymap_file(b"\0\0");
        let empty_err = expect_keymap_err(
            load_keymap_from_fd(&context, only_nul.as_fd(), 2),
            "NUL-only keymap must be rejected",
        );
        assert!(matches!(empty_err, KeymapLoadError::InvalidSize), "got {empty_err:?}");
    }

    #[test]
    fn short_or_truncated_files_and_mid_read_truncation_are_rejected_cleanly() {
        let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        let text = sample_keymap_text();
        let file = temp_keymap_file(&text.as_bytes()[..32]);
        let err = expect_keymap_err(
            load_keymap_from_fd(&context, file.as_fd(), text.len()),
            "file shorter than advertised size must be rejected",
        );
        assert!(matches!(err, KeymapLoadError::Truncated), "got {err:?}");

        // Simulate EINTR + short reads succeeding across chunks.
        let payload = b"abcdef0123456789\0";
        let mut step = 0usize;
        let copied = read_keymap_bytes_with(payload.len(), |buf, offset| {
            step += 1;
            if step == 2 {
                return Err(rustix::io::Errno::INTR);
            }
            let start = offset as usize;
            let take = 5.min(buf.len()).min(payload.len() - start);
            buf[..take].copy_from_slice(&payload[start..start + take]);
            Ok(take)
        })
        .expect("EINTR and short reads must complete cleanly");
        assert_eq!(copied, payload);

        // Simulate concurrent ftruncate after fstat: read_at hits EOF early.
        let mut calls = 0usize;
        let err = read_keymap_bytes_with(64, |buf, offset| {
            calls += 1;
            if offset == 0 {
                buf[..10].copy_from_slice(&[b'a'; 10]);
                Ok(10)
            } else {
                Ok(0)
            }
        })
        .expect_err("unexpected EOF after partial read must fail cleanly");
        assert_eq!(calls, 2);
        assert!(matches!(err, KeymapLoadError::Truncated), "got {err:?}");
    }

    #[test]
    fn interior_nuls_invalid_utf8_and_invalid_xkb_syntax_are_rejected_cleanly() {
        let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        let text = sample_keymap_text();

        // Interior NUL (with and without trailing NUL).
        let mut with_interior_nul = text.as_bytes().to_vec();
        let split = with_interior_nul.len() / 2;
        with_interior_nul[split] = 0;
        let file = temp_keymap_file(&with_interior_nul);
        let err = expect_keymap_err(
            load_keymap_from_fd(&context, file.as_fd(), with_interior_nul.len()),
            "interior NUL without trailing NUL must be rejected",
        );
        assert!(matches!(err, KeymapLoadError::InteriorNul), "got {err:?}");

        with_interior_nul.push(0);
        let file = temp_keymap_file(&with_interior_nul);
        let err = expect_keymap_err(
            load_keymap_from_fd(&context, file.as_fd(), with_interior_nul.len()),
            "interior NUL with trailing NUL must be rejected",
        );
        assert!(matches!(err, KeymapLoadError::InteriorNul), "got {err:?}");

        // Invalid UTF-8.
        let bad_utf8 = b"xkb_keymap { \xff\xfe };\0";
        let file = temp_keymap_file(bad_utf8);
        let err = expect_keymap_err(
            load_keymap_from_fd(&context, file.as_fd(), bad_utf8.len()),
            "invalid UTF-8 must be rejected",
        );
        assert!(matches!(err, KeymapLoadError::InvalidUtf8), "got {err:?}");

        // Valid UTF-8 but invalid XKB syntax.
        let bad_xkb = b"not a valid xkb keymap\0";
        let file = temp_keymap_file(bad_xkb);
        let err = expect_keymap_err(
            load_keymap_from_fd(&context, file.as_fd(), bad_xkb.len()),
            "invalid XKB syntax must be rejected",
        );
        assert!(matches!(err, KeymapLoadError::InvalidKeymap), "got {err:?}");
    }
}
