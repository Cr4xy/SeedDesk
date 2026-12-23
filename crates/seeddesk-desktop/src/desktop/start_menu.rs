use super::*;

/// One program entry offered by the Start menu.
/// All rendered fields and search text are precomputed when the list is built because search runs
/// on every keystroke.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct MenuItem {
    pub(super) name: Rc<str>,
    /// Lowercased name used for query matching.
    /// Precomputed at build time so keystroke filtering avoids lowercasing hundreds of names on
    /// every keystroke.
    pub(super) key: Rc<str>,
    pub(super) detail: Rc<str>,
    pub(super) mark: WindowMark,
    pub(super) search: Rc<str>,
    pub(super) filter: MenuFilter,
    /// The Asset Repository this row belongs to; built-in and system apps have
    /// none. Kept with the row so filtering and drawing use the same source.
    pub(super) repository: Option<Rc<str>>,
    pub(super) action: MenuAction,
    /// The keys that do what this row does, as the layout prints them, drawn at
    /// the row's far edge. Only desktop actions and the sheet of keys carry
    /// them.
    pub(super) keys: Option<Rc<str>>,
}

pub(super) type MenuList = (Rc<Vec<program::Application>>, Rc<Vec<MenuItem>>);
type JoinedMenuList = (
    Rc<Vec<MenuItem>>,
    Rc<Vec<MenuItem>>,
    Rc<Vec<MenuItem>>,
    Rc<Vec<MenuItem>>,
);

thread_local! {
    pub(super) static MENU_CATALOG_OPEN: Cell<bool> = const { Cell::new(false) };
    static MENU_CATALOG_READY: Cell<Option<Instant>> = const { Cell::new(None) };
    /// Enter submitted while a fresh catalog answer is still unavailable.
    /// It belongs to this uninterrupted search, never to a later menu session.
    static MENU_PENDING_ACTIVATION: RefCell<Option<PendingMenuActivation>> = const { RefCell::new(None) };
    /// The menu's list, and the catalog it was built from — kept so that a
    /// scan which found the same programs as last time is not turned into rows
    /// a second time, and one that found other programs is.
    pub(super) static MENU_ITEMS: RefCell<Option<MenuList>> = const { RefCell::new(None) };
    static MENU_WITH_CLIPBOARD: RefCell<Option<JoinedMenuList>> = const { RefCell::new(None) };
    /// Kept process-local outside GenerationState so GenerationState stays compatible across
    /// desktop reloads.
    pub(super) static MENU_SESSION: RefCell<MenuSession> = RefCell::new(MenuSession::default());
    /// Last pointer press inside the search field, kept outside GenerationState and MenuSession
    /// like unfinished pointer gestures.
    /// Forgetting it on reload only costs an in-progress multi-click or swept selection.
    pub(super) static MENU_SEARCH_PRESS: RefCell<Option<MenuSearchPress>> = const { RefCell::new(None) };
    #[cfg(test)]
    pub(super) static TEST_MENU_SEARCH_TIME: RefCell<Option<Instant>> = const { RefCell::new(None) };
    /// Active scrollbar thumb drag, kept outside GenerationState as a transient pointer gesture.
    /// A reload stops the drag cleanly while leaving the list at its scrolled position.
    pub(super) static MENU_SCROLL_DRAG: RefCell<Option<MenuScrollDrag>> = const { RefCell::new(None) };
}

/// Active scrollbar thumb drag state: holding button and pointer offset below the thumb's top edge
/// (grip).
/// Preserving grip prevents the thumb from jumping to align its top edge with the pointer before
/// motion begins.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct MenuScrollDrag {
    pub(super) button: u32,
    pub(super) grip: f64,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct MenuSearchPress {
    pub(super) at: Instant,
    pub(super) position: Point,
    /// 1 for a press that placed the caret, 2 for the one that took a word, 3
    /// for the one that took the whole line. A fourth press starts over.
    pub(super) count: usize,
    pub(super) dragging: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct MenuSession {
    /// Search query text, caret, and selection.
    /// Uses Editor—the same model as desktop tile renaming—so caret navigation and selection
    /// keybindings behave identically.
    pub(super) editor: Editor,
    pub(super) filter: MenuFilter,
    /// The first listed row the viewport shows, counted in rows rather than
    /// pixels so that every drawn row stands whole inside the panel.
    pub(super) first: usize,
    /// Wheel travel smaller than one row, kept until the next frame.
    pub(super) scroll_remainder: f64,
    pub(super) selected: usize,
    /// The clipboard read this field is waiting for, by the name it was asked
    /// under. Nothing while the field is waiting for none, which is every
    /// moment except the one between a Ctrl+V and its answer.
    pub(super) paste: Option<u64>,
}

impl MenuSession {
    pub(super) fn query(&self) -> &str {
        self.editor.text()
    }
}

/// The longest query the field will hold. A search is a word or two; this
/// stands far above every real one and keeps a key held down from growing a
/// string the panel then measures on every frame.
pub(super) const MAX_MENU_QUERY: usize = 128;

pub(super) fn menu_session() -> MenuSession {
    MENU_SESSION.with(|session| session.borrow().clone())
}

pub(super) fn update_menu_session(update: impl FnOnce(&mut MenuSession)) {
    MENU_SESSION.with(|session| {
        let mut session = session.borrow_mut();
        update(&mut session);
        MENU_PENDING_ACTIVATION.with(|pending| {
            let mut pending = pending.borrow_mut();
            if pending
                .as_ref()
                .is_some_and(|request| !request.matches(&session))
            {
                *pending = None;
            }
        });
    });
}

#[derive(Clone)]
struct PendingMenuActivation {
    output: usize,
    query: String,
    filter: MenuFilter,
    selected: usize,
    identity: Option<MenuLaunchIdentity>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum MenuLaunchIdentity {
    Own(&'static str),
    Repository(String),
    Desktop(String),
    Action(DesktopCommand),
    /// One kept copy, by the broker's identity for it.
    Clipboard(u64),
}

pub(super) fn menu_launch_identity(
    action: MenuAction,
    catalog: &[program::Application],
) -> Option<MenuLaunchIdentity> {
    match action {
        MenuAction::Launch { application_id, .. } => Some(MenuLaunchIdentity::Own(application_id)),
        MenuAction::LaunchCatalog(index) => catalog_applications()
            .get(index)
            .map(|application| MenuLaunchIdentity::Repository(application.id.clone())),
        MenuAction::LaunchEntry(index) => catalog
            .get(index)
            .map(|application| MenuLaunchIdentity::Desktop(application.desktop_id.clone())),
        MenuAction::Desktop(command) => Some(MenuLaunchIdentity::Action(command)),
        MenuAction::RestoreClipboard(entry) => Some(MenuLaunchIdentity::Clipboard(entry)),
        _ => None,
    }
}

impl PendingMenuActivation {
    fn matches(&self, session: &MenuSession) -> bool {
        self.query == session.query()
            && self.filter == session.filter
            && self.selected == session.selected
    }
}

pub(super) fn defer_menu_activation(
    output: usize,
    selected: Option<MenuAction>,
    catalog: &[program::Application],
) {
    let session = menu_session();
    MENU_PENDING_ACTIVATION.with(|pending| {
        *pending.borrow_mut() = Some(PendingMenuActivation {
            output,
            query: session.query().to_owned(),
            filter: session.filter,
            selected: session.selected,
            identity: selected.and_then(|action| menu_launch_identity(action, catalog)),
        });
    });
}

fn cancel_pending_menu_activation() {
    MENU_PENDING_ACTIVATION.with(|pending| *pending.borrow_mut() = None);
}

/// Resolve submitted Enter against the fresh answer, once its targets settle.
/// Navigation, editing, closing or a protective input owner retires the request.
pub(super) fn poll_pending_menu_activation(state: &mut DesktopState) -> DesktopAction {
    let Some(request) = MENU_PENDING_ACTIVATION.with(|pending| pending.borrow().clone()) else {
        return DesktopAction::None;
    };
    let session = menu_session();
    let Some((_, output)) = open_menu_output(state).filter(|(index, _)| *index == request.output)
    else {
        cancel_pending_menu_activation();
        return DesktopAction::None;
    };
    if !request.matches(&session)
        || InteractionRoute::of(state).keyboard() != InteractionOwner::Shell
    {
        cancel_pending_menu_activation();
        return DesktopAction::None;
    }
    // Adopting a completed catalog establishes its own settling interval.
    let (catalog, items) = menu_list();
    if menu_catalog_settle_wait().is_some() {
        return DesktopAction::None;
    }
    cancel_pending_menu_activation();
    let layout = menu_layout_of(output, &items, &session);
    let selected = match request.identity {
        Some(identity) => layout.as_ref().and_then(|layout| {
            layout.matched.iter().copied().find(|index| {
                menu_launch_identity(items[*index].action, &catalog).as_ref() == Some(&identity)
            })
        }),
        None => layout.as_ref().and_then(MenuLayout::selected_item),
    };
    selected.map_or(DesktopAction::None, |item| {
        activate_menu_action(state, items[item].action, output, &catalog)
    })
}

/// Edit the search query and reset scroll/selection (`first` and `selected`) to the top.
/// Each edit is a new query whose prior selected row may no longer match or appear.
pub(super) fn update_menu_query(update: impl FnOnce(&mut Editor)) {
    update_menu_session(|session| {
        update(&mut session.editor);
        session.first = 0;
        session.selected = 0;
    });
}

/// Move the caret or selection inside the query field.
/// Deliberately separate from update_menu_query so list scroll position and selected row are
/// preserved when the query text is unchanged.
pub(super) fn move_menu_caret(update: impl FnOnce(&mut Editor)) {
    update_menu_session(|session| update(&mut session.editor));
}

/// How many more characters the field can take, counting what a selection would
/// give back: a full field is still typeable over.
pub(super) fn menu_query_room(editor: &Editor) -> usize {
    let selected = editor
        .selected_text()
        .map_or(0, |selected| selected.chars().count());
    MAX_MENU_QUERY.saturating_sub(editor.text().chars().count() - selected)
}

pub(super) fn menu_catalog_settle_wait() -> Option<Duration> {
    if !MENU_CATALOG_OPEN.with(Cell::get) {
        return None;
    }
    if program::catalog_refresh_pending() {
        return Some(Duration::from_millis(100));
    }
    MENU_CATALOG_READY
        .with(Cell::get)
        .and_then(|ready| ready.checked_duration_since(keyboard_now()))
        .filter(|wait| !wait.is_zero())
}

/// The scan can change system answers; own and repository rows are already final.
pub(super) fn menu_action_pending(action: MenuAction) -> bool {
    // An emoji is typed from the shared catalogue, which no program scan
    // changes: it never waits for one to settle.
    if matches!(action, MenuAction::InsertEmoji(_)) {
        return false;
    }
    if program::catalog_refresh_pending() {
        matches!(action, MenuAction::LaunchEntry(_))
    } else {
        menu_catalog_settle_wait().is_some()
    }
}

pub(super) fn menu_catalog_layout_settling() -> bool {
    !program::catalog_refresh_pending() && menu_catalog_settle_wait().is_some()
}

pub(super) fn settle_menu_catalog(state: &DesktopState) {
    adopt_start_commands(state);
    adopt_start_keys(state);
    adopt_start_swipes(state);
    if open_menu_output(state).is_some() {
        // Only refresh sound server, radio, and appearance quick-action state while Start is open.
        // Opening Start reads it first, and changes while open hold the list still like any other
        // catalog update.
        adopt_start_quick(state);
        MENU_CATALOG_OPEN.with(|open| open.set(true));
        let _ = menu_list();
    } else {
        MENU_CATALOG_OPEN.with(|open| open.set(false));
        MENU_CATALOG_READY.with(|ready| ready.set(None));
        cancel_pending_menu_activation();
    }
}

/// Freeze the open menu list after an external update: rows, rail, and scrollbar are veiled and
/// ignore presses.
/// Submitted Enter waits for BAR_SETTLE, matching catalog refresh settling.
pub(super) fn hold_menu_list_still() {
    if MENU_CATALOG_OPEN.with(Cell::get) {
        MENU_CATALOG_READY.with(|ready| ready.set(Some(keyboard_now() + BAR_SETTLE)));
        set_menu_scroll_drag(None);
    }
}

/// Opens the Start menu on `heading`, or puts it away when it already stands
/// there: Super+V's meaning for the clipboard history, Super+K's for the
/// keyboard shortcuts, and Super+period's for emoji.
pub(super) fn toggle_menu_heading(state: &mut DesktopState, heading: MenuFilter) {
    if open_menu_output(state).is_some() && menu_session().filter == heading {
        update_generation_state(state, |generation| generation.menu_output = None);
        return;
    }
    if open_menu_output(state).is_none() {
        toggle_menu(state);
        if open_menu_output(state).is_none() {
            return;
        }
    }
    update_menu_session(|session| {
        session.filter = heading;
        session.first = 0;
        session.selected = 0;
    });
}

pub(super) fn reset_menu_session() {
    MENU_CATALOG_OPEN.with(|open| open.set(false));
    MENU_CATALOG_READY.with(|ready| ready.set(None));
    cancel_pending_menu_activation();
    MENU_SESSION.with(|session| *session.borrow_mut() = MenuSession::default());
    end_menu_search_press();
    set_menu_scroll_drag(None);
}

pub(super) fn menu_scroll_drag() -> Option<MenuScrollDrag> {
    MENU_SCROLL_DRAG.with(|drag| *drag.borrow())
}

pub(super) fn set_menu_scroll_drag(drag: Option<MenuScrollDrag>) {
    MENU_SCROLL_DRAG.with(|held| *held.borrow_mut() = drag);
}

/// Lets the thumb go when `button` is the one holding it, and leaves it held
/// when another button came up: the drag belongs to the button that started
/// it, exactly as a window being moved does.
pub(super) fn end_menu_scroll_drag(button: u32) {
    MENU_SCROLL_DRAG.with(|held| {
        let mut held = held.borrow_mut();
        if held.is_some_and(|drag| drag.button == button) {
            *held = None;
        }
    });
}

/// Every program the Start menu offers: this generation's own, the user's
/// repository apps, and then everything the system has an entry for by name.
pub(super) fn menu_items() -> Rc<Vec<MenuItem>> {
    menu_list().1
}

/// Returns catalog and rows together so an async scan cannot desynchronize row indices from the
/// catalog.
pub(super) fn menu_list() -> MenuList {
    let (catalog, programs) = program_menu_list();
    let kept = clipboard_menu_rows();
    let emoji = emoji_menu_rows();
    // Clipboard rows sit after programs and Emoji rows after those so program indices stay
    // unchanged regardless of clipboard history.
    // The joined list is cached until any source list changes.
    let joined = MENU_WITH_CLIPBOARD.with(|held| {
        held.borrow()
            .as_ref()
            .filter(|(from_programs, from_kept, from_emoji, _)| {
                Rc::ptr_eq(from_programs, &programs)
                    && Rc::ptr_eq(from_kept, &kept)
                    && Rc::ptr_eq(from_emoji, &emoji)
            })
            .map(|(_, _, _, joined)| Rc::clone(joined))
    });
    let joined = joined.unwrap_or_else(|| {
        let joined = Rc::new(
            programs
                .iter()
                .chain(kept.iter())
                .chain(emoji.iter())
                .cloned()
                .collect::<Vec<_>>(),
        );
        MENU_WITH_CLIPBOARD.with(|held| {
            *held.borrow_mut() = Some((
                Rc::clone(&programs),
                Rc::clone(&kept),
                Rc::clone(&emoji),
                Rc::clone(&joined),
            ));
        });
        joined
    });
    (catalog, joined)
}

/// The program rows alone, built from the same scan that names a window's
/// program, as [`menu_list`] describes.
fn program_menu_list() -> MenuList {
    let catalog = program::applications();
    let held = MENU_ITEMS.with(|items| {
        items
            .borrow()
            .as_ref()
            .filter(|(source, _)| Rc::ptr_eq(source, &catalog))
            .map(|(source, items)| (Rc::clone(source), Rc::clone(items)))
    });
    if let Some(held) = held {
        return held;
    }
    if MENU_CATALOG_OPEN.with(Cell::get) {
        MENU_CATALOG_READY.with(|ready| ready.set(Some(keyboard_now() + BAR_SETTLE)));
        set_menu_scroll_drag(None);
    }
    let _measured = measured(SAMPLE_MENU_BUILD);
    let mut items = own_menu_applications()
        .map(|(application, detail)| MenuItem {
            name: Rc::from(ui_static(application.label)),
            key: Rc::from(ui_static(application.label).to_lowercase().as_str()),
            detail: Rc::from(ui_static(detail)),
            mark: WindowMark::Art(application.mark),
            search: Rc::from(
                format!(
                    "{} {} {detail}",
                    ui_static(application.label),
                    ui_static(detail)
                )
                .to_lowercase()
                .as_str(),
            ),
            filter: MenuFilter::Own,
            repository: None,
            action: MenuAction::Launch {
                application_id: application.application_id,
                width: application.width,
                height: application.height,
            },
            keys: None,
        })
        .collect::<Vec<_>>();
    let repository_applications = catalog_applications();
    items.extend(
        repository_applications
            .iter()
            .enumerate()
            // Noninteractive apps and unlisted check apps are omitted from menu rows, but
            // enumeration happens before filtering.
            // Catalog indices must stay intact because application launches identify entries by
            // catalog index.
            .filter(|(_, application)| !application.noninteractive && !application.unlisted)
            .map(|(index, application)| MenuItem {
                name: Rc::from(catalog_title(application)),
                key: Rc::from(catalog_title(application).to_lowercase().as_str()),
                detail: Rc::from(catalog_description(application)),
                mark: catalog_window_mark(application),
                search: Rc::from(catalog_search(application)),
                filter: MenuFilter::Catalog,
                repository: application.repository.as_deref().map(Rc::from),
                action: MenuAction::LaunchCatalog(index),
                keys: None,
            }),
    );
    items.extend(catalog.iter().enumerate().map(|(index, application)| {
        MenuItem {
            name: Rc::from(application.name.as_str()),
            key: Rc::from(application.name.to_lowercase().as_str()),
            detail: Rc::from(application.detail.as_str()),
            // Defer icon directory lookup to draw time rather than list-build time.
            // A catalog of hundreds of programs would otherwise scan icon directories for every
            // entry when only a screenful of rows are drawn.
            mark: match program_icon_name(application) {
                Some(name) => WindowMark::Picture(name),
                None if Path::new(&application.icon).is_absolute()
                    && application.command.len() == 5
                    && application.command[1]
                        == seeddesk_core::activation_exports::EXEC_ARGUMENT
                    && application.command[3]
                        == crate::dynamic_launcher::invocation::EXPORT_RECIPE =>
                {
                    WindowMark::Owned {
                        desktop_id: Rc::from(application.desktop_id.as_str()),
                        icon: Rc::from(application.icon.as_str()),
                    }
                }
                None => WindowMark::Art(WindowIcon::Plain),
            },
            search: Rc::from(application.search.as_str()),
            filter: entry_filter(application),
            repository: None,
            action: MenuAction::LaunchEntry(index),
            keys: None,
        }
    }));
    // The desktop's own actions come last: a program and an action answering
    // a query equally well list the program first. The sheet of keys follows,
    // under its own heading alone.
    items.extend(start_menu_actions());
    items.extend(start_menu_shortcuts(&catalog));
    let items = Rc::new(items);
    MENU_ITEMS.with(|held| {
        *held.borrow_mut() = Some((Rc::clone(&catalog), Rc::clone(&items)));
    });
    (catalog, items)
}

/// Icon-theme name for looking up an entry's icon, or None if unusable.
/// Absolute paths and dot-prefixed paths are rejected (like client-declared identities) so icons
/// are only read from icon directories.
pub(super) fn program_icon_name(application: &program::Application) -> Option<Rc<str>> {
    let icon = application.icon.trim();
    let usable = !icon.is_empty()
        && !icon.starts_with('.')
        && icon.chars().all(|letter| {
            letter.is_ascii_alphanumeric() || matches!(letter, '.' | '-' | '_' | '+')
        });
    usable.then(|| Rc::from(icon))
}

/// The rail heading one entry stands under: the first that claims a category
/// the entry declares, and [`MenuFilter::Other`] for an entry that declares
/// none of them.
pub(super) fn entry_filter(application: &program::Application) -> MenuFilter {
    MENU_CATEGORIES
        .iter()
        .position(|category| {
            category
                .declared
                .iter()
                .any(|declared| application.categories.iter().any(|held| held == declared))
        })
        .map_or(MenuFilter::Other, MenuFilter::Category)
}

/// Rank how well item matches query (lower is better), prioritizing name prefix > name substring >
/// whole-word description/keyword prefix match (hyphen/dot words like Wi-Fi match without
/// punctuation).
/// Whole-word matching on descriptions avoids noisy mid-word hits on short stubs (e.g. `tr`
/// matching `instrument`); ties preserve source order (own, repo, system).
pub(super) fn menu_match_rank(item: &MenuItem, query: &str) -> Option<u8> {
    if query.is_empty() {
        return Some(0);
    }
    if item.key.starts_with(query) {
        return Some(0);
    }
    if a_word_begins_with(&item.key, query) {
        return Some(1);
    }
    if item.key.contains(query) {
        return Some(2);
    }
    if a_word_begins_with(&item.search, query) {
        return Some(3);
    }
    let terms = query.split_whitespace().collect::<Vec<_>>();
    if terms.len() < 2 {
        return None;
    }
    let mut all_in_name = true;
    for term in terms {
        if a_word_begins_with(&item.key, term) {
            continue;
        }
        if !a_word_begins_with(&item.search, term) {
            return None;
        }
        all_in_name = false;
    }
    Some(if all_in_name { 1 } else { 3 })
}

/// Whether some word of `text` begins with `term`, counting a word written
/// with dashes or dots inside it (`wi-fi`, `e.mail`) also as the word it is
/// said as.
fn a_word_begins_with(text: &str, term: &str) -> bool {
    text.split(|letter: char| !letter.is_alphanumeric())
        .any(|word| word.starts_with(term))
        || text
            .split_whitespace()
            .filter(|chunk| chunk.contains(|letter: char| !letter.is_alphanumeric()))
            .any(|chunk| {
                chunk
                    .chars()
                    .filter(|letter| letter.is_alphanumeric())
                    .collect::<String>()
                    .starts_with(term)
            })
}

/// Whether rail heading admits items filed under filed.
/// All includes all programs, SeedDesk includes both built-in generation apps and repository-native
/// apps, while My Apps shows only repository apps.
pub(super) fn menu_filter_admits(heading: MenuFilter, filed: MenuFilter) -> bool {
    match heading {
        MenuFilter::All => !matches!(
            filed,
            MenuFilter::Clipboard | MenuFilter::Shortcuts | MenuFilter::Emoji
        ),
        MenuFilter::Own => matches!(filed, MenuFilter::Own | MenuFilter::Catalog),
        heading => heading == filed,
    }
}

/// Every listed program answering the menu's query and heading, best answer
/// first, as indices into [`menu_items`].
pub(super) fn menu_matches(items: &[MenuItem], session: &MenuSession) -> Vec<usize> {
    let query = session.query().trim().to_lowercase();
    // Kept copies stay newest first whatever is typed: a search narrows the
    // history to the copies holding those words, and the order they were made
    // in is how a person finds the one they mean among them.
    if session.filter == MenuFilter::Clipboard {
        return items
            .iter()
            .enumerate()
            .filter(|(_, item)| item.filter == MenuFilter::Clipboard)
            .filter(|(_, item)| query.is_empty() || item.search.contains(query.as_str()))
            .map(|(index, _)| index)
            .collect();
    }
    // Emoji stand in Unicode's order, which keeps faces with faces and flags
    // with flags; a search ranks its answers and also offers skin tones.
    if session.filter == MenuFilter::Emoji {
        let mut ranked = items
            .iter()
            .enumerate()
            .filter(|(_, item)| item.filter == MenuFilter::Emoji)
            .filter_map(|(index, item)| {
                if query.is_empty() {
                    emoji_listed_unsearched(item).then_some((0, index))
                } else {
                    emoji_match_rank(item, &query).map(|rank| (rank, index))
                }
            })
            .collect::<Vec<_>>();
        ranked.sort_by_key(|(rank, _)| *rank);
        return ranked.into_iter().map(|(_, index)| index).collect();
    }
    // The sheet of keys keeps the catalogue's grouping whatever is typed. A
    // query may also be the keys themselves, such as `super+l`.
    if session.filter == MenuFilter::Shortcuts {
        return items
            .iter()
            .enumerate()
            .filter(|(_, item)| item.filter == MenuFilter::Shortcuts)
            .filter(|(_, item)| {
                item.search.contains(query.as_str()) || menu_match_rank(item, &query).is_some()
            })
            .map(|(index, _)| index)
            .collect();
    }
    let mut ranked = items
        .iter()
        .enumerate()
        .filter(|(_, item)| menu_filter_admits(session.filter, item.filter))
        // Unsearched, the list of everything is the programs; the actions
        // join it once something is typed, and stand on their own heading.
        .filter(|(_, item)| {
            item.filter != MenuFilter::Actions
                || session.filter == MenuFilter::Actions
                || !query.is_empty()
        })
        .filter_map(|(index, item)| menu_match_rank(item, &query).map(|rank| (rank, index)))
        .collect::<Vec<_>>();
    if session.filter == MenuFilter::Own {
        ranked.sort_by(|(left_rank, left), (right_rank, right)| {
            items[*left]
                .repository
                .cmp(&items[*right].repository)
                .then(left_rank.cmp(right_rank))
        });
    } else {
        ranked.sort_by_key(|(rank, _)| *rank);
    }
    ranked.into_iter().map(|(_, index)| index).collect()
}

/// Ordered rail headings: All, Own, repository apps, non-empty categories, Other, Actions,
/// Shortcuts, Clipboard, Emoji.
/// Empty program categories are omitted; Shortcuts, Clipboard, and Emoji always remain.
pub(super) fn menu_rail_filters(items: &[MenuItem]) -> Vec<MenuFilter> {
    let mut filters = vec![MenuFilter::All];
    filters.extend(
        std::iter::once(MenuFilter::Own)
            .chain(std::iter::once(MenuFilter::Catalog))
            .chain((0..MENU_CATEGORIES.len()).map(MenuFilter::Category))
            .chain(std::iter::once(MenuFilter::Other))
            .chain(std::iter::once(MenuFilter::Actions))
            .filter(|filter| {
                items
                    .iter()
                    .any(|item| menu_filter_admits(*filter, item.filter))
            }),
    );
    // The keyboard shortcuts and the clipboard history are headings whether
    // or not anything stands under them, because Super+K and Super+V open on
    // them and an empty heading says why it is empty.
    filters.push(MenuFilter::Shortcuts);
    filters.push(MenuFilter::Clipboard);
    // Super+period opens on the emoji, which stand last.
    filters.push(MenuFilter::Emoji);
    filters
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct MenuRow {
    pub(super) rectangle: Rect,
    /// Which of the answers this row stands for, so a press activates the
    /// program the row draws rather than the one that was in its place before
    /// the last keystroke.
    pub(super) matched: usize,
}

/// Shared layout used by both rendering and hit testing so visual boxes match pointer targets.
/// On small screens sections drop outside-in: rail drops before names narrow too far, footer drops
/// before the list has no row height.
pub(super) struct MenuLayout {
    pub(super) search: Rect,
    /// Text-line rect inside the search box, shared between text drawing and click-to-caret hit
    /// testing so pointer clicks land accurately on characters.
    pub(super) search_text: Rect,
    pub(super) rail: Option<Rect>,
    pub(super) rail_rows: Vec<(Rect, MenuFilter)>,
    /// The viewport the rows stand in, whether or not any do.
    pub(super) list: Rect,
    pub(super) rows: Vec<MenuRow>,
    /// Dividers between source groups in the SeedDesk category, outside the
    /// clickable rows. They share the rows' fixed slots so scrolling and
    /// keyboard movement still count applications alone.
    pub(super) separators: Vec<Rect>,
    /// The line under the list describing the standing program, on a panel
    /// tall enough to carry one.
    pub(super) status: Option<Rect>,
    /// The scrollbar's track and thumb, on a list with more rows than it can
    /// show at once.
    pub(super) scrollbar: Option<(Rect, Rect)>,
    pub(super) footer: Option<Rect>,
    /// Non-interactive full-width account line (avatar + name) at the top of the footer.
    /// Omitted when the footer is too short for both lines, keeping only the action buttons.
    pub(super) account: Option<Rect>,
    pub(super) footer_buttons: Vec<(Rect, usize)>,
    /// Every program the query and the heading answer, as indices into
    /// [`menu_items`].
    pub(super) matched: Vec<usize>,
    /// The first shown row, and the row the keyboard is standing on, both
    /// already clamped to what the list really holds.
    pub(super) first: usize,
    pub(super) selected: usize,
    /// How many rows the viewport can show at once.
    pub(super) shown: usize,
}

impl MenuLayout {
    pub(super) fn selected_item(&self) -> Option<usize> {
        self.matched.get(self.selected).copied()
    }

    /// Hit-test column for the scrollbar, spanning the track, gap, and outer panel padding for the
    /// full list height.
    /// The visual 6px bar is too narrow to click reliably, and widening into adjacent empty space
    /// avoids dead clicks.
    pub(super) fn scrollbar_reach(&self) -> Option<Rect> {
        let (track, _) = self.scrollbar?;
        let s = shell_spacing();
        let gap = shell_px(s.start_scrollbar_gap);
        Some(Rect {
            x: track.x - gap,
            y: self.list.y,
            width: gap + shell_px(s.start_scrollbar_width) + shell_px(s.start_padding),
            height: self.list.height,
        })
    }
}

/// First visible row when the scrollbar thumb's top edge is at thumb_y, clamped to valid scroll
/// bounds.
/// Exact inverse of layout thumb positioning; returns layout.first when the list does not scroll.
pub(super) fn menu_row_at_thumb(layout: &MenuLayout, thumb_y: f64) -> usize {
    let Some((track, thumb)) = layout.scrollbar else {
        return layout.first;
    };
    let hidden = layout.matched.len().saturating_sub(layout.shown);
    row_at_thumb(track, thumb, hidden, thumb_y).unwrap_or(layout.first)
}

/// First visible row for a list hidden rows longer than its viewport when thumb's top is at thumb_y
/// along track (for lists placing thumb at first / hidden).
/// Returns None when the thumb has no travel.
pub(super) fn row_at_thumb(track: Rect, thumb: Rect, hidden: usize, thumb_y: f64) -> Option<usize> {
    let travel = track.height - thumb.height;
    if hidden == 0 || travel <= 0 {
        return None;
    }
    let along = ((thumb_y - f64::from(track.y)) / f64::from(travel)).clamp(0.0, 1.0);
    // Saturating and finite: the ratio is clamped, and a thumb position that
    // is not a number at all reads as the top of the list.
    let row = (along * hidden as f64).round() as usize;
    Some(row.min(hidden))
}

/// Return (magnifier_box, query_text_box) inside search so text begins immediately after the icon.
/// The text box leaves caret width inside the right padding so the caret remains inside the field
/// at the end of a full query.
pub(super) fn menu_search_boxes(search: Rect) -> (Rect, Rect) {
    let s = shell_spacing();
    let search_padding = shell_px(s.start_search_padding);
    let mark = Rect {
        x: search.x + search_padding,
        y: search.y + (search.height - START_FOOTER_ICON_SIZE) / 2,
        width: START_FOOTER_ICON_SIZE,
        height: START_FOOTER_ICON_SIZE,
    };
    let left = mark.right() + shell_px(s.start_search_icon_gap);
    let text = Rect {
        x: left,
        y: search.y + (search.height - body_font().line_height) / 2,
        width: (search.right() - search_padding - shell_px(s.start_caret_width) - left).max(0),
        height: body_font().line_height,
    };
    (mark, text)
}

pub(super) fn menu_panel_rect(output: ShellOutput) -> Rect {
    let s = shell_spacing();
    let area = clear_of_bar(output);
    panel_on_bar(
        output,
        shell_px(s.start_width).min(area.width),
        shell_px(s.start_height).min(area.height).max(0),
        section_panel_along(output, BarSection::Launcher, 0),
    )
}

pub(super) fn menu_layout(output: ShellOutput) -> Option<MenuLayout> {
    let items = menu_items();
    menu_layout_of(output, &items, &menu_session())
}

/// The same layout against a stated list and session, which is what lets both
/// the drawing and the tests lay one out without reaching for the thread's own.
pub(super) fn menu_layout_of(
    output: ShellOutput,
    items: &[MenuItem],
    session: &MenuSession,
) -> Option<MenuLayout> {
    let s = shell_spacing();
    let padding = shell_px(s.start_padding);
    let min_list_width = shell_px(s.start_min_list_width);
    let search_height = shell_px(s.start_search_height);
    let row_height = shell_px(s.start_row_height);
    let footer_height = shell_px(s.start_footer_height);
    let status_height = detail_font().line_height + 4;
    let status_gap = shell_px(s.start_status_gap);
    let rail_width = shell_px(s.start_rail_width);
    let rail_row_height = shell_px(s.start_rail_row_height);
    let scrollbar_width = shell_px(s.start_scrollbar_width);
    let scrollbar_gap = shell_px(s.start_scrollbar_gap);
    let separator_height = shell_px(s.menu_separator_height);
    let panel = menu_panel_rect(output);
    let inner = Rect {
        x: panel.x + padding,
        y: panel.y + padding,
        width: panel.width - padding * 2,
        height: panel.height - padding * 2,
    };
    if inner.width < min_list_width || inner.height < search_height + row_height {
        return None;
    }
    let search = Rect {
        height: search_height,
        ..inner
    };
    let (_, search_text) = menu_search_boxes(search);
    // Footer sits on the panel edge outside padding so its top divider spans full width.
    // On short panels, drop the account line before footer buttons, and buttons before the last
    // list row.
    let body_top = search.bottom() + padding;
    let footer = [
        padding + menu_account_height() + footer_height,
        footer_height,
    ]
    .into_iter()
    .find(|height| panel.bottom() - height - padding - body_top >= row_height)
    .map(|height| Rect {
        x: panel.x,
        y: panel.bottom() - height,
        width: panel.width,
        height,
    });
    let account = footer
        .filter(|footer| footer.height > footer_height)
        .map(|footer| Rect {
            x: footer.x + padding,
            y: footer.y + padding,
            width: footer.width - padding * 2,
            height: menu_account_height(),
        });
    let below_body = footer.map_or(inner.bottom(), |footer| footer.y - padding);
    // The status line is the first thing a short panel gives up: it says
    // something about a row, where the rows themselves are what the menu is.
    let status_fits = below_body - status_height - status_gap - body_top >= row_height;
    let status = status_fits.then_some(Rect {
        x: inner.x,
        y: below_body - status_height,
        width: inner.width,
        height: status_height,
    });
    let body_bottom = status.map_or(below_body, |status| status.y - status_gap);
    let body = Rect {
        x: inner.x,
        y: body_top,
        width: inner.width,
        height: body_bottom - body_top,
    };
    let rail_fits = body.width - rail_width - padding >= min_list_width;
    let rail = rail_fits.then_some(Rect {
        width: rail_width,
        ..body
    });
    let list = rail.map_or(body, |rail| Rect {
        x: rail.right() + padding,
        width: body.right() - rail.right() - padding,
        ..body
    });
    let shown = usize::try_from(list.height / row_height).unwrap_or(0);
    // Return None when zero rows fit: the empty panel still shows Menu was pressed,
    // and skipping layout avoids zero-height boxes that the broker refuses to draw.
    if shown == 0 {
        return None;
    }
    let matched = menu_matches(items, session);
    // Scrolled to whole rows, so every row the panel draws stands whole inside
    // it: the shell's scene has no clipping, and a row half outside the list
    // would be a row drawn over the panel's own edge.
    let first = session.first.min(matched.len().saturating_sub(shown));
    let selected = session.selected.min(matched.len().saturating_sub(1));
    let scrolls = matched.len() > shown;
    let row_width = if scrolls {
        list.width - scrollbar_width - scrollbar_gap
    } else {
        list.width
    };
    let mut separators = Vec::new();
    let rows = matched
        .iter()
        .enumerate()
        .skip(first)
        .take(shown)
        .map(|(matched_index, item)| {
            let mut rectangle = Rect {
                x: list.x,
                y: list.y
                    + i32::try_from(matched_index - first).expect("a shown row count fits i32")
                        * row_height,
                width: row_width,
                height: row_height,
            };
            let begins_repository = session.filter == MenuFilter::Own
                && matched_index > 0
                && items[matched[matched_index - 1]].repository != items[*item].repository;
            if begins_repository {
                let gap = separator_height.min((rectangle.height - START_ROW_ICON_SIZE).max(1));
                separators.push(Rect {
                    y: rectangle.y + gap / 2,
                    height: 1,
                    ..rectangle
                });
                rectangle.y += gap;
                rectangle.height -= gap;
            }
            MenuRow {
                rectangle,
                matched: matched_index,
            }
        })
        .collect::<Vec<_>>();
    let scrollbar = scrolls.then(|| {
        let track = Rect {
            x: list.right() - scrollbar_width,
            y: list.y,
            width: scrollbar_width,
            height: i32::try_from(shown).expect("a shown row count fits i32") * row_height,
        };
        let listed = i64::try_from(matched.len()).expect("a listed program count fits i64");
        let visible = i64::try_from(shown).expect("a shown row count fits i64");
        let height = (i64::from(track.height) * visible / listed.max(1))
            .try_into()
            .unwrap_or(track.height);
        let height = height.clamp(START_SCROLLBAR_MIN_THUMB.min(track.height), track.height);
        let travel = i64::from(track.height - height);
        let offset = (travel * i64::try_from(first).expect("a first row index fits i64")
            / (listed - visible).max(1))
        .try_into()
        .unwrap_or(0);
        let thumb = Rect {
            y: track.y + offset,
            height,
            ..track
        };
        (track, thumb)
    });
    let rail_rows = rail.map_or_else(Vec::new, |rail| {
        menu_rail_filters(items)
            .into_iter()
            .enumerate()
            .map(|(index, filter)| {
                let rectangle = Rect {
                    x: rail.x,
                    y: rail.y
                        + i32::try_from(index).expect("a rail heading count fits i32")
                            * rail_row_height,
                    width: rail.width,
                    height: rail_row_height,
                };
                (rectangle, filter)
            })
            .filter(|(rectangle, _)| rectangle.bottom() <= rail.bottom())
            .collect()
    });
    let footer_buttons = footer.map_or_else(Vec::new, |footer| {
        menu_footer_buttons(Rect {
            y: footer.bottom() - footer_height,
            height: footer_height,
            ..footer
        })
    });
    Some(MenuLayout {
        search,
        search_text,
        rail,
        rail_rows,
        list,
        rows,
        separators,
        status,
        scrollbar,
        footer,
        account,
        footer_buttons,
        matched,
        first,
        selected,
        shown,
    })
}

/// The height of the footer's account line, which is also the edge of the
/// picture square at its start: a name's line with a little room around it.
fn menu_account_height() -> i32 {
    body_font().line_height + 8
}

/// The session buttons across the footer's line of buttons, right to left so
/// the one that ends the machine stands in the corner furthest from
/// everything else.
pub(super) fn menu_footer_buttons(footer: Rect) -> Vec<(Rect, usize)> {
    let s = shell_spacing();
    let padding = shell_px(s.start_padding);
    let icon_gap = shell_px(s.start_footer_icon_gap);
    let button_padding = shell_px(s.start_footer_button_padding);
    let button_height = shell_px(s.start_footer_button_height);
    let button_gap = shell_px(s.start_footer_button_gap);
    let mut buttons = Vec::new();
    let mut right = footer.right() - padding;
    for (index, button) in SESSION_BUTTONS.iter().enumerate().rev() {
        let marked = button.icon.map_or(0, |_| START_FOOTER_ICON_SIZE + icon_gap);
        let width = text_width(body_font(), ui_static(button.label)) + button_padding * 2 + marked;
        let rectangle = Rect {
            x: right - width,
            y: footer.y + (footer.height - button_height) / 2,
            width,
            height: button_height,
        };
        if rectangle.x < footer.x + padding {
            break;
        }
        buttons.push((rectangle, index));
        right = rectangle.x - button_gap;
    }
    buttons
}

/// Fallback HH:MM:SS formatter and layout sample for the bar clock.
/// The bar normally uses `locale_clock_lines` for the saved regional format,
/// hour cycle and seconds visibility. A leap second passes through as :60.
pub(super) fn clock_time_label(time: WallClockTime) -> String {
    format!("{:02}:{:02}:{:02}", time.hour, time.minute, time.second)
}

/// Fallback DD.MM.YYYY formatter, also used by the lock screen.
/// The bar normally uses `locale_clock_lines` for the saved regional format
/// and date/weekday visibility. An untouched profile keeps this dotted format.
pub(super) fn clock_date_label(time: WallClockTime) -> String {
    format!(
        "{:02}.{:02}.{:04}",
        time.day,
        time.month,
        time.year.rem_euclid(10_000)
    )
}

/// Gap between the bar clock's time and date lines. The two detail lines plus
/// this gap are what the bar's height must still hold with a little room above
/// and below; widening it would push the block out of the bar.
pub(super) const CLOCK_LINE_GAP: i32 = 1;
/// How far below true vertical centering the time-over-date block sits. One
/// logical pixel: about a pixel on a 1× display and two on a 2× 4K panel.
pub(super) const CLOCK_VERTICAL_NUDGE: i32 = 1;

/// Every digit of DejaVu Sans advances identically, so one sample reading
/// measures every width the clock can ever take.
pub(super) const CLOCK_LAYOUT_SAMPLE: WallClockTime = WallClockTime {
    year: 2000,
    month: 12,
    day: 28,
    hour: 23,
    minute: 59,
    second: 59,
};

/// Compute per-display FPS rounded to whole frames from each broker report.
/// Uses actual measured interval_micros (late ticks are not 1s) and omits rates when interval is 0.
pub(super) fn frame_rates(
    interval_micros: u64,
    displays: &[DisplayFrameCount],
) -> BTreeMap<String, u32> {
    if interval_micros == 0 {
        return BTreeMap::new();
    }
    displays
        .iter()
        .map(|display| {
            let scaled = u64::from(display.presented) * 1_000_000 + interval_micros / 2;
            (
                display.display.clone(),
                u32::try_from(scaled / interval_micros).unwrap_or(u32::MAX),
            )
        })
        .collect()
}

/// Format FPS label; the desktop composes on damage rather than fixed cadence, so idle shows only
/// shell-requested frames.
pub(super) fn frame_rate_label(frames_per_second: u32) -> String {
    format!("{frames_per_second} fps")
}

/// 3-digit layout sample (888) for DejaVu Sans uniform digit advances; right-aligned labels >999
/// extend left into their gap without clipping or shifting neighbors.
pub(super) const FRAME_RATE_LAYOUT_SAMPLE: u32 = 888;

/// Right-hand bar status boxes laid out right-to-left (clock, tray, frame rate, status, recording).
/// Clock and FPS use fixed-width reservations so left items never shift across ticks or before the
/// first tick; items drop if colliding with Menu.
pub(super) struct BarStatus {
    pub(super) recording: Option<Rect>,
    pub(super) frame_rate: Option<Rect>,
    pub(super) tray: Option<Rect>,
    /// The system-status group's box, or the one button that stands for the
    /// whole of it on a bar with no room for it.
    pub(super) status: Option<StatusArea>,
    pub(super) clock: Option<Rect>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RecordingReadout {
    /// A recording is running, and this many whole seconds of it exist as the
    /// broker counts them.
    Running {
        seconds: u64,
        microphone: bool,
        microphone_muted: bool,
        system: bool,
    },
    /// Stop has ended capture and sensitive-source consent; the helper is
    /// draining only already-captured media into its private draft.
    Finalizing,
    /// The helper has finished and the saver is moving the draft into the
    /// place a person can play it from.
    Saving,
    /// One has just finished and its file is written. A recording the desktop
    /// ended by itself says so in the same breath, because nobody pressed
    /// Stop and the line is the only place that can tell them.
    Saved {
        reason: Option<RecordingFailure>,
    },
    Failed,
}

impl RecordingReadout {
    pub(super) fn label(self) -> String {
        match self {
            Self::Running {
                seconds,
                microphone,
                microphone_muted,
                system,
            } => format!(
                "REC {}:{:02}{}{}",
                seconds / 60,
                seconds % 60,
                if microphone_muted {
                    ui_static(" Mic muted")
                } else if microphone {
                    ui_static(" Mic")
                } else {
                    ""
                },
                if system { ui_static(" System") } else { "" },
            ),
            Self::Finalizing => ui_static("Finalizing recording").to_owned(),
            Self::Saving => ui_static("Saving recording").to_owned(),
            Self::Saved { reason: None } => ui_static("Recording saved").to_owned(),
            Self::Saved {
                reason: Some(RecordingFailure::AudioChanged),
            } => ui_static("Saved; audio changed").to_owned(),
            Self::Saved {
                reason: Some(RecordingFailure::TargetChanged),
            } => ui_static("Saved; window changed").to_owned(),
            Self::Saved {
                reason: Some(RecordingFailure::Capture),
            } => ui_static("Saved; ended early").to_owned(),
            Self::Failed => ui_static("Recording failed").to_owned(),
        }
    }
}

/// The widest thing the recording readout ever says, which is the room it
/// reserves. Longer labels are fitted inside the slot, keeping the dot clear.
pub(super) const RECORDING_LAYOUT_SAMPLES: [RecordingReadout; 6] = [
    RecordingReadout::Running {
        seconds: 59 * 60 + 59,
        microphone: true,
        microphone_muted: true,
        system: true,
    },
    RecordingReadout::Finalizing,
    RecordingReadout::Saving,
    RecordingReadout::Saved { reason: None },
    RecordingReadout::Saved {
        reason: Some(RecordingFailure::TargetChanged),
    },
    RecordingReadout::Failed,
];

/// The dot that says a recording is running, and the gap between it and the
/// words. Drawn rather than written, so what marks a recording is a mark
/// rather than a character some font may not carry.
pub(super) const RECORDING_DOT: i32 = 8;
pub(super) const RECORDING_DOT_GAP: i32 = 6;
pub(super) const RECORDING_MARK_LENGTH: i32 = RECORDING_DOT + RECORDING_DOT_GAP;
/// Shared recording red used for both the bar dot and the capture-region frame to visually link
/// them.
pub(super) fn recording_rgba() -> [u8; 4] {
    shell_rgba(|palette| palette.status.recording)
}

/// Logical pixel thickness (3) and outward gap (1) for the recording frame.
/// Drawn outside the capture rect with a 1px gap so fractional HiDPI scaling never bleeds the
/// indicator into the recorded scene.
pub(super) const RECORDING_FRAME_THICKNESS: i32 = 3;
pub(super) const RECORDING_FRAME_GAP: i32 = 1;

fn recording_box_width() -> i32 {
    RECORDING_DOT
        + RECORDING_DOT_GAP
        + RECORDING_LAYOUT_SAMPLES
            .into_iter()
            .map(|readout| text_width(body_font(), &readout.label()))
            .max()
            .unwrap_or(0)
}

pub(super) fn clock_box_width() -> i32 {
    // The box is the wider of the two right-aligned lines, so a shorter date
    // never pulls the time left and a shorter time never spills past the date.
    text_width(detail_font(), &clock_time_label(CLOCK_LAYOUT_SAMPLE)).max(text_width(
        detail_font(),
        &clock_date_label(CLOCK_LAYOUT_SAMPLE),
    ))
}

pub(super) fn frame_rate_box_width() -> i32 {
    text_width(body_font(), &frame_rate_label(FRAME_RATE_LAYOUT_SAMPLE))
}

pub(super) fn tray_strip_width(items: usize) -> i32 {
    tray_item_width() * i32::try_from(items).expect("tray item count fits i32")
}

/// Tray capacity derived from strip width so app icon placement and shell control drawing read one
/// consistent count.
pub(super) fn tray_item_count(edge: BarEdge, tray: Rect) -> usize {
    usize::try_from(edge.length(tray) / tray_item_width())
        .expect("a tray strip has a positive length")
}

fn clock_length(edge: BarEdge) -> i32 {
    if edge.is_side() {
        side_clock_height()
    } else {
        locale_clock_width()
    }
}

fn frame_rate_length(edge: BarEdge) -> i32 {
    if edge.is_side() {
        detail_font().line_height
            * i32::try_from(side_frame_rate_lines(FRAME_RATE_LAYOUT_SAMPLE).len())
                .expect("a reading's line count fits i32")
    } else {
        frame_rate_box_width()
    }
}

pub(super) fn side_frame_rate_lines(rate: u32) -> Vec<String> {
    column_lines(
        detail_font(),
        &frame_rate_label(rate),
        side_bar_text_width(),
    )
}

/// How much of the bar the recording readout takes. A column writes a running
/// recording under its dot; what became of one is said beside the bar instead
/// ([`side_recording_notes`]).
fn recording_length(edge: BarEdge) -> i32 {
    // Wrap the host's text in the available column, which belongs to
    // the actual bar. The theme cannot choose the font used to reserve it.
    let width = side_bar_text_width();
    let _trusted = seeddesk_ui::appearance::TrustedSurface::enter();
    if edge.is_side() {
        let lines = side_recording_lines(RECORDING_LAYOUT_SAMPLES[0], width).len();
        RECORDING_DOT
            + RECORDING_DOT_GAP
            + detail_font().line_height
                * i32::try_from(lines).expect("a readout's line count fits i32")
    } else {
        recording_box_width()
    }
}

pub(super) fn side_recording_lines(readout: RecordingReadout, width: i32) -> Vec<String> {
    if !matches!(readout, RecordingReadout::Running { .. }) {
        return Vec::new();
    }
    column_lines(detail_font(), &readout.label(), width)
}

pub(super) fn bar_end_margin(edge: BarEdge) -> i32 {
    if edge.is_side() {
        tray_gap()
    } else {
        clock_margin()
    }
}

/// Return the full status group, a single overflow button, or None.
/// Never partially hides status buttons so reachable destinations do not depend on window-strip
/// width.
fn status_area(output: ShellOutput, beside: i32, limit: i32) -> Option<StatusArea> {
    let bar = bar_rect(output);
    let edge = output.edge;
    let length = output.status.group_length(edge)?;
    let box_of = |length: i32| edge.span(bar, beside - tray_gap() - length, length);
    let group = box_of(length);
    if edge.start(group) >= limit {
        return Some(StatusArea::Group(group));
    }
    let overflow = box_of(status_overflow_width());
    (edge.start(overflow) >= limit).then_some(StatusArea::Overflow(overflow))
}

impl BarStatus {
    /// Every box the status section shows.
    pub(super) fn boxes(&self) -> impl Iterator<Item = Rect> {
        [
            self.recording,
            self.frame_rate,
            self.tray,
            self.status.map(StatusArea::rectangle),
            self.clock,
        ]
        .into_iter()
        .flatten()
    }

    fn moved(self, edge: BarEdge, by: i32) -> Self {
        let move_box = |rectangle: Rect| moved_along(edge, rectangle, by);
        Self {
            recording: self.recording.map(move_box),
            frame_rate: self.frame_rate.map(move_box),
            tray: self.tray.map(move_box),
            status: self.status.map(|status| match status {
                StatusArea::Group(group) => StatusArea::Group(move_box(group)),
                StatusArea::Overflow(button) => StatusArea::Overflow(move_box(button)),
            }),
            clock: self.clock.map(move_box),
        }
    }
}

/// The status section's boxes, moved wherever the theme puts the section along the bar.
pub(super) fn bar_status(output: ShellOutput) -> BarStatus {
    bar_status_in(output, bar_layout())
}

/// The status section's boxes, moved wherever `layout` puts the section along the bar.
pub(super) fn bar_status_in(output: ShellOutput, layout: BarLayout) -> BarStatus {
    canonical_bar_status(output).moved(output.edge, bar_section_shifts_in(output, layout)[2])
}

/// The status section's boxes where Original's order of the bar puts them, at its end.
pub(super) fn canonical_bar_status(output: ShellOutput) -> BarStatus {
    if !output.bar {
        return BarStatus {
            recording: None,
            frame_rate: None,
            tray: None,
            status: None,
            clock: None,
        };
    }
    // Everything below is measured along the bar, so a row and a column carry
    // the same things in the same order: what stands left of something in a
    // row stands above it in a column.
    let bar = bar_rect(output);
    let edge = output.edge;
    let controls_end = virtual_desktop_controls_end(output);
    let margin = bar_end_margin(edge);
    // Keep at least the live dot ahead of optional readings and icons.
    // A bar too short even for that and Menu keeps its real input targets.
    let dot = RECORDING_MARK_LENGTH;
    let left_limit = controls_end + margin + if output.recording { dot } else { 0 };
    let clock_width = clock_length(edge);
    let clock_x = edge.end(bar) - margin - clock_width;
    // Keep clock and FPS adjacent at the bar end: both redraw every second, letting idle-frame diff
    // tools mask one narrow span.
    let frame_rate_width = frame_rate_length(edge);
    let frame_rate_x = clock_x - frame_rate_gap() - frame_rate_width;
    // Anchor status group from the bar end before dynamic tray icons and pre-reserve built-in tray
    // + overflow space,
    // so async tray updates never shift a status button under a click.
    let tray_reserve = if settings_fit(output) {
        tray_strip_width(built_in_tray_items().len() + 1)
    } else {
        0
    };
    let status_reserve = if output.status.group_length(edge).is_some() {
        tray_gap() + status_overflow_width()
    } else {
        0
    };
    let frame_rate_shown = frame_rate_x >= left_limit + tray_reserve + status_reserve;
    let readings_left = if frame_rate_shown {
        frame_rate_x
    } else if output.recording && clock_x < left_limit {
        // A short bar can carry the dot even without a clock.
        edge.end(bar) - margin
    } else {
        clock_x
    };
    let status = status_area(output, readings_left, left_limit + tray_reserve);
    // No gap between status group and tray: both use the same icon pitch and padding to form one
    // continuous control strip.
    let tray_right = status.map_or(readings_left, |status| edge.start(status.rectangle()));
    // Built-in tray items stay fixed; app icons drop one by one on narrow bars instead of hiding
    // the whole tray.
    let room = (tray_right - left_limit).max(0) / tray_item_width();
    let affordable = usize::try_from(room).expect("a clamped item count fits usize");
    let built_in = built_in_tray_items().len();
    let items = (built_in + output.tray_inlays + output.tray_items).min(affordable.max(built_in));
    let tray_x = tray_right - tray_strip_width(items);
    // A tray item that cannot show what it opens is not offered at all. Any
    // output with room for that panel is far wider than the tray strip needs,
    // so the panel — not the bar's width — is what decides the tray.
    let tray_fits = tray_x >= left_limit && settings_fit(output);
    let recording = if output.recording {
        let end = if tray_fits { tray_x } else { tray_right };
        let length = recording_length(edge);
        let start = end - frame_rate_gap().max(0) - length;
        if start >= controls_end + margin {
            Some(edge.span(bar, start, length))
        } else if end - dot >= controls_end {
            Some(edge.span(bar, end - dot, dot))
        } else {
            None
        }
    } else {
        None
    };
    BarStatus {
        recording,
        frame_rate: frame_rate_shown.then(|| edge.span(bar, frame_rate_x, frame_rate_width)),
        tray: tray_fits.then(|| edge.span(bar, tray_x, tray_strip_width(items))),
        status,
        clock: (clock_x >= left_limit).then(|| edge.span(bar, clock_x, clock_width)),
    }
}

/// Item rect indexed from the clock end (0 = nearest clock); built-in items take low indices so app
/// icons come and go to their left without shifting them.
pub(super) fn tray_item_rect(edge: BarEdge, tray: Rect, index: usize) -> Rect {
    edge.span(
        tray,
        edge.end(tray) - tray_item_width() * i32::try_from(index + 1).expect("tray index fits i32"),
        tray_item_width(),
    )
}

pub(super) fn tray_inlay_rect(item: Rect) -> Rect {
    Rect {
        x: item.x + (item.width - TRAY_INLAY_SIZE) / 2,
        y: item.y + (item.height - TRAY_INLAY_SIZE) / 2,
        width: TRAY_INLAY_SIZE,
        height: TRAY_INLAY_SIZE,
    }
}

/// Tray boxes offered to apps, ordered from built-in items outward; empty if no bar has room.
/// Client-drawn inlay surfaces sit nearest built-in items, followed by shell-drawn published icons,
/// so neither shifts the other.
pub(super) fn tray_program_boxes(state: &DesktopState) -> Vec<Rect> {
    tray_strip_output(state)
        .map(|(_, output)| program_boxes_of(output))
        .unwrap_or_default()
}

/// The one display carrying the strip programs stand on, and where it is in
/// the desktop's list — which is what a menu opened from one of those icons
/// needs in order to stand on the same display.
pub(super) fn tray_strip_output(state: &DesktopState) -> Option<(usize, ShellOutput)> {
    shell_outputs(state)
        .into_iter()
        .enumerate()
        .find(|(_, output)| output.tray_inlays + output.tray_items > 0)
}

/// Per-output variant for the draw pass (which only sees one ShellOutput); replaces the farthest
/// box with the overflow button when published icons exceed capacity.
pub(super) fn program_boxes_of(output: ShellOutput) -> Vec<Rect> {
    let mut boxes = all_program_boxes_of(output);
    if tray_overflows(output, boxes.len()) {
        boxes.pop();
    }
    boxes
}

pub(super) fn tray_overflow_box_of(output: ShellOutput) -> Option<Rect> {
    let mut boxes = all_program_boxes_of(output);
    if tray_overflows(output, boxes.len()) {
        boxes.pop()
    } else {
        None
    }
}

fn all_program_boxes_of(output: ShellOutput) -> Vec<Rect> {
    bar_status(output)
        .tray
        .map(|tray| {
            (built_in_tray_items().len()..tray_item_count(output.edge, tray))
                .map(|index| tray_item_rect(output.edge, tray, index))
                .collect()
        })
        .unwrap_or_default()
}

/// Whether the published icons outnumber the boxes left after the surfaces
/// programs draw themselves. Those surfaces cannot be listed elsewhere, so
/// only published icons ever call for the overflow button.
fn tray_overflows(output: ShellOutput, boxes: usize) -> bool {
    boxes > 0 && output.tray_items > boxes.saturating_sub(output.tray_inlays)
}

pub(super) fn tray_inlay_slots(state: &DesktopState) -> Vec<Rect> {
    tray_program_boxes(state)
        .into_iter()
        .take(offered_tray_icons(state))
        .map(tray_inlay_rect)
        .collect()
}

/// The boxes the shell is drawing published tray icons in, paired with the
/// items they stand for. A bar with room for fewer boxes than there are items
/// shows the ones it has room for, oldest first.
#[cfg(test)]
pub(super) fn tray_item_boxes(state: &DesktopState) -> Vec<(Rect, PublishedIcon)> {
    tray_item_boxes_on(state)
        .into_iter()
        .map(|(_, rectangle, item)| (rectangle, item))
        .collect()
}

/// The same boxes, each with the display whose bar carries them: what a press
/// on one needs, because the menu it opens stands on that display.
pub(super) fn tray_item_boxes_on(state: &DesktopState) -> Vec<(usize, Rect, PublishedIcon)> {
    if tray_is_covered(state) {
        return Vec::new();
    }
    let Some((index, _)) = tray_strip_output(state) else {
        return Vec::new();
    };
    tray_program_boxes(state)
        .into_iter()
        .skip(offered_tray_icons(state))
        .zip(tray_items().iter().cloned())
        .map(|(rectangle, item)| (index, rectangle, item))
        .collect()
}

/// Assign tray slots to offered inlay surfaces via the broker, ignoring unknown roles.
/// Unplaced offers keep their object and surface hidden so they take a slot again when space frees.
pub(super) fn place_inlays(state: &mut DesktopState) {
    if state.inlays.is_empty() {
        return;
    }
    let mut slots = tray_inlay_slots(state).into_iter();
    let placements: Vec<_> = state
        .inlays
        .iter()
        .map(|inlay| {
            if inlay.role == TRAY_ICON_ROLE {
                slots.next()
            } else {
                None
            }
        })
        .collect();
    if state
        .inlays
        .iter()
        .zip(placements.iter())
        .any(|(inlay, placement)| inlay.placement != *placement)
    {
        for (inlay, placement) in state.inlays.iter_mut().zip(placements) {
            inlay.placement = placement;
        }
    }
}

pub(super) fn tray_item_at(state: &DesktopState) -> Option<(usize, usize, TrayItem)> {
    let items = built_in_tray_items();
    let (index, output) = bar_at_pointer(state)?;
    let tray = bar_status(output).tray?;
    items
        .iter()
        .copied()
        .enumerate()
        .find(|(item, _)| tray_item_rect(output.edge, tray, *item).contains(state.pointer))
        .map(|(item_index, item)| (index, item_index, item))
}
