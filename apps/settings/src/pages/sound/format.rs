//! Numbers and machine identifiers as the short lines this window shows them
//! in.

use seeddesk_app_services::device_controls::Unit;
use seeddesk_app_services::regional;
use seeddesk_sound::protocol::{channel_name, sample_format_name, DeviceInfo, StreamInfo};
use seeddesk_sound::wire::SampleSpec;

#[must_use]
pub fn percent(value: i32) -> String {
    format!("{} %", regional::integer(value))
}

/// A device's own number as the window writes it: `value` counts units of
/// `10^-decimals`, and only the decimal places it needs are written.
#[must_use]
pub fn reading(value: i64, decimals: u8, unit: Unit) -> String {
    let scale = 10_i64.pow(u32::from(decimals.min(9)));
    let whole = value / scale;
    let fraction = (value % scale).unsigned_abs();
    let number = if fraction == 0 {
        regional::integer(whole)
    } else {
        let digits = format!("{fraction:0width$}", width = usize::from(decimals));
        let sign = if value < 0 && whole == 0 { "-" } else { "" };
        regional::number_text(
            &format!("{sign}{whole}.{}", digits.trim_end_matches('0')),
            false,
        )
    };
    match unit {
        Unit::None => number,
        Unit::Percent => format!("{number} %"),
        Unit::Decibel => format!("{number} dB"),
    }
}

#[must_use]
pub fn balance(value: i32) -> String {
    let lean = value - 100;
    match lean {
        0 => crate::service_locale::text("Centre").to_owned(),
        _ if lean < 0 => format!("L {}", -lean),
        _ => format!("R {lean}"),
    }
}

#[must_use]
pub fn sample_spec(spec: SampleSpec) -> String {
    if spec.rate == 0 || spec.channels == 0 {
        return String::new();
    }
    let format = sample_format_name(spec.format);
    let channels = match spec.channels {
        1 => crate::service_locale::text("mono").to_owned(),
        2 => crate::service_locale::text("stereo").to_owned(),
        count => crate::service_locale::format(
            "{value} channels",
            &[("value", &(regional::integer(count)).to_string())],
        ),
    };
    let rate = kilohertz(spec.rate);
    if format.is_empty() {
        format!("{channels} {rate}")
    } else {
        format!("{channels} {rate} {format}")
    }
}

#[must_use]
pub fn kilohertz(rate: u32) -> String {
    let tenths = (u64::from(rate) + 50) / 100;
    let whole = tenths / 10;
    let tenth = tenths % 10;
    if tenth == 0 {
        format!("{} kHz", regional::integer(whole))
    } else {
        format!(
            "{} kHz",
            regional::number_text(&format!("{whole}.{tenth}"), false)
        )
    }
}

/// The speakers a device's channels are meant for, where saying so adds
/// anything. A plain stereo pair says nothing the shape has not already said.
#[must_use]
pub fn channel_map(positions: &[u8]) -> String {
    if positions.is_empty() || positions == [1, 2] || positions == [0] {
        return String::new();
    }
    let named = positions
        .iter()
        .map(|position| channel_name(*position))
        .collect::<Vec<_>>();
    named.join(", ")
}

/// What one of a device's channels is called: the speaker the server says it
/// is meant for, or its place among the device's channels where the server
/// names no speaker, so two such channels never read alike.
#[must_use]
pub fn channel(position: u8, offset: usize) -> String {
    let name = channel_name(position);
    if name == channel_name(u8::MAX) {
        format!("{name} {}", regional::integer(offset + 1))
    } else {
        name.to_owned()
    }
}

#[must_use]
pub fn device_detail(device: &DeviceInfo) -> String {
    let mut parts = vec![device.name.clone()];
    if let Some(bus) = device.property("device.bus") {
        parts.push(bus.to_uppercase());
    } else if let Some(driver) = &device.driver {
        parts.push(driver.trim_end_matches(".c").to_owned());
    }
    let shape = sample_spec(device.sample_spec);
    if !shape.is_empty() {
        parts.push(shape);
    }
    let speakers = channel_map(&device.channel_map);
    if !speakers.is_empty() {
        parts.push(speakers);
    }
    parts.join(" · ")
}

#[must_use]
pub fn stream_title(stream: &StreamInfo) -> String {
    let program = stream.application();
    match (program.is_empty(), stream.name.is_empty()) {
        (true, true) => crate::service_locale::text("A program").to_owned(),
        (true, false) => stream.name.clone(),
        (false, true) => program.to_owned(),
        (false, false) => format!("{program} — {}", stream.name),
    }
}

#[cfg(test)]
mod tests {
    use super::{
        balance, channel_map, device_detail, kilohertz, percent, reading, sample_spec, stream_title,
    };
    use seeddesk_app_services::device_controls::Unit;
    use seeddesk_sound::protocol::{DeviceInfo, StreamInfo};
    use seeddesk_sound::wire::SampleSpec;

    #[test]
    fn a_reading_is_written_the_way_a_person_says_it() {
        assert_eq!(percent(0), "0 %");
        assert_eq!(percent(150), "150 %");
        assert_eq!(balance(100), "Centre");
        assert_eq!(balance(0), "L 100");
        assert_eq!(balance(160), "R 60");
        assert_eq!(kilohertz(48000), "48 kHz");
        assert_eq!(kilohertz(44100), "44.1 kHz");
        assert_eq!(kilohertz(0), "0 kHz");
        assert_eq!(reading(2000, 2, Unit::Decibel), "20 dB");
        assert_eq!(reading(50, 2, Unit::Decibel), "0.5 dB");
        assert_eq!(reading(1_996, 2, Unit::Decibel), "19.96 dB");
        assert_eq!(reading(-5, 1, Unit::Decibel), "-0.5 dB");
        assert_eq!(reading(40, 0, Unit::Percent), "40 %");
        assert_eq!(reading(7, 0, Unit::None), "7");
    }

    #[test]
    fn a_shape_says_the_channels_the_rate_and_the_sample() {
        assert_eq!(
            sample_spec(SampleSpec {
                format: 3,
                channels: 2,
                rate: 44100
            }),
            "stereo 44.1 kHz 16-bit"
        );
        assert_eq!(
            sample_spec(SampleSpec {
                format: 200,
                channels: 1,
                rate: 16000
            }),
            "mono 16 kHz"
        );
        assert_eq!(
            sample_spec(SampleSpec {
                format: 5,
                channels: 6,
                rate: 48000
            }),
            "6 channels 48 kHz 32-bit float"
        );
        assert!(sample_spec(SampleSpec::default()).is_empty());
    }

    #[test]
    fn the_speakers_are_named_only_where_naming_them_says_something() {
        assert!(channel_map(&[]).is_empty());
        assert!(channel_map(&[1, 2]).is_empty(), "an ordinary stereo pair");
        assert!(channel_map(&[0]).is_empty(), "an ordinary mono device");
        assert_eq!(
            channel_map(&[1, 2, 7]),
            "Front left, Front right, Subwoofer"
        );
    }

    #[test]
    fn a_devices_second_line_states_what_the_machine_calls_it() {
        let device = DeviceInfo {
            name: "alsa_output.pci-0000_00_1f.3.analog-stereo".to_owned(),
            driver: Some("module-alsa-card.c".to_owned()),
            sample_spec: SampleSpec {
                format: 3,
                channels: 2,
                rate: 48000,
            },
            channel_map: vec![1, 2],
            properties: vec![("device.bus".to_owned(), "pci".to_owned())],
            ..DeviceInfo::default()
        };
        assert_eq!(
            device_detail(&device),
            "alsa_output.pci-0000_00_1f.3.analog-stereo · PCI · stereo 48 kHz 16-bit"
        );

        let without_bus = DeviceInfo {
            properties: Vec::new(),
            ..device
        };
        assert!(
            device_detail(&without_bus).contains("module-alsa-card"),
            "a device with no bus says what drives it instead"
        );
    }

    #[test]
    fn a_stream_is_named_after_the_program_that_owns_it() {
        let stream = StreamInfo {
            name: "Ein Lied".to_owned(),
            properties: vec![("application.name".to_owned(), "Firefox".to_owned())],
            ..StreamInfo::default()
        };
        assert_eq!(stream_title(&stream), "Firefox — Ein Lied");
        assert_eq!(
            stream_title(&StreamInfo {
                properties: Vec::new(),
                ..stream.clone()
            }),
            "Ein Lied"
        );
        assert_eq!(
            stream_title(&StreamInfo {
                name: String::new(),
                ..stream
            }),
            "Firefox"
        );
        assert_eq!(stream_title(&StreamInfo::default()), "A program");
    }
}
