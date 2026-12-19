//! libeis adapter (published 1.3 ABI). Loaded in the unprivileged portal, never in the broker.
//! The ABI is the published libeis-1.0 C API; no private protocol is substituted.
use super::*;
use seeddesk_core::{
    input_stream::{self, Configuration, Input},
    model::Rect,
};
use std::{
    ffi::{c_char, c_void, CString},
    io::Write,
    os::fd::{AsRawFd, FromRawFd},
};
type Object = *mut c_void;

macro_rules! api {
    ($($name:ident($($arg:ty),*) -> $ret:ty;)+) => {
        struct Api { library: Object, $( $name: unsafe extern "C" fn($($arg),*) -> $ret, )+ }
        impl Api {
            fn load() -> Result<Self> {
                // Only a system library soname is loaded, under this helper's
                // ordinary UID. The handle outlives every function and object.
                let library = unsafe { libc::dlopen(c"libeis.so.1".as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
                anyhow::ensure!(!library.is_null(), "libeis.so.1 is unavailable");
                let result = (|| -> Result<Self> { Ok(Self { library, $( $name: {
                    let name = CString::new(stringify!($name)).unwrap();
                    let symbol = unsafe { libc::dlsym(library, name.as_ptr()) };
                    anyhow::ensure!(!symbol.is_null(), "libeis lacks {}", stringify!($name));
                    // Each signature below is copied from the public 1.3 ABI.
                    unsafe { std::mem::transmute::<Object, unsafe extern "C" fn($($arg),*) -> $ret>(symbol) }
                }, )+ }) })();
                if result.is_err() { unsafe { libc::dlclose(library); } }
                result
            }
        }
        impl Drop for Api { fn drop(&mut self) { unsafe { libc::dlclose(self.library); } } }
    }
}
api! {
    eis_new(Object) -> Object;
    eis_unref(Object) -> Object;
    eis_setup_backend_fd(Object) -> i32;
    eis_backend_fd_add_client(Object) -> i32;
    eis_dispatch(Object) -> ();
    eis_get_event(Object) -> Object;
    eis_event_unref(Object) -> Object;
    eis_event_get_type(Object) -> i32;
    eis_event_get_client(Object) -> Object;
    eis_event_get_seat(Object) -> Object;
    eis_event_get_device(Object) -> Object;
    eis_event_seat_has_capability(Object, i32) -> bool;
    eis_client_is_sender(Object) -> bool;
    eis_client_connect(Object) -> ();
    eis_client_disconnect(Object) -> ();
    eis_client_new_seat(Object, *const c_char) -> Object;
    eis_seat_configure_capability(Object, i32) -> ();
    eis_seat_add(Object) -> ();
    eis_seat_unref(Object) -> Object;
    eis_seat_new_device(Object) -> Object;
    eis_device_configure_name(Object, *const c_char) -> ();
    eis_device_configure_capability(Object, i32) -> ();
    eis_device_add(Object) -> ();
    eis_device_resume(Object) -> ();
    eis_device_keyboard_send_xkb_modifiers(Object, u32, u32, u32, u32) -> ();
    eis_device_remove(Object) -> ();
    eis_device_unref(Object) -> Object;
    eis_device_new_region(Object) -> Object;
    eis_region_set_size(Object, u32, u32) -> ();
    eis_region_set_offset(Object, u32, u32) -> ();
    eis_region_set_mapping_id(Object, *const c_char) -> ();
    eis_region_add(Object) -> ();
    eis_region_unref(Object) -> Object;
    eis_device_new_keymap(Object, i32, i32, usize) -> Object;
    eis_keymap_add(Object) -> ();
    eis_keymap_unref(Object) -> Object;
    eis_event_pointer_get_dx(Object) -> f64;
    eis_event_pointer_get_dy(Object) -> f64;
    eis_event_pointer_get_absolute_x(Object) -> f64;
    eis_event_pointer_get_absolute_y(Object) -> f64;
    eis_event_button_get_button(Object) -> u32;
    eis_event_button_get_is_press(Object) -> bool;
    eis_event_scroll_get_dx(Object) -> f64;
    eis_event_scroll_get_dy(Object) -> f64;
    eis_event_scroll_get_stop_x(Object) -> bool;
    eis_event_scroll_get_stop_y(Object) -> bool;
    eis_event_scroll_get_discrete_dx(Object) -> i32;
    eis_event_scroll_get_discrete_dy(Object) -> i32;
    eis_event_keyboard_get_key(Object) -> u32;
    eis_event_keyboard_get_key_is_press(Object) -> bool;
}

pub fn mapping_id(region: Rect) -> String {
    format!(
        "seeddesk-{}-{}-{}-{}",
        region.x, region.y, region.width, region.height
    )
}

struct Device {
    object: Object,
    caps: Vec<i32>,
    emulating: bool,
    pending: Vec<Input>,
    keys: BTreeSet<u32>,
    buttons: BTreeSet<u32>,
}

pub struct Server {
    api: Api,
    context: Object,
    devices: Vec<Device>,
    configuration: Configuration,
    regions: Vec<Rect>,
    offset: (i32, i32),
}

impl Server {
    pub fn new(
        configuration: &Configuration,
        source: Option<&DesktopCaptureSource>,
    ) -> Result<(Self, OwnedFd)> {
        let api = Api::load()?;
        let context = unsafe { (api.eis_new)(std::ptr::null_mut()) };
        anyhow::ensure!(!context.is_null(), "create EIS context");
        let mut regions = source
            .map(|s| vec![s.region()])
            .unwrap_or_else(|| configuration.regions.clone());
        regions.sort_by_key(|r| (r.x, r.y, r.width, r.height));
        regions.dedup();
        let offset = (
            regions.iter().map(|r| r.x).min().unwrap_or(0).min(0),
            regions.iter().map(|r| r.y).min().unwrap_or(0).min(0),
        );
        let server = Self {
            api,
            context,
            devices: vec![],
            configuration: configuration.clone(),
            regions,
            offset,
        };
        anyhow::ensure!(
            unsafe { (server.api.eis_setup_backend_fd)(context) } == 0,
            "initialize EIS fd backend"
        );
        let fd = unsafe { (server.api.eis_backend_fd_add_client)(context) };
        anyhow::ensure!(fd >= 0, "create EIS client endpoint");
        Ok((server, unsafe { OwnedFd::from_raw_fd(fd) }))
    }

    pub fn dispatch(&mut self, control: &mut remote::Control) -> Result<()> {
        control.refresh()?;
        if self.configuration.modifiers != control.configuration.modifiers {
            self.configuration.modifiers = control.configuration.modifiers;
            for device in self.devices.iter().filter(|d| d.caps.contains(&4)) {
                self.send_modifiers(device.object);
            }
        }
        unsafe {
            (self.api.eis_dispatch)(self.context);
        }
        // A hostile client never monopolizes the portal's D-Bus dispatch.
        for _ in 0..256 {
            let event = unsafe { (self.api.eis_get_event)(self.context) };
            if event.is_null() {
                break;
            }
            let result = self.event(event, control);
            unsafe {
                (self.api.eis_event_unref)(event);
            }
            result?;
        }
        Ok(())
    }

    fn event(&mut self, event: Object, control: &mut remote::Control) -> Result<()> {
        let kind = unsafe { (self.api.eis_event_get_type)(event) };
        match kind {
            1 => {
                let client = unsafe { (self.api.eis_event_get_client)(event) };
                if !unsafe { (self.api.eis_client_is_sender)(client) } {
                    unsafe {
                        (self.api.eis_client_disconnect)(client);
                    }
                    anyhow::bail!("EIS client must send input");
                }
                unsafe {
                    (self.api.eis_client_connect)(client);
                }
                let seat = unsafe {
                    (self.api.eis_client_new_seat)(client, c"SeedDesk remote assistance".as_ptr())
                };
                anyhow::ensure!(!seat.is_null(), "create EIS seat");
                for cap in [1, 2, 4, 16, 32] {
                    if self.configuration.devices & (if cap == 4 { 1 } else { 2 }) != 0 {
                        unsafe {
                            (self.api.eis_seat_configure_capability)(seat, cap);
                        }
                    }
                }
                unsafe {
                    (self.api.eis_seat_add)(seat);
                    (self.api.eis_seat_unref)(seat);
                }
            }
            2 => anyhow::bail!("EIS client disconnected"),
            3 => {
                let seat = unsafe { (self.api.eis_event_get_seat)(event) };
                let bound = [1, 2, 4, 16, 32]
                    .into_iter()
                    .filter(|&cap| unsafe { (self.api.eis_event_seat_has_capability)(event, cap) })
                    .collect::<BTreeSet<_>>();
                self.retire_devices(control)?;
                for base in [4, 1, 2] {
                    if !bound.contains(&base) {
                        continue;
                    }
                    let mut caps = vec![base];
                    if base != 4 {
                        caps.extend([16, 32].into_iter().filter(|cap| bound.contains(cap)));
                    }
                    self.add_device(seat, caps)?;
                }
            }
            4 => {
                let object = unsafe { (self.api.eis_event_get_device)(event) };
                if let Some(i) = self.devices.iter().position(|d| d.object == object) {
                    let mut device = self.devices.remove(i);
                    let result = Self::release(&mut device, &self.devices, control);
                    unsafe {
                        (self.api.eis_device_unref)(object);
                    }
                    result?;
                }
            }
            200 | 201 => {
                let object = unsafe { (self.api.eis_event_get_device)(event) };
                let i = self
                    .devices
                    .iter()
                    .position(|d| d.object == object)
                    .context("unknown EIS device")?;
                let mut device = self.devices.remove(i);
                let result = Self::release(&mut device, &self.devices, control);
                device.emulating = kind == 200;
                self.devices.insert(i, device);
                result?;
            }
            100 => {
                let object = unsafe { (self.api.eis_event_get_device)(event) };
                let i = self
                    .devices
                    .iter()
                    .position(|d| d.object == object)
                    .context("unknown EIS frame")?;
                let mut device = self.devices.remove(i);
                let pending = Self::normalize_frame(&mut device, &self.devices);
                self.devices.insert(i, device);
                if !pending.is_empty() {
                    control.send(pending)?;
                }
            }
            300 | 400 | 500 | 600..=603 | 700 => {
                let object = unsafe { (self.api.eis_event_get_device)(event) };
                let device = self
                    .devices
                    .iter_mut()
                    .find(|d| d.object == object)
                    .context("unknown EIS input device")?;
                anyhow::ensure!(
                    device.emulating && device.pending.len() < input_stream::MAX_EVENTS,
                    "EIS input is paused or frame exceeds bound"
                );
                let input = unsafe {
                    match kind {
                        300 => Input::Motion {
                            dx: (self.api.eis_event_pointer_get_dx)(event),
                            dy: (self.api.eis_event_pointer_get_dy)(event),
                        },
                        400 => Input::Absolute {
                            x: (self.api.eis_event_pointer_get_absolute_x)(event)
                                + f64::from(self.offset.0),
                            y: (self.api.eis_event_pointer_get_absolute_y)(event)
                                + f64::from(self.offset.1),
                        },
                        500 => Input::Button {
                            button: (self.api.eis_event_button_get_button)(event),
                            pressed: (self.api.eis_event_button_get_is_press)(event),
                        },
                        600 => Input::Scroll {
                            horizontal: (self.api.eis_event_scroll_get_dx)(event),
                            vertical: (self.api.eis_event_scroll_get_dy)(event),
                            discrete: false,
                            finish: false,
                        },
                        601 | 602 => Input::ScrollStop {
                            horizontal: (self.api.eis_event_scroll_get_stop_x)(event),
                            vertical: (self.api.eis_event_scroll_get_stop_y)(event),
                        },
                        603 => Input::Scroll {
                            horizontal: f64::from((self.api.eis_event_scroll_get_discrete_dx)(
                                event,
                            )) / 120.0,
                            vertical: f64::from((self.api.eis_event_scroll_get_discrete_dy)(event))
                                / 120.0,
                            discrete: true,
                            finish: false,
                        },
                        700 => Input::Key {
                            code: (self.api.eis_event_keyboard_get_key)(event),
                            pressed: (self.api.eis_event_keyboard_get_key_is_press)(event),
                        },
                        _ => unreachable!(),
                    }
                };
                let cap = match input {
                    Input::Key { .. } => 4,
                    Input::Motion { .. } => 1,
                    Input::Absolute { .. } => 2,
                    Input::Button { .. } => 32,
                    _ => 16,
                };
                anyhow::ensure!(
                    device.caps.contains(&cap),
                    "EIS device did not negotiate this input"
                );
                device.pending.push(input);
            }
            _ => {} // Future libeis events must still be unreferenced.
        }
        Ok(())
    }

    fn add_device(&mut self, seat: Object, caps: Vec<i32>) -> Result<()> {
        let object = unsafe { (self.api.eis_seat_new_device)(seat) };
        anyhow::ensure!(!object.is_null(), "create EIS device");
        // Retain immediately: every later setup failure is cleaned by Drop.
        self.devices.push(Device {
            object,
            caps: caps.clone(),
            emulating: false,
            pending: vec![],
            keys: BTreeSet::new(),
            buttons: BTreeSet::new(),
        });
        unsafe {
            (self.api.eis_device_configure_name)(object, c"SeedDesk input".as_ptr());
        }
        for &cap in &caps {
            unsafe {
                (self.api.eis_device_configure_capability)(object, cap);
            }
        }
        if caps.contains(&4) {
            let mut file = tempfile::tempfile()?;
            file.write_all(self.configuration.keymap.as_bytes())?;
            file.write_all(&[0])?;
            let keymap = unsafe {
                (self.api.eis_device_new_keymap)(
                    object,
                    1,
                    file.as_raw_fd(),
                    self.configuration.keymap.len() + 1,
                )
            };
            anyhow::ensure!(!keymap.is_null(), "create EIS keyboard map");
            unsafe {
                (self.api.eis_keymap_add)(keymap);
                (self.api.eis_keymap_unref)(keymap);
            }
        }
        if caps.contains(&2) {
            for &bounds in &self.regions {
                let region = unsafe { (self.api.eis_device_new_region)(object) };
                anyhow::ensure!(!region.is_null(), "create EIS absolute region");
                let mapping = CString::new(mapping_id(bounds)).unwrap();
                unsafe {
                    (self.api.eis_region_set_size)(
                        region,
                        bounds.width as u32,
                        bounds.height as u32,
                    );
                    (self.api.eis_region_set_offset)(
                        region,
                        (bounds.x - self.offset.0) as u32,
                        (bounds.y - self.offset.1) as u32,
                    );
                    (self.api.eis_region_set_mapping_id)(region, mapping.as_ptr());
                    (self.api.eis_region_add)(region);
                    (self.api.eis_region_unref)(region);
                }
            }
        }
        unsafe {
            (self.api.eis_device_add)(object);
            if caps.contains(&4) {
                self.send_modifiers(object);
            }
            (self.api.eis_device_resume)(object);
        }
        Ok(())
    }

    fn send_modifiers(&self, object: Object) {
        let [depressed, latched, locked, group] = self.configuration.modifiers;
        unsafe {
            (self.api.eis_device_keyboard_send_xkb_modifiers)(
                object, depressed, latched, locked, group,
            );
        }
    }

    // Keep each emulated device's held state separate. A second device's
    // release cannot lift a button still held by the first one.
    fn normalize_frame(device: &mut Device, others: &[Device]) -> Vec<Input> {
        std::mem::take(&mut device.pending)
            .into_iter()
            .filter(|input| match *input {
                Input::Key { code, pressed } => {
                    let changed = if pressed {
                        device.keys.insert(code)
                    } else {
                        device.keys.remove(&code)
                    };
                    changed && !others.iter().any(|d| d.keys.contains(&code))
                }
                Input::Button { button, pressed } => {
                    let changed = if pressed {
                        device.buttons.insert(button)
                    } else {
                        device.buttons.remove(&button)
                    };
                    changed && !others.iter().any(|d| d.buttons.contains(&button))
                }
                _ => true,
            })
            .collect()
    }

    fn release(
        device: &mut Device,
        others: &[Device],
        control: &mut remote::Control,
    ) -> Result<()> {
        device.pending.clear();
        let releases = std::mem::take(&mut device.keys)
            .into_iter()
            .filter(|code| !others.iter().any(|d| d.keys.contains(code)))
            .map(|code| Input::Key {
                code,
                pressed: false,
            })
            .chain(
                std::mem::take(&mut device.buttons)
                    .into_iter()
                    .filter(|button| !others.iter().any(|d| d.buttons.contains(button)))
                    .map(|button| Input::Button {
                        button,
                        pressed: false,
                    }),
            )
            .collect::<Vec<_>>();
        for chunk in releases.chunks(input_stream::MAX_EVENTS) {
            control.send(chunk.to_vec())?;
        }
        Ok(())
    }

    fn retire_devices(&mut self, control: &mut remote::Control) -> Result<()> {
        let mut failure = None;
        while let Some(mut device) = self.devices.pop() {
            if let Err(error) = Self::release(&mut device, &self.devices, control) {
                failure.get_or_insert(error);
            }
            unsafe {
                (self.api.eis_device_remove)(device.object);
                (self.api.eis_device_unref)(device.object);
            }
        }
        failure.map_or(Ok(()), Err)
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        for device in self.devices.drain(..) {
            unsafe {
                (self.api.eis_device_remove)(device.object);
                (self.api.eis_device_unref)(device.object);
            }
        }
        unsafe {
            (self.api.eis_unref)(self.context);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device() -> Device {
        Device {
            object: std::ptr::null_mut(),
            caps: vec![32],
            emulating: true,
            pending: vec![],
            keys: BTreeSet::new(),
            buttons: BTreeSet::new(),
        }
    }

    #[test]
    fn a_second_emulated_device_cannot_release_the_first_devices_button() {
        let mut first = device();
        let mut second = device();
        first.pending.push(Input::Button {
            button: 272,
            pressed: true,
        });
        assert_eq!(
            Server::normalize_frame(&mut first, &[]),
            vec![Input::Button {
                button: 272,
                pressed: true
            }]
        );
        second.pending.push(Input::Button {
            button: 272,
            pressed: true,
        });
        assert!(Server::normalize_frame(&mut second, std::slice::from_ref(&first)).is_empty());
        first.pending.push(Input::Button {
            button: 272,
            pressed: false,
        });
        assert!(Server::normalize_frame(&mut first, std::slice::from_ref(&second)).is_empty());
        second.pending.push(Input::Button {
            button: 272,
            pressed: false,
        });
        assert_eq!(
            Server::normalize_frame(&mut second, std::slice::from_ref(&first)),
            vec![Input::Button {
                button: 272,
                pressed: false
            }]
        );
    }
}
