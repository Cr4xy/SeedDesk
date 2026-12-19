"""Targets and objects collectors for `scripts/cache_maintenance.py`. Kept separate from
`scripts/build_cache.py` (which every Rust build runs) so collector changes only make collector
tests pending, never every compilation.
"""
from contextlib import closing, contextmanager, ExitStack, suppress
import errno
import json
import os
from pathlib import Path
import re
import secrets
import shutil
import stat
import subprocess
import time

from app_location import APPS_DIRECTORY
from build_cache import (REFERENCE_LOCK, RETIRED_TARGET, SEEDDESK_TARGET_TREES, STORE, inventory,
                         library_inventory, lock_path, seeddesk_target_directories, target_kind, timestamp,
                         undeclared_target)
from cache_maintenance import GRACE, Report, atomic, document, entries, exclusive, recorded
import chat_worktrees
from diagnostic_lifetime import Keep, directory_fd, owned, read_bytes, signature
from lock_context import LockMode, LockPurpose, acquire_flock, held_flock, release_flock

RECORD = re.compile(r'[0-9a-f]{64}\.json\Z')
STRIPED_LOCK = re.compile(r'bucket-[0-9a-f]{2}\Z')
LEGACY_LOCK_GRACE = 3600
MAX_RECORD_BYTES = 4 * 1024 * 1024
MAX_GC_DOCUMENT_BYTES = 32 * 1024 * 1024
# Stale references retired per exclusive hold: a build publishing a link
# waits for one batch at most.
RETIREMENT_BATCH = 4096
#: Seconds before a server workspace listing whose references stay protected: kernel file mtimes use
#: a coarser clock than the listing, and erring long costs only one extra pass before retirement.
LISTING_CLOCK_MARGIN = 300
# How long a collector pass waits for the reference lock before it counts
# the store as busy and leaves the rest of its work to the next pass.
REFERENCE_LOCK_WAIT = 10.0
# Exclusive deletion hold (s) after re-reading new records; the lock stays free equally long so
# builds wait at most one hold. Unlinking a 4.6 GiB file took under 1 ms on ext4.
DELETION_HOLD = 0.25
#: Seconds unreferenced objects stay while disk has room (0 under pressure), covering only the
#: seconds between output publication and unit record plus pre-reference links; premature removal
#: only costs a rebuild since Cargo rebuilds dangling links and restores verify digests.
UNREFERENCED_GRACE = 86400


def nested_target(checkout, target, path):
    """Return whether `path` below `target` belongs to another owner (another declared layout or
    `seeddesk-*` app/test/VM/dep-cache trees under `checkout/target`) so `target`'s budget walk
    counts only its own profiles and bookkeeping.
    """
    if path.parent == target and path.name.startswith('seeddesk-') and target == checkout / 'target':
        return True
    try:
        target_kind(checkout, path)
    except (Keep, ValueError):
        return False
    return True


def checkout_allocation(checkout, targets, check=lambda: None):
    from cache_budget import allocated
    return allocated(targets, check, lambda target, path: nested_target(checkout, target, path))


def declared_targets(root, common, report=None):
    """Return valid `(checkout, target)` registrations; unreadable or alien ones record reasons
    without blocking the pass, and gone or replaced registrations retire without deleting targets.
    """
    report = Report() if report is None else report
    registry = common / 'seeddesk/compiler-cache/build-targets'
    if not registry.exists():
        return []
    git_info = owned(common, directory=True)
    repositories = {}
    targets = []
    with directory_fd(registry) as directory, os.scandir(directory) as listing:
        for entry in listing:
            report.check()
            if not RECORD.fullmatch(entry.name):
                continue
            try:
                described = registered_target(registry / entry.name, common, git_info, repositories)
            except (Keep, OSError, ValueError, subprocess.SubprocessError) as error:
                report.retain(str(error))
                continue
            if described in STALE_REGISTRATIONS:
                retire_registration(directory, entry, described, report)
            elif described is not None:
                targets.append(described)
    return sorted(targets)


STALE_REGISTRATIONS = ('registrations of removed targets', 'registrations of replaced targets')


def registered_target(path, common, git_info, repositories):
    """`(checkout, target)` for a registration that describes its target,
    None for one a power cut emptied, or which of `STALE_REGISTRATIONS` it is.
    """
    value = recorded(path, None)
    if value is None:
        # Its target's next build writes it again.
        return None
    if (not isinstance(value, dict) or set(value) != {'schema', 'root', 'target', 'owner'}
            or value['schema'] != 1 or not isinstance(value['owner'], dict)):
        raise Keep('unknown evidence: target registration')
    checkout, target = Path(value['root']), Path(value['target'])
    if not os.path.lexists(target):
        # Archived workspace reclamation removes registered targets, and the
        # targets collector those of a layout nothing builds in any more.
        # Absence authorizes no target deletion.
        return STALE_REGISTRATIONS[0]
    relative = target_kind(checkout, target)
    info = owned(target, directory=True)
    if value['owner'].get('target') != [info.st_dev, info.st_ino]:
        # A stale pathname is never authority over its replacement; the
        # directory it named was moved or removed.
        return STALE_REGISTRATIONS[1]
    if checkout not in repositories:
        try:
            repositories[checkout] = chat_worktrees.open_checkout(common, checkout, timeout=10)
        except ValueError as error:
            raise Keep('unknown evidence: target repository changed') from error
    expected = dict(schema=1, git=[git_info.st_dev, git_info.st_ino],
                    target=[info.st_dev, info.st_ino], relative=relative)
    if value['owner'] != expected:
        raise Keep('unknown evidence: registered target identity changed')
    # A marker a power cut emptied leaves this target uncollected until
    # its next build writes the marker again.
    owner = recorded(target / STORE / 'owner.json', None)
    if owner is None:
        return None
    if owner != expected:
        raise Keep('unknown evidence: registered target identity changed')
    return checkout, target


def retire_registration(directory, entry, kind, report):
    """Remove one stale registration, unless a build wrote it again since it
    was listed: `register` replaces a record with a new inode."""
    if not report.apply:
        report.reasons['eligible ' + kind] += 1
        return
    try:
        info = os.stat(entry.name, dir_fd=directory, follow_symlinks=False)
    except FileNotFoundError:
        return
    if info.st_ino != entry.inode():
        return
    os.unlink(entry.name, dir_fd=directory)
    report.retired[kind] += 1


def allocated_tree(path, report):
    """No links or special entries; deduplicate hard links before accounting."""
    identities = {}
    count = -1  # The descriptor walk includes the root, unlike os.walk's children.
    with closing(pinned_tree_entries(path, report)) as entries:
        for _, _, info in entries:
            count += 1
            if count > 200000:
                raise Keep('unknown evidence: cache unit too large')
            if info.st_uid != os.geteuid() or not (stat.S_ISREG(info.st_mode) or stat.S_ISDIR(info.st_mode)):
                raise Keep('unknown evidence: cache unit has non-regular entries')
            if stat.S_ISREG(info.st_mode):
                key = (info.st_dev, info.st_ino)
                row = identities.setdefault(key, [info.st_blocks * 512, info.st_nlink, 0])
                row[2] += 1
    return sum(size for size, links, owned_links in identities.values() if links == owned_links)


def remove_verified_tree(path, expected):
    """Keep rmtree's descriptor walk beneath a verified, real parent chain."""
    with directory_fd(path.parent) as parent:
        info = os.stat(path.name, dir_fd=parent, follow_symlinks=False)
        if not stat.S_ISDIR(info.st_mode) or [info.st_dev, info.st_ino] != list(expected):
            raise Keep('cleanup tree changed before removal')
        shutil.rmtree(path.name, dir_fd=parent)


def retire_tree(store, target, unit, report, expected):
    """Journal a whole recognized directory, then remove it outside Cargo's namespace."""
    trash = store / 'retired'
    trash.mkdir(exist_ok=True)
    owned(trash, directory=True)
    source = target / unit
    info = owned(source, directory=True)
    if [info.st_dev, info.st_ino] != expected:
        raise Keep('cache unit changed before retirement')
    owner = document(store / 'owner.json')
    target_info = owned(target, directory=True)
    if owner['target'] != [target_info.st_dev, target_info.st_ino]:
        raise Keep('target changed before retirement')
    nonce = secrets.token_hex(16)
    record = trash / (nonce + '.json')
    atomic(record, dict(schema=1, inode=[info.st_dev, info.st_ino], unit=unit))
    intent = report.intent('target', unit, info)
    source.rename(trash / nonce)
    # The retirement record pins the payload's directory identity so recovery finishes it after
    # SIGKILL without process inference; no fsync is needed because a power cut losing the rename
    # leaves the unit intact for the next pass.
    size = allocated_tree(trash / nonce, report)
    remove_verified_tree(trash / nonce, expected)
    record.unlink()
    report.finish(intent, size)


def recover_retired(store, report):
    trash = store / 'retired'
    if not trash.exists():
        return
    for path in entries(trash):
        report.check()
        if not re.fullmatch(r'[0-9a-f]{32}\.json', path.name):
            continue
        record = recorded(path, None)
        if record is None:
            report.retain('unreadable retired cache record', path.lstat())
            continue
        if set(record) != {'schema', 'inode', 'unit'} or record['schema'] != 1:
            raise Keep('unknown retired cache evidence')
        payload = trash / path.stem
        if not payload.exists():
            # Interrupted before rename or after removal; neither grants an
            # invented reclaimed-byte outcome, and no source path is touched.
            if report.apply:
                path.unlink()
            continue
        info = owned(payload, directory=True)
        if record['inode'] != [info.st_dev, info.st_ino]:
            raise Keep('retired cache identity changed')
        size = allocated_tree(payload, report)
        if report.apply:
            intent = report.intent('retired', path.stem, info)
            remove_verified_tree(payload, record['inode'])
            path.unlink()
            report.finish(intent, size)
            report.removed += 1
        report.bytes['reclaimed' if report.apply else 'eligible'] += size


def output_allocation(target, value):
    inodes = {}
    for name in [*value['trees'], *value['files']]:
        path = target / name
        paths = [path, *path.rglob('*')] if path.is_dir() else [path]
        for leaf in paths:
            info = leaf.lstat()
            if stat.S_ISREG(info.st_mode):
                row = inodes.setdefault((info.st_dev, info.st_ino), [info.st_blocks * 512, info.st_nlink, 0])
                row[2] += 1
    return sum(size for size, links, names in inodes.values() if links == names)


def retire_output_unit(store, target, unit, value, report):
    """Journal and stage a complete observed unit in trash before removal; if a crash leaves a
    partial prefix staged, recovery removes only that exact staged inode and never recreated source
    names.
    """
    from build_units import validate
    validate(target, value)
    trash = store / 'retired'
    trash.mkdir(exist_ok=True)
    nonce = secrets.token_hex(16)
    payload = trash / nonce
    payload.mkdir()
    info = owned(payload, directory=True)
    record = trash / (nonce + '.json')
    atomic(record, dict(schema=1, inode=[info.st_dev, info.st_ino], unit=unit))
    intent = report.intent('complete-build-output', unit, info)
    # All sources are disjoint complete trees/files; the target and Cargo
    # locks remain held through the last rename and unlink.
    for index, name in enumerate([*value['trees'], *value['files']]):
        (target / name).rename(payload / str(index))
    size = allocated_tree(payload, report)
    remove_verified_tree(payload, [info.st_dev, info.st_ino])
    record.unlink()
    report.finish(intent, size)
    return size


def _budget_spent(report):
    return (time.monotonic() >= report.deadline
            or report.removal_cap is not None and report.removed >= report.removal_cap)


def _reraise_if_budget_exhausted(error, report, exhausted_before):
    if report.exhausted > exhausted_before:
        raise error
    if isinstance(error, Keep):
        report.check()


def _note_paced_progress(report):
    report._paced_progress = getattr(report, '_paced_progress', 0) + 1


def collect_targets(root, common, report):
    import build_units
    from cache_budget import policy
    limits = policy(common / 'seeddesk/compiler-cache')
    removed_start = report.removed
    retired_start = sum(report.retired.values())
    paced_start = getattr(report, '_paced_progress', 0)
    cursor_moved = False
    swept_any = False
    allocations = {}
    measured_checkouts = set()
    try:
        all_targets = declared_targets(root, common, report)
        # A bounded pass must not visit the same early targets forever, nor wrap
        # back to the front once it reaches the end of a round. This cursor only
        # orders already validated registrations; it grants no authority to
        # inspect or retire another path.
        cursor = common / 'seeddesk/compiler-cache/targets-cursor.json'
        sweep_due = False
        last = None
        if report.apply:
            continuation = recorded(cursor, None)
            if continuation is not None:
                if (not isinstance(continuation, dict) or continuation.get('schema') != 1
                        or not isinstance(continuation.get('last_target'), list)
                        or len(continuation['last_target']) != 2
                        or any(not isinstance(path, str) for path in continuation['last_target'])
                        or not isinstance(continuation.get('sweep_due', False), bool)):
                    report.retain('unknown target continuation; starting from the first target')
                    remaining = list(all_targets)
                else:
                    last = tuple(Path(path) for path in continuation['last_target'])
                    sweep_due = continuation.get('sweep_due', False)
                    remaining = [pair for pair in all_targets if pair > last]
            else:
                remaining = list(all_targets)
        else:
            # Dry runs inspect the full target list without reading or changing
            # the apply cursor.
            remaining = list(all_targets)

        swept = False
        if sweep_due:
            # Share the budget only while registered targets remain in this round.
            swept = sweep_undeclared_targets(root, report, share=0.5 if remaining else 1.0)
            sweep_due = not swept
            if swept:
                swept_any = True
                if report.apply and remaining and last is not None:
                    atomic(cursor, dict(schema=1, last_target=[str(path) for path in last], sweep_due=False))
                    cursor_moved = True

        targets_by_checkout = {}
        for owner, target in all_targets:
            targets_by_checkout.setdefault(owner, []).append(target)

        def ensure_checkout_allocation(checkout):
            if checkout in measured_checkouts:
                return allocations.get(checkout)
            measured_checkouts.add(checkout)
            exhausted_before = report.exhausted
            try:
                size = checkout_allocation(checkout, targets_by_checkout[checkout], report.check)
                entry = dict(before_bytes=size, remaining_bytes=size,
                             limit_bytes=limits['private_bytes'], scope='registered_private_targets',
                             protected_or_unknown_over_budget_bytes=max(0, size - limits['private_bytes']))
                allocations[checkout] = entry
                report.budgets.append(entry)
                return entry
            except (Keep, OSError) as error:
                _reraise_if_budget_exhausted(error, report, exhausted_before)
                report.retain(str(error))
                return None

        final = max(all_targets, default=None)
        visited_in_pass = 0
        with build_units.reuse_common_protected_paths(common):
            for checkout, target in remaining:
                report.check()
                allocation = ensure_checkout_allocation(checkout)
                removed_before_target = report.removed
                exhausted_before = report.exhausted
                is_final = (checkout, target) == final
                try:
                    with ExitStack() as locks:
                        # Share the chat owner's established archive/migration fence.
                        try:
                            branch = chat_worktrees.open_checkout(common, checkout, timeout=10).branch()
                        except (OSError, ValueError) as error:
                            raise Keep('workspace lifecycle ownership unavailable') from error
                        chat = re.fullmatch(r'mutator/([0-9a-f]{32})/chat-[0-9]+', branch or '')
                        if chat is not None:
                            lifecycle = common / 'seeddesk/mutator-chats' / (chat[1] + '.workspace.lock')
                            locks.enter_context(exclusive(lifecycle, LockPurpose.ACCEPTANCE_BUILD_LANE_CLEANUP, create=True))
                        locks.enter_context(exclusive(lock_path(checkout, target), LockPurpose.ACCEPTANCE_BUILD_LANE_CLEANUP))
                        store = target / STORE
                        locks.enter_context(exclusive(store / 'inventory.lock', LockPurpose.ACCEPTANCE_BUILD_LANE_CLEANUP))
                        for profile in ('debug', 'release'):
                            if (target / profile).exists():
                                # Cargo's file stays empty; acquisition diagnostics live
                                # in the outer target lease, not in Cargo's lock bytes.
                                fd = os.open(target / profile / '.cargo-lock', os.O_RDWR | os.O_NOFOLLOW)
                                locks.callback(os.close, fd)
                                if not locks.enter_context(held_flock(
                                        fd, LockMode.EXCLUSIVE, blocking=False,
                                        purpose=LockPurpose.ACCEPTANCE_BUILD_LANE_CLEANUP)):
                                    raise Keep('busy lock: Cargo profile')
                        recover_retired(store, report)
                        path = store / 'use.json'
                        state = document(path)
                        if state.get('schema') != 1:
                            raise Keep('unknown evidence: use manifest schema')
                        state_dirty = False
                        def mark_dirty():
                            nonlocal state_dirty
                            state_dirty = True
                        try:
                            now = time.time()
                            def under_pressure():
                                return allocation is not None and allocation['remaining_bytes'] > allocation['limit_bytes']
                            # A budget changes retention only at this idle, locked boundary.
                            # Recent work and unknown inventories remain protected. Keep the
                            # newest successful configuration in each target even under pressure.
                            build_units.recorded_orphans(target, state, now, report.check, on_change=mark_dirty)
                            references = build_units.ReferenceIndex(build_units.protected_paths(checkout, common))
                            refreshed_for_target = False
                            def refresh_references_once():
                                nonlocal references, refreshed_for_target
                                if not refreshed_for_target:
                                    with build_units.fresh_protected_paths():
                                        references = build_units.ReferenceIndex(build_units.protected_paths(checkout, common))
                                    refreshed_for_target = True
                            newest = max((timestamp(v['last_success'], now) for v in state['configurations'].values()), default=now)
                            outputs_map = state.get('outputs', {})
                            output_persistent = {}
                            def is_output_persistent(output_unit):
                                if output_unit not in output_persistent:
                                    output_value = outputs_map.get(output_unit)
                                    output_persistent[output_unit] = (
                                        output_value is not None and (
                                            build_units.has_current_alias(target, output_value)
                                            or build_units.referenced(checkout, target, output_value, references)
                                        )
                                    )
                                return output_persistent[output_unit]
                            config_persistent = {}
                            def current_configuration(config_key, value):
                                used = timestamp(value['last_success'], now)
                                age = limits['pressure_idle_seconds'] if under_pressure() else GRACE
                                if config_key not in config_persistent:
                                    config_persistent[config_key] = any(
                                        is_output_persistent(unit) for unit in value.get('output_units', [])
                                    )
                                return config_persistent[config_key] or (under_pressure() and used == newest) or now - used <= age
                            retained = set().union(*(set(v['units']) for k, v in state['configurations'].items()
                                                    if current_configuration(k, v)))
                            current = inventory(target)
                            for unit, identity in sorted(current.items(), key=lambda item: state['units'].get(item[0], {}).get('last_use', now)):
                                report.check()
                                row = state['units'].get(unit)
                                if not row or row.get('identity') != identity:
                                    report.retain_tree('unknown evidence', target / unit)
                                    continue
                                if build_units.referenced(checkout, target, dict(trees={unit: None}, files={}), references):
                                    report.retain_tree('durable build consumer remains', target / unit)
                                    continue
                                if unit in retained or (not under_pressure() and any(unit in v['units'] and now - timestamp(v['last_success'], now) <= GRACE for v in state['configurations'].values())):
                                    report.retain_tree('recent reuse', target / unit)
                                    continue
                                if 'unclaimed_since' not in row:
                                    if not row.get('last_use'):
                                        report.retain_tree('unknown evidence: no complete observed legacy inventory', target / unit)
                                        continue
                                    row['unclaimed_since'] = now
                                    state_dirty = True
                                if now - timestamp(row.get('last_use', row['unclaimed_since']), now) < limits['pressure_idle_seconds'] or (not under_pressure() and now - timestamp(row['unclaimed_since'], now) < GRACE):
                                    report.retain_tree('superseded grace period', target / unit)
                                    continue
                                size = allocated_tree(target / unit, report)
                                if report.apply:
                                    refresh_references_once()
                                    if build_units.referenced(checkout, target, dict(trees={unit: None}, files={}), references):
                                        report.retain_tree('durable build consumer remains', target / unit)
                                        continue
                                    # Whole unit retirement, never a file inside a live
                                    # incremental session. Keep Cargo and wrapper leases.
                                    retire_tree(store, target, unit, report, row['identity'])
                                    state['units'].pop(unit)
                                    state_dirty = True
                                    report.removed += 1
                                report.bytes['reclaimed' if report.apply else 'eligible'] += size
                                if allocation is not None:
                                    allocation['remaining_bytes'] -= size
                                report.outcome(store='target', unit=unit,
                                               outcome='removed' if report.apply else 'eligible', allocated_bytes=size)
                            current_libraries = library_inventory(target)
                            retained_libraries = set().union(*(set(v.get('library_units', [])) for k, v in state['configurations'].items()
                                                              if current_configuration(k, v)))
                            for unit, row in sorted(state.get('libraries', {}).copy().items(), key=lambda item: item[1].get('last_use', now)):
                                report.check()
                                def retain_library(reason):
                                    report.retain_tree(reason, target / unit)
                                    for name in row['files']:
                                        report.retain(reason, (target / name).lstat())
                                observed = current_libraries.get(unit)
                                if not observed or observed['identity'] != row['identity'] or observed['files'] != row['files']:
                                    report.retain('unknown library evidence')
                                    continue
                                if build_units.referenced(checkout, target, dict(trees={unit: None}, files=row['files']), references):
                                    retain_library('durable build consumer remains')
                                    continue
                                if unit in retained_libraries or (not under_pressure() and any(unit in v.get('library_units', []) and now - timestamp(v['last_success'], now) <= GRACE for v in state['configurations'].values())):
                                    retain_library('recent library reuse')
                                    continue
                                if 'unclaimed_since' not in row and not row.get('last_use'):
                                    retain_library('unknown evidence: no complete observed library inventory')
                                    continue
                                if 'unclaimed_since' not in row:
                                    row['unclaimed_since'] = now
                                    state_dirty = True
                                if now - timestamp(row.get('last_use', row['unclaimed_since']), now) < limits['pressure_idle_seconds'] or (not under_pressure() and now - timestamp(row['unclaimed_since'], now) < GRACE):
                                    retain_library('superseded library grace period')
                                    continue
                                size = allocated_tree(target / unit, report)
                                for name, expected in row['files'].items():
                                    info = (target / name).lstat()
                                    if signature(info) != expected:
                                        raise Keep('library changed before retirement')
                                    if stat.S_ISREG(info.st_mode) and info.st_nlink == 1:
                                        size += info.st_blocks * 512
                                    elif not stat.S_ISLNK(info.st_mode):
                                        raise Keep('unknown library file type')
                                if report.apply:
                                    refresh_references_once()
                                    if build_units.referenced(checkout, target, dict(trees={unit: None}, files=row['files']), references):
                                        retain_library('durable build consumer remains')
                                        continue
                                    retire_tree(store, target, unit, report, row['identity'])
                                    for name in row['files']:
                                        leaf = target / name
                                        intent = report.intent('library', name, leaf.lstat())
                                        info = leaf.lstat()
                                        if signature(info) != row['files'][name]:
                                            raise Keep('library changed after deletion intent')
                                        leaf.unlink()
                                        report.finish(intent, info.st_blocks * 512 if stat.S_ISREG(info.st_mode) and info.st_nlink == 1 else 0)
                                    del state['libraries'][unit]
                                    state_dirty = True
                                    report.removed += 1
                                report.bytes['reclaimed' if report.apply else 'eligible'] += size
                                if allocation is not None:
                                    allocation['remaining_bytes'] -= size
                                report.outcome(store='library', unit=unit,
                                               outcome='removed' if report.apply else 'eligible', allocated_bytes=size)
                            retained_outputs = set().union(*(set(v.get('output_units', [])) for k, v in state['configurations'].items()
                                                             if current_configuration(k, v)))
                            for unit, value in sorted(state.get('outputs', {}).copy().items(),
                                                      key=lambda pair: pair[1].get('last_use', now)):
                                report.check()
                                exhausted_before_output = report.exhausted
                                try:
                                    if unit in retained_outputs:
                                        raise Keep('current complete build output')
                                    if build_units.referenced(checkout, target, value, references):
                                        raise Keep('durable build consumer remains')
                                    if not value.get('last_use'):
                                        raise Keep('no successful complete output observation')
                                    if 'unclaimed_since' not in value:
                                        value['unclaimed_since'] = now
                                        state_dirty = True
                                    if (now - timestamp(value['last_use'], now) < limits['pressure_idle_seconds'] or
                                            not under_pressure() and now - timestamp(value['unclaimed_since'], now) < GRACE):
                                        raise Keep('complete build output grace period')
                                    build_units.validate(target, value)
                                    # Count each inode only once, including hard-linked
                                    # executable aliases, and charge no external links.
                                    size = output_allocation(target, value)
                                    if report.apply:
                                        # Recheck durable consumers fresh at the final locked boundary.
                                        with build_units.fresh_protected_paths():
                                            fresh_refs = build_units.protected_paths(checkout, common)
                                        if build_units.referenced(checkout, target, value, fresh_refs):
                                            raise Keep('new durable build consumer')
                                        size = retire_output_unit(store, target, unit, value, report)
                                        del state['outputs'][unit]
                                        state_dirty = True
                                        report.removed += 1
                                    report.bytes['reclaimed' if report.apply else 'eligible'] += size
                                    if allocation is not None:
                                        allocation['remaining_bytes'] -= size
                                    report.outcome(store='complete-build-output', unit=unit,
                                                   outcome='removed' if report.apply else 'eligible', allocated_bytes=size)
                                except (Keep, OSError, ValueError) as error:
                                    _reraise_if_budget_exhausted(error, report, exhausted_before_output)
                                    report.retain(str(error))
                        finally:
                            if report.apply and state_dirty:
                                atomic(path, state)
                except (Keep, OSError, ValueError, KeyError, TypeError, subprocess.SubprocessError) as error:
                    if report.exhausted > exhausted_before or (isinstance(error, Keep) and _budget_spent(report)):
                        if report.apply and visited_in_pass == 0 and report.removed == removed_before_target:
                            # Advance past a first target that exhausted the whole pass
                            # without deleting anything, so one oversized target cannot
                            # block later targets in the round.
                            sweep_due = sweep_due or (is_final and not swept)
                            atomic(cursor, dict(schema=1, last_target=[str(checkout), str(target)], sweep_due=sweep_due))
                            cursor_moved = True
                        _reraise_if_budget_exhausted(error, report, exhausted_before)
                    report.retain(str(error))
                visited_in_pass += 1
                sweep_due = sweep_due or (is_final and not swept)
                if report.apply:
                    atomic(cursor, dict(schema=1, last_target=[str(checkout), str(target)], sweep_due=sweep_due))
                    cursor_moved = True

        report.check()
        if not swept:
            swept = sweep_undeclared_targets(root, report, share=1.0)
            if swept:
                swept_any = True
        if report.apply:
            if swept and report.unfinished is None:
                cursor.unlink(missing_ok=True)
                cursor_moved = True
            elif not swept and not remaining and last is not None and not sweep_due:
                atomic(cursor, dict(schema=1, last_target=[str(path) for path in last], sweep_due=True))
                cursor_moved = True
    finally:
        for allocation in allocations.values():
            allocation['protected_or_unknown_over_budget_bytes'] = max(
                0, allocation['remaining_bytes'] - allocation['limit_bytes']
            )
        made_progress = (
            cursor_moved
            or report.removed > removed_start
            or sum(report.retired.values()) > retired_start
            or getattr(report, '_paced_progress', 0) > paced_start
            or swept_any
        )
        if report.apply and report.unfinished == 'budget' and not made_progress:
            report.unfinished = None


def sweep_undeclared_targets(root, report, share=1.0):
    """`retire_undeclared_targets` within `share` of the time the pass has
    left; whether it ran to its end."""
    deadline = report.deadline
    report.deadline = min(deadline, time.monotonic() + max(0.0, deadline - time.monotonic()) * share)
    exhausted = report.exhausted
    unfinished_before = report.unfinished
    try:
        completed = retire_undeclared_targets(root, report)
    except Keep as error:
        if report.exhausted == exhausted:
            raise
        completed = False
    finally:
        report.deadline = deadline
        if (share < 1.0 and report.unfinished == 'budget' and unfinished_before is None
                and time.monotonic() < deadline
                and (report.removal_cap is None or report.removed < report.removal_cap)):
            report.unfinished = None
    return completed and report.exhausted == exhausted


def checkouts(root, report):
    try:
        output = subprocess.check_output(['git', '-C', str(root), 'worktree', 'list', '--porcelain', '-z'],
                                         stderr=subprocess.DEVNULL)
    except (OSError, subprocess.SubprocessError):
        report.retain('unknown evidence: worktree inventory')
        return []
    return sorted({Path(os.fsdecode(field[9:])) for field in output.split(b'\0') if field.startswith(b'worktree ')})


#: Cargo writes this at the top of every target it builds in.
CARGO_TARGET_MARKER = '.rustc_info.json'
MAX_JOB_DEFINITIONS_BYTES = 64 * 1024 * 1024


def retire_undeclared_targets(root, report):
    """
    Retire Cargo targets not in any declared layout (e.g., 350-500 MB preflight targets and 0.5-0.8
    GB `.artifacts/fault-target`s) once build lease, Cargo profile locks, and checkout job
    definitions (for older revisions) are clear.
    Renames beside itself so budget-interrupted removals resume next pass, deleting in paced holds
    because drives ignore I/O priority and 1 GB bulk unlinks stall other writers.
    """
    report.check()
    inventory_failures = report.reasons['unknown evidence: worktree inventory']
    listed = checkouts(root, report)
    if report.reasons['unknown evidence: worktree inventory'] > inventory_failures:
        return False
    for checkout in listed:
        report.check()
        exhausted_before = report.exhausted
        try:
            if not checkout.is_dir():
                continue
            parents = [checkout / tree for tree, _ in SEEDDESK_TARGET_TREES]
            candidates = list(seeddesk_target_directories(checkout))
            parents += [directory for directory in candidates if directory.parent in parents]
            for directory in parents:
                finish_retired_targets(directory, report)
        except (Keep, OSError, ValueError) as error:
            _reraise_if_budget_exhausted(error, report, exhausted_before)
            report.retain(str(error))
            continue
        for candidate in candidates:
            report.check()
            exhausted_before = report.exhausted
            try:
                if (os.path.isfile(candidate / CARGO_TARGET_MARKER)
                        and undeclared_target(checkout, candidate)):
                    retire_undeclared_target(checkout, candidate, report)
            except (Keep, OSError, ValueError) as error:
                _reraise_if_budget_exhausted(error, report, exhausted_before)
                report.retain(str(error))
    return True


def retire_undeclared_target(checkout, target, report):
    relative = target.relative_to(checkout).as_posix()
    try:
        definitions = read_bytes(checkout / 'TestJobDefinitions.json', MAX_JOB_DEFINITIONS_BYTES)
    except FileNotFoundError:
        definitions = b''
    if relative.encode() in definitions:
        report.retain_tree('a job of its checkout builds there', target)
        return
    info = owned(target, directory=True)
    if not report.apply:
        size = tree_bytes(target, report)
        report.bytes['eligible'] += size
        report.reasons['eligible undeclared build targets'] += 1
        report.outcome(store='undeclared target', unit=relative, outcome='eligible', allocated_bytes=size)
        return
    nonce = secrets.token_hex(16)
    with ExitStack() as locks:
        locks.enter_context(exclusive(lock_path(checkout, target), LockPurpose.ACCEPTANCE_BUILD_LANE_CLEANUP,
                                      create=True))
        for profile in ('debug', 'release'):
            if (target / profile).exists():
                fd = os.open(target / profile / '.cargo-lock', os.O_RDWR | os.O_NOFOLLOW)
                locks.callback(os.close, fd)
                if not locks.enter_context(held_flock(fd, LockMode.EXCLUSIVE, blocking=False,
                                                      purpose=LockPurpose.ACCEPTANCE_BUILD_LANE_CLEANUP)):
                    raise Keep('busy lock: Cargo profile')
        with directory_fd(target.parent) as parent:
            named = os.stat(target.name, dir_fd=parent, follow_symlinks=False)
            if (named.st_dev, named.st_ino) != (info.st_dev, info.st_ino):
                raise Keep('build target changed before its retirement')
            # The record names the renamed tree's identity, so a later pass
            # finishes exactly it.
            atomic(target.parent / f'.seeddesk-retired-{nonce}.json',
                   dict(schema=1, inode=[info.st_dev, info.st_ino], target=relative))
            intent = report.intent('undeclared target', relative, info)
            os.rename(target.name, f'.seeddesk-retired-{nonce}', src_dir_fd=parent, dst_dir_fd=parent)
            _note_paced_progress(report)
    # No build reaches the renamed tree, so none waits for its removal.
    size = remove_paced(target.parent / f'.seeddesk-retired-{nonce}', report,
                        expected=[info.st_dev, info.st_ino])
    (target.parent / f'.seeddesk-retired-{nonce}.json').unlink()
    report.finish(intent, size)
    report.removed += 1
    report.bytes['reclaimed'] += size
    report.outcome(store='undeclared target', unit=relative, outcome='removed', allocated_bytes=size)


def finish_retired_targets(directory, report):
    try:
        names = sorted(os.listdir(directory))
    except (FileNotFoundError, NotADirectoryError):
        return
    for name in names:
        report.check()
        if not name.endswith('.json') or not RETIRED_TARGET.fullmatch(name[:-len('.json')]):
            continue
        record_path, payload = directory / name, directory / name[:-len('.json')]
        record = recorded(record_path, None)
        if (not isinstance(record, dict) or set(record) != {'schema', 'inode', 'target'}
                or record['schema'] != 1):
            report.retain('unknown evidence: retired build target record')
            continue
        if not os.path.lexists(payload):
            # Interrupted before the rename or after the removal; neither
            # claims bytes it cannot confirm.
            if report.apply:
                record_path.unlink()
                _note_paced_progress(report)
            continue
        info = owned(payload, directory=True)
        if record['inode'] != [info.st_dev, info.st_ino]:
            report.retain('retired build target identity changed')
            continue
        if not report.apply:
            report.bytes['eligible'] += tree_bytes(payload, report)
            continue
        intent = report.intent('undeclared target', record['target'], info)
        size = remove_paced(payload, report, expected=record['inode'])
        record_path.unlink()
        report.finish(intent, size)
        report.removed += 1
        report.bytes['reclaimed'] += size


def pinned_tree_entries(path, report, expected=None):
    """Yield postorder `(parent_fd, name, stat)` over verified no-follow directories, keeping each
    parent fd open through child removal even if an ancestor is renamed; closing the iterator closes
    all open frames.
    """
    def identity(info):
        return info.st_dev, info.st_ino, stat.S_IFMT(info.st_mode)

    def open_frame(parent, name, info):
        descriptor = os.open(name, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | os.O_CLOEXEC,
                             dir_fd=parent)
        try:
            if identity(os.fstat(descriptor)) != identity(info):
                raise Keep('cleanup directory changed while opening it')
            return parent, name, info, descriptor, os.scandir(descriptor)
        except BaseException:
            os.close(descriptor)
            raise

    path = Path(path)
    with directory_fd(path.parent) as anchor:
        info = os.stat(path.name, dir_fd=anchor, follow_symlinks=False)
        if expected is not None and list(identity(info)[:2]) != list(expected):
            raise Keep('cleanup tree changed before removal')
        report.check()
        if not stat.S_ISDIR(info.st_mode):
            yield anchor, path.name, info
            return
        stack = [open_frame(anchor, path.name, info)]
        try:
            while stack:
                report.check()
                parent, name, info, descriptor, listing = stack[-1]
                entry = next(listing, None)
                if entry is None:
                    named = os.stat(name, dir_fd=parent, follow_symlinks=False)
                    if identity(named) != identity(info):
                        raise Keep('cleanup directory changed before removal')
                    yield parent, name, info
                    listing.close()
                    os.close(descriptor)
                    stack.pop()
                else:
                    child = os.stat(entry.name, dir_fd=descriptor, follow_symlinks=False)
                    if stat.S_ISDIR(child.st_mode):
                        stack.append(open_frame(descriptor, entry.name, child))
                    else:
                        yield descriptor, entry.name, child
        finally:
            for _, _, _, descriptor, listing in reversed(stack):
                listing.close()
                os.close(descriptor)


def tree_bytes(path, report):
    """The allocated bytes removing the tree at `path` would free: those of
    the files no other link keeps."""
    size = 0
    with closing(pinned_tree_entries(path, report)) as entries:
        for _, _, info in entries:
            if stat.S_ISREG(info.st_mode) and info.st_nlink == 1:
                size += info.st_blocks * 512
    return size


def remove_paced(path, report, expected=None):
    """Delete `path` (removing symlinks without following them) and return freed allocated bytes;
    deletes in `DELETION_HOLD` bursts with equal rests so budgets can pause mid-tree for the next
    pass.
    """
    size = 0
    hold = time.monotonic()
    with closing(pinned_tree_entries(path, report, expected)) as entries:
        for parent, name, info in entries:
            if stat.S_ISDIR(info.st_mode):
                os.rmdir(name, dir_fd=parent)
            else:
                os.unlink(name, dir_fd=parent)
            _note_paced_progress(report)
            if stat.S_ISREG(info.st_mode) and info.st_nlink == 1:
                size += info.st_blocks * 512
            held = time.monotonic() - hold
            if held >= DELETION_HOLD:
                # sleep: exempt pacing, not a wait: the drives ignore I/O priority and announce nothing, so a removal rests as long as each hold took
                time.sleep(held)
                report.check()
                hold = time.monotonic()
    return size


def target_deps(root, common, report):
    """Collect Cargo `deps` directories across Git checkouts and registered targets without locks or
    identity checks: over-reading only retains extra objects, and missing paths have no links to
    protect.
    """
    targets = set()
    for checkout in checkouts(root, report):
        report.check()
        try:
            if not checkout.is_dir():
                continue
            targets.update([checkout / 'target', checkout / '.artifacts/fault-target'])
            # Undeclared targets too, until they are removed.
            targets.update(seeddesk_target_directories(checkout))
            for pattern in (f'{APPS_DIRECTORY}/*/target', 'crates/apps/*/target', '.artifacts/shared-app-tests/*',
                            '.artifacts/app-shared-tests/*'):
                targets.update(checkout.glob(pattern))
        except OSError:
            report.retain('unreadable build target')
    registry = common / 'seeddesk/compiler-cache/build-targets'
    try:
        with os.scandir(registry) as registrations:
            for registration in registrations:
                report.check()
                if not RECORD.fullmatch(registration.name):
                    continue
                try:
                    value = recorded(Path(registration.path), None)
                except (OSError, Keep):
                    value = None
                if isinstance(value, dict) and isinstance(value.get('target'), str):
                    targets.add(Path(value['target']))
                else:
                    report.retain('unknown evidence: target registration')
    except FileNotFoundError:
        pass
    except OSError:
        report.retain('unknown evidence: target registrations')
    seen = set()
    for target in sorted(targets):
        for profile in ('debug', 'release', '*/debug', '*/release'):
            try:
                found = list(target.glob(profile + '/deps')) + list(target.glob(profile + '/build/*/*/out'))
            except OSError:
                report.retain('unreadable build target')
                continue
            for directory in found:
                if directory not in seen:
                    seen.add(directory)
                    yield directory


def read_record(directory, name, maximum=MAX_RECORD_BYTES):
    """Read a JSON record under `directory` fd, or None; treats power-cut empty/truncated files and
    anything other than an owned, singly-linked regular file as missing.
    """
    try:
        fd = os.open(name, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK | os.O_CLOEXEC, dir_fd=directory)
    except OSError:
        return None
    try:
        info = os.fstat(fd)
        if (not stat.S_ISREG(info.st_mode) or info.st_uid != os.geteuid() or info.st_nlink != 1
                or info.st_size > maximum):
            return None
        data = bytearray()
        while chunk := os.read(fd, max(4096, info.st_size + 1 - len(data))):
            data.extend(chunk)
            if len(data) > maximum:
                return None
        return json.loads(data)
    except (OSError, ValueError, RecursionError):
        return None
    finally:
        os.close(fd)


def gc_document(path, report):
    """Load a collector JSON document, falling back to `{}` on read errors; starting over only
    restarts grace periods, which retains more.
    """
    try:
        value = recorded(path, {}, MAX_GC_DOCUMENT_BYTES)
    except (Keep, OSError):
        value = None
    if not isinstance(value, dict):
        report.retain('unknown evidence: ' + path.name)
        return {}
    return value


class ObjectCollection:
    """One pass over the shared compiler store: streams inventories under the pass time budget
    without waiting for builds, taking the exclusive reference lock only for short batches after
    re-reading records written since the survey.
    """

    def __init__(self, cache, report, listed_at=None):
        from compiler_cache import HEX, object_path
        self.cache = cache
        self.report = report
        # When the pass's view of the workspaces was listed, on the store's
        # machine, if it sees only the workspaces listed then.
        self.listed_at = listed_at
        self.hex = HEX
        self.object_path = object_path
        # Every record name as last read, by inode: an atomic rewrite always
        # makes a new inode, so a different one is a record written since.
        self.references = {}
        self.units = {}
        self.linked = set()
        self.retained = set()
        # Objects only records this pass retires for the record bound named:
        # why nothing names them any more is known, so no grace keeps them.
        self.released = set()
        self.allocations = {}

    @contextmanager
    def exclusive(self):
        try:
            with exclusive(self.cache / REFERENCE_LOCK, LockPurpose.DEPENDENCY_COMPILATION,
                           create=True, wait=REFERENCE_LOCK_WAIT):
                yield
        except Keep as error:
            if str(error).startswith('busy lock'):
                self.report.unfinished = 'busy'
            raise

    def stored_object(self, consumer):
        """The object a consumer path links in this store, or None.

        An unreadable consumer is unknown, never absent.
        """
        try:
            target = Path(os.readlink(consumer))
        except (FileNotFoundError, NotADirectoryError):
            return None
        except OSError as error:
            if error.errno == errno.EINVAL:
                return None
            raise Keep('unknown evidence: unreadable compiler object consumer') from None
        if self.hex.fullmatch(target.name) and target == self.object_path(self.cache, target.name):
            return target.name
        return None

    def reference(self, directory, name):
        value = read_record(directory, name)
        if value is None:
            self.report.retain('unreadable compiler object reference')
            return None
        if (not isinstance(value, dict) or set(value) != {'schema', 'path', 'object'} or value['schema'] != 1
                or not isinstance(value['path'], str) or not isinstance(value['object'], str)
                or not self.hex.fullmatch(value['object'])):
            self.report.retain('unknown evidence: compiler object reference')
            return None
        return value

    def recorded_since_listing(self, info):
        """Check if a reference was written after `listed_at` (minus `LISTING_CLOCK_MARGIN` for
        coarser file mtime clocks), meaning its consumer may live in a newer workspace invisible to
        this pass.
        """
        return self.listed_at is not None and info.st_mtime >= self.listed_at - LISTING_CLOCK_MARGIN

    def survey_references(self):
        path = self.cache / 'references'
        if not path.exists():
            return
        with directory_fd(path) as directory, os.scandir(directory) as listing:
            stale = []
            for entry in listing:
                self.report.check()
                if not RECORD.fullmatch(entry.name):
                    self.report.retain('unknown reference filename')
                    continue
                inode = self.references[entry.name] = entry.inode()
                value = self.reference(directory, entry.name)
                if value is None:
                    continue
                try:
                    linked = self.stored_object(value['path'])
                except Keep as error:
                    self.report.retain(str(error))
                    self.linked.add(value['object'])
                    continue
                if linked is not None:
                    # A record naming another object than its consumer links
                    # waits for that consumer's next build to rewrite it.
                    self.linked.add(linked)
                    continue
                if self.listed_at is not None and self.recorded_since_listing(entry.stat(follow_symlinks=False)):
                    self.report.retain('reference recorded since the workspaces were listed')
                    self.linked.add(value['object'])
                    continue
                stale.append((entry.name, inode, value['path']))
                if len(stale) >= RETIREMENT_BATCH:
                    self.retire_references(directory, stale)
                    stale = []
            self.retire_references(directory, stale)

    def retire_references(self, directory, stale):
        """A reference whose consumer no longer links any stored object
        protects nothing; most consumers were deleted with their worktree."""
        if not stale:
            return
        if not self.report.apply:
            self.report.reasons['eligible stale reference'] += len(stale)
            return
        with self.exclusive():
            for name, inode, consumer in stale:
                self.report.check()
                try:
                    info = os.stat(name, dir_fd=directory, follow_symlinks=False)
                except FileNotFoundError:
                    continue
                # Under the lock no build is between a reference and its link:
                # one rewritten since it was read, or a consumer linked again,
                # stays.
                if info.st_ino != inode or self.recorded_since_listing(info):
                    continue
                try:
                    if self.stored_object(consumer) is not None:
                        continue
                except Keep as error:
                    self.report.retain(str(error))
                    continue
                os.unlink(name, dir_fd=directory)
                self.references.pop(name, None)
                self.report.retired['stale references'] += 1
                self.report.bytes['reclaimed'] += info.st_blocks * 512

    def survey_links(self, root, common):
        """Links into the store that no reference describes: aliases made before
        reference records existed. Every link found today has one; reading the
        targets' `deps` takes no lock and refuses nothing."""
        for directory in target_deps(root, common, self.report):
            self.report.check()
            try:
                listing = os.scandir(directory)
            except (FileNotFoundError, NotADirectoryError):
                continue
            except OSError:
                self.report.retain('unreadable build target')
                continue
            with listing:
                for entry in listing:
                    self.report.check()
                    try:
                        if entry.is_symlink() and (linked := self.stored_object(entry.path)) is not None:
                            self.linked.add(linked)
                    except (Keep, OSError):
                        self.report.retain('unreadable build target')

    def unit_objects(self, value):
        objects = value.get('objects') if isinstance(value, dict) else None
        if (not isinstance(value, dict) or type(value.get('schema')) is not int or value['schema'] != 1
                or not isinstance(objects, dict)
                or not all(isinstance(c, str) and self.hex.fullmatch(c) for c in objects.values())):
            return None
        return set(objects.values())

    def survey_units(self, now, idle, legacy, limit):
        """Retain compilation records that are linked or recently used within `limit` bytes and
        retire idle/excess ones; records without actual-use time age from first observation here
        (never mtime). Returns `(first_observations, unlinked_kept_bytes)`.
        """
        path = self.cache / 'units'
        if not path.exists():
            return {}, 0
        observed = {}
        linked_records = []
        recent = []
        retiring = []
        with directory_fd(path) as directory, os.scandir(directory) as listing:
            for entry in listing:
                self.report.check()
                if not RECORD.fullmatch(entry.name):
                    self.report.retain('unknown compilation filename')
                    continue
                inode = self.units[entry.name] = entry.inode()
                value = read_record(directory, entry.name)
                if value is None:
                    self.report.retain('unreadable compilation record')
                    continue
                objects = self.unit_objects(value)
                if objects is None:
                    self.report.retain('unknown evidence: compilation record')
                    continue
                if 'last_use' in value:
                    try:
                        last_use = timestamp(value['last_use'], now)
                    except Keep as error:
                        self.report.retain(str(error))
                        self.retained.update(objects)
                        continue
                else:
                    last_use = observed[entry.name] = legacy.get(entry.name, now)
                    try:
                        timestamp(last_use, now)
                    except Keep:
                        last_use = observed[entry.name] = now
                if self.linked.intersection(objects):
                    linked_records.append(objects)
                elif now - last_use < idle:
                    recent.append((last_use, entry.name, inode, objects))
                else:
                    retiring.append((entry.name, inode, 'idle compilation record', 'idle compilation records'))
            kept, beyond = self.bound_records(linked_records, recent, limit)
            retiring.extend((name, inode, 'compilation record beyond the record bound',
                             'compilation records beyond the record bound') for name, inode in beyond)
            if self.report.apply:
                # Every first observation is kept before anything is retired.
                atomic(self.cache / 'gc-legacy-units.json', observed)
            for name, inode, kind, kinds in retiring:
                self.report.check()
                if not self.report.apply:
                    self.report.reasons['eligible ' + kind] += 1
                    continue
                try:
                    info = os.stat(name, dir_fd=directory, follow_symlinks=False)
                except FileNotFoundError:
                    observed.pop(name, None)
                    continue
                # A restore that just used it rewrote it as a new inode.
                if info.st_ino != inode:
                    continue
                os.unlink(name, dir_fd=directory)
                self.units.pop(name, None)
                observed.pop(name, None)
                self.report.retired[kinds] += 1
                self.report.bytes['reclaimed'] += info.st_blocks * 512
        return observed, kept

    def allocation(self, name):
        if name not in self.allocations:
            try:
                info = self.object_path(self.cache, name).lstat()
                self.allocations[name] = info.st_blocks * 512 if info.st_nlink == 1 else 0
            except FileNotFoundError:
                self.allocations[name] = 0
        return self.allocations[name]

    def bound_records(self, linked_records, recent, limit):
        """
        Keep linked records first (counting their unlinked objects against `limit`), then
        newest-used records that fit, moving objects unique to evicted records into `released`.
        A 1-day TTL alone kept 215 GiB of unlinked objects (90% never restored after publication)
        faster than time expiry could clear.
        """
        counted = set(self.linked)
        kept = 0
        for objects in linked_records:
            self.report.check()
            kept += sum(self.allocation(name) for name in objects - counted)
            counted |= objects
            self.retained.update(objects)
        beyond = []
        dropped = set()
        full = False
        for _last_use, name, inode, objects in sorted(recent, key=lambda row: (-row[0], row[1])):
            self.report.check()
            size = sum(self.allocation(other) for other in objects - counted)
            if size and (full or kept + size > limit):
                full = True
                beyond.append((name, inode))
                dropped |= objects
                continue
            kept += size
            counted |= objects
            self.retained.update(objects)
        self.released = dropped - self.retained - self.linked
        return kept, beyond

    def survey_candidates(self):
        """Retire input sets (`compiler_cache.remember`) whose compilation record is already gone,
        since they can only ever miss, and remove any recipe directory left empty.
        """
        path = self.cache / 'inputs'
        if not path.exists():
            return
        for recipe in entries(path):
            self.report.check()
            if not self.hex.fullmatch(recipe.name) or not recipe.is_dir() or recipe.is_symlink():
                self.report.retain('unknown evidence: compiler input set')
                continue
            remaining = 0
            for candidate in entries(recipe):
                if not RECORD.fullmatch(candidate.name) or candidate.is_symlink():
                    self.report.retain('unknown evidence: compiler input set')
                    remaining += 1
                    continue
                if (self.cache / 'units' / candidate.name).exists():
                    remaining += 1
                    continue
                if not self.report.apply:
                    self.report.reasons['eligible input set of a retired record'] += 1
                    remaining += 1
                    continue
                candidate.unlink(missing_ok=True)
                self.report.retired['input sets of retired records'] += 1
            if not remaining and self.report.apply:
                with suppress(OSError):
                    recipe.rmdir()

    def published_since(self):
        """Objects named by a reference or compilation record written since it
        was read; under the exclusive reference lock this is every one."""
        named = set()
        for kind, snapshot in (('references', self.references), ('units', self.units)):
            path = self.cache / kind
            if not path.exists():
                continue
            with directory_fd(path) as directory, os.scandir(directory) as listing:
                for entry in listing:
                    if not RECORD.fullmatch(entry.name) or snapshot.get(entry.name) == entry.inode():
                        continue
                    if kind == 'references':
                        value = self.reference(directory, entry.name)
                        objects = {value['object']} if value is not None else set()
                    else:
                        objects = self.unit_objects(read_record(directory, entry.name)) or set()
                    named.update(objects)
                    snapshot[entry.name] = entry.inode()
        return named

    def survey_objects(self, now, pressure, unclaimed, budget):
        """Collect unreferenced objects past grace ordered largest-first under disk pressure and
        longest-unclaimed-first otherwise, so pressure passes reclaim large objects before spending
        their budget on small or empty files.
        """
        path = self.cache / 'objects'
        observed = {}
        candidates = []
        if not path.exists():
            return observed, candidates
        with directory_fd(path) as objects, os.scandir(objects) as buckets:
            for bucket in buckets:
                if not re.fullmatch('[0-9a-f]{2}', bucket.name) or not bucket.is_dir(follow_symlinks=False):
                    continue
                with directory_fd(path / bucket.name) as directory, os.scandir(directory) as listing:
                    for entry in listing:
                        self.report.check()
                        info = entry.stat(follow_symlinks=False)
                        if (not self.hex.fullmatch(entry.name) or entry.name[:2] != bucket.name
                                or not stat.S_ISREG(info.st_mode) or info.st_uid != os.geteuid()
                                or stat.S_IMODE(info.st_mode) != 0o444):
                            self.report.retain('unknown evidence', info)
                            continue
                        allocation = info.st_blocks * 512 if info.st_nlink == 1 else 0
                        budget['object_count'] += 1
                        budget['object_bytes'] += allocation
                        if entry.name in self.linked or entry.name in self.retained:
                            self.report.retain('durable reference', info)
                            continue
                        since = unclaimed.get(entry.name, now)
                        try:
                            timestamp(since, now)
                        except Keep:
                            since = now
                        observed[entry.name] = since
                        budget['unreferenced_objects'] += 1
                        budget['unreferenced_bytes'] += allocation
                        if not pressure and now - since < UNREFERENCED_GRACE and entry.name not in self.released:
                            self.report.retain('unreferenced grace period', info)
                            continue
                        candidates.append((entry.name, info, since, allocation))
        if pressure:
            candidates.sort(key=lambda candidate: (-candidate[3], candidate[0]))
        else:
            candidates.sort(key=lambda candidate: (candidate[2], -candidate[3], candidate[0]))
        return observed, [(name, info) for name, info, _since, _allocation in candidates]

    def delete(self, candidates, unclaimed):
        """Delete `candidates` in `DELETION_HOLD` batches under the exclusive reference lock,
        accumulating protection from incremental reference/unit reads across holds and verifying
        each surveyed inode without re-reading/hashing bytes (which previously read up to 4.5 GiB
        objects in full).
        """
        published = set()
        pending = iter(candidates)
        following = next(pending, None)
        while following is not None:
            self.report.check()
            with self.exclusive():
                acquired = time.monotonic()
                published.update(self.published_since())
                replayable = self.cache / 'replayable'
                implementations = [path for path in (entries(replayable) if replayable.exists() else [])
                                   if self.hex.fullmatch(path.name)]
                removing = time.monotonic()
                while True:
                    self.remove(*following, published, implementations, unclaimed)
                    following = next(pending, None)
                    if following is None or time.monotonic() - removing >= DELETION_HOLD:
                        break
                held = time.monotonic() - acquired
            if following is not None:
                # A build waiting to publish a link takes the lock first.
                # sleep: exempt flock announces no waiter, so the lock is left free for as long as the hold kept it rather than retaken at once
                time.sleep(held)

    def remove(self, name, info, published, implementations, unclaimed):
        path = self.object_path(self.cache, name)
        if name in published:
            self.report.retain('reference published during collection', info)
            unclaimed.pop(name, None)
            return
        try:
            current = path.lstat()
        except FileNotFoundError:
            unclaimed.pop(name, None)
            return
        if signature(current) != signature(info):
            self.report.retain('compiler object changed', info)
            return
        intent = self.report.intent('compiler', name, info)
        path.unlink()
        allocation = info.st_blocks * 512 if info.st_nlink == 1 else 0
        self.report.finish(intent, allocation)
        for implementation in implementations:
            marker = implementation / name
            if marker.exists() and owned(marker).st_size == 0:
                marker.unlink()
        unclaimed.pop(name, None)
        self.report.removed += 1
        self.report.bytes['reclaimed'] += allocation
        self.report.outcome(store='compiler', unit=name, outcome='removed')

    def survey_locks(self, now, grace=LEGACY_LOCK_GRACE):
        """Retire legacy per-key 64-hex lock files in locks/ while keeping the
        fixed 256 striped bucket locks and any actively held lock untouched."""
        path = self.cache / 'locks'
        if not path.exists():
            return
        with directory_fd(path) as directory, os.scandir(directory) as listing:
            for entry in listing:
                self.report.check()
                if STRIPED_LOCK.fullmatch(entry.name) or not self.hex.fullmatch(entry.name):
                    continue
                try:
                    info = entry.stat(follow_symlinks=False)
                except FileNotFoundError:
                    continue
                if not stat.S_ISREG(info.st_mode) or info.st_uid != os.geteuid():
                    continue
                if now - info.st_mtime < grace:
                    continue
                if not self.report.apply:
                    self.report.reasons['eligible legacy compiler lock file'] += 1
                    continue
                fd = None
                try:
                    fd = os.open(entry.name, os.O_RDWR | os.O_NOFOLLOW | os.O_CLOEXEC, dir_fd=directory)
                    if not acquire_flock(fd, LockMode.EXCLUSIVE, blocking=False,
                                         purpose=LockPurpose.DEPENDENCY_COMPILATION):
                        continue
                    try:
                        current = os.fstat(fd)
                        if current.st_ino != info.st_ino or current.st_dev != info.st_dev:
                            continue
                        os.unlink(entry.name, dir_fd=directory)
                        self.report.retired['legacy compiler lock files'] += 1
                        self.report.bytes['reclaimed'] += info.st_blocks * 512
                    finally:
                        with suppress(OSError):
                            release_flock(fd)
                except OSError:
                    continue
                finally:
                    if fd is not None:
                        os.close(fd)


def collect_objects(root, common, report, *, cache=None, listed_at=None):
    """Run an objects pass over the checkout's or a server's (`cache`) compiler store; server stores
    have reference records for every link so legacy target `deps` scans are skipped, and `listed_at`
    protects references recorded since that workspace snapshot.
    """
    from cache_budget import free_space, policy
    cache = common / 'seeddesk/compiler-cache' if cache is None else cache
    if not cache.exists():
        return
    owned(cache, directory=True)
    # Compiling recreates any object, so only the pass's time bounds it.
    report.removal_cap = None
    limits = policy(cache)
    budget = dict(scope='shared_compiler_store', **free_space(cache, limits), object_count=0, object_bytes=0,
                  unreferenced_objects=0, unreferenced_bytes=0, record_limit_bytes=limits['record_bytes'])
    report.budgets.append(budget)
    pressure = budget['under_pressure']
    now = time.time()
    collection = ObjectCollection(cache, report, listed_at)
    collection.survey_references()
    if common is not None:
        collection.survey_links(root, common)
    _observed, budget['record_bytes'] = collection.survey_units(
        now, limits['pressure_idle_seconds'] if pressure else GRACE,
        gc_document(cache / 'gc-legacy-units.json', report), limits['record_bytes'])
    collection.survey_candidates()
    collection.survey_locks(now)
    unclaimed, candidates = collection.survey_objects(now, pressure,
                                                      gc_document(cache / 'gc-unclaimed.json', report), budget)
    if not report.apply:
        for name, info in candidates:
            report.bytes['eligible'] += info.st_blocks * 512 if info.st_nlink == 1 else 0
            report.outcome(store='compiler', unit=name, outcome='eligible')
        return
    atomic(cache / 'gc-unclaimed.json', unclaimed)
    if candidates:
        try:
            collection.delete(candidates, unclaimed)
        finally:
            atomic(cache / 'gc-unclaimed.json', unclaimed)
