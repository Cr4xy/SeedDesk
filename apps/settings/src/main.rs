//! Pages open lazily on first display so startup does not wake every backend service (sound server,
//! NetworkManager, BlueZ, CUPS, Secret Service).
//! With --seeddesk-background, the same binary runs headless to keep network warnings on the
//! desktop's list for the session.
#![forbid(unsafe_code)]

mod activation;
use seeddesk_app_obex as obex;
use seeddesk_settings_ui::form;
use seeddesk_settings_ui::localization;
mod page;
mod pages;
use seeddesk_settings_ui::service_locale;
mod shell;
use seeddesk_settings_ui::tabbed;
use seeddesk_settings_ui::theme;
use seeddesk_settings_ui::wake;

use std::time::{Duration, Instant};

use seeddesk_app_drawing::canvas::Canvas;
use seeddesk_app_drawing::shown_text;
use seeddesk_app_drawing::text::Text;
use seeddesk_app_ui::inventory::InventoryAnswer;
use seeddesk_app_widgets::split_pane;
use seeddesk_app_window::shell::{
    self as window_shell, calloop, Application, CursorShape, Desk, Frame, Key, Modifiers, NoFields,
    PointerEvent, WindowId,
};

use crate::page::{Page, PageId};
use crate::shell::{layout, paint, Shell};

const TITLE: &str = "Settings";

/// Settings' own directory in the session's state directory: where the
/// background half takes its lock, and where the window writes down where
/// its dividers were left.
pub const STATE_DIRECTORY: &str = "seeddesk-settings";
const INITIAL_WIDTH: i32 = 1280;
const INITIAL_HEIGHT: i32 = 800;

fn main() {
    if let Some(code) = obex::helper_mode() {
        std::process::exit(code);
    }
    // The background half runs before the private bus below: it talks to the
    // system bus only, and a half that replaced itself would be one SeedDesk
    // no longer keeps.
    let startup = window_shell::Arguments::new("settings")
        .path()
        .background(pages::background)
        .start();
    // The one argument a window takes is a picture to make the desktop's
    // background, which File Explorer's **Set as desktop background** and
    // **Open with...** hand over.
    let picture = match startup
        .path
        .map(|path| path.into_os_string().into_string())
        .transpose()
    {
        Ok(picture) => picture,
        Err(_) => {
            eprintln!("The image path cannot be read as Unicode. Rename or copy it to a path containing Unicode text, then choose it again.");
            std::process::exit(2);
        }
    };
    // Repository apps launch without a session bus, which the keyrings page needs;
    // private_bus::enter either replaces the process or is a no-op.
    // Failures are logged rather than fatal because the keyrings page reports the same error
    // itself.
    if let Err(reason) = seeddesk_app_services::private_bus::enter("Settings") {
        eprintln!("settings: {reason}");
    }
    window_shell::finish("settings", run(picture));
}

fn run(picture: Option<String>) -> Result<(), Box<dyn std::error::Error>> {
    let (minimum_width, minimum_height) = layout::minimum_window();
    let window =
        window_shell::Window::new(localization::text(TITLE), INITIAL_WIDTH, INITIAL_HEIGHT)
            .minimum(minimum_width, minimum_height);
    let workers = seeddesk_app_storage::owned_work::RunWorkers::default();
    let result = window_shell::run(
        seeddesk_app_ui::this_application!(),
        window,
        |desk, first| {
            let text = Text::new()?;
            let (bell, rung) = calloop::ping::make_ping()?;
            desk.handle()
                .insert_source(rung, |(), (), _| {})
                .map_err(|error| error.error)?;
            wake::install(bell);

            let (asks, asked) = calloop::channel::channel();
            desk.handle()
                .insert_source(
                    asked,
                    |event, (), window: &mut window_shell::Shell<Settings>| {
                        if let calloop::channel::Event::Msg(ask) = event {
                            window.app.show(&mut window.desk, ask);
                        }
                    },
                )
                .map_err(|error| error.error)?;
            if let Err(error) = activation::start(&asks) {
                eprintln!("settings: this window cannot be told which page to show: {error}");
            }

            let mut shell = Shell::new(text);
            if let Some(memory) = split_pane::Memory::of_session(STATE_DIRECTORY) {
                shell.remember_in(memory);
            }

            Ok(Settings {
                window: first,
                environment: pages::Environment {
                    theme_review: Default::default(),
                    workers: workers.clone(),
                    loop_handle: desk.handle().clone(),
                    picture,
                },
                shell,
                page_pixels: Vec::new(),
                cursor: CursorShape::Default,
                configured: false,
                asked: None,
            })
        },
    );
    workers.finish();
    result
}

pub struct Settings {
    window: WindowId,
    environment: pages::Environment,
    shell: Shell,
    /// The open page's own frame, kept between frames so it is allocated once.
    page_pixels: Vec<u8>,
    /// Cached pointer cursor shape (divider resize or hovered control).
    /// Querying the page requires &mut (e.g., the sound page settles hover state on read), so this
    /// is refreshed once per pointer event rather than per cursor query.
    cursor: CursorShape,
    /// Whether the compositor has said how large the window is, which is
    /// when the first page is opened.
    configured: bool,
    /// What the desktop asked to be shown before the window knew its size,
    /// which is shown as the window's first page once it does.
    asked: Option<activation::Show>,
}

impl Settings {
    /// Never send an activation to a decision while a different page's
    /// pixels still occupy the window, even between events of one turn.
    fn decision_matches_frame(&self, desk: &Desk<Self>) -> bool {
        self.shell.decision() == desk.submitted_host_card(self.window)
    }

    fn permission_form(&mut self) -> Option<&mut seeddesk_control_ui::form::App> {
        if self.shell.decision() != Some(PageId::AssetRepositories as u32) {
            return None;
        }
        self.shell
            .page_mut::<form::FormPage>(PageId::AssetRepositories)
            .map(form::FormPage::controls)
    }

    fn check_grant_press(&mut self, desk: &mut Desk<Self>) {
        let window = self.window;
        let Some(form) = self.permission_form() else {
            return;
        };
        if let Err(reason) = form.ask_personal_press(|| desk.ask_press_origin(window)) {
            let message = match reason {
                window_shell::PressUnasked::NotAPress => "repository.permissions.personal",
                window_shell::PressUnasked::Unoffered(_) => "repository.permissions.unverified",
            };
            form.show_press_refusal(service_locale::text(message));
        }
    }

    /// One opened page as its own type, for a callback the page put on the
    /// event loop. Redraws the window when that page is the one shown and
    /// `change` says it changed.
    pub fn with_page<T: Page>(
        window: &mut window_shell::Shell<Self>,
        id: PageId,
        change: impl FnOnce(&mut T) -> bool,
    ) {
        let window_shell::Shell { app, desk } = window;
        let shown = app.shell.selected == id;
        if let Some(page) = app.shell.page_mut::<T>(id) {
            let _appearance = id.protected_appearance();
            if change(page) && shown {
                desk.redraw(app.window);
            }
        }
        if app.shell.poll_close(desk.fields()) {
            desk.redraw(app.window);
        }
        match app.shell.take_close(desk.fields()) {
            shell::CloseOutcome::Idle => {}
            shell::CloseOutcome::Ready => desk.close(app.window),
            shell::CloseOutcome::Changed => desk.redraw(app.window),
        }
        app.finish_navigation(desk);
    }

    /// A theme's review stays at the top of the Asset Repositories page until the person leaves it.
    fn end_theme_review(&mut self) {
        if self.shell.selected != PageId::AssetRepositories {
            drop(self.environment.theme_review.update(Option::take));
        }
    }

    fn finish_navigation(&mut self, desk: &mut Desk<Self>) {
        self.end_theme_review();
        let mut destination = self.shell.take_navigation();
        if destination.is_none() && self.shell.selected == PageId::Appearance {
            if let Some(reference) = self
                .shell
                .page_mut::<pages::appearance::AppearancePage>(PageId::Appearance)
                .and_then(pages::appearance::AppearancePage::take_theme_review)
            {
                self.environment
                    .theme_review
                    .update(|hint| *hint = Some(reference));
                destination = Some(PageId::AssetRepositories);
            }
        }
        if let Some(id) = destination {
            let environment = &mut self.environment;
            let mut open = |id| pages::open(id, environment);
            self.shell.complete_navigation(id, desk.fields(), &mut open);
            if id == PageId::AssetRepositories && self.environment.theme_review.lock().is_some() {
                if let Some(form) = self.permission_form() {
                    form.scroll_to_start();
                    form.appearance_changed();
                }
            }
            desk.redraw(self.window);
        }
    }
    fn show(&mut self, desk: &mut Desk<Self>, ask: activation::Show) {
        if !self.configured {
            self.asked = Some(ask);
            return;
        }
        let environment = &mut self.environment;
        let mut open = |id| pages::open(id, environment);
        if self.shell.show(&ask, desk.fields(), &mut open) {
            desk.redraw(self.window);
        }
    }
}

impl Application for Settings {
    fn observe_pointer_assistance(&mut self, _: WindowId, enabled: bool) {
        let _appearance = self.shell.decision_appearance();
        self.shell.observe_pointer_assistance(enabled);
    }
    fn pointer_target(
        &self,
        _: WindowId,
        x: f64,
        y: f64,
    ) -> Option<seeddesk_ui::accessibility::pointer::PointerTarget> {
        let _appearance = self.shell.decision_appearance();
        self.shell.pointer_target(x, y)
    }
    fn assist_pointer(
        &mut self,
        desk: &mut Desk<Self>,
        _: WindowId,
        _: Option<&seeddesk_ui::accessibility::pointer::PointerTarget>,
        target: &seeddesk_ui::accessibility::pointer::PointerTarget,
        operation: seeddesk_ui::accessibility::pointer::PointerOperation,
        position: (f64, f64),
    ) -> bool {
        let _appearance = self.shell.decision_appearance();
        self.decision_matches_frame(desk) && self.shell.assist_pointer(target, operation, position)
    }

    fn focus_geometry(
        &self,
        _: WindowId,
    ) -> Option<seeddesk_ui::accessibility::geometry::FocusGeometry> {
        let _appearance = self.shell.decision_appearance();
        self.shell.focus_geometry()
    }

    fn commands(&self, _: WindowId) -> seeddesk_app_widgets::commands::Table<u32> {
        self.shell.command_table()
    }
    fn command(&mut self, desk: &mut Desk<Self>, _: WindowId, action: u32) -> bool {
        if !self.decision_matches_frame(desk) {
            return false;
        }
        let environment = &mut self.environment;
        let mut open = |id| pages::open(id, environment);
        self.shell
            .run_table_command(desk.fields(), &mut open, action)
    }
    fn about(&self) -> Option<seeddesk_app_window::about::Info> {
        Some(seeddesk_app_window::app_about!("icon.png"))
    }

    type Fields<'a> = NoFields;

    // The one text input is lent to the search field or to the page that has
    // the keyboard, by this app's own shell, as each key, press and poll
    // arrives.
    const ROUTES_ITS_OWN_FIELDS: bool = true;

    fn host_card(&self, window: WindowId) -> Option<u32> {
        self.shell.decision().filter(|_| window == self.window)
    }

    fn fields(&mut self, _: WindowId) -> NoFields {
        NoFields
    }

    fn paint(&mut self, _: WindowId, frame: &mut Frame<'_>) {
        let _appearance = self.shell.decision_appearance();
        // Repaints the whole frame rather than tracking dirty regions, as full redraws are cheaper
        // than damage bookkeeping.
        // The active page paints into an exact-sized canvas composited beside the sidebar.
        let scale = frame.scale();
        let width = frame.width();
        let area = layout::page(&self.shell);
        let page_width = area.width * scale;
        let page_height = area.height * scale;
        let page_bytes = usize::try_from(page_width * page_height * 4).unwrap_or(0);
        // The sidebar and heading come first, so the window's record of its text reads from them
        // on to the page, and the question over both comes last.
        paint::frame(&mut frame.canvas(), &self.shell);
        if let Some(page) = self.shell.current() {
            // Keeps what the last frame left: the clear below writes every pixel.
            self.page_pixels.resize(page_bytes, 0);
            let mut canvas = Canvas::new(&mut self.page_pixels, page_width, page_height, scale);
            canvas.clear(theme::role_background());
            {
                let _in_window = shown_text::translated(area.x, area.y);
                page.paint(&mut canvas);
            }
            paint::blit(
                frame.pixels(),
                width,
                &self.page_pixels,
                page_width,
                page_height,
                (area.x * scale, area.y * scale),
            );
        }
        // The divider beside the sidebar goes over both: the band that lights
        // it while it is used reaches over the page's edge.
        paint::divider(&mut frame.canvas(), &self.shell);
        self.shell.paint_question(&mut frame.canvas());
    }

    fn resized(&mut self, desk: &mut Desk<Self>, _: WindowId, width: i32, height: i32) {
        self.shell.resized(width, height);
        if self.configured {
            return;
        }
        // Defers opening the first page until configure so its initial layout uses the real window
        // size and any activation request queued beforehand.
        // A startup picture overrides queued activation because only the Appearance page takes it.
        let asked = self
            .asked
            .take()
            .filter(|_| self.environment.picture.is_none());
        let environment = &mut self.environment;
        let mut open = |id| pages::open(id, environment);
        let input = desk.fields();
        let shown = asked.is_some_and(|ask| self.shell.show(&ask, input, &mut open));
        if !shown {
            self.shell.ensure_open(input, &mut open);
        }
        self.configured = true;
    }

    fn scale_changed(&mut self, _: &mut Desk<Self>, _: WindowId, scale: i32) {
        self.shell.set_scale(scale);
    }

    fn appearance_changed(&mut self, desk: &mut Desk<Self>, layout_changed: bool) {
        desk.set_title(self.window, localization::text(TITLE));
        if layout_changed {
            self.shell.appearance_changed();
            // The smallest the window may be grows with the text.
            let (width, height) = layout::minimum_window();
            desk.set_minimum(self.window, width, height);
        }
    }

    fn key_before_commands(&mut self, desk: &mut Desk<Self>, _: WindowId, key: &Key<'_>) -> bool {
        if !self.decision_matches_frame(desk) {
            return true;
        }
        let _appearance = self.shell.decision_appearance();
        self.shell.modifiers = key.seat;
        self.shell.key_before_commands(desk.fields(), key)
    }

    fn key(&mut self, desk: &mut Desk<Self>, _: WindowId, key: &Key<'_>) -> bool {
        if !self.decision_matches_frame(desk) {
            return true;
        }
        self.shell.modifiers = key.seat;
        let environment = &mut self.environment;
        let mut open = |id| pages::open(id, environment);
        let changed = self
            .shell
            .key(desk.fields(), key.event, key.seat, key.repeat, &mut open);
        self.check_grant_press(desk);
        changed
    }

    fn press_origin(
        &mut self,
        desk: &mut Desk<Self>,
        window: WindowId,
        press: window_shell::PressId,
        persons: bool,
    ) {
        if window != self.window || !self.decision_matches_frame(desk) {
            return;
        }
        let _appearance = self.shell.decision_appearance();
        if let Some(form) = self.permission_form() {
            if form.personal_press_answered(press, persons) {
                form.show_press_refusal(service_locale::text("repository.permissions.personal"));
            }
        }
    }

    fn keyboard_focus(&mut self, desk: &mut Desk<Self>, _: WindowId, focused: bool) -> bool {
        let _appearance = self.shell.decision_appearance();
        if !focused {
            // Every held key is released when focus leaves, so a modifier that
            // was down is not still down when the window is come back to.
            self.shell.modifiers = Modifiers::default();
        }
        self.shell.keyboard_entered(desk.fields(), focused);
        true
    }

    fn modifiers_changed(&mut self, _: &mut Desk<Self>, modifiers: Modifiers, layout: u32) -> bool {
        self.shell.modifiers = modifiers;
        // Which of the keymap's layouts is typing at this moment. It arrives
        // with the modifiers because that is what switching between two
        // layouts is on the wire.
        self.shell.layout_group(layout)
    }

    fn keymap_changed(&mut self, _: &mut Desk<Self>, keymap: &str) -> bool {
        self.shell.keymap(keymap.to_owned())
    }

    fn keyboard_removed(&mut self, desk: &mut Desk<Self>) -> bool {
        self.shell.modifiers = Modifiers::default();
        self.shell.keyboard_entered(desk.fields(), false);
        self.shell.keyboard_removed();
        true
    }

    fn pointer(&mut self, desk: &mut Desk<Self>, _: WindowId, event: &PointerEvent) -> bool {
        use smithay_client_toolkit::seat::pointer::PointerEventKind;
        if !self.decision_matches_frame(desk)
            && matches!(
                event.kind,
                PointerEventKind::Press { .. } | PointerEventKind::Release { .. }
            )
        {
            return false;
        }
        let modifiers = desk.modifiers();
        self.shell.modifiers.ctrl = modifiers.control;
        self.shell.modifiers.alt = modifiers.alt;
        self.shell.modifiers.shift = modifiers.shift;
        self.shell.modifiers.logo = modifiers.logo;
        let environment = &mut self.environment;
        let mut open = |id| pages::open(id, environment);
        let changed = self
            .shell
            .pointer(desk.fields(), &event.kind, event.position, &mut open);
        if matches!(event.kind, PointerEventKind::Press { .. }) {
            self.check_grant_press(desk);
        }
        self.cursor = self.shell.cursor();
        changed
    }

    fn cursor(&self, _: WindowId) -> CursorShape {
        self.cursor
    }

    fn wait(&self, _now: Instant) -> Option<Duration> {
        self.shell.wait()
    }

    fn poll(&mut self, desk: &mut Desk<Self>, now: Instant) {
        if self.shell.poll(desk.fields(), now) {
            desk.redraw(self.window);
        }
        match self.shell.take_close(desk.fields()) {
            shell::CloseOutcome::Idle => {}
            shell::CloseOutcome::Ready => desk.close(self.window),
            shell::CloseOutcome::Changed => desk.redraw(self.window),
        }
        self.finish_navigation(desk);
        // What arrived may have enabled or moved what lies under a pointer
        // that has not moved since.
        let cursor = self.shell.cursor();
        if cursor != self.cursor {
            self.cursor = cursor;
            desk.show_cursor(cursor);
        }
        // Frame callbacks are asked for only while the shown page is
        // animating something the pointer is doing; otherwise the window
        // draws as soon as something changes.
        let animating = self
            .shell
            .current_ref()
            .is_some_and(|page| page.wants_frames());
        desk.set_paced(self.window, animating);
        seeddesk_app_window::footage::hold_while(
            self.shell
                .current_ref()
                .is_some_and(|page| page.recording_waits()),
        );
    }

    fn frame_done(&mut self, desk: &mut Desk<Self>, window: WindowId, time: u32) {
        let _appearance = self.shell.decision_appearance();
        if self
            .shell
            .current()
            .is_some_and(|page| page.frame_done(time))
        {
            desk.redraw(window);
        }
    }

    fn close_requested(&mut self, desk: &mut Desk<Self>, window: WindowId) {
        if self.shell.request_window_close(desk.fields()) {
            desk.close(window);
        } else {
            desk.redraw(window);
        }
    }

    fn closing(&mut self, _: &mut Desk<Self>) {
        for (_, page) in self.shell.opened() {
            page.closing();
        }
    }

    fn inspect(
        &mut self,
        _: &Desk<Self>,
        _: WindowId,
        x: f64,
        y: f64,
    ) -> Option<impl serde::Serialize> {
        let _appearance = self.shell.decision_appearance();
        shell::inspect::payload(&mut self.shell, x, y)
    }

    fn inventory(&mut self, _: &Desk<Self>, _: WindowId, max_nodes: u32) -> impl InventoryAnswer {
        let _appearance = self.shell.decision_appearance();
        shell::inspect::inventory(&mut self.shell, max_nodes)
    }
}

#[cfg(test)]
impl Settings {
    pub(crate) fn for_test_page(
        desk: &mut Desk<Self>,
        window: WindowId,
        id: PageId,
        page: Box<dyn Page>,
    ) -> Self {
        let mut shell = Shell::new(Text::new().unwrap());
        shell.install_page(id, page);
        Self {
            window,
            environment: pages::Environment {
                theme_review: Default::default(),
                loop_handle: desk.handle().clone(),
                workers: seeddesk_app_storage::owned_work::RunWorkers::default(),
                picture: None,
            },
            shell,
            page_pixels: Vec::new(),
            cursor: CursorShape::Default,
            configured: true,
            asked: None,
        }
    }

    pub(crate) fn selected_page(&self) -> PageId {
        self.shell.selected
    }

    pub(crate) fn show_section(&mut self, desk: &mut Desk<Self>, section: &str) {
        self.show(
            desk,
            activation::Show {
                section: section.to_owned(),
                device: None,
            },
        );
    }
}

#[cfg(test)]
seeddesk_app_window::app_about_test!("icon.png");

#[cfg(test)]
mod test_support;

#[cfg(test)]
mod close_tests;

#[cfg(test)]
mod permission_tests;

#[cfg(test)]
mod tablet_window_tests;

#[cfg(test)]
mod focus_geometry_window_tests;
#[cfg(test)]
mod form_page_window_tests;
#[cfg(test)]
mod reveal_window_tests;

#[cfg(test)]
mod input_window_tests;

#[cfg(test)]
mod input_performance {
    #[test]
    #[ignore = "opt-in performance workload"]
    fn full_frame() {
        seeddesk_settings_input::mouse::performance::full_frame();
    }
    #[test]
    #[ignore = "opt-in performance workload"]
    fn pointer_motion() {
        seeddesk_settings_input::mouse::performance::pointer_motion();
    }
}

#[cfg(test)]
mod connection_window_tests;

#[cfg(test)]
mod network_window_tests;
