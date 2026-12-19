//! Browser and controls style gallery.
pub use seeddesk_app_widgets::style_gallery::*;
#[cfg(test)]
mod tests {
    use super::*;
    use crate::canvas::Canvas;
    use crate::controls::{self, ButtonStyle, CheckBoxStyle, FieldStyle, Look};
    use crate::field::Field;
    use crate::geom::Rect;
    use crate::text::Text;
    use crate::{
        chart, chip, choice, colour_picker, combobox, date_picker, dialog, find_bar, menu,
        number_field, progress, scrollbar, slider, split_pane, switch, table, tabs, theme, tooltip,
        tree,
    };
    use seeddesk_ui::ButtonState;

    #[test]
    fn style_gallery_widgets() {
        profiles(|profile| {
            let text = Text::new().expect("compiled font");
            for (name, state, focused, selected) in [
                ("idle", ButtonState::Idle, false, false),
                ("hovered", ButtonState::Hovered, false, false),
                ("pressed", ButtonState::Pressed, false, false),
                ("focused", ButtonState::Idle, true, false),
                ("disabled", ButtonState::Disabled, false, false),
                ("selected", ButtonState::Idle, false, true),
            ] {
                for widget in [
                    "button",
                    "field",
                    "text-box",
                    "checkbox",
                    "table",
                    "scrollbar",
                    "progress",
                    "switch",
                    "radio",
                    "segments",
                    "chip",
                    "slider",
                    "number-field",
                    "combobox",
                    "tabs",
                    "menu",
                    "dialog",
                    "tooltip",
                    "find-bar",
                    "colour-picker",
                    "date-picker",
                    "tree",
                    "split-pane",
                    "chart",
                    "status-line",
                    "rich-text",
                    "popover",
                    "about",
                    "file-chooser",
                ] {
                    if std::env::var_os(crate::frame_png::DIRECTORY).is_none()
                        && !matches!(
                            widget,
                            "button" | "field" | "checkbox" | "table" | "scrollbar" | "progress"
                        )
                    {
                        continue;
                    }
                    let (width, height) = if widget == "file-chooser" {
                        (1000, 700)
                    } else if widget == "about" {
                        (720, 560)
                    } else {
                        (420, 420)
                    };
                    let mut pixels = vec![0; (width * height * 4) as usize];
                    let area = Rect::new(20, 40, 380, if widget == "text-box" { 180 } else { 48 });
                    {
                        let mut canvas = Canvas::new(&mut pixels, width, height, 1);
                        canvas.fill(Rect::new(0, 0, width, height), theme::role_background());
                        match widget {
                            "button" => controls::button(
                                &mut canvas,
                                &text,
                                area,
                                "Launch",
                                &ButtonStyle::standard(if selected {
                                    Look::Primary
                                } else {
                                    Look::Plain
                                })
                                .focused(focused),
                                state,
                            ),
                            "field" | "text-box" => {
                                let mut field = if widget == "text-box" {
                                    Field::default().with_multiline()
                                } else {
                                    Field::default()
                                };
                                field.set(if widget == "text-box" {
                                    "A multiline editor\nwith wrapped text and a selection."
                                } else {
                                    "A field with text"
                                });
                                if selected {
                                    field.select_all();
                                }
                                if state == ButtonState::Disabled {
                                    controls::disabled_field_box(
                                        &mut canvas,
                                        &text,
                                        area,
                                        area.inset(8),
                                        &field,
                                        "Search",
                                    );
                                } else {
                                    controls::styled_field_box(
                                        &mut canvas,
                                        &text,
                                        area,
                                        area.inset(8),
                                        &field,
                                        focused,
                                        "Search",
                                        &FieldStyle::standard(),
                                    );
                                }
                            }
                            "checkbox" => controls::styled_check_box(
                                &mut canvas,
                                &text,
                                area,
                                "Enable notifications",
                                selected,
                                state,
                                &CheckBoxStyle::standard().focused(focused),
                            ),
                            "table" => {
                                let style = table::TableStyle::standard();
                                let columns = [
                                    table::Column::fill("Name", 150),
                                    table::Column::fixed("Size", 100, 80),
                                ];
                                let layout = table::lay_out(
                                    &text,
                                    Rect::new(20, 20, 380, 250),
                                    &columns,
                                    table::Rows::new(12),
                                    crate::scroll_view::ScrollView::new(),
                                    &style,
                                    table::Headings::Columns,
                                );
                                let pointer = table::Pointer {
                                    hovered: (state == ButtonState::Hovered)
                                        .then_some(table::Part::Heading(0)),
                                    pressed: (state == ButtonState::Pressed)
                                        .then_some(table::Part::Heading(0)),
                                    ..table::Pointer::default()
                                };
                                table::paint(
                                    &mut canvas,
                                    &text,
                                    &layout,
                                    &columns,
                                    &style,
                                    Some(table::Sorted {
                                        column: 0,
                                        ascending: true,
                                    }),
                                    pointer,
                                    |row| table::RowLook {
                                        selected: selected && row == 1,
                                        focused: focused && row == 1,
                                        hovered: state == ButtonState::Hovered && row == 1,
                                        ..table::RowLook::default()
                                    },
                                    |canvas, cell| {
                                        cell.write(
                                            canvas,
                                            &text,
                                            &style,
                                            if cell.column == 0 {
                                                "Report.txt"
                                            } else {
                                                "12 KB"
                                            },
                                            if state == ButtonState::Disabled {
                                                theme::role_text_muted()
                                            } else {
                                                theme::role_text()
                                            },
                                        )
                                    },
                                );
                            }
                            "scrollbar" => scrollbar::Scrollbar::horizontal(area, 1000, 200, 350)
                                .paint(
                                    &mut canvas,
                                    if matches!(state, ButtonState::Hovered | ButtonState::Pressed)
                                    {
                                        scrollbar::Look::standard().lit()
                                    } else {
                                        scrollbar::Look::standard()
                                    },
                                ),
                            "progress" => progress::progress_bar(
                                &mut canvas,
                                area,
                                if selected { 1.0 } else { 0.55 },
                                &progress::ProgressStyle::standard(),
                            ),
                            "switch" => switch::switch(
                                &mut canvas,
                                &text,
                                area,
                                "Enabled",
                                selected,
                                state,
                                &switch::SwitchStyle::standard().focused(focused),
                            ),
                            "radio" => choice::radio(
                                &mut canvas,
                                &text,
                                area,
                                "Choose this option",
                                selected,
                                state,
                                &choice::RadioStyle::standard().focused(focused),
                            ),
                            "segments" => choice::segmented(
                                &mut canvas,
                                &text,
                                area,
                                &["One", "Two", "Three"],
                                selected.then_some(1),
                                |_| state,
                                &choice::SegmentedStyle::standard().focused(focused),
                            ),
                            "chip" => chip::chip(
                                &mut canvas,
                                &text,
                                area,
                                &chip::Chip::new("A selected tag")
                                    .selected(selected)
                                    .removable(),
                                state,
                                state,
                                &chip::ChipStyle::standard(),
                            ),
                            "slider" => {
                                let style = slider::SliderStyle::standard();
                                slider::Slider::new(
                                    area,
                                    slider::Range::new(0.0, 100.0),
                                    55.0,
                                    &style,
                                )
                                .paint(
                                    &mut canvas,
                                    slider::Look::new(state),
                                    &style,
                                );
                            }
                            "number-field" => {
                                let style = number_field::NumberStyle::standard();
                                let number = number_field::NumberField::whole(42, 0, 100);
                                let format = number_field::Format::whole();
                                let layout =
                                    number_field::Layout::new(area, &text, &format, &style);
                                number_field::paint(
                                    &mut canvas,
                                    &text,
                                    &layout,
                                    &number,
                                    number_field::Look {
                                        enabled: state != ButtonState::Disabled,
                                        focused,
                                        hovered: (state == ButtonState::Hovered)
                                            .then_some(number_field::Part::Up),
                                        pressed: (state == ButtonState::Pressed)
                                            .then_some(number_field::Part::Up),
                                    },
                                    &style,
                                );
                            }
                            "combobox" => combobox::field(
                                &mut canvas,
                                &text,
                                area,
                                "Choose an option",
                                combobox::Look {
                                    enabled: state != ButtonState::Disabled,
                                    hovered: state == ButtonState::Hovered,
                                    pressed: state == ButtonState::Pressed,
                                    open: selected,
                                    focused,
                                },
                                &FieldStyle::standard(),
                            ),
                            "tabs" => {
                                let style = tabs::TabStyle::standard();
                                let mut tab =
                                    tabs::Tab::new("Report").state(state).chosen(selected);
                                tab.focused = focused;
                                let entries = [tab, tabs::Tab::new("Notes")];
                                let layout = tabs::lay_out(
                                    &text,
                                    area,
                                    &entries,
                                    &style,
                                    tabs::Placement::default(),
                                );
                                tabs::paint(&mut canvas, &text, &layout, &entries, &style, state);
                            }
                            "menu" => {
                                let style = menu::MenuStyle::standard();
                                let rows = [
                                    menu::Row::Item(
                                        menu::Item::new(1, "Open")
                                            .enabled(state != ButtonState::Disabled),
                                    ),
                                    menu::Row::Separator,
                                    menu::Row::Item(menu::Item::new(2, "Remove").danger(true)),
                                ];
                                let layout = menu::place(
                                    &rows,
                                    300,
                                    menu::Anchor::Point(20, 30),
                                    Rect::new(0, 0, width, height),
                                    &style,
                                );
                                menu::paint(
                                    &mut canvas,
                                    &text,
                                    &layout,
                                    &rows,
                                    (state == ButtonState::Hovered || selected).then_some(0),
                                    (state == ButtonState::Pressed).then_some(0),
                                    &style,
                                    1.0,
                                );
                            }
                            "dialog" => {
                                let style = dialog::DialogStyle::standard();
                                let buttons = [
                                    dialog::Button::plain("Cancel"),
                                    dialog::Button::primary("Save"),
                                ];
                                let spec = dialog::Spec::new(
                                    "Save changes?",
                                    "Keep your edits before closing the window.",
                                    &buttons,
                                );
                                let layout = dialog::layout(
                                    Rect::new(0, 0, width, height),
                                    &text,
                                    &spec,
                                    &style,
                                );
                                dialog::paint(&mut canvas, &text, &layout, &spec, &style, |_| {
                                    state
                                });
                            }
                            "tooltip" => tooltip::lay_out(
                                &text,
                                &tooltip::Tip::headed("Save", "Keep the changes in this document."),
                                area,
                                Rect::new(0, 0, width, height),
                                tooltip::Style::standard(),
                            )
                            .paint(&mut canvas, &text),
                            "find-bar" => {
                                let mut bar = find_bar::FindBar::new();
                                bar.open(Some("report"));
                                let layout =
                                    find_bar::lay_out(&text, Rect::new(0, 20, width, 70), &bar);
                                find_bar::paint(
                                    &mut canvas,
                                    &text,
                                    &layout,
                                    &bar,
                                    &find_bar::Style::standard(),
                                    |_| state,
                                );
                            }
                            "colour-picker" => colour_picker::paint(
                                &mut canvas,
                                colour_picker::Picker::new([40, 120, 180]),
                                Rect::new(20, 20, 180, 180),
                                Rect::new(215, 20, 24, 180),
                                theme::role_field_edge(),
                            ),
                            "date-picker" => {
                                let mut picker = date_picker::Picker::new(date_picker::Kind::Date);
                                let date = date_picker::Date::new(2026, 10, 12).unwrap();
                                picker.open(
                                    date_picker::Value {
                                        date,
                                        time: date_picker::Time::MIDNIGHT,
                                    },
                                    date,
                                );
                                let layout = picker.layout(
                                    Rect::new(20, 10, 250, 32),
                                    Rect::new(0, 0, width, height),
                                );
                                if matches!(state, ButtonState::Hovered | ButtonState::Pressed) {
                                    let x = f64::from(layout.previous.centre_x());
                                    let y = f64::from(layout.previous.centre_y());
                                    picker.hover(&layout, Some((x, y)));
                                    if state == ButtonState::Pressed {
                                        picker.press(&layout, x, y);
                                    }
                                }
                                picker.paint(&mut canvas, &text, &layout);
                            }
                            "tree" => {
                                let mut branch = tree::Node::branch(
                                    1,
                                    "Documents",
                                    vec![
                                        tree::Node::leaf(2, "Report"),
                                        tree::Node::leaf(3, "Notes"),
                                    ],
                                );
                                branch.expanded = true;
                                let mut tree = tree::Tree::new(vec![branch]).unwrap();
                                if selected {
                                    tree.select(&2);
                                }
                                let style = tree::Style::default();
                                let layout = tree.layout(Rect::new(20, 20, 380, 200), 0, &style);
                                tree.paint(
                                    &mut canvas,
                                    &text,
                                    &layout,
                                    &style,
                                    (state == ButtonState::Hovered).then_some(&2),
                                    focused,
                                );
                            }
                            "split-pane" => {
                                let pane = split_pane::SplitPane::new(
                                    "gallery",
                                    split_pane::Orientation::SideBySide,
                                    split_pane::Kept::First,
                                    || split_pane::Sizes::new(150, 50, 50),
                                );
                                let style = split_pane::SplitStyle::standard();
                                let layout = pane.layout(Rect::new(20, 20, 380, 200), 1, &style);
                                layout.paint(
                                    &mut canvas,
                                    if focused {
                                        split_pane::Look::Focused
                                    } else if state == ButtonState::Pressed {
                                        split_pane::Look::Held
                                    } else if state == ButtonState::Hovered {
                                        split_pane::Look::Hovered
                                    } else {
                                        split_pane::Look::Idle
                                    },
                                    &style,
                                );
                            }
                            "chart" => {
                                let axis = || {
                                    chart::Axis::plain(chart::axis::Span::new(0.0, 100.0), "Value")
                                };
                                let chart = chart::Chart::lay_out(
                                    Rect::new(20, 20, 380, 240),
                                    axis(),
                                    axis(),
                                    true,
                                    150,
                                    &chart::ChartStyle::standard(),
                                );
                                chart.paint(&mut canvas, &text, Some("Measured values"));
                                chart.paint_series(
                                    &mut canvas,
                                    &chart::series::Series::new(
                                        "Readings",
                                        theme::role_link(),
                                        chart::series::Look::Line {
                                            width: 2.0,
                                            dots: 5.0,
                                        },
                                        &[(5.0, 20.0), (30.0, 65.0), (55.0, 40.0), (90.0, 85.0)],
                                    ),
                                );
                                chart.paint_guide(&mut canvas, 40.0, theme::role_text());
                                if matches!(state, ButtonState::Hovered | ButtonState::Pressed) {
                                    chart.paint_crosshair(&mut canvas, 150, 120);
                                }
                            }
                            "status-line" => crate::status_line::lay_out(
                                &text,
                                area,
                                crate::status_line::Line::new(crate::status_line::Words::success(
                                    "Saved changes",
                                )),
                                &crate::status_line::Style::standard(),
                            )
                            .paint(&mut canvas, &text),
                            "rich-text" => {
                                let document = crate::rich_text::Document::from_html("<h1>A document</h1><p>Paragraphs with a <a href='https://example.invalid/'>link</a>.</p><blockquote>A quotation.</blockquote><p>More text with <b>emphasis</b>.</p>", usize::MAX);
                                let look = crate::rich_text::Look::standard();
                                let layout =
                                    crate::rich_text::Layout::wrap(&text, &document, 380, &look);
                                layout.paint(
                                    &mut canvas,
                                    &text,
                                    (20, 20),
                                    380,
                                    &look,
                                    Rect::new(20, 20, 380, 380),
                                    matches!(state, ButtonState::Hovered | ButtonState::Pressed)
                                        .then_some(0),
                                    |_| crate::rich_text::Shown::Unavailable,
                                );
                            }
                            "popover" => {
                                let style = crate::popover::PopoverStyle::standard();
                                let placed = crate::popover::place(
                                    &crate::popover::Spec::below(area, 300, 200),
                                    Rect::new(0, 0, width, height),
                                    &style,
                                );
                                crate::popover::paint(&mut canvas, &placed, &style);
                            }
                            "about" => {
                                let details = crate::about::Details {
                                    title: "SeedDesk application".into(),
                                    version: "1.0",
                                    license: "MIT",
                                    icon: None,
                                    notices: vec![crate::about::Notice {
                                        origins: vec!["A shared library".into()],
                                        text: "Copyright Example. Licensed under MIT.".into(),
                                    }],
                                };
                                let mut view = crate::about::View::new(
                                    details,
                                    if selected {
                                        crate::about::Page::Notice(0)
                                    } else {
                                        crate::about::Page::Summary
                                    },
                                    "gallery",
                                    None,
                                )
                                .unwrap();
                                view.paint(&mut canvas);
                            }
                            "file-chooser" => {
                                let scratch =
                                    crate::test_support::Directory::new("gallery-chooser");
                                scratch.write("notes.txt", "A document");
                                std::fs::File::open(scratch.join("notes.txt"))
                                    .unwrap()
                                    .set_times(std::fs::FileTimes::new().set_modified(
                                        std::time::UNIX_EPOCH
                                            + std::time::Duration::from_secs(1_700_000_000),
                                    ))
                                    .unwrap();
                                let mut browser = crate::app::App::new(
                                    Text::new().unwrap(),
                                    scratch.path.clone(),
                                    scratch.path.clone(),
                                );
                                // The displayed breadcrumb must not contain
                                // the fixture's allocated scratch-directory name.
                                browser.directory =
                                    std::path::PathBuf::from("/home/gallery/Documents");
                                if state == ButtonState::Disabled {
                                    browser.clear_selection();
                                }
                                let mut chooser = crate::chooser::Chooser::in_window(
                                    browser,
                                    if state == ButtonState::Disabled {
                                        crate::chooser::Purpose::Open
                                    } else {
                                        crate::chooser::Purpose::Save
                                    },
                                );
                                chooser.suggest("report.txt");
                                if state == ButtonState::Disabled {
                                    assert!(!chooser.confirm_enabled());
                                }
                                let confirm =
                                    chooser.lay_out(Rect::new(0, 0, width, height)).confirm;
                                if matches!(state, ButtonState::Hovered | ButtonState::Pressed) {
                                    chooser.pointer_moved(Some((
                                        confirm.centre_x(),
                                        confirm.centre_y(),
                                    )));
                                    if state == ButtonState::Pressed {
                                        chooser.press();
                                    }
                                }
                                crate::chooser::paint::frame(&mut canvas, &chooser);
                            }
                            _ => unreachable!(),
                        }
                    }
                    assert!(
                        pixels
                            .as_chunks::<4>()
                            .0
                            .iter()
                            .any(|p| p.as_slice() != &pixels[..4]),
                        "{widget} painted no control"
                    );
                    keep(
                        &format!("{widget}-{name}-{profile}"),
                        &pixels,
                        width,
                        height,
                    );
                }
            }
        });
    }
}
