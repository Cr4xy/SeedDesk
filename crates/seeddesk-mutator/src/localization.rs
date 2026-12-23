//! Mutator-owned navigation helpers backed by `seeddesk-mutator-locale`.
use seeddesk_locale::{presentation, Language};
use std::cell::RefCell;

pub(crate) use seeddesk_mutator_backend::localization::*;

struct ControlWidths {
    language: Language,
    button_size: u32,
    restart_size: u32,
    widths: [i32; 9],
    transcript: [i32; 3],
}

/// The conversation's own buttons whose captions are measured like the
/// header's, so a translated one is drawn whole.
#[derive(Clone, Copy, Debug)]
pub(crate) enum TranscriptButton {
    OpenMessage,
    SaveTemplate,
    UseTemplate,
}

thread_local! {
    // Sized once from the adopted font and locale before the first frame and
    // again on presentation changes. Hit testing and drawing read one size.
    static CONTROL_WIDTHS: RefCell<Option<ControlWidths>> = const { RefCell::new(None) };
}

impl ControlWidths {
    /// Whether these widths were measured for the labels as they read now.
    fn describe(&self, button_size: f32, restart_size: f32) -> bool {
        self.button_size == button_size.to_bits()
            && self.restart_size == restart_size.to_bits()
            && self.language == presentation::preferences().language
    }
}

pub(crate) fn control_width(slot: usize, themed_width: i32) -> i32 {
    CONTROL_WIDTHS.with(|kept| {
        kept.borrow()
            .as_ref()
            .filter(|kept| {
                kept.describe(
                    crate::themed_text(|typeface| typeface.header.button),
                    crate::themed_text(|typeface| typeface.header.restart),
                )
            })
            .map_or(themed_width, |kept| themed_width.max(kept.widths[slot]))
    })
}

pub(crate) fn transcript_button_width(button: TranscriptButton, themed_width: i32) -> i32 {
    CONTROL_WIDTHS.with(|kept| {
        kept.borrow()
            .as_ref()
            .filter(|kept| {
                kept.describe(
                    crate::themed_text(|typeface| typeface.header.button),
                    crate::themed_text(|typeface| typeface.header.restart),
                )
            })
            .map_or(themed_width, |kept| {
                themed_width.max(kept.transcript[button as usize])
            })
    })
}

/// [`control_width`] of every header slot at once, at the text sizes the
/// caller already read, so a whole header layout looks at the language and
/// the measured widths one time.
pub(crate) fn control_widths(
    themed_widths: [i32; 8],
    button_size: f32,
    restart_size: f32,
) -> [i32; 8] {
    CONTROL_WIDTHS.with(|kept| {
        let kept = kept.borrow();
        let Some(kept) = kept
            .as_ref()
            .filter(|kept| kept.describe(button_size, restart_size))
        else {
            return themed_widths;
        };
        std::array::from_fn(|slot| themed_widths[slot].max(kept.widths[slot]))
    })
}

pub(crate) fn prepare_controls(font: &crate::Font) {
    use crate::{text_width, themed_text};
    let button = themed_text(|typography| typography.header.button);
    let restart = themed_text(|typography| typography.header.restart);
    let labels: [&[&str]; 9] = [
        &[
            "Try this version",
            "Approve & merge",
            "Merge documentation",
            "Merge untested",
            "Use as merge repair",
            "Cancel merge",
            "Build preview",
            "Cancelling…",
        ],
        &["Stop"],
        &["Point at...", "Pointing..."],
        &["Take Over...", "Window control"],
        &["Changes"],
        &[
            "VM",
            "Take VM away",
            "VM stopping",
            "VM failed · retry",
            "Grant VM",
            "Granting VM",
            "Cancelling VM",
            "Taking VM away",
        ],
        &["Watch VM"],
        &["Settings"],
        &[
            "Reload SeedDesk",
            "Reloading…",
            "Restart SeedDesk",
            "Build and restart",
            "Confirm restart",
            "Confirm build and restart",
            "Building…",
            "Restarting…",
        ],
    ];
    let widths = std::array::from_fn(|slot| {
        let size = if slot == 8 { restart } else { button };
        let padding = if slot == 7 { 36 } else { 24 };
        labels[slot]
            .iter()
            .map(|key| text_width(font, text(key), size).ceil() as i32)
            .max()
            .unwrap_or(0)
            + seeddesk_ui::appearance::metric(padding)
    });
    let message_button = themed_text(|typography| typography.transcript.message_button);
    let use_template = themed_text(|typography| typography.transcript.use_template);
    let transcript = [
        ("transcript.open_message", message_button),
        ("p0663", message_button),
        ("p1600", use_template),
    ]
    .map(|(key, size)| {
        let label = crate::ui::view::panels_localization::text(key);
        text_width(font, label, size).ceil() as i32 + seeddesk_ui::appearance::metric(28)
    });
    CONTROL_WIDTHS.with(|kept| {
        *kept.borrow_mut() = Some(ControlWidths {
            language: presentation::preferences().language,
            button_size: button.to_bits(),
            restart_size: restart.to_bits(),
            widths,
            transcript,
        });
    });
}
