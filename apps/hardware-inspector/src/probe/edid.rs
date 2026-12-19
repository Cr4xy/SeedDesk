//! Parses only the 128-byte base EDID block (skipping CTA-861 extension blocks) because monitor
//! identity, serial, and preferred timing live in the base descriptor blocks rather than sysfs.

pub const BLOCK_BYTES: usize = 128;

const HEADER: [u8; 8] = [0x00, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x00];

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Edid {
    /// The three-letter PNP identifier of whoever made the panel.
    pub manufacturer: String,
    pub product_code: u16,
    pub serial_number: u32,
    pub model_name: Option<String>,
    /// The serial as text, which is a different field from the number above and
    /// is the one printed on the back of the case.
    pub serial_text: Option<String>,
    pub week: Option<u8>,
    pub year: Option<u16>,
    pub version: (u8, u8),
    pub digital: bool,
    /// The panel's size in millimetres, from its preferred timing when it gave
    /// one and from the coarse centimetre fields otherwise.
    pub width_mm: Option<u32>,
    pub height_mm: Option<u32>,
    pub preferred: Option<Timing>,
    pub extensions: u8,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Timing {
    pub width: u32,
    pub height: u32,
    /// In hertz, to the tenth, so that 59.94 does not read as 60.
    pub refresh_decihertz: u32,
    pub interlaced: bool,
    /// Derived from the unrounded timing, not half the rounded field rate.
    pub frame_decihertz: u32,
}

impl Timing {
    pub fn describe(&self) -> String {
        if self.interlaced {
            return format!(
                "{}\u{d7}{} interlaced at {}.{} fields per second ({}.{} frames per second)",
                self.width,
                self.height,
                self.refresh_decihertz / 10,
                self.refresh_decihertz % 10,
                self.frame_decihertz / 10,
                self.frame_decihertz % 10
            );
        }
        format!(
            "{}\u{d7}{} at {}.{} Hz",
            self.width,
            self.height,
            self.refresh_decihertz / 10,
            self.refresh_decihertz % 10
        )
    }
}

impl Edid {
    /// Returns None if the header or length is invalid; unplugged connectors (empty), VMs (all
    /// zeroes), and damaged monitors must not produce an invented display name.
    pub fn parse(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < BLOCK_BYTES || bytes[..8] != HEADER {
            return None;
        }
        if !checksum_holds(&bytes[..BLOCK_BYTES]) {
            return None;
        }
        let manufacturer = manufacturer(u16::from_be_bytes([bytes[8], bytes[9]]))?;
        let mut edid = Self {
            manufacturer,
            product_code: u16::from_le_bytes([bytes[10], bytes[11]]),
            serial_number: u32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]),
            model_name: None,
            serial_text: None,
            week: Some(bytes[16]).filter(|week| (1..=54).contains(week)),
            year: (bytes[17] > 0).then(|| u16::from(bytes[17]) + 1990),
            version: (bytes[18], bytes[19]),
            digital: bytes[20] & 0x80 != 0,
            width_mm: (bytes[21] > 0).then(|| u32::from(bytes[21]) * 10),
            height_mm: (bytes[22] > 0).then(|| u32::from(bytes[22]) * 10),
            preferred: None,
            extensions: bytes[126],
        };
        for index in 0..4 {
            let start = 54 + index * 18;
            let descriptor = &bytes[start..start + 18];
            if descriptor[0] == 0 && descriptor[1] == 0 && descriptor[2] == 0 {
                match descriptor[3] {
                    0xfc => edid.model_name = descriptor_text(descriptor),
                    0xff => edid.serial_text = descriptor_text(descriptor),
                    _ => {}
                }
            } else if edid.preferred.is_none() {
                edid.preferred = timing(descriptor);
                if let Some((width, height)) = timing_size_mm(descriptor) {
                    edid.width_mm = Some(width);
                    edid.height_mm = Some(height);
                }
            }
        }
        Some(edid)
    }

    pub fn name(&self) -> String {
        match &self.model_name {
            Some(name) => format!("{} {name}", self.manufacturer),
            None => format!("{} {:04X}", self.manufacturer, self.product_code),
        }
    }

    pub fn diagonal_inches(&self) -> Option<f64> {
        let width = f64::from(self.width_mm?);
        let height = f64::from(self.height_mm?);
        let diagonal = (width * width + height * height).sqrt() / 25.4;
        (diagonal > 0.0).then_some(diagonal)
    }
}

/// Every EDID block ends with the byte that makes the block sum to zero.
fn checksum_holds(block: &[u8]) -> bool {
    block.iter().fold(0_u8, |sum, byte| sum.wrapping_add(*byte)) == 0
}

/// The three letters packed into the manufacturer field, five bits each, with
/// `A` as one.
fn manufacturer(packed: u16) -> Option<String> {
    let letter = |shift: u16| {
        let value = ((packed >> shift) & 0x1f) as u8;
        (1..=26)
            .contains(&value)
            .then(|| char::from(b'A' + value - 1))
    };
    Some([letter(10)?, letter(5)?, letter(0)?].iter().collect())
}

/// The text in one descriptor block, which runs to a line feed or to the end of
/// the block and is padded with spaces.
fn descriptor_text(descriptor: &[u8]) -> Option<String> {
    let body = &descriptor[5..18];
    let end = body
        .iter()
        .position(|byte| *byte == 0x0a)
        .unwrap_or(body.len());
    let text: String = body[..end]
        .iter()
        .map(|byte| char::from(*byte))
        .filter(|character| !character.is_control())
        .collect();
    crate::format::tidy(&text)
}

fn timing(descriptor: &[u8]) -> Option<Timing> {
    let clock = u32::from(u16::from_le_bytes([descriptor[0], descriptor[1]]));
    if clock == 0 {
        return None;
    }
    let width = u32::from(descriptor[2]) | (u32::from(descriptor[4] & 0xf0) << 4);
    let horizontal_blank = u32::from(descriptor[3]) | (u32::from(descriptor[4] & 0x0f) << 8);
    let mut height = u32::from(descriptor[5]) | (u32::from(descriptor[7] & 0xf0) << 4);
    let vertical_blank = u32::from(descriptor[6]) | (u32::from(descriptor[7] & 0x0f) << 8);
    let interlaced = descriptor[17] & 0x80 != 0;
    let field_height = interlaced
        && matches!(
            (width, height),
            (1920, 540) | (720 | 1440 | 2880, 240 | 288)
        );
    let vertical_total = if field_height {
        let total = 2 * (height + vertical_blank) + 1;
        height *= 2;
        total
    } else {
        height + vertical_blank
    };
    let total = u64::from(width + horizontal_blank) * u64::from(vertical_total);
    if width == 0 || height == 0 || total == 0 {
        return None;
    }
    // EDID pixel clock is in 10 kHz units; * 10 produces decihertz.
    let numerator = u64::from(clock) * 10_000 * 10;
    let frames = (numerator + total / 2) / total;
    let refresh = (numerator * if interlaced { 2 } else { 1 } + total / 2) / total;
    Some(Timing {
        width,
        height,
        refresh_decihertz: u32::try_from(refresh).ok()?,
        interlaced,
        frame_decihertz: u32::try_from(frames).ok()?,
    })
}

/// The panel size in millimetres out of one detailed timing descriptor, which
/// is ten times more exact than the centimetre fields near the top of the block.
fn timing_size_mm(descriptor: &[u8]) -> Option<(u32, u32)> {
    let width = u32::from(descriptor[12]) | (u32::from(descriptor[14] & 0xf0) << 4);
    let height = u32::from(descriptor[13]) | (u32::from(descriptor[14] & 0x0f) << 8);
    (width > 0 && height > 0).then_some((width, height))
}

#[cfg(test)]
pub mod tests {
    use super::{Edid, BLOCK_BYTES};

    /// One EDID built byte by byte, so that the parser is read against the
    /// layout rather than against another copy of itself.
    pub fn block() -> Vec<u8> {
        let mut bytes = vec![0_u8; BLOCK_BYTES];
        bytes[..8].copy_from_slice(&[0x00, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x00]);
        let packed: u16 = ((b'D' - b'A' + 1) as u16) << 10
            | ((b'E' - b'A' + 1) as u16) << 5
            | (b'L' - b'A' + 1) as u16;
        bytes[8..10].copy_from_slice(&packed.to_be_bytes());
        bytes[10..12].copy_from_slice(&0xa1b2_u16.to_le_bytes());
        bytes[12..16].copy_from_slice(&0x1234_5678_u32.to_le_bytes());
        bytes[16] = 24; // week
        bytes[17] = 34; // 2024
        bytes[18] = 1;
        bytes[19] = 4;
        bytes[20] = 0xa5; // digital
        bytes[21] = 80; // 80 cm across
        bytes[22] = 34;

        // First descriptor: preferred timing 3440x1440 at 59.97 Hz, written directly from
        // parameters rather than reusing parser logic.
        let (width, horizontal_blank): (u32, u32) = (3440, 160);
        let (height, vertical_blank): (u32, u32) = (1440, 41);
        let (width_mm, height_mm): (u32, u32) = (797, 334);
        let detailed = &mut bytes[54..72];
        detailed[0..2].copy_from_slice(&31_975_u16.to_le_bytes()); // 319.75 MHz
        detailed[2] = (width & 0xff) as u8;
        detailed[3] = (horizontal_blank & 0xff) as u8;
        detailed[4] = (((width >> 4) & 0xf0) | ((horizontal_blank >> 8) & 0x0f)) as u8;
        detailed[5] = (height & 0xff) as u8;
        detailed[6] = (vertical_blank & 0xff) as u8;
        detailed[7] = (((height >> 4) & 0xf0) | ((vertical_blank >> 8) & 0x0f)) as u8;
        detailed[12] = (width_mm & 0xff) as u8;
        detailed[13] = (height_mm & 0xff) as u8;
        detailed[14] = (((width_mm >> 4) & 0xf0) | ((height_mm >> 8) & 0x0f)) as u8;

        let name = &mut bytes[72..90];
        name[3] = 0xfc;
        name[5..5 + 8].copy_from_slice(b"AW3423DW");
        name[13] = 0x0a;
        for byte in &mut name[14..18] {
            *byte = b' ';
        }

        let serial = &mut bytes[90..108];
        serial[3] = 0xff;
        serial[5..5 + 7].copy_from_slice(b"ABC1234");
        serial[12] = 0x0a;

        bytes[126] = 1; // one extension block follows
        let sum = bytes[..127]
            .iter()
            .fold(0_u8, |sum, byte| sum.wrapping_add(*byte));
        bytes[127] = (256_u16 - u16::from(sum)) as u8;
        bytes
    }

    #[test]
    fn a_monitor_names_itself_its_maker_and_when_it_was_made() {
        let edid = Edid::parse(&block()).expect("a valid EDID");
        assert_eq!(edid.manufacturer, "DEL");
        assert_eq!(edid.product_code, 0xa1b2);
        assert_eq!(edid.serial_number, 0x1234_5678);
        assert_eq!(edid.model_name.as_deref(), Some("AW3423DW"));
        assert_eq!(edid.serial_text.as_deref(), Some("ABC1234"));
        assert_eq!(edid.name(), "DEL AW3423DW");
        assert_eq!(edid.week, Some(24));
        assert_eq!(edid.year, Some(2024));
        assert_eq!(edid.version, (1, 4));
        assert!(edid.digital);
        assert_eq!(edid.extensions, 1);
    }

    #[test]
    fn the_preferred_timing_is_read_out_of_its_packed_high_bits() {
        let edid = Edid::parse(&block()).expect("a valid EDID");
        let preferred = edid.preferred.expect("a preferred timing");
        assert_eq!((preferred.width, preferred.height), (3440, 1440));
        assert_eq!(
            preferred.describe(),
            "3440\u{d7}1440 at 60.0 Hz",
            "319.75 MHz over 3600 by 1481 is 59.97 Hz, which reads as 60.0"
        );
    }

    // MIT fixtures written here, byte by byte; no external EDID data.
    #[test]
    fn interlaced_field_height_and_frame_rate_are_decoded_before_rounding() {
        // 74.25 MHz, 1920 + 280 pixels, 540 + 22 lines per field.
        let mut descriptor = [
            1, 29, 128, 24, 113, 28, 22, 32, 0, 0, 0, 0, 0, 0, 0, 0, 0, 128,
        ];
        let mode = super::timing(&descriptor).unwrap();
        assert_eq!(
            mode.describe(),
            "1920×1080 interlaced at 60.0 fields per second (30.0 frames per second)"
        );
        // 74.14 MHz: 59.911 fields and 29.956 frames per second.
        descriptor[0..2].copy_from_slice(&7414_u16.to_le_bytes());
        assert_eq!(
            super::timing(&descriptor).unwrap().describe(),
            "1920×1080 interlaced at 59.9 fields per second (30.0 frames per second)"
        );
        descriptor[17] = 0;
        let progressive = super::timing(&descriptor).unwrap();
        assert_eq!(progressive.height, 540);
        assert!(!progressive.interlaced);
        assert_eq!(progressive.describe(), "1920×540 at 60.0 Hz");
    }

    #[test]
    fn only_standard_field_heights_are_expanded() {
        // Each literal gives active/blank bytes and packed high bits.
        for (horizontal, vertical, expected) in [
            ([208, 138, 32], [240, 22, 0], (720, 480)),
            ([160, 20, 81], [240, 22, 0], (1440, 480)),
            ([64, 40, 178], [240, 22, 0], (2880, 480)),
            ([208, 144, 32], [32, 24, 16], (720, 576)),
            ([160, 32, 81], [32, 24, 16], (1440, 576)),
            ([64, 64, 178], [32, 24, 16], (2880, 576)),
            ([0, 64, 65], [0, 32, 48], (1024, 768)),
            ([128, 24, 113], [56, 45, 64], (1920, 1080)),
        ] {
            let mut descriptor = [0_u8; 18];
            descriptor[..2].copy_from_slice(&2700_u16.to_le_bytes());
            descriptor[2..5].copy_from_slice(&horizontal);
            descriptor[5..8].copy_from_slice(&vertical);
            descriptor[17] = 128;
            let mode = super::timing(&descriptor).unwrap();
            assert_eq!((mode.width, mode.height), expected);
            assert!(mode.interlaced);
        }
    }

    #[test]
    fn the_panel_size_comes_from_the_timing_rather_than_the_coarse_centimetres() {
        let edid = Edid::parse(&block()).expect("a valid EDID");
        assert_eq!(edid.width_mm, Some(797));
        assert_eq!(edid.height_mm, Some(334));
        let diagonal = edid.diagonal_inches().expect("a diagonal");
        assert!(
            (diagonal - 34.0).abs() < 0.2,
            "a 34-inch ultrawide measured {diagonal:.1} inches"
        );
    }

    #[test]
    fn a_monitor_with_no_name_descriptor_is_named_by_its_product_code() {
        let mut bytes = block();
        bytes[72 + 3] = 0x00;
        let sum = bytes[..127]
            .iter()
            .fold(0_u8, |sum, byte| sum.wrapping_add(*byte));
        bytes[127] = (256_u16 - u16::from(sum)) as u8;
        let edid = Edid::parse(&bytes).expect("a valid EDID");
        assert_eq!(edid.model_name, None);
        assert_eq!(edid.name(), "DEL A1B2");
    }

    #[test]
    fn nothing_that_is_not_an_edid_is_read_as_one() {
        assert_eq!(Edid::parse(&[]), None, "an unplugged connector");
        assert_eq!(Edid::parse(&[0; BLOCK_BYTES]), None, "a block of zeroes");
        assert_eq!(Edid::parse(&block()[..64]), None, "half a block");
        let mut damaged = block();
        damaged[40] ^= 0xff;
        assert_eq!(
            Edid::parse(&damaged),
            None,
            "a block whose checksum does not hold is not trusted"
        );
        let mut misnamed = block();
        misnamed[8] = 0x00;
        misnamed[9] = 0x00;
        let sum = misnamed[..127]
            .iter()
            .fold(0_u8, |sum, byte| sum.wrapping_add(*byte));
        misnamed[127] = (256_u16 - u16::from(sum)) as u8;
        assert_eq!(
            Edid::parse(&misnamed),
            None,
            "a manufacturer that is not three letters is not a manufacturer"
        );
    }
}
