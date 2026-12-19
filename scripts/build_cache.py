#!/usr/bin/env python3
"""Observe actual Cargo use, the evidence by which whole, superseded compiler
cache units are retired (`scripts/cache_collectors.py`).

Manifests are advisory retention evidence, never gate or proof authority.
Only complete successful observations replace a configuration's inventory.
"""
from contextlib import contextmanager, ExitStack
import errno
import hashlib
import json
import math
import os
from pathlib import Path
import re
import stat
import subprocess
import sys
import time

from app_location import APPS_DIRECTORY
from cache_maintenance import GRACE, MISSING, atomic, document, entries, exclusive, git_path, recorded
from diagnostic_lifetime import Keep, owned, signature
from lock_context import LockMode, LockPurpose, acquire_flock, held_flock, published_holder

STORE = '.seeddesk-build-use'
INC = re.compile(r'[A-Za-z_][A-Za-z_0-9]*-[a-z0-9]+\Z')
SESSION = re.compile(r's-[a-z0-9-]+(?:\.lock)?\Z')
MAX_RECORDS = 20000
# Held shared while one consumer reference and its link into the shared
# compiler store are published, and exclusively by the objects collector
# while it reads again what was published since it looked and deletes what
# nothing names. No build holds it for longer than one such publication.
REFERENCE_LOCK = 'references.lock'


def timestamp(value, now):
    if type(value) not in (int, float) or not math.isfinite(value) or value <= 0 or value > now:
        raise Keep('unknown evidence: invalid actual-use time')
    return value


def digest(value):
    return hashlib.sha256(json.dumps(value, sort_keys=True).encode()).hexdigest()


def target_kind(root, target):
    """The wrapper's declared layouts, never a caller-selected source tree.

    Every Cargo target SeedDesk keeps where `seeddesk_target` says is one of
    these, because `observe` refuses to build any other there, so a Cargo
    target there that none of these describes is one nothing writes any more,
    which the targets collector removes whole
    (`cache_collectors.retire_undeclared_targets`). That is how the fault
    targets the release builder compiled in below `.artifacts/fault-target`,
    before the checked builds took the fault executables over
    (`scripts/runtime_components.py fault`), and the controller's preflight
    target went: a layout nothing builds in any more leaves this list.
    """
    relative = target.relative_to(root).as_posix()
    if (relative in {'target', '.artifacts/fault-target', 'target/seeddesk-app-shared-target',
                     'target/maintenance-controller/cargo'}
            or re.fullmatch(r'target/seeddesk-app-targets/[a-z0-9-]+', relative)
            # Hand-run app goals and their separate production-profile
            # performance builds (`scripts/app.mk`).
            or re.fullmatch(r'target/seeddesk-app-(?:diagnostics|performance)/[a-z0-9-]+', relative)
            # `scripts/release-builds.py --component`: each runtime component's
            # own production target.
            or re.fullmatch(r'target/seeddesk-component-targets/(?:root|desktop|renderer|mutator|merge-manager)', relative)
            # `scripts/test_job_rust.py` and the Clippy jobs: the root
            # workspace's checked compilations in `root` and the `root-<name>`
            # targets that keep its test builds and Clippy jobs apart, each
            # app's Clippy and doctests in `app-<id>` and its test build in
            # `test-app-<id>`, and each shared crate's, in every app graph, in
            # `shared-<crate>`.
            or re.fullmatch(r'target/seeddesk-checked-tests/'
                            r'(?:root(?:-[a-z0-9-]+)?|app-[a-z0-9-]+|test-app-[a-z0-9-]+|shared-[a-z0-9-]+)',
                            relative)
            or re.fullmatch(re.escape(APPS_DIRECTORY) + r'/[a-z0-9-]+/target', relative)
            or re.fullmatch(r'crates/apps/[a-z0-9-]+/target', relative)
            or re.fullmatch(r'\.artifacts/(?:shared-app-tests|app-shared-tests)/[a-zA-Z0-9_-]+', relative)):
        return relative
    raise Keep('unknown evidence: undeclared build target')


#: Where SeedDesk keeps Cargo targets of its own in a checkout: each tree
#: directly below one of these directories whose name starts with its
#: prefix, and each directory directly below such a tree.
SEEDDESK_TARGET_TREES = (('target', 'seeddesk-'), ('.artifacts/fault-target', '.seeddesk-'))
#: What `cache_collectors.retire_undeclared_targets` renames a target it
#: removes to, beside it, until the removal is complete.
RETIRED_TARGET = re.compile(r'\.seeddesk-retired-([0-9a-f]{32})\Z')


def seeddesk_target(root, target):
    """Whether `target` is where SeedDesk keeps Cargo targets of its own, so
    that a Cargo target there must be one `target_kind` declares."""
    parts = target.relative_to(root).parts
    for tree, prefix in SEEDDESK_TARGET_TREES:
        base = Path(tree).parts
        rest = parts[len(base):]
        if parts[:len(base)] == base and 1 <= len(rest) <= 2 and rest[0].startswith(prefix):
            return True
    return False


def undeclared_target(root, target):
    """Whether `target` is where SeedDesk keeps Cargo targets of its own and
    no declared layout describes it."""
    try:
        if seeddesk_target(root, target):
            target_kind(root, target)
    except Keep:
        return True
    except ValueError:
        # Not below the checkout at all.
        pass
    return False


def seeddesk_target_directories(root):
    """Every directory below `root` where `seeddesk_target` holds, without
    following links. A missing tree has none."""
    def directories(path):
        try:
            with os.scandir(path) as listing:
                found = sorted(entry.name for entry in listing if entry.is_dir(follow_symlinks=False)
                               and not RETIRED_TARGET.fullmatch(entry.name))
        except (FileNotFoundError, NotADirectoryError):
            return []
        return [path / name for name in found]
    for tree, prefix in SEEDDESK_TARGET_TREES:
        for top in directories(root / tree):
            if top.name.startswith(prefix):
                yield top
                yield from directories(top)


#: Where `scripts/checked_test_reuse.py` keeps a checkout's relocatable link
#: (its `ALIAS_DIRECTORY`): a link named `r` repeated, back to the checkout.
RELOCATABLE_DIRECTORY = 'target/seeddesk-checked-tests/.relocatable'


def checkout_names(root, target):
    """`(root, target)` by the checkout's own name, and the name Cargo was
    given for the checkout, which every path it reports starts with.

    A checked test build hands Cargo the checkout through its relocatable
    link (`scripts/cargo.sh --relocatable-root`). The target is registered,
    and its use recorded, by the checkout's own name: walked to through the
    link, every owned-directory check refused it, so no checked test target
    compiled that way had a use manifest and the collector retired nothing
    in them; they kept ~26 GiB of the compiler store's objects
    linked. Anything else is returned as it is, with no link.
    """
    if not root.is_symlink():
        return root, target, None
    checkout = root.parent.parent.parent.parent
    named, linked = os.stat(checkout), os.stat(root)
    if (root.parent != checkout / RELOCATABLE_DIRECTORY or not re.fullmatch(r'r+', root.name)
            or (named.st_dev, named.st_ino) != (linked.st_dev, linked.st_ino)):
        raise Keep('unknown evidence: not this checkout\'s relocatable link')
    return checkout, checkout / target.relative_to(root), root


def by_checkout_name(path, link, checkout):
    """`path`, which Cargo reported through `link`, by the checkout's own name."""
    if link is not None and (path == os.fspath(link) or path.startswith(os.fspath(link) + '/')):
        return os.fspath(checkout) + path[len(os.fspath(link)):]
    return path


def lock_path(root, target):
    return root / '.artifacts/app-cargo-locks' / (hashlib.sha256(os.fsencode(target.resolve())).hexdigest() + '.lock')


@contextmanager
def target_use(root, target, *, exclusive_lease=False):
    """Reuse an inherited lease; checked builds own it exclusively.

    The lease extends past Cargo compilation through tests and observation.
    Its descriptor is inherited by descendants, including after interruption.
    """
    path = lock_path(root, target)
    inherited = os.environ.get('SEEDDESK_TARGET_LEASE_FD')
    if inherited:
        fd = int(inherited)
        info, named = os.fstat(fd), path.stat()
        if (info.st_dev, info.st_ino) != (named.st_dev, named.st_ino):
            raise Keep('target lease identity mismatch')
        yield fd
        return
    path.parent.mkdir(parents=True, exist_ok=True)
    fd = os.open(path, os.O_CREAT | os.O_RDWR | os.O_NOFOLLOW, 0o600)
    try:
        mode = LockMode.EXCLUSIVE if exclusive_lease else LockMode.SHARED
        acquire_flock(fd, mode, blocking=True, purpose=LockPurpose.ACCEPTANCE_BUILD_LANE)
        with published_holder(path, LockPurpose.ACCEPTANCE_BUILD_LANE, mode):
            yield fd
    finally:
        # Never unlock the shared open-file description while an inherited
        # child might still own it. Close only this process's descriptor.
        os.close(fd)


@contextmanager
def forwarded_target_use(root, target):
    """Keep checked restore/compile/localization/publication under one lease.

    The app wrapper reuses this exclusive description instead of waiting on
    its own parent. Descriptor 9 is reserved for Cargo's private registry.
    """
    import fcntl
    with target_use(root, target, exclusive_lease=True) as held:
        fd = fcntl.fcntl(held, fcntl.F_DUPFD_CLOEXEC, 10)
        previous = os.environ.get('SEEDDESK_TARGET_LEASE_FD')
        try:
            os.set_inheritable(fd, True)
            os.environ['SEEDDESK_TARGET_LEASE_FD'] = str(fd)
            yield fd
        finally:
            if previous is None:
                os.environ.pop('SEEDDESK_TARGET_LEASE_FD', None)
            else:
                os.environ['SEEDDESK_TARGET_LEASE_FD'] = previous
            os.close(fd)


def reference_lock_available(cache):
    """Whether this store's reference lock can be taken at all.

    Without it no link can be published safely, so the caller compiles
    privately instead of reusing or publishing.
    """
    try:
        cache.mkdir(parents=True, exist_ok=True)
        fd = os.open(cache / REFERENCE_LOCK, os.O_CREAT | os.O_RDWR | os.O_NOFOLLOW | os.O_CLOEXEC, 0o600)
    except OSError:
        return False
    try:
        info = os.fstat(fd)
        return stat.S_ISREG(info.st_mode) and info.st_uid == os.geteuid()
    finally:
        os.close(fd)


@contextmanager
def reference_publication(cache):
    """Hold the store's reference lock shared while one consumer reference and
    its link are published.

    Builds no longer hold any store lock for their lifetime: a link that
    exists has a reference, and the collector reads every reference again
    under this lock exclusively before it deletes. Leaving the block unlocks
    the lock itself, so no child that another thread is starting keeps it.
    """
    path = cache / REFERENCE_LOCK
    fd = os.open(path, os.O_CREAT | os.O_RDWR | os.O_NOFOLLOW | os.O_CLOEXEC, 0o600)
    try:
        with held_flock(fd, LockMode.SHARED, purpose=LockPurpose.DEPENDENCY_COMPILATION), ExitStack() as record:
            try:
                record.enter_context(published_holder(path, LockPurpose.DEPENDENCY_COMPILATION, LockMode.SHARED))
            except (OSError, RuntimeError, ValueError):
                # Diagnostic evidence only; the kernel lock alone excludes,
                # and a build never fails because it could not be written.
                pass
            yield
    finally:
        os.close(fd)


def register(root, target):
    root, target = root.absolute(), target.absolute()
    relative = target_kind(root, target)
    owned(root, directory=True)
    target.mkdir(parents=True, exist_ok=True)
    info = owned(target, directory=True)
    common = git_path(root, '--git-common-dir')
    git_info = owned(common, directory=True)
    store = target / STORE
    store.mkdir(exist_ok=True)
    owned(store, directory=True)
    marker = dict(schema=1, git=[git_info.st_dev, git_info.st_ino],
                  target=[info.st_dev, info.st_ino], relative=relative)
    marker_path = store / 'owner.json'
    existing = recorded(marker_path, MISSING)
    if existing is not MISSING and existing != marker:
        raise Keep('unknown evidence: target ownership changed')
    # Every build registers its target again; an unchanged record is left as
    # it is rather than written, as for object references.
    if existing != marker:
        atomic(marker_path, marker)
    registry = common / 'seeddesk/compiler-cache/build-targets'
    try:
        registry.mkdir(parents=True, exist_ok=True)
        registration = registry / (digest([info.st_dev, info.st_ino]) + '.json')
        value = dict(schema=1, root=str(root), target=str(target), owner=marker)
        if recorded(registration, None) != value:
            atomic(registration, value)
    except OSError as error:
        # Ephemeral read-only sandboxes bind-mount .git read-only; their
        # target directories are discarded with the workspace and need no
        # central registration.
        if error.errno not in (errno.EROFS, errno.EACCES, errno.EPERM):
            raise
    return store


def configuration(root, target, command, environment):
    """Selection and flags matter; commits, output paths and worker budgets do not."""
    args = command[command.index('cargo') + 1:]
    if '--' in args:
        # test filters change execution, never the compiled set; clippy's
        # compiler flags remain part of the semantic configuration.
        split = args.index('--')
        args = args[:split] if args[0] == 'test' else args
    normalized = []
    skip = False
    for arg in args:
        if skip:
            skip = False
            continue
        if arg in {'-j', '--jobs', '--target-dir', '--message-format'}:
            skip = True
            continue
        if arg == '--offline':
            continue
        if re.fullmatch(r'-j[0-9]+', arg) or arg.startswith(('--jobs=', '--target-dir=', '--message-format=', '--timings')):
            continue
        normalized.append(arg.replace(str(target), '<target>').replace(str(root), '<root>'))
    # scripts/cargo.sh exports the release it runs; outside it, the checkout's
    # pin, or `stable` for a tree from before the pin.
    import rust_toolchain
    toolchain = environment.get('RUSTUP_TOOLCHAIN')
    if not toolchain:
        toolchain = rust_toolchain.checkout_toolchain(Path(root))
    compiler = subprocess.check_output(rust_toolchain.rustup_command('run', toolchain, 'rustc', '-vV'), text=True, timeout=15)
    flags = {key: value.replace(str(target), '<target>').replace(str(root), '<root>')
             for key, value in environment.items()
             if key in {'RUSTFLAGS', 'CARGO_ENCODED_RUSTFLAGS', 'CARGO_INCREMENTAL', 'RUSTDOCFLAGS'}
             or key.startswith(('CARGO_PROFILE_', 'CARGO_TARGET_')) and key != 'CARGO_TARGET_DIR'
             and not key.endswith('_RUNNER')}
    return digest(dict(target=target_kind(root, target), arguments=normalized,
                       toolchain=compiler, flags=flags))


def inventory(target):
    """Only complete incremental crate directories are retirement units.

    Cargo JSON does not enumerate fingerprints, native build outputs, rustdoc
    files, or incremental sessions. Those never become disposable by omission.
    Session contents are private to rustc; retire their containing crate only.
    """
    result = {}
    for profile in ('debug', 'release'):
        directory = target / profile / 'incremental'
        if not directory.exists():
            continue
        for path in entries(directory):
            info = path.lstat()
            if not INC.fullmatch(path.name) or not stat.S_ISDIR(info.st_mode):
                continue
            children = entries(path)
            if not children or any(not SESSION.fullmatch(c.name) or c.name.endswith('-working') for c in children):
                continue
            result[path.relative_to(target).as_posix()] = [info.st_dev, info.st_ino]
    return result


def _library_package_name(unit):
    parts = Path(unit).parts
    if len(parts) >= 4 and parts[-1] == 'fingerprint' and parts[-4] == 'build':
        return parts[-3].replace('-', '_')
    return Path(unit).name.rsplit('-', 1)[0].replace('-', '_')


def library_inventory(target):
    """Recognize Cargo's complete ordinary library cohort, never executables."""
    result = {}

    def record(unit, artifacts, suffix):
        if not unit.is_dir() or unit.is_symlink():
            return
        children = entries(unit)
        manifests = [p for p in children if re.fullmatch(r'lib-[A-Za-z0-9_]+\.json', p.name)]
        if len(manifests) != 1:
            return
        stem = manifests[0].stem
        allowed = {stem, stem + '.json', 'dep-' + stem, 'invoked.timestamp', 'output-' + stem}
        if not {stem, stem + '.json', 'dep-' + stem, 'invoked.timestamp'} <= {p.name for p in children} <= allowed:
            return
        if not re.fullmatch('[0-9a-f]{16}', (unit / stem).read_text().strip()):
            return
        # Parse the recognized fingerprint instead of counting a directory
        # name as proof that a compilation ever completed.
        fingerprint = document(manifests[0])
        if not {'rustc', 'features', 'target', 'profile', 'path', 'deps', 'local', 'rustflags'} <= fingerprint.keys():
            return
        name = stem[4:] + '-' + suffix
        if os.path.lexists(artifacts / ('lib' + name + '.so')):
            return  # Complete procedural macros belong to build_units.
        files = [p for ext in ('.rlib', '.rmeta') if os.path.lexists(p := artifacts / ('lib' + name + ext))]
        if not files:
            return
        depinfo = artifacts / (name + '.d')
        if depinfo.is_file() and not depinfo.is_symlink():
            files.append(depinfo)
        info = unit.lstat()
        result[unit.relative_to(target).as_posix()] = dict(identity=[info.st_dev, info.st_ino],
            files={p.relative_to(target).as_posix(): signature(p.lstat()) for p in files})

    for profile in ('debug', 'release'):
        fingerprints = target / profile / '.fingerprint'
        if fingerprints.exists():
            for unit in entries(fingerprints):
                match = re.fullmatch(r'[A-Za-z0-9_-]+-([0-9a-f]{16})', unit.name)
                if match:
                    record(unit, target / profile / 'deps', match[1])
        build_dir = target / profile / 'build'
        if build_dir.exists() and not build_dir.is_symlink():
            for package in entries(build_dir):
                if not re.fullmatch(r'[A-Za-z0-9_-]+', package.name) or not package.is_dir() or package.is_symlink():
                    continue
                for hashed in entries(package):
                    if not re.fullmatch(r'[0-9a-f]{16}', hashed.name) or not hashed.is_dir() or hashed.is_symlink():
                        continue
                    fp_dir = hashed / 'fingerprint'
                    if fp_dir.exists():
                        record(fp_dir, hashed / 'out', hashed.name)
    return result


def observed_units(target, artifacts, scripts):
    # Cargo reports fresh artifacts too. Associate *all* incremental variants
    # of an observed crate conservatively when an older compiler left no exact
    # unit map. This cannot evict an ambiguously associated fresh session.
    current = inventory(target)
    names = {a['target']['name'].replace('-', '_') for a in artifacts}
    known, kept = set(), set()
    mappings = target / STORE / 'compiler-units'
    if mappings.is_dir():
        filenames = {str(Path(f).relative_to(target)) for a in artifacts for f in a['filenames']
                     if Path(f).is_relative_to(target)}
        for path in entries(mappings):
            value = document(path)
            if value.get('schema') != 1:
                raise Keep('unknown compiler unit mapping')
            if filenames.intersection(value['filenames']):
                kept.update(value['incremental'])
                known.update(Path(f).name.removeprefix('lib').rsplit('-', 1)[0] for f in value['filenames'])
    kept.update(path for path in current
                if path.rsplit('/', 1)[1].rsplit('-', 1)[0] in names - known)
    return current, kept


def promote(store, target, config, artifacts, scripts, complete_selection, now=None, complete_packages=False):
    now = time.time() if now is None else now
    with exclusive(store / 'inventory.lock', LockPurpose.ACCEPTANCE_BUILD_LANE, create=True):
        path = store / 'use.json'
        state = recorded(path, dict(schema=1, configurations={}, units={}))
        state.setdefault('libraries', {})
        state.setdefault('outputs', {})
        if state.get('schema') != 1:
            raise Keep('unknown evidence: use manifest schema')
        current, used = observed_units(target, artifacts, scripts)
        libraries = library_inventory(target)
        from build_units import observed
        outputs, outputs_complete = observed(target, artifacts, scripts, state['outputs'])
        output_units = set(outputs) if outputs_complete else set(state['outputs']) | set(outputs)
        artifact_files = sorted({str(Path(f).relative_to(target)) for a in artifacts for f in a['filenames']
                                 if Path(f).is_relative_to(target)})
        used_libraries = {unit for unit, row in libraries.items() if set(row['files']).intersection(artifact_files)}
        prior = state['configurations'].get(config, {})
        if not outputs_complete:
            # An unsupported executable/native unit may still need every
            # dependency of the earlier successful selection. Missing output
            # coverage is never authority to shrink that retained graph.
            used.update(prior.get('units', []))
            used_libraries.update(prior.get('library_units', []))
            artifact_files = sorted(set(artifact_files) | set(prior.get('artifacts', [])))
        # Configurations cease being current after 30 days without successful
        # observed use. A failed/cancelled command never changes this clock.
        state['configurations'][config] = dict(last_success=now, units=sorted(used),
                                               artifacts=artifact_files, fresh_artifacts=sum(a.get('fresh') is True for a in artifacts),
                                               library_units=sorted(used_libraries), output_units=sorted(output_units),
                                               output_inventory_complete=outputs_complete,
                                               build_scripts=[a.get('out_dir') for a in scripts])
        state['configurations'] = {k: v for k, v in state['configurations'].items()
                                   if v.get('output_units') or now - timestamp(v['last_success'], now) <= 2 * GRACE}
        retained = set().union(*(set(v['units']) for v in state['configurations'].values()
                                if now - timestamp(v['last_success'], now) <= GRACE))
        retained_libraries = set().union(*(set(v.get('library_units', [])) for v in state['configurations'].values()
                                          if now - timestamp(v['last_success'], now) <= GRACE))
        covered_names = set(state.get('bootstrap_names', []))
        if complete_packages:
            covered_names.update(a['target']['name'].replace('-', '_') for a in artifacts)
        state['bootstrap_names'] = sorted(covered_names)
        if complete_selection:
            state['bootstrap'] = now
        for unit, row in libraries.items():
            old = state['libraries'].get(unit, {})
            if old.get('identity') != row['identity'] or old.get('files') != row['files']:
                old = row
            if unit in retained_libraries:
                old.pop('unclaimed_since', None)
                old['last_use'] = now if unit in used_libraries else old.get('last_use', now)
            elif (state.get('bootstrap') or old.get('last_use')
                  or _library_package_name(unit) in covered_names):
                old.setdefault('unclaimed_since', now)
            state['libraries'][unit] = old
        retained_outputs = set().union(*(set(v.get('output_units', [])) for v in state['configurations'].values()
                                        if now - timestamp(v['last_success'], now) <= GRACE))
        for unit, value in outputs.items():
            previous = state['outputs'].get(unit, {})
            if any(previous.get(key) != value[key] for key in ('trees', 'files', 'aliases', 'digests')):
                previous = value
            previous['last_use'] = now
            state['outputs'][unit] = previous
        for unit, value in state['outputs'].items():
            if unit in retained_outputs:
                value.pop('unclaimed_since', None)
            else:
                value.setdefault('unclaimed_since', now)
        for unit, identity in current.items():
            old = state['units'].get(unit, {})
            if old.get('identity') != identity:
                old = dict(identity=identity)
            if unit in retained:
                old.pop('unclaimed_since', None)
                old['last_use'] = now if unit in used else old.get('last_use', now)
            elif (state.get('bootstrap') or old.get('last_use')
                  or _library_package_name(unit) in covered_names):
                old.setdefault('unclaimed_since', now)
            state['units'][unit] = old
        atomic(path, state)


def observe(root, target, command):
    from compiler_cache import inherited_descriptors
    from process_scope import supervise
    environment = os.environ.copy()
    # This is wrapper coordination, never a compiler/environment input.
    environment.pop('SEEDDESK_TARGET_LEASE_FD', None)
    if command[command.index('cargo') + 1] not in {'build', 'check', 'clippy', 'test'}:
        os.execvpe(command[0], command, environment)
    if undeclared_target(root, target):
        # The targets collector removes a Cargo target here that no declared
        # layout describes, as one nothing builds in any more.
        print(f'{target} is where SeedDesk keeps its own build targets, and no declared target layout '
              'describes it. Add the layout to target_kind in scripts/build_cache.py, or build '
              'somewhere else.', file=sys.stderr)
        return 2
    try:
        config = configuration(root, target, command, environment)
    except (Keep, OSError, ValueError, subprocess.SubprocessError):
        # Diagnostic targets still report freshness but acquire no retirement
        # authority. Selection remains the exact requested Cargo command.
        config = None
    original_json = any(a.startswith('--message-format') for a in command)
    observed_command = list(command)
    if not original_json:
        index = observed_command.index('--') if '--' in observed_command else len(observed_command)
        observed_command.insert(index, '--message-format=json-render-diagnostics')
    artifacts, scripts, finished = [], [], []
    valid = True
    def output(line):
        nonlocal valid
        try:
            value = json.loads(line)
        except ValueError:
            sys.stdout.write(line)
            sys.stdout.flush()
            return
        reason = value.get('reason') if isinstance(value, dict) else None
        if reason == 'compiler-artifact':
            from compiler_cache_metrics import emit
            emit('cargo_fresh' if value.get('fresh') is True else 'cargo_built')
            if len(artifacts) < MAX_RECORDS:
                artifacts.append(value)
            else:
                valid = False
        elif reason == 'build-script-executed':
            if len(scripts) < MAX_RECORDS:
                scripts.append(value)
            else:
                valid = False
        elif reason == 'build-finished':
            finished.append(value.get('success') is True)
        if original_json or reason not in {'compiler-artifact', 'build-script-executed', 'build-finished', 'compiler-message'}:
            sys.stdout.write(line)
            sys.stdout.flush()
        elif reason == 'compiler-message':
            # json-render-diagnostics already renders diagnostics on stderr.
            pass
    with target_use(root, target) as lease:
        try:
            checkout, directory, link = checkout_names(root, target)
            store = register(checkout, directory) if config is not None else None
        except (Keep, OSError, ValueError, subprocess.SubprocessError) as error:
            store = None
            print(f'Build cache retention: observation unavailable ({type(error).__name__}); existing evidence is unchanged.', file=sys.stderr)
        descriptors = (*inherited_descriptors(), lease)
        execution = supervise(observed_command, environment=environment, output=output, pass_fds=descriptors)
        if store is not None and execution.exit_code == 0 and finished == [True] and valid and artifacts:
            try:
                # Full selection bootstraps legacy unclaimed units only after
                # Cargo actually reports its complete default-feature graph.
                full = '--workspace' in command and '--all-targets' in command and not any(
                    a in {'-p', '--package', '--exclude', '--lib', '--bin', '--test', '--example', '--bench'}
                    or a.startswith(('--package=', '--exclude=', '--bin=', '--test=', '--example=', '--bench='))
                    for a in command)
                # Cargo names everything by the name it was given for the
                # checkout; the use manifest by the checkout's own.
                artifacts = [dict(a, filenames=[by_checkout_name(f, link, checkout) for f in a['filenames']])
                             for a in artifacts]
                scripts = [dict(s, out_dir=by_checkout_name(s['out_dir'], link, checkout))
                           if isinstance(s.get('out_dir'), str) else s for s in scripts]
                promote(store, directory, config, artifacts, scripts, full,
                        complete_packages='--all-targets' in command)
            except (Keep, OSError, ValueError, KeyError, TypeError) as error:
                print(f'Build cache retention: incomplete observation ({type(error).__name__}); existing evidence is unchanged.', file=sys.stderr)
        return execution.exit_code


#: Where a Test Worker Pool job sees its checkout's `target/`: SDScheduler
#: binds the job's own workspace folder there (`sandboxCheckout` in
#: `sdscheduler/src/host.cpp`).
SANDBOX_TARGET = Path('/mnt/sds/worktree/target')
#: Names, in such a job, that same folder as the job's machine does
#: (SDScheduler's `hostTargetEnvironment`).
HOST_TARGET_ENVIRONMENT = 'SEEDDESK_HOST_TARGET_DIRECTORY'
#: Where such a job sees its checkout's apps: each one's `target/` is a fresh
#: folder of the run's own (`runAppTargetMounts`).
SANDBOX_APPS = Path('/mnt/sds/worktree') / APPS_DIRECTORY
#: Names, in such a job, the folder holding those apps' targets, each by its
#: app's name, as the job's machine does (`hostAppTargetsEnvironment`).
HOST_APP_TARGETS_ENVIRONMENT = 'SEEDDESK_HOST_APP_TARGETS_DIRECTORY'


def consumer_path(path, environment=None):
    """Where the store's collector finds consumer `path`.

    The collector runs outside every pool job and cannot read a job's
    `/mnt/sds/worktree`: a link recorded there looked gone at once, so under
    pressure a running job's library was deleted under it. A consumer below
    the job's target, or below one of its apps' own targets, reached through
    any alias (a checked test build reaches it through `.relocatable/r...`),
    is named where the job's machine keeps that folder. Anything else keeps
    the name the build gave it.
    """
    path = Path(path).absolute()
    environment = os.environ if environment is None else environment
    try:
        resolved = Path(os.path.realpath(path.parent)) / path.name
    except OSError:
        return path
    host = environment.get(HOST_TARGET_ENVIRONMENT)
    if host and os.path.isabs(host):
        try:
            return Path(host) / resolved.relative_to(os.path.realpath(SANDBOX_TARGET))
        except (OSError, ValueError):
            pass
    apps = environment.get(HOST_APP_TARGETS_ENVIRONMENT)
    if apps and os.path.isabs(apps):
        try:
            app, below, *rest = resolved.relative_to(os.path.realpath(SANDBOX_APPS)).parts
        except (OSError, ValueError):
            return path
        if below == 'target':
            return Path(apps, app, *rest)
    return path


def object_reference(cache, path, checksum):
    directory = cache / 'references'
    directory.mkdir(parents=True, exist_ok=True)
    consumer = consumer_path(path)
    record = directory / (digest(str(consumer)) + '.json')
    value = dict(schema=1, path=str(consumer), object=checksum)
    # Nearly every build names the same object for the same consumer again.
    # Rewriting an identical record cost an fsync, and so a commit of the
    # root filesystem's journal, per cached library: 553 of the 570 fsyncs
    # one app build made. A changed record is still written
    # durably; an unchanged one is already on disk.
    try:
        if document(record) == value:
            return
    except (OSError, ValueError, Keep):
        pass
    atomic(record, value)


def main():
    import argparse
    from process_scope import command_main
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--root', required=True, type=Path)
    parser.add_argument('--target', required=True, type=Path)
    parser.add_argument('command', nargs=argparse.REMAINDER)
    args = parser.parse_args()
    command = args.command[1:] if args.command[:1] == ['--'] else args.command
    return observe(args.root, args.target, command)


@contextmanager
def rustc_observation(arguments):
    """Associate rustc's private crate directories with its stable output unit.

    A concurrent same-name compilation may make the association wider. It can
    only retain extra units, never make a used directory eligible for eviction.
    """
    from compiler_cache import Miss, option, outputs
    incremental = None
    for i, arg in enumerate(arguments):
        value = arguments[i + 1] if arg == '-C' and i + 1 < len(arguments) else arg.removeprefix('-C')
        if value.startswith('incremental='):
            incremental = Path(value.split('=', 1)[1])
    def stamps():
        result = {}
        if incremental is not None and incremental.is_dir():
            name = option(arguments, '--crate-name')
            for path in incremental.glob(str(name) + '-*'):
                try:
                    result[str(path)] = [(p.name, signature(p.lstat())) for p in path.iterdir()]
                except OSError:
                    pass
        return result
    try:
        before = stamps()
    except OSError:
        before = {}
    outcome = dict(success=False)
    try:
        yield outcome
    finally:
        try:
            if outcome['success'] and incremental is not None:
                output, libraries, depinfo = outputs(arguments)
                target = incremental.parent.parent
                store = target / STORE
                if store.is_dir():
                    changed = [str(Path(p).relative_to(target)) for p, stamp in stamps().items() if before.get(p) != stamp]
                    if changed:
                        directory = store / 'compiler-units'
                        directory.mkdir(exist_ok=True)
                        names = [p.name for p in libraries] + [depinfo.stem]
                        atomic(directory / (digest([str(output.relative_to(target)), depinfo.stem]) + '.json'),
                               dict(schema=1, filenames=[str(output.relative_to(target) / n) for n in names],
                                    incremental=changed))
        except (OSError, ValueError, Keep, Miss):
            pass


if __name__ == '__main__':
    from process_scope import command_main
    raise SystemExit(command_main(main))
