"""Track complete Cargo executable, macro, and native-output units; ownership comes only from
successful Cargo observations (plus retained hashed-artifact records across relocation resets),
never by omission on a full selection.
"""
from contextlib import contextmanager
import os
import hashlib
from pathlib import Path
import re
import stat

from diagnostic_lifetime import Keep, owned, signature
from cache_maintenance import document, storage_marker

HASH = re.compile(r'(.+)-([0-9a-f]{16})(?:\.so)?\Z')
HEX16 = re.compile(r'[0-9a-f]{16}\Z')
FINGERPRINT = re.compile(r'(?:lib|bin|test-lib|test-bin|test-integration-test|test-example|example|bench|build-script|run-build-script)-[A-Za-z0-9_-]+\.json\Z')


def snapshot(path):
    """A whole owned tree, with no links or unrecognized filesystem objects."""
    owned(path, directory=path.is_dir(), single_link=False)
    result = {}
    stack = [path]
    while stack:
        item = stack.pop()
        info = item.lstat()
        if info.st_uid != os.geteuid() or not (stat.S_ISDIR(info.st_mode) or stat.S_ISREG(info.st_mode)):
            raise Keep('unknown build unit entry')
        result[str(item.relative_to(path))] = signature(info)
        if len(result) > 200000:
            raise Keep('build unit inventory is incomplete')
        if stat.S_ISDIR(info.st_mode):
            stack.extend(item.iterdir())
    return result


def _validated_fingerprint(unit):
    if not unit.is_dir() or unit.is_symlink():
        return None
    owned(unit, directory=True)
    manifests = [p for p in unit.iterdir() if FINGERPRINT.fullmatch(p.name)]
    if len(manifests) != 1:
        return None
    manifest = manifests[0]
    stem = manifest.stem
    names = {p.name for p in unit.iterdir()}
    required = {stem, stem + '.json'}
    allowed = required | {'dep-' + stem, 'invoked.timestamp', 'output-' + stem}
    if not required <= names <= allowed:
        return None
    if not HEX16.fullmatch((unit / stem).read_text().strip()):
        return None
    value = document(manifest)
    if not {'rustc', 'deps', 'local'} <= value.keys():
        return None
    return unit


def fingerprint(target, profile, suffix, indexes):
    if profile not in indexes:
        index = {}
        directory = target / profile / '.fingerprint'
        if directory.is_dir():
            owned(directory, directory=True)
            for path in directory.iterdir():
                match = HASH.fullmatch(path.name)
                if match is not None:
                    index.setdefault(match[2], []).append(path)
        build_dir = target / profile / 'build'
        if build_dir.is_dir() and not build_dir.is_symlink():
            owned(build_dir, directory=True)
            for package in build_dir.iterdir():
                if not package.is_dir() or package.is_symlink():
                    continue
                for hashed in package.iterdir():
                    if not HEX16.fullmatch(hashed.name) or not hashed.is_dir() or hashed.is_symlink():
                        continue
                    fp_dir = hashed / 'fingerprint'
                    if fp_dir.is_dir() and not fp_dir.is_symlink():
                        index.setdefault(hashed.name, []).append(fp_dir)
        indexes[profile] = index
    matches = indexes[profile].get(suffix, [])
    if len(matches) != 1:
        return None
    return _validated_fingerprint(matches[0])


def file_digest(path):
    checksum = hashlib.sha256()
    with path.open('rb') as source:
        while block := source.read(1024 * 1024):
            checksum.update(block)
    return checksum.hexdigest()


def row(target, unit, trees, files, aliases=(), previous=None):
    previous = {} if previous is None else previous
    stamps = {str(p.relative_to(target)): signature(owned(p, single_link=False)) for p in files}
    digests = {name: (previous['digests'][name] if previous.get('files', {}).get(name) == stamp
                      and name in previous.get('digests', {}) else file_digest(target / name))
               for name, stamp in stamps.items()}
    if any(signature(owned(target / name, single_link=False)) != stamp for name, stamp in stamps.items()):
        raise Keep('build output changed during ownership observation')
    return dict(trees={str(p.relative_to(target)): snapshot(p) for p in ([unit] if unit else []) + list(trees)},
                files=stamps, digests=digests,
                aliases={str(p.relative_to(target)): signature(owned(p, single_link=False))[:2] for p in aliases})


def recorded_orphans(target, state, now, check=lambda: None, on_change=None):
    """Adopt exact hashed files from legacy pre-unit manifests orphaned by relocation fingerprint
    resets; never adopts neighboring/unreported files, paths with any remaining fingerprint, or
    ordinary libraries.
    """
    changed = False
    def mark_changed():
        nonlocal changed
        changed = True
        if on_change is not None:
            on_change()
    if 'outputs' not in state:
        state['outputs'] = {}
        mark_changed()
    outputs = state['outputs']
    managed = {name: unit for unit, value in outputs.items() for name in value['files']}
    fingerprints = {}
    for config in state['configurations'].values():
        if 'output_inventory_complete' in config:
            continue
        for name in config.get('artifacts', []):
            check()
            path = Path(name)
            is_legacy_deps = (len(path.parts) == 3 and path.parts[0] in {'release', 'debug'}
                              and path.parts[1] == 'deps')
            is_build_out = (len(path.parts) == 6 and path.parts[0] in {'release', 'debug'}
                            and path.parts[1] == 'build' and HEX16.fullmatch(path.parts[3]) is not None
                            and path.parts[4] == 'out')
            if not (is_legacy_deps or is_build_out):
                continue
            if is_legacy_deps:
                match = HASH.fullmatch(path.name)
                if match is None:
                    continue
                orphan_hash = match[2]
            else:
                orphan_hash = path.parts[3]
            if name in managed:
                unit = managed[name]
                if 'orphaned_fingerprint' in outputs[unit]:
                    updated_units = sorted(set(config.get('output_units', [])) | {unit})
                    if config.get('output_units') != updated_units:
                        config['output_units'] = updated_units
                        mark_changed()
                    updated_last_use = max(outputs[unit]['last_use'], config['last_success'])
                    if outputs[unit]['last_use'] != updated_last_use:
                        outputs[unit]['last_use'] = updated_last_use
                        mark_changed()
                continue
            profile = path.parts[0]
            if profile not in fingerprints:
                found = set()
                directory = target / profile / '.fingerprint'
                if os.path.lexists(directory):
                    owned(directory, directory=True)
                    for entry in directory.iterdir():
                        check()
                        candidate = HASH.fullmatch(entry.name)
                        if candidate:
                            found.add(candidate[2])
                build_dir = target / profile / 'build'
                if os.path.lexists(build_dir):
                    owned(build_dir, directory=True)
                    for package in build_dir.iterdir():
                        check()
                        if not package.is_dir() or package.is_symlink():
                            continue
                        for hashed in package.iterdir():
                            check()
                            if HEX16.fullmatch(hashed.name) and os.path.lexists(hashed / 'fingerprint'):
                                found.add(hashed.name)
                fingerprints[profile] = found
            if orphan_hash in fingerprints[profile]:
                continue
            try:
                output = target / path
                identity = signature(owned(output, single_link=False))[:2]
                aliases = [p for p in (target / profile).iterdir()
                           if p.is_file() and not p.is_symlink() and signature(p.stat())[:2] == identity]
                value = row(target, None, [], [output], aliases)
            except (Keep, OSError, ValueError):
                continue
            value.update(orphaned_fingerprint=orphan_hash, last_use=config['last_success'], unclaimed_since=now)
            outputs[name] = value
            managed[name] = name
            config['output_units'] = sorted(set(config.get('output_units', [])) | {name})
            mark_changed()
    return changed


def observed(target, artifacts, scripts, previous=None):
    result, complete = {}, True
    indexes = {}
    for artifact in artifacts:
        kind = artifact.get('target', {}).get('kind', [])
        if not (set(kind) & {'bin', 'example', 'test', 'bench', 'proc-macro', 'custom-build'} or artifact.get('profile', {}).get('test') is True):
            continue
        units = _observed(target, [artifact], [], previous, indexes)
        complete = complete and bool(units)
        result.update(units)
    for script in scripts:
        units = _observed(target, [], [script], previous, indexes)
        complete = complete and bool(units)
        result.update(units)
    return result, complete


def _observed(target, artifacts, scripts, previous, indexes):
    """Return only complete reported units. Malformed/partial units retain."""
    previous = {} if previous is None else previous
    result = {}
    for artifact in artifacts:
        kind = artifact.get('target', {}).get('kind', [])
        if not (set(kind) & {'bin', 'example', 'test', 'bench', 'proc-macro', 'custom-build'} or artifact.get('profile', {}).get('test') is True):
            continue
        for filename in artifact.get('filenames', []):
            try:
                path = Path(filename)
                relative = path.relative_to(target)
                if relative.parts[0] not in {'debug', 'release'}:
                    continue
                profile = relative.parts[0]
                if len(relative.parts) == 4 and relative.parts[1] == 'build':
                    build_directory = path.parent
                    match = HASH.fullmatch(build_directory.name)
                    if match is None:
                        continue
                    unit = fingerprint(target, profile, match[2], indexes)
                    if unit is None:
                        continue
                    names = {p.name for p in build_directory.iterdir()}
                    expected = {'build-script-build', 'build_script_build-' + match[2],
                                'build_script_build-' + match[2] + '.d'}
                    if names != expected:
                        continue
                    result[str(unit.relative_to(target))] = row(target, unit, [build_directory], [])
                    continue
                if (len(relative.parts) == 6 and relative.parts[1] == 'build'
                        and HEX16.fullmatch(relative.parts[3]) and relative.parts[4] == 'out'
                        and 'custom-build' in kind):
                    unit_dir = path.parent.parent
                    unit = _validated_fingerprint(unit_dir / 'fingerprint')
                    if unit is None:
                        continue
                    if {p.name for p in unit_dir.iterdir()} != {'out', 'fingerprint'}:
                        continue
                    if {p.name for p in path.parent.iterdir()} != {path.name, path.name + '.d'}:
                        continue
                    result[str(unit.relative_to(target))] = row(target, None, [unit_dir], [])
                    continue
                # Cargo sometimes reports an uplifted name. Find its exact
                # hashed inode; arbitrary similarly named files confer nothing.
                candidates = [path]
                if path.parent == target / profile:
                    info = owned(path, single_link=False)
                    candidates = []
                    deps = target / profile / 'deps'
                    if deps.is_dir():
                        candidates.extend(
                            p for p in deps.iterdir()
                            if p.lstat().st_ino == info.st_ino and p.lstat().st_dev == info.st_dev
                        )
                    build_dir = target / profile / 'build'
                    if build_dir.is_dir() and not build_dir.is_symlink():
                        for p in build_dir.glob('*/*/out/*'):
                            if p.lstat().st_ino == info.st_ino and p.lstat().st_dev == info.st_dev:
                                candidates.append(p)
                for output in candidates:
                    output_rel = output.relative_to(target)
                    if (len(output_rel.parts) == 6 and output_rel.parts[1] == 'build'
                            and HEX16.fullmatch(output_rel.parts[3]) and output_rel.parts[4] == 'out'):
                        unit_dir = output.parent.parent
                        unit = _validated_fingerprint(unit_dir / 'fingerprint')
                        if unit is None:
                            continue
                        key = str(unit.relative_to(target))
                        if output.suffix == '.so':
                            depinfo = output.with_name(output.stem.removeprefix('lib') + '.d')
                        else:
                            depinfo = output.with_name(output.name + '.d')
                        files = [output, depinfo]
                        metadata = output.with_suffix('.rmeta')
                        if output.suffix == '.so' and metadata.exists():
                            files.append(metadata)
                        aliases = [p for p in (target / profile).iterdir() if p.is_file() and not p.is_symlink()
                                   and signature(p.stat())[:2] == signature(owned(output, single_link=False))[:2]]
                        result[key] = row(target, unit, [], files, aliases, previous.get(key))
                        continue
                    name = output.name.removeprefix('lib') if output.suffix == '.so' else output.name
                    match = HASH.fullmatch(name)
                    if not match:
                        continue
                    unit = fingerprint(target, profile, match[2], indexes)
                    if unit is None:
                        continue
                    key = str(unit.relative_to(target))
                    if output.parent == target / profile / 'deps':
                        depinfo = output.with_name(match[1] + '-' + match[2] + '.d')
                        files = [output, depinfo]
                        # Metadata emitted alongside a procedural macro is
                        # part of this unit, never an ordinary library cohort.
                        metadata = output.with_suffix('.rmeta')
                        if metadata.exists():
                            files.append(metadata)
                        aliases = [p for p in (target / profile).iterdir() if p.is_file() and not p.is_symlink()
                                   and signature(p.stat())[:2] == signature(owned(output, single_link=False))[:2]]
                        result[key] = row(target, unit, [], files, aliases, previous.get(key))
            except (Keep, OSError, ValueError, KeyError):
                continue
    for script in scripts:
        try:
            out = Path(script['out_dir'])
            relative = out.relative_to(target)
            if relative.parts[0] not in {'debug', 'release'} or len(relative.parts) < 4 or relative.parts[1] != 'build' or relative.parts[-1] != 'out':
                continue
            if len(relative.parts) == 5 and HEX16.fullmatch(relative.parts[3]):
                unit_dir = out.parent
                unit = _validated_fingerprint(unit_dir / 'fingerprint')
                if unit is None:
                    continue
                if {p.name for p in unit_dir.iterdir()} != {'out', 'run', 'fingerprint'}:
                    continue
                run_dir = unit_dir / 'run'
                if {p.name for p in run_dir.iterdir()} != {'invoked.timestamp', 'stdout', 'root-output', 'stderr'}:
                    continue
                if Path((run_dir / 'root-output').read_text().strip()).resolve() != out.resolve():
                    continue
                result[str(unit.relative_to(target))] = row(target, None, [unit_dir], [])
                continue
            if len(relative.parts) != 4:
                continue
            match = HASH.fullmatch(out.parent.name)
            if match is None:
                continue
            unit = fingerprint(target, relative.parts[0], match[2], indexes)
            if unit is None:
                continue
            required = {'out', 'invoked.timestamp', 'output', 'root-output', 'stderr'}
            if {p.name for p in out.parent.iterdir()} != required:
                continue
            if Path((out.parent / 'root-output').read_text().strip()).resolve() != out.resolve():
                continue
            result[str(unit.relative_to(target))] = row(target, unit, [out.parent], [])
        except (Keep, OSError, ValueError, KeyError):
            continue
    return result


def has_current_alias(target, value):
    # Consider aliases created after the successful observation too. They
    # retain the whole configuration, including native/macro dependencies.
    identities = set()
    profiles = set()
    for name in value['files']:
        profiles.add(Path(name).parts[0])
        try:
            identities.add(tuple(signature(owned(target / name, single_link=False))[:2]))
        except FileNotFoundError:
            pass
    for profile in profiles:
        for path in (target / profile).iterdir():
            info = path.lstat()
            if stat.S_ISREG(info.st_mode) and (info.st_dev, info.st_ino) in identities:
                return True
    return False


def validate(target, value):
    if 'orphaned_fingerprint' in value:
        for name in value['files']:
            profile_dir = target / Path(name).parts[0]
            directory = profile_dir / '.fingerprint'
            if (any(directory.glob('*-' + value['orphaned_fingerprint']))
                    or any((profile_dir / 'build').glob('*/' + value['orphaned_fingerprint'] + '/fingerprint'))):
                raise Keep('orphaned artifact has a Cargo fingerprint again')
    for name, expected in value['trees'].items():
        if snapshot(target / name) != expected:
            raise Keep('complete build tree changed')
    for name, expected in value['files'].items():
        current = signature(owned(target / name, single_link=False))
        if current != expected:
            # Detaching a Cargo uplift changes nlink and ctime. Verify bytes
            # against the successful observation before treating that as safe.
            stable = lambda stamp: stamp[:4] + stamp[5:7]
            if stable(current) != stable(expected) or file_digest(target / name) != value['digests'][name]:
                raise Keep('complete build output changed')
    for name in value['files']:
        identity = signature(owned(target / name, single_link=False))[:2]
        for alias in (target / Path(name).parts[0]).iterdir():
            if alias.is_file() and not alias.is_symlink() and signature(alias.stat())[:2] == identity:
                raise Keep('current executable alias remains')
    for name, identity in value.get('aliases', {}).items():
        try:
            if signature(owned(target / name, single_link=False))[:2] == identity:
                raise Keep('current executable alias remains')
        except FileNotFoundError:
            pass


_COMMON_PROTECTED_CACHE = None


def _scan_protected_roots(roots):
    found = set()
    def strings(value):
        if isinstance(value, str):
            found.add(value)
        elif isinstance(value, dict):
            for key, child in value.items():
                found.add(key)
                strings(child)
        elif isinstance(value, list):
            for child in value:
                strings(child)
    def unreadable(error):
        raise Keep('durable build consumer inventory is unreadable') from error
    for root in roots:
        if not os.path.lexists(root):
            continue
        owned(root, directory=True)
        for directory, children, files in os.walk(root, followlinks=False, onerror=unreadable):
            for child in children:
                owned(Path(directory) / child, directory=True)
            for name in files:
                path = Path(directory) / name
                if path.suffix == '.json':
                    value = document(path, 32 * 1024 * 1024)
                    if not isinstance(value, dict) or not (
                            value.get('schema') == 1 and isinstance(value.get('executables'), list)
                            or isinstance(value.get('steps'), dict)
                            or isinstance(value.get('saved_before_failure'), dict)):
                        raise Keep('unknown durable build-consumer document')
                    strings(value)
    return found


def _common_protected_paths(common):
    roots = [common / 'seeddesk/gate-checkpoints']
    # Checkpoint payloads can have moved out of common Git storage. The
    # existing validated placement record remains their routing authority.
    placements = common / 'seeddesk/mutator-storage'
    verified_storages = set()
    if os.path.lexists(placements):
        owned(placements, directory=True)
        for path in placements.iterdir():
            if not re.fullmatch(r'[0-9a-f]{32}\.json', path.name):
                continue
            value = document(path, 8192)
            if (set(value) != {'schema', 'worktree', 'placed'} or value['schema'] != 1
                    or type(value['placed']) is not bool):
                raise Keep('unknown checkpoint placement')
            worktree = Path(value['worktree'])
            if not re.fullmatch(r'chat-[0-9]+-' + path.stem, worktree.name):
                raise Keep('checkpoint placement identity disagrees')
            storage = worktree.parent
            if storage not in verified_storages:
                storage_marker(storage, common)
                verified_storages.add(storage)
            roots.append(storage / '.seeddesk-private/gate-checkpoints' / path.stem)
    return frozenset(_scan_protected_roots(roots))


def _checkout_protected_paths(checkout):
    return _scan_protected_roots([checkout / 'target/test-jobs/rust', checkout / '.artifacts/checkpoints'])


@contextmanager
def reuse_common_protected_paths(common):
    """Cache common-Git checkpoint survey across targets in one pass; storage roots remain
    validated, checkout-local consumers are still read per target, and retirement boundaries recheck
    fresh.
    """
    global _COMMON_PROTECTED_CACHE
    previous = _COMMON_PROTECTED_CACHE
    _COMMON_PROTECTED_CACHE = (common, None)
    try:
        yield
    finally:
        _COMMON_PROTECTED_CACHE = previous


@contextmanager
def fresh_protected_paths():
    """Bypass any pass-level common checkpoint cache for a final retirement recheck."""
    global _COMMON_PROTECTED_CACHE
    previous = _COMMON_PROTECTED_CACHE
    _COMMON_PROTECTED_CACHE = None
    try:
        yield
    finally:
        _COMMON_PROTECTED_CACHE = previous


def protected_paths(checkout, common):
    """Collect durable consumers (queued test records and legacy checkpoint ledgers) retained
    regardless of job outcome/age/process state; unknown documents withhold collection, and runtime
    aliases retain units independently.
    """
    global _COMMON_PROTECTED_CACHE
    if _COMMON_PROTECTED_CACHE is not None and _COMMON_PROTECTED_CACHE[0] == common:
        if _COMMON_PROTECTED_CACHE[1] is None:
            _COMMON_PROTECTED_CACHE = (common, _common_protected_paths(common))
        shared = _COMMON_PROTECTED_CACHE[1]
    else:
        shared = _common_protected_paths(common)
    return set(shared) | _checkout_protected_paths(checkout)


class ReferenceIndex:
    """Slash-prefix index matching `referenced` in constant time per path."""

    def __init__(self, references):
        exact = references if isinstance(references, (set, frozenset)) else set(references)
        lookup = set(exact)
        for reference in exact:
            pos = reference.find('/')
            while pos != -1:
                lookup.add(reference[:pos])
                pos = reference.find('/', pos + 1)
        self.exact = exact
        self.lookup = lookup


def _needs_path_normalization(name):
    return (not name or name.startswith(('/', './', '../')) or name.endswith(('/', '/.', '/..'))
            or '//' in name or '/./' in name or '/../' in name or name in ('.', '..'))


def referenced(checkout, target, value, references):
    if isinstance(references, ReferenceIndex):
        lookup = references.lookup
        if not lookup:
            return False
        target_str = str(target)
        rel_target = str(target.relative_to(checkout))
        fast_base = target_str != '/'
        for name in (*value['trees'], *value['files']):
            if name in lookup:
                return True
            if fast_base and not _needs_path_normalization(name):
                if (target_str + '/' + name) in lookup:
                    return True
                rel = name if rel_target == '.' else rel_target + '/' + name
                if rel in lookup:
                    return True
                continue
            path = target / name
            if str(path) in lookup or str(path.relative_to(checkout)) in lookup:
                return True
        return False
    for name in [*value['trees'], *value['files']]:
        path = target / name
        variants = {str(path), str(path.relative_to(checkout)), name}
        if variants & references or any(any(reference.startswith(prefix + '/') for prefix in variants)
                                        for reference in references):
            return True
    return False
