//! Pure translation of X11 pointer values; shared by the wire and injected tests.
use super::{AxisScroll, AxisSource, PointerEventKind};
use seeddesk_app_ui::x11::x11rb::protocol::xinput::{self, DeviceClassData, Fp3232};
use std::collections::BTreeMap;

pub(super) fn fixed(value: Fp3232) -> f64 {
    f64::from(value.integral) + f64::from(value.frac) / 4294967296.0
}

pub(super) fn button(detail: u32, time: u32, down: bool) -> Option<PointerEventKind> {
    if (4..=7).contains(&detail) {
        if !down {
            return None;
        }
        let detent = if matches!(detail, 4 | 6) { -1 } else { 1 };
        let scroll = AxisScroll {
            absolute: f64::from(detent) * 15.0,
            discrete: detent,
            value120: detent * 120,
            relative_direction: None,
            stop: false,
        };
        let (horizontal, vertical) = if detail >= 6 {
            (scroll, AxisScroll::default())
        } else {
            (AxisScroll::default(), scroll)
        };
        return Some(PointerEventKind::Axis {
            time,
            horizontal,
            vertical,
            source: Some(AxisSource::Wheel),
        });
    }
    let button = match detail {
        1 => super::BTN_LEFT,
        2 => super::BTN_MIDDLE,
        3 => super::BTN_RIGHT,
        8 => super::BTN_SIDE,
        9 => super::BTN_EXTRA,
        _ => return None,
    };
    Some(if down {
        PointerEventKind::Press {
            time,
            button,
            serial: time,
        }
    } else {
        PointerEventKind::Release {
            time,
            button,
            serial: time,
        }
    })
}

struct ScrollAxis {
    horizontal: bool,
    increment: f64,
    value: Option<f64>,
}
#[derive(Default)]
pub(super) struct Scrolling {
    axes: BTreeMap<(u16, u16), ScrollAxis>,
}
impl Scrolling {
    pub fn devices(&mut self, devices: &[xinput::XIDeviceInfo]) {
        self.axes.clear();
        for device in devices {
            for class in &device.classes {
                if let DeviceClassData::Scroll(scroll) = &class.data {
                    let increment = fixed(scroll.increment);
                    if increment == 0.0 || !increment.is_finite() {
                        continue;
                    }
                    let value = device.classes.iter().find_map(|class| match &class.data {
                        DeviceClassData::Valuator(axis) if axis.number == scroll.number => {
                            Some(fixed(axis.value))
                        }
                        _ => None,
                    });
                    self.axes.insert(
                        (device.deviceid, scroll.number),
                        ScrollAxis {
                            horizontal: scroll.scroll_type == xinput::ScrollType::HORIZONTAL,
                            increment,
                            value,
                        },
                    );
                }
            }
        }
    }
    pub fn emulated(&self, source: u16, button: u32) -> bool {
        (4..=7).contains(&button)
            && self
                .axes
                .iter()
                .any(|((device, _), axis)| *device == source && axis.horizontal == (button >= 6))
    }
    pub fn motion(
        &mut self,
        source: u16,
        mask: &[u32],
        values: &[Fp3232],
        time: u32,
    ) -> Option<PointerEventKind> {
        let mut values = values.iter();
        let mut horizontal = AxisScroll::default();
        let mut vertical = AxisScroll::default();
        for (word, mask) in mask.iter().enumerate() {
            for bit in 0..32 {
                if mask & (1 << bit) != 0 {
                    let value = values.next()?;
                    if let Some(axis) = self.axes.get_mut(&(source, (word * 32 + bit) as u16)) {
                        let value = fixed(*value);
                        let previous = axis.value.replace(value);
                        if let Some(previous) = previous {
                            let scroll = if axis.horizontal {
                                &mut horizontal
                            } else {
                                &mut vertical
                            };
                            scroll.absolute += (value - previous) / axis.increment * 15.0;
                        }
                    }
                }
            }
        }
        (horizontal.absolute != 0.0 || vertical.absolute != 0.0).then_some(PointerEventKind::Axis {
            time,
            horizontal,
            vertical,
            source: Some(AxisSource::Continuous),
        })
    }
}

pub(super) fn relative(mask: &[u32], values: &[Fp3232]) -> [f64; 2] {
    let mut delta = [0.0; 2];
    let mut values = values.iter();
    for (axis, delta) in delta.iter_mut().enumerate() {
        if mask.first().is_some_and(|mask| mask & (1 << axis) != 0) {
            if let Some(value) = values.next() {
                *delta = fixed(*value);
            }
        }
    }
    delta
}
