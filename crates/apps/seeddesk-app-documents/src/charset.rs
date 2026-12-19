//! Web/mail charset decoder: ISO-8859-1 and US-ASCII map to windows-1252 (for C1 printable chars
//! like 0x92), tables come from Python codecs, and valid UTF-8 overrides non-UTF-16 labels because
//! stale headers outnumber accidental UTF-8 in Latin-1.
//! Unknown labels fall back to lossy UTF-8 so readable parts remain intact.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Charset {
    Utf8,
    Windows1252,
    Latin9,
    Latin2,
    Windows1250,
    Windows1251,
    Koi8R,
    Utf16Le,
    Utf16Be,
    /// UTF-16 with its byte order left to a byte-order mark.
    Utf16,
}

fn charset_of(label: &str) -> Option<Charset> {
    let label = label.trim().trim_matches(['"', '\'']).to_ascii_lowercase();
    Some(match label.as_str() {
        "utf-8" | "utf8" | "unicode-1-1-utf-8" => Charset::Utf8,
        "iso-8859-1" | "iso8859-1" | "iso_8859-1" | "latin1" | "latin-1" | "l1" | "cp819"
        | "iso-ir-100" | "windows-1252" | "cp1252" | "x-cp1252" | "us-ascii" | "ascii"
        | "ansi_x3.4-1968" | "iso646-us" => Charset::Windows1252,
        "iso-8859-15" | "iso8859-15" | "iso_8859-15" | "latin-9" | "latin9" | "l9" => {
            Charset::Latin9
        }
        "iso-8859-2" | "iso8859-2" | "iso_8859-2" | "latin2" | "latin-2" | "l2" => Charset::Latin2,
        "windows-1250" | "cp1250" | "x-cp1250" => Charset::Windows1250,
        "windows-1251" | "cp1251" | "x-cp1251" => Charset::Windows1251,
        "koi8-r" | "koi8r" | "koi8" => Charset::Koi8R,
        "utf-16le" => Charset::Utf16Le,
        "utf-16be" => Charset::Utf16Be,
        "utf-16" | "utf16" => Charset::Utf16,
        _ => return None,
    })
}

#[must_use]
pub fn is_known(label: &str) -> bool {
    charset_of(label).is_some()
}

/// Decodes bytes under an optional charset label; when `label` is `None`, deviates from RFC 2045's
/// US-ASCII default and applies UTF-8-first decoding.
#[must_use]
pub fn decode(bytes: &[u8], label: Option<&str>) -> String {
    let charset = label.and_then(charset_of);
    match charset {
        Some(Charset::Utf16Le) => return utf16(bytes, u16::from_le_bytes),
        Some(Charset::Utf16Be) => return utf16(bytes, u16::from_be_bytes),
        Some(Charset::Utf16) => {
            if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
                return utf16(rest, u16::from_le_bytes);
            }
            if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
                return utf16(rest, u16::from_be_bytes);
            }
            // RFC 2781: with no mark, UTF-16 is big-endian.
            return utf16(bytes, u16::from_be_bytes);
        }
        _ => {}
    }
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    if bytes.is_ascii() {
        // Every character set this module knows agrees on the first half of
        // the table, so plain ASCII needs no table at all.
        return String::from_utf8_lossy(bytes).into_owned();
    }
    if let Ok(text) = std::str::from_utf8(bytes) {
        return text.to_owned();
    }
    let table = match charset {
        Some(Charset::Windows1252) => &WINDOWS_1252,
        Some(Charset::Latin9) => &ISO_8859_15,
        Some(Charset::Latin2) => &ISO_8859_2,
        Some(Charset::Windows1250) => &WINDOWS_1250,
        Some(Charset::Windows1251) => &WINDOWS_1251,
        Some(Charset::Koi8R) => &KOI8_R,
        Some(Charset::Utf8 | Charset::Utf16 | Charset::Utf16Le | Charset::Utf16Be) | None => {
            return String::from_utf8_lossy(bytes).into_owned();
        }
    };
    bytes
        .iter()
        .map(|&byte| {
            if byte < 0x80 {
                char::from(byte)
            } else {
                table[usize::from(byte - 0x80)]
            }
        })
        .collect()
}

/// Decodes a document with browser precedence: BOM first, explicit UTF-16 next (unmarked generic
/// UTF-16 defaults to big-endian), valid UTF-8 next, then `declared` or sniffed XML/`<meta>`
/// encoding.
/// Documents declaring UTF-16 in clearly non-UTF-16 bytes are read as UTF-8, matching browsers.
#[must_use]
pub fn decode_document(bytes: &[u8], declared: Option<&str>) -> String {
    if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return String::from_utf8_lossy(rest).into_owned();
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        return utf16(rest, u16::from_le_bytes);
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        return utf16(rest, u16::from_be_bytes);
    }
    if matches!(
        declared.and_then(charset_of),
        Some(Charset::Utf16 | Charset::Utf16Le | Charset::Utf16Be)
    ) {
        return decode(bytes, declared);
    }
    if let Ok(text) = std::str::from_utf8(bytes) {
        return text.to_owned();
    }
    let label = match declared {
        Some(declared) => Some(declared.to_owned()),
        None => sniffed(bytes).filter(|label| {
            !matches!(
                charset_of(label),
                Some(Charset::Utf16 | Charset::Utf16Le | Charset::Utf16Be)
            )
        }),
    };
    decode(bytes, label.as_deref())
}

#[must_use]
pub fn from_content_type(content_type: &str) -> Option<String> {
    content_type.split(';').skip(1).find_map(|parameter| {
        let (name, value) = parameter.split_once('=')?;
        name.trim()
            .eq_ignore_ascii_case("charset")
            .then(|| value.trim().trim_matches(['"', '\'']).to_ascii_lowercase())
            .filter(|value| !value.is_empty())
    })
}

fn sniffed(bytes: &[u8]) -> Option<String> {
    let head = &bytes[..bytes.len().min(4096)];
    let head = String::from_utf8_lossy(head).to_ascii_lowercase();
    for marker in ["encoding", "charset"] {
        let mut rest = head.as_str();
        while let Some(at) = rest.find(marker) {
            rest = &rest[at + marker.len()..];
            let assignment = rest.trim_start_matches(|c: char| c.is_ascii_whitespace());
            let Some(value) = assignment.strip_prefix('=') else {
                continue;
            };
            let value = value
                .trim_start_matches(|c: char| c.is_ascii_whitespace())
                .trim_start_matches(['"', '\'']);
            let value: String = value
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ':' | '.'))
                .collect();
            if !value.is_empty() {
                return Some(value);
            }
        }
    }
    None
}

fn utf16(bytes: &[u8], unit: fn([u8; 2]) -> u16) -> String {
    let units = bytes.as_chunks::<2>().0.iter().copied().map(unit);
    char::decode_utf16(units)
        .map(|character| character.unwrap_or(char::REPLACEMENT_CHARACTER))
        .collect()
}

/// cp1252 0x80..=0xFF; undefined slots map to C1 controls per browser behavior.
const WINDOWS_1252: [char; 128] = [
    '\u{20AC}', '\u{0081}', '\u{201A}', '\u{0192}', '\u{201E}', '\u{2026}', '\u{2020}', '\u{2021}',
    '\u{02C6}', '\u{2030}', '\u{0160}', '\u{2039}', '\u{0152}', '\u{008D}', '\u{017D}', '\u{008F}',
    '\u{0090}', '\u{2018}', '\u{2019}', '\u{201C}', '\u{201D}', '\u{2022}', '\u{2013}', '\u{2014}',
    '\u{02DC}', '\u{2122}', '\u{0161}', '\u{203A}', '\u{0153}', '\u{009D}', '\u{017E}', '\u{0178}',
    '\u{00A0}', '\u{00A1}', '\u{00A2}', '\u{00A3}', '\u{00A4}', '\u{00A5}', '\u{00A6}', '\u{00A7}',
    '\u{00A8}', '\u{00A9}', '\u{00AA}', '\u{00AB}', '\u{00AC}', '\u{00AD}', '\u{00AE}', '\u{00AF}',
    '\u{00B0}', '\u{00B1}', '\u{00B2}', '\u{00B3}', '\u{00B4}', '\u{00B5}', '\u{00B6}', '\u{00B7}',
    '\u{00B8}', '\u{00B9}', '\u{00BA}', '\u{00BB}', '\u{00BC}', '\u{00BD}', '\u{00BE}', '\u{00BF}',
    '\u{00C0}', '\u{00C1}', '\u{00C2}', '\u{00C3}', '\u{00C4}', '\u{00C5}', '\u{00C6}', '\u{00C7}',
    '\u{00C8}', '\u{00C9}', '\u{00CA}', '\u{00CB}', '\u{00CC}', '\u{00CD}', '\u{00CE}', '\u{00CF}',
    '\u{00D0}', '\u{00D1}', '\u{00D2}', '\u{00D3}', '\u{00D4}', '\u{00D5}', '\u{00D6}', '\u{00D7}',
    '\u{00D8}', '\u{00D9}', '\u{00DA}', '\u{00DB}', '\u{00DC}', '\u{00DD}', '\u{00DE}', '\u{00DF}',
    '\u{00E0}', '\u{00E1}', '\u{00E2}', '\u{00E3}', '\u{00E4}', '\u{00E5}', '\u{00E6}', '\u{00E7}',
    '\u{00E8}', '\u{00E9}', '\u{00EA}', '\u{00EB}', '\u{00EC}', '\u{00ED}', '\u{00EE}', '\u{00EF}',
    '\u{00F0}', '\u{00F1}', '\u{00F2}', '\u{00F3}', '\u{00F4}', '\u{00F5}', '\u{00F6}', '\u{00F7}',
    '\u{00F8}', '\u{00F9}', '\u{00FA}', '\u{00FB}', '\u{00FC}', '\u{00FD}', '\u{00FE}', '\u{00FF}',
];

/// iso8859-15 0x80..=0xFF; undefined slots map to C1 controls per browser behavior.
const ISO_8859_15: [char; 128] = [
    '\u{0080}', '\u{0081}', '\u{0082}', '\u{0083}', '\u{0084}', '\u{0085}', '\u{0086}', '\u{0087}',
    '\u{0088}', '\u{0089}', '\u{008A}', '\u{008B}', '\u{008C}', '\u{008D}', '\u{008E}', '\u{008F}',
    '\u{0090}', '\u{0091}', '\u{0092}', '\u{0093}', '\u{0094}', '\u{0095}', '\u{0096}', '\u{0097}',
    '\u{0098}', '\u{0099}', '\u{009A}', '\u{009B}', '\u{009C}', '\u{009D}', '\u{009E}', '\u{009F}',
    '\u{00A0}', '\u{00A1}', '\u{00A2}', '\u{00A3}', '\u{20AC}', '\u{00A5}', '\u{0160}', '\u{00A7}',
    '\u{0161}', '\u{00A9}', '\u{00AA}', '\u{00AB}', '\u{00AC}', '\u{00AD}', '\u{00AE}', '\u{00AF}',
    '\u{00B0}', '\u{00B1}', '\u{00B2}', '\u{00B3}', '\u{017D}', '\u{00B5}', '\u{00B6}', '\u{00B7}',
    '\u{017E}', '\u{00B9}', '\u{00BA}', '\u{00BB}', '\u{0152}', '\u{0153}', '\u{0178}', '\u{00BF}',
    '\u{00C0}', '\u{00C1}', '\u{00C2}', '\u{00C3}', '\u{00C4}', '\u{00C5}', '\u{00C6}', '\u{00C7}',
    '\u{00C8}', '\u{00C9}', '\u{00CA}', '\u{00CB}', '\u{00CC}', '\u{00CD}', '\u{00CE}', '\u{00CF}',
    '\u{00D0}', '\u{00D1}', '\u{00D2}', '\u{00D3}', '\u{00D4}', '\u{00D5}', '\u{00D6}', '\u{00D7}',
    '\u{00D8}', '\u{00D9}', '\u{00DA}', '\u{00DB}', '\u{00DC}', '\u{00DD}', '\u{00DE}', '\u{00DF}',
    '\u{00E0}', '\u{00E1}', '\u{00E2}', '\u{00E3}', '\u{00E4}', '\u{00E5}', '\u{00E6}', '\u{00E7}',
    '\u{00E8}', '\u{00E9}', '\u{00EA}', '\u{00EB}', '\u{00EC}', '\u{00ED}', '\u{00EE}', '\u{00EF}',
    '\u{00F0}', '\u{00F1}', '\u{00F2}', '\u{00F3}', '\u{00F4}', '\u{00F5}', '\u{00F6}', '\u{00F7}',
    '\u{00F8}', '\u{00F9}', '\u{00FA}', '\u{00FB}', '\u{00FC}', '\u{00FD}', '\u{00FE}', '\u{00FF}',
];

/// Bytes 0x80 to 0xFF of `iso8859_2`, generated from Python's own codec.
const ISO_8859_2: [char; 128] = [
    '\u{0080}', '\u{0081}', '\u{0082}', '\u{0083}', '\u{0084}', '\u{0085}', '\u{0086}', '\u{0087}',
    '\u{0088}', '\u{0089}', '\u{008A}', '\u{008B}', '\u{008C}', '\u{008D}', '\u{008E}', '\u{008F}',
    '\u{0090}', '\u{0091}', '\u{0092}', '\u{0093}', '\u{0094}', '\u{0095}', '\u{0096}', '\u{0097}',
    '\u{0098}', '\u{0099}', '\u{009A}', '\u{009B}', '\u{009C}', '\u{009D}', '\u{009E}', '\u{009F}',
    '\u{00A0}', '\u{0104}', '\u{02D8}', '\u{0141}', '\u{00A4}', '\u{013D}', '\u{015A}', '\u{00A7}',
    '\u{00A8}', '\u{0160}', '\u{015E}', '\u{0164}', '\u{0179}', '\u{00AD}', '\u{017D}', '\u{017B}',
    '\u{00B0}', '\u{0105}', '\u{02DB}', '\u{0142}', '\u{00B4}', '\u{013E}', '\u{015B}', '\u{02C7}',
    '\u{00B8}', '\u{0161}', '\u{015F}', '\u{0165}', '\u{017A}', '\u{02DD}', '\u{017E}', '\u{017C}',
    '\u{0154}', '\u{00C1}', '\u{00C2}', '\u{0102}', '\u{00C4}', '\u{0139}', '\u{0106}', '\u{00C7}',
    '\u{010C}', '\u{00C9}', '\u{0118}', '\u{00CB}', '\u{011A}', '\u{00CD}', '\u{00CE}', '\u{010E}',
    '\u{0110}', '\u{0143}', '\u{0147}', '\u{00D3}', '\u{00D4}', '\u{0150}', '\u{00D6}', '\u{00D7}',
    '\u{0158}', '\u{016E}', '\u{00DA}', '\u{0170}', '\u{00DC}', '\u{00DD}', '\u{0162}', '\u{00DF}',
    '\u{0155}', '\u{00E1}', '\u{00E2}', '\u{0103}', '\u{00E4}', '\u{013A}', '\u{0107}', '\u{00E7}',
    '\u{010D}', '\u{00E9}', '\u{0119}', '\u{00EB}', '\u{011B}', '\u{00ED}', '\u{00EE}', '\u{010F}',
    '\u{0111}', '\u{0144}', '\u{0148}', '\u{00F3}', '\u{00F4}', '\u{0151}', '\u{00F6}', '\u{00F7}',
    '\u{0159}', '\u{016F}', '\u{00FA}', '\u{0171}', '\u{00FC}', '\u{00FD}', '\u{0163}', '\u{02D9}',
];

/// Bytes 0x80 to 0xFF of `cp1250`, generated from Python's own codec.
const WINDOWS_1250: [char; 128] = [
    '\u{20AC}', '\u{FFFD}', '\u{201A}', '\u{FFFD}', '\u{201E}', '\u{2026}', '\u{2020}', '\u{2021}',
    '\u{FFFD}', '\u{2030}', '\u{0160}', '\u{2039}', '\u{015A}', '\u{0164}', '\u{017D}', '\u{0179}',
    '\u{FFFD}', '\u{2018}', '\u{2019}', '\u{201C}', '\u{201D}', '\u{2022}', '\u{2013}', '\u{2014}',
    '\u{FFFD}', '\u{2122}', '\u{0161}', '\u{203A}', '\u{015B}', '\u{0165}', '\u{017E}', '\u{017A}',
    '\u{00A0}', '\u{02C7}', '\u{02D8}', '\u{0141}', '\u{00A4}', '\u{0104}', '\u{00A6}', '\u{00A7}',
    '\u{00A8}', '\u{00A9}', '\u{015E}', '\u{00AB}', '\u{00AC}', '\u{00AD}', '\u{00AE}', '\u{017B}',
    '\u{00B0}', '\u{00B1}', '\u{02DB}', '\u{0142}', '\u{00B4}', '\u{00B5}', '\u{00B6}', '\u{00B7}',
    '\u{00B8}', '\u{0105}', '\u{015F}', '\u{00BB}', '\u{013D}', '\u{02DD}', '\u{013E}', '\u{017C}',
    '\u{0154}', '\u{00C1}', '\u{00C2}', '\u{0102}', '\u{00C4}', '\u{0139}', '\u{0106}', '\u{00C7}',
    '\u{010C}', '\u{00C9}', '\u{0118}', '\u{00CB}', '\u{011A}', '\u{00CD}', '\u{00CE}', '\u{010E}',
    '\u{0110}', '\u{0143}', '\u{0147}', '\u{00D3}', '\u{00D4}', '\u{0150}', '\u{00D6}', '\u{00D7}',
    '\u{0158}', '\u{016E}', '\u{00DA}', '\u{0170}', '\u{00DC}', '\u{00DD}', '\u{0162}', '\u{00DF}',
    '\u{0155}', '\u{00E1}', '\u{00E2}', '\u{0103}', '\u{00E4}', '\u{013A}', '\u{0107}', '\u{00E7}',
    '\u{010D}', '\u{00E9}', '\u{0119}', '\u{00EB}', '\u{011B}', '\u{00ED}', '\u{00EE}', '\u{010F}',
    '\u{0111}', '\u{0144}', '\u{0148}', '\u{00F3}', '\u{00F4}', '\u{0151}', '\u{00F6}', '\u{00F7}',
    '\u{0159}', '\u{016F}', '\u{00FA}', '\u{0171}', '\u{00FC}', '\u{00FD}', '\u{0163}', '\u{02D9}',
];

/// Bytes 0x80 to 0xFF of `cp1251`, generated from Python's own codec.
const WINDOWS_1251: [char; 128] = [
    '\u{0402}', '\u{0403}', '\u{201A}', '\u{0453}', '\u{201E}', '\u{2026}', '\u{2020}', '\u{2021}',
    '\u{20AC}', '\u{2030}', '\u{0409}', '\u{2039}', '\u{040A}', '\u{040C}', '\u{040B}', '\u{040F}',
    '\u{0452}', '\u{2018}', '\u{2019}', '\u{201C}', '\u{201D}', '\u{2022}', '\u{2013}', '\u{2014}',
    '\u{FFFD}', '\u{2122}', '\u{0459}', '\u{203A}', '\u{045A}', '\u{045C}', '\u{045B}', '\u{045F}',
    '\u{00A0}', '\u{040E}', '\u{045E}', '\u{0408}', '\u{00A4}', '\u{0490}', '\u{00A6}', '\u{00A7}',
    '\u{0401}', '\u{00A9}', '\u{0404}', '\u{00AB}', '\u{00AC}', '\u{00AD}', '\u{00AE}', '\u{0407}',
    '\u{00B0}', '\u{00B1}', '\u{0406}', '\u{0456}', '\u{0491}', '\u{00B5}', '\u{00B6}', '\u{00B7}',
    '\u{0451}', '\u{2116}', '\u{0454}', '\u{00BB}', '\u{0458}', '\u{0405}', '\u{0455}', '\u{0457}',
    '\u{0410}', '\u{0411}', '\u{0412}', '\u{0413}', '\u{0414}', '\u{0415}', '\u{0416}', '\u{0417}',
    '\u{0418}', '\u{0419}', '\u{041A}', '\u{041B}', '\u{041C}', '\u{041D}', '\u{041E}', '\u{041F}',
    '\u{0420}', '\u{0421}', '\u{0422}', '\u{0423}', '\u{0424}', '\u{0425}', '\u{0426}', '\u{0427}',
    '\u{0428}', '\u{0429}', '\u{042A}', '\u{042B}', '\u{042C}', '\u{042D}', '\u{042E}', '\u{042F}',
    '\u{0430}', '\u{0431}', '\u{0432}', '\u{0433}', '\u{0434}', '\u{0435}', '\u{0436}', '\u{0437}',
    '\u{0438}', '\u{0439}', '\u{043A}', '\u{043B}', '\u{043C}', '\u{043D}', '\u{043E}', '\u{043F}',
    '\u{0440}', '\u{0441}', '\u{0442}', '\u{0443}', '\u{0444}', '\u{0445}', '\u{0446}', '\u{0447}',
    '\u{0448}', '\u{0449}', '\u{044A}', '\u{044B}', '\u{044C}', '\u{044D}', '\u{044E}', '\u{044F}',
];

/// Bytes 0x80 to 0xFF of `koi8_r`, generated from Python's own codec.
const KOI8_R: [char; 128] = [
    '\u{2500}', '\u{2502}', '\u{250C}', '\u{2510}', '\u{2514}', '\u{2518}', '\u{251C}', '\u{2524}',
    '\u{252C}', '\u{2534}', '\u{253C}', '\u{2580}', '\u{2584}', '\u{2588}', '\u{258C}', '\u{2590}',
    '\u{2591}', '\u{2592}', '\u{2593}', '\u{2320}', '\u{25A0}', '\u{2219}', '\u{221A}', '\u{2248}',
    '\u{2264}', '\u{2265}', '\u{00A0}', '\u{2321}', '\u{00B0}', '\u{00B2}', '\u{00B7}', '\u{00F7}',
    '\u{2550}', '\u{2551}', '\u{2552}', '\u{0451}', '\u{2553}', '\u{2554}', '\u{2555}', '\u{2556}',
    '\u{2557}', '\u{2558}', '\u{2559}', '\u{255A}', '\u{255B}', '\u{255C}', '\u{255D}', '\u{255E}',
    '\u{255F}', '\u{2560}', '\u{2561}', '\u{0401}', '\u{2562}', '\u{2563}', '\u{2564}', '\u{2565}',
    '\u{2566}', '\u{2567}', '\u{2568}', '\u{2569}', '\u{256A}', '\u{256B}', '\u{256C}', '\u{00A9}',
    '\u{044E}', '\u{0430}', '\u{0431}', '\u{0446}', '\u{0434}', '\u{0435}', '\u{0444}', '\u{0433}',
    '\u{0445}', '\u{0438}', '\u{0439}', '\u{043A}', '\u{043B}', '\u{043C}', '\u{043D}', '\u{043E}',
    '\u{043F}', '\u{044F}', '\u{0440}', '\u{0441}', '\u{0442}', '\u{0443}', '\u{0436}', '\u{0432}',
    '\u{044C}', '\u{044B}', '\u{0437}', '\u{0448}', '\u{044D}', '\u{0449}', '\u{0447}', '\u{044A}',
    '\u{042E}', '\u{0410}', '\u{0411}', '\u{0426}', '\u{0414}', '\u{0415}', '\u{0424}', '\u{0413}',
    '\u{0425}', '\u{0418}', '\u{0419}', '\u{041A}', '\u{041B}', '\u{041C}', '\u{041D}', '\u{041E}',
    '\u{041F}', '\u{042F}', '\u{0420}', '\u{0421}', '\u{0422}', '\u{0423}', '\u{0416}', '\u{0412}',
    '\u{042C}', '\u{042B}', '\u{0417}', '\u{0428}', '\u{042D}', '\u{0429}', '\u{0427}', '\u{042A}',
];

#[cfg(test)]
mod tests {
    use super::{decode, decode_document, from_content_type, is_known};

    #[test]
    fn utf8_is_read_as_itself() {
        assert_eq!(decode("Grüße".as_bytes(), Some("utf-8")), "Grüße");
        assert_eq!(decode("Grüße".as_bytes(), None), "Grüße");
        assert_eq!(decode_document("Grüße".as_bytes(), None), "Grüße");
    }

    #[test]
    fn latin1_is_read_through_its_table() {
        assert_eq!(decode(b"Gr\xfc\xdfe", Some("ISO-8859-1")), "Grüße");
        assert_eq!(decode(b"Gr\xfc\xdfe", Some("\"iso-8859-1\"")), "Grüße");
    }

    #[test]
    fn a_latin1_label_reads_windows_punctuation_as_punctuation() {
        assert_eq!(decode(b"it\x92s", Some("iso-8859-1")), "it\u{2019}s");
        assert_eq!(decode(b"\x80 5", Some("windows-1252")), "\u{20ac} 5");
        assert_eq!(
            decode(b"\x93quoted\x94 \x96 dash", Some("ISO-8859-1")),
            "\u{201C}quoted\u{201D} \u{2013} dash"
        );
    }

    #[test]
    fn an_ascii_label_on_eight_bit_bytes_is_read_as_the_web_reads_it() {
        assert_eq!(decode(b"Caf\xe9", Some("us-ascii")), "Café");
        assert_eq!(decode(b"plain", Some("us-ascii")), "plain");
    }

    #[test]
    fn latin9_has_the_euro_where_latin1_had_the_currency_sign() {
        assert_eq!(decode(b"\xa4", Some("iso-8859-15")), "\u{20ac}");
        assert_eq!(decode(b"\xA4 5", Some("latin9")), "\u{20AC} 5");
    }

    #[test]
    fn central_european_and_cyrillic_tables_are_the_standard_ones() {
        assert_eq!(decode(b"\xb1\xe6", Some("iso-8859-2")), "ąć");
        assert_eq!(decode(b"\xb9\xe6", Some("windows-1250")), "ąć");
        assert_eq!(
            decode(b"\xcf\xf0\xe8\xe2\xe5\xf2", Some("windows-1251")),
            "Привет"
        );
        assert_eq!(
            decode(b"\xf0\xd2\xc9\xd7\xc5\xd4", Some("koi8-r")),
            "Привет"
        );
    }

    #[test]
    fn valid_utf8_wins_over_a_stale_label() {
        assert_eq!(decode("Grüße".as_bytes(), Some("iso-8859-1")), "Grüße");
        assert_eq!(
            decode_document("Grüße".as_bytes(), Some("iso-8859-1")),
            "Grüße"
        );
    }

    #[test]
    fn utf16_follows_its_byte_order() {
        assert_eq!(decode(b"\xff\xfeH\x00i\x00", Some("utf-16")), "Hi");
        assert_eq!(decode(b"\x00H\x00i", Some("utf-16")), "Hi");
        assert_eq!(decode(b"H\x00i\x00", Some("UTF-16LE")), "Hi");
        assert_eq!(decode(b"\x00H\x00i", Some("utf-16be")), "Hi");
        assert_eq!(decode(b"\x00\xd8", Some("utf-16le")), "\u{fffd}");
    }

    #[test]
    fn explicit_utf16_documents_precede_the_utf8_shortcut() {
        let text = "<rss><title>Hello</title></rss>";
        let le: Vec<_> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let be: Vec<_> = text.encode_utf16().flat_map(u16::to_be_bytes).collect();
        assert!(std::str::from_utf8(&le).is_ok());
        assert_eq!(decode_document(&le, Some(" UTF-16LE ")), text);
        assert_eq!(decode_document(&be, Some("utf-16be")), text);
        assert_eq!(decode_document(&be, Some("utf16")), text);
        assert_eq!(
            decode_document(b"\xef\xbb\xbfplain", Some("utf-16")),
            "plain"
        );
        assert_eq!(decode_document(b"\xff\xfeH\0i\0", Some("utf-16be")), "Hi");
        assert_eq!(decode_document(b"\xfe\xff\0H\0i", Some("utf-16le")), "Hi");
    }

    #[test]
    fn an_unknown_label_keeps_the_readable_parts() {
        assert_eq!(
            decode(b"abc\xffdef", Some("x-unheard-of")),
            "abc\u{fffd}def"
        );
        assert!(!is_known("x-unheard-of"));
        assert!(is_known(" UTF-8 "));
    }

    #[test]
    fn a_byte_order_mark_is_not_part_of_the_text() {
        assert_eq!(decode(b"\xef\xbb\xbfHallo", Some("utf-8")), "Hallo");
        assert_eq!(decode_document(b"\xEF\xBB\xBFplain", None), "plain");
    }

    #[test]
    fn a_document_with_a_byte_order_mark_follows_it_whatever_it_claims() {
        assert_eq!(decode_document(b"\xFF\xFEa\x00b\x00", None), "ab");
        assert_eq!(
            decode_document(b"\xFE\xFF\x00a\x00b", Some("iso-8859-1")),
            "ab"
        );
    }

    #[test]
    fn a_document_that_declares_itself_is_believed() {
        let xml =
            b"<?xml version=\"1.0\" encoding=\"ISO-8859-1\"?><rss><title>M\xFCnchen</title></rss>";
        assert!(decode_document(xml, None).contains("München"));
        let html = b"<html><head><meta charset=\"windows-1252\"></head><body>Caf\xE9</body></html>";
        assert!(decode_document(html, None).contains("Café"));
        let lost = b"undeclared \xE9";
        assert_eq!(decode_document(lost, None), "undeclared \u{FFFD}");
        let claims_utf16 = b"<meta charset=\"utf-16\">Caf\xE9";
        assert_eq!(
            decode_document(claims_utf16, None),
            "<meta charset=\"utf-16\">Caf\u{FFFD}"
        );
        assert_eq!(
            decode_document(b"<meta charset=\"koi8-r\">Caf\xE9", Some("windows-1252")),
            "<meta charset=\"koi8-r\">Café",
            "the server's label comes before the document's"
        );
    }

    #[test]
    fn document_assignments_allow_ascii_spacing_and_skip_invalid_candidates() {
        for declaration in [
            "<?xml encoding = 'windows-1252'?>",
            "<meta CHARSET\t=\r\nwindows-1252>",
            "<meta charset = \"windows-1252\">",
            "encoding omitted; encoding = ''; charset = windows-1252",
        ] {
            let bytes = [declaration.as_bytes(), b"\nCaf\xe9"].concat();
            assert!(
                decode_document(&bytes, None).ends_with("Café"),
                "{declaration}"
            );
            assert!(decode_document(&bytes, Some("iso-8859-2")).ends_with("Café"));
        }
        assert!(
            decode_document(b"encoding = unknown; charset = windows-1252 Caf\xe9", None)
                .ends_with("Caf�")
        );
        let precedence = b"charset=iso-8859-2 encoding = windows-1252 Caf\x80";
        assert!(decode_document(precedence, None).ends_with("Caf€"));
        let later = [vec![b' '; 4096], b"charset = windows-1252 Caf\xe9".to_vec()].concat();
        assert!(decode_document(&later, None).ends_with("Caf�"));
        assert_eq!(
            decode_document(b"<meta charset = windows-1252>Gr\xc3\xbc\xc3\x9fe", None),
            "<meta charset = windows-1252>Grüße"
        );
    }

    #[test]
    fn the_charset_of_a_content_type_is_found() {
        assert_eq!(
            from_content_type("text/html; charset=ISO-8859-1").as_deref(),
            Some("iso-8859-1")
        );
        assert_eq!(
            from_content_type("application/rss+xml;charset=\"utf-8\"").as_deref(),
            Some("utf-8")
        );
        assert_eq!(from_content_type("text/xml"), None);
    }
}
