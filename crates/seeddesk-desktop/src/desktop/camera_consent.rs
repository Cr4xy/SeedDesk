//! Shows the first pending consent question from camera_policy (camera, then DesktopToolRequest,
//! then OpenPathLinkQuestion) with uninterpreted names and passes presses plus exact view to
//! decide_camera_consent.
//! Guards against clickjacking via BAR_SETTLE inactivity, pre-enable press swallowing
//! (consent_press_swallowed), release-on-same-unchanged-question, Escape denial, whole-path fit for
//! OpenPathLinkQuestion, and held-Enter in Super+B ring.

use super::*;
use seeddesk_core::camera_portal::{
    CameraConsentChoice, CameraConsentPurpose, CameraConsentView, CameraPermission,
};
use seeddesk_core::desktop_protocol::{
    ConfinedApplication, DesktopTool, DesktopToolOwner, DesktopToolRequest, OpenPathLinkQuestion,
};
use seeddesk_core::protected_places::Standing;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum ConsentView {
    Camera(CameraConsentView),
    /// A tool question, and the startup entry it comes from when it is one.
    DesktopTool(DesktopToolRequest, Option<String>),
    /// A launch whose opened path leads through a link or touches SeedDesk's
    /// own places.
    OpenPathLink(OpenPathLinkQuestion),
    /// A confined program's chooser pick through links or into SeedDesk's own
    /// places, decided here by the desktop.
    ChooserLinks(ChooserLinksQuestion),
    /// A Flatpak resource-open request on one of SeedDesk's own places.
    OwnFilesOpen(OwnFilesOpenQuestion),
    /// A dragged file transfer touching SeedDesk's own places.
    OwnFilesTransfer(OwnFilesTransfer),
}

impl ConsentView {
    /// Which question this is, apart from its wording.
    fn identity(&self) -> (u64, u64) {
        match self {
            Self::Camera(view) => (0, view.request),
            Self::DesktopTool(request, _) => (1, request.id),
            Self::OpenPathLink(question) => (5, question.id),
            Self::ChooserLinks(question) => (6, question.id),
            Self::OwnFilesTransfer(transfer) => (7, transfer.request),
            Self::OwnFilesOpen(open) => (8, open.id),
        }
    }

    fn is_own_files(&self) -> bool {
        match self {
            Self::OpenPathLink(question) => question.own_files.is_some(),
            Self::ChooserLinks(question) => {
                question.links.iter().any(|row| row.own_files.is_some())
            }
            Self::OwnFilesOpen(_) | Self::OwnFilesTransfer(_) => true,
            Self::Camera(_) | Self::DesktopTool(..) => false,
        }
    }

    fn has_link(&self) -> bool {
        match self {
            Self::OpenPathLink(question) => question.link,
            Self::ChooserLinks(question) => question.links.iter().any(|row| row.link),
            Self::OwnFilesOpen(_)
            | Self::OwnFilesTransfer(_)
            | Self::Camera(_)
            | Self::DesktopTool(..) => false,
        }
    }

    fn choices(&self) -> Vec<CameraConsentChoice> {
        match self {
            Self::Camera(view) => view.choices.clone(),
            Self::DesktopTool(_, None) => {
                vec![CameraConsentChoice::Deny, CameraConsentChoice::AllowForRun]
            }
            Self::DesktopTool(_, Some(_)) => vec![
                CameraConsentChoice::AllowForRun,
                CameraConsentChoice::Deny,
                CameraConsentChoice::RememberAllow,
                CameraConsentChoice::RememberBlock,
            ],
            Self::OpenPathLink(question) => {
                if question.own_files.is_some() && !question.link {
                    vec![
                        CameraConsentChoice::Deny,
                        CameraConsentChoice::AllowForRun,
                        CameraConsentChoice::RememberAllow,
                    ]
                } else {
                    vec![CameraConsentChoice::Deny, CameraConsentChoice::AllowForRun]
                }
            }
            Self::ChooserLinks(question) => {
                let has_own = question.links.iter().any(|row| row.own_files.is_some());
                let has_link = question.links.iter().any(|row| row.link);
                if has_own && !has_link && question.own_files_more == 0 {
                    vec![
                        CameraConsentChoice::Deny,
                        CameraConsentChoice::AllowForRun,
                        CameraConsentChoice::RememberAllow,
                    ]
                } else {
                    vec![CameraConsentChoice::Deny, CameraConsentChoice::AllowForRun]
                }
            }
            Self::OwnFilesOpen(_) => vec![
                CameraConsentChoice::Deny,
                CameraConsentChoice::AllowForRun,
                CameraConsentChoice::RememberAllow,
            ],
            Self::OwnFilesTransfer(_) => {
                vec![CameraConsentChoice::Deny, CameraConsentChoice::AllowForRun]
            }
        }
    }
}

/// Every question waiting for the consent route, in the order it asks them:
/// camera questions, desktop tool questions, launch and chooser questions,
/// Flatpak opener questions, and dragged file transfers.
pub(super) fn consent_views(state: &DesktopState) -> Vec<ConsentView> {
    camera_consent_views(state)
        .into_iter()
        .map(ConsentView::Camera)
        .chain(
            state
                .desktop_tools
                .requests
                .iter()
                .filter(|request| remembered_startup_tool_answer(state, request).is_none())
                .map(|request| {
                    ConsentView::DesktopTool(
                        request.clone(),
                        startup_entry_id(state, &request.owner),
                    )
                }),
        )
        .chain(
            state
                .open_path_links
                .iter()
                .cloned()
                .map(ConsentView::OpenPathLink),
        )
        .chain(
            chooser_link_questions(state)
                .into_iter()
                .map(ConsentView::ChooserLinks),
        )
        .chain(
            resource_open::own_files_open_questions(state)
                .into_iter()
                .map(ConsentView::OwnFilesOpen),
        )
        .chain(
            generation_state(state)
                .own_files_transfers
                .iter()
                .cloned()
                .map(ConsentView::OwnFilesTransfer),
        )
        .collect()
}

/// Whether any question waits for the consent route. A startup entry's
/// question the person already answered is answered without being shown.
pub(crate) fn consent_question_pending(state: &DesktopState) -> bool {
    camera_consent_is_pending(state)
        || !state.open_path_links.is_empty()
        || !chooser_link_questions(state).is_empty()
        || !resource_open::own_files_open_questions(state).is_empty()
        || !generation_state(state).own_files_transfers.is_empty()
        || state
            .desktop_tools
            .requests
            .iter()
            .any(|request| remembered_startup_tool_answer(state, request).is_none())
}

fn decide_consent(
    state: &mut DesktopState,
    view: &ConsentView,
    choice: CameraConsentChoice,
) -> DesktopAction {
    match view {
        ConsentView::Camera(view) => decide_camera_consent(state, view, choice, true),
        ConsentView::DesktopTool(request, entry) => {
            let allow = camera_choice_grants(choice);
            if entry.is_some()
                && matches!(
                    choice,
                    CameraConsentChoice::RememberAllow | CameraConsentChoice::RememberBlock
                )
            {
                remember_startup_tool_answer(state, request, allow);
            }
            DesktopAction::AnswerDesktopTool {
                request: request.id,
                allow,
            }
        }
        ConsentView::OpenPathLink(question) => {
            let open = camera_choice_grants(choice);
            if choice == CameraConsentChoice::RememberAllow && !question.link {
                if let Some(own) = &question.own_files {
                    keep_own_files(
                        state,
                        ConfinedApplication::Sandboxed {
                            application_id: question.application_id.clone(),
                            sandbox_id: own.sandbox_id.clone(),
                        },
                        question.target.clone(),
                        own.write,
                    );
                }
            }
            DesktopAction::AnswerOpenPathLink {
                question: question.id,
                open,
            }
        }
        ConsentView::ChooserLinks(question) => decide_chooser_links(state, question.id, choice),
        ConsentView::OwnFilesOpen(question) => {
            resource_open::decide_own_files_open(state, question.id, choice)
        }
        ConsentView::OwnFilesTransfer(transfer) => {
            decide_own_files_transfer(state, transfer.request, camera_choice_grants(choice))
        }
    }
}

/// Names a tool requester by what SeedDesk started (desktop/startup entry, catalog title, or
/// unknown application), never by window title.
/// Program-controlled window title goes on its own line only to distinguish windows (e.g. two
/// terminals).
pub(super) fn desktop_tool_owner_name(state: &DesktopState, owner: &DesktopToolOwner) -> String {
    let generic = OUTSIDE_PROGRAM_LAUNCHES.contains(&owner.application_id.as_str());
    let recorded = (owner.launch_context != 0
        && (generic || owner.application_id == SEEDTERM_APPLICATION_ID))
        .then(|| {
            generation_state(state)
                .launches
                .entry_ids
                .get(&owner.launch_context)
                .cloned()
        })
        .flatten();
    let name = startup_entry_label(state, owner)
        .or_else(|| recorded.map(|entry| shortcut_application_label(&format!("desktop:{entry}"))))
        .unwrap_or_else(|| {
            if generic {
                ui_static("Unknown application").to_owned()
            } else {
                shortcut_application_label(&owner.application_id)
            }
        });
    seeddesk_ui::hidden_characters::on_one_line(&name).into_owned()
}

fn desktop_tool_window_title(state: &DesktopState, owner: &DesktopToolOwner) -> Option<String> {
    state
        .windows
        .iter()
        .rev()
        .find(|window| {
            window.application_instance == Some(owner.instance) && !window.title.is_empty()
        })
        .map(|window| window.title.clone())
}

/// Plain sentence describing what one place is with respect to SeedDesk.
fn own_files_standing_sentence(place: &str, standing: &Standing) -> String {
    let key = match standing {
        Standing::HoldsStore(_) => "{place} holds SeedDesk's own files.",
        Standing::Store(_) => "{place} is part of SeedDesk's own files.",
        Standing::Checkout | Standing::Free => "{place} is part of SeedDesk's own program.",
    };
    ui_format(key, &[("place", place)])
}

/// Plain sentence describing what access grants for the strongest standing on
/// the card.
fn own_files_access_sentence(app: &str, standing: &Standing, write: bool) -> String {
    if write {
        ui_static(
            "An app that can change these files can run programs as you, outside its sandbox.",
        )
        .to_owned()
    } else if matches!(standing, Standing::HoldsStore(_) | Standing::Store(_)) {
        ui_format(
            "{app} will be able to read everything in there, also SeedDesk's private files such as copies of your AI accounts' sign-ins.",
            &[("app", app)],
        )
    } else {
        ui_format(
            "{app} will be able to read everything in there.",
            &[("app", app)],
        )
    }
}

fn strongest_standing<'a>(standings: impl IntoIterator<Item = &'a Standing>) -> Standing {
    let mut strongest: Option<Standing> = None;
    for standing in standings {
        strongest = stronger_standing(strongest, standing);
    }
    strongest.unwrap_or(Standing::Checkout)
}

fn wrap_whole_rows(
    texts: Vec<(ShellFont, String, bool)>,
    width: i32,
) -> Option<Vec<(String, bool)>> {
    const ROWS: usize = 64;
    let mut shown = Vec::new();
    for (font, text, bright) in texts {
        if shell_text_rows(font, &text, width, ROWS)
            .iter()
            .any(|row| row.marked)
        {
            return None;
        }
        shown.extend(
            wrapped_text(font, &text, width, ROWS)
                .into_iter()
                .map(|row| (row, bright)),
        );
    }
    Some(shown)
}

/// Keeps the beginning and end of `text` with `…` between them when it is
/// longer than `max_chars` characters.
fn abbreviate_middle(text: &str, max_chars: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= max_chars {
        return text.to_owned();
    }
    if max_chars <= 1 {
        return "…".to_owned();
    }
    let budget = max_chars - 1;
    let head = budget / 2;
    let tail = budget - head;
    let mut out = String::with_capacity(text.len().min(max_chars.saturating_mul(4)));
    for &ch in &chars[..head] {
        out.push(ch);
    }
    out.push('…');
    for &ch in &chars[chars.len() - tail..] {
        out.push(ch);
    }
    out
}

/// Wraps one own-files standing sentence into at most `max_lines` lines,
/// showing the full path when it fits or its beginning and end with `…`
/// between them when it does not. Never refuses.
fn fit_standing_sentence(
    place: &[u8],
    standing: &Standing,
    width: i32,
    max_lines: usize,
) -> (Vec<String>, bool) {
    let max_lines = max_lines.max(1);
    let shown = OpenPathLinkQuestion::shown_path(place);
    let char_len = shown.chars().count();
    let max_probe_chars = max_lines.saturating_mul(240);
    if char_len <= max_probe_chars {
        let full = own_files_standing_sentence(&shown, standing);
        if !shell_text_rows(detail_font(), &full, width, max_lines)
            .iter()
            .any(|row| row.marked)
        {
            return (wrapped_text(detail_font(), &full, width, max_lines), false);
        }
    }
    let mut low = 1usize;
    let mut high = char_len.saturating_sub(1).min(max_probe_chars).max(1);
    let mut best: Option<Vec<String>> = None;
    while low <= high {
        let mid = low + (high - low) / 2;
        let shortened = abbreviate_middle(&shown, mid);
        let sentence = own_files_standing_sentence(&shortened, standing);
        if !shell_text_rows(detail_font(), &sentence, width, max_lines)
            .iter()
            .any(|row| row.marked)
        {
            best = Some(wrapped_text(detail_font(), &sentence, width, max_lines));
            low = mid + 1;
        } else if mid == 1 {
            break;
        } else {
            high = mid - 1;
        }
    }
    let lines = best.unwrap_or_else(|| {
        let sentence = own_files_standing_sentence(&abbreviate_middle(&shown, 8), standing);
        wrapped_text(detail_font(), &sentence, width, max_lines)
    });
    (lines, true)
}

fn own_files_more_lines(count: usize, width: i32) -> Vec<String> {
    let text = ui_count(
        "{count} more of SeedDesk's own files or folders",
        u64::try_from(count).unwrap_or(u64::MAX),
    );
    wrapped_text(detail_font(), &text, width, 4)
}

fn rows_pixel_height(rows: &[(String, bool)]) -> i32 {
    let detail_h = detail_font().line_height + 2;
    let body_h = body_font().line_height + 2;
    rows.iter()
        .map(|(_, bright)| if *bright { body_h } else { detail_h })
        .sum()
}

struct PureOwnFilesBody<'a> {
    app: &'a str,
    places: &'a [(&'a [u8], &'a Standing)],
    extra_more: usize,
    strongest: &'a Standing,
    write: bool,
    can_remember: bool,
    limit_hint: bool,
    width: i32,
    avail_height_full: i32,
    avail_height_short: i32,
}

/// Builds body rows for any card that asks solely about SeedDesk's own files
/// (no link row). Never refuses on item count or path length: when every place
/// fits whole, returns `(rows, false)` so **Always allow** remains available
/// where permitted; otherwise shows the first rows that fit (abbreviating an
/// overlong single path with `…`), a count line for any remaining places, and
/// the access sentence for the strongest standing across all places, returning
/// `(rows, true)` so **Always allow** is withheld.
fn build_pure_own_files_body(input: PureOwnFilesBody<'_>) -> (Vec<(String, bool)>, bool) {
    const MAX_FULL_SINGLE_PATH_LINES: usize = 8;
    let detail_h = detail_font().line_height + 2;
    let body_h = body_font().line_height + 2;
    let access_lines = wrapped_text(
        body_font(),
        &own_files_access_sentence(input.app, input.strongest, input.write),
        input.width,
        16,
    );
    let access_h = i32::try_from(access_lines.len()).unwrap_or(1) * body_h;

    if input.extra_more == 0 && !input.places.is_empty() {
        let mut full = Vec::new();
        let mut all_whole = true;
        for &(path, standing) in input.places {
            let (lines, abbreviated) =
                fit_standing_sentence(path, standing, input.width, MAX_FULL_SINGLE_PATH_LINES);
            if abbreviated {
                all_whole = false;
                break;
            }
            full.extend(lines.into_iter().map(|row| (row, false)));
        }
        if all_whole {
            full.extend(access_lines.iter().cloned().map(|row| (row, true)));
            if input.can_remember && input.limit_hint {
                let hint = ui_static(
                    "Settings already keeps 64 such answers. Forget one there to keep this one.",
                );
                let hint_rows = wrapped_text(detail_font(), hint, input.width, 8);
                full.extend(hint_rows.into_iter().map(|row| (row, false)));
            }
            if rows_pixel_height(&full) <= input.avail_height_full {
                return (full, false);
            }
        }
    }

    let places_budget = (input.avail_height_short - access_h).max(detail_h);
    let mut out = Vec::new();
    if input.places.len() == 1 && input.extra_more == 0 {
        let max_lines = usize::try_from((places_budget / detail_h).clamp(1, 4)).unwrap_or(1);
        let (first_lines, _) =
            fit_standing_sentence(input.places[0].0, input.places[0].1, input.width, max_lines);
        out.extend(first_lines.into_iter().map(|row| (row, false)));
        out.extend(access_lines.into_iter().map(|row| (row, true)));
        return (out, true);
    }

    let mut used_h = 0i32;
    let mut shown_count = 0usize;
    for (idx, &(path, standing)) in input.places.iter().enumerate() {
        let hidden_after = (input.places.len() - 1 - idx) + input.extra_more;
        let count_h = if hidden_after > 0 {
            i32::try_from(own_files_more_lines(hidden_after, input.width).len()).unwrap_or(1)
                * detail_h
        } else {
            0
        };
        let row_budget = places_budget - used_h - count_h;
        if idx == 0 {
            let max_lines = usize::try_from((row_budget / detail_h).clamp(1, 3)).unwrap_or(1);
            let (row_lines, _) = fit_standing_sentence(path, standing, input.width, max_lines);
            used_h += i32::try_from(row_lines.len()).unwrap_or(1) * detail_h;
            out.extend(row_lines.into_iter().map(|row| (row, false)));
            shown_count = 1;
        } else {
            if row_budget < detail_h {
                break;
            }
            let max_lines = usize::try_from((row_budget / detail_h).min(3)).unwrap_or(0);
            if max_lines == 0 {
                break;
            }
            let (row_lines, abbreviated) =
                fit_standing_sentence(path, standing, input.width, max_lines);
            let row_h = i32::try_from(row_lines.len()).unwrap_or(1) * detail_h;
            if !abbreviated && row_h <= row_budget {
                used_h += row_h;
                out.extend(row_lines.into_iter().map(|row| (row, false)));
                shown_count += 1;
            } else {
                break;
            }
        }
    }
    let hidden = (input.places.len().saturating_sub(shown_count)) + input.extra_more;
    if hidden > 0 {
        out.extend(
            own_files_more_lines(hidden, input.width)
                .into_iter()
                .map(|row| (row, false)),
        );
    }
    out.extend(access_lines.into_iter().map(|row| (row, true)));
    (out, true)
}

/// The question about a launch path: for pure own-files launches, never
/// refuses on path length (abbreviating if needed and withholding Always
/// allow); when a link is present, both link paths must show whole.
fn open_path_link_rows(
    state: &DesktopState,
    question: &OpenPathLinkQuestion,
    width: i32,
    avail_height_full: i32,
    avail_height_short: i32,
) -> Option<(Vec<(String, bool)>, bool)> {
    let app = shortcut_application_label(&question.application_id);
    if !question.link {
        let own = question.own_files.as_ref()?;
        let limit_hint = own_files_limit_reached(
            state,
            &ConfinedApplication::Sandboxed {
                application_id: question.application_id.clone(),
                sandbox_id: own.sandbox_id.clone(),
            },
            &[question.target.as_slice()],
        );
        let places = [(question.target.as_slice(), &own.standing)];
        return Some(build_pure_own_files_body(PureOwnFilesBody {
            app: &app,
            places: &places,
            extra_more: 0,
            strongest: &own.standing,
            write: own.write,
            can_remember: true,
            limit_hint,
            width,
            avail_height_full,
            avail_height_short,
        }));
    }
    const NAMED_BYTES: usize = 3000;
    let file = OpenPathLinkQuestion::shown_path(&question.requested);
    let target = OpenPathLinkQuestion::shown_path(&question.target);
    if file.len() + target.len() + app.len() > NAMED_BYTES {
        return None;
    }
    let mut texts = vec![(
        detail_font(),
        ui_format(
            "{file} is a link to {target}.",
            &[("file", file.as_str()), ("target", target.as_str())],
        ),
        false,
    )];
    if let Some(own) = &question.own_files {
        texts.push((
            detail_font(),
            own_files_standing_sentence(&target, &own.standing),
            false,
        ));
        texts.push((
            body_font(),
            own_files_access_sentence(&app, &own.standing, own.write),
            true,
        ));
        return wrap_whole_rows(texts, width).map(|rows| (rows, false));
    }
    texts.push((
        body_font(),
        ui_format(
            "Open {target} with {app}?",
            &[("target", target.as_str()), ("app", app.as_str())],
        ),
        true,
    ));
    wrap_whole_rows(texts, width).map(|rows| (rows, false))
}

/// The card about a chooser pick through links or into SeedDesk's own places.
/// Pure own-files picks never refuse on count or length; link rows keep the
/// whole-path rule, and mixed picks show all link rows whole while summarizing
/// overflowed own-files rows.
fn chooser_link_rows(
    state: &DesktopState,
    question: &ChooserLinksQuestion,
    width: i32,
    avail_height_full: i32,
    avail_height_short: i32,
) -> Option<(Vec<(String, bool)>, bool)> {
    let has_own = question.links.iter().any(|row| row.own_files.is_some());
    let has_link = question.links.iter().any(|row| row.link);
    if has_own && !has_link {
        let places: Vec<(&[u8], &Standing)> = question
            .links
            .iter()
            .filter_map(|row| Some((row.target.as_slice(), row.own_files.as_ref()?)))
            .collect();
        let strongest = strongest_standing(
            question
                .links
                .iter()
                .filter_map(|row| row.own_files.as_ref())
                .chain(question.own_files_strongest.as_ref()),
        );
        let limit_hint = question.own_files_more == 0
            && question.app.as_ref().is_some_and(|app| {
                let targets: Vec<&[u8]> = places.iter().map(|(path, _)| *path).collect();
                own_files_limit_reached(state, app, &targets)
            });
        return Some(build_pure_own_files_body(PureOwnFilesBody {
            app: &question.program,
            places: &places,
            extra_more: question.own_files_more,
            strongest: &strongest,
            write: question.write,
            can_remember: true,
            limit_hint,
            width,
            avail_height_full,
            avail_height_short,
        }));
    }
    const NAMED_BYTES: usize = 6000;
    if !has_own {
        let mut texts = Vec::new();
        let mut named = 0;
        for row in &question.links {
            let file = OpenPathLinkQuestion::shown_path(&row.chosen);
            let target = OpenPathLinkQuestion::shown_path(&row.target);
            named += file.len() + target.len();
            texts.push((
                detail_font(),
                ui_format(
                    "{file} is a link to {target}.",
                    &[("file", file.as_str()), ("target", target.as_str())],
                ),
                false,
            ));
        }
        if named + question.program.len() > NAMED_BYTES {
            return None;
        }
        texts.push((
            body_font(),
            ui_format(
                "{app} gets access to where these links lead.",
                &[("app", question.program.as_str())],
            ),
            true,
        ));
        return wrap_whole_rows(texts, width).map(|rows| (rows, false));
    }

    // Mixed pick: every link row must show whole; pure own-files rows show
    // what fits and summarize any remainder with the strongest standing.
    let mut link_texts = Vec::new();
    let mut link_named = question.program.len();
    let mut pure_own: Vec<(&[u8], &Standing)> = Vec::new();
    for row in &question.links {
        if row.link {
            let file = OpenPathLinkQuestion::shown_path(&row.chosen);
            let target = OpenPathLinkQuestion::shown_path(&row.target);
            link_named += file.len() + target.len();
            link_texts.push((
                detail_font(),
                ui_format(
                    "{file} is a link to {target}.",
                    &[("file", file.as_str()), ("target", target.as_str())],
                ),
                false,
            ));
            if let Some(standing) = &row.own_files {
                link_texts.push((
                    detail_font(),
                    own_files_standing_sentence(&target, standing),
                    false,
                ));
            }
        } else if let Some(standing) = &row.own_files {
            pure_own.push((row.target.as_slice(), standing));
        }
    }
    if link_named > NAMED_BYTES {
        return None;
    }
    let mut out = wrap_whole_rows(link_texts, width)?;
    let strongest = strongest_standing(
        question
            .links
            .iter()
            .filter_map(|row| row.own_files.as_ref())
            .chain(question.own_files_strongest.as_ref()),
    );
    let access_lines = wrapped_text(
        body_font(),
        &own_files_access_sentence(&question.program, &strongest, question.write),
        width,
        16,
    );
    let detail_h = detail_font().line_height + 2;
    let body_h = body_font().line_height + 2;
    let access_h = i32::try_from(access_lines.len()).unwrap_or(1) * body_h;
    let mut used_h = rows_pixel_height(&out);
    let rem_budget = avail_height_short - access_h;
    if used_h > rem_budget {
        return None;
    }
    let mut shown_own = 0usize;
    for (idx, &(path, standing)) in pure_own.iter().enumerate() {
        let hidden_after = (pure_own.len() - 1 - idx) + question.own_files_more;
        let count_h = if hidden_after > 0 {
            i32::try_from(own_files_more_lines(hidden_after, width).len()).unwrap_or(1) * detail_h
        } else {
            0
        };
        let row_budget = rem_budget - used_h - count_h;
        if row_budget < detail_h {
            break;
        }
        let max_lines = usize::try_from((row_budget / detail_h).min(3)).unwrap_or(0);
        if max_lines == 0 {
            break;
        }
        let (row_lines, abbreviated) = fit_standing_sentence(path, standing, width, max_lines);
        let row_h = i32::try_from(row_lines.len()).unwrap_or(1) * detail_h;
        if !abbreviated && row_h <= row_budget {
            used_h += row_h;
            out.extend(row_lines.into_iter().map(|row| (row, false)));
            shown_own += 1;
        } else {
            break;
        }
    }
    let hidden = (pure_own.len() - shown_own) + question.own_files_more;
    if hidden > 0 {
        let count_rows = own_files_more_lines(hidden, width);
        let count_h = i32::try_from(count_rows.len()).unwrap_or(1) * detail_h;
        if used_h + count_h > rem_budget {
            return None;
        }
        out.extend(count_rows.into_iter().map(|row| (row, false)));
    }
    out.extend(access_lines.into_iter().map(|row| (row, true)));
    Some((out, true))
}

/// The card about dragged files touching SeedDesk's own places (read-only).
/// Never refuses on count or path length.
fn own_files_transfer_rows(
    transfer: &OwnFilesTransfer,
    width: i32,
    avail_height_short: i32,
) -> (Vec<(String, bool)>, bool) {
    let places: Vec<(&[u8], &Standing)> = transfer
        .places
        .iter()
        .map(|place| (place.path.as_slice(), &place.standing))
        .collect();
    let strongest = strongest_standing(
        transfer
            .places
            .iter()
            .map(|place| &place.standing)
            .chain(transfer.strongest.as_ref()),
    );
    build_pure_own_files_body(PureOwnFilesBody {
        app: &transfer.recipient,
        places: &places,
        extra_more: transfer.more,
        strongest: &strongest,
        write: false,
        can_remember: false,
        limit_hint: false,
        width,
        avail_height_full: avail_height_short,
        avail_height_short,
    })
}

pub(super) const CAMERA_CONSENT_DRAW: WidgetSite = widget_site!(Draw);

const CAMERA_PANEL_MAX_WIDTH: i32 = 480;
const CAMERA_NAME_LINES: usize = 2;

#[derive(Clone, Debug, PartialEq)]
pub(super) struct CameraConsentButton {
    pub(super) rectangle: Rect,
    pub(super) choice: CameraConsentChoice,
}

pub(super) type CameraConsentLine = ConsentLine;

/// Everything drawing, pressing and inspection read, from one place.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct CameraConsentLayout {
    pub(super) output: usize,
    pub(super) panel: Rect,
    pub(super) title: String,
    pub(super) explanation: Rect,
    pub(super) lines: Vec<CameraConsentLine>,
    pub(super) buttons: Vec<CameraConsentButton>,
    pub(super) view: ConsentView,
}

#[derive(Clone, Debug)]
struct HeldAnswer {
    button: u32,
    choice: CameraConsentChoice,
    rectangle: Rect,
    view: ConsentView,
}

thread_local! {
    /// The answer the primary button went down on. Process-local, like every
    /// other unfinished pointer gesture: a replaced generation forgets it,
    /// and the person presses again.
    static HELD: RefCell<Option<HeldAnswer>> = const { RefCell::new(None) };
    /// The output a question stands on, chosen once per request so the panel
    /// does not follow the pointer to another screen.
    static PLACED: RefCell<Option<((u64, u64), Rect)>> = const { RefCell::new(None) };
}

pub(super) fn reset_camera_consent_press() {
    HELD.with(|held| *held.borrow_mut() = None);
}

/// Which question the protected consent route shows, by identity alone, so
/// its wording can change without the question counting as a new one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ShownConsent {
    Camera(u64),
    DesktopTool(u64),
    BackgroundRequest(u64),
    BackgroundSettings(u64),
    Launcher(u64),
    OpenPathLink(u64),
    ChooserLinks(u64),
    OwnFilesTransfer(u64),
    OwnFilesOpen(u64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ConsentPanel {
    Camera,
    Background,
    Launcher,
}

impl ShownConsent {
    fn settling(self) -> SettlingQuestion {
        match self {
            Self::Camera(id) => (0, id),
            Self::DesktopTool(id) => (1, id),
            Self::BackgroundRequest(id) => (2, id),
            Self::BackgroundSettings(id) => (3, id),
            Self::Launcher(id) => (4, id),
            Self::OpenPathLink(id) => (5, id),
            Self::ChooserLinks(id) => (6, id),
            Self::OwnFilesTransfer(id) => (7, id),
            Self::OwnFilesOpen(id) => (8, id),
        }
    }
}

/// A panel found not shown forgets when its question arrived, so the
/// question settles again when it comes back from behind whatever covered
/// it.
pub(super) fn forget_consent_arrival(panel: ConsentPanel) {
    forget_question(SettlingPanel::ConsentRoute, |question| {
        settling_panel(question) == Some(panel)
    });
}

fn settling_panel(question: SettlingQuestion) -> Option<ConsentPanel> {
    Some(match question.0 {
        0 | 1 | 5 | 6 | 7 | 8 => ConsentPanel::Camera,
        2 | 3 => ConsentPanel::Background,
        4 => ConsentPanel::Launcher,
        _ => return None,
    })
}

fn shown_consent(state: &DesktopState) -> Option<ShownConsent> {
    let g = generation_state(state);
    match ModalLayer::active_protected(state, &g) {
        Some(ModalLayer::CameraConsent) => consent_views(state).first().map(|view| match view {
            ConsentView::Camera(view) => ShownConsent::Camera(view.request),
            ConsentView::DesktopTool(request, _) => ShownConsent::DesktopTool(request.id),
            ConsentView::OpenPathLink(question) => ShownConsent::OpenPathLink(question.id),
            ConsentView::ChooserLinks(question) => ShownConsent::ChooserLinks(question.id),
            ConsentView::OwnFilesTransfer(transfer) => {
                ShownConsent::OwnFilesTransfer(transfer.request)
            }
            ConsentView::OwnFilesOpen(open) => ShownConsent::OwnFilesOpen(open.id),
        }),
        Some(ModalLayer::BackgroundConsent) => {
            background_consent_views(state)
                .first()
                .map(|view| match &view.purpose {
                    BackgroundConsentPurpose::Application(prompt) => {
                        ShownConsent::BackgroundRequest(prompt.scope.serial)
                    }
                    BackgroundConsentPurpose::Settings { call, .. } => {
                        ShownConsent::BackgroundSettings(call.request)
                    }
                })
        }
        Some(ModalLayer::LauncherConsent) => {
            launcher_consent_identity(state).map(ShownConsent::Launcher)
        }
        _ => None,
    }
}

/// Returns remaining BAR_SETTLE inactive duration for the shown question whenever it first appears,
/// advances after another, or returns from behind a card, preventing programs from racing a pointer
/// click.
pub(super) fn consent_settle_wait(state: &DesktopState) -> Option<Duration> {
    settle_wait(
        SettlingPanel::ConsentRoute,
        shown_consent(state).map(ShownConsent::settling),
    )
}

pub(super) fn consent_settling(state: &DesktopState) -> bool {
    consent_settle_wait(state).is_some()
}

/// Returns whether incoming presses are swallowed: true for presses begun during BAR_SETTLE or
/// received by the broker before enabled answers were shown, staying swallowed through release.
pub(super) fn consent_press_swallowed(state: &DesktopState) -> bool {
    press_swallowed(
        SettlingPanel::ConsentRoute,
        shown_consent(state).map(ShownConsent::settling),
    )
}

/// Lets the consent question on screen settle, as half a second of the
/// keyboard's clock would. A test under the harness clock advances that
/// clock instead, which the keyboard follows.
#[cfg(test)]
pub(super) fn settle_consent_for_test(state: &DesktopState) {
    assert!(
        seeddesk_core::clock::behaviour_is_real(),
        "under the harness clock, advance it by BAR_SETTLE instead"
    );
    if consent_settle_wait(state).is_some() {
        fix_keyboard_clock(fixed_keyboard_clock() + BAR_SETTLE);
    }
    assert!(!consent_settling(state), "the consent question has settled");
}

/// Advances 0.5s on the keyboard clock to settle the active portal question (direct
/// share/remote/print/wallpaper, file dialog, or uncovered question) when not using the harness
/// clock.
#[cfg(test)]
pub(super) fn settle_portal_question_for_test(state: &DesktopState) {
    assert!(
        seeddesk_core::clock::behaviour_is_real(),
        "under the harness clock, advance it by BAR_SETTLE instead"
    );
    if portal_question_settle_wait(state).is_some() {
        fix_keyboard_clock(fixed_keyboard_clock() + BAR_SETTLE);
    }
    assert!(
        portal_question_settle_wait(state).is_none(),
        "the portal question has settled"
    );
}

/// Whether the camera question is what the consent route shows now: the
/// screen-sharing picker, when both wait, is answered first.
pub(super) fn camera_consent_shown(state: &DesktopState) -> bool {
    ModalLayer::CameraConsent.is_shown(state)
}

pub(super) fn camera_choice_label(choice: CameraConsentChoice) -> &'static str {
    match choice {
        CameraConsentChoice::AllowForRun => ui_static("Allow while it runs"),
        CameraConsentChoice::RememberAllow => ui_static("Always allow"),
        CameraConsentChoice::Deny => ui_static("Don't allow"),
        CameraConsentChoice::RememberBlock => ui_static("Always block"),
        CameraConsentChoice::ConfirmChange => ui_static("Change"),
        CameraConsentChoice::CancelChange => ui_static("Keep as it is"),
    }
}

/// What an answer says on the question it belongs to.
pub(super) fn consent_choice_label(
    view: &ConsentView,
    choice: CameraConsentChoice,
) -> &'static str {
    if view.is_own_files() {
        return match choice {
            CameraConsentChoice::AllowForRun => ui_static("Allow"),
            CameraConsentChoice::RememberAllow => ui_static("Always allow"),
            CameraConsentChoice::Deny => ui_static("Don't allow"),
            _ => camera_choice_label(choice),
        };
    }
    match (view, choice) {
        (ConsentView::OpenPathLink(_), CameraConsentChoice::AllowForRun) => ui_static("Open"),
        (ConsentView::OpenPathLink(_), CameraConsentChoice::Deny) => ui_static("Don't open"),
        (ConsentView::ChooserLinks(_), CameraConsentChoice::AllowForRun) => {
            ui_static("Give access")
        }
        (ConsentView::ChooserLinks(_), CameraConsentChoice::Deny) => ui_static("Cancel"),
        _ => camera_choice_label(choice),
    }
}

/// Whether pressing this answer lets a program use the camera, so the ring
/// asks for Enter held rather than a tap. A Settings change may be to Allow.
pub(super) fn camera_choice_grants(choice: CameraConsentChoice) -> bool {
    matches!(
        choice,
        CameraConsentChoice::AllowForRun
            | CameraConsentChoice::RememberAllow
            | CameraConsentChoice::ConfirmChange
    )
}

/// Fail closed: unknown button IDs are treated as granting so they require a hold.
pub(super) fn camera_consent_node_grants(node: &WidgetInventoryNode) -> bool {
    node.role == "button"
        && !node.control_id.as_deref().is_some_and(|id| {
            [
                CameraConsentChoice::Deny,
                CameraConsentChoice::RememberBlock,
                CameraConsentChoice::CancelChange,
            ]
            .into_iter()
            .any(|choice| !camera_choice_grants(choice) && choice.action_id() == id)
        })
}

fn permission_label(permission: CameraPermission) -> &'static str {
    match permission {
        CameraPermission::Ask => ui_static("Ask every time"),
        CameraPermission::Allow => ui_static("Always allow"),
        CameraPermission::Block => ui_static("Always block"),
    }
}

/// Row and column of an answer: what refuses on the left, what allows on
/// the right, this time above remembered. Only answers the view lists are
/// ever placed.
fn slot(choice: CameraConsentChoice) -> (usize, usize) {
    match choice {
        CameraConsentChoice::Deny | CameraConsentChoice::CancelChange => (0, 0),
        CameraConsentChoice::AllowForRun | CameraConsentChoice::ConfirmChange => (0, 1),
        CameraConsentChoice::RememberBlock => (1, 0),
        CameraConsentChoice::RememberAllow => (1, 1),
    }
}

pub(super) fn camera_consent_layout(state: &DesktopState) -> Option<CameraConsentLayout> {
    let _trusted = seeddesk_ui::appearance::TrustedSurface::enter();
    if !camera_consent_shown(state) {
        reset_camera_consent_press();
        forget_consent_arrival(ConsentPanel::Camera);
        return None;
    }
    let views = consent_views(state);
    let view = views.first()?.clone();
    let output = sticky_consent_output(
        state,
        PLACED.with(|placed| {
            (*placed.borrow())
                .filter(|(question, _)| *question == view.identity())
                .map(|(_, bounds)| bounds)
        }),
    );
    let bounds = *state.outputs.get(output)?;
    PLACED.with(|placed| *placed.borrow_mut() = Some((view.identity(), bounds)));

    let (inset, width, padding, text_width) = consent_panel_frame(
        bounds,
        CAMERA_PANEL_MAX_WIDTH,
        PORTAL_PANEL_INSET,
        PORTAL_PANEL_PADDING,
        2,
    );

    let title = match &view {
        ConsentView::Camera(camera) => match camera.purpose {
            CameraConsentPurpose::Access => ui_static("Allow camera access?"),
            CameraConsentPurpose::SettingsChange { .. } => ui_static("Change camera access?"),
        }
        .to_owned(),
        ConsentView::DesktopTool(request, _) => match request.tool {
            DesktopTool::ScreenCopy => ui_static("Allow copying the screen?"),
            DesktopTool::WindowList => ui_static("Allow seeing your windows?"),
            DesktopTool::Overlay => ui_static("Allow drawing over your windows?"),
        }
        .to_owned(),
        ConsentView::OpenPathLink(question) if question.own_files.is_some() => {
            let app = shortcut_application_label(&question.application_id);
            ui_format(
                "Give {app} access to SeedDesk's own files?",
                &[("app", app.as_str())],
            )
        }
        ConsentView::OpenPathLink(_) => ui_static("Open where this link leads?").to_owned(),
        ConsentView::ChooserLinks(question)
            if question.links.iter().any(|row| row.own_files.is_some()) =>
        {
            ui_format(
                "Give {app} access to SeedDesk's own files?",
                &[("app", question.program.as_str())],
            )
        }
        ConsentView::ChooserLinks(question) => ui_format(
            "Give {app} where these links lead?",
            &[("app", question.program.as_str())],
        ),
        ConsentView::OwnFilesOpen(question) => ui_format(
            "Give {app} access to SeedDesk's own files?",
            &[("app", question.program.as_str())],
        ),
        ConsentView::OwnFilesTransfer(transfer) => ui_format(
            "Give {app} access to SeedDesk's own files?",
            &[("app", transfer.recipient.as_str())],
        ),
    };
    let mut lines = Vec::new();
    let mut y = padding + heading_font().line_height + 8;
    let explanation_top = y;
    let mut line = |font: ShellFont, text: String, bright: bool, y: &mut i32| {
        lines.push(CameraConsentLine {
            font,
            text,
            y: *y,
            bright,
        });
        *y += font.line_height + 2;
    };
    let waiting = views.len() - 1;
    let waiting_h = if waiting > 0 {
        detail_font().line_height + 2
    } else {
        0
    };
    let max_panel_h = (bounds.height - 2 * inset).max(1);
    let full_button_rows = {
        let mut r: Vec<usize> = view.choices().iter().map(|c| slot(*c).0).collect();
        r.sort_unstable();
        r.dedup();
        i32::try_from(r.len()).unwrap_or(1)
    };
    let full_buttons_h = (full_button_rows * (PORTAL_PICKER_BUTTON_HEIGHT + PORTAL_PICKER_GAP)
        - PORTAL_PICKER_GAP)
        .max(0);
    let short_buttons_h = PORTAL_PICKER_BUTTON_HEIGHT;
    let avail_height_full = (max_panel_h
        - explanation_top
        - waiting_h
        - PORTAL_PICKER_GAP * 2
        - full_buttons_h
        - padding)
        .max(1);
    let avail_height_short = (max_panel_h
        - explanation_top
        - waiting_h
        - PORTAL_PICKER_GAP * 2
        - short_buttons_h
        - padding)
        .max(1);

    // Whether everything the person is to judge by fits on the panel (link
    // views require whole paths; pure own-files views never refuse and instead
    // shorten, withholding Always allow).
    let mut whole = true;
    let mut shortened = false;
    match &view {
        ConsentView::Camera(camera) => match &camera.purpose {
            CameraConsentPurpose::Access => {
                line(
                    detail_font(),
                    fitted_text(
                        detail_font(),
                        ui_static("This app wants to use your camera:"),
                        text_width,
                    ),
                    false,
                    &mut y,
                );
                for name in wrapped_text(
                    body_font(),
                    &camera.caller_display,
                    text_width,
                    CAMERA_NAME_LINES,
                ) {
                    line(body_font(), name, true, &mut y);
                }
            }
            CameraConsentPurpose::SettingsChange {
                label, permission, ..
            } => {
                line(
                    detail_font(),
                    fitted_text(
                        detail_font(),
                        ui_static("Settings wants to change camera access for this app:"),
                        text_width,
                    ),
                    false,
                    &mut y,
                );
                for name in wrapped_text(body_font(), label, text_width, CAMERA_NAME_LINES) {
                    line(body_font(), name, true, &mut y);
                }
                line(
                    detail_font(),
                    fitted_text(
                        detail_font(),
                        &ui_format(
                            "New choice: {choice}",
                            &[("choice", permission_label(*permission))],
                        ),
                        text_width,
                    ),
                    false,
                    &mut y,
                );
            }
        },
        ConsentView::DesktopTool(request, _) => {
            let asks = match request.tool {
                DesktopTool::ScreenCopy => {
                    ui_static("This program wants to copy what is on your screen:")
                }
                DesktopTool::WindowList => ui_static(
                    "This program wants to see the names of your open windows and switch or close them:",
                ),
                DesktopTool::Overlay => {
                    ui_static("This program wants to show a panel or overlay over your windows:")
                }
            };
            for words in wrapped_text(detail_font(), asks, text_width, CAMERA_NAME_LINES) {
                line(detail_font(), words, false, &mut y);
            }
            for name in wrapped_text(
                body_font(),
                &desktop_tool_owner_name(state, &request.owner),
                text_width,
                CAMERA_NAME_LINES,
            ) {
                line(body_font(), name, true, &mut y);
            }
            if let Some(title) = desktop_tool_window_title(state, &request.owner) {
                line(
                    detail_font(),
                    fitted_text(
                        detail_font(),
                        &ui_format(
                            "Window title: {title}",
                            &[(
                                "title",
                                &seeddesk_ui::hidden_characters::on_one_line(&title),
                            )],
                        ),
                        text_width,
                    ),
                    false,
                    &mut y,
                );
            }
            line(
                detail_font(),
                fitted_text(
                    detail_font(),
                    ui_static("Allowing lasts until the program closes."),
                    text_width,
                ),
                false,
                &mut y,
            );
        }
        ConsentView::OpenPathLink(question) => {
            match open_path_link_rows(
                state,
                question,
                text_width,
                avail_height_full,
                avail_height_short,
            ) {
                Some((rows, was_shortened)) => {
                    shortened = was_shortened;
                    for (row, bright) in rows {
                        line(
                            if bright { body_font() } else { detail_font() },
                            row,
                            bright,
                            &mut y,
                        );
                    }
                }
                None => whole = false,
            }
        }
        ConsentView::ChooserLinks(question) => {
            match chooser_link_rows(
                state,
                question,
                text_width,
                avail_height_full,
                avail_height_short,
            ) {
                Some((rows, was_shortened)) => {
                    shortened = was_shortened;
                    for (row, bright) in rows {
                        line(
                            if bright { body_font() } else { detail_font() },
                            row,
                            bright,
                            &mut y,
                        );
                    }
                }
                None => whole = false,
            }
        }
        ConsentView::OwnFilesOpen(question) => {
            let limit_hint = own_files_limit_reached(
                state,
                &ConfinedApplication::Flatpak {
                    application_id: question.sandbox_id.clone(),
                },
                &[question.target.as_slice()],
            );
            let places = [(question.target.as_slice(), &question.standing)];
            let (rows, was_shortened) = build_pure_own_files_body(PureOwnFilesBody {
                app: &question.program,
                places: &places,
                extra_more: 0,
                strongest: &question.standing,
                write: question.write,
                can_remember: true,
                limit_hint,
                width: text_width,
                avail_height_full,
                avail_height_short,
            });
            shortened = was_shortened;
            for (row, bright) in rows {
                line(
                    if bright { body_font() } else { detail_font() },
                    row,
                    bright,
                    &mut y,
                );
            }
        }
        ConsentView::OwnFilesTransfer(transfer) => {
            let (rows, was_shortened) =
                own_files_transfer_rows(transfer, text_width, avail_height_short);
            shortened = was_shortened;
            for (row, bright) in rows {
                line(
                    if bright { body_font() } else { detail_font() },
                    row,
                    bright,
                    &mut y,
                );
            }
        }
    }
    if waiting > 0 {
        line(
            detail_font(),
            fitted_text(
                detail_font(),
                &ui_count(
                    "{count} more requests waiting",
                    u64::try_from(waiting).unwrap_or(u64::MAX),
                ),
                text_width,
            ),
            false,
            &mut y,
        );
    }
    if view.has_link() {
        // Every link path must show whole before access can be given.
        let mut button_rows: Vec<usize> = view
            .choices()
            .into_iter()
            .filter(|choice| !shortened || *choice != CameraConsentChoice::RememberAllow)
            .map(|c| slot(c).0)
            .collect();
        button_rows.sort_unstable();
        button_rows.dedup();
        let buttons_height = i32::try_from(button_rows.len()).unwrap_or(1)
            * (PORTAL_PICKER_BUTTON_HEIGHT + PORTAL_PICKER_GAP)
            - PORTAL_PICKER_GAP;
        let needed = y + PORTAL_PICKER_GAP * 2 + buttons_height.max(0) + padding;
        if !whole || needed > bounds.height - 2 * inset {
            whole = false;
            lines.clear();
            y = explanation_top;
            let words = match &view {
                ConsentView::ChooserLinks(_) => ui_static("These choices are reached through links, and where they lead is too long to show here. Cancel, then choose the files where they really are."),
                _ => ui_static("This file is reached through a link, and where it leads is too long to show here. Open the file at its real place instead."),
            };
            for text in wrapped_words(detail_font(), words, text_width, 6) {
                lines.push(CameraConsentLine {
                    font: detail_font(),
                    text,
                    y,
                    bright: false,
                });
                y += detail_font().line_height + 2;
            }
        }
    }
    let explanation_bottom = y;
    y += PORTAL_PICKER_GAP * 2;

    let choices: Vec<_> = view
        .choices()
        .into_iter()
        .filter(|choice| whole || !camera_choice_grants(*choice))
        .filter(|choice| !shortened || *choice != CameraConsentChoice::RememberAllow)
        .collect();
    let mut rows: Vec<usize> = choices.iter().map(|c| slot(*c).0).collect();
    rows.sort_unstable();
    rows.dedup();
    let button_width = ((text_width - PORTAL_PICKER_GAP) / 2).max(1);
    let mut buttons = Vec::new();
    for (index, row) in rows.iter().enumerate() {
        let row_y = y + i32::try_from(index).expect("two rows fit i32")
            * (PORTAL_PICKER_BUTTON_HEIGHT + PORTAL_PICKER_GAP);
        for choice in choices.iter().filter(|c| slot(**c).0 == *row) {
            let column = i32::try_from(slot(*choice).1).expect("two columns fit i32");
            buttons.push(CameraConsentButton {
                rectangle: Rect {
                    x: padding + column * (button_width + PORTAL_PICKER_GAP),
                    y: row_y,
                    width: button_width,
                    height: PORTAL_PICKER_BUTTON_HEIGHT,
                },
                choice: *choice,
            });
        }
    }
    let rows_height = i32::try_from(rows.len()).expect("two rows fit i32")
        * (PORTAL_PICKER_BUTTON_HEIGHT + PORTAL_PICKER_GAP)
        - PORTAL_PICKER_GAP;
    let height = (y + rows_height.max(0) + padding).clamp(1, (bounds.height - 2 * inset).max(1));
    let panel = centered_panel_rect(bounds, width, height);
    for line in &mut lines {
        line.y += panel.y;
    }
    for button in &mut buttons {
        button.rectangle.x += panel.x;
        button.rectangle.y += panel.y;
    }
    Some(CameraConsentLayout {
        output,
        panel,
        title,
        explanation: Rect {
            x: panel.x + padding,
            y: panel.y + explanation_top,
            width: text_width,
            height: (explanation_bottom - explanation_top).max(1),
        },
        lines,
        buttons,
        view,
    })
}

pub(super) fn push_camera_consent(elements: &mut Vec<SolidSceneElement>, state: &DesktopState) {
    let Some(layout) = camera_consent_layout(state) else {
        return;
    };
    let mut painter = ConsentPainter::begin(elements, state, layout.output, layout.panel);
    painter.title(layout.explanation, &layout.title, false);
    painter.lines(layout.explanation.x, &layout.lines, None, false);
    let held = HELD.with(|held| held.borrow().as_ref().map(|held| held.rectangle));
    let settling = consent_settling(state);
    for button in &layout.buttons {
        painter.fitted_button(
            button.rectangle,
            consent_choice_label(&layout.view, button.choice),
            settling,
            button.rectangle.contains(state.pointer),
            held == Some(button.rectangle),
        );
    }
}

/// The primary button on the question. Every other button and every press
/// outside the answers does nothing, and nothing reaches what is beneath.
pub(super) fn camera_consent_pointer_button(
    state: &mut DesktopState,
    button: u32,
    button_state: DesktopPointerButtonState,
) -> DesktopAction {
    let Some((held, _)) = consent_pointer_release(
        state,
        button,
        button_state,
        &HELD,
        camera_consent_layout,
        reset_camera_consent_press,
        |layout, pointer| {
            let target = layout
                .buttons
                .iter()
                .find(|b| b.rectangle.contains(pointer))?;
            Some(HeldAnswer {
                button,
                choice: target.choice,
                rectangle: target.rectangle,
                view: layout.view.clone(),
            })
        },
        |held, layout, pointer| {
            held.button == button
                && layout.view == held.view
                && layout.buttons.iter().any(|b| {
                    b.choice == held.choice
                        && b.rectangle == held.rectangle
                        && b.rectangle.contains(pointer)
                })
        },
    ) else {
        return DesktopAction::None;
    };
    decide_consent(state, &held.view, held.choice)
}

/// A key while the question has the keyboard: Escape refuses this time, or
/// keeps a remembered choice as it is. Nothing else answers.
pub(super) fn camera_consent_key(state: &mut DesktopState, key: &KeyPress) -> DesktopAction {
    if key.state != ShortcutKeyState::Pressed || key.evdev_code != ESCAPE_EVDEV_CODE {
        return DesktopAction::None;
    }
    let Some(layout) = camera_consent_layout(state) else {
        return DesktopAction::None;
    };
    let refusal = [CameraConsentChoice::Deny, CameraConsentChoice::CancelChange]
        .into_iter()
        .find(|choice| layout.view.choices().contains(choice));
    reset_camera_consent_press();
    match refusal {
        Some(choice) => decide_consent(state, &layout.view, choice),
        None => DesktopAction::None,
    }
}

/// The point provider's answer while the question stands: the curtain, the
/// panel, and the answer or words under the pointer.
pub(super) fn camera_consent_widget_nodes(
    state: &DesktopState,
    output_rectangle: Rect,
) -> Option<Vec<WidgetNode>> {
    let layout = camera_consent_layout(state)?;
    let overlay_label = match layout.view {
        ConsentView::Camera(_) => ui_static("Camera request"),
        ConsentView::DesktopTool(..)
        | ConsentView::OpenPathLink(_)
        | ConsentView::ChooserLinks(_)
        | ConsentView::OwnFilesOpen(_)
        | ConsentView::OwnFilesTransfer(_) => ui_static("Program request"),
    };
    let button_hit = layout
        .buttons
        .iter()
        .find(|button| button.rectangle.contains(state.pointer))
        .map(|button| {
            (
                consent_choice_label(&layout.view, button.choice).to_owned(),
                !consent_settling(state),
                button.rectangle,
            )
        });
    Some(consent_widget_nodes(
        ConsentWidgetView {
            draw: CAMERA_CONSENT_DRAW.source(),
            hit: widget_source!(HitTest),
            overlay: overlay_label,
            dialog: layout.title,
            output: output_rectangle,
            panel: layout.panel,
            text_area: layout.explanation,
            lines: &layout.lines,
            filter_text: false,
        },
        state.pointer,
        button_hit,
        None,
    ))
}

/// The unlocalized identity of a node of the question: the panel, and each
/// answer by its action identity.
pub(super) fn camera_consent_control_id(state: &DesktopState, node: &WidgetNode) -> Option<String> {
    if node.sources.first() != Some(&CAMERA_CONSENT_DRAW.source()) {
        return None;
    }
    let layout = camera_consent_layout(state)?;
    let dialog_id = match layout.view {
        ConsentView::Camera(_) => "camera.consent",
        ConsentView::DesktopTool(..) => "desktop_tool.consent",
        ConsentView::OpenPathLink(_) => "open_path_link.consent",
        ConsentView::ChooserLinks(_) => "chooser_links.consent",
        ConsentView::OwnFilesOpen(_) => "own_files_open.consent",
        ConsentView::OwnFilesTransfer(_) => "own_files_transfer.consent",
    };
    consent_dialog_control_id(
        node,
        layout.panel,
        dialog_id,
        layout
            .buttons
            .iter()
            .map(|b| (b.rectangle, b.choice.action_id())),
    )
}

#[cfg(test)]
#[path = "camera_consent_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "desktop_tool_naming_tests.rs"]
mod tool_naming_tests;
