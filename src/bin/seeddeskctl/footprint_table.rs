//! The privileged installation's declared host objects and durable provenance.
//! Format and removal constraints: docs/agents/reference/INSTALL_FOOTPRINT.md.

#[cfg(test)]
use anyhow::bail;
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Kind {
    PrivateRoot,
    // Written by explicit host setup, beside the frozen controller record.
    PrivateRecord,
    #[allow(dead_code)] // frozen record/removal vocabulary
    PublishedName,
    // A SeedDesk-named drop-in explicit setup publishes from its own record:
    // the account's hardware fixes. Placeholder rows name the pattern.
    OwnedDropIn,
    VolatileRuntime,
    SharedSettingOnlyRaised,
    HostPackage,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Removal {
    Remove,
    CheckDependents,
    NeverUndo,
    GoneAtReboot,
}

#[derive(Clone, Copy)]
pub(crate) enum Installation {
    PrivateRoot,
    Inventory,
    /// Published by explicit setup under the names and digests this private
    /// record lists; uninstall removes exactly the recorded unchanged files.
    Recorded,
}

/// What explicit setup recorded about the account's hardware fixes.
pub(crate) const HARDWARE_FIXES_RECORD: &str = "/var/lib/seeddesk/hardware-fixes-v1.json";

pub(crate) struct Entry {
    pub(crate) path: &'static str,
    pub(crate) description: &'static str,
    pub(crate) kind: Kind,
    pub(crate) survives_reboot: bool,
    pub(crate) removal: Removal,
    pub(crate) dependents: &'static str,
    pub(crate) installation: Installation,
}

impl Entry {
    const fn package(path: &'static str, description: &'static str) -> Self {
        Self { path, description, kind: Kind::HostPackage, survives_reboot: true,
            removal: Removal::NeverUndo,
            dependents: "Owned by seeddesk-host-install; remove through the native package manager, never the controller install record.",
            installation: Installation::Inventory }
    }
    const fn runtime(path: &'static str, description: &'static str) -> Self {
        Self {
            path,
            description,
            kind: Kind::VolatileRuntime,
            survives_reboot: false,
            removal: Removal::GoneAtReboot,
            dependents: "",
            installation: Installation::Inventory,
        }
    }
}

/// Exact persistent paths; runtime tree/pattern and system-object rows are an
/// inventory, not permission to recursively delete somebody else's cgroups.
pub(crate) const FOOTPRINT: &[Entry] = &[
    Entry { path: seeddesk::locations::PRIVATE_ROOT, description: "SeedDesk's private installation, maintenance controller, migration evidence, state, reports and install record",
        kind: Kind::PrivateRoot, survives_reboot: true, removal: Removal::Remove,
        dependents: "Only SeedDesk resolves this tree; apply the chosen state-retention level.", installation: Installation::PrivateRoot },
    Entry { path: "/var/lib/seeddesk/host-dependency-packages-v1.json", description: "Proven-new automatic dependency names and exact versions from explicit host setup",
        kind: Kind::PrivateRecord, survives_reboot: true, removal: Removal::Remove,
        dependents: "Remove through the private-root policy after checked package cleanup; keep with --keep-packages or --disable. Unreadable provenance never blocks install or login.", installation: Installation::Inventory },
    Entry { path: HARDWARE_FIXES_RECORD, description: "Which of the account's hardware fixes explicit setup applied, and the digest of every drop-in it wrote for them",
        kind: Kind::PrivateRecord, survives_reboot: true, removal: Removal::Remove,
        dependents: "Remove through the private-root policy after the recorded drop-ins; keep with --disable.", installation: Installation::Inventory },
    Entry { path: seeddesk::locations::ROOT_STATES_DIRECTORY, description: "Archived host-package states (up to 10) paired with saved SeedDesk builds",
        kind: Kind::PrivateRecord, survives_reboot: true, removal: Removal::Remove,
        dependents: "Remove through the private-root policy; keep with --keep-packages or --disable.", installation: Installation::Inventory },
    Entry { path: seeddesk::locations::CURRENT_ROOT_STATE_ID_PATH, description: "Active host root-state digest (or pending marker while host setup or saved-build activation writes packages)",
        kind: Kind::PrivateRecord, survives_reboot: true, removal: Removal::Remove,
        dependents: "Remove through the private-root policy; keep with --keep-packages or --disable.", installation: Installation::Inventory },
    Entry { path: seeddesk::locations::ROOT_STATE_HEARTBEATS_DIRECTORY, description: "Per-root-state last-booted LRU timestamps updated by the privileged service after READY=1",
        kind: Kind::PrivateRecord, survives_reboot: true, removal: Removal::Remove,
        dependents: "Remove through the private-root policy; keep with --keep-packages or --disable.", installation: Installation::Inventory },
    Entry { path: "/etc/modprobe.d/seeddesk-fix-<name>.conf", description: "Module options and blocked modules of the account's hardware fix <name>",
        kind: Kind::OwnedDropIn, survives_reboot: true, removal: Removal::Remove,
        dependents: "Only the recorded unchanged bytes are removed, by setup when the fix goes and by uninstall; an edited copy stays and is no longer SeedDesk's.", installation: Installation::Recorded },
    Entry { path: "/etc/udev/rules.d/90-seeddesk-fix-<name>.rules", description: "Input device properties of the account's hardware fix <name>",
        kind: Kind::OwnedDropIn, survives_reboot: true, removal: Removal::Remove,
        dependents: "Only the recorded unchanged bytes are removed, by setup when the fix goes and by uninstall; an edited copy stays and is no longer SeedDesk's.", installation: Installation::Recorded },
    Entry::package("/etc/wireplumber/main.lua.d/89-seeddesk-managed-client.lua", "Managed PipeWire class deny rule for WirePlumber 0.4"),
    Entry::package("/etc/wireplumber/wireplumber.conf.d/90-seeddesk-managed-client.conf", "Managed PipeWire class deny rule for WirePlumber 0.5"),
    Entry::package("/usr/share/wireplumber/scripts/seeddesk-managed-client.lua", "Managed PipeWire class deny acknowledgement"),
    Entry::package(crate::user_namespaces::PROFILE_PATH, "Package-owned AppArmor user namespace exception"),
    Entry::package(seeddesk::sandbox::USER_NAMESPACE_EXEC, "Package-owned user namespace exec entry"),
    Entry::package(seeddesk::locations::SESSION_ENTRY_PATH, "Package-owned display-manager session named seeddesk"),
    Entry::runtime("/var/lib/seeddesk/crashes/account-exit-*", "Broker exit device-holder evidence the privileged service records: root-owned, bounded to 32 files and 30 days"),
    Entry::runtime("/run/seeddesk-root-setup-*", "Explicit root setup's protected 0700 temporary kit; bounded to 32 files and 2 MiB; normal cleanup or bounded proven-stopped cleanup on the next setup"),
    Entry::runtime("/run/seeddesk-root-setup-*/.setup-lifetime-v1", "Root setup's atomic 0600 setup PID and start-time cleanup evidence and unpublished sibling; never launch authority; uncertain stages stay until reboot"),
    Entry::runtime("/run/seeddesk-root-packages-*", "Explicit root setup's protected 0700 package archives and maintenance transfer; normal temporary-directory cleanup, otherwise gone at reboot"),
    Entry::runtime("/run/seeddesk-root-activate-*", "Private root-state activation staging directory for native package installation; removed on exit, otherwise gone at reboot"),
    Entry::package("/usr/lib/seeddesk/unlock/default-service", "Declared unlock service template; fixed spawner publishes the private policy only in explicit sudo setup"),
    Entry::package("/usr/lib/seeddesk/unlock/fingerprint-service", "Declared fingerprint unlock service template; fixed spawner publishes the private policy only in explicit sudo setup"),
    Entry::package("/usr/lib/seeddesk/unlock/security-key-service", "Declared security-key unlock service template; fixed spawner publishes the private policy only in explicit sudo setup"),
    Entry::package("/usr/lib/seeddesk/printing-admin-v1", "Fixed versioned local scheduler and queue administration; PolicyKit authorization required"),
    Entry::package("/usr/share/polkit-1/actions/org.seeddesk.printing-admin-v1.policy", "Administrator authorization for the exact installed printing helper"),
    Entry::package(concat!("/", seeddesk::seeddesk_location!(ROOT_STATE_ACTIVATE_RELATIVE_PATH)), "Fixed versioned root-state package activator; PolicyKit auth_admin or sudo required"),
    Entry::package(concat!("/", seeddesk::seeddesk_location!(ROOT_STATE_ACTIVATE_POLICY_RELATIVE_PATH)), "Administrator authorization (auth_admin) for switching archived SeedDesk host packages"),
    Entry::package(concat!("/", seeddesk::seeddesk_location!(SAVED_BUILD_CLI_RELATIVE_PATH)), "Host-packaged saved-build inspection and recovery CLI"),
    Entry::package(concat!("/", seeddesk::seeddesk_location!(PRIVILEGED_SERVICE_HELPER_RELATIVE_PATH)), "Fixed enrollment, priority and content-free I/O service"),
    Entry::package(concat!("/", seeddesk::seeddesk_location!(PRIVILEGED_CENSUS_LIBRARY_RELATIVE_PATH)), "Native process I/O census shared library loaded by the unprivileged process I/O unit"),
    Entry::package(concat!("/", seeddesk::seeddesk_location!(PRIVILEGED_SERVICE_MODULES_RELATIVE_DIRECTORY)), "Root-owned privileged runtime and operation modules; all files below are host-package owned"),
    Entry::package(concat!("/", seeddesk::seeddesk_location!(PRIVILEGED_SERVICE_CONFIGURATION_RELATIVE_PATH)), "Installed desktop account provenance: NSS name and UID"),
    Entry::package(concat!("/", seeddesk::seeddesk_location!(PRIVILEGED_SERVICE_UNIT_RELATIVE_PATH)), "Fixed privileged service unit"),
    Entry::package(concat!("/", seeddesk::seeddesk_location!(PRIVILEGED_SERVICE_SOCKET_UNIT_RELATIVE_PATH)), "Versioned privileged protocol socket unit"),
    Entry::package(concat!("/", seeddesk::seeddesk_location!(PRIVILEGED_SERVICE_BOOT_DROP_IN_RELATIVE_PATH)), "Start the privileged socket at boot without an enablement link"),
    Entry::package(concat!("/", seeddesk::seeddesk_location!(PRIVILEGED_IO_SERVICE_UNIT_RELATIVE_PATH)), "Unprivileged dynamic-user process I/O census and counter unit; stops with the privileged service"),
    Entry::package(concat!("/", seeddesk::seeddesk_location!(PRIVILEGED_IO_SOCKET_UNIT_RELATIVE_PATH)), "Root-only process I/O handoff socket unit; stops with the privileged service"),
    Entry::package(concat!("/", seeddesk::seeddesk_location!(PRIVILEGED_PRIORITY_SERVICE_UNIT_RELATIVE_PATH)), "Unprivileged dynamic-user process priority unit; stops with the privileged service"),
    Entry::package(concat!("/", seeddesk::seeddesk_location!(PRIVILEGED_PRIORITY_SOCKET_UNIT_RELATIVE_PATH)), "Root-only process priority handoff socket unit; stops with the privileged service"),
    Entry::package(concat!("/", seeddesk::seeddesk_location!(NETWORK_SERVICE_HELPER_RELATIVE_PATH)), "Fixed application groups and BPF counter service"),
    Entry::package(concat!("/", seeddesk::seeddesk_location!(NETWORK_SERVICE_UNIT_RELATIVE_PATH)), "Independent fixed cgroup/network unit"),
    Entry::package(concat!("/", seeddesk::seeddesk_location!(NETWORK_SERVICE_SOCKET_UNIT_RELATIVE_PATH)), "Independent cgroup/network socket unit"),
    Entry::package(concat!("/", seeddesk::seeddesk_location!(NETWORK_SERVICE_BOOT_DROP_IN_RELATIVE_PATH)), "Start the cgroup/network socket at boot"),
    Entry::runtime(seeddesk::locations::NETWORK_SERVICE_RUNTIME_DIRECTORY, "Network component socket; package prerm stops its socket and service"),
    Entry::runtime(seeddesk::locations::NETWORK_SERVICE_BPF_DIRECTORY, "Root-only bpffs directory, the only part of bpffs the network service binds; created empty before each start, gone at reboot"),
    Entry::runtime("/run/seeddesk-network-bpf", "Empty mount point systemd makes for the network service's BindPaths view of its bpffs directory; gone at reboot"),
    Entry::runtime(seeddesk::locations::NETWORK_SERVICE_COUNTER_PIN_PATH, "Transient root-only map pin; the network service removes its fixed stale pin before creating a read-only template"),
    Entry::runtime(seeddesk::locations::PRIVILEGED_SERVICE_RUNTIME_DIRECTORY, "Privileged protocol socket, root-only process I/O and priority handoff sockets, protected dedicated-core origins and hidraw ACL restoration records; package prerm stops the sockets and services"),
    Entry::package(concat!("/",seeddesk::seeddesk_location!(SPAWNER_RELATIVE_DIRECTORY)), "Fixed native console opener, display-manager preparer, session guard and background holder"),
    Entry::package(seeddesk::spawner::DISPLAY_MANAGER_ADOPTION_MARKER, "Fixed display-manager account adoption capability; package-owned regular file"),
    Entry::package("/usr/lib/systemd/system/user@<uid>.service.d/60-seeddesk-io.conf", "Delegate I/O control to the installed account's user manager for weighted scheduler jobs"),
    Entry::runtime("/run/systemd/transient/seeddesk-refresh-user-io.service", "Package upgrade asks the selected account's running user manager to rediscover newly available I/O control as that account. systemd collects this transient service on exit"),
    Entry::package("/usr/lib/systemd/system/seeddesk-login-preparer.socket", "Desktop-account-only socket of the one-shot display-manager login preparer"),
    Entry::package("/usr/lib/systemd/system/seeddesk-login-preparer@.service", "One-shot display-manager login preparer, ending once the login's supervisor is born"),
    Entry::package("/usr/lib/systemd/system/sockets.target.d/50-seeddesk-login-preparer.conf", "Start the display-manager preparer socket at boot"),
    Entry::runtime("/run/seeddesk-login", "Display-manager preparer socket directory; removed when the socket stops"),
    Entry::package(concat!("/", seeddesk::seeddesk_location!(BACKGROUND_WORK_VENDOR_UNIT_RELATIVE_PATH)), "Fixed background holder/provisioner"),
    Entry::package(concat!("/", seeddesk::seeddesk_location!(HOST_RUNTIME_UNIT_RELATIVE_PATH)), "Create protected root login-record parent and machine X11 directory at package setup/boot"),
    Entry::runtime("/run/seeddesk/login-session", "Prepared logind scope, which the console opener or display-manager preparer publishes after its logind proof"),
    Entry::runtime("/run/seeddesk/running-v1", "Installed version that prepared the running login, with its supervisor's identity; the console opener retires it at logout"),
    Entry::runtime("/run/seeddesk/.running-v1-<pid>", "Root-only atomic running-record publication sibling"),
    Entry::runtime("/run/seeddesk/console-opener-v1", "Console opener's PID, start time and the in-place handoffs it takes, which the package's configure step reads; the opener retires it at logout"),
    Entry::runtime("/run/seeddesk/.console-opener-v1-<pid>", "Root-only atomic console-opener-record publication sibling"),
    Entry::runtime("/run/seeddesk/launches", "Empty root-owned 0755 mountpoint; only a login's session view mounts the account's launch runtime tmpfs there"),
    Entry::runtime("/run/seeddesk/.login-session-<spawner nonce>", "Root-only atomic login-record publication sibling"),
    Entry { path: "/tmp/.X11-unix", description: "Shared machine X11 directory: create sticky 1777 if absent, preserve existing administrator mode",
        kind: Kind::SharedSettingOnlyRaised, survives_reboot: false, removal: Removal::NeverUndo,
        dependents: "Other X servers share this directory; never remove it on uninstall.", installation: Installation::Inventory },
    Entry::runtime("/tmp/.seeddesk-session-<nonce>","Private disk-backed session temporary storage: account-owned 0700 wrapper around root's sticky tmp; nothing in SeedDesk empties or removes it, so it and what the session left stay until the host's own /tmp cleanup, usually at boot"),
    Entry::package(concat!("/", seeddesk::seeddesk_location!(CONSOLE_LOGIN_TEMPLATE_RELATIVE_PATH)), "Fixed VT9 console login template"),
    Entry::package(concat!("/", seeddesk::seeddesk_location!(CONSOLE_LOGIN_ENTRY_RELATIVE_PATH)), "Console entry executed only after runuser drops to the account"),
    Entry::package(concat!("/", seeddesk::seeddesk_location!(CONSOLE_LOGIN_POLICY_RELATIVE_PATH)), "Local active account start/stop policy for its own console instance, and stop of the background holder at a display-manager logout"),
    Entry::runtime("seeddesk-login@<account>.service", "Console holder instance and PAM/logind resources owned by systemd"),
    Entry::runtime("/run/systemd/system/seeddesk-login@.service", "Runtime mask the install package's removal puts on the console login template so no console instance starts while the package's files go; the package's configure step lifts it, otherwise it ends at reboot"),
    Entry::package(concat!("/", seeddesk::seeddesk_location!(HOST_POWER_CONFIGURATION_RELATIVE_PATH)), "Desktop account the fixed shutdown/reboot rule names"),
    Entry::package(concat!("/", seeddesk::seeddesk_location!(HOST_POWER_ATOMIC_FILE_RELATIVE_PATH)), "Whole-file publication used by the packaged DDC access helper"),
    Entry::package(concat!("/", seeddesk::seeddesk_location!(HOST_POWER_LOCK_CONTEXT_RELATIVE_PATH)), "Typed lock diagnostics used by the packaged DDC access helper"),
    Entry::package(concat!("/", seeddesk::seeddesk_location!(HOST_POWER_POLKIT_RULE_RELATIVE_PATH)), "Active local desktop account shutdown/reboot of its own session only; no other-login, inhibitor, sleep or unit-manager grant"),
    Entry::package(concat!("/", seeddesk::seeddesk_location!(HOST_DDC_HELPER_RELATIVE_PATH)), "Fixed external-connector account ACL reconciliation; no I2C transactions"),
    Entry::package(concat!("/", seeddesk::seeddesk_location!(HOST_DDC_CONFIGURATION_RELATIVE_PATH)), "Selected account identity for external-monitor node ACLs"),
    Entry::package(concat!("/", seeddesk::seeddesk_location!(HOST_DDC_UDEV_RULE_RELATIVE_PATH)), "Reconcile external-connector grants on DRM and i2c-dev events"),
    Entry { path: concat!("/", seeddesk::seeddesk_location!(HOST_DDC_STATE_RELATIVE_DIRECTORY)), description: "Boot-local DDC ACL provenance, typed lock and removal tombstone",
        kind: Kind::VolatileRuntime, survives_reboot: false, removal: Removal::GoneAtReboot,
        dependents: "Package prerm restores only unchanged own grants; retain withdrawals and removal tombstone until reboot.", installation: Installation::Inventory },
    Entry::runtime(seeddesk::locations::RUNTIME_DIRECTORY, "Fixed root login-record parent"),
    Entry::runtime(seeddesk::seeddesk_location!(SESSION_FILESYSTEMS_DIRECTORY), "Root-owned 0711 parent the spawner makes for per-account session filesystems; gone at reboot"),
    Entry::runtime(concat!(seeddesk::seeddesk_location!(SESSION_FILESYSTEMS_DIRECTORY), "/<uid>"), "Per-account private tmpfs mount, managed by session_filesystems; unmount through the session lifecycle"),
    Entry::runtime(seeddesk::locations::HOST_SESSION_RECORD_PATH, "Parallel host-session record and sibling .*.tmp staging files"),
    Entry::runtime(seeddesk::locations::RETIREMENT_RECORD_PATH, "Retirement record and its temporary sibling files"),
    Entry::runtime(seeddesk::locations::LAUNCH_OPERATION_LOCK_PATH, "Controller operation lock and acquisition diagnostic"),
    Entry::runtime("/sys/fs/cgroup/seeddesk-background-work.service", "Delegated background group, enrollment leaf and job descendants; control files and ownership"),
    Entry::runtime("/run/systemd/system.control/seeddesk-background-work.service.d", "Systemd-owned runtime AllowedCPUs and MemoryHigh property drop-ins for the fixed package holder"),
    Entry::runtime("/sys/fs/cgroup/seeddesk-dedicated-cores-*", "Dedicated-core partitions and their control files"),
    Entry::runtime("SeedDesk logind session scope", "Broker/login cgroup membership, cgroup.kill and systemd resources under the discovered session scope; a protected login enables memory in its cgroup.subtree_control"),
    Entry::runtime("/sys/fs/cgroup/user.slice/user-*.slice/session-*.scope/login-leader", "Fixed root-owned 0755 group a protected login moves the processes standing directly in its scope to (its PAM leader, a display manager's session program), so the scope can give its children memory control; no controller enablement"),
    Entry::runtime("/sys/fs/cgroup/user.slice/user-*.slice/session-*.scope/seeddesk-generation", "Fixed root-owned 0755 desktop group and membership below the verified account login; no controller enablement"),
    Entry::runtime("/sys/fs/cgroup/user.slice/user-*.slice/session-*.scope/seeddesk", "Account-delegated 0755 group below the verified account login (directory, cgroup.procs, cgroup.threads, cgroup.subtree_control and cgroup.kill owned by the account) with the fixed root-owned 0755 supervisor group; the account makes its launch groups there. A protected login keeps cgroup.subtree_control root's with memory enabled and sets root's memory.min and memory.low"),
    Entry::runtime("/sys/fs/cgroup/user.slice/user-*.slice/session-*.scope/seeddesk/seeddesk-generation", "Broker group: in a protected login root makes it 0755 with root's memory.min and memory.low, handing the account cgroup.procs, cgroup.threads and cgroup.kill; otherwise the account's supervisor makes it"),
    Entry::runtime("/sys/fs/cgroup/user.slice/user-*.slice/session-*.scope/seeddesk/seeddesk-saved-build-recorder", "Bounded account leaf cgroup for post-readiness saved-build recording; torn down on logout"),
    Entry { path: "/run/systemd/system.control/user.slice.d", description: "Systemd-owned runtime MemoryMin and MemoryLow drop-ins a protected login raises to its floor through systemctl set-property --runtime",
        kind: Kind::SharedSettingOnlyRaised, survives_reboot: false, removal: Removal::NeverUndo,
        dependents: "Only raised, never lowered: an administrator's larger value stays, and logout or uninstall leaves the floor until reboot.", installation: Installation::Inventory },
    Entry { path: "/run/systemd/system.control/user-*.slice.d", description: "Systemd-owned runtime MemoryMin and MemoryLow drop-ins a protected login raises on its user slice; for a transient slice systemd keeps them in /run/systemd/transient instead",
        kind: Kind::SharedSettingOnlyRaised, survives_reboot: false, removal: Removal::NeverUndo,
        dependents: "Only raised, never lowered: an administrator's larger value stays; systemd drops a transient slice's with the slice, otherwise they last until reboot.", installation: Installation::Inventory },
    Entry::runtime("/run/systemd/transient/session-*.scope.d", "Systemd-owned runtime IOWeight, MemoryMin and MemoryLow drop-ins SeedDesk raises on its own transient scope; systemd drops them with the scope"),
    Entry::runtime("/sys/fs/cgroup/user.slice/user-*.slice/session-*.scope/seeddesk-guard", "Fixed root-owned 0755 group of the login's confined session X11 guard; no controller enablement"),
    Entry { path: "/sys/class/backlight/<device>/brightness", description: "Backlight brightness selected by the user; systemd-backlight may preserve it across reboots",
        kind: Kind::SharedSettingOnlyRaised, survives_reboot: true, removal: Removal::NeverUndo,
        dependents: "User and host power policy own this value; uninstall must never restore an earlier brightness.", installation: Installation::Inventory },
    Entry { path: "/sys/class/leds/<keyboard-backlight>/brightness", description: "Native keyboard brightness, which logind sets for the login; no other LED attributes",
        kind: Kind::SharedSettingOnlyRaised, survives_reboot: false, removal: Removal::NeverUndo,
        dependents: "User and host power policy own this value; uninstall must never restore an earlier brightness.", installation: Installation::Inventory },
    Entry::package("/usr/lib/sysusers.d/seeddesk-x11-guard.conf", "Package-declared system account of the session X11 guard"),
    Entry::package("/usr/share/seeddesk/selinux/seeddesk-login.cil", "Package-declared SELinux rule letting SeedDesk's login service start the account's programs in its own context"),
    Entry { path: "SELinux policy module seeddesk-login", description: "The rule above, loaded with semodule only where SELinux is enabled; the policy store rebuilds its active policy",
        kind: Kind::HostPackage, survives_reboot: true, removal: Removal::NeverUndo,
        dependents: "The package loads it on install and upgrade and removes it with semodule -r when it is erased; the controller never edits the policy store.", installation: Installation::Inventory },
    Entry { path: "seeddesk-x11-guard system account", description: "Locked system user and group systemd-sysusers creates for the session X11 guard; no home, shell or files",
        kind: Kind::SharedSettingOnlyRaised, survives_reboot: true, removal: Removal::NeverUndo,
        dependents: "System accounts stay allocated after uninstall so their number is never reused for another owner.", installation: Installation::Inventory },
    Entry { path: "/dev/i2c-<external-connector-adapter>", description: "Selected account ACL on a uniquely associated external-monitor I2C node; no mask widening",
        kind: Kind::SharedSettingOnlyRaised, survives_reboot: false, removal: Removal::NeverUndo,
        dependents: "The fixed package restores only unchanged recorded ACL bytes on the same node. Administrator edits and withdrawals remain authoritative.", installation: Installation::Inventory },
];

/// A read-only view of the compiled table, independent of installation state.
/// Null metadata means the inventory row declares no single type/mode/owner.
pub(crate) fn installation_footprint() -> serde_json::Value {
    serde_json::json!({
        "schema": 1,
        "entries": FOOTPRINT.iter().map(|entry| {
            let (file_type, mode) = match entry.installation {
                Installation::PrivateRoot => (Some("directory"), None),
                Installation::Inventory => (None, None),
                Installation::Recorded => (Some("file"), Some("0644")),
            };
            serde_json::json!({
                "path": entry.path, "description": entry.description,
                "kind": entry.kind, "survives_reboot": entry.survives_reboot,
                "removal": entry.removal, "dependents": entry.dependents,
                "type": file_type, "mode": mode,
                "uid": if matches!(entry.kind, Kind::PrivateRoot | Kind::PublishedName | Kind::HostPackage) { Some(0) } else { None },
                "directory_descendants": matches!(entry.kind, Kind::PrivateRoot | Kind::VolatileRuntime),
            })
        }).collect::<Vec<_>>()
    })
}

pub(crate) const RECORD_PATH: &str = seeddesk::locations::INSTALL_RECORD_PATH;
pub(crate) const RECORD_VERSION: u32 = 1;
pub(crate) const MAX_RECORD_BYTES: u64 = 1024 * 1024;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Origin {
    Created,
    PredatesRecord,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum WriteState {
    Pending,
    Complete,
}

#[derive(Debug, Deserialize, Serialize)]
pub(crate) struct RecordedEntry {
    pub(crate) origin: Origin,
    pub(crate) state: WriteState,
    /// None for the private directory; links hash their raw target bytes.
    pub(crate) sha256: Option<String>,
    pub(crate) build: String,
}

#[derive(Debug, Deserialize, Serialize)]
pub(crate) struct InstallRecord {
    pub(crate) version: u32,
    pub(crate) entries: BTreeMap<String, RecordedEntry>,
}

#[cfg(test)]
pub(crate) fn verify_existing_with_owner(
    root: &Path,
    trusted_owner: fn(u32) -> bool,
) -> Result<()> {
    validate_entries(FOOTPRINT)?;
    for entry in FOOTPRINT.iter().filter(|entry| {
        entry.survives_reboot
            && entry.removal != Removal::NeverUndo
            && entry.kind != Kind::PrivateRecord
    }) {
        let absolute = Path::new(entry.path);
        let parent = absolute
            .parent()
            .context("footprint has no parent")?
            .to_str()
            .context("invalid parent")?;
        if !check_directory(root, parent, trusted_owner, false)? {
            continue;
        }
        match fs::symlink_metadata(root.join(absolute.strip_prefix("/")?)) {
            Ok(metadata) => match entry.installation {
                Installation::PrivateRoot => ensure!(
                    metadata.is_dir()
                        && !metadata.file_type().is_symlink()
                        && trusted_owner(metadata.uid())
                        && metadata.mode() & 0o022 == 0,
                    "private root is not protected"
                ),
                Installation::Recorded => ensure!(
                    metadata.is_file() && !metadata.file_type().is_symlink(),
                    "{} is not a regular published file",
                    entry.path
                ),
                Installation::Inventory => bail!("persistent inventory needs an installer"),
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error).context("inspect persistent footprint"),
        }
    }
    Ok(())
}

pub(crate) fn private_root() -> Result<&'static Entry> {
    FOOTPRINT
        .iter()
        .find(|entry| entry.kind == Kind::PrivateRoot)
        .context("no private root in footprint")
}

pub(crate) fn validate_entries(entries: &[Entry]) -> Result<()> {
    for entry in entries {
        ensure!(
            !entry.description.is_empty(),
            "footprint entry has no description"
        );
        ensure!(
            !entry.survives_reboot
                || !matches!(entry.installation, Installation::Inventory)
                || entry.removal == Removal::NeverUndo
                || entry.kind == Kind::PrivateRecord,
            "persistent removable inventory needs an installer"
        );
        match entry.kind {
            Kind::PrivateRoot | Kind::PrivateRecord | Kind::OwnedDropIn => ensure!(
                entry.survives_reboot && entry.removal == Removal::Remove,
                "invalid private footprint"
            ),
            Kind::PublishedName => ensure!(
                entry.survives_reboot
                    && entry.removal == Removal::CheckDependents
                    && !entry.dependents.is_empty(),
                "published name needs dependent checks"
            ),
            Kind::VolatileRuntime => ensure!(
                !entry.survives_reboot && entry.removal == Removal::GoneAtReboot,
                "invalid runtime footprint"
            ),
            Kind::SharedSettingOnlyRaised => ensure!(
                entry.removal == Removal::NeverUndo,
                "shared settings must never be undone"
            ),
            Kind::HostPackage => ensure!(
                entry.survives_reboot && entry.removal == Removal::NeverUndo,
                "package files must be removed through their package"
            ),
        }
    }
    Ok(())
}

pub(crate) const CORRUPT_PREFIX: &str = "install-record.json.corrupt-";
pub(crate) const MAX_CORRUPT_RECORD_BACKUPS: usize = 8;

pub(crate) enum LoadedRecord {
    Current(InstallRecord),
    Newer(u64),
    Corrupt(anyhow::Error),
}

pub(crate) fn empty_record() -> InstallRecord {
    InstallRecord {
        version: RECORD_VERSION,
        entries: BTreeMap::new(),
    }
}

pub(crate) fn load_record(path: &Path, trusted_owner: fn(u32) -> bool) -> Result<LoadedRecord> {
    match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)
    {
        Ok(file) => {
            let metadata = file.metadata()?;
            ensure!(
                metadata.is_file() && trusted_owner(metadata.uid()) && metadata.mode() & 0o077 == 0,
                "install record is not a protected regular file"
            );
            if metadata.len() > MAX_RECORD_BYTES {
                return Ok(LoadedRecord::Corrupt(anyhow::anyhow!(
                    "install record exceeds its size limit"
                )));
            }
            let parsed = (|| -> Result<LoadedRecord> {
                let value: serde_json::Value =
                    serde_json::from_reader(file.take(MAX_RECORD_BYTES + 1))?;
                let version = value
                    .get("version")
                    .and_then(serde_json::Value::as_u64)
                    .context("install record has no version")?;
                // Inspect the envelope before interpreting any newer contents.
                if version > u64::from(RECORD_VERSION) {
                    return Ok(LoadedRecord::Newer(version));
                }
                ensure!(
                    version == u64::from(RECORD_VERSION),
                    "unsupported install record version"
                );
                Ok(LoadedRecord::Current(serde_json::from_value(value)?))
            })();
            Ok(parsed.unwrap_or_else(LoadedRecord::Corrupt))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            Ok(LoadedRecord::Current(empty_record()))
        }
        Err(error) => Err(error).context("open SeedDesk install record"),
    }
}

pub(crate) fn check_directory(
    root: &Path,
    absolute: &str,
    trusted_owner: fn(u32) -> bool,
    create: bool,
) -> Result<bool> {
    let mut path = root.to_path_buf();
    for component in Path::new(absolute).strip_prefix("/")?.components() {
        ensure!(
            matches!(component, Component::Normal(_)),
            "invalid installation directory"
        );
        path.push(component);
        match fs::symlink_metadata(&path) {
            Ok(metadata) => ensure!(
                metadata.is_dir()
                    && !metadata.file_type().is_symlink()
                    && trusted_owner(metadata.uid())
                    && metadata.mode() & 0o022 == 0,
                "{} is not a protected installation directory",
                path.display()
            ),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                if !create {
                    return Ok(false);
                }
                fs::create_dir(&path)?;
                fs::set_permissions(&path, fs::Permissions::from_mode(0o755))?;
                File::open(path.parent().context("directory has no parent")?)?.sync_all()?;
            }
            Err(error) => return Err(error).context("inspect installation directory"),
        }
    }
    Ok(true)
}

/// A new inode, owned by this privileged writer, never a link's target or an
/// existing file's owner. Sync data and the containing directory for recovery.
pub(crate) fn atomic_write(path: &Path, bytes: &[u8], mode: u32) -> Result<()> {
    let parent = path.parent().context("installed file has no parent")?;
    let name = path
        .file_name()
        .context("installed file has no name")?
        .to_string_lossy();
    let temporary = parent.join(format!(".{name}.{}", uuid::Uuid::new_v4().simple()));
    let result = (|| {
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(mode)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&temporary)?;
        file.write_all(bytes)?;
        file.set_permissions(fs::Permissions::from_mode(mode))?;
        file.sync_all()?;
        fs::rename(&temporary, path)?;
        File::open(parent)?.sync_all()?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}
