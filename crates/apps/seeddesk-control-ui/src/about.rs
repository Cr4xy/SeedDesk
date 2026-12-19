//! The shared settings window with its app's embedded About data.
use crate::shared::about::Info;
use crate::Model;

/// Open an app's form with the shared Help menu and About box. `info` comes
/// from `crate::shared::app_about!`, so it remains the app's own data
/// when the app moves to a repository.
pub fn run(
    identity: &'static str,
    title: &'static str,
    model: Box<dyn Model>,
    info: Info,
) -> Result<(), Box<dyn std::error::Error>> {
    if info.component.id() != identity {
        return Err(crate::localization::text("The About data belongs to a different app.").into());
    }
    crate::open(identity, title, model, Some(info))
}
