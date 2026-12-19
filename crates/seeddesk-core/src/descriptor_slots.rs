//! Every fixed descriptor number a launched child finds an inherited
//! descriptor at, in one table.
//!
//! A launch hands a child a descriptor only at one of these slots, through
//! [`crate::spawner::ChildCommand::inherit`], and names it to the child only
//! through [`crate::spawner::ChildValue::number`] or
//! [`crate::spawner::ChildValue::path`], which render the slot's number in the
//! child. No caller chooses a number, and the number a descriptor happens to
//! have in the parent never reaches the child. The spawner keeps its own
//! descriptors at [`SPAWNER_PRIVATE_FLOOR`] and above, so nothing it places
//! at a slot can overwrite what it still needs before exec.
//!
//! A [`SlotRange`] is a run of consecutive slots for a launch that hands over
//! a varying number of descriptors of one kind, such as an encoder's inputs.

use std::{fmt, io, os::fd::RawFd};

/// Fds >= 256 are reserved for the spawner's private range (descriptor program, step report,
/// staging copies, and unnumbered child fds); every fixed slot lies below.
pub const SPAWNER_PRIVATE_FLOOR: RawFd = 256;

/// One fixed number a child finds an inherited descriptor at. Only this
/// table makes one.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Slot {
    number: RawFd,
    name: &'static str,
}

impl Slot {
    pub const fn number(self) -> RawFd {
        self.number
    }

    pub const fn name(self) -> &'static str {
        self.name
    }
}

impl fmt::Debug for Slot {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{} ({})", self.name, self.number)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SlotRange {
    first: RawFd,
    count: RawFd,
    name: &'static str,
}

impl SlotRange {
    pub const fn len(self) -> usize {
        self.count as usize
    }

    pub const fn is_empty(self) -> bool {
        self.count == 0
    }

    pub fn slot(self, index: usize) -> io::Result<Slot> {
        RawFd::try_from(index)
            .ok()
            .filter(|index| *index < self.count)
            .map(|index| Slot {
                number: self.first + index,
                name: self.name,
            })
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!(
                        "a launch hands over more than {} descriptors of {}",
                        self.count, self.name
                    ),
                )
            })
    }

    pub fn slots(self, count: usize) -> io::Result<Vec<Slot>> {
        (0..count).map(|index| self.slot(index)).collect()
    }
}

macro_rules! registry {
    (
        slots { $($(#[$slot_doc:meta])* $slot:ident = $number:literal;)* }
        ranges { $($(#[$range_doc:meta])* $range:ident = $first:literal, $count:literal;)* }
    ) => {
        impl Slot {
            $($(#[$slot_doc])* pub const $slot: Slot = Slot { number: $number, name: stringify!($slot) };)*
        }
        impl SlotRange {
            $($(#[$range_doc])* pub const $range: SlotRange =
                SlotRange { first: $first, count: $count, name: stringify!($range) };)*
        }
        #[cfg(test)]
        const TABLE: &[(&str, RawFd, RawFd)] = &[
            $((stringify!($slot), $number, 1),)*
            $((stringify!($range), $first, $count),)*
        ];
    };
}

registry! {
    slots {
        /// The session's private `/tmp`, which root hands the login's
        /// supervisor and the supervisor each broker. Root's login
        /// preparation keeps its own copy of these four numbers.
        PRIVATE_TEMPORARY = 3;
        /// An `O_PATH` handle of the machine `/tmp`, which the session view
        /// hides.
        MACHINE_TEMPORARY = 4;
        /// An `O_PATH` handle of the machine `/tmp/.X11-unix`.
        MACHINE_X11 = 5;
        /// The session guard's pidfd; only root's supervisor receives it.
        SESSION_GUARD = 6;
        /// A Wayland connection the parent opened for the child, named to it
        /// by `WAYLAND_SOCKET`: an X server's or an X drag bridge's.
        WAYLAND_CONNECTION = 10;
        /// An X server's window manager connection (`-wm`).
        X_WINDOW_MANAGER = 11;
        /// The pipe an X server writes its display number to once it
        /// listens (`-displayfd`).
        X_DISPLAY_READY = 12;
        /// An X server's socket in the session view (`-listenfd`).
        X_VIEW_LISTENER = 13;
        /// An X server's alias socket in the machine `/tmp/.X11-unix`
        /// (`-listenfd`).
        X_MACHINE_LISTENER = 14;
        /// The socket the broker's `:0` dispatcher hands an X server its
        /// launch's clients over (`-handofffd`).
        X_CLIENT_HANDOFF = 15;
        /// The FUSE device a helper serves a mount on: a GVfs bridge's or an
        /// SSH location's.
        FUSE_DEVICE = 16;
        /// `fusermount3`'s socket for returning the FUSE device it opened
        /// (`_FUSE_COMMFD`).
        FUSE_COMMUNICATION = 17;
        GVFS_CONTROL = 18;
        /// The directory a GVfs staging helper pulls files into.
        GVFS_PULL_ROOT = 19;
        RUNTIME_ACCEPTANCE = 20;
        /// A directory a helper writes below by path, such as a copy's
        /// destination.
        ANCHOR_DIRECTORY = 21;
        /// The Mutator guardian's stream to the frontend it hosts.
        MUTATOR_GUARDIAN_HOST = 22;
        /// bubblewrap's `--sync-fd`.
        BWRAP_SYNC = 23;
        /// bubblewrap's `--info-fd`.
        BWRAP_INFO = 24;
        /// A PipeWire remote a stream reads from (`pipewiresrc fd=`).
        PIPEWIRE_REMOTE = 25;
        /// The pipe an encoder writes its per-packet statistics to.
        ENCODER_STATISTICS = 26;
        /// The eventfd a desktop generation's threads make readable to be
        /// woken outside a broker request (`SEEDDESK_DESKTOP_DOORBELL_FD`).
        DESKTOP_DOORBELL = 27;
        /// A retained scheduler's genuine per-run OFD, bound read-only into
        /// the original build sandbox for sealed admission checks.
        SCHEDULER_RUN_LEASE = 28;
        /// bubblewrap's `--block-fd`: a sandboxed application's session-bus
        /// holder releases the program once it has recorded the sandbox.
        BWRAP_BLOCK = 29;
        /// `xdg-dbus-proxy`'s `--fd`, written once the proxy listens; the
        /// proxy exits when its holder closes the other end.
        DBUS_PROXY_READY = 30;
        /// bubblewrap's `--add-seccomp-fd`: SeedDesk's kernel wall.
        BWRAP_SECCOMP = 31;
        /// The socket an accepted launcher waits on until the broker admits
        /// it (`SEEDDESK_SERVICE_LAUNCH_ADMISSION_FD`). Read by programs
        /// built against SeedDesk's app interface.
        SERVICE_LAUNCH_ADMISSION = 198;
        /// ABI-fixed slot read by external app-interface binaries.
        COOPERATION_CONTROL = 199;
    }
    ranges {
        TEST_DESCRIPTORS = 32, 8;
        /// Files a sandbox binds read-only into its view by descriptor
        /// (`--ro-bind-fd`), and the files an auxiliary command reads.
        BOUND_FILES = 40, 24;
        RECORDING_FILES = 64, 128;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_slot_has_its_own_number_below_the_spawners_range() {
        let mut taken: Vec<(RawFd, &str)> = Vec::new();
        for &(name, first, count) in TABLE {
            assert!(count > 0, "{name} holds no slot");
            assert!(
                first > 2 && first + count <= SPAWNER_PRIVATE_FLOOR,
                "{name} is not between standard error and the spawner's range"
            );
            for number in first..first + count {
                if let Some((_, other)) = taken.iter().find(|(taken, _)| *taken == number) {
                    panic!("{name} and {other} share descriptor {number}");
                }
                taken.push((number, name));
            }
        }
    }

    #[test]
    fn a_range_hands_out_consecutive_slots_and_refuses_one_too_many() {
        let range = SlotRange {
            first: 40,
            count: 2,
            name: "EXAMPLE",
        };
        let slots = range.slots(2).unwrap();
        assert_eq!(
            slots.iter().map(|slot| slot.number()).collect::<Vec<_>>(),
            [40, 41]
        );
        assert!(range.slot(2).is_err());
        assert!(range.slots(3).is_err());
    }
}
