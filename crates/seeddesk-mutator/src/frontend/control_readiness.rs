//! Notifications for the shared controllers, without watching their worktrees.
use super::*;
use smithay_client_toolkit::reexports::calloop::{generic::Generic, Interest, Mode, PostAction};

pub(super) struct ControlWatches {
    hunt: seeddesk_wait::Paths,
}

pub(super) fn connect(
    event_loop: &EventLoop<'static, Mutator>,
    shared: &Path,
) -> Result<ControlWatches> {
    use std::os::fd::AsFd;
    let home = shared.join(crate::flake_hunt::HUNT_DIRECTORY);
    let watches = ControlWatches {
        hunt: seeddesk_wait::Paths::new([
            home.join("current/state.json"),
            home.join("current/supervisor.pid"),
            home.join("current/repair-model.json"),
            home.join("current/reports"),
            home.join("claims"),
        ])?,
    };
    // The duplicate shares the readiness queue. Paths retains its fd when
    // rearming; both owners disappear with this frontend incarnation.
    let source = watches.hunt.as_fd().try_clone_to_owned()?;
    event_loop
        .handle()
        .insert_source(
            Generic::new(source, Interest::READ, Mode::Level),
            move |_, _, window| {
                let watches = window
                    .readiness
                    .controls
                    .as_mut()
                    .expect("assembled watches");
                if watches.hunt.take()? {
                    window.invalidate_hunt_input();
                }
                Ok(PostAction::Continue)
            },
        )
        .map_err(|error| anyhow::anyhow!("register controller readiness: {error}"))?;
    Ok(watches)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frontend::headless::HeadlessMutator;

    fn clear(window: &mut HeadlessMutator) {
        window.dispatch_notifications();
        window.mutator.readiness.hunt = false;
    }

    #[test]
    fn changing_the_hunt_subscribes_to_its_new_directory_without_watching_its_build() {
        seeddesk_test_seal::seal_test!();
        let mut window = HeadlessMutator::open();
        let home = window
            .mutator
            .chat_store
            .shared_state_directory
            .join("flake-hunt");
        for hunt in ["first", "second"] {
            let directory = home.join("hunts").join(hunt);
            std::fs::create_dir_all(&directory).unwrap();
            let link = home.join("next");
            std::os::unix::fs::symlink(Path::new("hunts").join(hunt), &link).unwrap();
            std::fs::rename(link, home.join("current")).unwrap();
            window.dispatch_notifications();
            assert!(window.mutator.readiness.hunt);
            clear(&mut window);
            seeddesk_atomic_file::write(directory.join("supervisor.log"), "noise").unwrap();
            window.dispatch_notifications();
            assert!(!window.mutator.readiness.hunt);
            seeddesk_atomic_file::write(directory.join("state.json"), b"{}").unwrap();
            window.dispatch_notifications();
            assert!(window.mutator.readiness.hunt);
            clear(&mut window);
        }
    }
}
