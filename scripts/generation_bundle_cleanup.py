"""Owned published-generation retirement (never process or file-age heuristics). Broker snapshots
and try/merge recovery hold the shared catalog lease; installation holds install.lock through
rollback, so only canonical retains a source between operations while installed/active/accepted
artifacts are independent copies.
"""
from contextlib import contextmanager, ExitStack
from itertools import islice
import json
import os
from pathlib import Path
import re
import secrets
import socket
import stat
import struct

from cache_maintenance import HEX, document, entries, exclusive
from diagnostic_lifetime import Keep, directory_fd, owned, owned_stat, read_bytes, signature, write_new
from lock_context import (LockMode, LockPurpose, LockProvenance, acquisition_context,
                          held_flock, clear_holder_set)
from seeddesk_locations import RuntimeLocations, resolve

# Same source-lifetime contract as generation_bundle::lifetime, independently
# versioned from the bundle's content fold and generation control wire.
LIFETIME_LOCK = '.bundle-lifetime.lock'
RETIREMENTS = 'bundle-retirements-v1'
RETIRED_PREFIX = '.retired-bundle-'
ARTIFACT = re.compile(r'[a-z0-9_.-]{1,64}\Z')
NONCE = re.compile(r'[0-9a-f]{32}\Z')
MAX_APPLICATIONS = 64


def broker_supports_lifetimes(layout):
    """Query the authenticated live broker socket; a stale file or installed binary cannot prove the
    currently running reader participates in source leases.
    """
    path = Path(layout.resolve('GENERATION_CONTROL_PATH'))
    with directory_fd(path.parent) as parent:
        info = os.stat(path.name, dir_fd=parent, follow_symlinks=False)
        if info.st_uid != os.geteuid() or not stat.S_ISSOCK(info.st_mode):
            raise Keep('unknown generation control socket')
        def query(version):
            with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as peer:
                peer.settimeout(2)
                peer.connect(f'/proc/self/fd/{parent}/{path.name}')
                _pid, uid, _gid = struct.unpack('3i', peer.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, 12))
                if uid != os.geteuid():
                    raise Keep('generation control peer is not the account')
                peer.sendall(json.dumps(dict(version=version, command='bundle_lifetime')).encode())
                peer.shutdown(socket.SHUT_WR)
                with peer.makefile('rb') as stream:
                    data = stream.read(4097)
                if len(data) > 4096:
                    raise Keep('oversized generation lifetime response')
                return json.loads(data)
        response = query(0)
        version = response.get('version') if isinstance(response, dict) else None
        if type(version) is not int or version <= 0:
            raise Keep('unknown generation control version')
        response = query(version)
        catalog = owned(Path(layout.resolve('GENERATION_CATALOG_DIRECTORY')), directory=True)
        if response != dict(status='bundle_lifetime', version=version, lifetime_version=1,
                            catalog_device=catalog.st_dev, catalog_inode=catalog.st_ino):
            raise Keep('running broker does not support bundle source leases')


@contextmanager
def launcher_lock(path, report):
    """The launcher's legacy lock may be root-owned and readable only."""
    with directory_fd(path.parent, require_owner=False) as parent:
        fd = os.open(path.name, os.O_RDONLY | os.O_NONBLOCK | os.O_NOFOLLOW | os.O_CLOEXEC, dir_fd=parent)
        try:
            before = os.fstat(fd)
            if not stat.S_ISREG(before.st_mode) or before.st_nlink != 1 or before.st_uid not in (0, os.geteuid()):
                raise Keep('unsafe launcher operation lock')
            with held_flock(fd, LockMode.EXCLUSIVE, blocking=False, purpose=LockPurpose.GENERATION_BUNDLE_CLEANUP) as held:
                if not held:
                    raise Keep('busy launcher operation lock')
                # As in seeddeskctl::locking, a root-created read-only legacy
                # lock cannot store context. Keep it in this pass's audit,
                # rather than requiring write access to /run/lock sidecars.
                report.record('lock_acquired', acquisition=acquisition_context(
                    LockPurpose.GENERATION_BUNDLE_CLEANUP, LockMode.EXCLUSIVE,
                    LockProvenance.EXCLUSIVE_ACQUISITION))
                named = os.stat(path.name, dir_fd=parent, follow_symlinks=False)
                if (named.st_dev, named.st_ino) != (before.st_dev, before.st_ino):
                    raise Keep('launcher operation lock changed')
                yield
        finally:
            os.close(fd)


def canonical(layout):
    value = read_bytes(Path(layout.resolve('CANONICAL_GENERATION_PATH')), 65)
    if len(value) != 65 or value[-1:] != b'\n' or not HEX.fullmatch(value[:-1].decode('ascii')):
        raise Keep('unknown canonical bundle reference')
    return value[:-1].decode('ascii')


def identity(info):
    return [info.st_dev, info.st_ino]


def names(directory, maximum):
    with os.scandir(directory) as listing:
        found = {entry.name for entry in islice(listing, maximum + 1)}
    if len(found) > maximum:
        raise Keep('unknown oversized bundle layout')
    return found


def inventory(bundle):
    """Metadata only. Publication sealed these independent immutable inodes;
    no executable is probed, read or rehashed by maintenance.
    """
    result = dict(directories={}, files={})
    with directory_fd(bundle) as root:
        info = owned_stat(os.fstat(root), directory=True)
        top = names(root, 3)
        if stat.S_IMODE(info.st_mode) != 0o500 or top not in (
            {'seeddesk-desktop', 'seeddesk-renderer', 'applications'},
            {'seeddesk-desktop', 'applications'},
        ):
            raise Keep('unknown published bundle layout')
        result['directories']['.'] = identity(info)
        with directory_fd(bundle / 'applications') as applications:
            info = os.fstat(applications)
            if stat.S_IMODE(info.st_mode) != 0o500:
                raise Keep('unsealed bundle applications')
            result['directories']['applications'] = identity(info)
            artifacts = names(applications, MAX_APPLICATIONS)
            if 'app-catalog' not in artifacts or any(not ARTIFACT.fullmatch(name) for name in artifacts):
                raise Keep('unknown bundle artifact set')
            for parent, name, relative in [
                *((root, name, name) for name in ('seeddesk-desktop', 'seeddesk-renderer') if name in top),
                *((applications, name, 'applications/' + name) for name in artifacts),
            ]:
                info = owned_stat(os.stat(name, dir_fd=parent, follow_symlinks=False))
                if stat.S_IMODE(info.st_mode) != 0o500:
                    raise Keep('unsealed bundle artifact')
                result['files'][relative] = signature(info)
    return result


def validate_record(value):
    if (not isinstance(value, dict) or set(value) != {'schema', 'candidate', 'directories', 'files', 'intent'}
            or type(value['schema']) is not int or value['schema'] != 1
            or not isinstance(value['candidate'], str) or not HEX.fullmatch(value['candidate'])
            or not isinstance(value['intent'], str) or not NONCE.fullmatch(value['intent'])
            or not isinstance(value['directories'], dict) or set(value['directories']) != {'.', 'applications'}
            or not isinstance(value['files'], dict) or not 1 <= len(value['files']) <= MAX_APPLICATIONS + 2
            or 'seeddesk-desktop' not in value['files']):
        raise Keep('unknown bundle retirement record')
    for key, signature_ in value['files'].items():
        if (key not in ('seeddesk-desktop', 'seeddesk-renderer')
                and (not key.startswith('applications/') or not ARTIFACT.fullmatch(key[13:]))
                or not isinstance(signature_, list) or len(signature_) != 8
                or any(type(part) is not int for part in signature_)):
            raise Keep('unknown retired bundle member')
    for inode in value['directories'].values():
        if not isinstance(inode, list) or len(inode) != 2 or any(type(part) is not int for part in inode):
            raise Keep('unknown retired bundle directory')
    return value


def remove_retired(catalog, record, report):
    value = validate_record(document(record, 65536))
    payload = catalog / (RETIRED_PREFIX + record.stem)
    try:
        owned(payload, directory=True)
    except FileNotFoundError:
        if report.apply:
            record.unlink()
        return
    # Validate the complete remaining subset before chmod or unlink. A partial
    # removal has fewer original names, never permission to remove new ones.
    with directory_fd(catalog) as catalog_fd, ExitStack() as handles:
        root = os.open(payload.name, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | os.O_CLOEXEC, dir_fd=catalog_fd)
        handles.callback(os.close, root)
        if identity(os.fstat(root)) != value['directories']['.']:
            raise Keep('retired bundle identity changed')
        top = names(root, 3)
        if not top <= {'seeddesk-desktop', 'seeddesk-renderer', 'applications'}:
            raise Keep('unknown retired bundle layout')
        directories = []
        if 'applications' in top:
            applications = os.open('applications', os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | os.O_CLOEXEC, dir_fd=root)
            handles.callback(os.close, applications)
            directories.append(('applications', applications, root, 'applications'))
        directories.append(('.', root, catalog_fd, payload.name))
        eligible = 0
        for relative, parent, _ancestor, _name in directories:
            if identity(owned_stat(os.fstat(parent), directory=True)) != value['directories'][relative]:
                raise Keep('retired directory identity changed')
            for name in names(parent, MAX_APPLICATIONS if relative == 'applications' else 3):
                if relative == '.' and name == 'applications':
                    continue
                member = name if relative == '.' else 'applications/' + name
                info = owned_stat(os.stat(name, dir_fd=parent, follow_symlinks=False))
                if signature(info) != value['files'].get(member):
                    raise Keep('retired bundle member changed')
                eligible += info.st_blocks * 512
        if not report.apply:
            report.bytes['eligible'] += eligible
            report.outcome(store='bundles', unit=value['candidate'], outcome='eligible')
            return
        os.fchmod(root, 0o700)
        allocated = 0
        for relative, parent, ancestor, name_in_parent in directories:
            if identity(os.stat(name_in_parent, dir_fd=ancestor, follow_symlinks=False)) != value['directories'][relative]:
                raise Keep('retired directory changed before removal')
            os.fchmod(parent, 0o700)
            for name in names(parent, MAX_APPLICATIONS if relative == 'applications' else 3):
                report.check()
                member = name if relative == '.' else 'applications/' + name
                info = owned_stat(os.stat(name, dir_fd=parent, follow_symlinks=False))
                if signature(info) != value['files'].get(member):
                    raise Keep('retired bundle member changed before unlink')
                os.unlink(name, dir_fd=parent)
                allocated += info.st_blocks * 512
            if identity(os.stat(name_in_parent, dir_fd=ancestor, follow_symlinks=False)) != value['directories'][relative]:
                raise Keep('retired directory changed before rmdir')
            os.rmdir(name_in_parent, dir_fd=ancestor)
    record.unlink()
    report.finish(value['intent'], allocated)
    report.removed += 1
    report.bytes['reclaimed'] += allocated
    report.outcome(store='bundles', unit=value['candidate'], outcome='removed', allocated_bytes=allocated)


def collect_bundles(report, layout=None, operation_lock=None, readiness=broker_supports_lifetimes):
    """Bounded cleanup pass intended for the maintenance worker, never the compositor."""
    busy = False
    try:
        layout = layout or RuntimeLocations.for_uid(os.geteuid())
        catalog = Path(layout.resolve('GENERATION_CATALOG_DIRECTORY'))
        staged = Path(layout.resolve('STAGED_DIRECTORY'))
        install_lock = Path(layout.resolve('PRIVATE_ROOT')) / resolve('ACCOUNT_INSTALLATION_LOCK_NAME')
        operation_lock = operation_lock or Path(resolve('LAUNCH_OPERATION_LOCK_PATH'))
        owned(staged, directory=True)
        owned(catalog, directory=True)
        # A per-store pass claim also excludes maintenance from other checkouts.
        with exclusive(staged / '.bundle-cleanup.lock', LockPurpose.GENERATION_BUNDLE_CLEANUP, create=True):
            # A collector can land while the older broker is still running.
            # Refuse the whole store before creating retirement state then.
            with exclusive(install_lock, LockPurpose.GENERATION_BUNDLE_CLEANUP):
                readiness(layout)
            trash = staged / RETIREMENTS
            if report.apply:
                trash.mkdir(mode=0o700, exist_ok=True)
            if trash.exists():
                for record in entries(trash):
                    report.check()
                    if NONCE.fullmatch(record.stem) and record.suffix == '.json':
                        try:
                            remove_retired(catalog, record, report)
                        except (Keep, OSError, ValueError) as error:
                            report.retain(str(error))
                            if report.unfinished != 'budget':
                                report.unfinished = 'retry'
            for bundle in entries(catalog):
                report.check()
                if not HEX.fullmatch(bundle.name):
                    continue
                try:
                    # Installation protects its prepared publication and the
                    # predecessor canonical reference through readiness/rollback.
                    with exclusive(install_lock, LockPurpose.GENERATION_BUNDLE_CLEANUP):
                        readiness(layout)
                        with exclusive(catalog / LIFETIME_LOCK, LockPurpose.GENERATION_BUNDLE_CLEANUP), launcher_lock(operation_lock, report):
                            clear_holder_set(catalog / LIFETIME_LOCK)
                            if bundle.name == canonical(layout):
                                report.retain('canonical bundle')
                                continue
                            members = inventory(bundle)
                            if not report.apply:
                                report.bytes['eligible'] += sum(os.lstat(bundle / name).st_blocks * 512 for name in members['files'])
                                report.outcome(store='bundles', unit=bundle.name, outcome='eligible')
                                continue
                            nonce = secrets.token_hex(16)
                            record = trash / (nonce + '.json')
                            intent = report.intent('bundles', bundle.name, bundle.lstat())
                            write_new(record, dict(schema=1, candidate=bundle.name, intent=intent, **members), durable=True)
                            # No chmod in the public catalog. Renaming first
                            # leaves a complete discoverable retirement on kill.
                            with directory_fd(catalog) as source:
                                if (inventory(bundle) != members
                                        or identity(os.stat(bundle.name, dir_fd=source, follow_symlinks=False)) != members['directories']['.']
                                        or bundle.name == canonical(layout)):
                                    raise Keep('bundle or reference changed before retirement')
                                # Rename within the same parent (`src_dir_fd=dst_dir_fd`) because
                                # moving a sealed directory across parents requires write access to
                                # its `..` entry, avoiding any `chmod` in the public namespace.
                                os.rename(bundle.name, RETIRED_PREFIX + nonce, src_dir_fd=source, dst_dir_fd=source)
                    # Publishers/readers/launchers never wait for payload unlink.
                    remove_retired(catalog, record, report)
                except (Keep, OSError, ValueError) as error:
                    report.retain(str(error))
                    if 'busy' in str(error):
                        busy = True
                    elif report.unfinished != 'budget':
                        report.unfinished = 'retry'
    except (Keep, OSError, ValueError) as error:
        report.retain(str(error))
        if 'busy' in str(error):
            busy = True
        elif report.unfinished != 'budget':
            report.unfinished = 'retry'
    if busy:
        report.unfinished = report.unfinished or 'busy'
