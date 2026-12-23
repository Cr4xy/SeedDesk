//! Window-side Account page adapter: translates input into `Controller::dispatch` actions and reads
//! model state back; never reaches account, bus, or password programs directly.

use std::any::Any;
use std::sync::Arc;
use std::time::{Duration, Instant};

use seeddesk_app_documents::document;
use seeddesk_app_drawing::canvas::Canvas;
use seeddesk_app_drawing::text::Text;
use seeddesk_app_media::picture::Picture;
use seeddesk_app_services::file_chooser::Purpose;
use seeddesk_app_services::file_question::{Answer, Asked};
use seeddesk_app_storage::homes as places;
use seeddesk_app_widgets::field::Field;
use seeddesk_app_widgets::field_input::{Host, Input, View};
use seeddesk_app_widgets::keys::{self, Key};
use seeddesk_app_widgets::scroll_view::{Extent, ScrollView, Wheel};
use seeddesk_ui::appearance::Image;
use seeddesk_ui::{ButtonInteraction, ButtonState, TextFieldModifiers};
use smithay_client_toolkit::seat::keyboard::{KeyEvent, Modifiers};
use smithay_client_toolkit::seat::pointer::{PointerEventKind, BTN_LEFT};

use super::model::{Action, Pending, PictureDraft, State, WorkKind, WorkStatus};
use super::password::{Outcome, Secret};
use super::service::Controller;
use super::view;
use crate::page::{Page, Preclose};
use crate::pages::Environment;
use crate::service_locale::{self as loc, deferred, DeferredText};

/// What the close question says is unsaved.
pub const UNSAVED: &str = "your account details";

pub const PASSWORD_CHANGED: &str = "Your account password was changed.";

const LOOK_AGAIN: Duration = Duration::from_millis(200);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Target {
    ChoosePicture,
    RemovePicture,
    SavePicture,
    DiscardPicture,
    Name,
    SaveName,
    DiscardName,
    ChangePassword,
    Status,
    Response,
    Continue,
    Cancel,
}

impl Target {
    /// The page's controls in the order Tab walks them.
    pub const PAGE: [Self; 9] = [
        Self::ChoosePicture,
        Self::RemovePicture,
        Self::SavePicture,
        Self::DiscardPicture,
        Self::Name,
        Self::SaveName,
        Self::DiscardName,
        Self::ChangePassword,
        Self::Status,
    ];
    /// The dialog's controls in the order Tab walks them.
    pub const DIALOG: [Self; 3] = [Self::Response, Self::Continue, Self::Cancel];

    pub const fn is_field(self) -> bool {
        matches!(self, Self::Name | Self::Response)
    }

    pub const fn in_dialog(self) -> bool {
        matches!(self, Self::Response | Self::Continue | Self::Cancel)
    }

    /// The control's stable identity in **Point at...** and the inventory.
    pub const fn control_id(self) -> &'static str {
        match self {
            Self::ChoosePicture => "account-choose-photo",
            Self::RemovePicture => "account-reset-photo",
            Self::SavePicture => "account-save-photo",
            Self::DiscardPicture => "account-discard-photo",
            Self::Name => "account-real-name",
            Self::SaveName => "account-save-name",
            Self::DiscardName => "account-discard-name",
            Self::ChangePassword => "account-change-password",
            Self::Status => "account-status-action",
            Self::Response => "account-password-response",
            Self::Continue => "account-password-submit",
            Self::Cancel => "account-password-cancel",
        }
    }
}

/// Pending close-time saves, sent sequentially because the account backend handles one change at a
/// time.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct CloseSave {
    name: bool,
    picture: bool,
}

pub struct App {
    pub text: Text,
    pub controller: Controller,
    pub width: i32,
    pub height: i32,
    pub name: Field,
    pub response: Field,
    pub focus: Option<Target>,
    pub hovered: Option<Target>,
    pub pressing: ButtonInteraction<Target>,
    pub scroll: ScrollView,
    /// Why File Explorer could not say which picture, until dismissed.
    pub trouble: Option<DeferredText>,
    /// Why the last typed response was not sent, shown in the dialog.
    pub complaint: Option<DeferredText>,
    asked: Option<Asked>,
    /// The dialog and question the response box is for; a new one empties it.
    answering: Option<(u64, u64)>,
    /// The dialog last seen open, to move the keys in and out of it.
    dialog_seen: Option<u64>,
    saved_picture: Option<(Arc<Image>, Arc<Picture>)>,
    close_save: Option<CloseSave>,
}

impl App {
    pub fn new(text: Text, controller: Controller) -> Self {
        let mut app = Self {
            text,
            controller,
            width: 0,
            height: 0,
            name: Field::new("").with_limit(256),
            // Retain one excess character so oversized input is refused by
            // Secret::new, never silently submitted as a valid prefix.
            response: Field::secret().with_limit(511),
            focus: None,
            hovered: None,
            pressing: ButtonInteraction::new(),
            scroll: ScrollView::new(),
            trouble: None,
            complaint: None,
            asked: None,
            answering: None,
            dialog_seen: None,
            saved_picture: None,
            close_save: None,
        };
        app.sync();
        app
    }

    pub fn state(&self) -> &State {
        self.controller.state()
    }

    pub fn poll(&mut self) -> bool {
        let mut changed = self.controller.poll();
        if let Some(answer) = self.asked.as_mut().and_then(Asked::poll) {
            self.asked = None;
            self.chosen(answer);
            changed = true;
        }
        if changed {
            self.sync();
        }
        changed
    }

    pub fn wait(&self) -> Option<Duration> {
        self.asked.is_some().then_some(LOOK_AGAIN)
    }

    fn dispatch(&mut self, action: Action) {
        self.controller.dispatch(action);
        self.sync();
    }

    fn sync(&mut self) {
        let state = self.controller.state();
        self.name.set_if_changed(&state.name_draft);
        let question = state.password.as_ref().and_then(|dialog| {
            dialog
                .view
                .prompt
                .as_ref()
                .filter(|_| dialog.view.outcome.is_none())
                .map(|prompt| (dialog.id, prompt.id))
        });
        if question != self.answering {
            wipe(&mut self.response);
            self.answering = question;
            self.complaint = None;
            if question.is_some() {
                self.focus = Some(Target::Response);
            }
        }
        let dialog = state.password.as_ref().map(|dialog| dialog.id);
        let thumbnail = state
            .profile
            .as_ref()
            .and_then(|snapshot| snapshot.thumbnail.clone());
        let kept = self.saved_picture.as_ref().is_some_and(|(kept, _)| {
            thumbnail
                .as_ref()
                .is_some_and(|image| Arc::ptr_eq(image, kept))
        });
        if !kept {
            self.saved_picture = thumbnail
                .and_then(|image| picture_of(&image).map(|picture| (image, Arc::new(picture))));
        }
        if dialog != self.dialog_seen {
            self.focus = if dialog.is_some() {
                [Target::Response, Target::Cancel]
                    .into_iter()
                    .find(|target| self.enabled(*target))
            } else {
                Some(Target::ChangePassword)
            };
            self.dialog_seen = dialog;
            self.pressing.cancel();
        }
        if self.focus.is_some_and(|target| !self.enabled(target)) {
            self.focus = self.next_focus(self.focus, true);
        }
        self.continue_close_save();
    }

    pub fn shown_picture(&self) -> Option<Arc<Picture>> {
        match &self.state().picture_draft {
            PictureDraft::Chosen(prepared) => Some(Arc::clone(&prepared.preview)),
            PictureDraft::Reset => None,
            PictureDraft::Unchanged => self
                .saved_picture
                .as_ref()
                .map(|(_, picture)| Arc::clone(picture)),
        }
    }

    pub fn display_name(&self) -> String {
        let state = self.state();
        state
            .profile
            .as_ref()
            .map(|snapshot| snapshot.profile.real_name.trim())
            .filter(|name| !name.is_empty())
            .or_else(|| state.username())
            .unwrap_or("")
            .to_owned()
    }

    pub fn picture_note(&self) -> &'static str {
        let state = self.state();
        loc::text(match (&state.picture_draft, state.pending) {
            (_, Some(Pending::PictureConversion)) => "Preparing the picture…",
            (PictureDraft::Chosen(_), _) => "New picture, not saved yet.",
            (PictureDraft::Reset, _) => "The picture will be removed when you save.",
            (PictureDraft::Unchanged, _) if self.saved_picture.is_some() => {
                "Shown on the lock screen and in the Start menu."
            }
            (PictureDraft::Unchanged, _) => "No picture yet.",
        })
    }

    pub fn status(&self) -> Option<(String, bool)> {
        let state = self.state();
        if let Some(error) = &state.error {
            return Some((shown(error), true));
        }
        if let Some(trouble) = &self.trouble {
            return Some((shown(trouble), true));
        }
        let pending = match state.pending {
            Some(Pending::Refresh) => Some("Reading your account…"),
            Some(Pending::Name) => Some("Saving your full name…"),
            Some(Pending::Picture) => Some("Saving your picture…"),
            Some(Pending::PictureConversion) => Some("Preparing the picture…"),
            None if state.profile.is_none() => Some("Reading your account…"),
            None => None,
        };
        if let Some(pending) = pending {
            return Some((loc::text(pending).to_owned(), false));
        }
        match state.work {
            Some(work) if work.status == WorkStatus::Succeeded => match work.kind {
                WorkKind::Name => Some((loc::text("Your full name was saved.").to_owned(), false)),
                WorkKind::Picture => Some((loc::text("Your picture was saved.").to_owned(), false)),
                WorkKind::Password => None,
            },
            _ => None,
        }
    }

    /// Whether the account has never been read, and reading it ended in an error.
    fn unread(&self) -> bool {
        let state = self.state();
        state.profile.is_none() && state.pending.is_none() && state.error.is_some()
    }

    pub fn status_action(&self) -> Option<&'static str> {
        if self.unread() {
            Some(loc::text("Read again"))
        } else if self.state().error.is_some() || self.trouble.is_some() {
            Some(loc::text("Dismiss"))
        } else {
            None
        }
    }

    pub fn password_result(&self) -> Option<(String, bool)> {
        let state = self.state();
        if state.password.is_some() {
            return None;
        }
        match state.password_outcome.as_ref()? {
            Outcome::Changed => Some((loc::text(PASSWORD_CHANGED).to_owned(), false)),
            Outcome::Failed(error) => Some((loc::text(error.message()).to_owned(), true)),
        }
    }

    pub fn question(&self) -> Option<(u64, u64)> {
        self.answering
    }

    pub fn prompt_text(&self) -> Option<&str> {
        let dialog = self.state().password.as_ref()?;
        dialog
            .view
            .prompt
            .as_ref()
            .filter(|_| dialog.view.outcome.is_none())
            .map(|prompt| {
                if prompt.text.is_empty() {
                    loc::text("Response to the host password program")
                } else {
                    prompt.text.as_str()
                }
            })
    }

    pub fn dialog_finished(&self) -> bool {
        self.state()
            .password
            .as_ref()
            .is_some_and(|dialog| dialog.view.outcome.is_some())
    }

    fn mutation_busy(&self) -> bool {
        self.state()
            .work
            .is_some_and(|work| matches!(work.status, WorkStatus::Pending | WorkStatus::NeedsInput))
    }

    pub fn enabled(&self, target: Target) -> bool {
        let state = self.state();
        if state.password.is_some() != target.in_dialog() {
            return false;
        }
        let ready = state.profile.is_some();
        let idle = state.pending.is_none();
        match target {
            Target::ChoosePicture => ready && idle && self.asked.is_none(),
            Target::RemovePicture => {
                ready
                    && idle
                    && match &state.picture_draft {
                        PictureDraft::Chosen(_) => true,
                        PictureDraft::Reset => false,
                        PictureDraft::Unchanged => self.saved_picture.is_some(),
                    }
            }
            Target::SavePicture => state.can_apply_picture(),
            Target::DiscardPicture => {
                state.picture_unsaved() && state.pending != Some(Pending::Picture)
            }
            Target::Name => ready,
            Target::SaveName => state.can_apply_name(),
            Target::DiscardName => state.name_unsaved() && state.pending != Some(Pending::Name),
            Target::ChangePassword => !self.mutation_busy(),
            Target::Status => self.status_action().is_some(),
            Target::Response | Target::Continue => self.question().is_some(),
            Target::Cancel => true,
        }
    }

    pub fn button_state(&self, target: Target) -> ButtonState {
        self.pressing
            .state(&target, self.hovered.as_ref(), self.enabled(target))
    }

    pub fn field(&self, target: Target) -> Option<&Field> {
        match target {
            Target::Name => Some(&self.name),
            Target::Response => Some(&self.response),
            _ => None,
        }
    }

    fn field_mut(&mut self, target: Target) -> Option<&mut Field> {
        match target {
            Target::Name => Some(&mut self.name),
            Target::Response => Some(&mut self.response),
            _ => None,
        }
    }

    pub fn activate(&mut self, target: Target) -> bool {
        if !self.enabled(target) {
            return false;
        }
        match target {
            Target::ChoosePicture => self.open_chooser(),
            Target::RemovePicture => self.dispatch(Action::ResetPicture),
            Target::SavePicture => self.dispatch(Action::ApplyPicture),
            Target::DiscardPicture => self.dispatch(Action::DiscardPicture),
            Target::Name | Target::Response => self.focus = Some(target),
            Target::SaveName => self.dispatch(Action::ApplyName),
            Target::DiscardName => self.dispatch(Action::DiscardName),
            Target::ChangePassword => self.dispatch(Action::PasswordStart),
            Target::Status => {
                if self.unread() {
                    self.dispatch(Action::Refresh);
                } else {
                    self.trouble = None;
                    self.dispatch(Action::ClearError);
                }
            }
            Target::Continue => self.respond(),
            Target::Cancel => self.end_dialog(),
        }
        true
    }

    fn open_chooser(&mut self) {
        let question = document::file_question(Purpose::Open, &places::home(), Vec::new(), "")
            .called(
                loc::text("Choose your account picture"),
                loc::text("Choose picture"),
            );
        self.trouble = None;
        self.asked = Some(question.ask());
    }

    fn chosen(&mut self, answer: Answer) {
        match answer {
            Answer::Files { files, .. } => {
                if let Some(path) = files.into_iter().next() {
                    self.dispatch(Action::ChoosePicture(path));
                }
            }
            Answer::Unavailable(reason) => self.trouble = Some(reason.into()),
            Answer::Item { .. } | Answer::Cancelled => {}
        }
    }

    /// Moves the typed response into `Secret` for the current question, emptying the field so
    /// `Secret::drop` wipes it even on refusal.
    fn respond(&mut self) {
        let Some((dialog, prompt)) = self.question() else {
            return;
        };
        match Secret::new(self.response.take_text()) {
            Ok(secret) => {
                self.complaint = None;
                self.dispatch(Action::PasswordRespond {
                    dialog,
                    prompt,
                    secret,
                });
                if self.question() == Some((dialog, prompt)) {
                    self.complaint = self.state().error.clone();
                }
            }
            Err(error) => self.complaint = Some(deferred(error.message(), &[])),
        }
    }

    /// **Cancel** while the program asks, **Close** once it answered: both
    /// end the dialog, and a finished one keeps its result on the page.
    pub fn end_dialog(&mut self) {
        wipe(&mut self.response);
        self.complaint = None;
        if self.state().password.is_some() {
            self.dispatch(Action::PasswordCancel);
        }
    }

    pub fn closing(&mut self) {
        self.asked = None;
        self.end_dialog();
    }

    pub fn save_before_close(&mut self) {
        // The window is closing: a password conversation ends with it, and
        // would otherwise hold every draft's save behind it.
        self.end_dialog();
        let state = self.state();
        // Whatever the account is busy with now only delays a draft. A name it would refuse is
        // left unsaved with the reason beside its box, which the window then shows.
        self.close_save = Some(CloseSave {
            name: state.name_unsaved() && state.name_error().is_none(),
            picture: state.picture_unsaved(),
        });
        self.continue_close_save();
    }

    /// Send the next draft the close question's **Save** still owes, once
    /// the account has answered the one before.
    fn continue_close_save(&mut self) {
        let Some(mut plan) = self.close_save else {
            return;
        };
        if self.state().pending.is_some() || self.mutation_busy() {
            return;
        }
        let mut next = None;
        if plan.name {
            plan.name = false;
            if self.state().can_apply_name() {
                next = Some(Action::ApplyName);
            }
        }
        if next.is_none() && plan.picture {
            plan.picture = false;
            if self.state().can_apply_picture() {
                next = Some(Action::ApplyPicture);
            }
        }
        match next {
            Some(action) => {
                self.close_save = Some(plan);
                self.controller.dispatch(action);
            }
            None => self.close_save = None,
        }
    }

    pub fn discard_before_close(&mut self) {
        self.close_save = None;
        self.dispatch(Action::DiscardName);
        self.dispatch(Action::DiscardPicture);
    }

    pub fn saving(&self) -> bool {
        self.close_save.is_some()
            || matches!(self.state().pending, Some(Pending::Name | Pending::Picture))
    }

    fn next_focus(&self, from: Option<Target>, forward: bool) -> Option<Target> {
        let order: &[Target] = if self.state().password.is_some() {
            &Target::DIALOG
        } else {
            &Target::PAGE
        };
        let reachable: Vec<Target> = order
            .iter()
            .copied()
            .filter(|target| self.enabled(*target))
            .collect();
        if reachable.is_empty() {
            return None;
        }
        let at = from.and_then(|from| reachable.iter().position(|target| *target == from));
        let index = match (at, forward) {
            (None, true) => 0,
            (None, false) => reachable.len() - 1,
            (Some(at), true) => (at + 1) % reachable.len(),
            (Some(at), false) => (at + reachable.len() - 1) % reachable.len(),
        };
        Some(reachable[index])
    }

    /// One key the focused box did not take. Answers whether it did anything.
    pub fn key(&mut self, key: Key, modifiers: TextFieldModifiers) -> bool {
        let dialog = self.state().password.is_some();
        match key {
            Key::Tab => {
                self.focus = self.next_focus(self.focus, !modifiers.shift);
                self.reveal_focus();
                true
            }
            Key::Escape if dialog => {
                self.end_dialog();
                true
            }
            Key::Enter => match self.focus {
                Some(Target::Name) => self.activate(Target::SaveName),
                Some(Target::Response) => self.activate(Target::Continue),
                Some(target) => self.activate(target),
                None if self.dialog_finished() => self.activate(Target::Cancel),
                None => false,
            },
            Key::Space => match self.focus {
                Some(target) if !target.is_field() => self.activate(target),
                _ => false,
            },
            Key::PageUp | Key::PageDown if !dialog => {
                let page = isize::try_from(self.height.max(0) * 3 / 4).unwrap_or(0);
                let delta = if key == Key::PageUp { -page } else { page };
                self.scroll.scroll_by(delta, self.extent())
            }
            _ => false,
        }
    }

    pub fn extent(&self) -> Extent {
        Extent::pixels(view::content_height(self), self.height)
    }

    fn reveal_target(&mut self, target: Target) -> Option<bool> {
        let layout = view::layout(self);
        let mut area = layout.unscrolled(target)?;
        if let Some(reason) = layout.name_error.filter(|_| target == Target::Name) {
            area.height = reason.offset(0, layout.scroll).bottom() - area.y;
        }
        let extent = layout.extent(self.height);
        Some(self.scroll.reveal(
            usize::try_from(area.y.max(0)).unwrap_or(0),
            usize::try_from(area.height.max(0)).unwrap_or(0),
            extent,
        ))
    }

    pub fn reveal_focus(&mut self) -> bool {
        self.focus
            .filter(|target| !target.in_dialog())
            .and_then(|target| self.reveal_target(target))
            .unwrap_or(false)
    }

    pub fn reveal_unsaved(&mut self) -> bool {
        let state = self.state();
        let target = if state.name_unsaved() {
            Target::Name
        } else if state.picture_unsaved() {
            Target::SavePicture
        } else {
            return false;
        };
        if self.enabled(target) {
            self.focus = Some(target);
        }
        self.reveal_target(target).is_some()
    }

    pub fn target_at(&self, x: f64, y: f64) -> Option<Target> {
        view::layout(self).target(x, y)
    }

    pub fn pointer_moved(&mut self, x: f64, y: f64) -> bool {
        let layout = view::layout(self);
        if self.scroll.held() && self.state().password.is_none() {
            let extent = layout.extent(self.height);
            return self.scroll.drag(
                self.scroll.bar(layout.scrollbar_track, extent),
                x,
                y,
                extent,
            );
        }
        let hovered = layout.target(x, y);
        let changed = hovered != self.hovered;
        self.hovered = hovered;
        changed
    }

    pub fn pointer_left(&mut self) -> bool {
        let changed = self.hovered.take().is_some();
        changed | self.pressing.cancel() | self.scroll.release()
    }

    pub fn press(&mut self, x: f64, y: f64) -> bool {
        let layout = view::layout(self);
        if self.state().password.is_none() {
            let extent = layout.extent(self.height);
            if self.scroll.press(
                self.scroll.bar(layout.scrollbar_track, extent),
                x,
                y,
                extent,
            ) {
                self.pressing.cancel();
                return true;
            }
        }
        let target = layout
            .target(x, y)
            .filter(|target| self.enabled(*target) && !target.is_field());
        self.pressing.press(target)
    }

    pub fn release(&mut self, x: f64, y: f64) -> bool {
        if self.scroll.release() {
            return true;
        }
        let under = self.target_at(x, y);
        match self.pressing.release(under.as_ref()) {
            Some(target) => self.activate(target),
            None => true,
        }
    }

    pub fn wheel(&mut self, wheel: Wheel) -> bool {
        if self.state().password.is_some() {
            return false;
        }
        let unit = f64::from(self.text.line_height(view::body_size()));
        let extent = self.extent();
        self.scroll.wheel(wheel, 3, unit, extent)
    }

    pub fn resized(&mut self, width: i32, height: i32) {
        self.width = width;
        self.height = height;
        let extent = self.extent();
        self.scroll.clamp(extent);
    }

    pub fn hovered_button_state(&self) -> Option<ButtonState> {
        self.hovered
            .filter(|target| !target.is_field())
            .map(|target| self.button_state(target))
    }
}

impl Host for App {
    fn text_field(&self) -> Option<View<'_>> {
        let target = self
            .focus
            .filter(|target| target.is_field() && self.enabled(*target))?;
        let content = view::layout(self).field_content(target)?;
        Some(view::field_style().view(&self.text, self.field(target)?, content))
    }

    fn text_field_mut(&mut self) -> Option<&mut Field> {
        let target = self
            .focus
            .filter(|target| target.is_field() && self.enabled(*target))?;
        self.field_mut(target)
    }

    fn focus_text_field_at(&mut self, x: f64, y: f64) -> bool {
        match self.target_at(x, y) {
            Some(target) if target.is_field() && self.enabled(target) => {
                self.focus = Some(target);
                true
            }
            _ => false,
        }
    }

    fn text_field_changed(&mut self) {
        match self.focus {
            Some(Target::Name) => {
                let typed = self.name.text().to_owned();
                self.dispatch(Action::EditName(typed));
            }
            Some(Target::Response) => self.complaint = None,
            _ => {}
        }
    }

    fn refused_sensitive_copy(&mut self) {
        self.complaint = Some(deferred("A password cannot be copied or cut.", &[]));
    }
}

/// What a kept message says in the language shown now.
pub fn shown(text: &DeferredText) -> String {
    text.for_language(seeddesk_app_services::regional::preferences().language)
}

/// Empty a box whose words may be a password, wiping them on the way out.
fn wipe(field: &mut Field) {
    if !field.is_empty() {
        drop(Secret::new(field.take_text()));
    }
}

/// The saved picture's straight RGBA pixels in this window's order.
fn picture_of(image: &Image) -> Option<Picture> {
    let width = i32::try_from(image.width).ok()?;
    let height = i32::try_from(image.height).ok()?;
    let pixels = image
        .pixels
        .as_chunks::<4>()
        .0
        .iter()
        .map(|pixel| u32::from_be_bytes([pixel[3], pixel[0], pixel[1], pixel[2]]))
        .collect();
    Picture::new(width, height, pixels)
}

/// Window page adapter for Account: `Environment::wake` wakes the event loop on controller replies,
/// so the page only polls on loop turns and never blocks.
pub struct AccountPage(App);

impl AccountPage {
    #[cfg(test)]
    pub(super) fn from_app(app: App) -> Self {
        Self(app)
    }

    pub fn new(text: Text, environment: &Environment) -> Self {
        Self(App::new(text, Controller::with_wake(environment.wake())))
    }
}

impl Page for AccountPage {
    /// The control the page's own focus names, in its password dialog while
    /// one stands over the page; one scrolled out of sight is offscreen.
    fn focus_geometry(&self) -> Option<seeddesk_ui::accessibility::geometry::FocusGeometry> {
        let target = self.0.focus?;
        let page = seeddesk_app_drawing::geom::Rect::new(0, 0, self.0.width, self.0.height);
        let shown = view::layout(&self.0)
            .area(target)
            .map(|area| area.intersect(page));
        Some(crate::page::focus_at(format!("{target:?}"), shown))
    }
    fn preclose(&self) -> Preclose<'_> {
        if self.0.saving() {
            Preclose::Saving(loc::text(UNSAVED))
        } else if self.0.state().unsaved() {
            Preclose::Unsaved(loc::text(UNSAVED))
        } else {
            Preclose::Clean
        }
    }
    fn save_before_close(&mut self) {
        self.0.save_before_close();
    }
    fn discard_before_close(&mut self) {
        self.0.discard_before_close();
    }
    fn reveal_unsaved(&mut self, _input: &mut Input) -> bool {
        self.0.reveal_unsaved()
    }
    fn resized(&mut self, width: i32, height: i32) {
        self.0.resized(width, height);
    }
    fn set_scale(&mut self, scale: i32) {
        self.0.text.set_scale(scale);
    }
    fn poll(&mut self, input: Option<&mut Input>, now: Instant) -> bool {
        let text = input.is_some_and(|input| input.poll(&mut self.0, now));
        text | self.0.poll()
    }
    fn wait(&self) -> Option<Duration> {
        self.0.wait()
    }
    fn paint(&mut self, canvas: &mut Canvas) {
        view::frame(canvas, &self.0);
    }
    fn key(&mut self, input: &mut Input, event: &KeyEvent, modifiers: Modifiers) -> bool {
        let modifiers = keys::modifiers(modifiers);
        if input.key(
            &mut self.0,
            event.keysym.raw(),
            event.utf8.as_deref(),
            modifiers,
        ) {
            return true;
        }
        keys::pressed(event.keysym.raw(), event.utf8.as_deref(), modifiers)
            .is_some_and(|(key, _)| self.0.key(key, modifiers))
    }
    fn keyboard_focus(&mut self, input: &mut Input, focused: bool) -> bool {
        input.focus(&mut self.0, focused);
        true
    }
    fn pointer(
        &mut self,
        input: &mut Input,
        kind: &PointerEventKind,
        (x, y): (f64, f64),
        modifiers: Modifiers,
    ) -> bool {
        let text_handled = match kind {
            PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                input.motion(&mut self.0, x)
            }
            PointerEventKind::Press { button, serial, .. } if *button == BTN_LEFT => {
                input.clipboard.serial(*serial);
                input.press(&mut self.0, x, y, modifiers.shift)
            }
            PointerEventKind::Release { button, .. } if *button == BTN_LEFT => {
                input.release(&mut self.0)
            }
            _ => false,
        };
        if text_handled {
            return true;
        }
        match kind {
            PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                self.0.pointer_moved(x, y)
            }
            PointerEventKind::Leave { .. } => self.0.pointer_left(),
            PointerEventKind::Press { button, .. } if *button == BTN_LEFT => {
                self.0.pointer_moved(x, y) | self.0.press(x, y)
            }
            PointerEventKind::Release { button, .. } if *button == BTN_LEFT => {
                self.0.pointer_moved(x, y) | self.0.release(x, y)
            }
            PointerEventKind::Axis { vertical, .. } => self.0.wheel(Wheel::of(vertical)),
            PointerEventKind::Press { .. } | PointerEventKind::Release { .. } => false,
        }
    }
    fn hovered_button_state(&mut self) -> Option<ButtonState> {
        self.0.hovered_button_state()
    }
    fn inspect(&mut self, x: f64, y: f64) -> Option<serde_json::Value> {
        serde_json::to_value(view::payload(&self.0, x, y)?).ok()
    }
    fn inventory(&mut self, max_nodes: u32) -> Option<serde_json::Value> {
        serde_json::to_value(view::inventory(&self.0, max_nodes)).ok()
    }
    fn closing(&mut self) {
        self.0.closing();
    }
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

#[cfg(test)]
#[path = "gui_tests.rs"]
mod tests;
