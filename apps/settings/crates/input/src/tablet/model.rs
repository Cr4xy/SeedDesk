//! Deterministic Settings reducer. No window geometry or hardware ownership.
use super::service::{
    self, Area, Button, Device, Failure, Inventory, Output, Pressure, Request, Settings,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Target {
    pub serial: u64,
    pub device: u64,
}
#[derive(Clone, Debug, PartialEq)]
pub enum Change {
    Output(Output),
    Area(Area),
    Aspect(bool),
    Pressure(Pressure),
    Button(Button),
    Reset,
}
impl Change {
    fn apply(&self, settings: &mut Settings) {
        match self {
            Self::Output(value) => settings.output = Some(value.clone()),
            Self::Area(value) => settings.active_area = Some(*value),
            Self::Aspect(value) => settings.preserve_aspect = Some(*value),
            Self::Pressure(value) => settings.pressure_curve = Some(*value),
            Self::Button(value) => {
                let buttons = settings.buttons.get_or_insert_with(Vec::new);
                buttons.retain(|button| button.from != value.from);
                if value.to != Some(value.from) {
                    buttons.push(*value);
                }
                buttons.sort_by_key(|button| button.from);
            }
            Self::Reset => *settings = Settings::default(),
        }
    }
    fn supported(&self, device: &Device) -> bool {
        match self {
            Self::Output(_) => device.defaults.output.is_some(),
            Self::Area(_) => device.defaults.active_area.is_some(),
            Self::Aspect(_) => device.defaults.preserve_aspect.is_some(),
            Self::Pressure(_) => device.defaults.pressure_curve.is_some(),
            Self::Button(_) => device.defaults.buttons.is_some(),
            Self::Reset => true,
        }
    }
}
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    Refresh,
    Select(u64),
    Change { target: Target, change: Change },
}
#[derive(Clone, Debug, PartialEq)]
pub struct Job {
    pub identity: u64,
    pub request: Request,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Notice {
    Unconfirmed,
    Unreachable,
    Incompatible,
    Refused,
    Removed,
    Stale,
    Failed,
    RollbackFailed,
    Saved,
    Unsaved,
    RestoreFailed,
}
#[derive(Clone, Debug)]
struct Pending {
    job: Job,
    target: Option<Target>,
}
#[derive(Default)]
pub struct PageModel {
    pub inventory: Inventory,
    pub selected: Option<u64>,
    pub notice: Option<Notice>,
    /// Whether the desktop has answered yet. An answer with no tablets may
    /// carry serial zero, so the serial alone cannot tell.
    pub read: bool,
    sequence: u64,
    pending: Option<Pending>,
}
impl PageModel {
    pub fn selected(&self) -> Option<&Device> {
        self.inventory
            .devices
            .iter()
            .find(|device| Some(device.device) == self.selected)
    }
    pub fn target(&self) -> Option<Target> {
        self.selected.map(|device| Target {
            serial: self.inventory.serial,
            device,
        })
    }
    pub fn busy(&self) -> bool {
        self.pending.is_some()
    }
    fn begin(&mut self, request: Request, target: Option<Target>) -> Option<Job> {
        self.sequence = self.sequence.checked_add(1)?;
        let job = Job {
            identity: self.sequence,
            request,
        };
        self.pending = Some(Pending {
            job: job.clone(),
            target,
        });
        self.notice = None;
        Some(job)
    }
    /// UI actions retain the device/list shown when activated. Old controls
    /// cannot apply to a newly selected device or a replacement connection.
    pub fn action(&mut self, action: Action) -> Option<Job> {
        match action {
            Action::Select(device) => {
                if self
                    .inventory
                    .devices
                    .iter()
                    .any(|entry| entry.device == device)
                {
                    self.selected = Some(device);
                }
                None
            }
            Action::Refresh => {
                if self.busy() {
                    None
                } else {
                    self.begin(Request::query(), None)
                }
            }
            Action::Change { target, change } => {
                if self.busy() {
                    return None;
                }
                if self.target() != Some(target) || target.serial == 0 {
                    self.notice = Some(Notice::Stale);
                    return None;
                }
                let Some(device) = self.selected() else {
                    self.notice = Some(Notice::Removed);
                    return None;
                };
                if device.problem.is_some() || self.inventory.truncated || !change.supported(device)
                {
                    self.notice = Some(Notice::Refused);
                    return None;
                }
                self.change(target, [change])
            }
        }
    }
    /// Save a draft typed for one tablet, shown or not. Every check an Apply
    /// on the shown tablet makes still holds, for that exact tablet.
    pub fn save_draft(&mut self, device: u64, changes: Vec<Change>) -> Option<Job> {
        if self.busy() || self.inventory.serial == 0 {
            return None;
        }
        let Some(entry) = self
            .inventory
            .devices
            .iter()
            .find(|entry| entry.device == device)
        else {
            self.notice = Some(Notice::Removed);
            return None;
        };
        if entry.problem.is_some()
            || self.inventory.truncated
            || changes.iter().any(|change| !change.supported(entry))
        {
            self.notice = Some(Notice::Refused);
            return None;
        }
        let target = Target {
            serial: self.inventory.serial,
            device,
        };
        self.change(target, changes)
    }
    fn change(&mut self, target: Target, changes: impl IntoIterator<Item = Change>) -> Option<Job> {
        let device = self
            .inventory
            .devices
            .iter()
            .find(|device| device.device == target.device)?;
        let mut settings = device.configured.clone();
        for change in changes {
            if !change.supported(device) {
                self.notice = Some(Notice::Refused);
                return None;
            }
            change.apply(&mut settings);
        }
        let request = if settings == Settings::default() {
            Request::reset(self.inventory.serial, target.device)
        } else {
            Request::set(self.inventory.serial, target.device, settings)
        };
        self.begin(request, Some(target))
    }
    /// Only the exact owned result may end a request. Inventory observations
    /// move forwards; superseded replies cannot regress current settings.
    pub fn complete(&mut self, identity: u64, result: Result<Inventory, Failure>) -> Option<Job> {
        if self
            .pending
            .as_ref()
            .is_none_or(|pending| pending.job.identity != identity)
        {
            return None;
        }
        let pending = self.pending.take().expect("matching request");
        match result {
            Ok(inventory) => {
                if inventory.serial < self.inventory.serial {
                    self.notice = Some(Notice::Stale);
                } else {
                    self.notice = Some(match inventory.outcome {
                        Some(service::Outcome::Applied) if inventory.notice.is_some() => {
                            Notice::Unsaved
                        }
                        Some(service::Outcome::Applied) => Notice::Saved,
                        Some(service::Outcome::RollbackFailed) => Notice::RollbackFailed,
                        Some(service::Outcome::DeviceRemoved) => Notice::Removed,
                        Some(service::Outcome::StaleInventory) => Notice::Stale,
                        Some(_) => Notice::Failed,
                        None if inventory.notice_code.as_deref() == Some("restore_failed") => {
                            Notice::RestoreFailed
                        }
                        None if inventory.notice_code.as_deref() == Some("unsaved") => {
                            Notice::Unsaved
                        }
                        None if inventory.notice.is_some() => Notice::Unconfirmed,
                        None => {
                            self.notice = None;
                            self.observe(inventory);
                            return None;
                        }
                    });
                    self.observe(inventory);
                }
            }
            Err(failure) => {
                self.notice = Some(match failure {
                    Failure::Unanswered => Notice::Unconfirmed,
                    Failure::Unreachable => Notice::Unreachable,
                    Failure::Incompatible => Notice::Incompatible,
                    Failure::Refused(_) => Notice::Refused,
                });
                // An unanswered write is not safe to resend. A read-only query
                // settles its eventual standing without replaying the write.
                if pending.target.is_some() && matches!(self.notice, Some(Notice::Unconfirmed)) {
                    return self.begin(Request::query(), None);
                }
            }
        }
        None
    }
    fn observe(&mut self, inventory: Inventory) {
        let selected_present = inventory
            .devices
            .iter()
            .any(|device| Some(device.device) == self.selected);
        if !selected_present {
            if self.selected.is_some() {
                self.notice = Some(Notice::Removed);
            }
            self.selected = inventory.devices.first().map(|device| device.device);
        }
        self.inventory = inventory;
        self.read = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn inventory(serial: u64) -> Inventory {
        let defaults = Settings {
            output: Some(Output::Automatic),
            active_area: Some(Area {
                x: 0.0,
                y: 0.0,
                width: 1.0,
                height: 1.0,
            }),
            preserve_aspect: Some(false),
            pressure_curve: Some(Pressure { gamma: 1.0 }),
            buttons: Some(Vec::new()),
        };
        Inventory {
            serial,
            devices: vec![Device {
                device: 7,
                name: "Tablet".into(),
                size_mm: None,
                association: "connection".into(),
                current: defaults.clone(),
                defaults,
                configured: Settings::default(),
                problem: None,
                problem_code: None,
            }],
            ..Inventory::default()
        }
    }
    fn model() -> PageModel {
        let mut model = PageModel::default();
        let job = model.action(Action::Refresh).unwrap();
        model.complete(job.identity, Ok(inventory(1)));
        model
    }
    #[test]
    fn stale_actions_replies_and_removal_never_retarget_a_change() {
        let mut model = model();
        let target = model.target().unwrap();
        let job = model
            .action(Action::Change {
                target,
                change: Change::Aspect(true),
            })
            .unwrap();
        assert!(model
            .action(Action::Change {
                target,
                change: Change::Aspect(false),
            })
            .is_none());
        assert!(model
            .complete(job.identity + 1, Ok(inventory(99)))
            .is_none());
        assert!(model.busy());
        assert!(model
            .complete(
                job.identity,
                Ok(Inventory {
                    serial: 2,
                    ..Inventory::default()
                })
            )
            .is_none());
        assert_eq!(model.selected, None);
        assert!(model
            .action(Action::Change {
                target,
                change: Change::Reset
            })
            .is_none());
        assert_eq!(model.notice, Some(Notice::Stale));
    }
    #[test]
    fn uncertain_write_is_queried_without_resending_and_unsupported_is_disabled() {
        let mut model = model();
        let target = model.target().unwrap();
        let job = model
            .action(Action::Change {
                target,
                change: Change::Reset,
            })
            .unwrap();
        let query = model
            .complete(job.identity, Err(Failure::Unanswered))
            .unwrap();
        assert_eq!(query.request, Request::query());
        let mut reply = inventory(2);
        reply.devices[0].defaults.pressure_curve = None;
        model.complete(query.identity, Ok(reply));
        assert!(model
            .action(Action::Change {
                target: model.target().unwrap(),
                change: Change::Pressure(Pressure { gamma: 1.0 })
            })
            .is_none());
        assert_eq!(model.notice, Some(Notice::Refused));
    }
}
