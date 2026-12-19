//! The sound cards, and the playback and capture devices on them.

use crate::format;
use crate::machine::Machine;
use crate::probe::util::{self, PciIdentity};
use crate::report::{Category, Group};
use seeddesk_app_drawing::widget::WidgetSource;
use seeddesk_app_drawing::widget_source;

pub const CARD: WidgetSource = widget_source!(Definition);
pub const SUBSYSTEM: WidgetSource = widget_source!(Definition);

pub fn category(machine: &Machine) -> Category {
    let mut category = Category::new("sound", crate::locale::label("Sound"));
    let cards = cards(machine);
    let published = machine.entries("sys/class/sound");
    for card in &cards {
        category.add(card_group(machine, card, &published));
    }
    category.add(subsystem(machine));
    category.set_summary(match cards.len() {
        0 => crate::locale::label("Sound"),
        1 => cards[0].name.clone().into(),
        count => crate::locale::label_message_raw(
            "{count} sound cards",
            &[("count", &(count).to_string())],
            format!("{count} sound cards"),
        ),
    });
    category
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Card {
    pub index: u32,
    pub id: String,
    pub name: String,
    pub detail: Option<String>,
}

/// Parses /proc/asound/cards: line 1 has "<index> [id]: <driver> - <name>", and an optional
/// indented line 2 gives bus details.
pub fn cards(machine: &Machine) -> Vec<Card> {
    parse_cards(
        machine
            .text("proc/asound/cards")
            .unwrap_or_default()
            .as_str(),
    )
}

fn parse_cards(text: &str) -> Vec<Card> {
    let mut cards = Vec::new();
    let mut lines = text.lines().peekable();
    while let Some(line) = lines.next() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Some((head, rest)) = trimmed.split_once('[') else {
            continue;
        };
        let Ok(index) = head.trim().parse::<u32>() else {
            continue;
        };
        let Some((id, description)) = rest.split_once(']') else {
            continue;
        };
        let name = description
            .trim_start()
            .strip_prefix(':')
            .unwrap_or(description)
            .trim()
            .to_owned();
        // The second line belongs to this card only when it is indented; a line
        // that starts a new card begins with its own index.
        let detail = lines
            .peek()
            .filter(|next| next.starts_with(char::is_whitespace) && !next.trim().is_empty())
            .map(|next| next.trim().to_owned());
        if detail.is_some() {
            lines.next();
        }
        cards.push(Card {
            index,
            id: id.trim().to_owned(),
            name: format::tidy(&name).unwrap_or_default(),
            detail,
        });
    }
    cards
}

pub fn card_group(machine: &Machine, card: &Card, published: &[String]) -> Group {
    let name = format!("card{}", card.index);
    let title = if card.name.is_empty() {
        format!("Sound card {}", card.index)
    } else {
        card.name.clone()
    };
    let mut group = Group::new(title, CARD).noted(name.clone());
    group.row(crate::locale::label("Card"), name.clone());
    group.row(crate::locale::label("Identifier"), card.id.clone());
    group.optional(crate::locale::label("Description"), card.detail.clone());
    group.optional(
        crate::locale::label("ALSA card ID"),
        machine.line(&format!("proc/asound/{name}/id")),
    );

    let device = format!("sys/class/sound/{name}/device");
    group.optional(
        crate::locale::label("Driver"),
        machine.link_name(&format!("{device}/driver")),
    );
    let identity = PciIdentity::read(machine, &device);
    if identity.is_empty() {
        group.optional(
            crate::locale::label("USB product"),
            machine.line(&format!("{device}/product")),
        );
        group.optional(
            crate::locale::label("USB manufacturer"),
            machine.line(&format!("{device}/manufacturer")),
        );
    } else {
        group.optional(
            crate::locale::label("Bus address"),
            machine.uevent_value(&format!("{device}/uevent"), "PCI_SLOT_NAME"),
        );
        group.optional(crate::locale::label("Vendor"), identity.vendor_text());
        group.optional(crate::locale::label("Device ID"), identity.pair_text());
        group.optional(crate::locale::label("Subsystem"), identity.subsystem_text());
    }

    // `pcmC0D3p` is card 0, device 3, playback; `c` on the end is capture.
    let prefix = format!("pcmC{}D", card.index);
    let devices: Vec<&String> = published
        .iter()
        .filter(|name| name.starts_with(&prefix))
        .collect();
    let playback: Vec<String> = devices
        .iter()
        .filter(|name| name.ends_with('p'))
        .map(|name| (*name).clone())
        .collect();
    let capture: Vec<String> = devices
        .iter()
        .filter(|name| name.ends_with('c'))
        .map(|name| (*name).clone())
        .collect();
    if !playback.is_empty() {
        group.row(
            crate::locale::label("Playback devices"),
            playback.len().to_string(),
        );
        group.maybe(crate::locale::label("Playback"), util::list(&playback, 8));
    }
    if !capture.is_empty() {
        group.row(
            crate::locale::label("Capture devices"),
            capture.len().to_string(),
        );
        group.maybe(crate::locale::label("Capture"), util::list(&capture, 8));
    }
    for codec in machine.entries_starting(&format!("proc/asound/{name}"), "codec#") {
        group.optional(
            format!("Codec {}", codec.trim_start_matches("codec#")),
            // The codec names itself on the file's first line, and the rest of
            // the file is tens of kilobytes the kernel generates on read.
            machine
                .line(&format!("proc/asound/{name}/{codec}"))
                .and_then(|line| line.strip_prefix("Codec: ").map(str::to_owned)),
        );
    }
    group
}

pub fn subsystem(machine: &Machine) -> Group {
    let mut group = Group::new(crate::locale::label("Sound subsystem"), SUBSYSTEM);
    group.optional(
        crate::locale::label("ALSA version"),
        machine.line("proc/asound/version"),
    );
    let controls = machine.entries_starting("sys/class/sound", "controlC");
    if !controls.is_empty() {
        group.row(
            crate::locale::label("Mixer devices"),
            controls.len().to_string(),
        );
    }
    let sequencers = machine.entries_starting("sys/class/sound", "midiC");
    if !sequencers.is_empty() {
        group.row(
            crate::locale::label("MIDI devices"),
            util::list(&sequencers, 8).unwrap_or_default(),
        );
    }
    group.optional(
        crate::locale::label("Timers"),
        machine
            .exists("sys/class/sound/timer")
            .then(|| "Present".to_owned()),
    );
    group
}

#[cfg(test)]
mod tests {
    use super::{category, parse_cards};
    use crate::scratch::{value, Scratch};

    const CARDS: &str = " 0 [NVidia         ]: HDA-Intel - HDA NVidia
                      HDA NVidia at 0xfc080000 irq 120
 1 [Headset        ]: USB-Audio - Example USB Headset
                      Example Corp Example USB Headset at usb-0000:00:14.0-2, high speed
";

    fn desk(name: &str) -> Scratch {
        let scratch = Scratch::new(&format!("sound-{name}"));
        scratch.write_all(&[
            ("proc/asound/cards", CARDS),
            (
                "proc/asound/version",
                "Advanced Linux Sound Architecture Driver Version k7.0.0.\n",
            ),
            ("proc/asound/card0/id", "NVidia\n"),
            (
                "proc/asound/card0/codec#0",
                "Codec: Nvidia GPU 9a HDMI/DP\nAddress: 0\n",
            ),
            ("sys/class/sound/card0/device/vendor", "0x10de\n"),
            ("sys/class/sound/card0/device/device", "0x1aef\n"),
            (
                "sys/class/sound/card0/device/uevent",
                "PCI_SLOT_NAME=0000:03:00.1\n",
            ),
            (
                "sys/class/sound/card1/device/product",
                "Example USB Headset\n",
            ),
        ]);
        scratch.directories(&[
            "sys/class/sound/pcmC0D3p",
            "sys/class/sound/pcmC0D7p",
            "sys/class/sound/pcmC1D0p",
            "sys/class/sound/pcmC1D0c",
            "sys/class/sound/controlC0",
            "sys/class/sound/controlC1",
        ]);
        scratch
    }

    #[test]
    fn the_card_list_is_read_as_the_two_lines_each_card_takes() {
        let cards = parse_cards(CARDS);
        assert_eq!(cards.len(), 2);
        assert_eq!(cards[0].index, 0);
        assert_eq!(cards[0].id, "NVidia");
        assert_eq!(cards[0].name, "HDA-Intel - HDA NVidia");
        assert_eq!(
            cards[0].detail.as_deref(),
            Some("HDA NVidia at 0xfc080000 irq 120")
        );
        assert_eq!(cards[1].id, "Headset");
        assert!(parse_cards("").is_empty());
        assert!(parse_cards("rubbish\n").is_empty());
    }

    #[test]
    fn a_card_says_what_it_is_where_it_is_and_what_is_on_it() {
        let scratch = desk("card");
        let category = category(&scratch.machine());
        assert_eq!(category.id, "sound");
        assert_eq!(category.summary, "2 sound cards");
        let card = &category.groups[0];
        assert_eq!(card.title, "HDA-Intel - HDA NVidia");
        assert_eq!(value(card, "Identifier"), "NVidia");
        assert_eq!(value(card, "Bus address"), "0000:03:00.1");
        assert_eq!(value(card, "Vendor"), "NVIDIA (0x10de)");
        assert_eq!(value(card, "Playback devices"), "2");
        assert_eq!(value(card, "Playback"), "pcmC0D3p, pcmC0D7p");
        assert_eq!(value(card, "Codec 0"), "Nvidia GPU 9a HDMI/DP");
        assert!(
            !card.rows.iter().any(|row| row.label == "Capture devices"),
            "a card with no capture device is not given one"
        );
    }

    #[test]
    fn a_usb_card_is_described_by_the_strings_it_carries() {
        let scratch = desk("usb");
        let category = category(&scratch.machine());
        let card = &category.groups[1];
        assert_eq!(value(card, "USB product"), "Example USB Headset");
        assert_eq!(value(card, "Capture devices"), "1");
    }

    #[test]
    fn a_machine_with_no_sound_has_no_sound_page() {
        let scratch = Scratch::new("sound-none");
        let category = category(&scratch.machine());
        assert!(category.groups.is_empty());
    }
}
