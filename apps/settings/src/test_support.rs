//! Shared test helpers for the `settings` binary crate's pages and shell tests.

use seeddesk_app_drawing::canvas::Canvas;
use seeddesk_app_drawing::text::Text;
use seeddesk_app_window::shell::{self as window_shell, test::TestWindow, CursorShape, Desk};
use seeddesk_control_ui::{form, Model};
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
