#!/usr/bin/env python3
"""
Explicit sudo setup: publishes account-opened controller size, SHA256, and checked bytes on stdin,
never a path.
Source revisions are deliberately not installation-claim inputs; only already-due root setup
refreshes this copy and owns its root formats.
"""
import hashlib
import io
import json
import os
from pathlib import Path
import stat
import sys
import subprocess

sys.path.insert(0, str(Path(__file__).resolve().parent))

LIMIT = 128 * 1024 * 1024
CONTROLLER_ARGUMENTS = ['build', '--release', '--locked', '--no-default-features', '--bin', 'seeddeskctl']
RETAINED_DIRECTORY = Path('target/maintenance-controller')
RETAINED_RECEIPT = 'build-v1.json'


def retained_controller(root, build_id):
    """An exact clean, no-default-features build, never a runtime path alone.

    Production callers keep the canonical-operation lease through selection
    and transfer. The receipt is written only after this recipe compiles and
    reads the executable's actual stamp; the digest binds its feature record.
    """
    import build_identity
    directory = root / RETAINED_DIRECTORY
    candidate = directory / 'seeddeskctl'
    try:
        receipt_path = directory / RETAINED_RECEIPT
        if not stat.S_ISREG(receipt_path.lstat().st_mode) or receipt_path.stat().st_size > 4096:
            return None
        receipt = json.loads(receipt_path.read_bytes())
        if (not isinstance(receipt, dict) or receipt.get('schema') != 1 or receipt.get('build_id') != build_id
                or receipt.get('arguments') != CONTROLLER_ARGUMENTS):
            return None
        opened = io.BytesIO()
        send(candidate, opened)
        data = opened.getvalue().split(b'\n', 1)[1]
        if (hashlib.sha256(data).hexdigest() != receipt.get('sha256')
                or build_identity.read_build_id(candidate) != build_id):
            return None
        return candidate
    except (OSError, ValueError, build_identity.BuildIdentityError):
        return None


def retain_controller(root, source, build_id):
    """
    Keeps one bounded checked variant alongside build outputs; the VM builder stages this same
    account artifact ahead of guest setup.
    Nothing adds it to the frozen complete-runtime or restart contract.
    """
    import atomic_file
    import build_identity
    opened = io.BytesIO()
    send(source, opened)
    data = opened.getvalue().split(b'\n', 1)[1]
    if build_identity.read_build_id(source) != build_id:
        raise ValueError('compiled setup controller has another build identity')
    directory = root / RETAINED_DIRECTORY
    directory.mkdir(parents=True, exist_ok=True)
    candidate = directory / 'seeddeskctl'
    with atomic_file.replacing(candidate, 'wb') as output:
        os.fchmod(output.fileno(), 0o555)
        output.write(data)
    with atomic_file.replacing(directory / RETAINED_RECEIPT) as output:
        os.fchmod(output.fileno(), 0o600)
        output.write(json.dumps(dict(schema=1, build_id=build_id,
            arguments=CONTROLLER_ARGUMENTS, sha256=hashlib.sha256(data).hexdigest())) + '\n')
    return candidate


def controller_for_setup(root, *, target_directory=None, accept_known_advisories=False,
                         accept_unreadable_audits=False):
    """Select or compile while the production caller holds its operation lock.

    `accept_known_advisories` is a person's choice for their own setup or
    launch (ACCEPT_KNOWN_ADVISORIES=1): the build continues past a known
    security advisory and is reported as such (scripts/dependency_security.py).
    `accept_unreadable_audits` (ACCEPT_UNREADABLE_AUDITS=1) does the same for a
    crate only an audit set that could not be read might vouch for.
    """
    build_id = subprocess.check_output(['git', 'rev-parse', 'HEAD'], cwd=root, text=True).strip()
    dirty = subprocess.check_output(['git', 'status', '--porcelain', '--untracked-files=normal'], cwd=root, text=True).strip()
    if not dirty:
        retained = retained_controller(root, build_id)
        if retained is not None:
            print('Taking the setup controller from the matching clean build.', file=sys.stderr)
            return retained
    else:
        build_id += '-dirty'
    print('Building the setup controller as the account.', file=sys.stderr)
    # Keep this recipe apart from the default-feature runtime, including its
    # stamping pass. VM preparation and canonical preparation use this lane too.
    if target_directory is None:
        target_directory = root / RETAINED_DIRECTORY / 'cargo'
    command = ['./scripts/cargo.sh', '--build-id', build_id]
    command.extend(['--target-dir', str(target_directory)])
    environment = dict(os.environ)
    environment.pop('SEEDDESK_ACCEPT_KNOWN_ADVISORIES', None)
    if accept_known_advisories:
        environment['SEEDDESK_ACCEPT_KNOWN_ADVISORIES'] = '1'
    environment.pop('SEEDDESK_ACCEPT_UNREADABLE_AUDITS', None)
    if accept_unreadable_audits:
        environment['SEEDDESK_ACCEPT_UNREADABLE_AUDITS'] = '1'
    subprocess.run([*command, *CONTROLLER_ARGUMENTS], cwd=root, stdout=sys.stderr, env=environment, check=True)
    source = target_directory / 'release/seeddeskctl'
    if not dirty and (subprocess.check_output(['git', 'rev-parse', 'HEAD'], cwd=root, text=True).strip() != build_id
            or subprocess.check_output(['git', 'status', '--porcelain', '--untracked-files=normal'], cwd=root, text=True).strip()):
        raise ValueError('the checkout changed while the setup controller was built')
    return source if dirty else retain_controller(root, source, build_id)


def send(path, output):
    descriptor = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_CLOEXEC)
    with os.fdopen(descriptor, 'rb') as source:
        before = os.fstat(source.fileno())
        if not stat.S_ISREG(before.st_mode) or not 4 <= before.st_size <= LIMIT:
            raise ValueError('invalid checked controller')
        data = source.read(LIMIT + 1)
        after = os.fstat(source.fileno())
        if (before.st_size, before.st_mtime_ns, before.st_ctime_ns) != (after.st_size, after.st_mtime_ns, after.st_ctime_ns) or len(data) != before.st_size:
            raise ValueError('controller changed while opening its bytes')
        output.write(f'{len(data)} {hashlib.sha256(data).hexdigest()}\n'.encode())
        output.write(data)


def ensure_account_toolchain(root):
    """
    Installs the checkout's pinned account Rust release and targets via
    scripts/cargo.sh install-toolchain when incomplete, before building the account controller,
    then brings the staged targets and every enabled gate runner server up to the same pin.
    Already-complete pins and Merge Manager's protected store (SEEDDESK_MERGE_TOOLCHAIN_ROOT)
    are left untouched, and a Test Worker Pool job (SEEDDESK_JOB_ID) reaches no server.
    """
    if os.environ.get('SEEDDESK_MERGE_TOOLCHAIN_ROOT'):
        return
    import rust_toolchain
    pin = rust_toolchain.read_pin(root)
    if not rust_toolchain.pin_complete(pin):
        print(f'Preparing Rust {pin.release}, the release this checkout pins, as the account.',
              file=sys.stderr, flush=True)
        subprocess.run(['./scripts/cargo.sh', 'install-toolchain'], cwd=root, stdout=sys.stderr, check=True)
    if os.environ.get('SEEDDESK_JOB_ID'):
        return
    # Standard output carries only the controller's path to this program's caller.
    synced = subprocess.run(
        ['/usr/bin/python3', '-I', '-B', str(root / 'scripts/rust_toolchain_hosts.py'), '--root', str(root),
         '--pinned', '--cached', '--best-effort-servers'], cwd=root, stdout=sys.stderr, check=False)
    if synced.returncode != 0:
        print("The gate runner servers' Rust toolchain could not be checked; the next launch tries again.",
              file=sys.stderr, flush=True)


def main(argv=None):
    import argparse
    parser = argparse.ArgumentParser(description="Prepare this account's setup bridge.")
    parser.add_argument("--root", type=Path, required=True)
    parser.add_argument("command", choices=("prepare",))
    parser.add_argument("--accept-known-advisories", action="store_true")
    parser.add_argument("--accept-unreadable-audits", action="store_true")
    arguments = parser.parse_args(argv)
    if os.geteuid() == 0:
        raise SystemExit("Prepare the account bridge without sudo.")
    resolved = arguments.root.resolve()
    ensure_account_toolchain(resolved)
    try:
        print(controller_for_setup(resolved, accept_known_advisories=arguments.accept_known_advisories,
                                   accept_unreadable_audits=arguments.accept_unreadable_audits))
    except subprocess.CalledProcessError as failure:
        import dependency_security
        if failure.returncode not in (dependency_security.KNOWN_ADVISORY_STATUS,
                                      dependency_security.UNREADABLE_AUDIT_STATUS):
            raise
        # Only a known security advisory, or only crates an unreadable audit
        # set might vouch for, stopped the build, whose refusal above already
        # named the next command. Root setup reads this status to name the
        # same override in its own closing words.
        return failure.returncode
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
