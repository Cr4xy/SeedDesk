//! Presentation and geometry for the on-screen keyboard; one layout feeds paint, hit-testing
//! (`install_keyboard_geometry`), point provider, and inventory so they cannot drift.
//! Key, source, contact, modifier, and text decisions stay in `onscreen_keyboard.rs`; controls here
//! only select a `KeyboardAction`.
use super::*;
use seeddesk_ui::appearance::skin;

/// Where the keyboard's panel, its controls and its lock screen button are
/// drawn. The bar's tray item is drawn with the rest of the bar.
pub(super) const ONSCREEN_KEYBOARD_DRAW: WidgetSite = widget_site!(Draw);

/// How many keys of ordinary width the widest row is laid out across.
const ROW_UNITS: f64 = 16.0;
/// The widest the panel grows: on a large screen a keyboard the width of the
/// display spreads the keys further apart than any hand reaches.
const PANEL_MAX_WIDTH: i32 = 1200;
/// The smallest key a pointer, a finger or a pen can still be aimed at. A
/// screen too small to give every key this much shows no panel at all.
const MIN_KEY: i32 = 20;
const MAX_ROW_HEIGHT: i32 = 64;
const PANEL_MARGIN: i32 = 8;
const PANEL_PADDING: i32 = 8;
/// How much of the height above the bar the panel may take, so the field
/// being typed into stays in sight on a short screen.
const MAX_PANEL_HEIGHT_PERCENT: i32 = 45;
const LABEL_PADDING: i32 = 12;

/// How wide a key stands, in keys of ordinary width. Presentation only: the
/// key positions themselves, and every legend, come from the keyboard model.
fn key_weight(code: u32) -> f64 {
    match code {
        // Backspace and Space.
        14 | 57 => 2.0,
        // Tab.
        15 => 1.5,
        // Caps Lock.
        58 => 1.75,
        // Enter and the left Shift.
        28 | 42 => 2.25,
        _ => 1.0,
    }
}

/// Drawn key face and hit-test cell. Row cells tile from edge to edge of the panel so presses
/// between key faces land on a key instead of falling through.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct KeyboardKeyPlace {
    pub(super) key: KeyboardKeyView,
    pub(super) face: Rect,
    pub(super) cell: Rect,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct KeyboardControlPlace {
    pub(super) action: KeyboardAction,
    pub(super) face: Rect,
    pub(super) cell: Rect,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct KeyboardPanelLayout {
    pub(super) output: usize,
    pub(super) panel: Rect,
    pub(super) header: Rect,
    pub(super) controls: Vec<KeyboardControlPlace>,
    pub(super) caption: Rect,
    pub(super) rows: Vec<(Rect, Vec<KeyboardKeyPlace>)>,
}

/// A button that opens and closes the keyboard: a bar's tray item, or the
/// lock screen's button.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct KeyboardAccessPlace {
    pub(super) output: usize,
    pub(super) rectangle: Rect,
    pub(super) lock: bool,
}

#[derive(Clone, Debug)]
pub(super) struct KeyboardPresentation {
    pub(super) view: KeyboardView,
    /// Whether the keyboard answers at all: only while the shell or the lock
    /// screen holds the keyboard. Every modal owner keeps refusing it.
    pub(super) available: bool,
    pub(super) panel: Option<KeyboardPanelLayout>,
    pub(super) access: Vec<KeyboardAccessPlace>,
}

impl KeyboardPresentation {
    pub(super) fn geometry(&self) -> KeyboardGeometry {
        KeyboardGeometry {
            panel: self.panel.as_ref().map(|layout| layout.panel),
            controls: self
                .panel
                .iter()
                .flat_map(|layout| {
                    layout
                        .controls
                        .iter()
                        .map(|control| (control.action, control.cell))
                        .chain(layout.rows.iter().flat_map(|(_, keys)| {
                            keys.iter()
                                .map(|place| (KeyboardAction::Key(place.key.code), place.cell))
                        }))
                })
                .collect(),
            access: self.access.iter().map(|place| place.rectangle).collect(),
        }
    }

    pub(super) fn access_label(&self) -> &str {
        if self.view.visible {
            &self.view.hide_label
        } else {
            &self.view.show_label
        }
    }
}

/// What the last settled composition put on the screen, for the bar's tray
/// item, drawn where nothing else of the desktop is in reach.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Presented {
    visible: bool,
    available: bool,
}

thread_local! {
    static PRESENTED: Cell<Presented> = const {
        Cell::new(Presented {
            visible: false,
            available: true,
        })
    };
}

/// Whether the keyboard answers at all: only while the shell or the lock
/// screen holds the keys, the one decision drawing and input share.
pub(super) fn onscreen_keyboard_available(state: &DesktopState) -> bool {
    matches!(
        InteractionRoute::of(state).keyboard(),
        InteractionOwner::Shell | InteractionOwner::Lock
    )
}

pub(super) fn keyboard_presentation(state: &DesktopState) -> KeyboardPresentation {
    let view = keyboard_view(state);
    let available = onscreen_keyboard_available(state);
    let panel = if view.visible {
        keyboard_panel_layout(state, &view)
    } else {
        None
    };
    let mut access = keyboard_access_places(state, &view);
    // A button the panel stands over is covered; the panel's own Hide is
    // what closes it from there.
    if let Some(layout) = &panel {
        access.retain(|place| !overlaps(place.rectangle, layout.panel));
    }
    KeyboardPresentation {
        view,
        available,
        panel,
        access,
    }
}

/// Publishes keyboard geometry before drawing so hit-testing matches the rendered scene; response
/// settlement sends this to the broker before returning the scene without a second request.
pub(super) fn settle_onscreen_keyboard_presentation(state: &mut DesktopState) {
    let presentation = keyboard_presentation(state);
    let geometry = presentation.geometry();
    let presented = Presented {
        visible: presentation.view.visible,
        available: presentation.available,
    };
    PRESENTED.with(|last| last.set(presented));
    install_keyboard_geometry(geometry);
}

/// Whether anything of the keyboard's own stands outside the bar: its panel,
/// or the lock screen's button. Read first, so the many requests that draw
/// neither skip preparing the keyboard's view.
fn draws_beyond_the_bar(state: &DesktopState) -> bool {
    let generation = generation_state(state);
    generation.onscreen_keyboard_visible || generation.locked()
}

/// Whether the bar's keyboard item is lit because the panel is up, and
/// whether it answers at all.
pub(super) fn keyboard_tray_state() -> (bool, bool) {
    let presented = PRESENTED.with(Cell::get);
    (presented.visible, presented.available)
}

fn mirrored(state: &DesktopState, index: usize) -> bool {
    state
        .displays
        .get(index)
        .is_some_and(|display| display.mirror_of.is_some())
}

pub(super) fn drawn_keyboard_panel_on(state: &DesktopState) -> Option<(usize, Rect)> {
    draws_beyond_the_bar(state)
        .then(|| keyboard_presentation(state).panel)
        .flatten()
        .map(|layout| (layout.output, layout.panel))
}

pub(super) fn drawn_keyboard_panel(state: &DesktopState) -> Option<Rect> {
    drawn_keyboard_panel_on(state).map(|(_, panel)| panel)
}

/// The screen the panel stands on: the lock screen's prompt; otherwise where
/// the typing is, which is the open Start menu's search or the focused
/// window; otherwise the first screen with a bar.
fn keyboard_output(state: &DesktopState) -> Option<usize> {
    let generation = generation_state(state);
    if generation.locked() {
        return lock_text_output(state);
    }
    let shown = |index: &usize| *index < state.outputs.len() && !mirrored(state, *index);
    let focused = || {
        let focused = state.focused_window?;
        let window = state
            .windows
            .iter()
            .find(|window| window.id == focused && window.mapped && window.presentation.shown)?;
        let center = Point {
            x: f64::from(window.rectangle.x) + f64::from(window.rectangle.width) / 2.0,
            y: f64::from(window.rectangle.y) + f64::from(window.rectangle.height) / 2.0,
        };
        state
            .outputs
            .iter()
            .position(|output| output.contains(center))
    };
    let outputs = shell_outputs(state);
    generation
        .menu_output
        .filter(shown)
        .or_else(|| focused().filter(shown))
        .or_else(|| (0..outputs.len()).find(|index| shown(index) && outputs[*index].shows_bar()))
        .or_else(|| (0..state.outputs.len()).find(shown))
}

fn keyboard_panel_layout(state: &DesktopState, view: &KeyboardView) -> Option<KeyboardPanelLayout> {
    let _trusted = seeddesk_ui::appearance::TrustedSurface::enter();
    let index = keyboard_output(state)?;
    let output = *state.outputs.get(index)?;
    // Clear of the bar, so the button that put the panel up stays in reach.
    let output = if generation_state(state).locked() {
        output
    } else {
        shell_outputs(state)
            .get(index)
            .copied()
            .map_or(output, clear_of_shown_bar)
    };
    let width = (output.width - PANEL_MARGIN * 2).min(PANEL_MAX_WIDTH);
    let inner = width - PANEL_PADDING * 2;
    let unit = f64::from(inner) / ROW_UNITS;
    if unit < f64::from(MIN_KEY) {
        return None;
    }
    let gap = (inner / 160).clamp(2, 6);
    let header_height = body_font().line_height + LABEL_PADDING;
    let row_count = i32::try_from(view.rows.len()).ok()?.max(1);
    let fixed = PANEL_PADDING * 2 + header_height;
    let room = (output.height - PANEL_MARGIN) * MAX_PANEL_HEIGHT_PERCENT / 100;
    let row_height = ((unit * 0.85).round() as i32)
        .min(MAX_ROW_HEIGHT)
        .min((room - fixed) / row_count);
    if row_height < MIN_KEY {
        return None;
    }
    let height = fixed + row_height * row_count;
    let panel = Rect {
        x: output.x + (output.width - width) / 2,
        y: output.bottom() - PANEL_MARGIN - height,
        width,
        height,
    };
    if panel.y < output.y {
        return None;
    }

    let face_top = panel.y + PANEL_PADDING;
    let rows_top = face_top + header_height + gap;
    let header = Rect {
        x: panel.x,
        y: panel.y,
        width: panel.width,
        height: rows_top - gap / 2 - panel.y,
    };
    let fitted = |label: &str| (text_width(body_font(), label) + LABEL_PADDING * 2).min(inner / 5);
    let layer_width = fitted(&view.letters_label).max(fitted(&view.symbols_label));
    let letters = Rect {
        x: panel.x + PANEL_PADDING,
        y: face_top,
        width: layer_width,
        height: header_height,
    };
    let symbols = Rect {
        x: letters.right() + gap,
        ..letters
    };
    let hide_width = fitted(&view.hide_label);
    let hide = Rect {
        x: panel.right() - PANEL_PADDING - hide_width,
        y: face_top,
        width: hide_width,
        height: header_height,
    };
    let caption_x = symbols.right() + gap * 2;
    let caption = Rect {
        x: caption_x,
        y: face_top,
        width: (hide.x - gap * 2 - caption_x).max(0),
        height: header_height,
    };
    let band = |left: i32, right: i32| Rect {
        x: left,
        y: header.y,
        width: right - left,
        height: header.height,
    };
    let split = letters.right() + gap / 2;
    let controls = vec![
        KeyboardControlPlace {
            action: KeyboardAction::Layer(KeyboardLayer::Letters),
            face: letters,
            cell: band(panel.x, split),
        },
        KeyboardControlPlace {
            action: KeyboardAction::Layer(KeyboardLayer::Symbols),
            face: symbols,
            cell: band(split, symbols.right() + gap),
        },
        KeyboardControlPlace {
            action: KeyboardAction::Hide,
            face: hide,
            cell: band(hide.x - gap, panel.right()),
        },
    ];

    let last_row = view.rows.len().saturating_sub(1);
    let rows = view
        .rows
        .iter()
        .enumerate()
        .filter(|(_, row)| !row.is_empty())
        .map(|(number, row)| {
            let number_i32 = i32::try_from(number).expect("a bounded keyboard row index");
            let face_y = rows_top + number_i32 * row_height;
            let band_top = if number == 0 {
                header.bottom()
            } else {
                face_y - gap / 2
            };
            let band_bottom = if number == last_row {
                panel.bottom()
            } else {
                face_y + row_height - gap / 2
            };
            let total: f64 = row.iter().map(|key| key_weight(key.code)).sum();
            let scale = if total > ROW_UNITS {
                f64::from(inner) / total
            } else {
                unit
            };
            let mut cursor =
                f64::from(panel.x + PANEL_PADDING) + (f64::from(inner) - total * scale) / 2.0;
            let mut edges = vec![cursor.round() as i32];
            for key in row {
                cursor += key_weight(key.code) * scale;
                edges.push(cursor.round() as i32);
            }
            let keys = row
                .iter()
                .enumerate()
                .map(|(column, key)| {
                    let (left, right) = (edges[column], edges[column + 1]);
                    let cell_left = if column == 0 { panel.x } else { left };
                    let cell_right = if column + 1 == row.len() {
                        panel.right()
                    } else {
                        right
                    };
                    KeyboardKeyPlace {
                        key: key.clone(),
                        face: Rect {
                            x: left + gap / 2,
                            y: face_y,
                            width: (right - left - gap).max(1),
                            height: row_height - gap,
                        },
                        cell: Rect {
                            x: cell_left,
                            y: band_top,
                            width: cell_right - cell_left,
                            height: band_bottom - band_top,
                        },
                    }
                })
                .collect();
            (
                Rect {
                    x: panel.x,
                    y: band_top,
                    width: panel.width,
                    height: band_bottom - band_top,
                },
                keys,
            )
        })
        .collect();
    Some(KeyboardPanelLayout {
        output: index,
        panel,
        header,
        controls,
        caption,
        rows,
    })
}

fn keyboard_access_places(state: &DesktopState, view: &KeyboardView) -> Vec<KeyboardAccessPlace> {
    if generation_state(state).locked() {
        // Only while the lock screen itself holds the keys: a shutdown
        // question in front of it takes them, and draws over the button.
        if !onscreen_keyboard_available(state) {
            return Vec::new();
        }
        return lock_keyboard_access(state, view).into_iter().collect();
    }
    let Some(slot) = built_in_tray_items()
        .iter()
        .position(|item| *item == TrayItem::Keyboard)
    else {
        return Vec::new();
    };
    shell_outputs(state)
        .into_iter()
        .enumerate()
        .filter(|(index, output)| output.shows_bar() && !mirrored(state, *index))
        .filter_map(|(index, output)| {
            Some(KeyboardAccessPlace {
                output: index,
                rectangle: tray_item_rect(output.edge, bar_status(output).tray?, slot),
                lock: false,
            })
        })
        .collect()
}

/// The lock screen's keyboard button: in the corner at the foot of the
/// screen showing the prompt, clear of the prompt's own column, and above
/// Switch user on a screen too narrow to hold both side by side.
fn lock_keyboard_access(state: &DesktopState, view: &KeyboardView) -> Option<KeyboardAccessPlace> {
    let _trusted = seeddesk_ui::appearance::TrustedSurface::enter();
    let index = lock_text_output(state)?;
    let output = *state.outputs.get(index)?;
    lock_layout(output)?;
    let s = shell_spacing();
    let margin = shell_px(s.lock_field_margin);
    let height = shell_px(s.lock_switch_user_height);
    let words =
        text_width(body_font(), &view.show_label).max(text_width(body_font(), &view.hide_label));
    let width = (height + words + LABEL_PADDING * 2).min(output.width / 3);
    let mut button = Rect {
        x: output.x + margin,
        y: output.bottom() - margin - height,
        width,
        height,
    };
    if let Some(switch) =
        lock_switch_user_button_at(state).filter(|switch| overlaps(*switch, button))
    {
        button.y = switch.y - margin / 2 - height;
    }
    (width > height && button.y >= output.y).then_some(KeyboardAccessPlace {
        output: index,
        rectangle: button,
        lock: true,
    })
}

/// Draws the keyboard: the lock screen's button while the screen is locked,
/// and the panel while it is up. Every box is a press target, so boxes are
/// drawn at every detail level and only the words go with the rest.
pub(super) fn push_onscreen_keyboard(
    elements: &mut Vec<SolidSceneElement>,
    rasters: &mut Vec<PendingRasterSceneElement>,
    state: &DesktopState,
    detail: SceneDetail,
) {
    if !draws_beyond_the_bar(state) {
        return;
    }
    let presentation = keyboard_presentation(state);
    let mut scene = SceneLayers {
        solids: elements,
        rasters,
        images: detail.draws_labels_as_images(),
    };
    let words = detail.draws_controls();
    for place in presentation.access.iter().filter(|place| place.lock) {
        push_lock_keyboard_access(
            &mut scene,
            OutputGrid::of(state, place.output),
            &presentation,
            place.rectangle,
            state.pointer,
            words,
        );
    }
    if let Some(layout) = &presentation.panel {
        push_keyboard_panel(
            &mut scene,
            OutputGrid::of(state, layout.output),
            &presentation,
            layout,
            state.pointer,
            words,
        );
    }
}

fn push_lock_keyboard_access(
    scene: &mut SceneLayers<'_>,
    grid: OutputGrid,
    presentation: &KeyboardPresentation,
    button: Rect,
    pointer: Point,
    words: bool,
) {
    let theme = shell_theme();
    skin::button(
        &mut ScenePainter::solids(scene.solids, grid)
            .claiming(Claim::Ground)
            .edge_under_face(),
        &theme,
        area(button),
        // Keep the idle control on the curtain; its outline and legend
        // identify the button without adding another solid footer plate.
        &switch_user_look()
            .rest(ink(curtain_rgba()))
            .hover(ink(button_hover_rgba()))
            .pressed(ink(button_armed_rgba()))
            .selected(ink(button_hover_rgba())),
        skin::State::REST
            .hovered(button.contains(pointer))
            .selected(presentation.view.visible)
            .disabled(!presentation.available),
    );
    let color = if presentation.available {
        text_rgba()
    } else {
        lock_dim_text_rgba()
    };
    let mark = Rect {
        width: button.height,
        ..button
    };
    push_status_mark_in(
        scene,
        grid,
        StatusMark::Keyboard,
        mark,
        status_mark_half().min(mark.height / 2),
        color,
    );
    if words {
        let room = Rect {
            x: mark.right(),
            width: button.right() - mark.right() - LABEL_PADDING,
            ..button
        };
        let text = fitted_text(body_font(), presentation.access_label(), room.width);
        push_centered_label(
            scene,
            grid,
            body_font(),
            &text,
            room,
            room.y + (room.height - body_font().line_height) / 2,
            color,
        );
    }
}

fn push_keyboard_panel(
    scene: &mut SceneLayers<'_>,
    grid: OutputGrid,
    presentation: &KeyboardPresentation,
    layout: &KeyboardPanelLayout,
    pointer: Point,
    words: bool,
) {
    let theme = shell_theme();
    let view = &presentation.view;
    // The plate claims every press inside it: a press between two keys
    // belongs to the keyboard rather than to the window it stands over.
    skin::popup(
        &mut ScenePainter::solids(scene.solids, grid).claiming(Claim::Ground),
        &theme,
        area(layout.panel),
        &panel_look(),
    );
    for control in &layout.controls {
        let (label, selected, look) = match control.action {
            KeyboardAction::Layer(KeyboardLayer::Letters) => (
                &view.letters_label,
                view.layer == KeyboardLayer::Letters,
                toggle_button_look(),
            ),
            KeyboardAction::Layer(KeyboardLayer::Symbols) => (
                &view.symbols_label,
                view.layer == KeyboardLayer::Symbols,
                toggle_button_look(),
            ),
            _ => (&view.hide_label, false, panel_button_look()),
        };
        skin::button(
            &mut ScenePainter::solids(scene.solids, grid),
            &theme,
            area(control.face),
            &look,
            skin::State::REST
                .selected(selected)
                .hovered(control.cell.contains(pointer)),
        );
        if words {
            push_keyboard_label(scene, grid, label, control.face, text_rgba());
        }
    }
    if words && layout.caption.width > 0 {
        push_keyboard_label(
            scene,
            grid,
            &keyboard_caption(view),
            layout.caption,
            if view.notice.is_some() {
                text_rgba()
            } else {
                panel_disabled_rgba()
            },
        );
    }
    for (_, keys) in &layout.rows {
        for place in keys {
            let key = &place.key;
            let enabled = key.enabled && presentation.available;
            skin::button(
                &mut ScenePainter::solids(scene.solids, grid),
                &theme,
                area(place.face),
                &toggle_button_look(),
                skin::State::REST
                    .selected(key.selected)
                    .pressed(key.pressed)
                    // Force hover state on pressed keys so flat themes without bevels still
                    // highlight them.
                    .hovered(key.pressed || (enabled && place.cell.contains(pointer)))
                    .disabled(!(enabled || key.pressed)),
            );
            if words && !key.label.is_empty() {
                let inside = skin::button_inside(
                    &theme,
                    area(place.face),
                    &toggle_button_look(),
                    skin::State::REST.pressed(key.pressed),
                );
                let face = Rect {
                    x: inside.x,
                    y: inside.y,
                    ..place.face
                };
                push_keyboard_label(
                    scene,
                    grid,
                    &key.label,
                    face,
                    if enabled {
                        text_rgba()
                    } else {
                        panel_disabled_rgba()
                    },
                );
            }
        }
    }
}

fn push_keyboard_label(
    scene: &mut SceneLayers<'_>,
    grid: OutputGrid,
    text: &str,
    face: Rect,
    rgba: [u8; 4],
) {
    let text = fitted_text(body_font(), text, (face.width - 4).max(1));
    push_centered_label(
        scene,
        grid,
        body_font(),
        &text,
        face,
        face.y + (face.height - body_font().line_height) / 2,
        rgba,
    );
}

/// Returns point-provider widget nodes for the panel, controls, or lock-screen button using the
/// exact hit-test cells so inspectors match what a press reaches.
pub(super) fn onscreen_keyboard_widget_nodes(state: &DesktopState) -> Option<Vec<WidgetNode>> {
    if !draws_beyond_the_bar(state) {
        return None;
    }
    let pointer = state.pointer;
    let presentation = keyboard_presentation(state);
    let sources = || vec![ONSCREEN_KEYBOARD_DRAW.source(), widget_source!(HitTest)];
    if let Some(layout) = presentation
        .panel
        .as_ref()
        .filter(|layout| layout.panel.contains(pointer))
    {
        let view = &presentation.view;
        let mut nodes = vec![widget_node(
            view.title.clone(),
            "panel",
            false,
            layout.panel,
            vec![ONSCREEN_KEYBOARD_DRAW.source()],
        )];
        if let Some(control) = layout
            .controls
            .iter()
            .find(|control| control.cell.contains(pointer))
        {
            let label = match control.action {
                KeyboardAction::Layer(KeyboardLayer::Letters) => &view.letters_label,
                KeyboardAction::Layer(KeyboardLayer::Symbols) => &view.symbols_label,
                _ => &view.hide_label,
            };
            nodes.push(widget_node(
                label.clone(),
                "button",
                presentation.available,
                control.cell,
                sources(),
            ));
        } else if let Some(place) = layout
            .rows
            .iter()
            .flat_map(|(_, keys)| keys)
            .find(|place| place.cell.contains(pointer))
        {
            nodes.push(widget_node(
                place.key.label.clone(),
                "button",
                place.key.enabled && presentation.available,
                place.cell,
                sources(),
            ));
        } else if layout.caption.contains(pointer) {
            nodes.push(widget_node(
                keyboard_caption(&presentation.view),
                "label",
                false,
                layout.caption,
                vec![ONSCREEN_KEYBOARD_DRAW.source()],
            ));
        }
        return Some(nodes);
    }
    let place = presentation
        .access
        .iter()
        .find(|place| place.lock && place.rectangle.contains(pointer))?;
    Some(vec![widget_node(
        presentation.access_label().to_owned(),
        "button",
        presentation.available,
        place.rectangle,
        sources(),
    )])
}

/// What the header's caption says: the keyboard's notice when it has one,
/// which takes the caption's place rather than moving a single key, and
/// otherwise its title and the layout it types with.
fn keyboard_caption(view: &KeyboardView) -> String {
    view.notice.clone().unwrap_or_else(|| {
        if view.layout_label.is_empty() {
            view.title.clone()
        } else {
            format!("{} · {}", view.title, view.layout_label)
        }
    })
}

/// The panel's strips, each with every box a press inside it is tested
/// against, for the inventory to probe each box once instead of every glyph.
pub(super) fn onscreen_keyboard_inventory_bands(state: &DesktopState) -> Vec<(Rect, Vec<Rect>)> {
    let Some(layout) = keyboard_presentation(state).panel else {
        return Vec::new();
    };
    // A caption squeezed to nothing is no box at all, and the partition
    // refuses an empty one rather than probing it.
    let caption = Some(layout.caption).filter(|caption| caption.width > 0);
    std::iter::once((
        layout.header,
        layout
            .controls
            .iter()
            .map(|control| control.cell)
            .chain(caption)
            .collect(),
    ))
    .chain(
        layout
            .rows
            .iter()
            .map(|(band, keys)| (*band, keys.iter().map(|place| place.cell).collect())),
    )
    .collect()
}

/// Which of the keyboard's boxes a hierarchy node is, matched by the source
/// that drew it and the exact box it names.
enum KeyboardNode {
    Panel(String),
    Layer { layer: KeyboardLayer, shown: bool },
    Hide,
    Key(KeyboardKeyView),
    Access { output: usize, visible: bool },
}

fn keyboard_node(state: &DesktopState, node: &WidgetNode) -> Option<KeyboardNode> {
    let first = node.sources.first()?;
    let keyboard = *first == ONSCREEN_KEYBOARD_DRAW.source();
    let bar = *first == BAR_DRAW.source() && node.role == "button";
    if !(keyboard || bar) {
        return None;
    }
    let presentation = keyboard_presentation(state);
    if let Some(place) = presentation
        .access
        .iter()
        .find(|place| node.region == WidgetRegion::logical(place.rectangle))
    {
        return (keyboard == place.lock).then_some(KeyboardNode::Access {
            output: place.output,
            visible: presentation.view.visible,
        });
    }
    if !keyboard {
        return None;
    }
    let layout = presentation.panel.as_ref()?;
    if node.role == "panel" && node.region == WidgetRegion::logical(layout.panel) {
        return Some(KeyboardNode::Panel(presentation.view.panel_id.clone()));
    }
    if node.role != "button" {
        return None;
    }
    if let Some(control) = layout
        .controls
        .iter()
        .find(|control| node.region == WidgetRegion::logical(control.cell))
    {
        return Some(match control.action {
            KeyboardAction::Layer(layer) => KeyboardNode::Layer {
                layer,
                shown: presentation.view.layer == layer,
            },
            _ => KeyboardNode::Hide,
        });
    }
    layout
        .rows
        .iter()
        .flat_map(|(_, keys)| keys)
        .find(|place| node.region == WidgetRegion::logical(place.cell))
        .map(|place| KeyboardNode::Key(place.key.clone()))
}

/// The stable identity of a keyboard box: the panel's own, which changes
/// with each panel the keyboard puts up, and each key's, which names its key
/// position rather than what it currently types.
pub(super) fn onscreen_keyboard_control_id(
    state: &DesktopState,
    node: &WidgetNode,
) -> Option<String> {
    Some(match keyboard_node(state, node)? {
        KeyboardNode::Panel(panel) => panel,
        KeyboardNode::Layer {
            layer: KeyboardLayer::Letters,
            ..
        } => "onscreen-keyboard.letters".to_owned(),
        KeyboardNode::Layer {
            layer: KeyboardLayer::Symbols,
            ..
        } => "onscreen-keyboard.symbols".to_owned(),
        KeyboardNode::Hide => "onscreen-keyboard.hide".to_owned(),
        KeyboardNode::Key(key) => key.id,
        KeyboardNode::Access { output, .. } => {
            let id = format!(
                "{}:onscreen-keyboard.access",
                shell_output_identity(state, output)?
            );
            if id.len() > 128 {
                return None;
            }
            id
        }
    })
}

/// Whether a keyboard box is the chosen one: the shown layer, and a latched
/// or locked selector key. Ordinary keys and the rest declare nothing.
pub(super) fn onscreen_keyboard_selected(state: &DesktopState, node: &WidgetNode) -> Option<bool> {
    match keyboard_node(state, node)? {
        KeyboardNode::Layer { shown, .. } => Some(shown),
        KeyboardNode::Key(key) => matches!(
            key.role,
            KeyboardKeyRole::Selector(_) | KeyboardKeyRole::Caps
        )
        .then_some(key.selected),
        _ => None,
    }
}

pub(super) fn onscreen_keyboard_expanded(state: &DesktopState, node: &WidgetNode) -> Option<bool> {
    match keyboard_node(state, node)? {
        KeyboardNode::Access { visible, .. } => Some(visible),
        _ => None,
    }
}
