use super::*;
use anyhow::ensure;

use super::applications::validate_identifier;

pub const MAX_CLIPBOARD_CONTENTS: usize = 8;
pub const MAX_CLIPBOARD_MIME_TYPES: usize = 8;
pub const MAX_CLIPBOARD_MIME_TYPE_LENGTH: usize = 128;
/// Maximum bytes of generation-supplied clipboard text. Text a generation
/// composes is shell content — a label, a title, a reading — not a document,
/// and the whole action still has to fit one protocol message.
pub const MAX_CLIPBOARD_TEXT_BYTES: usize = 64 * 1024;
/// One clipboard item and the media types it answers to; listing multiple types lets the same bytes
/// reach apps that name the same form differently.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClipboardContent {
    pub mime_types: Vec<String>,
    pub source: ClipboardSource,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "source", rename_all = "snake_case", deny_unknown_fields)]
pub enum ClipboardSource {
    Text {
        text: String,
    },
    /// Logical-space desktop rectangle encoded by the broker: single-display regions return at that
    /// display's scanout resolution, while multi-display regions compose at the finest touched
    /// render scale with desktop background in gaps; regions touching no display are refused.
    DesktopRegion {
        region: Rect,
        format: ClipboardImageFormat,
    },
    /// Rectangle cropped from a retained broker frame using DesktopRegion coordinate/resolution
    /// rules, frozen at the pixels held when frame was declared even if clients later changed or
    /// closed.
    HeldDesktopRegion {
        frame: u64,
        region: Rect,
        format: ClipboardImageFormat,
    },
    /// One canonical window rendered without the desktop around it. Client
    /// content and client-side decorations are included; SeedDesk's own frame,
    /// unrelated surfaces, shell panels, inlays, and pointer are not.
    Window {
        window: u64,
        initial_region: Rect,
        include_popups: bool,
        format: ClipboardImageFormat,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClipboardImageFormat {
    Png,
}

/// Maximum standing clipboard conversions per generation; each conversion widens the MIME types
/// advertised on every selection, so this keeps the offered paste list bounded.
pub const MAX_CLIPBOARD_CONVERSIONS: usize = 8;
/// Maximum source media types one conversion accepts. The same program reads
/// several spellings of one form — PNG, BMP and JPEG are all a picture — and
/// this is what lets one declaration name all of them.
pub const MAX_CLIPBOARD_CONVERSION_SOURCES: usize = 8;
/// Maximum media types one conversion produces. The bytes are produced once;
/// listing several names is how the same result reaches applications that ask
/// for `text/plain` and applications that ask for `text/plain;charset=utf-8`.
pub const MAX_CLIPBOARD_CONVERSION_TARGETS: usize = 4;
/// Allowed conversion deadline range: the 250ms floor exceeds process startup overhead so
/// conversions are achievable, while the 30s ceiling bounds how long a user waits for a paste.
pub const MIN_CLIPBOARD_CONVERSION_TIMEOUT_MILLIS: u64 = 250;
pub const MAX_CLIPBOARD_CONVERSION_TIMEOUT_MILLIS: u64 = 30_000;
/// The most bytes one conversion may produce. A derived representation is held
/// in the broker for as long as its selection stands, so this bounds what any
/// generation can make the broker retain per conversion.
pub const MAX_CLIPBOARD_CONVERSION_OUTPUT_BYTES: u64 = 8 * 1024 * 1024;

/// Generic on-demand conversion from source MIME types via a registered program; target types are
/// advertised only when absent from the selection, executed lazily on first paste, and cached for
/// that selection's lifetime.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClipboardConversion {
    /// The media types this conversion reads, best first. The broker uses the
    /// first one the standing selection actually offers.
    pub source_mime_types: Vec<String>,
    /// The media types the produced bytes are offered under. One run answers
    /// all of them.
    pub target_mime_types: Vec<String>,
    /// Reads source bytes from stdin and writes converted bytes to stdout.
    pub application_id: String,
    /// Values for that application's declared argument slots, exactly as
    /// [`DesktopAction::LaunchApplication`] carries them.
    #[serde(default)]
    pub parameters: BTreeMap<String, Vec<u8>>,
    /// How long that program is given, from the moment it is started.
    pub timeout_millis: u64,
    pub max_output_bytes: u64,
}

/// Content-free outcome reported to the generation (converted bytes are never included, belonging
/// only to the paster). Mirrors BackgroundJobOutcome plus Empty for zero-byte success.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClipboardConversionOutcome {
    Converted,
    Empty,
    /// The program could not be started, exited badly, or wrote more than it
    /// was allowed to.
    Failed,
    TimedOut,
}

/// Shared validation run by both generation and broker; intentionally skips checking application
/// existence since only the broker holds the live registry and revalidates before running.
pub fn validate_clipboard_conversions(conversions: &[ClipboardConversion]) -> Result<()> {
    if conversions.len() > MAX_CLIPBOARD_CONVERSIONS {
        bail!(
            "a generation may declare at most {MAX_CLIPBOARD_CONVERSIONS} clipboard conversions, \
             not {}",
            conversions.len()
        );
    }
    let mut produced: Vec<&str> = Vec::new();
    for conversion in conversions {
        if conversion.source_mime_types.is_empty() {
            bail!("a clipboard conversion must read at least one media type");
        }
        if conversion.source_mime_types.len() > MAX_CLIPBOARD_CONVERSION_SOURCES {
            bail!(
                "a clipboard conversion may not read more than \
                 {MAX_CLIPBOARD_CONVERSION_SOURCES} media types"
            );
        }
        if conversion.target_mime_types.is_empty() {
            bail!("a clipboard conversion must produce at least one media type");
        }
        if conversion.target_mime_types.len() > MAX_CLIPBOARD_CONVERSION_TARGETS {
            bail!(
                "a clipboard conversion may not produce more than \
                 {MAX_CLIPBOARD_CONVERSION_TARGETS} media types"
            );
        }
        let mut sources: Vec<&str> = Vec::new();
        for mime_type in &conversion.source_mime_types {
            validate_mime_type(mime_type)?;
            // The list is an order of preference, so one type named twice
            // states two different preferences for the same bytes.
            if sources.contains(&mime_type.as_str()) {
                bail!("clipboard conversion reads media type {mime_type:?} more than once");
            }
            sources.push(mime_type);
        }
        for mime_type in &conversion.target_mime_types {
            validate_mime_type(mime_type)?;
            // One media type can only ever be derived one way: a paste asks
            // for a type, and two programs claiming it leave that ask without
            // one answer.
            if produced.contains(&mime_type.as_str()) {
                bail!("clipboard media type {mime_type:?} is derived more than once");
            }
            // A conversion producing what it reads would be advertised only
            // while the selection already offers that type, which is exactly
            // when nothing would ever ask it to run.
            if sources.contains(&mime_type.as_str()) {
                bail!("clipboard conversion produces media type {mime_type:?}, which it reads");
            }
            produced.push(mime_type);
        }
        validate_identifier(
            &conversion.application_id,
            "clipboard conversion application identifier",
        )?;
        if !(MIN_CLIPBOARD_CONVERSION_TIMEOUT_MILLIS..=MAX_CLIPBOARD_CONVERSION_TIMEOUT_MILLIS)
            .contains(&conversion.timeout_millis)
        {
            bail!(
                "a clipboard conversion is given {MIN_CLIPBOARD_CONVERSION_TIMEOUT_MILLIS} to \
                 {MAX_CLIPBOARD_CONVERSION_TIMEOUT_MILLIS} milliseconds, not {}",
                conversion.timeout_millis
            );
        }
        if conversion.max_output_bytes == 0
            || conversion.max_output_bytes > MAX_CLIPBOARD_CONVERSION_OUTPUT_BYTES
        {
            bail!(
                "a clipboard conversion may produce 1 to \
                 {MAX_CLIPBOARD_CONVERSION_OUTPUT_BYTES} bytes, not {}",
                conversion.max_output_bytes
            );
        }
        if conversion.parameters.len() > MAX_LAUNCH_PARAMETERS {
            bail!(
                "a clipboard conversion may supply at most {MAX_LAUNCH_PARAMETERS} launch \
                 parameters"
            );
        }
        for (name, value) in &conversion.parameters {
            if name.is_empty() || name.len() > MAX_LAUNCH_PARAMETER_NAME_LENGTH {
                bail!("clipboard conversion launch parameter {name:?} is not a usable name");
            }
            if value.len() > MAX_LAUNCH_PARAMETER_BYTES || value.contains(&0) {
                bail!("clipboard conversion launch parameter {name:?} is oversized or truncated");
            }
        }
    }
    Ok(())
}

/// Additional MIME types advertised for an offered selection in conversion declaration order;
/// targets already present in offered or lacking any offered source are excluded so conversions
/// never shadow native types.
#[must_use]
pub fn derived_clipboard_mime_types(
    conversions: &[ClipboardConversion],
    offered: &[String],
) -> Vec<String> {
    let mut derived: Vec<String> = Vec::new();
    for conversion in conversions {
        if !conversion
            .source_mime_types
            .iter()
            .any(|source| offered.contains(source))
        {
            continue;
        }
        for target in &conversion.target_mime_types {
            if offered.contains(target) || derived.contains(target) {
                continue;
            }
            derived.push(target.clone());
        }
    }
    derived
}

/// Returns the matching conversion and selected source MIME type for target, or None if target is
/// already natively offered (never overwritten), no conversion produces it, or no source matches.
#[must_use]
pub fn clipboard_conversion_for<'a>(
    conversions: &'a [ClipboardConversion],
    offered: &[String],
    target: &str,
) -> Option<(&'a ClipboardConversion, String)> {
    if offered.iter().any(|mime_type| mime_type == target) {
        return None;
    }
    conversions.iter().find_map(|conversion| {
        if !conversion
            .target_mime_types
            .iter()
            .any(|produced| produced == target)
        {
            return None;
        }
        let source = conversion
            .source_mime_types
            .iter()
            .find(|source| offered.contains(source))?;
        Some((conversion, source.clone()))
    })
}

/// Result of DesktopAction::ReadClipboard; includes the matched mime_type so the generation knows
/// which requested format it received without guessing from the bytes.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClipboardText {
    pub mime_type: String,
    /// The text itself, never longer than [`MAX_CLIPBOARD_TEXT_BYTES`]: a
    /// selection above that is read up to the limit rather than refused, so a
    /// paste out of a document still puts the beginning of it in the field.
    pub text: String,
}

impl std::fmt::Debug for ClipboardText {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ClipboardText")
            .field("mime_type", &self.mime_type)
            .field("text", &"<redacted>")
            .finish()
    }
}
impl Drop for ClipboardText {
    fn drop(&mut self) {
        seeddesk_private_text::wipe_text(&mut self.text);
    }
}

/// Shared selection validation run by both generation and broker; intentionally defers checking
/// whether regions hit live displays to the broker.
pub fn validate_clipboard_contents(contents: &[ClipboardContent]) -> Result<()> {
    if contents.is_empty() {
        bail!("a clipboard selection must offer at least one content");
    }
    if contents.len() > MAX_CLIPBOARD_CONTENTS {
        bail!("a clipboard selection may not offer more than {MAX_CLIPBOARD_CONTENTS} contents");
    }
    let mut claimed = Vec::new();
    for content in contents {
        if content.mime_types.is_empty() {
            bail!("every clipboard content must name at least one media type");
        }
        if content.mime_types.len() > MAX_CLIPBOARD_MIME_TYPES {
            bail!(
                "one clipboard content may not name more than {MAX_CLIPBOARD_MIME_TYPES} media types"
            );
        }
        for mime_type in &content.mime_types {
            validate_mime_type(mime_type)?;
            // One media type can only ever be served by one content: a paste
            // asks for a type, not for a position in this list.
            if claimed.contains(&mime_type.as_str()) {
                bail!("clipboard media type {mime_type:?} is offered more than once");
            }
            claimed.push(mime_type.as_str());
        }
        match &content.source {
            ClipboardSource::Text { text } => {
                if text.len() > MAX_CLIPBOARD_TEXT_BYTES {
                    bail!(
                        "clipboard text of {} bytes exceeds the {MAX_CLIPBOARD_TEXT_BYTES}-byte limit",
                        text.len()
                    );
                }
            }
            ClipboardSource::DesktopRegion { region, .. }
            | ClipboardSource::HeldDesktopRegion { region, .. }
            | ClipboardSource::Window {
                initial_region: region,
                ..
            } => {
                if region.width <= 0
                    || region.height <= 0
                    || region.x.checked_add(region.width).is_none()
                    || region.y.checked_add(region.height).is_none()
                {
                    bail!(
                        "clipboard capture region {}x{} at {},{} is not a real rectangle",
                        region.width,
                        region.height,
                        region.x,
                        region.y
                    );
                }
            }
        }
        if matches!(
            &content.source,
            ClipboardSource::HeldDesktopRegion { frame: 0, .. }
        ) {
            bail!("a held desktop frame must have a nonzero identity");
        }
    }
    Ok(())
}

/// Shared clipboard read validation run by both generation and broker; intentionally ignores the
/// standing selection, which only the broker inspects (returning empty if none match).
pub fn validate_clipboard_read(mime_types: &[String]) -> Result<()> {
    if mime_types.is_empty() {
        bail!("a clipboard read must name at least one media type");
    }
    if mime_types.len() > MAX_CLIPBOARD_MIME_TYPES {
        bail!("a clipboard read may not name more than {MAX_CLIPBOARD_MIME_TYPES} media types");
    }
    let mut named: Vec<&str> = Vec::new();
    for mime_type in mime_types {
        validate_mime_type(mime_type)?;
        // The list is an order of preference, so one type named twice states
        // two different preferences for the same bytes.
        if named.contains(&mime_type.as_str()) {
            bail!("clipboard media type {mime_type:?} is asked for more than once");
        }
        named.push(mime_type);
    }
    Ok(())
}

/// A media type as the Wayland clipboard carries it: a printable ASCII
/// `type/subtype`, which is all a data offer's advertised string may be.
fn validate_mime_type(mime_type: &str) -> Result<()> {
    if mime_type.is_empty()
        || mime_type.len() > MAX_CLIPBOARD_MIME_TYPE_LENGTH
        || !mime_type
            .bytes()
            .all(|byte| byte.is_ascii_graphic() || byte == b' ')
        || mime_type.matches('/').count() != 1
        || mime_type.starts_with('/')
        || mime_type.ends_with('/')
    {
        bail!("clipboard media type {mime_type:?} is not a printable type/subtype name");
    }
    Ok(())
}

/// The most copies a clipboard history may be asked to keep. A history is
/// something a person scrolls and searches, and every entry travels in the
/// desktop state; this stands far above any history anyone reads back.
pub const MAX_CLIPBOARD_HISTORY_ENTRIES: u32 = 1000;
pub const MAX_CLIPBOARD_HISTORY_EXCLUSIONS: usize = 256;
pub const MAX_CLIPBOARD_HISTORY_IDENTITY_LENGTH: usize = 256;
/// How much of a kept copy's text its entry carries for showing and
/// searching. The whole copy is kept and pasted back; this is the beginning
/// of it a list row and a search can read without opening the copy.
pub const MAX_CLIPBOARD_HISTORY_PREVIEW_BYTES: usize = 512;

/// Generation policy for clipboard history retention; the broker always enforces its own stricter
/// rules and never records secret copies, password-field copies, or copies made while locked.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClipboardHistoryPolicy {
    /// Max kept entries; 0 stops recording new copies without purging existing ones.
    pub keep: u32,
    /// Programs whose copies are never kept, each named by its registry
    /// identity or by the identity its windows declare, compared without
    /// regard to letter case.
    pub never_remember: Vec<String>,
}

impl ClipboardHistoryPolicy {
    #[must_use]
    pub fn excludes(&self, source: &ClipboardHistorySource) -> bool {
        [&source.application_id, &source.client_app_id]
            .into_iter()
            .flatten()
            .any(|identity| {
                self.never_remember
                    .iter()
                    .any(|excluded| excluded.eq_ignore_ascii_case(identity))
            })
    }
}

pub fn validate_clipboard_history_policy(policy: &ClipboardHistoryPolicy) -> Result<()> {
    ensure!(
        policy.keep <= MAX_CLIPBOARD_HISTORY_ENTRIES,
        "a clipboard history keeps at most {MAX_CLIPBOARD_HISTORY_ENTRIES} copies"
    );
    ensure!(
        policy.never_remember.len() <= MAX_CLIPBOARD_HISTORY_EXCLUSIONS,
        "a clipboard history excludes at most {MAX_CLIPBOARD_HISTORY_EXCLUSIONS} programs"
    );
    for identity in &policy.never_remember {
        ensure!(
            !identity.trim().is_empty()
                && identity.len() <= MAX_CLIPBOARD_HISTORY_IDENTITY_LENGTH
                && !identity.chars().any(char::is_control),
            "a program excluded from the clipboard history needs a printable identity"
        );
    }
    Ok(())
}

/// Which program made a kept copy, as far as the broker can tell. Neither is
/// present for a copy SeedDesk's own desktop made.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClipboardHistorySource {
    /// The registry entry the program was launched under, authenticated by
    /// the broker.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub application_id: Option<String>,
    /// The identity the program's focused window declared for itself: an
    /// xdg-toplevel app_id or an X11 class. Declared by the program, so it
    /// names the program for showing and for exclusion, never for authority.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_app_id: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClipboardHistoryKind {
    Text,
    Picture,
    Files,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClipboardHistoryEntry {
    /// The broker's identity for this copy, unique for the history's life.
    pub entry: u64,
    /// Unix timestamp in seconds.
    pub copied_at: u64,
    pub kind: ClipboardHistoryKind,
    /// The beginning of its text — for files, the list naming them — never
    /// longer than [`MAX_CLIPBOARD_HISTORY_PREVIEW_BYTES`]. Empty for a
    /// picture.
    pub preview: String,
    /// Width and height of a picture whose format declares them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<(u32, u32)>,
    /// How many bytes the copy holds in every form it was kept in.
    pub bytes: u64,
    pub source: ClipboardHistorySource,
    /// False while held only in memory as the active selection, before disk persistence.
    pub saved: bool,
}

impl std::fmt::Debug for ClipboardHistoryEntry {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ClipboardHistoryEntry")
            .field("entry", &self.entry)
            .field("copied_at", &self.copied_at)
            .field("kind", &self.kind)
            .field("preview", &"<redacted>")
            .field("size", &self.size)
            .field("bytes", &self.bytes)
            .field("source", &self.source)
            .field("saved", &self.saved)
            .finish()
    }
}

pub fn validate_clipboard_history(entries: &[ClipboardHistoryEntry]) -> Result<()> {
    ensure!(
        entries.len() <= MAX_CLIPBOARD_HISTORY_ENTRIES as usize + 1,
        "a clipboard history reports at most {} copies",
        MAX_CLIPBOARD_HISTORY_ENTRIES + 1
    );
    let mut seen = BTreeSet::new();
    for entry in entries {
        ensure!(
            entry.entry != 0 && seen.insert(entry.entry),
            "every kept copy has a distinct nonzero identity"
        );
        ensure!(
            entry.preview.len() <= MAX_CLIPBOARD_HISTORY_PREVIEW_BYTES,
            "a kept copy's preview is at most {MAX_CLIPBOARD_HISTORY_PREVIEW_BYTES} bytes"
        );
        for identity in [&entry.source.application_id, &entry.source.client_app_id]
            .into_iter()
            .flatten()
        {
            ensure!(
                identity.len() <= MAX_CLIPBOARD_HISTORY_IDENTITY_LENGTH,
                "a kept copy names its program in at most \
                 {MAX_CLIPBOARD_HISTORY_IDENTITY_LENGTH} bytes"
            );
        }
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "forget", rename_all = "snake_case", deny_unknown_fields)]
pub enum ClipboardHistoryForget {
    Entries { entries: Vec<u64> },
    All,
}

#[cfg(test)]
mod tests {
    use super::*;
    fn capture(x: i32, y: i32, width: i32, height: i32) -> ClipboardContent {
        ClipboardContent {
            mime_types: vec!["image/png".to_owned()],
            source: ClipboardSource::DesktopRegion {
                region: Rect {
                    x,
                    y,
                    width,
                    height,
                },
                format: ClipboardImageFormat::Png,
            },
        }
    }

    fn held_capture(frame: u64, region: Rect) -> ClipboardContent {
        ClipboardContent {
            mime_types: vec!["image/png".to_owned()],
            source: ClipboardSource::HeldDesktopRegion {
                frame,
                region,
                format: ClipboardImageFormat::Png,
            },
        }
    }

    fn picture_to_text() -> ClipboardConversion {
        ClipboardConversion {
            source_mime_types: vec!["image/png".to_owned(), "image/bmp".to_owned()],
            target_mime_types: vec![
                "text/plain;charset=utf-8".to_owned(),
                "text/plain".to_owned(),
            ],
            application_id: "text-from-picture".to_owned(),
            parameters: BTreeMap::new(),
            timeout_millis: 10_000,
            max_output_bytes: 256 * 1024,
        }
    }

    #[track_caller]
    fn roundtrip<T: Serialize + serde::de::DeserializeOwned + PartialEq + std::fmt::Debug>(
        value: &T,
    ) -> String {
        let encoded = serde_json::to_string(value).unwrap();
        assert_eq!(&serde_json::from_str::<T>(&encoded).unwrap(), value);
        encoded
    }

    fn text_content(mime: &str, text: String) -> ClipboardContent {
        ClipboardContent {
            mime_types: vec![mime.to_owned()],
            source: ClipboardSource::Text { text },
        }
    }

    #[test]
    fn clipboard_conversions_validation_selection_and_wire_tags() {
        let policy = DesktopPolicy {
            clipboard_conversions: vec![picture_to_text()],
            ..DesktopPolicy::default()
        };
        let encoded = roundtrip(&policy);
        assert!(
            encoded.contains("\"clipboard_conversions\"")
                && encoded.contains("\"text-from-picture\"")
        );
        validate_policy(&policy).unwrap();
        let bare: DesktopPolicy = serde_json::from_str(
            &serde_json::to_string(&DesktopPolicy::default())
                .unwrap()
                .replace(",\"clipboard_conversions\":[]", ""),
        )
        .unwrap();
        assert!(bare.clipboard_conversions.is_empty());

        for outcome in [
            ClipboardConversionOutcome::Converted,
            ClipboardConversionOutcome::Empty,
            ClipboardConversionOutcome::Failed,
            ClipboardConversionOutcome::TimedOut,
        ] {
            let event = DesktopEvent::ClipboardConverted {
                target_mime_type: "text/plain".to_owned(),
                revision: 19,
                outcome,
            };
            assert!(roundtrip(&event).contains("\"event\":\"clipboard_converted\""));
            assert_eq!(event.kind(), "clipboard_converted");
        }
        assert_eq!(
            serde_json::to_string(&ClipboardConversionOutcome::Empty).unwrap(),
            "\"empty\""
        );
        assert_eq!(
            serde_json::to_string(&ClipboardConversionOutcome::Failed).unwrap(),
            "\"failed\""
        );

        validate_clipboard_conversions(&[picture_to_text()]).unwrap();
        validate_clipboard_conversions(&[]).unwrap();
        let invalid_single: [fn(&mut ClipboardConversion); 6] = [
            |c| c.source_mime_types.clear(),
            |c| c.target_mime_types.clear(),
            |c| c.source_mime_types = vec!["image/png".to_owned(), "image/png".to_owned()],
            |c| c.target_mime_types = vec!["image/png".to_owned()],
            |c| {
                c.parameters.insert(
                    "language".to_owned(),
                    vec![b'x'; MAX_LAUNCH_PARAMETER_BYTES + 1],
                );
            },
            |c| {
                c.parameters
                    .insert("language".to_owned(), b"de\0en".to_vec());
            },
        ];
        for mutate in invalid_single {
            let mut bad = picture_to_text();
            mutate(&mut bad);
            assert!(validate_clipboard_conversions(&[bad]).is_err());
        }
        let conflicting = ClipboardConversion {
            source_mime_types: vec!["text/html".to_owned()],
            target_mime_types: vec!["text/plain".to_owned()],
            ..picture_to_text()
        };
        assert!(validate_clipboard_conversions(&[picture_to_text(), conflicting]).is_err());
        for mime in ["", "image", "text/plain\n"] {
            assert!(validate_clipboard_conversions(&[ClipboardConversion {
                target_mime_types: vec![mime.to_owned()],
                ..picture_to_text()
            }])
            .is_err());
        }
        for app_id in ["", "Text From Picture", "../escape"] {
            assert!(validate_clipboard_conversions(&[ClipboardConversion {
                application_id: app_id.to_owned(),
                ..picture_to_text()
            }])
            .is_err());
        }
        for timeout_millis in [
            0,
            MIN_CLIPBOARD_CONVERSION_TIMEOUT_MILLIS - 1,
            MAX_CLIPBOARD_CONVERSION_TIMEOUT_MILLIS + 1,
        ] {
            assert!(validate_clipboard_conversions(&[ClipboardConversion {
                timeout_millis,
                ..picture_to_text()
            }])
            .is_err());
        }
        for max_output_bytes in [0, MAX_CLIPBOARD_CONVERSION_OUTPUT_BYTES + 1] {
            assert!(validate_clipboard_conversions(&[ClipboardConversion {
                max_output_bytes,
                ..picture_to_text()
            }])
            .is_err());
        }
        let too_many: Vec<_> = (0..=MAX_CLIPBOARD_CONVERSIONS)
            .map(|i| ClipboardConversion {
                source_mime_types: vec![format!("image/x-{i}")],
                target_mime_types: vec![format!("text/x-{i}")],
                ..picture_to_text()
            })
            .collect();
        assert!(validate_clipboard_conversions(&too_many).is_err());

        let conversions = [picture_to_text()];
        let offered = |types: &[&str]| {
            derived_clipboard_mime_types(
                &conversions,
                &types.iter().map(|t| (*t).to_owned()).collect::<Vec<_>>(),
            )
        };
        assert_eq!(
            offered(&["image/png"]),
            vec!["text/plain;charset=utf-8", "text/plain"]
        );
        assert_eq!(
            offered(&["image/bmp"]),
            vec!["text/plain;charset=utf-8", "text/plain"]
        );
        assert!(offered(&["text/html", "image/gif"]).is_empty());
        assert_eq!(
            offered(&["image/png", "text/plain"]),
            vec!["text/plain;charset=utf-8"]
        );
        assert!(offered(&["image/png", "text/plain", "text/plain;charset=utf-8"]).is_empty());
        assert!(offered(&[]).is_empty());

        let bmp = ["image/bmp".to_owned()];
        let (conv, src) = clipboard_conversion_for(&conversions, &bmp, "text/plain").unwrap();
        assert_eq!(
            (conv.application_id.as_str(), src.as_str()),
            ("text-from-picture", "image/bmp")
        );
        assert_eq!(
            clipboard_conversion_for(
                &conversions,
                &["image/bmp".into(), "image/png".into()],
                "text/plain;charset=utf-8"
            )
            .unwrap()
            .1,
            "image/png"
        );
        assert!(clipboard_conversion_for(&conversions, &bmp, "text/html").is_none());
        assert!(
            clipboard_conversion_for(&conversions, &["text/html".into()], "text/plain").is_none()
        );
        assert!(clipboard_conversion_for(
            &conversions,
            &["image/png".into(), "text/plain".into()],
            "text/plain"
        )
        .is_none());
    }

    #[test]
    fn clipboard_contents_media_types_geometry_and_size_bounds() {
        let held = held_capture(
            19,
            Rect {
                x: -800,
                y: 0,
                width: 2720,
                height: 1080,
            },
        );
        assert!(roundtrip(&held).contains("\"source\":\"held_desktop_region\""));
        validate_clipboard_contents(&[held]).unwrap();
        assert!(validate_clipboard_contents(&[held_capture(
            0,
            Rect {
                x: 0,
                y: 0,
                width: 800,
                height: 600
            }
        )])
        .is_err());

        let action = DesktopAction::SetClipboard {
            contents: vec![
                capture(0, 0, 1920, 1080),
                text_content("text/plain;charset=utf-8", "card0-DP-1".to_owned()),
            ],
            remember: true,
        };
        let encoded = roundtrip(&action);
        for fragment in [
            "\"action\":\"set_clipboard\"",
            "\"source\":\"desktop_region\"",
            "\"source\":\"text\"",
            "\"format\":\"png\"",
        ] {
            assert!(encoded.contains(fragment), "{fragment}");
        }

        validate_clipboard_contents(&[capture(0, 0, 800, 600)]).unwrap();
        assert!(validate_clipboard_contents(&[]).is_err());
        let mut duplicated = capture(0, 0, 800, 600);
        duplicated.mime_types.push("image/png".to_owned());
        assert!(validate_clipboard_contents(&[duplicated]).is_err());
        assert!(
            validate_clipboard_contents(&[capture(0, 0, 800, 600), capture(0, 0, 800, 600)])
                .is_err()
        );
        let mut nameless = capture(0, 0, 800, 600);
        nameless.mime_types.clear();
        assert!(validate_clipboard_contents(&[nameless]).is_err());
        let too_many: Vec<_> = (0..=MAX_CLIPBOARD_CONTENTS)
            .map(|i| {
                let mut c = capture(0, 0, 800, 600);
                c.mime_types = vec![format!("image/x-{i}")];
                c
            })
            .collect();
        assert!(validate_clipboard_contents(&too_many).is_err());

        for accepted in [
            "image/png",
            "text/plain",
            "text/plain;charset=utf-8",
            "application/vnd.seeddesk+json",
        ] {
            validate_mime_type(accepted).unwrap();
        }
        for rejected in [
            "",
            "image",
            "image/",
            "/png",
            "image/png/extra",
            "image/p\u{0}ng",
            "image/p\nng",
            "image/pnö",
        ] {
            assert!(validate_mime_type(rejected).is_err(), "{rejected:?}");
        }
        assert!(validate_mime_type(&"a/".repeat(MAX_CLIPBOARD_MIME_TYPE_LENGTH)).is_err());

        for bad in [
            capture(0, 0, 0, 600),
            capture(0, 0, 800, -1),
            capture(i32::MAX, 0, 800, 600),
            capture(0, i32::MAX, 800, 600),
        ] {
            assert!(validate_clipboard_contents(&[bad]).is_err());
        }
        validate_clipboard_contents(&[text_content(
            "text/plain",
            "x".repeat(MAX_CLIPBOARD_TEXT_BYTES),
        )])
        .unwrap();
        assert!(validate_clipboard_contents(&[text_content(
            "text/plain",
            "x".repeat(MAX_CLIPBOARD_TEXT_BYTES + 1)
        )])
        .is_err());
    }

    #[test]
    fn clipboard_read_validation_wire_tags_and_debug_redaction() {
        let action = DesktopAction::ReadClipboard {
            request: 7,
            mime_types: vec!["text/plain;charset=utf-8".into(), "text/plain".into()],
        };
        assert!(roundtrip(&action).contains("\"action\":\"read_clipboard\""));
        let answered = DesktopEvent::ClipboardRead {
            request: 7,
            content: Some(ClipboardText {
                mime_type: "text/plain;charset=utf-8".into(),
                text: "card0-DP-1".into(),
            }),
        };
        assert!(roundtrip(&answered).contains("\"event\":\"clipboard_read\""));
        assert_eq!(answered.kind(), "clipboard_read");
        roundtrip(&DesktopEvent::ClipboardRead {
            request: 7,
            content: None,
        });

        validate_clipboard_read(&["text/plain".into()]).unwrap();
        assert!(validate_clipboard_read(&[]).is_err());
        assert!(validate_clipboard_read(&["text/plain".into(), "text/plain".into()]).is_err());
        assert!(validate_clipboard_read(&["text".into()]).is_err());
        assert!(validate_clipboard_read(
            &(0..=MAX_CLIPBOARD_MIME_TYPES)
                .map(|i| format!("text/x-{i}"))
                .collect::<Vec<_>>()
        )
        .is_err());

        let value = ClipboardText {
            mime_type: "text/plain".into(),
            text: "fixture-private-content".into(),
        };
        assert!(!format!("{value:?}").contains("fixture-private-content"));
        assert_eq!(
            roundtrip(&value),
            r#"{"mime_type":"text/plain","text":"fixture-private-content"}"#
        );
    }
}
