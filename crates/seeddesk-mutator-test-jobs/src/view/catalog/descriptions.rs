//! Explicit built-in job identities own these display summaries. Canonical
//! developer definitions, future unknown jobs and external app definitions stay
//! opaque. This module never looks up a description's content.
use crate::panels_localization;
use crate::test_jobs::catalog::CatalogJob;
use seeddesk_locale::{presentation, Language};

pub(super) fn display(job: &CatalogJob) -> &str {
    if job.declared_in.is_some() || presentation::preferences().language == Language::English {
        return &job.description;
    }
    let key = match job.id.as_str() {
        "fmt-seeddesk" => "jobs.description.fmt-seeddesk",
        "fmt-seeddesk-locale" => "jobs.description.fmt-seeddesk-locale",
        "fmt-seeddesk-printing" => "jobs.description.fmt-seeddesk-printing",
        "fmt-seeddesk-ui" => "jobs.description.fmt-seeddesk-ui",
        "fmt-seeddesk-atomic-file" => "jobs.description.fmt-seeddesk-atomic-file",
        "fmt-seeddesk-wait" => "jobs.description.fmt-seeddesk-wait",
        "fmt-seeddesk-protocol-clients" => "jobs.description.fmt-seeddesk-protocol-clients",
        "fmt-seeddesk-core" => "jobs.description.fmt-seeddesk-core",
        "fmt-seeddesk-sound" => "jobs.description.fmt-seeddesk-sound",
        "fmt-seeddesk-asset-repositories" => "jobs.description.fmt-seeddesk-asset-repositories",
        "fmt-seeddesk-lock-card" => "jobs.description.fmt-seeddesk-lock-card",
        "fmt-seeddesk-test-seal" => "jobs.description.fmt-seeddesk-test-seal",
        "fmt-seeddesk-gpu" => "jobs.description.fmt-seeddesk-gpu",
        "fmt-seeddesk-desktop" => "jobs.description.fmt-seeddesk-desktop",
        "fmt-seeddesk-mutator" => "jobs.description.fmt-seeddesk-mutator",
        "fmt-seeddesk-mutator-backend" => "jobs.description.fmt-seeddesk-mutator-backend",
        "build-rust-mutator-backend" => "jobs.description.build-rust-mutator-backend",
        "clippy-seeddesk-mutator-backend" => "jobs.description.clippy-seeddesk-mutator-backend",
        "tests-mutator-backend-others" => "jobs.description.tests-mutator-backend-others",
        "fmt-seeddesk-mutator-locale" => "jobs.description.fmt-seeddesk-mutator-locale",
        "fmt-seeddesk-mutator-paint" => "jobs.description.fmt-seeddesk-mutator-paint",
        "fmt-seeddesk-mutator-test-jobs" => "jobs.description.fmt-seeddesk-mutator-test-jobs",
        "build-rust-mutator-libraries" => "jobs.description.build-rust-mutator-libraries",
        "clippy-seeddesk-mutator-locale" => "jobs.description.clippy-seeddesk-mutator-locale",
        "clippy-seeddesk-mutator-paint" => "jobs.description.clippy-seeddesk-mutator-paint",
        "clippy-seeddesk-mutator-test-jobs" => "jobs.description.clippy-seeddesk-mutator-test-jobs",
        "tests-mutator-lib-seeddesk-mutator-locale" => {
            "jobs.description.tests-mutator-lib-seeddesk-mutator-locale"
        }
        "tests-mutator-lib-seeddesk-mutator-paint" => {
            "jobs.description.tests-mutator-lib-seeddesk-mutator-paint"
        }
        "tests-mutator-lib-seeddesk-mutator-test-jobs" => {
            "jobs.description.tests-mutator-lib-seeddesk-mutator-test-jobs"
        }
        "fmt-seeddesk-merge-manager" => "jobs.description.fmt-seeddesk-merge-manager",
        "osv-root-controller" => "jobs.description.osv-root-controller",
        "fmt-root-controller" => "jobs.description.fmt-root-controller",
        "check-production-root-controller" => "jobs.description.check-production-root-controller",
        "clippy-root-controller" => "jobs.description.clippy-root-controller",
        "build-rust-root-controller" => "jobs.description.build-rust-root-controller",
        "tests-root-controller" => "jobs.description.tests-root-controller",
        "fmt-seeddesk-workflow" => "jobs.description.fmt-seeddesk-workflow",
        "fmt-seeddesk-app-commons" => "jobs.description.fmt-seeddesk-app-commons",
        "fmt-seeddesk-app-gpu" => "jobs.description.fmt-seeddesk-app-gpu",
        "fmt-seeddesk-app-ui" => "jobs.description.fmt-seeddesk-app-ui",
        "fmt-seeddesk-control-ui" => "jobs.description.fmt-seeddesk-control-ui",
        "build-runtime-root" => "jobs.description.build-runtime-root",
        "build-runtime-desktop" => "jobs.description.build-runtime-desktop",
        "build-runtime-renderer" => "jobs.description.build-runtime-renderer",
        "build-runtime-mutator" => "jobs.description.build-runtime-mutator",
        "build-runtime-merge-manager" => "jobs.description.build-runtime-merge-manager",
        "check-production-root" => "jobs.description.check-production-root",
        "check-production-desktop" => "jobs.description.check-production-desktop",
        "check-production-renderer" => "jobs.description.check-production-renderer",
        "check-production-mutator" => "jobs.description.check-production-mutator",
        "check-production-merge-manager" => "jobs.description.check-production-merge-manager",
        "build-rust-root-all-features" => "jobs.description.build-rust-root-all-features",
        "build-rust-desktop-all-features" => "jobs.description.build-rust-desktop-all-features",
        "build-rust-mutator-fault" => "jobs.description.build-rust-mutator-fault",
        "build-rust-merge-manager-fault" => "jobs.description.build-rust-merge-manager-fault",
        "build-xserver" => "jobs.description.build-xserver",
        "build-runtime" => "jobs.description.build-runtime",
        "build-runtime-fault" => "jobs.description.build-runtime-fault",
        "build-runtime-fault-mutator" => "jobs.description.build-runtime-fault-mutator",
        "vm-full-session-chain" => "jobs.description.vm-full-session-chain",
        "vm-full-protocols" => "jobs.description.vm-full-protocols",
        "vm-full-fault-lifecycle" => "jobs.description.vm-full-fault-lifecycle",
        "vm-full-shutdown" => "jobs.description.vm-full-shutdown",
        "vm-full-media-reload" => "jobs.description.vm-full-media-reload",
        "vm-desktop-session-chain" => "jobs.description.vm-desktop-session-chain",
        "vm-desktop-sshfs" => "jobs.description.vm-desktop-sshfs",
        "vm-desktop-sshfs-authentication" => "jobs.description.vm-desktop-sshfs-authentication",
        "vm-mutator-window-control" => "jobs.description.vm-mutator-window-control",
        "vm-mutator-window-control-toolkits" => {
            "jobs.description.vm-mutator-window-control-toolkits"
        }
        "vm-mutator-window-control-cancellation" => {
            "jobs.description.vm-mutator-window-control-cancellation"
        }
        "vm-mutator-conversation-chain" => "jobs.description.vm-mutator-conversation-chain",
        "vm-desktop-appearance" => "jobs.description.vm-desktop-appearance",
        "vm-desktop-application-shortcuts" => "jobs.description.vm-desktop-application-shortcuts",
        "vm-full-display-configuration" => "jobs.description.vm-full-display-configuration",
        "vm-mutator-interactive-exchange" => "jobs.description.vm-mutator-interactive-exchange",
        "vm-desktop-autostart" => "jobs.description.vm-desktop-autostart",
        "vm-desktop-power" => "jobs.description.vm-desktop-power",
        "vm-desktop-removable-media" => "jobs.description.vm-desktop-removable-media",
        "vm-desktop-pam-unlock" => "jobs.description.vm-desktop-pam-unlock",
        "vm-full-keyboard-clipboard" => "jobs.description.vm-full-keyboard-clipboard",
        "vm-vkms-rendering" => "jobs.description.vm-vkms-rendering",
        "build-rust-root-no-default-features" => {
            "jobs.description.build-rust-root-no-default-features"
        }
        "build-rust-core" => "jobs.description.build-rust-core",
        "build-rust-mutator" => "jobs.description.build-rust-mutator",
        "build-rust-merge-manager" => "jobs.description.build-rust-merge-manager",
        "build-rust-desktop-no-default-features" => {
            "jobs.description.build-rust-desktop-no-default-features"
        }
        "build-rust-shared-seeddesk-app-commons" => {
            "jobs.description.build-rust-shared-seeddesk-app-commons"
        }
        "build-rust-shared-seeddesk-app-gpu" => {
            "jobs.description.build-rust-shared-seeddesk-app-gpu"
        }
        "build-rust-shared-seeddesk-app-ui" => "jobs.description.build-rust-shared-seeddesk-app-ui",
        "build-rust-shared-seeddesk-control-ui" => {
            "jobs.description.build-rust-shared-seeddesk-control-ui"
        }
        "build-rust-shared-seeddesk-locale" => "jobs.description.build-rust-shared-seeddesk-locale",
        "build-rust-shared-seeddesk-printing" => {
            "jobs.description.build-rust-shared-seeddesk-printing"
        }
        "osv-root" => "jobs.description.osv-root",
        "osv-shared-seeddesk-app-commons" => "jobs.description.osv-shared-seeddesk-app-commons",
        "app-catalog" => "jobs.description.app-catalog",
        "theme-ratchet" => "jobs.description.theme-ratchet",
        "host-preflight" => "jobs.description.host-preflight",
        "clippy-seeddesk" => "jobs.description.clippy-seeddesk",
        "clippy-seeddesk-ui" => "jobs.description.clippy-seeddesk-ui",
        "clippy-seeddesk-atomic-file" => "jobs.description.clippy-seeddesk-atomic-file",
        "clippy-seeddesk-wait" => "jobs.description.clippy-seeddesk-wait",
        "clippy-seeddesk-protocol-clients" => "jobs.description.clippy-seeddesk-protocol-clients",
        "clippy-seeddesk-core" => "jobs.description.clippy-seeddesk-core",
        "clippy-seeddesk-sound" => "jobs.description.clippy-seeddesk-sound",
        "clippy-seeddesk-asset-repositories" => {
            "jobs.description.clippy-seeddesk-asset-repositories"
        }
        "clippy-seeddesk-lock-card" => "jobs.description.clippy-seeddesk-lock-card",
        "clippy-seeddesk-test-seal" => "jobs.description.clippy-seeddesk-test-seal",
        "clippy-seeddesk-gpu" => "jobs.description.clippy-seeddesk-gpu",
        "clippy-seeddesk-desktop" => "jobs.description.clippy-seeddesk-desktop",
        "clippy-seeddesk-mutator" => "jobs.description.clippy-seeddesk-mutator",
        "clippy-seeddesk-workflow" => "jobs.description.clippy-seeddesk-workflow",
        "clippy-seeddesk-merge-manager" => "jobs.description.clippy-seeddesk-merge-manager",
        "mutator-no-default-features" => "jobs.description.mutator-no-default-features",
        "tests-mutator-workspace" => "jobs.description.tests-mutator-workspace",
        "tests-mutator-host" => "jobs.description.tests-mutator-host",
        "tests-mutator-frontend" => "jobs.description.tests-mutator-frontend",
        "tests-mutator-gate" => "jobs.description.tests-mutator-gate",
        "tests-mutator-soak" => "jobs.description.tests-mutator-soak",
        "tests-mutator-agents" => "jobs.description.tests-mutator-agents",
        "tests-mutator-ui" => "jobs.description.tests-mutator-ui",
        "tests-mutator-portals" => "jobs.description.tests-mutator-portals",
        "tests-mutator-others" => "jobs.description.tests-mutator-others",
        "tests-mutator-merge-manager-daemon" => {
            "jobs.description.tests-mutator-merge-manager-daemon"
        }
        "tests-merge-manager-integration-recovery" => {
            "jobs.description.tests-merge-manager-integration-recovery"
        }
        "tests-merge-manager-landing" => "jobs.description.tests-merge-manager-landing",
        "tests-merge-manager-repair" => "jobs.description.tests-merge-manager-repair",
        "tests-workflow" => "jobs.description.tests-workflow",
        "tests-merge-manager-conflicts" => "jobs.description.tests-merge-manager-conflicts",
        "tests-merge-manager-others" => "jobs.description.tests-merge-manager-others",
        "tests-smithay-robustness" => "jobs.description.tests-smithay-robustness",
        "tests-root-lib-seeddesk" => "jobs.description.tests-root-lib-seeddesk",
        "tests-root-headless-session" => "jobs.description.tests-root-headless-session",
        "tests-root-actual-clients" => "jobs.description.tests-root-actual-clients",
        "tests-root-bin-seeddesk" => "jobs.description.tests-root-bin-seeddesk",
        "tests-root-bin-seeddeskctl" => "jobs.description.tests-root-bin-seeddeskctl",
        "tests-root-bin-app-catalog" => "jobs.description.tests-root-bin-app-catalog",
        "tests-root-bin-recorder" => "jobs.description.tests-root-bin-recorder",
        "tests-root-bin-wayland-probe" => "jobs.description.tests-root-bin-wayland-probe",
        "tests-root-test-controller-licenses" => {
            "jobs.description.tests-root-test-controller-licenses"
        }
        "tests-root-lib-seeddesk-ui" => "jobs.description.tests-root-lib-seeddesk-ui",
        "tests-root-lib-seeddesk-atomic-file" => {
            "jobs.description.tests-root-lib-seeddesk-atomic-file"
        }
        "tests-root-lib-seeddesk-wait" => "jobs.description.tests-root-lib-seeddesk-wait",
        "tests-root-lib-seeddesk-sound" => "jobs.description.tests-root-lib-seeddesk-sound",
        "tests-root-lib-seeddesk-asset-repositories" => {
            "jobs.description.tests-root-lib-seeddesk-asset-repositories"
        }
        "tests-root-lib-seeddesk-gpu" => "jobs.description.tests-root-lib-seeddesk-gpu",
        "tests-root-lib-seeddesk-test-seal" => "jobs.description.tests-root-lib-seeddesk-test-seal",
        "tests-root-nd-lib-seeddesk" => "jobs.description.tests-root-nd-lib-seeddesk",
        "tests-core" => "jobs.description.tests-core",
        "tests-root-nd-bin-seeddeskctl" => "jobs.description.tests-root-nd-bin-seeddeskctl",
        "tests-root-nd-bin-app-catalog" => "jobs.description.tests-root-nd-bin-app-catalog",
        "tests-root-nd-bin-recorder" => "jobs.description.tests-root-nd-bin-recorder",
        "tests-root-nd-test-controller-licenses" => {
            "jobs.description.tests-root-nd-test-controller-licenses"
        }
        "tests-root-nd-lib-seeddesk-ui" => "jobs.description.tests-root-nd-lib-seeddesk-ui",
        "tests-root-nd-lib-seeddesk-atomic-file" => {
            "jobs.description.tests-root-nd-lib-seeddesk-atomic-file"
        }
        "tests-root-nd-lib-seeddesk-wait" => "jobs.description.tests-root-nd-lib-seeddesk-wait",
        "tests-root-nd-lib-seeddesk-sound" => "jobs.description.tests-root-nd-lib-seeddesk-sound",
        "tests-root-nd-lib-seeddesk-asset-repositories" => {
            "jobs.description.tests-root-nd-lib-seeddesk-asset-repositories"
        }
        "tests-root-nd-lib-seeddesk-gpu" => "jobs.description.tests-root-nd-lib-seeddesk-gpu",
        "tests-desktop-bin-seeddesk-desktop" => {
            "jobs.description.tests-desktop-bin-seeddesk-desktop"
        }
        "tests-desktop-bin-session-bus-holder" => {
            "jobs.description.tests-desktop-bin-session-bus-holder"
        }
        "tests-desktop-test-protocol-compatibility" => {
            "jobs.description.tests-desktop-test-protocol-compatibility"
        }
        "py-mutator-lane" => "jobs.description.py-mutator-lane",
        "py-release-builds" => "jobs.description.py-release-builds",
        "py-runtime-components" => "jobs.description.py-runtime-components",
        "py-vm-repetition" => "jobs.description.py-vm-repetition",
        "py-gate-slots" => "jobs.description.py-gate-slots",
        "py-release-acceptance" => "jobs.description.py-release-acceptance",
        "py-audio-source" => "jobs.description.py-audio-source",
        "py-check-identity" => "jobs.description.py-check-identity",
        "py-compiler-cache" => "jobs.description.py-compiler-cache",
        "py-vm-harness" => "jobs.description.py-vm-harness",
        "py-terminal-command" => "jobs.description.py-terminal-command",
        "py-flake-hunt" => "jobs.description.py-flake-hunt",
        "py-removable-reader" => "jobs.description.py-removable-reader",
        "py-dependency-security" => "jobs.description.py-dependency-security",
        "py-audio-actor" => "jobs.description.py-audio-actor",
        "py-diagnostic-cleanup" => "jobs.description.py-diagnostic-cleanup",
        "py-dependency-updates" => "jobs.description.py-dependency-updates",
        "py-cargo-lockfile" => "jobs.description.py-cargo-lockfile",
        "py-dependency-what-if" => "jobs.description.py-dependency-what-if",
        "py-process-scope" => "jobs.description.py-process-scope",
        "py-bounded-scheduler" => "jobs.description.py-bounded-scheduler",
        "py-resource-scheduler" => "jobs.description.py-resource-scheduler",
        "py-removable-diagnostics" => "jobs.description.py-removable-diagnostics",
        "py-mutator-vm-mode" => "jobs.description.py-mutator-vm-mode",
        "py-apps-catalog" => "jobs.description.py-apps-catalog",
        "py-style-gallery" => "jobs.description.py-style-gallery",
        "py-gate-lanes" => "jobs.description.py-gate-lanes",
        "py-gate-records" => "jobs.description.py-gate-records",
        "py-build-caches" => "jobs.description.py-build-caches",
        "py-dependency-record-cache" => "jobs.description.py-dependency-record-cache",
        "py-flake-gate" => "jobs.description.py-flake-gate",
        "py-vm-harness-runtime" => "jobs.description.py-vm-harness-runtime",
        "py-vm-input" => "jobs.description.py-vm-input",
        "py-scenario-runtime" => "jobs.description.py-scenario-runtime",
        "py-desktop-sshfs" => "jobs.description.py-desktop-sshfs",
        "py-desktop-removable" => "jobs.description.py-desktop-removable",
        "py-desktop-printing" => "jobs.description.py-desktop-printing",
        "py-desktop-shortcuts" => "jobs.description.py-desktop-shortcuts",
        "py-desktop-terminal" => "jobs.description.py-desktop-terminal",
        "py-desktop-scenarios" => "jobs.description.py-desktop-scenarios",
        "py-audio" => "jobs.description.py-audio",
        "py-mutator-scenarios" => "jobs.description.py-mutator-scenarios",
        "py-full-scenarios" => "jobs.description.py-full-scenarios",
        "py-test-jobs" => "jobs.description.py-test-jobs",
        "py-test-job-gate" => "jobs.description.py-test-job-gate",
        "py-test-job-coverage" => "jobs.description.py-test-job-coverage",
        "py-theme-ratchet" => "jobs.description.py-theme-ratchet",
        "py-desktop-test-registration" => "jobs.description.py-desktop-test-registration",
        "py-fresh-install-footprint" => "jobs.description.py-fresh-install-footprint",
        "doctests-seeddesk-app-commons" => "jobs.description.doctests-seeddesk-app-commons",
        "doctests-seeddesk-app-gpu" => "jobs.description.doctests-seeddesk-app-gpu",
        "doctests-seeddesk-app-ui" => "jobs.description.doctests-seeddesk-app-ui",
        "doctests-seeddesk-control-ui" => "jobs.description.doctests-seeddesk-control-ui",
        "doctests-seeddesk-locale" => "jobs.description.doctests-seeddesk-locale",
        "doctests-seeddesk-printing" => "jobs.description.doctests-seeddesk-printing",
        "tests-shared-seeddesk-app-commons" => "jobs.description.tests-shared-seeddesk-app-commons",
        "tests-shared-seeddesk-app-gpu" => "jobs.description.tests-shared-seeddesk-app-gpu",
        "tests-shared-seeddesk-app-ui" => "jobs.description.tests-shared-seeddesk-app-ui",
        "tests-shared-seeddesk-control-ui" => "jobs.description.tests-shared-seeddesk-control-ui",
        "tests-shared-seeddesk-locale" => "jobs.description.tests-shared-seeddesk-locale",
        "tests-shared-seeddesk-printing" => "jobs.description.tests-shared-seeddesk-printing",
        "tests-shared-seeddesk-printing-spooler" => {
            "jobs.description.tests-shared-seeddesk-printing-spooler"
        }
        "py-placement-simulator" => "jobs.description.py-placement-simulator",
        _ => return &job.description,
    };
    panels_localization::text(key)
}
