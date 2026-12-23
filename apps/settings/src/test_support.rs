//! Shared test helpers for the `settings` binary crate's pages and shell tests.

use seeddesk_app_drawing::canvas::Canvas;
use seeddesk_app_drawing::text::Text;
use seeddesk_app_window::shell::{self as window_shell, test::TestWindow, CursorShape, Desk};
use seeddesk_control_ui::{form, Model, View};
use seeddesk_settings_ui::test_support::{form_helpers, Frame};

use crate::page::{Page, PageId};
use crate::shell::Shell;
use crate::{pages, Settings, TITLE};

#[track_caller]
pub(crate) fn open_settings_window(
    width: i32,
    height: i32,
    configure: impl FnOnce(&mut Shell, &mut Desk<Settings>),
) -> TestWindow<Settings> {
    TestWindow::open(
        seeddesk_app_ui::this_application!(),
        window_shell::Window::new(TITLE, width, height),
        |desk, first| {
            let mut shell = Shell::new(Text::new().expect("compiled-in font"));
            configure(&mut shell, desk);
            Settings {
                window: first,
                environment: pages::Environment {
                    theme_review: Default::default(),
                    workers: seeddesk_app_storage::owned_work::RunWorkers::default(),
                    loop_handle: desk.handle().clone(),
                    picture: None,
                },
                shell,
                page_pixels: Vec::new(),
                cursor: CursorShape::Default,
                configured: true,
                asked: None,
            }
        },
    )
}

#[track_caller]
pub(crate) fn open_page_window(
    width: i32,
    height: i32,
    id: PageId,
    page: Box<dyn Page>,
    select_in_shell: bool,
) -> TestWindow<Settings> {
    open_settings_window(width, height, |shell, _| {
        shell.install_page(id, page);
        if select_in_shell {
            shell.selected = id;
            let _ = shell.tree.select(&crate::shell::Navigation::Page(id));
        }
    })
}

#[track_caller]
pub(crate) fn page_mut<P: Page + 'static>(window: &mut TestWindow<Settings>, id: PageId) -> &mut P {
    window
        .app_mut()
        .shell
        .page_mut::<P>(id)
        .unwrap_or_else(|| panic!("page {id:?} is installed"))
}

pub(crate) fn keep_rendered(
    width: i32,
    height: i32,
    scale: i32,
    draw: impl FnOnce(&mut Canvas<'_>),
) -> Frame {
    Frame::render(width, height, scale, draw).with_keep(seeddesk_app_media::frame_png::keep)
}

#[track_caller]
pub(crate) fn keep_form(
    title: &str,
    model: Box<dyn Model>,
    width: i32,
    height: i32,
) -> (form::App, Frame) {
    let (app, frame) = form_helpers::render_form(title, model, width, height);
    frame.keep(seeddesk_app_media::frame_png::keep);
    (app, frame)
}

/// Draws a page's form as it stands at the window's opening size, on a very large window and at the
/// smallest, with ordinary and 125% text and in high contrast, and checks that its rows and boxes
/// keep inside the column beside the scrollbar everywhere.
#[track_caller]
pub(crate) fn keep_form_at_every_size(view: &View) {
    use seeddesk_ui::appearance::{self, Preferences, Snapshot, TextSize};
    let _reset = seeddesk_settings_ui::test_support::AppearanceGuard::reset_to_default();
    for (percent, high_contrast) in [(100, false), (125, false), (100, true)] {
        appearance::adopt(Snapshot {
            preferences: Preferences {
                text_size: TextSize::from_percent(percent),
                high_contrast,
                ..Preferences::default()
            },
            ..Snapshot::default()
        });
        for (width, height) in [(1000, 740), (2600, 1400), (440, 400)] {
            let model = Box::new(form_helpers::FrozenView(view.clone()));
            let (mut app, _) = keep_form(&view.title, model, width, height);
            let extent = app.extent();
            let mut seen = std::collections::BTreeSet::new();
            for offset in (0..=extent.furthest())
                .step_by(extent.viewport / 2)
                .chain([extent.furthest()])
            {
                app.scroll.set(offset, extent);
                let (column, bar) = (app.content_viewport(), app.scrollbar());
                assert!(column.right() < bar.track.x && bar.track.right() <= width);
                for (index, rect) in app.layout() {
                    let row = &app.view.rows[index];
                    let what = format!("{} at {width}x{height}, {percent}%", row.id);
                    assert!(
                        rect.x >= column.x && rect.right() <= column.right(),
                        "{what}"
                    );
                    seen.insert(index);
                }
            }
            assert_eq!(seen.len(), view.rows.len(), "every row can be scrolled to");
            Frame::render(width, height, 1, |canvas| {
                seeddesk_control_ui::paint::frame(canvas, &app);
            })
            .keep(seeddesk_app_media::frame_png::keep);
        }
    }
}

/// The headings of a page in order, with how deep a screen reader's outline places them.
pub(crate) fn outline(view: &View) -> Vec<(String, &'static str)> {
    let model = Box::new(form_helpers::FrozenView(view.clone()));
    let (app, _) = form_helpers::render_form(&view.title, model, 900, 700);
    (0..view.rows.len())
        .filter(|index| view.rows[*index].kind.is_heading())
        .map(|index| (view.rows[index].label.clone(), app.role(index)))
        .collect()
}

macro_rules! stub_page_methods {
    (
        $(keyboard_focus: $kf:expr,)?
    ) => {
        fn resized(&mut self, _: i32, _: i32) {}
        fn set_scale(&mut self, _: i32) {}
        fn poll(
            &mut self,
            _: Option<&mut seeddesk_app_widgets::field_input::Input>,
            _: std::time::Instant,
        ) -> bool {
            false
        }
        fn paint(&mut self, _: &mut seeddesk_app_drawing::canvas::Canvas) {}
        fn key(
            &mut self,
            _: &mut seeddesk_app_widgets::field_input::Input,
            _: &smithay_client_toolkit::seat::keyboard::KeyEvent,
            _: smithay_client_toolkit::seat::keyboard::Modifiers,
        ) -> bool {
            false
        }
        fn keyboard_focus(
            &mut self,
            _input: &mut seeddesk_app_widgets::field_input::Input,
            _focused: bool,
        ) -> bool {
            $( return ($kf)(self, _input, _focused); )?
            #[allow(unreachable_code)]
            false
        }
        fn pointer(
            &mut self,
            _: &mut seeddesk_app_widgets::field_input::Input,
            _: &smithay_client_toolkit::seat::pointer::PointerEventKind,
            _: (f64, f64),
            _: smithay_client_toolkit::seat::keyboard::Modifiers,
        ) -> bool {
            false
        }
        fn hovered_button_state(&mut self) -> Option<seeddesk_ui::ButtonState> {
            None
        }
        fn inspect(&mut self, _: f64, _: f64) -> Option<serde_json::Value> {
            None
        }
        fn inventory(&mut self, _: u32) -> Option<serde_json::Value> {
            None
        }
        fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
            self
        }
    };
}
pub(crate) use stub_page_methods;
