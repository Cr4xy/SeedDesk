"""Account half of explicit setup: observations, consent, builds and raw bytes."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import pwd
import subprocess
import sys
import tempfile

sys.path.insert(0, str(Path(__file__).resolve().parent))
from root_setup_sources import RootSetupSources

import lock_context as account_locks

SETUP = RootSetupSources("root/setup/sources.json")


def bootstrap(root, output):
    # No transformation of root source bytes. The declaration is shared with
    # the source walk, including data inputs and exact installed kit labels.
    for name, data in SETUP.read(root):
        output.write(json.dumps(dict(name=name, size=len(data), sha256=hashlib.sha256(data).hexdigest())).encode() + b"\n")
        output.write(data)
    output.write(b'{"end":true}\n')
    output.flush()


def status(root, tier):
    # Installed recovery may use validated claims after identity changes;
    # explicit setup must still select a supported host before its shortcut.
    import host_requirements
    profile = host_requirements.load(root)
    if not profile.validated:
        # Ask this release's own repositories before anything is installed.
        unoffered = host_requirements.release_availability(profile, host_requirements.tiers_for(tier))
        if unoffered:
            raise host_requirements.RequirementsError(host_requirements.describe_unavailable(profile, unoffered))
        print(host_requirements.release_notice(profile), file=sys.stderr, flush=True)
    result = subprocess.run(["/usr/bin/python3", "-I", "-B", str(root / "root/scripts/root_work_status.py"),
                             "--root", str(root), "--tier", tier, "--json", "--fresh"],
                            capture_output=True, text=True, check=False)
    try:
        document = json.loads(result.stdout.splitlines()[-1])
        if result.returncode in (0, 3):
            return document
        reason = document.get("reason", "")
    except (ValueError, IndexError):
        reason = "The host setup check could not finish."
    if "sudo make run-fast" not in reason and "Have an administrator inspect" not in reason:
        reason = reason.rstrip(".") + ". Run sudo make run-fast in the canonical checkout to repair it."
    print(reason, file=sys.stderr)
    return dict(due=True, package_due=True, selected=False, reason=reason, check_failed=True)


def prepare(root, tier, options, output, *, package_due):
    import host_dependency_packages as packages
    import host_privileged_service
    import host_requirements
    import host_spawner
    import native_programs
    import artifact_transfer
    profile = host_requirements.load(root)
    if package_due:
        host_spawner.binary(root)
        host_privileged_service.census_binary(root)
    subprocess.run(["/usr/bin/python3", "-I", "-B", str(root / "root/scripts/rust_toolchain.py"), "install", "--root", str(root)], cwd=root, check=True)
    names = [packages.CLAIMS[tier] for tier in host_requirements.tiers_for(tier)]
    backend = host_requirements.BACKENDS[profile.backend]
    present = packages.installed_claims(backend.claim_probe_names(names, tier), profile.backend)
    pulse = tier == "development" and backend.pulse_policy(present, keep_pulseaudio=options.keep_pulseaudio)
    wanted = packages.buildable_claims(packages.claims(profile, tier, pulse_drop_ins=pulse, root=root,
                                                     apparmor=packages.apparmor_enabled(root)), present) if package_due else ()
    packages.verify_host_files(wanted)
    with tempfile.TemporaryDirectory(prefix="seeddesk-account-packages-") as temporary:
        directory = Path(temporary)
        for claim in wanted:
            packages.build(claim, directory)
        # Maintenance failure must not prevent an already prepared package
        # update, reboot guidance or pending data retry through a verified isolated helper.
        error = ""
        prepared = None
        try:
            import importlib.util
            program = next(program for program in native_programs.load(root) if program.id == "maintenance")
            if not program.root:
                raise ValueError("the maintenance recipe must declare its root role")
            spec = importlib.util.spec_from_file_location("maintenance_compiler_recipe", root / program.compiler_recipe)
            builder = importlib.util.module_from_spec(spec)
            spec.loader.exec_module(builder)
            maintenance = builder.build(root, accept_known_advisories=options.accept_known_advisories,
                                        accept_unreadable_audits=options.accept_unreadable_audits)
            kind = subprocess.check_output([str(maintenance), "--seeddesk-root-controller-kind"], text=True, cwd="/", timeout=60)
            if kind != "seeddesk-root-controller-v1\n":
                raise ValueError("the prepared root maintenance executable has the wrong role")
            prepared = PreparedMaintenance(maintenance, builder)
        except (OSError, ValueError, subprocess.SubprocessError) as failure:
            error = maintenance_error(failure)
            print("The maintenance controller could not be prepared: " + error, file=sys.stderr)
        from channel import write
        write(output, dict(maintenance_error=error))
        # Root holds every root-bound byte in its own staging before anything
        # outside root/ starts; the account bridge follows in its own request.
        for claim in wanted:
            artifact_transfer.send_file(directory / (claim.name + backend.native_package_format),
                                        claim.name + backend.native_package_format, output)
        if prepared is not None:
            artifact_transfer.send_file(prepared.maintenance, "seeddeskctl-root", output)
        artifact_transfer.finish(output)
    return prepared


def maintenance_error(failure):
    """What root is told about a failed maintenance build.

    The dependency precheck's refusal above already listed an advisory and
    named the override; this names it plainly for root's closing words.
    """
    from channel import KNOWN_ADVISORY_ERROR, KNOWN_ADVISORY_STATUS, UNREADABLE_AUDIT_ERROR, UNREADABLE_AUDIT_STATUS
    if isinstance(failure, subprocess.CalledProcessError) and failure.returncode == KNOWN_ADVISORY_STATUS:
        return KNOWN_ADVISORY_ERROR
    if isinstance(failure, subprocess.CalledProcessError) and failure.returncode == UNREADABLE_AUDIT_STATUS:
        return UNREADABLE_AUDIT_ERROR
    return str(failure)


class PreparedMaintenance:
    """The root maintenance build `prepare` hands to root before any bridge is selected."""

    def __init__(self, maintenance, builder):
        self.maintenance = maintenance
        self.builder = builder


def bridge(root, prepared, output, *, accept_known_advisories=False, accept_unreadable_audits=False):
    """Select the account bridge, only after root holds its own files.

    The selection script is ordinary account code outside root/. Its failure
    becomes the reply's error, and the transfer that follows then carries no
    bridge, so root publishes neither maintenance executable."""
    import artifact_transfer
    from channel import write
    error = ""
    path = None
    try:
        if prepared is None:
            raise ValueError("the root maintenance executable was not prepared")
        # The person's ACCEPT_KNOWN_ADVISORIES=1 reaches the account's own
        # setup-controller build as its explicit option, never its environment.
        controller = Path(subprocess.check_output(
            ["/usr/bin/python3", "-I", "-B", str(root / "scripts/maintenance_controller.py"),
             "--root", str(root), "prepare",
             *(["--accept-known-advisories"] if accept_known_advisories else []),
             *(["--accept-unreadable-audits"] if accept_unreadable_audits else [])], cwd="/", text=True).strip())
        path = prepared.maintenance.with_name("seeddeskctl-account")
        prepared.builder.publish_compiled(controller, path, os.geteuid())
    except (OSError, ValueError, subprocess.SubprocessError) as failure:
        error = maintenance_error(failure)
        print("The maintenance controller could not be prepared: " + error, file=sys.stderr)
    write(output, dict(maintenance_error=error))
    if not error:
        artifact_transfer.send_file(path, "seeddeskctl-account", output)
    artifact_transfer.finish(output)


def serve(root, tier, options, channel):
    import host_requirements
    import host_provider_replacements as providers
    from channel import read, write
    prepared = None
    while True:
        request = read(channel)
        operation = request.get("operation")
        try:
            if operation == "finish":
                if request.get("camera_folders"):
                    prepare_camera_folders()
                write(channel, {})
                return bool(request.get("launch")) and not options.install_only
            if operation == "status":
                write(channel, status(root, tier))
            elif operation == "consent":
                profile = host_requirements.load(root)
                targets = providers.replacement_targets(profile, tier)
                if targets:
                    providers.consent(accepted=options.replace_crash_handler or os.environ.get("REPLACE_CRASH_HANDLER") == "1")
                write(channel, dict(targets=targets))
            elif operation == "prepare":
                prepared = None
                prepared = prepare(root, tier, options, channel, package_due=request.get("package_due", False))
            elif operation == "bridge":
                bridge(root, prepared, channel, accept_known_advisories=options.accept_known_advisories,
                       accept_unreadable_audits=options.accept_unreadable_audits)
                prepared = None
            elif operation == "hardware-fixes":
                import root_work_status
                write(channel, dict(fixes=[
                    dict(name=name, sha256=hashlib.sha256(data).hexdigest(),
                         text=data.decode("utf-8", errors="replace"))
                    for name, data in root_work_status.account_hardware_fixes()]))
            elif operation == "check":
                for script in ("host_requirements.py", "host_dependency_packages.py"):
                    subprocess.run(["/usr/bin/python3", "-I", "-B", str(root / "root/scripts" / script),
                                    "--root", str(root), "check", "--tier", tier], check=True)
                write(channel, {})
            else:
                raise ValueError("unsupported setup operation")
        except (ValueError, OSError, host_requirements.RequirementsError, subprocess.SubprocessError) as error:
            write(channel, dict(error=str(error)))


# The account's own folders whose absence Camera's host check cannot tell from
# a removed media policy once something else changes beside them after login.
# A missing media-policy folder is judged by its parent, which ordinary first
# use changes: the PermissionStore makes flatpak/db, SeedDesk's cursor theme
# makes icons, and programs write to ~/.config. Empty, these folders hold
# nothing WirePlumber or PipeWire reads, and the check then watches them
# instead; flatpak/db is where the PermissionStore makes it (0755). The media
# folders are the account-owned roots the user-space guard watches, which keeps
# its own list; MEDIA_ACCESS.md describes all five.
CAMERA_FOLDERS = (
    (".config/wireplumber", 0o700),
    (".local/share/wireplumber", 0o700),
    (".config/pipewire", 0o700),
    (".local/share/flatpak/db", 0o755),
    (".local/share/icons", 0o755),
)


def prepare_camera_folders(home=None):
    """Make each missing Camera folder in the account's home, as the account.

    Existing folders and their contents stay exactly as they are: a media
    folder holding files is an override the check still refuses. A failure is
    reported and setup goes on; Camera's check makes the media folders itself
    after its first refusal, at the cost of one more login."""
    if os.geteuid() == 0:
        raise ValueError("Camera's folders are made by the account, never by root.")
    if home is None:
        home = Path(pwd.getpwuid(os.geteuid()).pw_dir)
    failed = []
    for relative, mode in CAMERA_FOLDERS:
        try:
            _make_missing(home, Path(relative), mode)
        except OSError as error:
            failed.append(f"{home / relative}: {error.strerror or error}")
    if failed:
        print("SeedDesk could not prepare these folders the camera needs: " + "; ".join(failed)
              + ". The camera may ask you to log out and log back in one more time.", file=sys.stderr, flush=True)
    return not failed


def _make_missing(home, relative, mode):
    """Make each missing folder from home down to home/relative, every one it
    makes with exactly mode whatever the file mask: a missing ~/.config or
    ~/.local/share made for a private placeholder is private too. A folder
    that exists is never changed."""
    path = home
    for part in relative.parts:
        path = path / part
        try:
            os.mkdir(path, mode)
        except FileExistsError:
            if not path.is_dir():
                raise NotADirectoryError(20, "something other than a folder is in its place") from None
            continue
        os.chmod(path, mode)


def invoked_as(options):
    """The command the person ran: root/Makefile runs sudo make run-fast with
    --fast and sudo make run with --development."""
    return "sudo make run" if options.development and not options.fast else "sudo make run-fast"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", type=Path, required=True)
    parser.add_argument("--channel", type=int, required=True)
    for option in ("fast", "install-only", "development", "keep-pulseaudio", "replace-crash-handler", "report-reboot",
                   "accept-known-advisories", "accept-unreadable-audits"):
        parser.add_argument("--" + option, action="store_true")
    options = parser.parse_args()
    if os.geteuid() == 0:
        raise ValueError("Account setup must drop root before opening source or build paths.")
    os.environ["SEEDDESK_RESOURCE_CLASS"] = "foreground" if options.fast else "background"
    # Every dependency refusal of this setup names its next step for this
    # command. The account builds below and the launch after setup inherit it
    # (scripts/cargo.sh, scripts/run.sh, maintenance_program.py).
    os.environ["SEEDDESK_INVOKED_AS"] = invoked_as(options)
    root = options.root.resolve()
    sys.path.insert(0, str(root / "root/setup"))
    # sudo make run and sudo make run-fast both install the development claim:
    # changing SeedDesk through the Mutator needs it. Only the fresh-install
    # tool's --install-only without --development installs the install claim alone.
    tier = "install" if options.install_only and not options.development else "development"
    import socket
    common = Path(subprocess.check_output(["git", "rev-parse", "--path-format=absolute", "--git-common-dir"], cwd=root, text=True).strip())
    lock_path = common / "seeddesk/canonical-operation.lock"
    lock_path.parent.mkdir(parents=True, exist_ok=True)
    descriptor = os.open(lock_path, os.O_RDWR | os.O_CREAT | os.O_NOFOLLOW | os.O_CLOEXEC, 0o600)
    with os.fdopen(descriptor, "r+b") as lock:
        purpose = account_locks.LockPurpose.CANONICAL_LAUNCH
        if not account_locks.acquire_flock(lock.fileno(), account_locks.LockMode.EXCLUSIVE, blocking=False, purpose=purpose):
            print("Waiting for the canonical build or landing: " + account_locks.describe_lock(lock_path), flush=True)
            account_locks.acquire_flock(lock.fileno(), account_locks.LockMode.EXCLUSIVE, blocking=True, purpose=purpose)
        try:
            account_locks.publish_exclusive_context(lock.fileno(), purpose)
            os.environ["SEEDDESK_CANONICAL_OPERATION_LOCK_HELD"] = "1"
            with socket.socket(fileno=options.channel) as transport, transport.makefile("rwb") as channel:
                bootstrap(root, channel)
                launch = serve(root, tier, options, channel)
        finally:
            account_locks.release_flock(lock.fileno())
            os.environ.pop("SEEDDESK_CANONICAL_OPERATION_LOCK_HELD", None)

    if launch:
        return launch_account(root, options.fast, accept_known_advisories=options.accept_known_advisories,
                              accept_unreadable_audits=options.accept_unreadable_audits)
    return 0


def launch_account(root, fast, *, accept_known_advisories=False, accept_unreadable_audits=False):
    if os.geteuid() == 0:
        raise ValueError("The ordinary account launcher must never run as root.")
    command = [str(root / "scripts/run.sh")]
    if fast:
        command.append("--fast")
    if accept_known_advisories:
        command.append("--accept-known-advisories")
    if accept_unreadable_audits:
        command.append("--accept-unreadable-audits")
    return subprocess.run(command, cwd=root, close_fds=True, check=False).returncode


if __name__ == "__main__":
    raise SystemExit(main())
