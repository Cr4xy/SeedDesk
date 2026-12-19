"""Fixed account-mode root recipes. Builds and observations belong to the account."""
import os
import hashlib
import json
from pathlib import Path
import stat
import subprocess
import sys
import tempfile

import artifact_transfer
from channel import KNOWN_ADVISORY_ERROR, UNREADABLE_AUDIT_ERROR, request
import device_groups
import fresh
import hardware_fixes
import dependency_provenance
import lock_context
import package_transactions
import profiles
import providers
import publication
import root_states

SPAWNER = "/usr/lib/seeddesk/spawner/seeddesk-spawner"
MAINTENANCE = "/var/lib/seeddesk/maintenance/seeddeskctl"
ACCOUNT_BRIDGE = "/var/lib/seeddesk/maintenance/seeddeskctl-account"
MAINTENANCE_ROLE = "/var/lib/seeddesk/maintenance/root-program-v1.json"
SETUP_PENDING = "/var/lib/seeddesk/root-setup-pending-v1"
CHECKOUT_RECORDS = "/var/lib/seeddesk/accounts"
OPERATION_LOCK = "/run/lock/seeddesk-run.lock"
USERNS_PROFILE_NAME = "seeddesk-host-userns"
USERNS_PROFILE_PATH = "/etc/apparmor.d/seeddesk-host-userns"
APPARMOR_ENABLED_PARAMETER = "/sys/module/apparmor/parameters/enabled"
APPARMOR_ENABLED_VALUE = "Y"
APPARMOR_PROFILES_PATH = "/sys/kernel/security/apparmor/profiles"
APPARMOR_PARSERS = ("/usr/bin/apparmor_parser", "/usr/sbin/apparmor_parser")
MODE_REPAIR = ("Have an administrator inspect and repair /var/lib/seeddesk/broker-launch-mode-v1 manually. "
               "The record must be a root-owned, singly-linked regular file with mode 0644 and protected root-owned parents, "
               "containing exactly 'account-v1' followed by one newline, or be missing on a new installation. "
               "The administrator determines the host's state; setup never guesses.")


class MaintenanceNotReady(ValueError):
    """The fixed role check requires maintenance publication before any query."""


class LaunchRecordRefused(ValueError):
    """The trusted native reader refused the record, rather than its command."""


def fixed(path, arguments, *, uid=None, check=True, capture=False):
    descriptor = publication.directory(Path(path).parent)
    os.close(descriptor)
    metadata = os.lstat(path)
    if not stat.S_ISREG(metadata.st_mode) or metadata.st_uid != 0 or metadata.st_mode & 0o022:
        raise ValueError("The installed root component is missing or unprotected.")
    if path == MAINTENANCE:
        verify_maintenance_role()
    environment = {"PATH": "/usr/bin:/bin", "LC_ALL": "C"}
    if uid is not None:
        environment["SUDO_UID"] = str(uid)
    return subprocess.run([path, *arguments], cwd="/", env=environment, close_fds=True,
                          check=check, capture_output=capture, timeout=300 if capture else None)


def maintenance_digest(path=MAINTENANCE, *, owner=0):
    descriptor = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK | os.O_CLOEXEC)
    with os.fdopen(descriptor, "rb") as source:
        info = os.fstat(source.fileno())
        if not stat.S_ISREG(info.st_mode) or info.st_uid != owner or info.st_mode & 0o022 or info.st_size > 128 * 1024 * 1024:
            raise ValueError("The root maintenance executable is unprotected or incomplete.")
        digest = hashlib.sha256()
        while block := source.read(65536):
            digest.update(block)
        return digest.hexdigest()


def verify_maintenance_role(role_path=MAINTENANCE_ROLE, executable=MAINTENANCE, *, owner=0):
    try:
        descriptor = os.open(role_path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK | os.O_CLOEXEC)
        with os.fdopen(descriptor, "rb") as source:
            info = os.fstat(source.fileno())
            if not stat.S_ISREG(info.st_mode) or info.st_uid != owner or info.st_mode & 0o077 or info.st_size > 1024:
                raise ValueError("the installed maintenance role record is unprotected")
            role = json.loads(source.read(1025))
        if role != {"version": 1, "sha256": maintenance_digest(executable, owner=owner)}:
            raise ValueError("the installed maintenance role record does not match its executable")
    except (ValueError, OSError) as error:
        raise MaintenanceNotReady("The isolated root maintenance controller is not ready. Retained data stays intact. Run sudo make run-fast to refresh it.") from error


def record_checkout(account, checkout):
    """Name the checkout the account set up from for its fixed logins.

    The console and display-manager openers hand this text to the account's
    session after login; root never opens the checkout it names."""
    text = os.fspath(checkout)
    if (not os.path.isabs(text) or any(character in text for character in "\n\r\0")
            or len(text.encode()) + 1 > 4096):
        raise ValueError("The SeedDesk checkout path cannot be recorded for login: " + repr(text))
    publication.write(f"{CHECKOUT_RECORDS}/{account.pw_uid}", text.encode() + b"\n", 0o644)


def launch_mode():
    protected = publication.directory(Path("/var/lib/seeddesk"), mode=0o711)
    os.close(protected)
    if not fresh.exists(fresh.MODE):
        return "missing"
    if os.path.lexists(SPAWNER):
        result = fixed(SPAWNER, ["--broker-launch-mode"], capture=True, check=False)
        if result.returncode:
            if not os.path.lexists("/var/lib/seeddesk/broker-launch-mode-v1"):
                return "missing"
            detail = result.stderr.decode("utf-8", errors="replace").strip()
            # The fixed native reader's record refusal is distinct from an
            # old or broken reader that a due package update can replace.
            refusal = (LaunchRecordRefused if result.returncode == 1 and not result.stdout
                       and detail.startswith("SeedDesk's host launch record could not be verified:") else ValueError)
            raise refusal("The installed component could not verify SeedDesk's host launch record. "
                          + detail + ("" if MODE_REPAIR in detail else (" " if detail else "") + MODE_REPAIR))
        if result.stdout not in (b"account-v1\n", b"missing\n"):
            raise ValueError("The installed component returned no verified host launch mode. " + MODE_REPAIR)
        return {b"account-v1\n": "account", b"missing\n": "missing"}[result.stdout]
    # A missing root component is setup work, never a launch fallback.
    return "reader-missing"


def verify_owned_payload(backend, archive):
    names = artifact_transfer.check_archive(backend, archive)
    native = package_transactions.BACKENDS[backend]
    claim = archive.name.removesuffix(artifact_transfer.FORMATS[backend])
    # Root verifies ownership again after opening and hashing account bytes.
    # No archive extractor follows account-controlled pathnames.
    for relative in sorted(names, key=lambda value: (len(Path(value).parts), value)):
        if relative.startswith("."):
            continue  # pacman metadata stays inside the archive
        if relative.split("/")[0] not in ("usr", "etc"):
            raise ValueError("The package payload leaves its fixed system directories.")
        path = Path("/") / relative
        parent = publication.directory(path.parent, create=False, missing_ok=True)
        os.close(parent)
        if not os.path.lexists(path):
            continue
        metadata = path.lstat()
        if stat.S_ISDIR(metadata.st_mode):
            directory = publication.directory(path, create=False)
            os.close(directory)
            continue
        if not stat.S_ISREG(metadata.st_mode):
            raise ValueError(f"Refusing to replace {path}: it is not a regular file.")
        result = subprocess.run(native.owner_command(str(path)), cwd="/", env={"PATH":"/usr/bin:/bin", "LC_ALL":"C"},
                                capture_output=True, text=True, timeout=60, close_fds=True)
        owners = native.owners(result.stdout, str(path))
        if result.returncode or owners != {claim}:
            raise ValueError(f"Refusing to replace {path}: its package owner is not {claim}.")


def operation_lock(account):
    return dependency_provenance.open_operation_lock(OPERATION_LOCK, setup_uid=account.pw_uid)


def _publish_maintenance(stage):
    publication.publish_executable(stage / "seeddeskctl-account", ACCOUNT_BRIDGE)
    publication.publish_executable(stage / "seeddeskctl-root", MAINTENANCE)
    root_digest = maintenance_digest()
    publication.write(MAINTENANCE_ROLE, (json.dumps(dict(version=1, sha256=root_digest)) + "\n").encode())
    try:
        root_size = os.lstat(MAINTENANCE).st_size
        account_digest = maintenance_digest(ACCOUNT_BRIDGE)
        account_size = os.lstat(ACCOUNT_BRIDGE).st_size
    except OSError:
        return None
    return {
        "seeddeskctl-root": {"sha256": root_digest, "bytes": root_size},
        "seeddeskctl-account": {"sha256": account_digest, "bytes": account_size},
    }


def apply_prepared(channel, account, directory, backend, *, package_due, staged=None):
    upgraded = False
    if package_due:
        consent = request(channel, "consent")
        with operation_lock(account) as lock, lock_context.held_flock(lock, lock_context.LockMode.EXCLUSIVE,
                purpose=lock_context.LockPurpose.LAUNCHER_LAUNCH,
                on_wait=lambda: print("Waiting for SeedDesk's launch/uninstall operation.", flush=True)):
            lock_context.publish_exclusive_context(lock.fileno(), lock_context.LockPurpose.LAUNCHER_LAUNCH)
            providers.apply(consent["targets"], backend=backend)
        _, names = profiles.load(directory)
        # This invocation alone holds the result; no previous setup's marker
        # can skip the required pacman upgrade.
        with dependency_provenance.transaction(package_transactions.BACKENDS[backend], setup_uid=account.pw_uid):
            upgraded = package_transactions.BACKENDS[backend].bootstrap_native(names)
    result = request(channel, "prepare", package_due=package_due)
    candidate = None
    with tempfile.TemporaryDirectory(prefix="seeddesk-root-packages-", dir="/run") as temporary:
        stage = Path(temporary)
        stage.chmod(0o700)
        # Root takes its own files first. The account bridge is selected by
        # ordinary account code, which the worker starts only once these bytes
        # are in this staging, so it is asked for in a separate transfer.
        allowed = ((*artifact_transfer.archive_names(backend), "seeddeskctl-root")
                   if package_due else ("seeddeskctl-root",))
        paths = artifact_transfer.receive(channel, stage, allowed)
        error = result.get("maintenance_error", "")
        if not error:
            try:
                error = request(channel, "bridge").get("maintenance_error", "")
                artifact_transfer.receive(channel, stage, ("seeddeskctl-account",), max_files=1)
            except (ValueError, OSError) as failure:
                error = str(failure)
                print("The account maintenance bridge could not be received: " + error, file=sys.stderr)
        published_maintenance = None
        # Lock phase A: withdraw current-root-state-id before mutating maintenance
        # or packages and publish maintenance.
        with operation_lock(account) as lock, lock_context.held_flock(lock, lock_context.LockMode.EXCLUSIVE,
                purpose=lock_context.LockPurpose.LAUNCHER_LAUNCH,
                on_wait=lambda: print("Waiting for SeedDesk's launch/uninstall operation.", flush=True)):
            lock_context.publish_exclusive_context(lock.fileno(), lock_context.LockPurpose.LAUNCHER_LAUNCH)
            mutation_state = root_states.begin_setup_mutation(
                backend, stage, paths, package_due=package_due, maintenance_error=error)
            if not error:
                try:
                    published_maintenance = _publish_maintenance(stage)
                except (ValueError, OSError, subprocess.SubprocessError) as failure:
                    error = str(failure)
                    print("The maintenance controller could not be refreshed: " + error, file=sys.stderr)
            if not package_due and not error:
                candidate = root_states.stage_candidate(
                    backend, stage, paths, published_maintenance, mutation_state)
        reboot = False
        try:
            if package_due:
                # Lock phase B: re-acquire operation_lock across verification,
                # native package installation, device groups, and root-state staging.
                with operation_lock(account) as lock, lock_context.held_flock(lock, lock_context.LockMode.EXCLUSIVE,
                        purpose=lock_context.LockPurpose.LAUNCHER_LAUNCH,
                        on_wait=lambda: print("Waiting for SeedDesk's launch/uninstall operation.", flush=True)):
                    lock_context.publish_exclusive_context(lock.fileno(), lock_context.LockPurpose.LAUNCHER_LAUNCH)
                    root_states.reconcile_phase_b(
                        mutation_state,
                        published_maintenance,
                        maintenance_error=error,
                        republish_maintenance=lambda: _publish_maintenance(stage),
                    )
                    for path in paths:
                        if path.name in artifact_transfer.archive_names(backend):
                            verify_owned_payload(backend, path)
                    stage.chmod(0o755)
                    for path in paths:
                        if path.name in artifact_transfer.archive_names(backend):
                            path.chmod(0o644)
                    with dependency_provenance.transaction(
                            package_transactions.BACKENDS[backend],
                            setup_uid=account.pw_uid,
                            operation_locked=True):
                        package_transactions.BACKENDS[backend].install_directory(stage, upgrade_completed=upgraded)
                    reboot = device_groups.setup(account.pw_name)
                    if reboot:
                        print("The root package and group setup finished. Reboot to apply the new group memberships.",
                              file=sys.stderr, flush=True)
                    if not error:
                        candidate = root_states.stage_candidate(
                            backend, stage, paths, published_maintenance, mutation_state)
                request(channel, "check")
        except BaseException:
            root_states.discard_staged(candidate)
            raise
        if error or staged is None:
            root_states.discard_staged(candidate)
        elif candidate is not None:
            staged["candidate"] = candidate
        return reboot, error



def apparmor_enabled(host=Path("/")):
    parameter = Path(host) / APPARMOR_ENABLED_PARAMETER.lstrip("/")
    try:
        return parameter.read_text(encoding="utf-8", errors="replace").strip() == APPARMOR_ENABLED_VALUE
    except FileNotFoundError:
        return False


def userns_profile_loaded(host=Path("/")):
    if not apparmor_enabled(host):
        return True
    profiles_path = Path(host) / APPARMOR_PROFILES_PATH.lstrip("/")
    try:
        text = profiles_path.read_text(encoding="utf-8", errors="replace")
    except OSError:
        return False
    prefix = USERNS_PROFILE_NAME + " ("
    return any(line.startswith(prefix) for line in text.splitlines())


def ensure_userns_profile(host=Path("/"), *, owner=0):
    if userns_profile_loaded(host):
        return
    host = Path(host)
    profile = host / USERNS_PROFILE_PATH.lstrip("/")
    try:
        parent = publication.directory(profile.parent, owner=owner, anchor=host, create=False)
        os.close(parent)
        metadata = os.lstat(profile)
    except FileNotFoundError as error:
        raise ValueError(
            "SeedDesk namespace permission could not be loaded: "
            f"{USERNS_PROFILE_PATH} is missing. Repair AppArmor, then run sudo make run-fast."
        ) from error
    if not stat.S_ISREG(metadata.st_mode) or metadata.st_uid != owner or metadata.st_mode & 0o022:
        raise ValueError(
            "SeedDesk namespace permission could not be loaded: "
            f"{USERNS_PROFILE_PATH} is unprotected. Repair AppArmor, then run sudo make run-fast."
        )
    parser = None
    for candidate in APPARMOR_PARSERS:
        target = host / candidate.lstrip("/")
        if os.path.lexists(target):
            parser = str(target)
            break
    if parser is None:
        raise ValueError("SeedDesk namespace permission could not be loaded; repair AppArmor, then run sudo make run-fast.")
    if host == Path("/"):
        result = fixed(parser, ["--replace", "--skip-cache", USERNS_PROFILE_PATH], check=False, capture=True)
    else:
        parent = publication.directory(Path(parser).parent, owner=owner, anchor=host, create=False)
        os.close(parent)
        info = os.lstat(parser)
        if not stat.S_ISREG(info.st_mode) or info.st_uid != owner or info.st_mode & 0o022:
            raise ValueError("The installed root component is missing or unprotected.")
        result = subprocess.run([parser, "--replace", "--skip-cache", str(profile)], cwd="/",
                                env={"PATH": "/usr/bin:/bin", "LC_ALL": "C"}, close_fds=True,
                                check=False, capture_output=True, timeout=300)
    if result.returncode != 0 or not userns_profile_loaded(host):
        detail = result.stderr.decode("utf-8", errors="replace").strip() if result.stderr else ""
        suffix = f" ({detail})" if detail else ""
        raise ValueError(
            f"SeedDesk namespace permission could not be loaded{suffix}; repair AppArmor, then run sudo make run-fast."
        )


def pending_reason(text):
    return text.encode("utf-8", errors="replace")[:4000] + b"\n"


def run(channel, account, options, directory):
    initial_error = None
    try:
        initial_mode = launch_mode()
    except (ValueError, OSError, subprocess.SubprocessError) as failure:
        initial_mode, initial_error = "unverified", failure
    status = request(channel, "status")
    if initial_error is not None and (isinstance(initial_error, LaunchRecordRefused)
            or not (status.get("package_due") and not status.get("check_failed"))):
        request(channel, "finish")
        raise initial_error
    mode = "run-fast" if options.fast else "run"
    userns_due = initial_mode == "account" and not userns_profile_loaded()
    archive_repair_due = initial_mode == "account" and root_states.needs_archive_repair()
    if (initial_mode == "account" and not status.get("due")
            and not userns_due and not archive_repair_due):
        if status.get("pending"):
            print(status["reason"], file=sys.stderr)
        else:
            print(f"SeedDesk's root-owned part is current. Run make {mode} without sudo.", file=sys.stderr)
        request(channel, "finish")
        return 3
    if initial_mode != "account" and status.get("pending") and not status.get("due"):
        print(status["reason"], file=sys.stderr)
        request(channel, "finish")
        return 3
    already_due = bool(status.get("due")) or userns_due or archive_repair_due
    if already_due:
        publication.write(SETUP_PENDING, b"Root setup is preparing its package and maintenance publication.\n", 0o644)
    completion = {"done": False}
    try:
        return run_steps(channel, account, options, directory, status, mode, already_due, completion,
                         archive_repair_due=archive_repair_due)
    except KeyboardInterrupt:
        if already_due and not completion["done"]:
            publication.write(SETUP_PENDING, pending_reason("Root setup was interrupted."), 0o644)
        raise
    except (ValueError, OSError, subprocess.SubprocessError) as error:
        if already_due and not completion["done"]:
            publication.write(SETUP_PENDING, pending_reason("Root setup failed: " + str(error)), 0o644)
        raise


def run_steps(channel, account, options, directory, status, mode, already_due, completion, *, archive_repair_due=False):
    backend, _ = profiles.load(directory)
    package_due = (options.install_only or status.get("package_due", False)
                   or status.get("check_failed", False)
                   or archive_repair_due
                   or (not userns_profile_loaded() and not os.path.lexists(USERNS_PROFILE_PATH)))
    staged = {}
    try:
        reboot, maintenance_error = apply_prepared(
            channel, account, directory, backend, package_due=package_due, staged=staged)
        ensure_userns_profile()
        current_mode = launch_mode()
        fixed(SPAWNER, ["--publish-unlock-policy"], uid=account.pw_uid)
        # The running background unit provisioned its limits when it started; this
        # brings it to the installed package's policy now, rather than at the next
        # reboot. It says what changed; a failure leaves the unit as it was.
        reconciled = fixed(SPAWNER, ["--reconcile-background-work"], check=False)
        if reconciled.returncode != 0:
            print("SeedDesk's background work keeps its earlier limits until it next starts.",
                  file=sys.stderr, flush=True)
        # The account's own declarative hardware fixes, shown in this terminal and
        # written only after the person's yes: a failure or a no is reported and
        # leaves every other step of setup as it was.
        try:
            fixes = request(channel, "hardware-fixes").get("fixes", [])
            # Asked before the launch lock, so a person reading holds up no launch;
            # under the lock only exactly the approved lines are written.
            approved = hardware_fixes.review(
                fixes, confirm=hardware_fixes.confirmation(accepted=options.apply_hardware_fixes))
            with operation_lock(account) as lock, lock_context.held_flock(lock, lock_context.LockMode.EXCLUSIVE,
                    purpose=lock_context.LockPurpose.LAUNCHER_LAUNCH):
                lock_context.publish_exclusive_context(lock.fileno(), lock_context.LockPurpose.LAUNCHER_LAUNCH)
                hardware_fixes.apply(fixes, approved=approved)
        except (ValueError, OSError, subprocess.SubprocessError) as failure:
            print(f"Hardware fixes were left as they were: {failure}", file=sys.stderr, flush=True)
        initial_launch = current_mode == "missing" and not options.install_only
        if current_mode == "missing":
            # Recheck after package and maintenance installation under the fixed
            # host operation lock. No missing record alone authorizes publication.
            with operation_lock(account) as lock, lock_context.held_flock(lock, lock_context.LockMode.EXCLUSIVE,
                    purpose=lock_context.LockPurpose.LAUNCHER_LAUNCH):
                lock_context.publish_exclusive_context(lock.fileno(), lock_context.LockPurpose.LAUNCHER_LAUNCH)
                if fresh.exists(fresh.MODE):
                    request(channel, "finish")
                    raise ValueError("SeedDesk's launch record appeared while setup ran. Run sudo make run-fast again.")
                if initial_launch and not maintenance_error:
                    if already_due:
                        publication.remove(SETUP_PENDING)
                        already_due = False
                    # Every account host has its checkout record before its mode.
                    record_checkout(account, options.root)
                    publication.write(fresh.MODE, b"account-v1\n", 0o644)
                    current_mode = "account"
                    completion["done"] = True
        elif current_mode == "account":
            record_checkout(account, options.root)
        if maintenance_error:
            request(channel, "finish")
            if already_due:
                publication.write(SETUP_PENDING, pending_reason("Maintenance publication failed: " + maintenance_error), 0o644)
            if maintenance_error == KNOWN_ADVISORY_ERROR:
                print("The other root steps continued, but maintenance could not be refreshed because a dependency has a known "
                      "security advisory. Update to the newest SeedDesk commit, or finish setup at your own risk with "
                      "sudo make run-fast ACCEPT_KNOWN_ADVISORIES=1.", file=sys.stderr)
            elif maintenance_error == UNREADABLE_AUDIT_ERROR:
                print("The other root steps continued, but maintenance could not be refreshed because only an audit "
                      "list that could not be read might vouch for a dependency. Try again later or update to the "
                      "newest SeedDesk commit, or finish setup at your own risk with "
                      "sudo make run-fast ACCEPT_UNREADABLE_AUDITS=1.", file=sys.stderr)
            else:
                print("The other root steps continued, but maintenance could not be refreshed. Review the error above and retry sudo make run-fast if preflight reports repair due.", file=sys.stderr)
            return 1
        if current_mode in ("repair", "reader-missing") or (current_mode == "missing" and not options.install_only):
            request(channel, "finish")
            reason = "SeedDesk's protected launch record could not be verified. " + MODE_REPAIR
            if already_due:
                publication.write(SETUP_PENDING, pending_reason(reason), 0o644)
            print(reason, file=sys.stderr)
            return 1
        if staged.get("candidate") is not None:
            candidate = staged["candidate"]
            root_states.commit_staged(candidate, account, operation_lock_fn=operation_lock)
            staged.pop("candidate", None)
        if already_due and not maintenance_error:
            publication.remove(SETUP_PENDING)
        completion["done"] = not maintenance_error
        # A launch before the reboot could only build and then fail preflight's
        # live-credential check, so new group membership stops here instead.
        # Camera's host check needs its empty media-policy folders to exist
        # before the login in which Camera is first used. The account worker
        # makes them, as the account, only when no running session can lose
        # Camera by it: a first setup has just installed the media policy,
        # which that session's media services never loaded, and a reboot ends
        # the session anyway.
        request(channel, "finish", launch=initial_launch and not reboot,
                camera_folders=initial_launch or reboot)
        if reboot:
            rerun = f"make {mode} without sudo" if current_mode == "account" else "sudo make run-fast"
            print(f"Setup finished without problems; SeedDesk only needs one reboot. Reboot, then run {rerun}. "
                  "Why: SeedDesk needs your account in the audio and render groups, "
                  "and newly added groups take effect only after a reboot.", flush=True)
            return 10 if options.report_reboot else 0
        if initial_launch:
            return 0
        if options.install_only and current_mode == "missing":
            print("Fixed host installation is complete. Run sudo make run-fast to finish new account setup and launch.", flush=True)
            return 0
        if options.install_only or current_mode == "account":
            print(f"Root work is complete. Run make {mode} without sudo to build and launch.", flush=True)
            return 0
        raise ValueError("SeedDesk's launch mode could not be verified. " + MODE_REPAIR)
    finally:
        root_states.discard_staged(staged.pop("candidate", None))
