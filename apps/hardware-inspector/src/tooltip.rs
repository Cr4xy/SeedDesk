//! Window-specific tooltip content and bevel styling over seeddesk_app_widgets::tooltip; positioned
//! under the pointer because reading rows span the full window width.

use seeddesk_app_drawing::widget_source;
use std::time::{Duration, Instant};

use seeddesk_app_widgets::tooltip::{self as shared, Hover, Tip, Tooltip};

use crate::app::{App, Bar, Control, Line};
use crate::geom::Rect;
use crate::report::Tone;
use crate::{help, layout};
use seeddesk_app_drawing::widget::WidgetSource;

pub const DEFINITION: WidgetSource = widget_source!(Definition);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Subject {
    Control(Control),
    Title,
    Status,
    Empty,
}

#[derive(Default)]
pub struct State {
    rest: Hover<Subject>,
    pub popup: Option<Tooltip>,
}

impl State {
    pub fn dismiss(&mut self) -> bool {
        self.popup = None;
        self.rest.dismiss()
    }

    pub fn wait(&self, now: Instant) -> Option<Duration> {
        self.rest.wait(now)
    }
}

impl App {
    pub fn rest_tooltip(&mut self, now: Instant) -> bool {
        let subject = subject(self);
        let hidden = self.tooltip.rest.pointer_over(subject, now);
        if hidden {
            self.tooltip.popup = None;
        }
        hidden
    }

    pub fn update_tooltip(&mut self, now: Instant) -> bool {
        if !self.tooltip.rest.tick(now) {
            return false;
        }
        let Some(&subject) = self.tooltip.rest.shown() else {
            return false;
        };
        let (Some(tip), Some((x, y))) = (content(self, subject), self.pointer) else {
            return false;
        };
        self.tooltip.popup = Some(popup(self, &tip, x, y));
        true
    }
}

fn subject(app: &App) -> Option<Subject> {
    if app.holding() || app.buttons.armed().is_some() {
        return None;
    }
    let (x, y) = app.pointer?;
    if let Some(control) = app.hovered() {
        return Some(Subject::Control(control));
    }
    let frame = layout::frame(app);
    let (x, y) = (f64::from(x), f64::from(y));
    if frame.title.holds(x, y) {
        Some(Subject::Title)
    } else if frame.status.holds(x, y) {
        Some(Subject::Status)
    } else if frame.detail_list.holds(x, y) && app.lines.is_empty() {
        Some(Subject::Empty)
    } else {
        None
    }
}

fn content(app: &App, subject: Subject) -> Option<Tip> {
    let (title, words) = match subject {
        // A menu's choices say what they copy on themselves.
        Subject::Control(Control::CopyChoice(_)) => return None,
        Subject::Control(control @ (Control::Gaps | Control::Refresh | Control::CopySection)) => {
            let action = match control {
                Control::Gaps => 4,
                Control::Refresh => 2,
                _ => 7,
            };
            return app.command_table()
                .get(action)
                .map(|entry| Tip::headed(entry.caption(), entry.detail.clone()));
        }
        Subject::Control(Control::Category(index) | Control::Branch(index, None, _)) => {
            let category = app.report.categories.get(index)?;
            return Some(Tip::headed(
                category.display_title().into_owned(),
                format!(
                    "{}\n\n{}\n{}",
                    help::category(category.id),
                    category.display_summary(),
                    crate::locale::text("Select this section to see its readings. When searching, the number below its name counts visible matching readings."),
                ),
            ));
        }
        Subject::Control(Control::OpenRow(index)) => {
            let category = app.report.categories.get(app.selected)?;
            let Line::Reading { group, row, .. } = app.lines.get(index)?.line else {
                return None;
            };
            let target = category.groups.get(group)?.rows.get(row)?.target?;
            let destination = app
                .report
                .position(target)
                .and_then(|pos| app.report.categories.get(pos))?;
            return Some(Tip::headed(
                destination.display_title().into_owned(),
                help::category(destination.id),
            ));
        }
        Subject::Control(Control::JumpSection(index)) => {
            let category = app.report.categories.get(index)?;
            return Some(Tip::headed(
                category.display_title().into_owned(),
                help::category(category.id),
            ));
        }
        Subject::Control(Control::Branch(category, Some(group), _)) => {
            let group = app.report.categories.get(category)?.groups.get(group)?;
            return Some(group_tip(group));
        }
        Subject::Control(Control::Line(index)) => {
            let category = app.report.categories.get(app.selected)?;
            match app.lines.get(index)?.line {
                Line::Heading { group } => {
                    let group = category.groups.get(group)?;
                    return Some(group_tip(group));
                }
                Line::Reading { group, row, .. } => {
                    let group = category.groups.get(group)?;
                    let row = group.rows.get(row)?;
                    let mut explanation = help::reading(group, row).to_owned();
                    if row.tone == Tone::Absent {
                        explanation.push_str(crate::locale::text("\n\nThe dash means no usable answer was available when the machine was read. The hardware or driver may not publish it, or this account may not be allowed to read it. It does not mean zero or a failed device."));
                    }
                    return Some(Tip::headed(row.display_label().into_owned(), explanation));
                }
                Line::Gap => return None,
            }
        }
        Subject::Control(Control::Search) => (crate::locale::text("Search every reading"), crate::locale::text("Filter labels and values across all sections as you type, ignoring letter case. A matching device heading or identifier includes its whole panel. Select a section in the sidebar to view its matches.")),
        Subject::Control(Control::ClearSearch) => (crate::locale::text("Clear search"), crate::locale::text("Remove the search text and show all readings in the selected section again. The Show gaps or Hide gaps setting still applies.")),
        Subject::Control(Control::Scrollbar(Bar::Sidebar)) => (crate::locale::text("Section scrollbar"), crate::locale::text("Drag or click this track to move through the hardware sections. The thumb shows which part of the list is visible. You can also use the mouse wheel over the sidebar or select sections with the up and down arrow keys.")),
        Subject::Control(Control::Scrollbar(Bar::Detail)) => (crate::locale::text("Readings scrollbar"), crate::locale::text("Drag or click this track to move through this section's readings. The thumb shows the visible share of the page. The mouse wheel, Page Up, Page Down, Home and End also move through the readings when the search box does not have keyboard focus.")),
        Subject::Title => {
            let category = app.report.categories.get(app.selected)?;
            return Some(Tip::headed(
                category.display_title().into_owned(),
                help::category(category.id),
            ));
        }
        Subject::Status => (crate::locale::text("Reading counts and shortcuts"), crate::locale::text("The status line normally counts all sections and readings in the report, with the time of the last read. During a search it shows the visible match count and how many readings are shown on this page. A reading is one label and value, so one physical device can contribute many readings and appear in several sections. Without a search, the hint at the right explains typing to search and refreshing.")),
        Subject::Empty => (crate::locale::text("No visible readings"), crate::locale::text("This section has no readings that pass the current search and gap setting, or the machine published no readable information. Clear the search, show gaps, or use Read again after connecting a device.")),
    };
    let table = app.command_table();
    let actions: &[u32] = match subject {
        Subject::Control(Control::Search) => &[1, 3, 5],
        Subject::Control(Control::ClearSearch) => &[3],
        Subject::Control(Control::Gaps) => &[4],
        Subject::Control(Control::Refresh) | Subject::Status => &[2],
        _ => &[],
    };
    let captions: Vec<_> = actions
        .iter()
        .filter_map(|action| table.get(*action).map(|entry| entry.caption()))
        .collect();
    let words = if captions.is_empty() {
        words.to_owned()
    } else {
        format!("{words}\n\n{}", captions.join("\n"))
    };
    Some(Tip::headed(title, words))
}

fn group_tip(group: &crate::report::Group) -> Tip {
    let mut explanation = help::group(group).to_owned();
    if let Some(note) = &group.note {
        explanation.push_str(&crate::locale::message("\n\nThe identifier beside the heading is {note}. It distinguishes this device or connection from other entries.", &[("note", &(note).to_string())]));
    }
    Tip::headed(group.display_title().into_owned(), explanation)
}

fn popup(app: &App, tip: &Tip, x: i32, y: i32) -> Tooltip {
    shared::lay_out(
        &app.text,
        tip,
        shared::under_pointer(x, y),
        Rect::new(0, 0, app.width, app.height),
        shared::Style::bevelled(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{tests::app, Key};
    use crate::text::wrap;
    use crate::theme;
    use seeddesk_app_widgets::scroll_view::Wheel;
    use shared::DELAY;

    #[test]
    fn long_processor_summary_remains_complete_in_live_category_help() {
        use seeddesk_app_services::regional::{self, Language, Preferences};
        let (mut app, _scratch) = app("tooltip-long-processor");
        let name = "Opaque Memory 東京".repeat(400);
        let info = crate::probe::cpu::CpuInfo::parse(&format!(
            "processor: 0\nmodel name: {name}\n\nprocessor: 1\nmodel name: {name}\n"
        ));
        let category = crate::probe::cpu::category(&app.machine, &info);
        let raw = category.summary.clone();
        app.report.categories[0] = category;
        for (language, heading, instruction) in [
            (
                Language::English,
                "Processor",
                "Select this section to see its readings.",
            ),
            (
                Language::German,
                "Prozessor",
                "Wählen Sie diesen Bereich, um seine Werte anzuzeigen.",
            ),
            (
                Language::English,
                "Processor",
                "Select this section to see its readings.",
            ),
        ] {
            let preferences = Preferences {
                language,
                language_selected: true,
                ..Preferences::default()
            };
            regional::with_preferences(&preferences, || {
                app.appearance_changed();
                let tip = content(&app, Subject::Control(Control::Category(0))).unwrap();
                assert_eq!(tip.heading.as_deref(), Some(heading));
                assert!(tip.words.contains(&name));
                assert!(tip.words.contains(instruction));
                assert!(tip.words.len() > 4096);
                assert_eq!(app.report.categories[0].summary.as_bytes(), raw.as_bytes());
                let shown = popup(&app, &tip, 10, 10);
                assert_eq!(shown.area.intersect(layout::frame(&app).window), shown.area);
            });
        }
    }

    fn hover(app: &mut App, area: Rect, now: Instant) {
        app.pointer_left();
        app.pointer_moved_at(f64::from(area.x + 2), f64::from(area.centre_y()), now);
    }

    fn said(app: &App) -> Tip {
        content(app, subject(app).expect("something with help")).expect("help")
    }

    #[test]
    fn resting_opens_once_and_input_cancels_pending_and_visible_help() {
        let (mut app, _scratch) = app("tooltip-lifecycle");
        let area = layout::frame(&app).refresh;
        let now = Instant::now();
        hover(&mut app, area, now);
        assert_eq!(app.tooltip.wait(now), Some(DELAY));
        assert!(!app.update_tooltip(now + DELAY - Duration::from_millis(1)));
        assert!(app.update_tooltip(now + DELAY));
        let popup = app.tooltip.popup.as_ref().unwrap();
        assert_eq!(popup.heading.as_deref(), Some("Read again (F5)"));
        assert_eq!(app.tooltip.wait(now + DELAY), None);
        assert!(!app.update_tooltip(now + DELAY * 2));
        assert!(!app.pointer_moved_at(
            f64::from(area.x + 3),
            f64::from(area.centre_y()),
            now + DELAY * 2
        ));
        assert!(app.tooltip.popup.is_some());
        let search = layout::frame(&app).search.area;
        assert!(app.pointer_moved_at(
            f64::from(search.x + 3),
            f64::from(search.centre_y()),
            now + DELAY * 2
        ));
        assert!(app.tooltip.popup.is_none());
        assert!(
            app.update_tooltip(now + DELAY * 3),
            "the next rest is timed anew"
        );
        assert!(app.pointer_left());
        assert!(!app.update_tooltip(now + DELAY * 3));
        for cancel in 0..6 {
            let area = layout::frame(&app).refresh;
            hover(&mut app, area, now);
            assert!(app.update_tooltip(now + DELAY));
            match cancel {
                0 => {
                    assert!(app.key(Key::Escape, Default::default(), None));
                }
                1 => {
                    app.wheel(Wheel::notches(1));
                }
                2 => {
                    app.press();
                    app.release();
                }
                3 => {
                    app.resized(800, 500);
                }
                4 => {
                    app.refresh();
                }
                _ => {
                    app.appearance_changed();
                }
            }
            assert!(app.tooltip.popup.is_none(), "cancel {cancel}");
            assert!(app.tooltip.wait(now).is_none());
        }
        hover(&mut app, area, now);
        app.wheel(Wheel::notches(1));
        assert!(!app.update_tooltip(now + DELAY));
    }

    #[test]
    fn a_press_the_search_box_takes_puts_its_help_away_for_good() {
        use seeddesk_app_widgets::field_input::{Clipboard, Input};
        let (mut app, _scratch) = app("tooltip-search-press");
        let search = layout::frame(&app).search.text;
        let now = Instant::now();
        hover(&mut app, search, now);
        assert!(app.update_tooltip(now + DELAY));
        assert_eq!(
            app.tooltip.popup.as_ref().unwrap().heading.as_deref(),
            Some("Search every reading")
        );
        // The window hands a press to its text fields before anything else,
        // and the app never sees one they take.
        let mut input = Input::new(Clipboard::default());
        let (x, y) = (f64::from(search.x + 2), f64::from(search.centre_y()));
        assert!(input.press(&mut app, x, y, false), "the field takes it");
        assert!(app.tooltip.popup.is_none());
        assert!(
            app.tooltip.wait(now + DELAY).is_none(),
            "nor is the help on its way back while the press drags out a selection"
        );
        assert!(!app.update_tooltip(now + DELAY * 3));
    }

    #[test]
    fn every_fixture_reading_and_both_halves_have_specific_help_after_scrolling() {
        let (mut app, scratch) = app("tooltip-coverage");
        let style = shared::Style::bevelled();
        for (node, processors, distances) in [(0, "0-1", "10 20"), (1, "2-3", "20 10")] {
            let path = format!("sys/devices/system/node/node{node}");
            scratch.write(&format!("{path}/cpulist"), processors);
            scratch.write(&format!("{path}/distance"), distances);
            scratch.write(
                &format!("{path}/meminfo"),
                &format!("Node {node} MemTotal: 4194304 kB\nNode {node} MemFree: 1048576 kB\n"),
            );
        }
        app.refresh();
        app.resized(theme::MINIMUM_WIDTH as i32, theme::MINIMUM_HEIGHT as i32);
        for selected in 0..app.report.categories.len() {
            app.select(selected);
            let category = &app.report.categories[selected];
            assert_ne!(
                help::category(category.id),
                help::UNKNOWN,
                "{}",
                category.id
            );
            for group in &category.groups {
                assert_ne!(help::group(group), help::UNKNOWN, "{}", group.title);
                for row in &group.rows {
                    assert_ne!(
                        help::reading(group, row),
                        help::UNKNOWN,
                        "{} / {}",
                        group.title,
                        row.label
                    );
                }
            }
            for index in 0..app.lines.len() {
                let Line::Reading { group, row, .. } = app.lines[index].line else {
                    continue;
                };
                let reading = &app.report.categories[selected].groups[group].rows[row];
                let label = reading.label.clone();
                let absent = reading.tone == Tone::Absent;
                let top = usize::try_from(app.lines[index].top).unwrap_or(0);
                let extent = app.detail_extent();
                app.detail_scroll.set(top, extent);
                let frame = layout::frame(&app);
                let area = layout::line_row(&frame, &app, index);
                let (name, value) = layout::reading(area);
                for half in [name, value] {
                    app.move_to(half.x + 1, half.centre_y());
                    let tip = said(&app);
                    assert_eq!(tip.heading.as_deref(), Some(label.as_str()));
                    assert!(!tip
                        .words
                        .contains("This is a snapshot. Use Read again (F5) to update it."));
                    assert_eq!(tip.words.contains("The dash means"), absent);
                    let popup = popup(&app, &tip, half.x, half.y);
                    let room = popup.area.width - style.padding * 2;
                    for line in &popup.lines {
                        assert!(
                            app.text.measure(line, style.size) <= room,
                            "complete explanation should fit: {label}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn explanations_wrap_inside_small_windows_and_inspection_sees_the_overlay() {
        let (mut app, _scratch) = app("tooltip-bounds");
        app.resized(theme::MINIMUM_WIDTH as i32, theme::MINIMUM_HEIGHT as i32);
        let words = format!("{}\n\n{}", help::sensor("temp").text(), "測".repeat(100));
        let style = shared::Style::bevelled();
        for scale in [1, 2] {
            app.text.set_scale(scale);
            for (x, y) in [(0, 0), (599, 0), (0, 379), (599, 379)] {
                let popup = popup(&app, &Tip::headed("Temperature", words.as_str()), x, y);
                assert_eq!(popup.area.intersect(layout::frame(&app).window), popup.area);
                assert!(popup.lines.len() > 1);
                // The last line of help that ran out of window is shortened
                // with an ellipsis when it is drawn.
                for line in &popup.lines[..popup.lines.len() - 1] {
                    assert!(
                        app.text.measure(line, style.size) <= popup.area.width - style.padding * 2
                    );
                }
                let area = popup.area;
                app.tooltip.popup = Some(popup);
                let nodes =
                    crate::inspect::payload(&app, f64::from(area.x + 2), f64::from(area.y + 2))
                        .unwrap()
                        .nodes;
                assert_eq!(nodes.last().unwrap().role, "tooltip");
                assert!(!nodes.last().unwrap().interactive);
            }
        }
        let lines = wrap(&app.text, "alpha beta\n\nγδ", 40, theme::text_size());
        assert_eq!(lines.concat(), "alpha betaγδ");
    }

    #[test]
    fn toolbar_sidebar_headings_status_and_empty_results_explain_themselves() {
        let (mut app, _scratch) = app("tooltip-controls");
        let frame = layout::frame(&app);
        let now = Instant::now();
        for area in [
            frame.title,
            frame.search.area,
            frame.gaps,
            frame.refresh,
            frame.status,
            layout::category_row(&frame, &app, 0),
            layout::line_row(&frame, &app, 0),
        ] {
            hover(&mut app, area, now);
            assert!(app.update_tooltip(now + DELAY), "{area:?}");
        }
        app.search_for("no-such-device-xyz");
        let clear = layout::frame(&app).search.clear.expect("a cross");
        for area in [clear, layout::frame(&app).detail_list] {
            hover(&mut app, area, now);
            assert!(app.update_tooltip(now + DELAY));
        }
        app.search.clear();
        app.rebuild();
        app.select_id("processor");
        let frame = layout::frame(&app);
        hover(&mut app, frame.detail_bar.track, now);
        assert!(app.update_tooltip(now + DELAY));
        app.press();
        app.move_to(frame.detail_bar.track.x + 1, frame.detail_bar.track.y + 20);
        assert!(
            !app.update_tooltip(now + DELAY * 2),
            "no tooltip during a drag"
        );
        app.release();
    }

    #[test]
    fn sidebar_disclosures_and_device_groups_keep_their_help() {
        let (mut app, _scratch) = app("tooltip-tree");
        let index = app.report.position("processor").unwrap();
        app.select(index);
        let root_help =
            content(&app, Subject::Control(Control::Branch(index, None, true))).unwrap();
        assert_eq!(
            root_help.heading.as_deref(),
            Some(app.report.categories[index].title.as_str())
        );
        app.focus = crate::app::Focus::Sidebar;
        app.plain_key(Key::Right);
        let group_help = content(
            &app,
            Subject::Control(Control::Branch(index, Some(0), false)),
        )
        .unwrap();
        assert_eq!(
            group_help.heading.as_deref(),
            Some(app.report.categories[index].groups[0].title.as_str())
        );
        assert!(group_help
            .words
            .contains(help::group(&app.report.categories[index].groups[0])));
    }
}
