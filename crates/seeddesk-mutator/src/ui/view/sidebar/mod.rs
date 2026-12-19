use super::*;
use std::collections::BTreeMap;

mod attention;
mod chat;
mod chat_card;
mod chat_glyphs;
mod layout;
mod selection;
mod tree;
mod usage;

pub(crate) use attention::*;
pub(crate) use chat::*;
pub(crate) use chat_card::*;
pub(crate) use chat_glyphs::*;
pub(crate) use layout::*;
pub(crate) use selection::*;
pub(crate) use tree::*;
pub(crate) use usage::*;

/// Trailing-edge column reserved for the workspace space warning (inset, mark, and gap); labels
/// take the remaining width so they never meet.
pub(crate) fn workspace_space_sign_column(font: &Font) -> i32 {
    let theme = mutator_theme();
    let sign_size = theme.text(theme.typography().sidebar.workspace_space_sign);
    WORKSPACE_SPACE_SIGN_INSET
        + text_width(font, "!", sign_size).ceil() as i32
        + WORKSPACE_SPACE_SIGN_GAP
}

/// Paints a button's trailing space warning ('!'), centered via the glyph's own metrics rather than
/// a hand-tuned baseline so buttons of different heights align optically.
pub(crate) fn render_workspace_space_sign(
    canvas: &mut Canvas<'_>,
    font: &Font,
    button: Area,
    warning: WorkspaceSpaceWarning,
) {
    let theme = mutator_theme();
    // Drawn larger than either button's label so it stays legible across the
    // sidebar without reading as the last character of the label.
    let sign_size = theme.text(theme.typography().sidebar.workspace_space_sign);
    let mark = font.metrics('!', sign_size);
    let height = i32::try_from(mark.height).unwrap_or(i32::MAX);
    draw_text_right_aligned(
        canvas,
        font,
        button.x + button.width - WORKSPACE_SPACE_SIGN_INSET,
        button.y + button.height / 2 + mark.ymin + height / 2,
        "!",
        sign_size,
        warning.color(),
    );
}

const REVIEW_PR_SHIELD_GAP: i32 = 6;
const REVIEW_PR_END_GAP: i32 = 10;

const REVIEW_PR_SHIELD_INSET: i32 = 14;

fn review_pr_label_x(area: Area) -> i32 {
    area.x + REVIEW_PR_SHIELD_INSET + chat_glyph_size() + REVIEW_PR_SHIELD_GAP
}
pub(crate) fn review_pr_label_room(area: Area) -> i32 {
    area.x + area.width - REVIEW_PR_END_GAP - review_pr_label_x(area)
}

/// Paints Review PR… with the Quarantine shield and New App's label typography, color, and
/// narrow-sidebar truncation so the two read as siblings.
pub(crate) fn render_review_pr_button_face(canvas: &mut Canvas<'_>, font: &Font, area: Area) {
    let theme = mutator_theme();
    let size = theme.text(theme.typography().sidebar.new_app);
    let color = theme.color(theme.palette().sidebar.new_app_label);
    let shield = chat_glyph_size();
    ChatGlyph::Quarantine.paint_mark(
        canvas,
        area.x + REVIEW_PR_SHIELD_INSET,
        area.y + area.height / 2 - shield / 2,
        color,
    );
    draw_text(
        canvas,
        font,
        review_pr_label_x(area),
        area.y + seeddesk_ui::appearance::metric(28),
        &fit_text_prefix(
            font,
            crate::ui::view::panels_localization::text("quarantine.sidebar.review_pr"),
            review_pr_label_room(area),
            size,
        ),
        size,
        color,
    );
}

pub(crate) fn render_sidebar(
    canvas: &mut Canvas<'_>,
    height: i32,
    font: &Font,
    view: &MutatorView,
) {
    let theme = mutator_theme();
    let palette = &theme.palette().sidebar;
    let typography = &theme.typography().sidebar;
    let spacing = &theme.spacing().sidebar;
    fill_rect(
        canvas,
        0,
        0,
        view.sidebar_width,
        height,
        theme.color(palette.background),
    );
    // Divider occupies the sidebar's trailing columns so thickening extends inward without shifting
    // content. Because SeedDesk announces no cursor shapes, lighting and thickening is the sole
    // resize affordance.
    let (divider, divider_color) = if view.sidebar_divider_active {
        (
            theme.metric(spacing.divider_active_width),
            theme.color(palette.divider_active),
        )
    } else {
        (
            theme.metric(spacing.divider_width),
            theme.color(palette.divider),
        )
    };
    fill_rect(
        canvas,
        view.sidebar_width - divider,
        0,
        divider,
        height,
        divider_color,
    );
    let new_app_open = view.new_app.is_some();
    let picker_open = view.picker.is_some();
    let new_chat = new_chat_button_area(view.sidebar_width);
    let new_app = new_app_button_area(view.sidebar_width);
    // Warning sign keeps its trailing column while the label truncates when narrowed, since a
    // shortened label remains readable.
    let label_room = |button: &Area| {
        button.width
            - SIDEBAR_BUTTON_LABEL_INSET
            - view
                .workspace_space
                .map_or(0, |_| workspace_space_sign_column(font))
    };
    skins::on(canvas).button(
        new_chat,
        &looks::sidebar::new_chat(picker_open && !new_app_open),
        State::REST.pressed(picker_open && !new_app_open),
    );
    draw_fitted_text(
        canvas,
        font,
        new_chat.x + SIDEBAR_BUTTON_LABEL_INSET,
        new_chat.y + seeddesk_ui::appearance::metric(32),
        text("(+) New Chat"),
        label_room(&new_chat),
        theme.text(typography.new_chat),
        theme.color(palette.new_chat_label),
    );
    skins::on(canvas).button(
        new_app,
        &looks::sidebar::new_app(new_app_open),
        State::REST.pressed(new_app_open),
    );
    draw_fitted_text(
        canvas,
        font,
        new_app.x + SIDEBAR_BUTTON_LABEL_INSET,
        new_app.y + seeddesk_ui::appearance::metric(28),
        text("(+) New App"),
        label_room(&new_app),
        theme.text(typography.new_app),
        theme.color(palette.new_app_label),
    );
    if view.maintainer_mode {
        let review_pr = review_pr_button_area(view.sidebar_width);
        let review_pr_open = view.review_pr.is_some();
        skins::on(canvas).button(
            review_pr,
            &looks::sidebar::new_app(review_pr_open),
            State::REST.pressed(review_pr_open),
        );
        render_review_pr_button_face(canvas, font, review_pr);
    }
    // Both buttons carry the same sign, because both spend the same room: a
    // new app is started by a chat with a worktree of its own.
    if let Some(warning) = view.workspace_space {
        for button in [new_chat, new_app] {
            render_workspace_space_sign(canvas, font, button, warning);
        }
    }

    let panel_button_size = theme.text(typography.panel_button);
    let panel_button_label = theme.color(palette.panel_button_label);
    if view.maintainer_mode {
        let wishlist = wishlist_button_area(view.sidebar_width);
        skins::on(canvas).button(
            wishlist,
            &looks::sidebar::panel_button(view.wishlist.is_some()),
            State::REST.pressed(view.wishlist.is_some()),
        );
        draw_fitted_text(
            canvas,
            font,
            wishlist.x + 14,
            wishlist.y + seeddesk_ui::appearance::metric(26),
            wishlist_button_label(font, wishlist.width - 28),
            wishlist.width - 28,
            panel_button_size,
            panel_button_label,
        );
    }
    let test_jobs = test_jobs_button_area(view.sidebar_width, view.maintainer_mode);
    let test_jobs_label_room = test_jobs.width
        - 28
        - if view.test_jobs_attention {
            workspace_space_sign_column(font)
        } else {
            0
        };
    skins::on(canvas).button(
        test_jobs,
        &looks::sidebar::panel_button(view.test_jobs.is_some()),
        State::REST.pressed(view.test_jobs.is_some()),
    );
    draw_fitted_text(
        canvas,
        font,
        test_jobs.x + 14,
        test_jobs.y + seeddesk_ui::appearance::metric(26),
        test_jobs_button_label(font, test_jobs_label_room),
        test_jobs_label_room,
        panel_button_size,
        panel_button_label,
    );
    if view.test_jobs_attention {
        render_workspace_space_sign(canvas, font, test_jobs, WorkspaceSpaceWarning::Critical);
    }
    let list_height = usage_adjusted_height(
        u32::try_from(height).unwrap_or(u32::MAX),
        view.usage.len(),
        view.maintainer_mode,
    ) as i32;
    let visible_capacity = sidebar_chat_capacity(list_height as u32, view.maintainer_mode);
    let listed_rows = view.sidebar_rows.clone().unwrap_or_else(|| {
        std::sync::Arc::new(sidebar_rows(
            view.chats,
            view.archive_open,
            view.archive_workspaces_only,
        ))
    });
    let visible: Vec<usize> = listed_rows.iter().map(|row| row.index).collect();
    let place: BTreeMap<usize, &ListedChatRow> =
        listed_rows.iter().map(|row| (row.index, row)).collect();
    let tree_of = |index: usize| {
        place.get(&index).map_or_else(ChatRowTree::default, |row| {
            ChatRowTree::of(row, view.sidebar_width)
        })
    };
    if view.archive_open && visible.is_empty() {
        draw_text(
            canvas,
            font,
            SIDEBAR_PADDING + 4,
            chat_list_top(view.maintainer_mode) + 24,
            if view.archive_arriving.is_some() {
                text("Loading archived chats…")
            } else if view.archive_workspaces_only {
                text("No workspaces left")
            } else {
                text("No archived chats")
            },
            theme.text(typography.chat_title),
            theme.color(palette.archive_empty),
        );
    }
    // During a drag, carried chats collapse into one slot at their first position so the rest of
    // the list stays visible as drop targets, drawn from carried.first_row.
    let carried = view.carried_chats.as_ref();
    let rows = closed_up_slots(&visible, carried.map(|carried| &carried.block));
    let first_row = carried.map_or(view.sidebar_first_visible, |carried| carried.first_row);
    // Group brackets paint beneath rows (singletons unbracketed; carried groups bracketed on the
    // floating stack). Moving within a group keeps the empty slot inside its bracket.
    let held_inside = carried
        .filter(|carried| carried.inside_group)
        .map(|carried| carried.pressed);
    let listed_chat = |row: usize| rows[row].or(held_inside);
    let listed_groups: Vec<Option<&str>> = (0..rows.len())
        .map(|row| listed_chat(row).and_then(|index| view.chats[index].chat.group.as_deref()))
        .collect();
    let listed_depths: Vec<usize> = (0..rows.len())
        .map(|row| {
            listed_chat(row)
                .and_then(|index| place.get(&index))
                .map_or(0, |row| row.depth)
        })
        .collect();
    for (runs, color) in chat_group_runs(&listed_groups, &listed_depths) {
        render_chat_group_bracket(
            canvas,
            view.sidebar_width,
            listed_chat(runs.start).map_or(0, |index| tree_of(index).indent),
            chat_list_span(list_height, view.maintainer_mode),
            chat_list_row_top(runs.start, first_row, view.maintainer_mode),
            runs.len(),
            color,
        );
    }
    // Derive guide parents from closed-up rows rather than listed_rows so dragged rows (None)
    // neither draw guides to nor hang from anything.
    let listed_parents: Vec<Option<(usize, Option<usize>)>> = rows
        .iter()
        .map(|row| {
            row.map(|index| {
                let parent = place
                    .get(&index)
                    .and_then(|row| row.parent_row)
                    .and_then(|parent| listed_rows.get(parent))
                    .map(|parent| parent.index);
                (index, parent)
            })
        })
        .collect();
    let trees: Vec<ChatRowTree> = rows
        .iter()
        .map(|row| row.map_or_else(ChatRowTree::default, tree_of))
        .collect();
    let indents: Vec<i32> = trees.iter().map(|tree| tree.indent).collect();
    // A coordinator's row shows what its whole tree has cost, archived and
    // folded chats included.
    let tree_spends = view
        .tree_spends
        .clone()
        .unwrap_or_else(|| std::sync::Arc::new(tree_spends(view.chats)));
    let guides = chat_tree_guides(&listed_parents);
    render_chat_tree_guides(
        canvas,
        list_height,
        &guides,
        &indents,
        first_row,
        view.maintainer_mode,
    );
    for (shown, row) in rows
        .iter()
        .skip(first_row)
        .take(visible_capacity)
        .enumerate()
    {
        let y = chat_list_top(view.maintainer_mode)
            + i32::try_from(shown).unwrap_or(i32::MAX) * (chat_row_height() + CHAT_ROW_GAP);
        match row {
            // Leave the carried slot empty as a drop-target indicator; the dragged stack is painted
            // over the list under the pointer afterward.
            None => rounded_rect(
                canvas,
                SIDEBAR_PADDING,
                y,
                view.sidebar_width - SIDEBAR_PADDING * 2,
                chat_row_height(),
                theme.shape().sidebar.row,
                theme.color(palette.drop_slot),
            ),
            Some(index) => {
                render_chat_row(
                    canvas,
                    font,
                    y,
                    view,
                    *index,
                    false,
                    tree_of(*index),
                    tree_spends.get(index),
                );
            }
        }
    }
    // Descent threads paint over rows and under the drag stack, skipping carried slots and
    // coordinator-started children (already shown by tree guides); cross-tree threads stop at the
    // indented edge clear of the fold triangle.
    let listed_lineage: Vec<Option<(&str, Option<&str>)>> = listed_parents
        .iter()
        .map(|row| {
            row.map(|(index, parent)| {
                let spawned_by = view.chats[index].chat.spawned_by.as_deref();
                let nested =
                    parent.is_some_and(|parent| spawned_by == Some(view.chats[parent].identity()));
                (view.chats[index].identity(), spawned_by.filter(|_| !nested))
            })
        })
        .collect();
    render_chat_lineage_rails(
        canvas,
        list_height,
        &chat_lineage_rails(&listed_lineage),
        &trees,
        first_row,
        view.maintainer_mode,
    );
    // Landing-wait threads render in the right margin only while the host reports the wait, and do
    // not move, carry, or reorder rows.
    let listed_waits: Vec<Option<(&str, Option<&crate::landing_wait::LandingWaitWire>)>> = rows
        .iter()
        .map(|row| {
            row.map(|index| {
                (
                    view.chats[index].identity(),
                    view.chats[index].shared.landing_wait.as_ref(),
                )
            })
        })
        .collect();
    render_chat_wait_rails(
        canvas,
        view.sidebar_width,
        list_height,
        &chat_wait_rails(&listed_waits),
        first_row,
        view.maintainer_mode,
    );
    // Iterate listed_chat_positions rather than visible rows so chats hidden inside a folded
    // coordinator are still counted and piled onto the dragged stack.
    if let Some(carried) = carried {
        let held: Vec<usize> =
            listed_chat_positions(view.chats, view.archive_open, view.archive_workspaces_only)
                .into_iter()
                .filter(|index| carried.block.contains(index))
                .collect();
        render_carried_chat_stack(canvas, font, view, carried, &held);
    }
    draw_scrollbar(
        canvas,
        chat_list_scrollbar(
            view.sidebar_width,
            list_height,
            rows.len(),
            first_row,
            view.maintainer_mode,
        ),
    );
    render_usage_panel(canvas, height, font, view);
    if view.maintainer_mode {
        render_release_gate_row(canvas, height, font, view);
        render_flake_hunt_button(canvas, height, font, view);
    }
    render_merge_manager_button(canvas, height, font, view);
    render_archive_toggle(canvas, height, font, view);
}
