//! Exactly one GVolumeMonitor; removal invalidates its retained native identity.
use super::*;
use seeddesk_ui_contract::hidden_characters::{on_one_line, shorten};

fn address(bus: &str, device: &str) -> Option<UsbAddress> {
    if bus.is_empty()
        || device.is_empty()
        || !bus.bytes().all(|b| b.is_ascii_digit())
        || !device.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let address = UsbAddress {
        bus: bus.parse().ok()?,
        device: device.parse().ok()?,
    };
    (address.bus != 0 && (1..=127).contains(&address.device)).then_some(address)
}
fn usb_address(uri: &str) -> Option<UsbAddress> {
    let mut decoded = Vec::new();
    let bytes = uri.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            decoded.push(
                u8::from_str_radix(std::str::from_utf8(&bytes[i + 1..i + 3]).ok()?, 16).ok()?,
            );
            i += 3;
        } else {
            decoded.push(bytes[i]);
            i += 1;
        }
    }
    let s = std::str::from_utf8(&decoded).ok()?;
    let root = s
        .strip_prefix("mtp://")
        .or_else(|| s.strip_prefix("gphoto2://"))?;
    let authority = root.strip_suffix('/').unwrap_or(root);
    let numbers = authority.strip_prefix("[usb:")?.strip_suffix(']')?;
    let (bus, device) = numbers.split_once(',')?;
    address(bus, device)
}
pub(in crate::gvfs) fn usb_evidence(
    uri: &str,
    identifier: impl FnOnce(&std::ffi::CStr) -> Option<String>,
) -> Option<UsbAddress> {
    if ![Transport::Mtp, Transport::Gphoto]
        .into_iter()
        .any(|t| t.accepts(uri))
    {
        return None;
    }
    let legacy = usb_address(uri);
    // GVfs MTP activation roots may be serial-based; derive USB address from unix-device, never
    // from serial, title, or UUID.
    let Some(node) = identifier(c"unix-device") else {
        return legacy;
    };
    let (bus, device) = node.strip_prefix("/dev/bus/usb/")?.split_once('/')?;
    let native = address(bus, device)?;
    if legacy.as_ref().is_some_and(|legacy| *legacy != native) {
        return None;
    }
    Some(native)
}
pub fn refresh(native: &Arc<Native>) {
    let api = &native.api;
    // SAFETY: The sole retained monitor owns borrowed signal objects; listed volumes have transfer-full refs, and each stored volume is cloned before the temporary list is freed.
    let head = unsafe { (api.g_volume_monitor_get_volumes)(native.monitor.ptr()) };
    let mut node = head;
    let mut facts = Vec::new();
    let mut seen = Vec::new();
    let mut count = 0;
    let mut volumes = native.volumes.lock().unwrap();
    while !node.is_null() {
        // SAFETY: The sole retained monitor owns borrowed signal objects; listed volumes have transfer-full refs, and each stored volume is cloned before the temporary list is freed.
        let volume = api.owned(unsafe { (*node).data }).unwrap();
        let ptr = volume.ptr() as usize;
        seen.push(ptr);
        if count < MAX_DEVICES {
            // SAFETY: The sole retained monitor owns borrowed signal objects; listed volumes have transfer-full refs, and each stored volume is cloned before the temporary list is freed.
            let root = api.owned(unsafe { (api.g_volume_get_activation_root)(volume.ptr()) });
            if let Some(root) = root {
                let uri = api
                    // SAFETY: The sole retained monitor owns borrowed signal objects; listed volumes have transfer-full refs, and each stored volume is cloned before the temporary list is freed.
                    .string(unsafe { (api.g_file_get_uri)(root.ptr()) })
                    .unwrap_or_default();
                let transport = [Transport::Mtp, Transport::Gphoto]
                    .into_iter()
                    .find(|t| t.accepts(&uri));
                if let Some(transport) = transport {
                    count += 1;
                    let key = volumes
                        .iter()
                        .find(|(_, (p, _, _))| *p == ptr)
                        .map(|(k, _)| k.clone())
                        .unwrap_or_else(|| uuid::Uuid::new_v4().simple().to_string());

                    let title = api
                        // SAFETY: The sole retained monitor owns borrowed signal objects; listed volumes have transfer-full refs, and each stored volume is cloned before the temporary list is freed.
                        .string(unsafe { (api.g_volume_get_name)(volume.ptr()) })
                        .unwrap_or_else(|| "Connected device".into());
                    // SAFETY: The sole retained monitor owns borrowed signal objects; listed volumes have transfer-full refs, and each stored volume is cloned before the temporary list is freed.
                    let mounted = api.owned(unsafe { (api.g_volume_get_mount)(volume.ptr()) });
                    let can_mount =
                        // SAFETY: The sole retained monitor owns borrowed signal objects; listed volumes have transfer-full refs, and each stored volume is cloned before the temporary list is freed.
                        unsafe { (api.g_volume_can_mount)(volume.ptr()) != 0 } || mounted.is_some();
                    let usb = usb_evidence(&uri, |kind| {
                        // SAFETY: volume is a retained GVolume; kind is a live
                        // NUL-terminated identifier key. GIO returns an owned
                        // string which Api::string releases with g_free.
                        api.string(unsafe {
                            (api.g_volume_get_identifier)(volume.ptr(), kind.as_ptr())
                        })
                    });
                    volumes.insert(key.clone(), (ptr, volume.clone(), usb.clone()));
                    facts.push(events::DeviceFacts {
                        key,
                        // The device chose its name: show it on one line with
                        // its hidden characters named, never cut inside one.
                        title: shorten(&on_one_line(&title), 256).to_owned(),
                        usb,
                        uri,
                        transport,
                        can_mount,
                        capabilities: Capabilities {
                            native_list: true,
                            native_pull: true,
                            stream_read: if transport == Transport::Gphoto {
                                Some(false)
                            } else {
                                None
                            },
                            read_only_projection: false,
                        },
                    });
                }
            }
        }
        // SAFETY: The sole retained monitor owns borrowed signal objects; listed volumes have transfer-full refs, and each stored volume is cloned before the temporary list is freed.
        node = unsafe { (*node).next };
    }
    // SAFETY: The sole retained monitor owns borrowed signal objects; listed volumes have transfer-full refs, and each stored volume is cloned before the temporary list is freed.
    unsafe {
        (api.g_list_free)(head);
    }
    volumes.retain(|_, (ptr, _, _)| seen.contains(ptr));
    drop(volumes);
    let support = monitor_support::check(&native.bus_socket);
    let completeness = if let Err(failure) = support {
        Completeness::Partial {
            failure: Some(failure),
        }
    } else if count >= MAX_DEVICES {
        Completeness::Partial {
            failure: Some(Failure::new(
                FailureKind::Limit,
                "The device list reached its size limit.",
            )),
        }
    } else {
        Completeness::Complete
    };
    native.emit(Event::Devices {
        devices: facts,
        completeness,
    });
    let present = native
        .volumes
        .lock()
        .unwrap()
        .keys()
        .cloned()
        .collect::<std::collections::BTreeSet<_>>();
    let removed = native
        .mounts
        .lock()
        .unwrap()
        .values()
        .filter_map(|m| {
            m.device_key
                .as_ref()
                .filter(|key| !present.contains(*key))
                .cloned()
        })
        .collect::<std::collections::BTreeSet<_>>();
    for arrival in removed {
        let handles = native
            .endpoint
            .registry
            .lock()
            .unwrap()
            .retire_arrival(&arrival);
        match handles {
            Ok(handles) => native.retire(handles),
            Err(failure) => native.endpoint.fatal(failure),
        }
    }
}
unsafe extern "C" fn refresh_idle(data: Ptr) -> libc::c_int {
    // SAFETY: The sole retained monitor owns borrowed signal objects; listed volumes have transfer-full refs, and each stored volume is cloned before the temporary list is freed.
    let native = unsafe { Arc::<Native>::from_raw(data.cast()) };
    refresh(&native);
    0
}
pub fn schedule(native: Arc<Native>) {
    let api = Arc::clone(&native.api);
    // SAFETY: The sole retained monitor owns borrowed signal objects; listed volumes have transfer-full refs, and each stored volume is cloned before the temporary list is freed.
    unsafe {
        (api.g_main_context_invoke)(
            std::ptr::null_mut(),
            refresh_idle,
            Arc::into_raw(native) as Ptr,
        );
    }
}
unsafe extern "C" fn changed(_monitor: Ptr, _volume: Ptr, data: Ptr) {
    // SAFETY: The sole retained monitor owns borrowed signal objects; listed volumes have transfer-full refs, and each stored volume is cloned before the temporary list is freed.
    let native = unsafe { &*(data as *const Arc<Native>) };
    // Add/change preserves identity; removal retires the arrival separately.
    refresh(native);
}
unsafe extern "C" fn removed(_monitor: Ptr, volume: Ptr, data: Ptr) {
    // SAFETY: The sole retained monitor owns borrowed signal objects; listed volumes have transfer-full refs, and each stored volume is cloned before the temporary list is freed.
    let native = unsafe { &*(data as *const Arc<Native>) };
    native
        .volumes
        .lock()
        .unwrap()
        .retain(|_, (ptr, _, _)| *ptr != volume as usize);
    refresh(native);
}
pub fn connect(native: &Arc<Native>) {
    unsafe extern "C" fn destroy(data: Ptr, _closure: Ptr) {
        // SAFETY: The sole retained monitor owns borrowed signal objects; listed volumes have transfer-full refs, and each stored volume is cloned before the temporary list is freed.
        drop(unsafe { Box::from_raw(data as *mut Arc<Native>) });
    }
    for (name, callback) in [
        (
            c"volume-added",
            changed as unsafe extern "C" fn(Ptr, Ptr, Ptr),
        ),
        (c"volume-changed", changed),
        (c"volume-removed", removed),
    ] {
        let data = Box::into_raw(Box::new(Arc::clone(native))) as Ptr;
        // SAFETY: The sole retained monitor owns borrowed signal objects; listed volumes have transfer-full refs, and each stored volume is cloned before the temporary list is freed.
        unsafe {
            (native.api.g_signal_connect_data)(
                native.monitor.ptr(),
                name.as_ptr(),
                Some(std::mem::transmute::<
                    unsafe extern "C" fn(Ptr, Ptr, Ptr),
                    unsafe extern "C" fn(),
                >(callback)),
                data,
                Some(destroy),
                0,
            );
        }
    }
    // Signals own a bounded reference for the helper lifetime. The process
    // boundary, rather than a per-app monitor, retires this global instance.
}
