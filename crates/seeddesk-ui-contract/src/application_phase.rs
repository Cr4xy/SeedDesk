//! The phases an application reports its frame work in.

/// Fixed, content-free phases an application can report to SeedDesk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum ApplicationPhase {
    Event = 0,
    Layout = 1,
    Paint = 2,
    Present = 3,
}

impl ApplicationPhase {
    pub const ALL: [Self; 4] = [Self::Event, Self::Layout, Self::Paint, Self::Present];

    pub const fn name(self) -> &'static str {
        match self {
            Self::Event => "event",
            Self::Layout => "layout",
            Self::Paint => "paint",
            Self::Present => "present",
        }
    }

    pub const fn index(self) -> usize {
        self as usize
    }
}
