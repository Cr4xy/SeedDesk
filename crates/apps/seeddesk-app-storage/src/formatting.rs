//! Byte counts in the shared cached display preferences.
fn size_with(bytes: u64, binary: bool, write: impl Fn(f64, usize) -> String) -> String {
    let base = if binary { 1024.0 } else { 1000.0 };
    let units: &[&str] = if binary {
        &["B", "KiB", "MiB", "GiB", "TiB", "PiB"]
    } else {
        &["B", "kB", "MB", "GB", "TB", "PB"]
    };
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= base && unit + 1 < units.len() {
        value /= base;
        unit += 1;
    }
    let places = usize::from(unit > 0 && value < 10.0 && (!binary || unit > 1));
    format!("{} {}", write(value, places), units[unit])
}
pub fn size(bytes: u64) -> String {
    size_with(bytes, false, |value, places| {
        seeddesk_locale::presentation::preferences().decimal(value, places)
    })
}
pub fn binary_size(bytes: u64) -> String {
    size_with(bytes, true, |value, places| {
        seeddesk_locale::presentation::preferences().decimal(value, places)
    })
}
pub fn size_fixed(bytes: u64, binary: bool) -> String {
    size_with(bytes, binary, |value, places| format!("{value:.places$}"))
}
