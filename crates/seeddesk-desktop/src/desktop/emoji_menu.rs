use super::*;

use seeddesk_core::desktop_protocol::{InputRoutingAction, KeyInputTarget};
use seeddesk_locale::Language;
use seeddesk_ui::emoji_catalog::{self, Emoji};

// The target window keeps IME focus while the Emoji heading is open (the menu claims no input
// method), so broker InputRoutingAction::InsertText types directly into it.
// When no program window holds keyboard focus, the chosen emoji falls back to the clipboard.

thread_local! {
    static EMOJI_MENU_ROWS: RefCell<Option<(Language, Rc<Vec<MenuItem>>)>> = const { RefCell::new(None) };
}

pub(super) fn emoji_menu_rows() -> Rc<Vec<MenuItem>> {
    let language = locale_preferences().language;
    if let Some(rows) = EMOJI_MENU_ROWS.with(|held| {
        held.borrow()
            .as_ref()
            .filter(|(named, _)| *named == language)
            .map(|(_, rows)| Rc::clone(rows))
    }) {
        return rows;
    }
    let catalog = emoji_catalog::catalog();
    let detail = ui_static("Enter types it where you were typing.");
    let rows = Rc::new(
        catalog
            .emoji
            .iter()
            .enumerate()
            .map(|(index, emoji)| emoji_menu_row(catalog, index, emoji, language, detail))
            .collect::<Vec<_>>(),
    );
    EMOJI_MENU_ROWS.with(|held| *held.borrow_mut() = Some((language, Rc::clone(&rows))));
    rows
}

fn emoji_menu_row(
    catalog: &emoji_catalog::Catalog,
    index: usize,
    emoji: &Emoji,
    language: Language,
    detail: &str,
) -> MenuItem {
    let (shown, other) = match language {
        Language::German => (emoji.german, emoji.english),
        // The catalogue supplies English and German emoji names; other
        // interface languages display English and can search both.
        _ => (emoji.english, emoji.german),
    };
    let mut name = shown.name.to_owned();
    if let Some(first) = name.chars().next() {
        name.replace_range(..first.len_utf8(), &first.to_uppercase().to_string());
    }
    let group = catalog
        .groups
        .get(emoji.group)
        .map_or("", |group| ui_static_group(group));
    let search = [shown.name, other.name, group]
        .into_iter()
        .chain(shown.keywords())
        .chain(other.keywords())
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase();
    MenuItem {
        key: Rc::from(shown.name.to_lowercase().as_str()),
        search: Rc::from(search.as_str()),
        name: Rc::from(name.as_str()),
        detail: Rc::from(detail),
        mark: WindowMark::Art(WindowIcon::Plain),
        filter: MenuFilter::Emoji,
        repository: None,
        action: MenuAction::InsertEmoji(index),
        keys: None,
    }
}

fn ui_static_group(group: &str) -> &'static str {
    match group {
        "Smileys & Emotion" => ui_static("Smileys & Emotion"),
        "People & Body" => ui_static("People & Body"),
        "Animals & Nature" => ui_static("Animals & Nature"),
        "Food & Drink" => ui_static("Food & Drink"),
        "Travel & Places" => ui_static("Travel & Places"),
        "Activities" => ui_static("Activities"),
        "Objects" => ui_static("Objects"),
        "Symbols" => ui_static("Symbols"),
        "Flags" => ui_static("Flags"),
        _ => "",
    }
}

pub(super) fn menu_emoji(action: MenuAction) -> Option<&'static str> {
    match action {
        MenuAction::InsertEmoji(index) => emoji_catalog::catalog()
            .emoji
            .get(index)
            .map(|emoji| emoji.text),
        _ => None,
    }
}

/// Whether an unsearched Emoji heading lists this row: the base emoji do,
/// and their skin tones answer a search.
pub(super) fn emoji_listed_unsearched(item: &MenuItem) -> bool {
    match item.action {
        MenuAction::InsertEmoji(index) => emoji_catalog::catalog()
            .emoji
            .get(index)
            .is_some_and(|emoji| !emoji.toned),
        _ => false,
    }
}

/// Ranks a lowercased query against an Emoji row (lower is better, None if any word fails to
/// prefix-match a row word).
/// Order: name starting with whole query < names holding every word < keywords, other-language
/// name, or group.
pub(super) fn emoji_match_rank(item: &MenuItem, query: &str) -> Option<u8> {
    fn words(text: &str) -> impl Iterator<Item = &str> + Clone {
        text.split(|letter: char| !letter.is_alphanumeric())
            .filter(|word| !word.is_empty())
    }
    let wanted = words(query);
    wanted.clone().next()?;
    let answers = |text: &str| {
        wanted
            .clone()
            .all(|word| words(text).any(|candidate| candidate.starts_with(word)))
    };
    if item.key.starts_with(query) {
        Some(0)
    } else if answers(&item.key) {
        Some(1)
    } else if answers(&item.search) {
        Some(2)
    } else {
        None
    }
}

/// Types the chosen emoji into the window holding the keyboard, or puts it
/// on the clipboard when no program window holds it.
pub(super) fn insert_emoji(state: &DesktopState, index: usize) -> DesktopAction {
    let Some(text) = emoji_catalog::catalog()
        .emoji
        .get(index)
        .map(|emoji| emoji.text)
    else {
        return DesktopAction::None;
    };
    match state.input_routing.keyboard_target {
        Some(target) if matches!(target.target, KeyInputTarget::Window { .. }) => {
            DesktopAction::InputRouting {
                input: InputRoutingAction::InsertText {
                    text: text.to_owned(),
                    target,
                },
            }
        }
        _ => copy_text_action(text.to_owned()),
    }
}

pub(super) fn emoji_menu_empty_text() -> &'static str {
    ui_static("No emoji answers that")
}

pub(super) fn toggle_emoji_menu(state: &mut DesktopState) {
    toggle_menu_heading(state, MenuFilter::Emoji);
}
