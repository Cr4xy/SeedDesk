use crate::localization::{text as t, Failure};
use crate::page::{entry, PageId};
use crate::pages::appearance::{geom::Rect, layout, picker::Target, theme};
use appearance::theme::repository::{self, AvailableThemes, CatalogueClient};
use seeddesk_app_documents::document;
use seeddesk_app_drawing::text::Text;
use seeddesk_app_drawing::widget_source;
use seeddesk_app_services::{
    file_chooser::Purpose,
    file_question::{Answer, Asked},
};
use seeddesk_app_storage::homes as places;
use seeddesk_app_storage::owned_work::{self, Completion, OwnedWorkLane, WorkerReply};
use seeddesk_app_widgets::choice;
use seeddesk_app_widgets::colour_picker::Picker;
use seeddesk_app_widgets::field::Field;
use seeddesk_app_widgets::keys;
use seeddesk_app_widgets::number_field::{self, Format, NumberField, NumberStyle, Part};
use seeddesk_app_widgets::scroll_view::{ScrollView, Wheel};
use seeddesk_app_widgets::slider::{Range, Steps};
use seeddesk_app_widgets::status_line::{Status, Words};
use seeddesk_app_widgets::tabs;
use seeddesk_ui::appearance::theme::ThemeBackgroundImage;
use seeddesk_ui::{
    appearance::{
        self,
        service::{self, Operation, Output, Reply, Request},
        Accent, Background, InterfaceFont, LockBackground, MonospaceFont, Placement, Preferences,
        Snapshot, TextSize,
    },
    ButtonState, TextFieldKey, TextFieldModifiers,
};
use std::{
    cell::RefCell,
    rc::Rc,
    sync::{mpsc, Arc},
    time::Instant,
};

pub const ACTION: crate::pages::appearance::widget::WidgetSource = widget_source!(Action);

const FIELD_LIMIT: usize = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    Themes,
    Background,
    Colors,
}

impl Page {
    pub const ALL: [Self; 3] = [Self::Themes, Self::Background, Self::Colors];
    pub fn label(self) -> &'static str {
        t(self.entry().title)
    }

    /// The tab of the page's catalog entry this is, which names what a search finds on it.
    fn entry(self) -> &'static crate::page::Tab {
        &entry(PageId::Appearance).tabs[self as usize]
    }

    /// The tab the desktop asks for by `section`.
    pub fn of_section(section: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|page| page.entry().section == section)
    }

    /// The tab a search result named `setting` is on: a tab's own title, or a setting of it.
    pub fn of_setting(setting: &str) -> Option<Self> {
        let named = |page: &Self| page.entry().title == setting;
        let holds = |page: &Self| page.entry().settings.contains(&setting);
        Self::ALL
            .into_iter()
            .find(named)
            .or_else(|| Self::ALL.into_iter().find(holds))
    }

    /// Whether the tab shows the sample of controls and text under its settings.
    pub const fn shows_samples(self) -> bool {
        matches!(self, Self::Themes | Self::Colors)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Original,
    Picture,
    Solid,
}

impl Kind {
    pub const ALL: [Self; 3] = [Self::Original, Self::Picture, Self::Solid];
    pub fn label(self) -> &'static str {
        match self {
            Self::Original => t("Reset to default"),
            Self::Picture => t("Picture"),
            Self::Solid => t("Solid color"),
        }
    }
    pub const fn of(background: &Background) -> Self {
        match background {
            Background::BuiltIn => Self::Original,
            Background::Image { .. } => Self::Picture,
            Background::Solid { .. } => Self::Solid,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    Desktop,
    Lock,
}

impl Scope {
    pub const ALL: [Self; 2] = [Self::Desktop, Self::Lock];
    pub fn label(self) -> &'static str {
        match self {
            Self::Desktop => t("Desktop"),
            Self::Lock => t("Lock screen"),
        }
    }
}

pub use seeddesk_control_ui::form::Key;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Group {
    Scope,
    Kind,
    Placement,
    Theme,
}

impl Group {
    pub fn answers(self, themes: &AvailableThemes) -> Vec<Action> {
        match self {
            Self::Scope => Scope::ALL.into_iter().map(Action::Scope).collect(),
            Self::Kind => Kind::ALL.into_iter().map(Action::Kind).collect(),
            Self::Placement => Placement::ALL.into_iter().map(Action::Placement).collect(),
            Self::Theme => themes
                .themes
                .iter()
                .map(|theme| Action::theme(&theme.reference))
                .collect(),
        }
    }
}

/// A bounded stable action identity. Inline storage keeps widget actions Copy
/// without indexing a catalogue that can change after the pointer went down.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ThemeChoice {
    bytes: [u8; repository::MAX_REFERENCE_BYTES],
    length: u8,
}
impl ThemeChoice {
    fn new(reference: &str) -> Self {
        appearance::theme::ThemeName::new(reference).expect("a catalogue reference is validated");
        let mut bytes = [0; repository::MAX_REFERENCE_BYTES];
        bytes[..reference.len()].copy_from_slice(reference.as_bytes());
        Self {
            bytes,
            length: reference.len() as u8,
        }
    }
    pub fn as_str(&self) -> &str {
        std::str::from_utf8(&self.bytes[..usize::from(self.length)])
            .expect("a reference was copied from UTF-8")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Page(Page),
    Screen(usize),
    AllScreens,
    Scope(Scope),
    LockFollow,
    Kind(Kind),
    Choose,
    Path,
    Import,
    Placement(Placement),
    Theme(ThemeChoice),
    ThemePermissions,
    CropLeft,
    CropRight,
    CropUp,
    CropDown,
    ColorSquare(Target),
    ColorStrip(Target),
    ColorHex(Target),
    ResetColor,
    TextSize,
    ResetTextSize,
    Font,
    Mono,
    Apply,
    PreviewButton,
    PreviewField,
    PreviewMenu,
    PreviewMenuItem,
    Notice,
    CloseNotice,
    Retry,
}

impl Action {
    pub fn theme(reference: &str) -> Self {
        Self::Theme(ThemeChoice::new(reference))
    }
    pub const fn is_field(self) -> bool {
        matches!(
            self,
            Self::Path | Self::ColorHex(_) | Self::TextSize | Self::PreviewField
        )
    }
    pub const fn is_check_box(self) -> bool {
        matches!(self, Self::AllScreens | Self::LockFollow)
    }
    pub const fn is_dragged(self) -> bool {
        matches!(self, Self::ColorSquare(_) | Self::ColorStrip(_))
    }
    pub const fn group(self) -> Option<Group> {
        match self {
            Self::Scope(_) => Some(Group::Scope),
            Self::Kind(_) => Some(Group::Kind),
            Self::Placement(_) => Some(Group::Placement),
            Self::Theme(_) => Some(Group::Theme),
            _ => None,
        }
    }
}

fn text_size_field(percent: u32) -> NumberField {
    NumberField::new(
        f64::from(percent),
        Range::new(
            f64::from(TextSize::MINIMUM_PERCENT),
            f64::from(TextSize::MAXIMUM_PERCENT),
        )
        .stepped(1.0),
        Steps {
            fine: 5.0,
            coarse: 10.0,
        },
        Format::whole().with_unit("%"),
    )
}

fn percent(value: f64) -> u32 {
    value.round().clamp(0.0, f64::from(u32::MAX)) as u32
}

fn shared_key(key: Key) -> Option<keys::Key> {
    Some(match key {
        Key::Up => keys::Key::Up,
        Key::Down => keys::Key::Down,
        Key::PageUp => keys::Key::PageUp,
        Key::PageDown => keys::Key::PageDown,
        Key::Home | Key::Field(TextFieldKey::Home) => keys::Key::Home,
        Key::End | Key::Field(TextFieldKey::End) => keys::Key::End,
        Key::Field(TextFieldKey::Left) => keys::Key::Left,
        Key::Field(TextFieldKey::Right) => keys::Key::Right,
        Key::Character => keys::Key::Character,
        _ => return None,
    })
}

pub struct App {
    pub text: Text,
    pub mono_text: Text,
    pub preview_field: Field,
    pub preview_clicks: u32,
    pub preview_menu: bool,
    pub width: i32,
    pub height: i32,
    pub page: Page,
    pub saved: Snapshot,
    pub draft: Preferences,
    pub outputs: Vec<Output>,
    pub screen: usize,
    pub all: bool,
    pub scope: Scope,
    /// UI-selected background kind; may differ from draft so choosing Picture shows its controls
    /// before a file is picked.
    pub kind: Kind,
    pub path: Field,
    pub background_hex: Field,
    pub primary_hex: Field,
    pub background_picker: Picker,
    pub primary_picker: Picker,
    /// The last picture chosen in this window, so stepping through the three
    /// kinds of background and back does not lose it.
    remembered_picture: Option<Background>,
    pub text_size: NumberField,
    pub text_size_hovered: Option<Part>,
    pub text_size_pressed: Option<Part>,
    pub focus: Option<Action>,
    pub dragging: Option<Action>,
    /// How far the page is scrolled, in pixels.
    pub scroll: ScrollView,
    pub notice: Status,
    pub notice_details: bool,
    /// How far the open message is scrolled, in its lines.
    pub notice_scroll: ScrollView,
    pub busy: bool,
    asked: Option<Asked>,
    pub hovered: Option<Action>,
    pub pressed: Option<Action>,
    /// One Apply press owns its original choices through every service poll.
    /// A filesystem reader adopting the same revision cannot finish this work.
    apply_serial: u64,
    apply_work: Option<seeddesk_app_ui::inventory::WorkSnapshot>,
    apply_expected: Option<(u64, Preferences)>,
    apply_raw: Option<[String; 4]>,
    raw_pending: [bool; 4],
    apply_failed: bool,
    import_path: Option<String>,
    #[cfg(test)]
    request_sink: Option<mpsc::Sender<TestRequest>>,
    #[cfg(test)]
    bootstrap_sink: Option<mpsc::Sender<TestBootstrap>>,
    response: Option<mpsc::Receiver<Result<Reply, Failure>>>,
    job: Option<u64>,
    live: Option<appearance::Client>,
    initial_image: Option<String>,
    apply_import: bool,
    pub(super) preview_image: Option<appearance::Image>,
    pub(super) preview_samples: RefCell<Option<PreviewSamples>>,
    pub(super) preview_asset: Option<Preview>,
    preview_result: Option<mpsc::Receiver<Result<appearance::Image, Failure>>>,
    /// What each theme's answer shows of it, for the accent they were
    /// coloured with: worked out again only when the accent changes.
    theme_samples: Rc<[ThemeSample]>,
    pub(super) review_theme: Option<String>,
    pub themes: Arc<AvailableThemes>,
    catalogue: Option<CatalogueClient>,
    pub catalogue_error: Option<String>,
    /// Builds the live appearance and theme catalogue clients, whose first
    /// reads wait on storage, off the window's thread.
    bootstrap: OwnedWorkLane<Started>,
    bootstrapping: (bool, bool),
    /// The page opened and has not yet adopted its first bootstrap: until
    /// then it shows the process's appearance and takes no edits.
    opening: bool,
    /// True only when saved came from actual preferences (live client or desktop), not process
    /// fallback; edits and Apply are blocked until then.
    authoritative: bool,
    pub bootstrap_failure: Option<String>,
    /// The person chose Save for the picture the window was started with
    /// before it could be sent, so closing waits for it as for any save.
    picture_confirmed: bool,
    /// When targets an adopted change of typography moved may be used again.
    settle_until: Option<Instant>,
    closed: bool,
    sample_accent: Accent,
    previewed: Option<(
        Accent,
        appearance::theme::ThemeName,
        Arc<AvailableThemes>,
        Arc<appearance::theme::Published>,
    )>,
}

/// Both clients join their reader threads when dropped, and a bootstrap
/// still running answers into its lane: all of it is let go off the
/// window's thread.
impl Drop for App {
    fn drop(&mut self) {
        self.closing();
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThemeSample {
    pub reference: ThemeChoice,
    pub source: Option<String>,
    pub label: String,
    pub page: u32,
    pub chrome: u32,
    pub panel: u32,
    pub panel_edge: u32,
    pub text: u32,
    pub muted: u32,
    pub accent: u32,
    pub selection: u32,
}

impl ThemeSample {
    fn of(theme: &appearance::theme::Theme, source: Option<String>) -> Self {
        let widgets = &theme.palette.widgets;
        Self {
            reference: ThemeChoice::new(&theme.name),
            source,
            label: theme.label.clone(),
            page: widgets.shared_background.argb(),
            chrome: widgets.shared_chrome.argb(),
            panel: widgets.shared_dialog.argb(),
            panel_edge: widgets.shared_dialog_edge.argb(),
            text: widgets.shared_text.argb(),
            muted: widgets.shared_text_muted.argb(),
            accent: widgets.tabs_accent.argb(),
            selection: widgets.shared_row_selected.argb(),
        }
    }
}

#[cfg(test)]
pub(crate) type TestRequest = (Operation, mpsc::SyncSender<Result<Reply, Failure>>);
#[cfg(test)]
pub(crate) type TestBootstrap = ((bool, bool), mpsc::Sender<Started>);

pub(crate) struct Started {
    pub(crate) live: Option<Result<appearance::Client, String>>,
    pub(crate) catalogue: Option<Result<CatalogueClient, String>>,
}

/// Whether an adopted change of preferences moves what is drawn and where,
/// as the live client decides before it settles targets.
fn lays_out_differently(one: &Preferences, other: &Preferences) -> bool {
    one.interface_font != other.interface_font
        || one.monospace_font != other.monospace_font
        || one.text_size != other.text_size
        || one.theme != other.theme
}

/// Personal image identifiers and themes' declarative bundle background
/// images live in separate namespaces. Neither can select the other's decoder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Preview {
    Personal(String),
    ThemeImage(ThemeBackgroundImage),
}

/// Everything the small picture of the background depends on besides the decoded image itself,
/// whose replacement drops the samples.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct PreviewView {
    pub source: Preview,
    /// Placement and position included.
    pub background: Background,
    /// The screen's width, height and scale.
    pub screen: Option<(u32, u32, u32)>,
    pub size: (i32, i32),
}

/// The small picture as it was sampled last, a colour for each logical pixel: sampling takes far
/// longer than a frame that only follows the pointer may.
pub(super) struct PreviewSamples {
    pub view: PreviewView,
    pub pixels: Vec<u32>,
    #[cfg(test)]
    pub serial: u64,
}

impl Preview {
    fn read(&self) -> Result<appearance::Image, Failure> {
        match self {
            Self::Personal(asset) => {
                let store = appearance::Store::for_session().map_err(Failure::External)?;
                appearance::Image::read(&store.directory.join(format!("{asset}.rgba")))
                    .map_err(Failure::External)
            }
            Self::ThemeImage(background_image) => {
                use seeddesk_app_media::png;
                let bytes = background_image
                    .read_bytes_for_session()
                    .map_err(Failure::External)?;
                let pixels = png::decode(
                    &bytes,
                    png::Limits {
                        max_edge: 8192,
                        max_pixels: appearance::MAX_IMAGE_PIXELS,
                    },
                )
                .map_err(Failure::External)?;
                Ok(appearance::Image {
                    width: pixels.width,
                    height: pixels.height,
                    pixels: pixels.rgba,
                })
            }
        }
    }
}

impl App {
    #[cfg(test)]
    pub(crate) fn controlled() -> (Self, mpsc::Receiver<TestRequest>) {
        let (sender, receiver) = mpsc::channel();
        let mut app = Self::model(
            Text::new().unwrap(),
            Text::monospace().unwrap(),
            Snapshot::default(),
            None,
        );
        app.request_sink = Some(sender);
        (app, receiver)
    }

    #[cfg(test)]
    pub(crate) fn opening(
        initial_image: Option<String>,
    ) -> (
        Self,
        mpsc::Receiver<TestBootstrap>,
        mpsc::Receiver<TestRequest>,
    ) {
        let (mut app, requests) = Self::controlled();
        let (sink, bootstraps) = mpsc::channel();
        app.bootstrap_sink = Some(sink);
        app.saved = appearance::for_editing();
        app.draft = app.saved.preferences.clone();
        app.show_draft();
        app.await_bootstrap(initial_image);
        app.start_bootstrap(true, true);
        (app, bootstraps, requests)
    }

    /// Opens immediately with process appearance while storage-reading clients build on a bootstrap
    /// worker; App::poll adopts them before querying the desktop.
    pub fn new(text: Text, mono_text: Text, initial_image: Option<String>) -> Self {
        let mut app = Self::model(text, mono_text, appearance::for_editing(), None);
        app.bootstrap.wake_with(Arc::new(crate::wake::ring));
        app.await_bootstrap(initial_image);
        app.start_bootstrap(true, true);
        app
    }

    fn await_bootstrap(&mut self, initial_image: Option<String>) {
        if initial_image.is_some() {
            self.page = Page::Background;
        }
        self.opening = true;
        self.authoritative = false;
        self.busy = true;
        self.apply_import = initial_image.is_some();
        self.initial_image = initial_image;
    }

    /// Runs at most one bootstrap worker at a time for whichever clients are still missing.
    fn start_bootstrap(&mut self, live: bool, catalogue: bool) {
        #[cfg(test)]
        if let Some(sink) = &self.bootstrap_sink {
            let (answer, answers) = mpsc::channel();
            let _ = sink.send(((live, catalogue), answer));
            if self.bootstrap.work.start_observation(|| answers).is_ok() {
                self.bootstrapping = (live, catalogue);
            }
            return;
        }
        if self.bootstrap.start(true, move || Started {
            live: live
                .then(|| appearance::Client::for_session_notifying(Arc::new(crate::wake::ring))),
            catalogue: catalogue
                .then(|| CatalogueClient::for_session_notifying(Arc::new(crate::wake::ring))),
        }) {
            self.bootstrapping = (live, catalogue);
        }
    }

    /// Adopt a finished bootstrap at the event boundary: each client made,
    /// and each one's failure, independently of the other.
    fn receive_bootstrap(&mut self) -> bool {
        let Some(received) = self.bootstrap.work.try_receive() else {
            return false;
        };
        let started = match received.reply {
            WorkerReply::Answer(started) => started,
            WorkerReply::Disconnected => {
                fn stopped<T>() -> Result<T, String> {
                    Err(t("The appearance worker stopped before answering. Close and reopen Settings.").to_owned())
                }
                Started {
                    live: self.bootstrapping.0.then(stopped),
                    catalogue: self.bootstrapping.1.then(stopped),
                }
            }
        };
        let mut failures = Vec::new();
        match started.live {
            Some(Ok(live)) => {
                let snapshot = live.snapshot().clone();
                self.live = Some(live);
                if self.opening {
                    self.adopt_opening_snapshot(snapshot);
                } else if !self.authoritative || snapshot.revision >= self.saved.revision {
                    self.adopt_live_snapshot(snapshot);
                }
            }
            Some(Err(reason)) => failures.push(reason),
            None => {}
        }
        match started.catalogue {
            Some(Ok(catalogue)) => {
                self.catalogue_error = catalogue.error().map(str::to_owned);
                self.adopt_catalogue(catalogue.snapshot());
                self.catalogue = Some(catalogue);
            }
            Some(Err(reason)) => {
                self.catalogue_error = Some(reason.clone());
                failures.push(reason);
            }
            None => {}
        }
        let completion = if failures.is_empty() {
            Completion::Succeeded
        } else {
            Completion::Failed
        };
        self.bootstrap
            .work
            .accept(&received.token, completion)
            .expect("the bootstrap belongs to this page");
        let reported = std::mem::replace(
            &mut self.bootstrap_failure,
            (!failures.is_empty()).then(|| failures.join(" ")),
        );
        match &self.bootstrap_failure {
            Some(failure) => self.notice.say(Words::trouble(failure.clone())),
            // The failure this page reported is mended.
            None if reported.as_deref() == Some(self.notice.text()) => {
                self.notice.clear();
            }
            None => {}
        }
        if std::mem::take(&mut self.opening) {
            self.busy = false;
            self.request(Operation::Query);
        }
        true
    }

    fn adopt_opening_snapshot(&mut self, snapshot: Snapshot) {
        self.saved = snapshot;
        self.authoritative = true;
        self.adopt_saved_into_draft();
    }

    fn adopt_saved_into_draft(&mut self) {
        let shown = self.draft.clone();
        self.draft = self.saved.preferences.clone();
        self.show_draft();
        self.settle_adopted_layout(&shown);
    }

    fn say_trouble(&mut self, key: &'static str, args: &[(&str, &str)]) {
        self.notice
            .say_owned(
                crate::localization::owned(key, args),
                seeddesk_app_widgets::status_line::Tone::Trouble,
            )
            .expect("validated Settings status message");
    }

    fn say_trouble_with_detail(&mut self, key: &'static str, detail: String) {
        self.notice
            .say_owned_with_detail(
                crate::localization::owned(key, &[]),
                seeddesk_app_widgets::status_line::Tone::Trouble,
                detail,
            )
            .expect("validated Settings status message");
    }

    fn say_text_size_error(&mut self) {
        let min = seeddesk_app_services::regional::integer(TextSize::MINIMUM_PERCENT);
        let max = seeddesk_app_services::regional::integer(TextSize::MAXIMUM_PERCENT);
        self.say_trouble("text-size-error", &[("minimum", &min), ("maximum", &max)]);
    }

    fn settle_adopted_layout(&mut self, shown: &Preferences) {
        if lays_out_differently(shown, &self.draft) {
            let until = seeddesk_ui::clock::behaviour() + appearance::TARGET_SETTLE;
            self.settle_until = Some(until);
            appearance::settle_targets(Some(until));
            self.pointer_left();
        }
    }

    pub fn can_retry(&self) -> bool {
        !self.closed
            && !self.opening
            && !self.bootstrap.work.is_busy()
            && (self.live.is_none() || self.catalogue.is_none() || !self.authoritative)
    }

    fn retry(&mut self) {
        if self.busy || !self.can_retry() {
            return;
        }
        let (live, catalogue) = (self.live.is_none(), self.catalogue.is_none());
        if live || catalogue {
            self.start_bootstrap(live, catalogue);
        }
        if !self.authoritative {
            self.request(Operation::Query);
        }
    }

    pub(crate) fn model(
        text: Text,
        mono_text: Text,
        saved: Snapshot,
        notice: Option<String>,
    ) -> Self {
        let draft = saved.preferences.clone();
        let mut app = Self {
            text,
            mono_text,
            preview_field: Field::new(t("Try editing this field")),
            preview_clicks: 0,
            preview_menu: false,
            width: 900,
            height: 700,
            page: Page::Themes,
            draft,
            saved,
            outputs: Vec::new(),
            screen: 0,
            all: false,
            scope: Scope::Desktop,
            kind: Kind::Original,
            path: Field::default(),
            background_hex: Field::new("#182028"), // theme-ratchet: content
            primary_hex: Field::default(),
            background_picker: Picker::new([24, 32, 40]),
            primary_picker: Picker::new(appearance::ORIGINAL_ACCENT_RGB),
            remembered_picture: None,
            text_size: text_size_field(TextSize::DEFAULT_PERCENT),
            text_size_hovered: None,
            text_size_pressed: None,
            focus: None,
            dragging: None,
            scroll: ScrollView::new(),
            notice: Status::new(),
            notice_details: false,
            notice_scroll: ScrollView::new(),
            busy: false,
            asked: None,
            hovered: None,
            pressed: None,
            apply_serial: 0,
            apply_work: None,
            apply_expected: None,
            apply_raw: None,
            raw_pending: [false; 4],
            apply_failed: false,
            import_path: None,
            #[cfg(test)]
            request_sink: None,
            #[cfg(test)]
            bootstrap_sink: None,
            response: None,
            job: None,
            live: None,
            apply_import: false,
            initial_image: None,
            preview_image: None,
            preview_samples: RefCell::new(None),
            preview_asset: None,
            preview_result: None,
            theme_samples: Rc::from([]),
            review_theme: None,
            themes: repository::available(),
            catalogue: None,
            catalogue_error: None,
            bootstrap: OwnedWorkLane::default(),
            bootstrapping: (false, false),
            opening: false,
            authoritative: true,
            bootstrap_failure: None,
            picture_confirmed: false,
            settle_until: None,
            closed: false,
            sample_accent: Accent::ORIGINAL,
            previewed: None,
        };
        if let Some(reason) = notice {
            app.notice.say(Words::trouble(reason));
        }
        app.show_draft();
        app
    }

    /// Syncs draft values into editor widgets when the draft changes externally, skipping fields
    /// with pending raw edits.
    fn show_draft(&mut self) {
        self.kind = Kind::of(self.background());
        self.show_colors();
        if !self.raw_pending[3] {
            self.text_size
                .set_value(f64::from(self.draft.text_size.percent()));
        }
    }

    /// Syncs colour and theme widgets without resetting self.kind, so switching background kind
    /// does not snap back to draft.
    fn show_colors(&mut self) {
        self.refresh_theme_samples();
        if !self.raw_pending[1] {
            self.primary_hex
                .set(appearance::hex_rgb(self.draft.accent.picker_rgb()));
        }
        self.primary_picker.set_rgb(self.draft.accent.picker_rgb());
        if let Background::Solid { rgb } = self.background() {
            let rgb = *rgb;
            if !self.raw_pending[2] {
                self.background_hex.set(appearance::hex_rgb(rgb));
            }
            self.background_picker.set_rgb(rgb);
        }
    }

    pub fn request(&mut self, operation: Operation) {
        if self.closed
            || self.opening
            || (!self.authoritative
                && matches!(
                    &operation,
                    Operation::Apply { .. } | Operation::Import { .. }
                ))
            || self.response.is_some()
        {
            return;
        }
        if let Operation::Apply {
            expected,
            preferences,
        } = &operation
        {
            if !self.begin_apply(*expected, preferences.clone()) {
                return;
            }
        }
        if let Operation::Import { path } = &operation {
            self.import_path = Some(path.clone());
        }
        let (sender, receiver) = mpsc::sync_channel(1);
        #[cfg(test)]
        if let Some(sink) = &self.request_sink {
            let _ = sink.send((operation, sender));
            self.response = Some(receiver);
            self.busy = true;
            return;
        }
        let started = std::thread::Builder::new()
            .name("appearance-request".into())
            .spawn(move || {
                let result = serde_json::to_vec(&Request::new(operation))
                    .map_err(|e| Failure::External(e.to_string()))
                    .and_then(|body| seeddesk_app_services::desktop_service::call(&body).map_err(Failure::External))
                    .and_then(|body| {
                        serde_json::from_slice(&body).map_err(|_| {
                            Failure::owned("The desktop returned an appearance answer this app could not read.", &[])
                        })
                    });
                let _ = sender.send(result);
                crate::wake::ring();
            });
        match started {
            Ok(_) => {
                self.response = Some(receiver);
                self.busy = true;
            }
            Err(e) => {
                self.finish_apply(false);
                self.apply_failed |= self.apply_import;
                self.apply_import = false;
                self.picture_confirmed = false;
                self.job = None;
                self.busy = false;
                self.say_trouble_with_detail("desktop-request-error", e.to_string());
            }
        }
    }

    fn begin_apply(&mut self, expected: u64, preferences: Preferences) -> bool {
        if self.closed || !self.authoritative || self.apply_expected.is_some() {
            return false;
        }
        let Some(serial) = self.apply_serial.checked_add(1) else {
            self.say_trouble(
                "Close and reopen Settings before applying more changes.",
                &[],
            );
            return false;
        };
        self.apply_serial = serial;
        self.apply_raw = Some(self.raw_fields());
        self.apply_failed = false;
        self.apply_work = Some(seeddesk_app_ui::inventory::WorkSnapshot {
            identity: serial.to_string(),
            state: seeddesk_app_ui::inventory::WorkState::Pending,
        });
        self.apply_expected = Some((expected, preferences));
        true
    }

    pub(super) fn requests_permissions(&self) -> bool {
        self.themes
            .find(self.draft.theme.as_str())
            .is_some_and(|entry| entry.repository.is_some() && entry.request.is_some())
    }

    fn finish_apply(&mut self, succeeded: bool) {
        if self.apply_expected.take().is_some() {
            self.apply_raw = None;
            self.apply_failed = !succeeded;
            self.apply_work
                .as_mut()
                .expect("an admitted Apply has work")
                .state = if succeeded {
                seeddesk_app_ui::inventory::WorkState::Succeeded
            } else {
                seeddesk_app_ui::inventory::WorkState::Failed
            };
        }
    }

    fn raw_fields(&self) -> [String; 4] {
        [
            self.path.text().into(),
            self.primary_hex.text().into(),
            self.background_hex.text().into(),
            self.text_size.text().into(),
        ]
    }

    pub(crate) fn preclose(&self) -> crate::page::Preclose<'_> {
        // A picture the window was started with stays the person's to save
        // or discard until it is sent; only then is it a save under way.
        let sending_picture = self.apply_import && self.initial_image.is_none();
        if self.apply_expected.is_some()
            || sending_picture
            || (self.picture_confirmed && self.initial_image.is_some())
        {
            crate::page::Preclose::Saving(t("the appearance settings"))
        } else if self.initial_image.is_some()
            || self.draft != self.saved.preferences
            || self.raw_pending.iter().enumerate().any(|(index, pending)| {
                *pending && (index != 0 || !self.path.text().trim().is_empty())
            })
            || self.apply_failed
        {
            crate::page::Preclose::Unsaved(t("the appearance settings"))
        } else {
            crate::page::Preclose::Clean
        }
    }

    pub(crate) fn discard_preferences(&mut self) {
        if self.initial_image.take().is_some() {
            self.apply_import = false;
            self.picture_confirmed = false;
        }
        self.draft = self.saved.preferences.clone();
        self.raw_pending = [false; 4];
        self.apply_failed = false;
        self.path.set("");
        self.background_hex.set("");
        self.remembered_picture = None;
        self.show_draft();
        appearance::adopt(self.saved.clone());
    }

    pub(crate) fn save_preferences(&mut self) {
        if self.closed {
            return;
        }
        if self.initial_image.is_some() {
            self.apply_import = true;
            self.picture_confirmed = true;
            if !self.busy && !self.opening {
                self.request(Operation::Query);
            }
            return;
        }
        if !self.authoritative {
            self.retry();
            return;
        }
        if self.path.text().trim().is_empty() {
            self.raw_pending[0] = false;
        }
        if self.busy {
            if self.import_path.is_some() {
                self.apply_import = true;
            }
            return;
        }
        // Validate every unresolved editor before changing any raw text.
        for target in [Target::Primary, Target::Background] {
            if self.raw_pending[target_raw_index(target)]
                && appearance::parse_rgb(self.hex_field(target).text()).is_err()
            {
                self.say_trouble(
                    "Enter a color as six hexadecimal digits, for example #74b266.", // theme-ratchet: content
                    &[],
                );
                return;
            }
        }
        if self.raw_pending[3]
            && self
                .text_size
                .format()
                .read(self.text_size.text())
                .is_none_or(|value| !value.is_finite())
        {
            self.say_text_size_error();
            return;
        }
        for target in [Target::Primary, Target::Background] {
            if self.raw_pending[target_raw_index(target)] {
                self.typed_color(target);
            }
        }
        if self.raw_pending[3] {
            self.settle_text_size();
        }
        if self.raw_pending[0] {
            self.apply_import = true;
            self.request(Operation::Import {
                path: self.path.text().to_owned(),
            });
        } else {
            self.request(Operation::Apply {
                expected: self.saved.revision,
                preferences: self.draft.clone(),
            });
        }
    }

    pub(crate) fn apply_work(&self) -> Option<seeddesk_app_ui::inventory::WorkSnapshot> {
        self.apply_work.clone()
    }

    pub(crate) fn adopt_live_snapshot(&mut self, snapshot: Snapshot) {
        if self.authoritative && snapshot.revision < self.saved.revision {
            return;
        }
        if self.draft == self.saved.preferences && !self.raw_pending.iter().any(|p| *p) {
            self.adopt_opening_snapshot(snapshot);
        } else if snapshot.revision != self.saved.revision {
            self.say_trouble(
                "Appearance changed in another window. Close and reopen Settings before applying these choices.",
                &[],
            );
        }
        self.pressed = None;
    }

    fn request_failed(&mut self, reason: Failure) {
        self.job = None;
        self.busy = false;
        self.apply_failed |= self.apply_import;
        self.apply_import = false;
        self.picture_confirmed = false;
        reason.publish(&mut self.notice);
        self.finish_apply(false);
    }

    /// Whether the desktop's answer, a picture or the page's first reading is
    /// on its way, for a recording to wait for. A file question is the
    /// person's.
    pub fn recording_waits(&self) -> bool {
        self.response.is_some() || self.preview_result.is_some() || self.bootstrap.work.is_busy()
    }

    /// How long the window loop may sleep before calling [`Self::poll`] again.
    /// Live appearance, theme catalogue, bootstrap, and request replies all
    /// ring [`crate::wake::ring`] directly, so idle windows need no timer.
    pub fn wait(&self) -> Option<std::time::Duration> {
        if self.closed {
            return None;
        }
        const ASKED_POLL: std::time::Duration = std::time::Duration::from_millis(100);
        [
            self.asked.is_some().then_some(ASKED_POLL),
            self.settle_until
                .map(|until| until.saturating_duration_since(seeddesk_ui::clock::behaviour())),
            self.live
                .as_ref()
                .and_then(appearance::Client::deadline)
                .map(|until| until.saturating_duration_since(Instant::now())),
        ]
        .into_iter()
        .flatten()
        .min()
    }

    pub fn poll(&mut self) -> bool {
        if self.closed {
            return false;
        }
        let mut changed = self.receive_bootstrap();
        if self
            .settle_until
            .is_some_and(|until| seeddesk_ui::clock::behaviour() >= until)
        {
            self.settle_until = None;
            changed = true;
        }
        if let Some(snapshot) = self
            .catalogue
            .as_mut()
            .and_then(|catalogue| catalogue.poll().then(|| catalogue.snapshot()))
        {
            self.catalogue_error = self
                .catalogue
                .as_ref()
                .and_then(|catalogue| catalogue.error().map(str::to_owned));
            self.adopt_catalogue(snapshot);
            changed = true;
        }
        if let Some(answer) = self.asked.as_mut().and_then(Asked::poll) {
            self.asked = None;
            self.chosen(answer);
            changed = true;
        }
        if let Some(snapshot) = self
            .live
            .as_mut()
            .and_then(|live| live.poll(Instant::now()).then(|| live.snapshot().clone()))
        {
            self.adopt_live_snapshot(snapshot);
            changed = true;
        }
        let response = poll_receiver(
            &mut self.response,
            "The appearance request stopped before answering.",
        );
        // What the shared exchange asks after this answer: a Poll the
        // desktop holds until its job is done, so the window loop keeps no
        // timer for it.
        let mut next = None;
        if let Some(response) = response {
            changed = true;
            let response = if self.apply_expected.is_some()
                && matches!(
                    &response,
                    Ok(Reply::Current { .. } | Reply::Imported { .. })
                ) {
                Err(Failure::owned("The desktop did not finish applying these appearance choices. Close and reopen Settings to check them.", &[]))
            } else {
                response
            };
            next = response.as_ref().ok().and_then(service::next_after);
            match response {
                Ok(Reply::Pending { job }) => {
                    self.job = Some(job);
                }
                Ok(Reply::Current {
                    snapshot,
                    outputs,
                    warnings,
                }) => {
                    self.job = None;
                    self.screen = outputs
                        .iter()
                        .position(|output| output.selected)
                        .unwrap_or(0);
                    self.outputs = outputs;
                    // A bootstrap/live read may have overtaken this Query.
                    let snapshot = if self.authoritative && snapshot.revision < self.saved.revision
                    {
                        self.saved.clone()
                    } else {
                        snapshot
                    };
                    let adopt = self.draft == self.saved.preferences
                        && !self.raw_pending.iter().any(|p| *p);
                    self.saved = snapshot;
                    self.authoritative = true;
                    if adopt {
                        self.adopt_saved_into_draft();
                    }
                    // No warnings says nothing, which takes back whatever
                    // was said before, except a client still missing.
                    self.notice.say(Words::trouble(
                        self.bootstrap_failure
                            .iter()
                            .chain(&warnings)
                            .map(String::as_str)
                            .collect::<Vec<_>>()
                            .join(" "),
                    ));
                    self.busy = false;
                    if let Some(path) = self.initial_image.take() {
                        self.picture_confirmed = false;
                        self.path.set(&path);
                        self.request(Operation::Import { path });
                    }
                }
                Ok(Reply::Imported { asset, .. }) => {
                    self.job = None;
                    self.busy = false;
                    let same_path = self
                        .import_path
                        .take()
                        .is_none_or(|path| path == self.path.text());
                    if same_path {
                        self.raw_pending[0] = false;
                    }
                    self.kind = Kind::Picture;
                    self.set_background(Background::Image {
                        asset,
                        placement: Placement::Fill,
                        position: [500; 2],
                        backing: [18, 22, 28],
                    });
                    if self.apply_import {
                        self.apply_import = false;
                        if same_path {
                            self.save_preferences();
                        }
                    }
                }
                Ok(Reply::Saved { snapshot }) => {
                    self.job = None;
                    self.busy = false;
                    if self
                        .apply_expected
                        .as_ref()
                        .is_some_and(|(expected, preferences)| {
                            snapshot.validate().is_err()
                                || expected.checked_add(1) != Some(snapshot.revision)
                                || preferences != &snapshot.preferences
                        })
                    {
                        self.finish_apply(false);
                        self.say_trouble(
                            "The desktop saved different appearance choices. Close and reopen Settings to check them.",
                            &[],
                        );
                        return true;
                    }
                    let owned = self.apply_expected.is_some();
                    let unchanged = self
                        .apply_expected
                        .as_ref()
                        .is_some_and(|(_, prefs)| prefs == &self.draft)
                        && self.apply_raw.as_ref() == Some(&self.raw_fields());
                    if !owned {
                        self.say_trouble(
                            "The desktop saved different appearance choices. Close and reopen Settings to check them.",
                            &[],
                        );
                        self.apply_failed = true;
                        return true;
                    }
                    let theme_changed = self.saved.preferences.theme != snapshot.preferences.theme;
                    self.saved = snapshot;
                    if unchanged {
                        // A selection deep in a long catalogue can leave
                        // the review action several screens above it.
                        if theme_changed && self.page == Page::Themes && self.requests_permissions()
                        {
                            self.scroll.reset();
                        }
                        self.raw_pending = [false; 4];
                        self.draft = self.saved.preferences.clone();
                        self.show_draft();
                    }
                    self.notice.clear();
                    self.finish_apply(true);
                }
                Ok(Reply::Unavailable { reason }) => {
                    let failure = if self.apply_expected.is_some() {
                        Failure::appearance_save(reason)
                    } else {
                        Failure::appearance(reason)
                    };
                    self.request_failed(failure)
                }
                Err(reason) => self.request_failed(reason),
            }
        }
        if self.response.is_none() && self.job.is_some() {
            if let Some(next) = next {
                self.request(next);
            }
        }
        self.adopt_preview();
        let asset = self.preview_source();
        // Drain the earlier request first. When the person switched
        // pictures mid-load, this wake also starts the replacement.
        if let Some(result) = poll_receiver(
            &mut self.preview_result,
            "The appearance worker stopped before answering. Close and reopen Settings.",
        ) {
            if self.preview_asset == asset {
                changed = true;
                match result {
                    Ok(image) => self.show_preview_image(Some(image)),
                    Err(reason) => reason.publish(&mut self.notice),
                }
            }
        }
        #[cfg(test)]
        if self.request_sink.is_some() {
            self.preview_asset = asset.clone();
        }
        if self.preview_result.is_none() && asset != self.preview_asset {
            self.preview_asset = asset.clone();
            self.show_preview_image(None);
            if let Some(asset) = asset {
                let (sender, receiver) = mpsc::sync_channel(1);
                let started = std::thread::Builder::new()
                    .name("background-preview".into())
                    .spawn(move || {
                        let result = asset.read();
                        let _ = sender.send(result);
                        crate::wake::ring();
                    });
                match started {
                    Ok(_) => self.preview_result = Some(receiver),
                    Err(error) => {
                        self.say_trouble_with_detail("background-preview-error", error.to_string())
                    }
                }
            }
        }
        let extent = layout::compute(self).extent;
        self.scroll.clamp(extent);
        changed
    }

    pub fn selected_output(&self) -> Option<&Output> {
        (!self.all).then(|| self.outputs.get(self.screen)).flatten()
    }

    fn show_preview_image(&mut self, image: Option<appearance::Image>) {
        self.preview_image = image;
        self.preview_samples.take();
    }

    pub(super) fn preview_source(&self) -> Option<Preview> {
        match self.background() {
            Background::Image { asset, .. } => Some(Preview::Personal(asset.clone())),
            Background::BuiltIn if !self.editing_lock() => {
                ThemeBackgroundImage::current().map(Preview::ThemeImage)
            }
            _ => None,
        }
    }

    #[cfg(test)]
    pub(crate) fn prepare_print_preview(&mut self) {
        if let Some(source @ Preview::ThemeImage(_)) = self.preview_source() {
            self.show_preview_image(Some(source.read().expect("the theme background image")));
            self.preview_asset = Some(source);
        }
    }

    pub fn editing_lock(&self) -> bool {
        self.scope == Scope::Lock
    }

    pub fn background(&self) -> &Background {
        if self.editing_lock() {
            if let LockBackground::Independent(background) = &self.draft.lock_background {
                return background;
            }
        }
        let name = self
            .selected_output()
            .map_or("", |output| output.name.as_str());
        self.draft.background_for(name, false)
    }

    fn set_background(&mut self, background: Background) {
        if matches!(self.background(), Background::Image { .. }) {
            self.remembered_picture = Some(self.background().clone());
        }
        if let Background::Image { .. } = &background {
            self.remembered_picture = Some(background.clone());
        }
        if self.editing_lock() {
            self.draft.lock_background = LockBackground::Independent(background);
        } else if self.all || self.outputs.is_empty() {
            self.draft.apply_to_all(background);
        } else {
            self.draft
                .outputs
                .insert(self.outputs[self.screen].name.clone(), background);
        }
    }

    fn set_kind(&mut self, kind: Kind) {
        self.kind = kind;
        if Kind::of(self.background()) == kind {
            return;
        }
        match kind {
            Kind::Original => self.set_background(Background::BuiltIn),
            Kind::Solid => {
                let rgb = self.background_picker.rgb();
                self.set_background(Background::Solid { rgb });
            }
            // Choosing Picture shows the path/chooser UI rather than opening File Explorer
            // immediately, so clicking Kind does not steal focus with a dialog.
            Kind::Picture => {
                if let Some(picture) = self.remembered_picture.clone() {
                    self.set_background(picture);
                }
            }
        }
    }

    fn open_chooser(&mut self) {
        if self.choosing() {
            self.say_trouble(
                "File Explorer is already asking which file. Answer or close it first.",
                &[],
            );
            return;
        }
        let question = document::file_question(Purpose::Open, &places::home(), Vec::new(), "")
            .called(t("Choose a background picture"), t("Choose picture"));
        self.asked = Some(question.ask());
    }

    #[must_use]
    pub fn choosing(&self) -> bool {
        self.asked.is_some()
    }

    pub fn bootstrap_pending(&self) -> bool {
        self.bootstrap.work.is_busy()
    }

    pub fn editing_blocked(&self) -> bool {
        self.closed || self.busy || self.opening || !self.authoritative
    }

    pub fn action_enabled(&self, action: Action) -> bool {
        !self.closed
            && match action {
                Action::Page(_) | Action::Notice | Action::CloseNotice => true,
                Action::Retry => !self.busy && self.can_retry(),
                _ => !self.editing_blocked(),
            }
    }

    /// Final teardown invalidates the observation before any later page poll.
    /// Releasing clients and queued replies may wait for storage, so their
    /// final owner is the shared retirement worker.
    pub(crate) fn closing(&mut self) {
        if std::mem::replace(&mut self.closed, true) {
            return;
        }
        owned_work::retire(std::mem::take(&mut self.bootstrap));
        if let Some(live) = self.live.take() {
            owned_work::retire(live);
        }
        if let Some(catalogue) = self.catalogue.take() {
            owned_work::retire(catalogue);
        }
    }

    pub fn button_state(&self, action: Action) -> ButtonState {
        if !self.action_enabled(action) {
            ButtonState::Disabled
        } else if self.pressed == Some(action) {
            ButtonState::Pressed
        } else if self.hovered == Some(action) {
            ButtonState::Hovered
        } else {
            ButtonState::Idle
        }
    }

    #[must_use]
    pub fn tab_strip(&self) -> [tabs::Tab<'static>; 3] {
        Page::ALL.map(|page| {
            let action = Action::Page(page);
            tabs::Tab::new(page.label())
                .chosen(page == self.page)
                .state(self.button_state(action))
                .focused(self.focus == Some(action))
        })
    }

    /// Returns Some(selected) for controls in a selection group, or None (not Some(false)) for
    /// non-group controls.
    pub fn selected(&self, action: Action) -> Option<bool> {
        Some(match action {
            Action::Page(page) => page == self.page,
            Action::Screen(index) => !self.all && index == self.screen,
            Action::AllScreens => self.all,
            Action::Scope(scope) => scope == self.scope,
            Action::LockFollow => matches!(self.draft.lock_background, LockBackground::Desktop),
            Action::Kind(kind) => kind == self.kind,
            Action::Placement(placement) => {
                matches!(self.background(), Background::Image { placement: held, .. } if *held == placement)
            }
            Action::Theme(reference) => reference.as_str() == self.draft.theme.as_str(),
            _ => return None,
        })
    }

    /// Cached swatches, refreshed at event boundaries rather than while painting.
    pub fn theme_samples(&self) -> Rc<[ThemeSample]> {
        Rc::clone(&self.theme_samples)
    }

    fn refresh_theme_samples(&mut self) {
        self.sample_accent = self.draft.accent;
        self.theme_samples = self
            .themes
            .themes
            .iter()
            .map(|entry| {
                ThemeSample::of(
                    &(*entry.theme).clone().resolved(self.draft.accent),
                    entry.repository.clone(),
                )
            })
            .collect();
    }

    fn adopt_preview(&mut self) {
        if self.sample_accent != self.draft.accent {
            self.refresh_theme_samples();
        }
        let unchanged = self
            .previewed
            .as_ref()
            .is_some_and(|(accent, name, catalogue, _)| {
                *accent == self.draft.accent
                    && *name == self.draft.theme
                    && Arc::ptr_eq(catalogue, &self.themes)
            });
        if !unchanged {
            let theme = self
                .themes
                .resolve(self.draft.theme.as_str())
                .unwrap_or_else(appearance::theme::Theme::original)
                .resolved(self.draft.accent);
            self.previewed = Some((
                self.draft.accent,
                self.draft.theme.clone(),
                Arc::clone(&self.themes),
                Arc::new(appearance::theme::Published {
                    accent: self.draft.accent,
                    theme,
                }),
            ));
        }
        appearance::adopt(Snapshot {
            preferences: self.draft.clone(),
            theme: self
                .previewed
                .as_ref()
                .map(|(_, _, _, published)| Arc::clone(published)),
            ..self.saved.clone()
        });
    }

    pub(crate) fn adopt_catalogue(&mut self, themes: Arc<AvailableThemes>) {
        repository::adopt_available(Arc::clone(&themes));
        self.themes = themes;
        self.refresh_theme_samples();
        // Keep a surviving focus at its exact reference. A removed control
        // releases focus and in-flight pointer state rather than targeting a neighbour.
        let survives = |action: Action| match action {
            Action::Theme(reference) => self.themes.contains(reference.as_str()),
            _ => true,
        };
        self.focus = self.focus.filter(|action| survives(*action));
        self.hovered = self.hovered.filter(|action| survives(*action));
        self.pressed = self.pressed.filter(|action| survives(*action));
        self.adopt_preview();
    }

    pub fn unavailable_theme(&self) -> Option<String> {
        (!self.themes.contains(self.draft.theme.as_str())).then(|| {
            crate::localization::message(
                "theme-unavailable",
                &[("theme", self.draft.theme.as_str())],
            )
        })
    }

    pub fn theme_keeping_its_own_accent(&self) -> Option<String> {
        self.themes
            .resolve(self.draft.theme.as_str())
            .and_then(|theme| theme.keeps_own_accent.then_some(theme.label))
    }

    pub fn picker(&self, target: Target) -> &Picker {
        match target {
            Target::Primary => &self.primary_picker,
            Target::Background => &self.background_picker,
        }
    }

    fn picker_mut(&mut self, target: Target) -> &mut Picker {
        match target {
            Target::Primary => &mut self.primary_picker,
            Target::Background => &mut self.background_picker,
        }
    }

    pub fn hex_field(&self, target: Target) -> &Field {
        match target {
            Target::Primary => &self.primary_hex,
            Target::Background => &self.background_hex,
        }
    }

    fn hex_field_mut(&mut self, target: Target) -> &mut Field {
        match target {
            Target::Primary => &mut self.primary_hex,
            Target::Background => &mut self.background_hex,
        }
    }

    fn apply_color(&mut self, target: Target, rgb: [u8; 3]) {
        match target {
            Target::Primary => {
                self.draft.accent = Accent::from_rgb(rgb);
                self.refresh_theme_samples();
            }
            Target::Background => self.set_background(Background::Solid { rgb }),
        }
    }

    fn picked(&mut self, target: Target) {
        let rgb = self.picker(target).rgb();
        if target == Target::Primary || !self.raw_pending[2] {
            self.hex_field_mut(target).set(appearance::hex_rgb(rgb));
        }
        self.apply_color(target, rgb);
    }

    /// Applies typed hex digits to the picker and draft once valid; ignores incomplete input
    /// silently while typing.
    fn typed_color(&mut self, target: Target) {
        let Ok(rgb) = appearance::parse_rgb(self.hex_field(target).text()) else {
            return;
        };
        self.raw_pending[target_raw_index(target)] = false;
        self.picker_mut(target).set_rgb(rgb);
        self.apply_color(target, rgb);
    }

    /// Applies typed text size only when already in range (written == Some(*size)): layout scales
    /// with text_size, so clamping prefixes like "1" or "12" while typing "125" would jump the
    /// field mid-edit.
    fn typed_text_size(&mut self) {
        let written = self.text_size.format().read(self.text_size.text());
        if let Some(size) = self.text_size.typed().filter(|size| written == Some(*size)) {
            self.draft.text_size = TextSize::from_percent(percent(size));
        }
    }

    /// Clamps out-of-range sizes on field exit so displayed and saved values never diverge; leaves
    /// unparseable text in place with an error for correction.
    fn settle_text_size(&mut self) {
        let malformed = self
            .text_size
            .format()
            .read(self.text_size.text())
            .is_none();
        if self.text_size.is_wrong() {
            self.say_text_size_error();
        }
        if malformed {
            return;
        }
        self.text_size.commit();
        self.take_text_size();
    }

    fn take_text_size(&mut self) {
        self.raw_pending[3] = false;
        self.draft.text_size = TextSize::from_percent(percent(self.text_size.value()));
        self.adopt_preview();
    }

    pub fn text_size_layout(&self, area: Rect) -> number_field::Layout {
        number_field::Layout::new(
            area,
            &self.text,
            &self.text_size.format(),
            &NumberStyle::standard(),
        )
    }

    fn text_size_part(&self, layout: &layout::Layout, x: f64, y: f64) -> Option<Part> {
        let control = layout
            .controls
            .iter()
            .find(|control| control.action == Action::TextSize)?;
        self.text_size_layout(control.area).hit(x, y)
    }

    fn text_size_arrow(&self, layout: &layout::Layout, x: f64, y: f64) -> Option<Part> {
        self.text_size_part(layout, x, y)
            .filter(|part| matches!(part, Part::Up | Part::Down))
    }

    fn field_area(&self, action: Action, area: Rect) -> Rect {
        if action == Action::TextSize {
            self.text_size_layout(area).content
        } else {
            area.inset_xy(8, 0)
        }
    }

    /// Over the text size field the wheel steps it a notch at a time; anywhere else it scrolls the
    /// page by the pixel, or a notice being read by its lines.
    pub fn wheel_at(&mut self, x: f64, y: f64, wheel: Wheel) -> bool {
        if self.choosing() {
            return false;
        }
        let layout = layout::compute(self);
        if self.notice_details {
            let line = layout::notice_text(self, layout.body).line_height;
            return self.notice_scroll.wheel(
                wheel,
                theme::WHEEL_ROWS,
                f64::from(line),
                layout.extent,
            );
        }
        let row = theme::row_height();
        if !self.editing_blocked() && layout.hit(x, y) == Some(Action::TextSize) {
            let notches = if wheel.notches != 0 {
                wheel.notches
            } else {
                i32::try_from(wheel.distance(theme::WHEEL_ROWS, f64::from(row)).signum())
                    .unwrap_or(0)
            };
            if notches == 0 {
                return false;
            }
            self.text_size.wheel(notches);
            self.take_text_size();
            return true;
        }
        let notch = theme::WHEEL_ROWS * usize::try_from(row).unwrap_or(0);
        let moved = self.scroll.wheel(wheel, notch, 1.0, layout.extent);
        if moved {
            self.pressed = None;
        }
        moved
    }

    pub fn activate(&mut self, action: Action) {
        if !self.action_enabled(action) {
            return;
        }
        if action == Action::Notice {
            self.notice_details = true;
            self.notice_scroll.reset();
            return;
        }
        if action == Action::CloseNotice {
            self.notice_details = false;
            return;
        }
        // Clear prior notice before settling TextSize on focus exit, otherwise notice.clear() would
        // erase the validation error.
        self.notice.clear();
        if self.focus == Some(Action::TextSize)
            && !matches!(action, Action::TextSize | Action::Apply)
        {
            self.settle_text_size();
        }
        if action.group().is_some() && self.focus.and_then(Action::group) == action.group() {
            self.focus = Some(action);
        }
        match action {
            Action::Page(page) => self.show_page(page),
            Action::ThemePermissions => {
                self.review_theme = self
                    .requests_permissions()
                    .then(|| self.draft.theme.as_str().to_owned());
                return;
            }
            Action::Screen(index) => {
                self.screen = index.min(self.outputs.len().saturating_sub(1));
                self.all = false;
                self.show_draft();
            }
            Action::AllScreens => {
                if !self.editing_lock() {
                    // Read the currently viewed screen's background before toggling self.all, which
                    // changes what self.background() resolves to.
                    let background = self.background().clone();
                    self.all = !self.all;
                    if self.all {
                        self.draft.apply_to_all(background);
                    }
                }
            }
            Action::Scope(scope) => {
                self.scope = scope;
                self.show_draft();
            }
            Action::LockFollow => {
                // Seed Independent lock background from the current desktop background so unticking
                // LockFollow causes no immediate visual change.
                self.draft.lock_background = match self.draft.lock_background {
                    LockBackground::Desktop => {
                        LockBackground::Independent(self.background().clone())
                    }
                    LockBackground::Independent(_) => LockBackground::Desktop,
                };
                self.show_draft();
            }
            Action::Kind(kind) => {
                self.set_kind(kind);
                self.show_colors();
            }
            Action::Theme(reference) => {
                if self.themes.contains(reference.as_str()) {
                    self.draft.theme =
                        appearance::theme::ThemeName::new(reference.as_str()).unwrap_or_default();
                }
            }
            Action::Choose => self.open_chooser(),
            Action::Import => self.request(Operation::Import {
                path: self.path.text().to_owned(),
            }),
            Action::Placement(placement) => {
                let mut background = self.background().clone();
                if let Background::Image {
                    placement: held, ..
                } = &mut background
                {
                    *held = placement;
                    self.set_background(background);
                }
            }
            Action::CropLeft | Action::CropRight | Action::CropUp | Action::CropDown => {
                let mut background = self.background().clone();
                if let Background::Image { position, .. } = &mut background {
                    match action {
                        Action::CropLeft => position[0] = position[0].saturating_sub(100),
                        Action::CropRight => position[0] = (position[0] + 100).min(1000),
                        Action::CropUp => position[1] = position[1].saturating_sub(100),
                        _ => position[1] = (position[1] + 100).min(1000),
                    }
                    self.set_background(background);
                }
            }
            Action::ResetColor => {
                self.draft.accent = Accent::ORIGINAL;
                self.raw_pending[target_raw_index(Target::Primary)] = false;
                self.refresh_theme_samples();
                self.show_draft();
            }
            Action::ResetTextSize => {
                self.draft.text_size = TextSize::default();
                self.raw_pending[3] = false;
                self.text_size
                    .set_value(f64::from(self.draft.text_size.percent()));
            }
            Action::Font => {
                self.draft.interface_font = next(self.draft.interface_font, &InterfaceFont::ALL)
            }
            Action::Mono => {
                self.draft.monospace_font = next(self.draft.monospace_font, &MonospaceFont::ALL)
            }
            Action::Path
            | Action::TextSize
            | Action::PreviewField
            | Action::ColorHex(_)
            | Action::ColorSquare(_)
            | Action::ColorStrip(_) => self.focus = Some(action),
            Action::PreviewButton => {
                self.focus = Some(action);
                self.preview_clicks = self.preview_clicks.saturating_add(1);
            }
            Action::PreviewMenu => {
                self.focus = Some(action);
                self.preview_menu = !self.preview_menu;
            }
            Action::PreviewMenuItem => {
                self.preview_menu = false;
                self.preview_clicks = self.preview_clicks.saturating_add(1);
            }
            Action::Apply => self.save_preferences(),
            Action::Retry => self.retry(),
            Action::Notice | Action::CloseNotice => {}
        }
        self.adopt_preview();
    }

    /// Show another tab from its top, leaving the choices made on this one as they stand.
    fn show_page(&mut self, page: Page) {
        self.page = page;
        // A message being read in full stands in front of every tab.
        self.notice_details = false;
        self.scroll.reset();
        self.focus = None;
    }

    /// Show the tab the desktop asks for by `section`.
    pub(super) fn show_section(&mut self, section: &str) -> bool {
        let Some(page) = Page::of_section(section) else {
            return false;
        };
        self.activate(Action::Page(page));
        true
    }

    /// Show the tab a search result is on and give the keyboard to what it names, where the tab
    /// shows it now.
    pub(crate) fn reveal_setting(&mut self, setting: &str) -> bool {
        let Some(page) = Page::of_setting(setting) else {
            return false;
        };
        self.activate(Action::Page(page));
        let wanted = match setting {
            "Themes" => Action::theme(self.draft.theme.as_str()),
            "Wallpaper" | "Background picture" => Action::Kind(Kind::Picture),
            "Solid color background" => Action::Kind(Kind::Solid),
            // How it fits is asked only once there is a picture, which is chosen here.
            "How the picture fits the screen"
                if matches!(self.background(), Background::Image { .. }) =>
            {
                Action::Placement(Placement::Fill)
            }
            "How the picture fits the screen" => Action::Kind(Kind::Picture),
            "One background on every screen" => Action::AllScreens,
            "Desktop background" => Action::Scope(Scope::Desktop),
            "Lock screen background" => Action::Scope(Scope::Lock),
            "Accent color" | "Color strength and brightness" => {
                Action::ColorSquare(Target::Primary)
            }
            "Text size" => Action::TextSize,
            "Fonts" | "Interface text" => Action::Font,
            "Monospace font" => Action::Mono,
            _ => return true,
        };
        // The keys stand on the chosen answer of a row, as Tab puts them there: the one looked
        // for is beside it, and looking for it has chosen nothing.
        let controls = layout::command_controls(self);
        let shown = |action: &Action| controls.iter().any(|control| control.action == *action);
        self.focus = wanted
            .group()
            .and_then(|group| {
                controls
                    .iter()
                    .map(|control| control.action)
                    .find(|action| {
                        action.group() == Some(group) && self.selected(*action) == Some(true)
                    })
            })
            .or(Some(wanted))
            .filter(shown);
        self.reveal_focus();
        true
    }

    fn drag_color(&mut self, action: Action, x: f64, y: f64) -> bool {
        let layout = layout::compute(self);
        let Some(control) = layout
            .controls
            .iter()
            .find(|control| control.action == action)
        else {
            return false;
        };
        let area = control.area;
        match action {
            Action::ColorSquare(target) => {
                self.picker_mut(target).aim_square(area, x, y);
                self.picked(target);
            }
            Action::ColorStrip(target) => {
                self.picker_mut(target).aim_strip(area, y);
                self.picked(target);
            }
            _ => return false,
        }
        self.adopt_preview();
        true
    }

    fn reveal_focus(&mut self) {
        let layout = layout::compute(self);
        if let Some(control) = layout::command_controls(self)
            .iter()
            .find(|control| Some(control.action) == self.focus)
        {
            let start = (control.area.y - layout.body.y + self.scroll.pixels()).max(0) as usize;
            self.scroll
                .reveal(start, control.area.height.max(0) as usize, layout.extent);
        }
    }

    pub fn resized(&mut self, width: i32, height: i32) {
        self.width = width.max(1);
        self.height = height.max(1);
        let extent = layout::compute(self).extent;
        self.scroll.clamp(extent);
    }
    pub fn pointer_moved(&mut self, x: f64, y: f64) -> bool {
        if self.choosing() {
            return false;
        }
        if let Some(dragging) = self.dragging {
            self.drag_color(dragging, x, y);
            return true;
        }
        let layout = layout::compute(self);
        if self.page_scroll().held() {
            self.page_scroll().drag(layout.bar, x, y, layout.extent);
            return true;
        }
        let next = layout.hit(x, y);
        let part = if next == Some(Action::TextSize) {
            self.text_size_part(&layout, x, y)
        } else {
            None
        };
        let changed = self.hovered != next || self.text_size_hovered != part;
        self.hovered = next;
        self.text_size_hovered = part;
        changed
    }
    pub fn pointer_left(&mut self) -> bool {
        self.hovered = None;
        self.pressed = None;
        self.text_size_hovered = None;
        self.text_size_pressed = None;
        self.dragging = None;
        true
    }
    pub fn press(&mut self, x: f64, y: f64) -> bool {
        if self.choosing() {
            return false;
        }
        let layout = layout::compute(self);
        if self.page_scroll().press(layout.bar, x, y, layout.extent) {
            self.pressed = None;
            return true;
        }
        self.pressed = layout.hit(x, y);
        // Update colour pickers on press and drag rather than waiting for release so users can see
        // the colour while aiming.
        if let Some(pressed) = self.pressed.filter(|pressed| pressed.is_dragged()) {
            if !self.editing_blocked() {
                self.focus = Some(pressed);
                self.dragging = Some(pressed);
                self.drag_color(pressed, x, y);
            }
        }
        if let Some(part) = self
            .text_size_arrow(&layout, x, y)
            .filter(|_| !self.editing_blocked())
        {
            self.activate(Action::TextSize);
            self.text_size.press(part);
            self.text_size_pressed = Some(part);
            self.take_text_size();
        }
        true
    }
    pub fn release(&mut self, x: f64, y: f64) -> bool {
        if self.choosing() {
            return false;
        }
        if self.scroll.release() | self.notice_scroll.release() {
            return true;
        }
        if self.dragging.take().is_some() {
            self.pressed = None;
            return true;
        }
        let arrow = self.text_size_pressed.take().is_some();
        let pressed = self.pressed.take();
        if let Some(pressed) =
            pressed.filter(|pressed| Some(*pressed) == layout::compute(self).hit(x, y))
        {
            self.activate(pressed);
            let layout = layout::compute(self);
            if let Some(control) = layout
                .controls
                .iter()
                .find(|control| control.action == pressed)
                .filter(|_| !arrow && self.text_size_arrow(&layout, x, y).is_none())
            {
                let area = self.field_area(pressed, control.area);
                let index = self.field_of(pressed).map(|field| {
                    seeddesk_app_widgets::controls::field_index_at(
                        &self.text, field, area, x as i32,
                    )
                });
                if let (Some(index), Some(field)) = (index, self.field_mut(pressed)) {
                    field.place_caret(index, false);
                }
            }
        }
        true
    }

    pub(crate) fn field_of(&self, action: Action) -> Option<&Field> {
        match action {
            Action::Path => Some(&self.path),
            Action::TextSize => Some(self.text_size.field()),
            Action::PreviewField => Some(&self.preview_field),
            Action::ColorHex(target) => Some(self.hex_field(target)),
            _ => None,
        }
    }

    fn field_mut(&mut self, action: Action) -> Option<&mut Field> {
        match action {
            Action::Path => Some(&mut self.path),
            Action::TextSize => Some(self.text_size.field_mut()),
            Action::PreviewField => Some(&mut self.preview_field),
            Action::ColorHex(target) => Some(self.hex_field_mut(target)),
            _ => None,
        }
    }

    fn field_edited(&mut self) {
        match self.focus {
            Some(Action::Path) => self.raw_pending[0] = !self.path.text().trim().is_empty(),
            Some(Action::ColorHex(target)) => {
                self.raw_pending[target_raw_index(target)] = true;
                self.typed_color(target);
            }
            Some(Action::TextSize) => {
                self.raw_pending[3] = true;
                self.typed_text_size();
            }
            _ => {}
        }
        self.adopt_preview();
    }

    fn chosen(&mut self, answer: Answer) {
        match answer {
            Answer::Files { files, .. } => {
                let Some(path) = files.first() else {
                    return;
                };
                let Some(path) = path.to_str() else {
                    self.say_trouble(
                        "The picture's path cannot be read as Unicode. Rename or copy it to a path containing Unicode text, then choose it again.",
                        &[],
                    );
                    return;
                };
                self.path.set(path);
                self.raw_pending[0] = !self.path.text().trim().is_empty();
                self.activate(Action::Import);
            }
            Answer::Unavailable(reason) => self.notice.say(Words::trouble(reason)),
            Answer::Item { .. } | Answer::Cancelled => {}
        }
    }
    pub fn hovered_button_state(&self) -> Option<ButtonState> {
        if self.choosing() {
            return None;
        }
        self.hovered.map(|action| self.button_state(action))
    }
    /// What the scrollbar moves: the notice being read, or the page.
    fn page_scroll(&mut self) -> &mut ScrollView {
        if self.notice_details {
            &mut self.notice_scroll
        } else {
            &mut self.scroll
        }
    }
    pub fn scroll_by(&mut self, rows: isize) -> bool {
        if self.choosing() {
            return false;
        }
        if self.notice_details {
            let body = layout::compute(self).body;
            let extent = layout::notice_text(self, body).extent;
            self.notice_scroll.scroll_by(rows, extent);
            return true;
        }
        let extent = layout::compute(self).extent;
        let row = isize::try_from(theme::row_height()).unwrap_or(0);
        self.scroll.scroll_by(rows.saturating_mul(row), extent);
        true
    }
    pub fn key(&mut self, key: Key, modifiers: TextFieldModifiers, typed: Option<&str>) -> bool {
        if self.choosing() {
            return false;
        }
        let named = match key {
            Key::Enter => Some(seeddesk_app_widgets::keys::Key::Enter),
            Key::Escape => Some(seeddesk_app_widgets::keys::Key::Escape),
            _ => None,
        };
        if let Some(named) = named {
            let (press, symbol) = seeddesk_app_widgets::commands::press(named, typed, modifiers);
            if let Some(entry) = self.command_table().matching(&press, symbol) {
                self.run_table_command(entry.action);
                return true;
            }
        }
        if self.closed {
            return false;
        }
        if self.notice_details {
            match key {
                Key::Escape | Key::Enter => self.notice_details = false,
                Key::Down | Key::PageDown => {
                    self.scroll_by(3);
                }
                Key::Up | Key::PageUp => {
                    self.scroll_by(-3);
                }
                _ => {}
            }
            return true;
        }
        if matches!(key, Key::Tab(_)) {
            let controls = layout::command_controls(self);
            // A row of answers is one stop: Tab walks onto it, the keys
            // choose inside it, and Tab walks off it again.
            let mut stops: Vec<Action> = Vec::new();
            for control in controls
                .iter()
                .filter(|control| self.action_enabled(control.action))
            {
                let group = control.action.group();
                if group.is_none() || !stops.iter().any(|stop| stop.group() == group) {
                    stops.push(control.action);
                }
            }
            if !stops.is_empty() {
                if self.focus == Some(Action::TextSize) {
                    self.settle_text_size();
                }
                let focus = self.focus;
                let next = match stops.iter().position(|stop| {
                    Some(*stop) == focus
                        || (stop.group().is_some() && stop.group() == focus.and_then(Action::group))
                }) {
                    Some(index) if modifiers.shift => (index + stops.len() - 1) % stops.len(),
                    Some(index) => (index + 1) % stops.len(),
                    None if modifiers.shift => stops.len() - 1,
                    None => 0,
                };
                let stop = stops[next];
                self.focus = Some(match stop.group() {
                    Some(group) => controls
                        .iter()
                        .map(|control| control.action)
                        .find(|action| {
                            action.group() == Some(group) && self.selected(*action) == Some(true)
                        })
                        .unwrap_or(stop),
                    None => stop,
                });
                self.reveal_focus();
            }
            return true;
        }
        if self.editing_blocked() {
            return false;
        }
        if key == Key::Enter {
            if self.focus.is_some_and(|action| {
                matches!(
                    action,
                    Action::PreviewButton | Action::PreviewMenu | Action::PreviewMenuItem
                )
            }) {
                self.activate(self.focus.unwrap());
                return true;
            }
            // Enter inside PreviewField or ColorHex must not trigger Apply, since Apply commits
            // changes globally to all windows.
            if self
                .focus
                .is_some_and(|action| matches!(action, Action::PreviewField | Action::ColorHex(_)))
            {
                return true;
            }
            if self.focus == Some(Action::TextSize) {
                self.settle_text_size();
                self.adopt_preview();
                return true;
            }
            self.activate(if self.focus == Some(Action::Path) {
                Action::Import
            } else {
                self.focus
                    .filter(|action| !action.is_field())
                    .unwrap_or(Action::Apply)
            });
            return true;
        }
        if let Some(action) = self.focus.filter(|focus| focus.is_dragged()) {
            if let Some(step) = arrow_step(key) {
                self.step_picker(action, step);
                return true;
            }
        }
        if let Some(group) = self.focus.and_then(Action::group) {
            let answers = group.answers(&self.themes);
            let chosen = answers
                .iter()
                .position(|answer| self.selected(*answer) == Some(true));
            if let Some(index) =
                shared_key(key).and_then(|key| choice::key(key, typed, chosen, answers.len()))
            {
                if chosen != Some(index) {
                    self.activate(answers[index]);
                }
                self.focus = Some(answers[index]);
                self.reveal_focus();
                return true;
            }
        }
        if self.focus == Some(Action::TextSize) {
            if let Some(step) = shared_key(key).filter(|key| {
                matches!(
                    key,
                    keys::Key::Up | keys::Key::Down | keys::Key::PageUp | keys::Key::PageDown
                )
            }) {
                self.text_size.key(step);
                self.take_text_size();
                return true;
            }
        }
        if let Some(field) = self.focus.and_then(|focus| self.field_mut(focus)) {
            if let Key::Field(key) = key {
                field.key(key, modifiers);
            }
            if let Some(typed) =
                typed.filter(|_| !modifiers.control && !modifiers.alt && !modifiers.logo)
            {
                seeddesk_app_widgets::field_input::Host::insert_field_text(self, typed);
            }
            self.field_edited();
            return true;
        }
        match key {
            Key::Down | Key::PageDown => self.scroll_by(3),
            Key::Up | Key::PageUp => self.scroll_by(-3),
            _ => false,
        }
    }

    fn step_picker(&mut self, action: Action, step: [f64; 2]) {
        match action {
            Action::ColorSquare(target) => {
                self.picker_mut(target).step_square(step);
                self.picked(target);
            }
            Action::ColorStrip(target) => {
                self.picker_mut(target).step_strip(step);
                self.picked(target);
            }
            _ => {}
        }
        self.adopt_preview();
    }
    fn can_edit_field(&self) -> bool {
        !self.editing_blocked() && !self.notice_details && !self.choosing()
    }
}

fn target_raw_index(target: Target) -> usize {
    match target {
        Target::Primary => 1,
        Target::Background => 2,
    }
}

fn poll_receiver<T>(
    slot: &mut Option<mpsc::Receiver<Result<T, Failure>>>,
    disconnected: &'static str,
) -> Option<Result<T, Failure>> {
    let result = match slot.as_ref()?.try_recv() {
        Ok(value) => value,
        Err(mpsc::TryRecvError::Empty) => return None,
        Err(mpsc::TryRecvError::Disconnected) => Err(Failure::owned(disconnected, &[])),
    };
    *slot = None;
    Some(result)
}

fn arrow_step(key: Key) -> Option<[f64; 2]> {
    Some(match key {
        Key::Field(TextFieldKey::Left) => [-1.0, 0.0],
        Key::Field(TextFieldKey::Right) => [1.0, 0.0],
        Key::Up => [0.0, -1.0],
        Key::Down => [0.0, 1.0],
        _ => return None,
    })
}

fn next<T: Copy + PartialEq>(value: T, choices: &[T]) -> T {
    choices[(choices
        .iter()
        .position(|choice| *choice == value)
        .unwrap_or(0)
        + 1)
        % choices.len()]
}

impl seeddesk_app_widgets::field_input::Host for App {
    fn text_field(&self) -> Option<seeddesk_app_widgets::field_input::View<'_>> {
        if !self.can_edit_field() {
            return None;
        }
        let focus = self.focus?;
        let field = self.field_of(focus)?;
        let control = layout::compute(self)
            .controls
            .into_iter()
            .find(|c| c.action == focus)?;
        // Use field_area so hit-testing on TextSize stops short of its unit suffix and stepper
        // arrows.
        let area = self.field_area(focus, control.area);
        Some(seeddesk_app_widgets::controls::FieldStyle::standard().view(&self.text, field, area))
    }
    fn focus_text_field_at(&mut self, x: f64, y: f64) -> bool {
        if !self.can_edit_field() {
            return false;
        }
        let layout = layout::compute(self);
        match layout.hit(x, y).filter(|action| action.is_field()) {
            // The text size field's arrows are the window's to step it with;
            // only its line takes the press as a field.
            Some(Action::TextSize) if self.text_size_arrow(&layout, x, y).is_some() => false,
            Some(action) => {
                // Route field focus through activate() so shared text input gets the same
                // notice-clearing and TextSize-settling behavior.
                self.activate(action);
                true
            }
            None => false,
        }
    }
    fn text_field_mut(&mut self) -> Option<&mut Field> {
        if !self.can_edit_field() {
            return None;
        }
        let focus = self.focus?;
        self.field_mut(focus)
    }
    fn text_field_changed(&mut self) {
        self.field_edited();
    }
    fn insert_field_text(&mut self, text: &str) -> bool {
        if self.focus == Some(Action::TextSize) {
            return self.can_edit_field() && self.text_size.insert(text);
        }
        self.text_field_mut().is_some_and(|field| {
            field.text().len() + text.len() <= FIELD_LIMIT && field.insert(text)
        })
    }
}

#[cfg(test)]
#[path = "appearance_tests.rs"]
mod appearance_tests;

impl App {
    fn command_targets(&self) -> Vec<(Action, String)> {
        let mut targets: Vec<_> = [
            (Action::Choose, t("Choose picture")),
            (Action::Import, t("Import picture")),
            (Action::Apply, t("Apply appearance")),
            (Action::ResetColor, t("Reset color")),
            (Action::ResetTextSize, t("Reset text size")),
            (Action::AllScreens, t("All screens")),
            (Action::LockFollow, t("Lock screen follows desktop")),
            (Action::Font, t("Choose text font")),
            (Action::Mono, t("Choose monospace font")),
        ]
        .into_iter()
        .map(|(target, name)| (target, name.into()))
        .chain(
            Page::ALL
                .into_iter()
                .map(|p| (Action::Page(p), p.label().into())),
        )
        .chain(
            Scope::ALL
                .into_iter()
                .map(|v| (Action::Scope(v), v.label().into())),
        )
        .chain(
            Kind::ALL
                .into_iter()
                .map(|v| (Action::Kind(v), v.label().into())),
        )
        .collect();
        for control in layout::command_controls(self) {
            if !control.action.is_field()
                && !control.action.is_dragged()
                && !targets.iter().any(|(target, _)| *target == control.action)
            {
                targets.push((control.action, control.label));
            }
        }
        targets
    }
    pub fn command_table(&self) -> seeddesk_app_widgets::commands::Table<u32> {
        use seeddesk_app_drawing::icon::Common;
        use seeddesk_app_widgets::{
            commands::{Command, Shortcut, Table},
            keys::Key as Shared,
        };
        if self.choosing() {
            return Table::new([]);
        }
        let enter = if self.notice_details {
            Some(Action::CloseNotice)
        } else if self.focus == Some(Action::Path) {
            Some(Action::Import)
        } else if self.focus.is_some_and(Action::is_field) {
            None
        } else {
            Some(self.focus.unwrap_or(Action::Apply))
        };
        let mut table = Table::new(self.command_targets().into_iter().enumerate().map(
            |(i, (target, name))| {
                let mut entry = Command::new(i as u32, name, Common::Grip).enabled(
                    self.action_enabled(target)
                        && (!self.notice_details || target == Action::CloseNotice),
                );
                if Some(target) == enter {
                    entry = entry.shortcut(Shortcut::named(Shared::Enter).any_modifiers());
                }
                if target == Action::CloseNotice && self.notice_details {
                    entry = entry.shortcut(Shortcut::named(Shared::Escape).any_modifiers());
                }
                entry
            },
        ));
        let text_size =
            !self.editing_blocked() && !self.notice_details && self.focus == Some(Action::TextSize);
        let mut settle =
            Command::new(10_000, t("Apply text size"), Common::Save).enabled(text_size);
        if text_size {
            settle = settle.shortcut(Shortcut::named(Shared::Enter).any_modifiers());
        }
        table.commands.push(settle);
        table.commands.extend(
            [
                Command::new(10_002, t("Smaller text"), Common::Minus),
                Command::new(10_003, t("Larger text"), Common::Plus),
            ]
            .map(|entry| entry.enabled(!self.editing_blocked() && !self.notice_details)),
        );
        let leave_name = if text_size && self.text_size.clone().revert() {
            t("Restore text size")
        } else {
            t("Leave appearance control")
        };
        let mut leave = Command::new(10_001, leave_name, Common::Close)
            .enabled(!self.editing_blocked() && !self.notice_details);
        if !self.notice_details {
            leave = leave.shortcut(Shortcut::named(Shared::Escape).any_modifiers());
        }
        table.commands.push(leave);
        table
    }
    pub fn run_table_command(&mut self, action: u32) -> bool {
        if !self.command_table().get(action).is_some_and(|c| c.enabled) {
            return false;
        }
        if matches!(action, 10_002 | 10_003) {
            self.text_size.key(if action == 10_002 {
                keys::Key::Down
            } else {
                keys::Key::Up
            });
            self.take_text_size();
            return true;
        }
        if action == 10_001 {
            if self.focus == Some(Action::TextSize) {
                if self.text_size.revert() {
                    self.take_text_size();
                    return true;
                }
                self.settle_text_size();
            }
            self.focus = None;
            return true;
        }
        if action == 10_000 {
            self.settle_text_size();
            self.adopt_preview();
            return true;
        }
        let Some((target, _)) = self.command_targets().get(action as usize).cloned() else {
            return false;
        };
        self.activate(target);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pages::appearance::picker::Target;
    use seeddesk_settings_ui::test_support::{rect_centre, AppearanceGuard, CTRL, PLAIN, SHIFT};

    /// The page on its **Background** tab, where most of its controls are.
    fn app() -> App {
        appearance::adopt(Snapshot::default());
        let mut app = App::model(
            Text::new().unwrap(),
            Text::monospace().unwrap(),
            Snapshot::default(),
            None,
        );
        assert_eq!(app.page, Page::Themes, "the page opens on its themes");
        app.page = Page::Background;
        app
    }

    fn sized_app() -> App {
        let mut app = app();
        app.resized(900, 1400);
        app
    }

    fn output(
        name: &str,
        (x, y): (i32, i32),
        (width, height): (u32, u32),
        (pixel_width, pixel_height): (u32, u32),
        scale_percent: u32,
        selected: bool,
    ) -> Output {
        Output {
            name: name.into(),
            x,
            y,
            width,
            height,
            pixel_width,
            pixel_height,
            scale_percent,
            selected,
        }
    }

    #[test]
    fn the_magnifier_follows_the_control_with_the_keys_and_knows_one_scrolled_away() {
        use crate::page::Page as _;
        let _reset = AppearanceGuard::reset_to_default();
        let mut app = app();
        app.page = Page::Colors;
        app.resized(900, 420);
        let shown = layout::compute(&app).controls;
        let hidden = layout::command_controls(&app)
            .into_iter()
            .find(|control| !shown.iter().any(|one| one.action == control.action))
            .expect("a short window scrolls a control out of sight")
            .action;
        let visible = shown
            .iter()
            .find(|control| !matches!(control.action, Action::Page(_)))
            .expect("a control below the tabs")
            .clone();
        app.focus = Some(visible.action);
        let mut page = crate::pages::appearance::adapter::AppearancePage::from_app(app);
        let geometry = page.focus_geometry().expect("the page has a focus");
        assert!(geometry.valid(), "{geometry:?}");
        assert_eq!(geometry.target, format!("{:?}", visible.action));
        let area = geometry.rectangle.expect("the control is shown");
        let expected = visible.shown;
        assert_eq!(
            (area.x, area.y, area.width, area.height),
            (expected.x, expected.y, expected.width, expected.height)
        );
        page.app_mut().focus = Some(hidden);
        let geometry = page.focus_geometry().unwrap();
        assert!(
            geometry.offscreen && geometry.rectangle.is_none(),
            "{geometry:?}"
        );
        page.app_mut().focus = None;
        assert_eq!(page.focus_geometry(), None);
    }

    #[test]
    fn switching_background_kinds_restores_the_outgoing_saved_picture() {
        let picture = Background::Image {
            asset: "a".repeat(32),
            placement: Placement::Tile,
            position: [123, 876],
            backing: [17, 33, 91],
        };
        for kind in [Kind::Original, Kind::Solid] {
            let mut app = app();
            app.draft.apply_to_all(picture.clone());
            app.show_draft();
            app.activate(Action::Kind(kind));
            app.activate(Action::Kind(Kind::Picture));
            assert_eq!(app.kind, Kind::Picture);
            assert_eq!(app.background(), &picture);
        }
        let mut app = app();
        app.draft.lock_background = LockBackground::Independent(picture.clone());
        app.activate(Action::Scope(Scope::Lock));
        app.activate(Action::Kind(Kind::Original));
        app.activate(Action::Kind(Kind::Picture));
        assert_eq!(app.background(), &picture);
    }

    #[test]
    fn selecting_picture_without_a_previous_picture_keeps_the_background() {
        let mut app = app();
        app.activate(Action::Kind(Kind::Picture));
        assert_eq!(app.kind, Kind::Picture);
        assert_eq!(app.background(), &Background::BuiltIn);
    }

    #[test]
    fn choosing_a_picture_asks_file_explorer_and_waits_for_its_answer() {
        use seeddesk_app_services::file_question::{stand_in, Question};
        use std::os::unix::ffi::OsStringExt;
        let asked = std::rc::Rc::new(std::cell::RefCell::new(Vec::<Question>::new()));
        let kept = std::rc::Rc::clone(&asked);
        let _explorer = stand_in::answering(move |question| {
            kept.borrow_mut().push(question.clone());
            None
        });
        let mut app = app();
        app.activate(Action::Choose);
        assert!(app.choosing());
        let question = asked
            .borrow()
            .last()
            .cloned()
            .expect("File Explorer was asked");
        assert_eq!(question.purpose(), Purpose::Open);
        assert_eq!(question.heading(), "Choose a background picture");
        assert_eq!(question.verb(), "Choose picture");
        assert_eq!(question.folder(), Some(places::home().as_path()));
        assert!(app.command_table().commands.is_empty());
        assert!(!app.key(Key::Escape, PLAIN, None));
        app.activate(Action::Choose);
        assert_eq!(asked.borrow().len(), 1, "one question at a time");
        assert!(app.notice.is_trouble());

        assert!(stand_in::answer_waiting(Answer::Unavailable(
            "Unlock the desktop first.".to_owned()
        )));
        assert!(app.poll());
        assert!(!app.choosing());
        assert_eq!(app.notice.text(), "Unlock the desktop first.");

        app.activate(Action::Choose);
        let unreadable =
            std::path::PathBuf::from(std::ffi::OsString::from_vec(b"/\xff.png".to_vec()));
        assert!(stand_in::answer_waiting(Answer::Files {
            files: vec![unreadable],
            replace: Vec::new(),
            filter: 0,
        }));
        assert!(app.poll());
        assert!(app.notice.text().contains("Unicode"), "{:?}", app.notice);
        assert!(app.path.text().is_empty(), "nothing was handed on");
    }

    #[test]
    fn text_size_commands_step_the_number_and_busy_commands_leave_it_alone() {
        let mut app = app();
        assert!(app.run_table_command(10_003));
        assert_eq!(app.draft.text_size, TextSize::from_percent(105));
        assert!(app.run_table_command(10_002));
        assert_eq!(app.draft.text_size, TextSize::default());
        app.busy = true;
        assert!(!app.run_table_command(10_003));
        assert_eq!(app.draft.text_size, TextSize::default());
        assert_eq!(
            appearance::current().preferences.text_size,
            TextSize::default()
        );
    }

    fn screens(app: &mut App) {
        app.outputs = vec![
            output("card1-DP-1", (0, 0), (1920, 1080), (1920, 1080), 100, true),
            output(
                "card1-DP-2",
                (1920, 200),
                (2560, 1440),
                (2560, 1440),
                100,
                false,
            ),
        ];
    }

    #[track_caller]
    fn control_area(app: &App, action: Action) -> Rect {
        crate::pages::appearance::layout::compute(app)
            .controls
            .iter()
            .find(|control| control.action == action)
            .unwrap_or_else(|| panic!("{action:?} is a visible control"))
            .area
    }

    fn click(app: &mut App, (x, y): (f64, f64)) {
        app.pointer_moved(x, y);
        app.press(x, y);
        app.release(x, y);
    }

    #[track_caller]
    fn press(app: &mut App, action: Action) {
        click(app, rect_centre(control_area(app, action)));
    }

    #[test]
    fn edits_through_the_shared_text_input_reach_the_preview_as_they_are_typed() {
        use seeddesk_app_widgets::field_input::{Clipboard, Input};
        let _reset = AppearanceGuard::reset_to_default();
        let mut app = sized_app();
        press(&mut app, Action::Page(Page::Colors));
        let mut input = Input::new(Clipboard::default());
        input.focus(&mut app, true);
        let reach = |app: &mut App, input: &mut Input, action: Action| {
            let (x, y) = rect_centre(control_area(app, action));
            assert!(input.press(app, x, y, false), "{action:?} takes the press");
            assert!(input.release(app));
            assert_eq!(app.focus, Some(action));
        };

        reach(&mut app, &mut input, Action::ColorHex(Target::Primary));
        assert!(input.key(&mut app, 0x61, None, CTRL));
        assert!(input.key(&mut app, 0x23, Some("#1a2b3c"), PLAIN));
        assert_eq!(app.primary_hex.text(), "#1a2b3c");
        assert_eq!(app.draft.accent, Accent::from_rgb([0x1a, 0x2b, 0x3c]));

        reach(&mut app, &mut input, Action::TextSize);
        assert!(input.key(&mut app, 0x61, None, CTRL));
        assert!(input.key(&mut app, 0x31, Some("120"), PLAIN));
        assert_eq!(app.draft.text_size, TextSize::from_percent(120));
        assert!(input.key(&mut app, 0xff08, None, PLAIN));
        assert_eq!(app.text_size.text(), "12");
        assert_eq!(app.draft.text_size, TextSize::from_percent(120));
        reach(&mut app, &mut input, Action::PreviewField);
        assert_eq!(app.draft.text_size, TextSize::from_percent(12));
        assert_eq!(
            app.text_size.text(),
            app.draft.text_size.percent().to_string()
        );

        let room = FIELD_LIMIT - app.preview_field.text().len();
        assert!(input.key(&mut app, 0x78, Some(&"x".repeat(room)), PLAIN));
        assert_eq!(app.preview_field.text().len(), FIELD_LIMIT);
        input.key(&mut app, 0x79, Some("y"), PLAIN);
        assert_eq!(app.preview_field.text().len(), FIELD_LIMIT);

        app.busy = true;
        assert!(!input.key(&mut app, 0x7a, Some("z"), PLAIN));
        assert_eq!(app.preview_field.text().len(), FIELD_LIMIT);
    }

    #[test]
    fn appearance_migration_keeps_the_exact_draft_local_until_the_service_saves_it() {
        let _reset = AppearanceGuard::reset_to_default();
        let mut app = sized_app();
        screens(&mut app);
        let before = app.saved.clone();
        press(&mut app, Action::Page(Page::Colors));
        press(&mut app, Action::ColorHex(Target::Primary));
        app.primary_hex.set("#b89df6");
        app.field_edited();
        press(&mut app, Action::TextSize);
        app.text_size.field_mut().set("130");
        app.field_edited();
        press(&mut app, Action::Font);
        press(&mut app, Action::Font);
        press(&mut app, Action::Mono);
        assert_eq!(app.draft.accent, Accent::from_rgb([184, 157, 246]));
        assert_eq!(app.draft.text_size, TextSize::from_percent(130));
        assert_eq!(app.draft.interface_font, InterfaceFont::Serif);
        assert_eq!(app.draft.monospace_font, MonospaceFont::Bold);
        assert_eq!(appearance::current().preferences, app.draft);
        assert_eq!(
            app.saved, before,
            "a local preview became the saved preference"
        );
        assert!(
            app.response.is_none(),
            "editing sent a mutation before Apply"
        );
        let draft = app.draft.clone();

        // The service is tested end to end by the headless session. Here the
        // window receives its real response channel, so only its handling of
        // a completed failure/success is controlled by the application test.
        let answer = |app: &mut App, reply| {
            let (sender, receiver) = mpsc::sync_channel(1);
            app.response = Some(receiver);
            app.busy = true;
            sender.send(Ok(reply)).unwrap();
            assert!(app.poll());
            assert!(!app.busy);
        };
        answer(
            &mut app,
            Reply::Unavailable {
                reason: "The image could not be opened.".into(),
            },
        );
        assert_eq!(
            app.saved, before,
            "an import failure replaced the committed choice"
        );
        assert_eq!(
            app.draft, draft,
            "an import failure replaced the local preview"
        );
        assert!(app.notice.is_trouble());
        assert!(app.notice.text().contains("could not be opened"));
        let saved = Snapshot {
            revision: before.revision + 1,
            preferences: draft,
            ..before
        };
        assert!(app.begin_apply(app.saved.revision, saved.preferences.clone()));
        answer(
            &mut app,
            Reply::Saved {
                snapshot: saved.clone(),
            },
        );
        assert_eq!(app.saved, saved);
        assert_eq!(app.draft, saved.preferences);
        assert!(
            app.notice.is_empty(),
            "success must not be written into the failure band"
        );
    }

    #[test]
    fn edits_are_local_and_each_screen_and_the_lock_screen_keep_their_own_choice() {
        let _reset = AppearanceGuard::reset_to_default();
        let mut app = sized_app();
        screens(&mut app);
        press(&mut app, Action::Kind(Kind::Solid));
        assert!(matches!(
            app.draft.background_for("card1-DP-1", false),
            Background::Solid { .. }
        ));
        assert_eq!(
            app.draft.background_for("card1-DP-2", false),
            &Background::BuiltIn,
            "one screen's choice is not every screen's"
        );
        assert_eq!(app.saved, Snapshot::default(), "nothing was saved");

        press(&mut app, Action::AllScreens);
        assert!(app.draft.outputs.is_empty());
        assert_eq!(
            app.draft
                .background_for("a-screen-nobody-has-plugged-in-yet", false),
            app.background()
        );

        press(&mut app, Action::Scope(Scope::Lock));
        assert!(!crate::pages::appearance::layout::compute(&app)
            .controls
            .iter()
            .any(|control| control.action == Action::AllScreens));
        press(&mut app, Action::LockFollow);
        assert_eq!(
            app.draft.background_for("card1-DP-1", true),
            app.draft.background_for("card1-DP-1", false),
            "giving the lock screen its own background changes nothing by itself"
        );
        press(&mut app, Action::Kind(Kind::Original));
        assert_eq!(
            app.draft.background_for("card1-DP-1", true),
            &Background::BuiltIn
        );
        assert!(matches!(
            app.draft.background_for("card1-DP-1", false),
            Background::Solid { .. }
        ));
        press(&mut app, Action::LockFollow);
        assert_eq!(
            app.draft.background_for("card1-DP-1", true),
            app.draft.background_for("card1-DP-1", false)
        );
    }

    #[test]
    fn the_screens_are_drawn_where_they_stand_and_pointing_at_one_chooses_it() {
        let _reset = AppearanceGuard::reset_to_default();
        let mut app = sized_app();
        screens(&mut app);
        let map = crate::pages::appearance::layout::compute(&app).screens;
        assert_eq!(map.tiles.len(), 2);
        assert!(
            map.tiles[0].right() <= map.tiles[1].x,
            "the screen on the left is drawn on the left: {:?}",
            map.tiles
        );
        assert!(
            map.tiles[1].y > map.tiles[0].y,
            "the screen standing lower is drawn lower"
        );
        assert!(
            map.tiles[1].width > map.tiles[0].width && map.tiles[1].height > map.tiles[0].height,
            "the larger screen is drawn larger"
        );
        for tile in &map.tiles {
            assert!(
                map.area.intersect(*tile) == *tile,
                "a screen is inside the map"
            );
        }
        // A desktop laid out far from the origin is still drawn where it
        // stands, and the arithmetic that finds its extent is not the thing
        // that gives out.
        let mut distant = app.outputs.clone();
        distant[0].x = i32::MIN / 2;
        distant[1].x = i32::MAX / 2;
        let held = std::mem::replace(&mut app.outputs, distant);
        let far = crate::pages::appearance::layout::compute(&app).screens;
        assert_eq!(far.tiles.len(), 2);
        for tile in &far.tiles {
            assert_eq!(far.area.intersect(*tile), *tile, "{tile:?} left the map");
            assert!(tile.width >= 1 && tile.height >= 1, "{tile:?} is pointable");
        }
        assert!(far.tiles[0].right() <= far.tiles[1].x);
        app.outputs = held;

        assert_eq!(app.screen, 0);
        press(&mut app, Action::Screen(1));
        assert_eq!(app.screen, 1);
        assert!(!app.all);
        assert_eq!(
            app.selected_output().map(|output| output.name.as_str()),
            Some("card1-DP-2")
        );
    }

    #[test]
    fn a_scaled_screen_is_named_by_its_own_pixels_and_drawn_by_its_room() {
        let _reset = AppearanceGuard::reset_to_default();
        let mut app = sized_app();
        app.outputs = vec![
            output("card1-DP-1", (0, 0), (1920, 1080), (3840, 2160), 200, true),
            output(
                "card1-DP-2",
                (1920, 0),
                (1920, 1080),
                (1920, 1080),
                100,
                false,
            ),
        ];
        assert_eq!(
            crate::pages::appearance::layout::screen_label(&app, 0),
            "Screen 1 · 3840×2160"
        );
        assert_eq!(
            crate::pages::appearance::layout::screen_label(&app, 1),
            "Screen 2 · 1920×1080"
        );
        let map = crate::pages::appearance::layout::compute(&app).screens;
        assert_eq!(
            (map.tiles[0].width, map.tiles[0].height),
            (map.tiles[1].width, map.tiles[1].height),
            "two screens taking the same room are drawn the same size"
        );
    }

    #[test]
    fn the_desktop_or_lock_screen_choice_stands_above_the_box_it_decides() {
        let _reset = AppearanceGuard::reset_to_default();
        let mut app = sized_app();
        screens(&mut app);
        let top_of = |app: &App, action: Action| control_area(app, action).y;
        let layout = crate::pages::appearance::layout::compute(&app);
        let heading = layout
            .headings
            .iter()
            .find(|heading| heading.text == "Change the background of")
            .expect("the choice is headed")
            .area;
        let map = layout.screens.area;
        let all = top_of(&app, Action::AllScreens);
        assert!(map.bottom() <= heading.y, "the screens stay on top");
        assert!(heading.bottom() <= top_of(&app, Action::Scope(Scope::Desktop)));
        assert_eq!(
            top_of(&app, Action::Scope(Scope::Desktop)),
            top_of(&app, Action::Scope(Scope::Lock))
        );
        assert!(
            top_of(&app, Action::Scope(Scope::Desktop)) < all,
            "the choice stands above the box"
        );
        press(&mut app, Action::Scope(Scope::Lock));
        assert_eq!(
            top_of(&app, Action::LockFollow),
            all,
            "the lock screen's box takes the desktop's box's place"
        );
    }

    #[test]
    fn the_primary_color_is_picked_freely_and_reset_in_one_press() {
        let _reset = AppearanceGuard::reset_to_default();
        let mut app = sized_app();
        press(&mut app, Action::Page(Page::Colors));
        assert!(app.draft.accent.is_original());

        let square = control_area(&app, Action::ColorSquare(Target::Primary));
        app.press(f64::from(square.right() - 1), f64::from(square.y));
        let corner = app.draft.accent.chosen_rgb().expect("a colour was chosen");
        assert_eq!(app.primary_hex.text(), appearance::hex_rgb(corner));
        app.pointer_moved(
            f64::from(square.x + square.width / 2),
            f64::from(square.bottom() - 1),
        );
        let dragged = app.draft.accent.chosen_rgb().expect("a colour was chosen");
        assert_ne!(dragged, corner);
        app.release(0.0, 0.0);

        press(&mut app, Action::ColorHex(Target::Primary));
        app.key(Key::Field(TextFieldKey::SelectAll), CTRL, None);
        app.key(Key::Character, PLAIN, Some("#1a2b3c"));
        assert_eq!(app.draft.accent, Accent::from_rgb([26, 43, 60]));
        assert_eq!(app.primary_picker.rgb(), [26, 43, 60]);

        press(&mut app, Action::ResetColor);
        assert!(app.draft.accent.is_original());
        assert_eq!(
            app.primary_hex.text(),
            appearance::hex_rgb(appearance::ORIGINAL_ACCENT_RGB)
        );
    }

    #[test]
    fn the_text_size_is_any_number_in_range_and_settles_what_it_is_given() {
        let _reset = AppearanceGuard::reset_to_default();
        let mut app = sized_app();
        press(&mut app, Action::Page(Page::Colors));
        assert_eq!(app.text_size.text(), "100");

        press(&mut app, Action::TextSize);
        app.key(Key::Field(TextFieldKey::SelectAll), CTRL, None);
        app.key(Key::Character, PLAIN, Some("1"));
        assert_eq!(
            app.draft.text_size,
            TextSize::default(),
            "a number still being typed is not a size the window jumps to"
        );
        app.key(Key::Character, PLAIN, Some("2"));
        assert_eq!(app.draft.text_size, TextSize::default());
        app.key(Key::Character, PLAIN, Some("5"));
        assert_eq!(app.draft.text_size, TextSize::from_percent(125));
        app.key(Key::Character, PLAIN, Some("x%"));
        assert_eq!(
            app.text_size.text(),
            "125",
            "the field takes only what a number holds"
        );

        app.key(Key::Field(TextFieldKey::SelectAll), CTRL, None);
        app.key(Key::Character, PLAIN, Some("900"));
        assert_eq!(app.draft.text_size, TextSize::from_percent(125));
        app.key(Key::Enter, PLAIN, None);
        assert_eq!(app.draft.text_size, TextSize::LARGEST);
        assert_eq!(app.text_size.text(), TextSize::MAXIMUM_PERCENT.to_string());
        assert_eq!(app.focus, Some(Action::TextSize), "Enter keeps the keys");

        app.key(Key::Field(TextFieldKey::SelectAll), CTRL, None);
        app.key(Key::Character, PLAIN, Some("80"));
        assert_eq!(app.draft.text_size, TextSize::from_percent(80));
        app.key(Key::Escape, PLAIN, None);
        assert_eq!(app.text_size.text(), "130");
        assert_eq!(app.draft.text_size, TextSize::LARGEST);
        assert_eq!(app.focus, Some(Action::TextSize));
        app.key(Key::Escape, PLAIN, None);
        assert_eq!(app.focus, None);

        press(&mut app, Action::TextSize);
        app.key(Key::Down, PLAIN, None);
        assert_eq!(app.draft.text_size, TextSize::from_percent(125));
        app.key(Key::PageDown, PLAIN, None);
        assert_eq!(app.draft.text_size, TextSize::from_percent(115));
        app.key(Key::Up, PLAIN, None);
        assert_eq!(app.draft.text_size, TextSize::from_percent(120));
        for _ in 0..3 {
            app.key(Key::PageUp, PLAIN, None);
        }
        assert_eq!(app.draft.text_size, TextSize::LARGEST);
        assert_eq!(app.text_size.text(), "130");

        // Checks stepper arrows step once, clamp at bounds, and are left to the window by shared
        // text input (outside the editable line).
        let field = |app: &App| app.text_size_layout(control_area(app, Action::TextSize));
        let up = rect_centre(field(&app).up);
        click(&mut app, up);
        assert_eq!(
            app.draft.text_size,
            TextSize::LARGEST,
            "the top arrow goes no further"
        );
        let down = rect_centre(field(&app).down);
        click(&mut app, down);
        assert_eq!(app.draft.text_size, TextSize::from_percent(125));
        let mut input = seeddesk_app_widgets::field_input::Input::new(
            seeddesk_app_widgets::field_input::Clipboard::default(),
        );
        input.focus(&mut app, true);
        let (x, y) = rect_centre(field(&app).down);
        assert!(
            !input.press(&mut app, x, y, false),
            "an arrow is not the field's line"
        );
        click(&mut app, (x, y));
        assert_eq!(app.draft.text_size, TextSize::from_percent(120));
        assert_eq!(app.focus, Some(Action::TextSize));

        // The wheel over the field steps it, turned away from the person to
        // raise it.
        let (x, y) = rect_centre(field(&app).content);
        assert!(app.wheel_at(x, y, Wheel::notches(-1)));
        assert_eq!(app.draft.text_size, TextSize::from_percent(125));
        assert!(app.wheel_at(x, y, Wheel::notches(2)));
        assert_eq!(app.draft.text_size, TextSize::from_percent(115));
        assert_eq!(
            app.scroll.offset(),
            0,
            "over the field the wheel does not scroll"
        );

        press(&mut app, Action::ResetTextSize);
        assert_eq!(app.draft.text_size, TextSize::default());
        assert_eq!(app.text_size.text(), "100");

        press(&mut app, Action::TextSize);
        app.key(Key::Field(TextFieldKey::SelectAll), CTRL, None);
        app.key(Key::Character, PLAIN, Some("1 2"));
        assert_eq!(app.text_size.text(), "1 2");
        press(&mut app, Action::Font);
        assert!(app.notice.text().contains("text size"), "{:?}", app.notice);
        assert_eq!(app.draft.text_size, TextSize::default());
        assert_eq!(app.text_size.text(), "1 2");
        assert!(app.raw_pending[3]);
        assert!(matches!(app.preclose(), crate::page::Preclose::Unsaved(_)));

        app.resized(900, 700);
        let body = crate::pages::appearance::layout::compute(&app).body;
        let before = app.draft.text_size;
        assert!(app.wheel_at(
            f64::from(body.x + 2),
            f64::from(body.y + 2),
            Wheel::notches(1)
        ));
        assert!(app.scroll.offset() > 0);
        assert_eq!(app.draft.text_size, before);
    }

    #[test]
    fn a_row_of_answers_is_one_tab_stop_and_its_keys_choose_inside_it() {
        let _reset = AppearanceGuard::reset_to_default();
        let mut app = sized_app();
        screens(&mut app);
        let tab = |app: &mut App| {
            app.key(Key::Tab(false), PLAIN, None);
            app.focus.expect("Tab lands on a control")
        };
        let first = tab(&mut app);
        let mut stops = vec![first];
        loop {
            let next = tab(&mut app);
            if next == first {
                break;
            }
            stops.push(next);
            assert!(stops.len() < 64, "Tab comes round to where it started");
        }
        assert!(stops.contains(&Action::Scope(Scope::Desktop)), "{stops:?}");
        assert!(
            !stops.contains(&Action::Scope(Scope::Lock)),
            "the scope row is one stop: {stops:?}"
        );
        assert_eq!(
            stops
                .iter()
                .filter(|stop| matches!(stop, Action::Kind(_)))
                .count(),
            1,
            "{stops:?}"
        );
        assert!(
            stops.contains(&Action::Kind(Kind::Original)),
            "the keys land on the chosen answer: {stops:?}"
        );

        let reach = |app: &mut App, group: Group| {
            for _ in 0..64 {
                if app.focus.and_then(Action::group) == Some(group) {
                    return;
                }
                app.key(Key::Tab(false), PLAIN, None);
            }
            panic!("Tab never reached the {group:?} row");
        };
        reach(&mut app, Group::Kind);
        assert_eq!(app.focus, Some(Action::Kind(Kind::Original)));
        let right = Key::Field(TextFieldKey::Right);
        assert!(app.key(right, PLAIN, None));
        assert_eq!(app.kind, Kind::Picture);
        assert_eq!(
            app.focus,
            Some(Action::Kind(Kind::Picture)),
            "the keys stay with the chosen answer"
        );
        app.key(Key::Field(TextFieldKey::End), PLAIN, None);
        assert_eq!(app.kind, Kind::Solid);
        assert!(matches!(app.background(), Background::Solid { .. }));
        app.key(right, PLAIN, None);
        assert_eq!(app.kind, Kind::Solid, "the arrows stop at the last answer");
        app.key(Key::Character, PLAIN, Some(" "));
        assert_eq!(
            app.kind,
            Kind::Original,
            "Space comes round to the first answer"
        );
        assert_eq!(app.background(), &Background::BuiltIn);
        app.key(Key::Down, PLAIN, None);
        assert_eq!(app.kind, Kind::Picture);
        app.key(Key::Up, PLAIN, None);
        assert_eq!(app.kind, Kind::Original);
        assert_eq!(
            app.scroll.offset(),
            0,
            "the arrows chose rather than scrolled"
        );
        app.key(Key::Field(TextFieldKey::End), PLAIN, None);
        assert_eq!(app.kind, Kind::Solid);

        app.key(Key::Tab(true), SHIFT, None);
        assert_ne!(app.focus.and_then(Action::group), Some(Group::Kind));
        app.key(Key::Tab(false), PLAIN, None);
        assert_eq!(app.focus, Some(Action::Kind(Kind::Solid)));

        reach(&mut app, Group::Scope);
        assert_eq!(app.focus, Some(Action::Scope(Scope::Desktop)));
        app.key(right, PLAIN, None);
        assert_eq!(app.scope, Scope::Lock);
        assert!(crate::pages::appearance::layout::compute(&app)
            .controls
            .iter()
            .any(|control| control.action == Action::LockFollow));
        press(&mut app, Action::Scope(Scope::Desktop));
        assert_eq!(app.scope, Scope::Desktop);
        assert_eq!(app.focus, Some(Action::Scope(Scope::Desktop)));
    }

    #[test]
    fn every_visible_control_stays_inside_the_smallest_window_at_every_text_size() {
        let _reset = AppearanceGuard::reset_to_default();
        let mut app = app();
        screens(&mut app);
        let (width, height) = (
            crate::pages::appearance::theme::MINIMUM_WIDTH as i32,
            crate::pages::appearance::theme::MINIMUM_HEIGHT as i32,
        );
        for size in TextSize::CHECKED {
            for interface_font in InterfaceFont::ALL {
                app.draft.text_size = size;
                app.draft.interface_font = interface_font;
                appearance::adopt(Snapshot {
                    preferences: app.draft.clone(),
                    ..Snapshot::default()
                });
                app.resized(width, height);
                for page in Page::ALL {
                    app.page = page;
                    app.scroll = ScrollView::new();
                    let maximum = crate::pages::appearance::layout::compute(&app)
                        .extent
                        .furthest();
                    let mut seen = Vec::new();
                    for scroll in (0..=maximum).step_by(8).chain([maximum]) {
                        app.scroll = ScrollView::at(scroll);
                        let layout = crate::pages::appearance::layout::compute(&app);
                        for control in &layout.controls {
                            assert!(
                                control.shown.x >= 0 && control.shown.y >= 0,
                                "{:?} at {size:?} {page:?} scroll {scroll}",
                                control.action
                            );
                            assert!(
                                !control.scrolls
                                    || control.area.right() <= layout.bar.track.x
                                        && control.shown.y >= layout.body.y
                                        && control.shown.bottom() <= layout.body.bottom(),
                                "{:?} at {size:?} {page:?} scroll {scroll}",
                                control.action
                            );
                            assert!(
                                control.shown.right() <= width && control.shown.bottom() <= height,
                                "{:?} at {size:?} {page:?} scroll {scroll}",
                                control.action
                            );
                            let (x, y) = rect_centre(control.shown);
                            assert_eq!(
                                layout.hit(x, y),
                                Some(control.action),
                                "{:?} at {size:?} {page:?} scroll {scroll}",
                                control.action
                            );
                            seen.push(control.action);
                        }
                    }
                    assert!(seen.contains(&Action::Apply));
                    match page {
                        Page::Themes => {
                            assert!(Group::Theme
                                .answers(&app.themes)
                                .iter()
                                .all(|theme| seen.contains(theme)));
                            assert!(seen.contains(&Action::PreviewField));
                        }
                        Page::Background => {
                            assert!(Kind::ALL
                                .iter()
                                .all(|kind| seen.contains(&Action::Kind(*kind))));
                            assert!(seen.contains(&Action::Screen(0)));
                        }
                        Page::Colors => {
                            assert!(
                                seen.contains(&Action::ColorSquare(Target::Primary))
                                    && seen.contains(&Action::TextSize)
                                    && seen.contains(&Action::Font)
                                    && seen.contains(&Action::Mono)
                                    && seen.contains(&Action::PreviewField)
                            );
                        }
                    }
                }
            }
        }
    }

    /// Tests initial 660px viewport height (900x700 window minus title bar, <672px with margin);
    /// catches controls/placement options pushed off-screen or overlapped below Apply at scroll 0,
    /// which scroll-walking tests miss.
    #[test]
    fn what_each_page_is_for_is_on_the_screen_without_scrolling() {
        let _reset = AppearanceGuard::reset_to_default();
        let visible = |app: &App, wanted: &[Action], what: &str| {
            let layout = crate::pages::appearance::layout::compute(app);
            for action in wanted {
                assert!(
                    layout
                        .controls
                        .iter()
                        .any(|control| control.action == *action && control.shown == control.area),
                    "{what}: {action:?} is under the fold at {}x{}",
                    app.width,
                    app.height
                );
            }
        };
        let picture = Background::Image {
            asset: "a".repeat(32),
            placement: Placement::Fill,
            position: [500, 500],
            backing: [0, 0, 0],
        };
        for all in [false, true] {
            let mut app = app();
            screens(&mut app);
            app.resized(900, 660);
            app.all = all;
            app.draft.apply_to_all(picture.clone());
            app.kind = Kind::Picture;
            visible(
                &app,
                &[
                    Action::Kind(Kind::Picture),
                    Action::Path,
                    Action::Import,
                    Action::Placement(Placement::Fill),
                    Action::Placement(Placement::Tile),
                    Action::CropLeft,
                    Action::CropDown,
                    Action::Apply,
                ],
                "a picture's placement",
            );

            app.activate(Action::Kind(Kind::Solid));
            visible(
                &app,
                &[
                    Action::ColorSquare(Target::Background),
                    Action::ColorHex(Target::Background),
                ],
                "a solid colour",
            );

            app.activate(Action::Scope(Scope::Lock));
            visible(
                &app,
                &[
                    Action::LockFollow,
                    Action::Kind(Kind::Original),
                    Action::Apply,
                ],
                "the lock screen",
            );
        }

        // Every theme SeedDesk ships with, in the room the page has as the window opens.
        let mut app = app();
        app.resized(1027, 733);
        app.page = Page::Themes;
        let themes = Group::Theme.answers(&app.themes);
        visible(&app, &themes, "the themes");

        // Colours and text, at both ends of the text sizes, because the
        // acceptance scenario sets the largest size and then still has the
        // fonts to change on the same page.
        for size in TextSize::CHECKED {
            let mut app = self::app();
            app.draft.text_size = size;
            appearance::adopt(Snapshot {
                preferences: app.draft.clone(),
                ..Snapshot::default()
            });
            app.resized(900, 660);
            app.page = Page::Colors;
            visible(
                &app,
                &[
                    Action::ColorSquare(Target::Primary),
                    Action::ColorHex(Target::Primary),
                    Action::ResetColor,
                    Action::TextSize,
                    Action::ResetTextSize,
                    Action::Font,
                    Action::Mono,
                    Action::Apply,
                ],
                &format!("colours and text at {size:?}"),
            );
        }
    }

    #[test]
    fn preview_controls_and_error_details_are_local_keyboard_targets() {
        let _reset = AppearanceGuard::reset_to_default();
        let mut app = sized_app();
        app.page = Page::Colors;
        app.focus = Some(Action::PreviewButton);
        app.key(Key::Enter, PLAIN, None);
        assert_eq!(app.preview_clicks, 1);
        assert!(app.response.is_none());
        app.focus = Some(Action::PreviewField);
        app.key(Key::Character, PLAIN, Some("é文"));
        assert!(app.preview_field.text().contains("é文"));
        app.notice.say(Words::trouble(
            "Read the complete storage error without losing the current choices.".repeat(400),
        ));
        app.activate(Action::Notice);
        assert!(app.notice_details);
        app.key(Key::PageDown, PLAIN, None);
        assert_eq!(app.notice_scroll.offset(), 3);
        app.scroll_by(isize::MAX);
        let body = crate::pages::appearance::layout::compute(&app).body;
        let notice = crate::pages::appearance::layout::notice_text(&app, body);
        assert!(notice.extent.scrolls());
        assert_eq!(app.notice_scroll.offset(), notice.extent.furthest());
        app.key(Key::Escape, PLAIN, None);
        assert!(!app.notice_details);
        assert!(!app.notice.is_empty());
    }

    #[test]
    fn choosing_a_theme_previews_it_and_apply_writes_it_while_original_writes_nothing() {
        let _reset = AppearanceGuard::reset_to_default();
        let mut app = sized_app();
        app.page = Page::Themes;
        let layout = crate::pages::appearance::layout::compute(&app);
        let themes: Vec<_> = layout
            .controls
            .iter()
            .filter(|control| matches!(control.action, Action::Theme(_)))
            .collect();
        assert_eq!(themes.len(), appearance::theme::SHIPPED.len());
        assert_eq!(themes[0].label, "Original theme");
        assert!(themes.iter().any(|theme| theme.label == "Paper theme"));
        assert_eq!(app.selected(Action::theme("original")), Some(true));
        assert_eq!(app.theme_keeping_its_own_accent(), None);

        let chosen = Accent::from_rgb([184, 157, 246]);
        app.draft.accent = chosen;
        app.activate(Action::theme("paper"));
        assert_eq!(app.draft.theme.as_str(), "paper");
        assert_eq!(app.selected(Action::theme("paper")), Some(true));
        assert_eq!(app.selected(Action::theme("original")), Some(false));
        assert_eq!(
            appearance::scheme(),
            appearance::theme::Scheme::Light,
            "the window previews the chosen theme"
        );
        assert_eq!(app.saved.preferences.theme.as_str(), "original");
        assert_eq!(app.draft.accent, chosen, "the person's colour is kept");
        assert_eq!(app.theme_keeping_its_own_accent().as_deref(), Some("Paper"));
        app.activate(Action::Page(Page::Colors));
        assert!(crate::pages::appearance::layout::compute(&app)
            .headings
            .iter()
            .any(|heading| heading.text.contains("Paper uses its own colors")));

        app.activate(Action::Apply);
        let (expected, sent) = app.apply_expected.clone().expect("Apply sends the draft");
        assert_eq!(expected, app.saved.revision);
        assert_eq!(sent.theme.as_str(), "paper");
        let written = serde_json::to_string(&sent).expect("written");
        assert!(written.contains("\"theme\":\"paper\""), "{written}");

        // The desktop's answer is not what this test is about: the page
        // stops waiting for it, as it does once one arrives.
        app.apply_expected = None;
        app.response = None;
        app.busy = false;
        app.activate(Action::theme("original"));
        assert!(app.draft.theme.is_original());
        assert_eq!(
            app.draft.accent, chosen,
            "the person's colour is never lost"
        );
        assert_eq!(appearance::scheme(), appearance::theme::Scheme::Dark);
        let written = serde_json::to_string(&app.draft).expect("written");
        assert!(
            !written.contains("theme"),
            "Original writes nothing: {written}"
        );
    }

    #[test]
    fn the_themes_are_one_row_of_answers_the_arrows_choose_in() {
        let _reset = AppearanceGuard::reset_to_default();
        let mut app = sized_app();
        app.page = Page::Themes;
        app.focus = Some(Action::theme("original"));
        app.key(Key::Field(TextFieldKey::Right), PLAIN, None);
        let next = appearance::theme::SHIPPED[1].name;
        assert_eq!(app.draft.theme.as_str(), next);
        assert_eq!(app.focus, Some(Action::theme(next)));
        app.key(Key::Field(TextFieldKey::Home), PLAIN, None);
        assert!(app.draft.theme.is_original());
        app.key(Key::Tab(false), PLAIN, None);
        assert!(
            !matches!(app.focus, Some(Action::Theme(_))),
            "Tab walks off the row in one step: {:?}",
            app.focus
        );
    }

    #[test]
    fn idle_appearance_page_requests_no_periodic_wait() {
        let _reset = AppearanceGuard::reset_to_default();
        let mut app = app();
        assert_eq!(app.wait(), None);
        app.settle_until =
            Some(seeddesk_ui::clock::behaviour() + std::time::Duration::from_millis(250));
        assert!(app.wait().is_some());
        app.closing();
        assert_eq!(app.wait(), None);
    }
}
