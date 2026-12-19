use super::super::x11_input::{self, Scrolling};
use super::*;

#[test]
fn session_choice_respects_wayland_and_does_not_need_a_seeddesk_session() {
    assert!(select(Some("x11"), true, true));
    assert!(select(None, true, false));
    assert!(!select(Some("wayland"), true, true));
    assert!(!select(None, true, true));
    assert!(!select(None, false, false));
}

#[test]
fn a_wayland_desktop_without_frames_or_pointer_shapes_gets_an_x11_window() {
    let seeddesk = [
        "wl_compositor",
        "zxdg_decoration_manager_v1",
        "wp_cursor_shape_manager_v1",
    ];
    assert!(!falls_back(seeddesk.into_iter(), true));
    // GNOME: pointer shapes, but no frames for Wayland windows.
    let gnome = ["wl_compositor", "wp_cursor_shape_manager_v1"];
    assert!(falls_back(gnome.into_iter(), true));
    let framed = ["wl_compositor", "zxdg_decoration_manager_v1"];
    assert!(falls_back(framed.into_iter(), true));
    // Without an X server there is nothing better to open.
    assert!(!falls_back(gnome.into_iter(), false));
}

#[test]
fn invalid_dpi_is_bounded_and_desktop_scaling_uses_logical_pixels() {
    assert_eq!(dpi_scale(Some(192.0)), 2);
    assert_eq!(dpi_scale(Some(96.0)), 1);
    assert_eq!(dpi_scale(Some(f64::NAN)), 1);
    assert_eq!(dpi_scale(Some(f64::INFINITY)), 1);
    assert_eq!(dpi_scale(Some(0.0)), 1);
    assert_eq!(dpi_scale(Some(99999.0)), super::super::MAXIMUM_SCALE);
}

#[test]
fn core_buttons_use_linux_codes_and_wheel_releases_do_not_scroll_twice() {
    assert!(matches!(
        x11_input::button(1, 7, true),
        Some(PointerEventKind::Press {
            button: super::super::BTN_LEFT,
            serial: 7,
            ..
        })
    ));
    assert!(matches!(
        x11_input::button(3, 8, false),
        Some(PointerEventKind::Release {
            button: super::super::BTN_RIGHT,
            ..
        })
    ));
    assert!(
        matches!(x11_input::button(4, 9, true), Some(PointerEventKind::Axis { vertical, .. }) if vertical.value120 == -120 && vertical.discrete == -1)
    );
    assert!(x11_input::button(4, 10, false).is_none());
    assert!(x11_input::button(32, 10, true).is_none());
}

#[test]
fn smooth_scroll_uses_device_valuators_and_suppresses_its_emulated_wheel() {
    use xinput::{DeviceClass, DeviceClassData as Data, Fp3232 as Fixed};
    let fixed = |integral| Fixed { integral, frac: 0 };
    let device = xinput::XIDeviceInfo {
        deviceid: 12,
        type_: xinput::DeviceType::SLAVE_POINTER,
        attachment: 2,
        enabled: true,
        name: Vec::new(),
        classes: vec![
            DeviceClass {
                len: 0,
                sourceid: 12,
                data: Data::Valuator(xinput::DeviceClassDataValuator {
                    number: 2,
                    label: 0,
                    min: fixed(0),
                    max: fixed(0),
                    value: fixed(10),
                    resolution: 0,
                    mode: xinput::ValuatorMode::ABSOLUTE,
                }),
            },
            DeviceClass {
                len: 0,
                sourceid: 12,
                data: Data::Scroll(xinput::DeviceClassDataScroll {
                    number: 2,
                    scroll_type: xinput::ScrollType::VERTICAL,
                    flags: 0u32.into(),
                    increment: fixed(2),
                }),
            },
        ],
    };
    let mut scrolling = Scrolling::default();
    scrolling.devices(&[device]);
    assert!(scrolling.emulated(12, 4));
    assert!(!scrolling.emulated(12, 6));
    assert!(!scrolling.emulated(13, 4));
    assert!(
        matches!(scrolling.motion(12,&[4],&[fixed(11)],9), Some(PointerEventKind::Axis { vertical,.. }) if vertical.absolute == 7.5 && vertical.discrete == 0)
    );
    assert!(scrolling.motion(12, &[4], &[fixed(11)], 10).is_none());
    assert!(
        matches!(scrolling.motion(12,&[4],&[fixed(9)],11), Some(PointerEventKind::Axis { vertical,.. }) if vertical.absolute == -15.0)
    );
    scrolling.devices(&[]);
    assert!(!scrolling.emulated(12, 4));
}

#[test]
fn relative_motion_handles_missing_axes_and_signed_fractional_values() {
    let value = xinput::Fp3232 {
        integral: -1,
        frac: 1 << 31,
    };
    assert_eq!(x11_input::relative(&[2], &[value]), [0.0, -0.5]);
    assert_eq!(x11_input::relative(&[3], &[value, value]), [-0.5, -0.5]);
    assert_eq!(x11_input::relative(&[], &[]), [0.0, 0.0]);
}

#[test]
fn pinch_updates_emit_each_step_once_and_the_shared_view_accumulates_it() {
    use crate::{geom::Rect, shell::Pinch};
    use seeddesk_app_widgets::zoom_pan::{Axes, Setup, ZoomPan};
    for window_scale in [1, 2] {
        for deltas in [[10, 10, 10], [10, 0, -10]] {
            let area = Rect::new(0, 0, 400, 300);
            let mut view = ZoomPan::new(Setup::new(Axes::Together, 0.1, 10.0));
            let initial = view.place(area, None);
            let point = initial.to_window((0.0, 0.0));
            view.pinch(&initial, &Pinch::Began { at: (100.0, 100.0) });
            for delta in deltas {
                let step = pinch_step(
                    delta * 65536 * window_scale,
                    0,
                    65536,
                    f64::from(window_scale),
                );
                assert_eq!(
                    step,
                    Pinch::Moved {
                        scale: 1.0,
                        moved: (f64::from(delta), 0.0)
                    }
                );
                view.pinch(&view.place(area, None), &step);
            }
            let final_place = view.place(area, None);
            let after = final_place.to_window((0.0, 0.0));
            assert_eq!(after.0 - point.0, f64::from(deltas.iter().sum::<i32>()));
            assert_eq!(after.1, point.1);
            view.pinch(&final_place, &Pinch::Ended { cancelled: false });
            assert_eq!(view.place(area, None).to_window((0.0, 0.0)), after);
        }
    }
}
