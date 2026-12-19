/// Progress observations, never a refusal or authority to open a remote. Each
/// fixed state is emitted at most once per process, including across reconnects.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Progress {
    InitialCoreSync,
    NodeInfo,
    ManagerInfo,
    SnapshotReady,
    SnapshotNoCamera,
    ObserverUnavailable,
    ObserverNoCamera,
    ObserverReady,
    BackendUnavailable,
    BackendNoCamera,
    BackendReady,
    ObserverNewLogin,
    BackendNewLogin,
    AwaitingBackend,
    AwaitingConsent,
}
impl Progress {
    fn fields(self) -> (&'static str, &'static str) {
        match self {
            Self::InitialCoreSync => ("native", "initial_core_sync"),
            Self::NodeInfo => ("native", "node_info"),
            Self::ManagerInfo => ("native", "manager_info"),
            Self::SnapshotReady => ("native", "ready"),
            Self::SnapshotNoCamera => ("native", "no_camera"),
            Self::ObserverUnavailable => ("observer", "unavailable"),
            Self::ObserverNoCamera => ("observer", "no_camera"),
            Self::ObserverReady => ("observer", "ready"),
            Self::BackendUnavailable => ("authority_backend", "unavailable"),
            Self::BackendNoCamera => ("authority_backend", "no_camera"),
            Self::BackendReady => ("authority_backend", "ready"),
            Self::ObserverNewLogin => ("observer", "new_login_needed"),
            Self::BackendNewLogin => ("authority_backend", "new_login_needed"),
            Self::AwaitingBackend => ("access", "awaiting_backend"),
            Self::AwaitingConsent => ("access", "awaiting_consent"),
        }
    }
    pub fn pending_initial(core_ready: bool) -> Self {
        if core_ready {
            Self::NodeInfo
        } else {
            Self::InitialCoreSync
        }
    }
    pub fn snapshot(has_cameras: bool) -> Self {
        if has_cameras {
            Self::SnapshotReady
        } else {
            Self::SnapshotNoCamera
        }
    }
    pub fn observer(status: seeddesk_core::camera_portal::CameraBackendStatus) -> Self {
        use seeddesk_core::camera_portal::CameraBackendStatus;
        match status {
            CameraBackendStatus::Unavailable => Self::ObserverUnavailable,
            CameraBackendStatus::NoCamera => Self::ObserverNoCamera,
            CameraBackendStatus::Ready => Self::ObserverReady,
            CameraBackendStatus::NewLoginNeeded => Self::ObserverNewLogin,
        }
    }
    pub fn backend(status: seeddesk_core::camera_portal::CameraBackendStatus) -> Self {
        use seeddesk_core::camera_portal::CameraBackendStatus;
        match status {
            CameraBackendStatus::Unavailable => Self::BackendUnavailable,
            CameraBackendStatus::NoCamera => Self::BackendNoCamera,
            CameraBackendStatus::Ready => Self::BackendReady,
            CameraBackendStatus::NewLoginNeeded => Self::BackendNewLogin,
        }
    }
}
impl std::fmt::Display for Progress {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (stage, state) = self.fields();
        write!(f, "camera_progress stage={stage} state={state}")
    }
}
struct ProgressReceipts(std::sync::atomic::AtomicU16);
impl ProgressReceipts {
    const fn new() -> Self {
        const { assert!((Progress::AwaitingConsent as usize) < u16::BITS as usize) };
        Self(std::sync::atomic::AtomicU16::new(0))
    }
    fn first(&self, progress: Progress) -> bool {
        let mask = 1_u16 << progress as usize;
        self.0.fetch_or(mask, std::sync::atomic::Ordering::Relaxed) & mask == 0
    }
}
pub fn record_progress(progress: Progress) {
    // Only existing event paths call this. No request identities, timers, or
    // unbounded keys enter the process-lifetime coalescer.
    static SEEN: ProgressReceipts = ProgressReceipts::new();
    if SEEN.first(progress) {
        use std::io::Write;
        let _ = writeln!(std::io::stderr().lock(), "{progress}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn progress_receipts_classify_existing_boundaries_and_coalesce_fixed_states() {
        use seeddesk_core::camera_portal::CameraBackendStatus as Status;
        let cases = [
            (
                Progress::pending_initial(false),
                "native",
                "initial_core_sync",
            ),
            (Progress::pending_initial(true), "native", "node_info"),
            (Progress::ManagerInfo, "native", "manager_info"),
            (Progress::snapshot(true), "native", "ready"),
            (Progress::snapshot(false), "native", "no_camera"),
            (
                Progress::observer(Status::Unavailable),
                "observer",
                "unavailable",
            ),
            (
                Progress::observer(Status::NoCamera),
                "observer",
                "no_camera",
            ),
            (Progress::observer(Status::Ready), "observer", "ready"),
            (
                Progress::backend(Status::Unavailable),
                "authority_backend",
                "unavailable",
            ),
            (
                Progress::backend(Status::NoCamera),
                "authority_backend",
                "no_camera",
            ),
            (
                Progress::backend(Status::Ready),
                "authority_backend",
                "ready",
            ),
            (
                Progress::observer(Status::NewLoginNeeded),
                "observer",
                "new_login_needed",
            ),
            (
                Progress::backend(Status::NewLoginNeeded),
                "authority_backend",
                "new_login_needed",
            ),
            (Progress::AwaitingBackend, "access", "awaiting_backend"),
            (Progress::AwaitingConsent, "access", "awaiting_consent"),
        ];
        let seen = ProgressReceipts::new();
        for (value, stage, state) in cases {
            assert_eq!(
                value.to_string(),
                format!("camera_progress stage={stage} state={state}")
            );
            assert!(seen.first(value));
            assert!(!seen.first(value));
        }
        assert_eq!(
            std::mem::size_of::<ProgressReceipts>(),
            std::mem::size_of::<u16>()
        );
        assert_eq!(
            seen.0.load(std::sync::atomic::Ordering::Relaxed),
            (1_u16 << cases.len()) - 1
        );
        // Reconnecting or another request cannot reopen a fixed state's bit.
        for (value, _, _) in cases.into_iter().rev() {
            assert!(!seen.first(value));
        }
    }
}
