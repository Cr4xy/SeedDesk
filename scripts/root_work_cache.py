#!/usr/bin/env python3
"""Metadata cache for read-only root-work JSON answers (never an installation proof); plain-text and
`--fresh` checks bypass it, and cache failures change no answer and block no login.
"""
from __future__ import annotations

import errno
import json
import os
from pathlib import Path
import pwd
import stat

SCHEMA = 4
LIMIT = 1024 * 1024


def metadata(path: Path, *, directory=False):
    """Track replacement, writes, permission/ownership changes and symlink targets."""
    try:
        item = path.lstat()
    except FileNotFoundError:
        return None
    value = [item.st_dev, item.st_ino, item.st_mode, item.st_uid, item.st_gid]
    if not stat.S_ISDIR(item.st_mode) or directory:
        value += [item.st_nlink, item.st_size, item.st_mtime_ns, item.st_ctime_ns]
    elif hasattr(os, 'getxattr'):
        # Directory contents change ctime too. Observe access ACLs directly so
        # unrelated writes beside an input do not expire its answer.
        try:
            value += [os.getxattr(path, 'system.posix_acl_access').hex()]
        except OSError as error:
            if error.errno not in (errno.ENODATA, errno.EOPNOTSUPP):
                raise
            value += [None]
    if stat.S_ISLNK(item.st_mode):
        value += [os.readlink(path), metadata(path.resolve(), directory=directory)]
    return value


def tree(paths, root: Path, *, suffixes=None):
    """Directories notice new/deleted inputs; files notice edits within them."""
    if not root.is_dir():
        paths[str(root)] = True
        return
    for parent, directories, files in os.walk(root, followlinks=False):
        directories[:] = [name for name in directories if name != '__pycache__']
        paths[parent] = True
        for name in directories:
            if Path(parent, name).is_symlink():
                raise RuntimeError('a nested source directory has no bounded local invalidator')
        for name in files:
            if suffixes is None or Path(name).suffix in suffixes:
                paths[str(Path(parent, name))] = False


def dependencies(root: Path, home: Path, *, host=Path('/')):
    paths = {}
    tree(paths, root / 'scripts', suffixes={'.py', '.sh'})
    tree(paths, root / 'root')
    tree(paths, root / 'config')
    for name in ('rust-toolchain.toml', 'src/locations.conf', '.git'):
        paths[str(root / name)] = False
    # Resolve Git's own indirections without starting Git on each UI poll.
    git = root / '.git'
    if git.is_file():
        text = git.read_text().strip()
        if text.startswith('gitdir: '):
            git = (root / text[8:]).resolve()
    if git.is_dir():
        paths[str(git / 'HEAD')] = False
        common = git
        if (git / 'commondir').is_file():
            paths[str(git / 'commondir')] = False
            common = (git / (git / 'commondir').read_text().strip()).resolve()
        paths[str(common / 'packed-refs')] = False
        head = (git / 'HEAD').read_text().strip()
        if head.startswith('ref: '):
            paths[str(common / head[5:])] = False
    for name in (
        'etc/os-release', 'usr/lib/os-release', 'etc/passwd', 'etc/group',
        'etc/nsswitch.conf', 'var/lib/dpkg/status', 'var/lib/dpkg/updates',
        'var/lib/apt/extended_states',
        'usr/lib/sysimage/rpm/rpmdb.sqlite', 'usr/lib/sysimage/rpm/rpmdb.sqlite-wal',
        'usr/lib/seeddesk/spawner/seeddesk-spawner',
        'usr/lib/seeddesk/privileged-census.so',
        'usr/lib/seeddesk/spawner/protocol-v1',
        'usr/lib/seeddesk/spawner/account-v1',
        'usr/lib/seeddesk/spawner/display-manager-adoption-v1',
        # Its declared access list; an access-list change updates its ctime.
        'usr/lib/seeddesk/userns/seeddesk-userns-exec',
        'run/seeddesk/running-v1',
        'var/lib/seeddesk/broker-launch-mode-v1',
        f'var/lib/seeddesk/accounts/{os.getuid()}',
        'var/lib/seeddesk/maintenance/seeddeskctl',
        'var/lib/seeddesk/root-setup-pending-v1',
        'var/lib/seeddesk/current-root-state-id',
        'usr/lib/seeddesk/unlock/default-service',
        'usr/lib/seeddesk/unlock/fingerprint-service',
        'usr/lib/seeddesk/unlock/security-key-service',
        'var/lib/seeddesk/pam/seeddesk-unlock', 'var/lib/seeddesk/pam/host-policy-v1',
        'var/lib/seeddesk/pam/seeddesk-unlock-fingerprint',
        'var/lib/seeddesk/pam/seeddesk-unlock-security-key',
        'var/lib/seeddesk/hardware-fixes-v1.json',
    ):
        paths[str(host / name)] = name.endswith('/updates')
    tree(paths, host / 'var/lib/dpkg/updates')
    info = host / 'var/lib/dpkg/info'
    paths[str(info)] = True
    for item in info.glob('seeddesk-host-development*.list'):
        paths[str(item)] = False
    local = host / 'var/lib/pacman/local'
    paths[str(local)] = True
    if local.is_dir():
        for item in local.iterdir():
            if item.name.startswith(('seeddesk-host-', 'pulseaudio-', 'pipewire-pulse-')):
                tree(paths, item)
    tree(paths, host / 'etc/pam.d')
    tree(paths, host / 'usr/lib/pam.d')
    for name in ('.ecryptfs/auto-mount', '.Private',
                 '.local/share/seeddesk/runtime/data/state', '.local/share/seeddesk/runtime/data/reports',
                 '.local/share/seeddesk/runtime/data/performance', '.local/share/seeddesk/runtime/data/application-crashes',
                 '.local/share/seeddesk/runtime/staged'):
        paths[str(home / name)] = False
    fixes = home / '.config/seeddesk/hardware-fixes'
    paths[str(fixes)] = True
    tree(paths, fixes)
    paths[str(home)] = False
    # Protected readers check every ancestor's ownership and mode. Ordinary
    # ancestor directory activity must not expire the cache.
    for path in list(paths):
        for parent in Path(path).parents:
            paths.setdefault(str(parent), False)
    return sorted(paths.items())


def process_identity(host=Path('/')):
    record = host / 'run/seeddesk/running-v1'
    try:
        fields = record.read_bytes()[:1025].splitlines()
        if len(fields) != 5:
            return None
        pid = int(fields[2])
        body = (host / f'proc/{pid}/stat').read_text()
        # CPU counters change on every query; only birth and liveness matter.
        return [pid, body.rsplit(') ', 1)[1].split()[19]]
    except (FileNotFoundError, ValueError, IndexError):
        return None


def local_nss(host=Path('/')):
    """Remote NSS changes have no local invalidator, so never cache those hosts."""
    try:
        text = (host / 'etc/nsswitch.conf').read_text()
        for database in ('passwd', 'group'):
            line = next(line for line in text.splitlines() if line.startswith(database + ':'))
            services = line.split(':', 1)[1].split('#', 1)[0].split()
            if not services or any(service not in ('files', 'systemd') for service in services):
                return False
        return True
    except (OSError, StopIteration):
        return False


# The unlock services the fixed spawner publishes, and their package templates.
UNLOCK_SERVICES = (
    ('seeddesk-unlock', 'default-service'),
    ('seeddesk-unlock-fingerprint', 'fingerprint-service'),
    ('seeddesk-unlock-security-key', 'security-key-service'),
)


def policy_cacheable(host=Path('/')):
    # The fixed policy reader accepts absolute, nested and bracket-quoted PAM
    # includes. Do not invent a second parser to follow them: nonstandard path
    # references keep the original check. Normal flat PAM stacks are all watched.
    import re
    # Each unlock service is overridden on its own; the helper's override
    # decision is existence only. A service nobody overrode is published from
    # its package template.
    paths = []
    for service, template in UNLOCK_SERVICES:
        if not any((host / directory / service).exists() or (host / directory / service).is_symlink()
                   for directory in ('etc/pam.d', 'usr/lib/pam.d')):
            paths.append(host / 'usr/lib/seeddesk/unlock' / template)
    if not paths:
        return True
    for directory in ('etc/pam.d', 'usr/lib/pam.d'):
        parent = host / directory
        if parent.is_dir():
            paths.extend(path for path in parent.iterdir() if path.is_file())
    for path in paths:
        if not path.exists():
            continue
        data = path.read_bytes()
        if len(data) > LIMIT:
            return False
        for line in data.splitlines():
            content = line.split(b'#', 1)[0]
            include = re.search(rb'(?i)(?:^|\s)(?:@include|include|substack)(?:\s|$)', content)
            if include and (b'/' in content or b'..' in content):
                return False
    return True


def snapshot(paths, *, host=Path('/')):
    return {
        'files': [[path, directory, metadata(Path(path), directory=directory)] for path, directory in paths],
        'mounts': (host / 'proc/self/mountinfo').read_text(),
        'process': process_identity(host),
    }


class Probe:
    def __init__(self, root: Path, tier: str, *, host=Path('/'), home=None):
        self.root = root.resolve()
        self.tier = tier
        self.host = host
        self.home = Path(pwd.getpwuid(os.geteuid()).pw_dir) if home is None else home
        self.path = self.root / '.artifacts' / f'root-work-cache-{tier}.json'
        self.before = None
        self.paths = None

    def load(self):
        """A missing, damaged or unreadable cache is simply a fresh check."""
        try:
            if not local_nss(self.host):
                return None
            cached = None
            try:
                with self.path.open('rb') as source:
                    cached = json.loads(source.read(LIMIT + 1))
                if cached['schema'] != SCHEMA or cached['root'] != str(self.root) or cached['tier'] != self.tier or cached['uid'] != os.geteuid() or cached['home'] != str(self.home):
                    cached = None
            except (OSError, ValueError, KeyError, TypeError):
                cached = None
            if cached is not None:
                paths = [(row[0], row[1]) for row in cached['inputs']['files']]
                current = snapshot(paths, host=self.host)
                status = cached['status']
                flags = ('due', 'package_due', 'pending', 'selected', 'policy_due')
                if current == cached['inputs'] and isinstance(status, dict) and all(isinstance(status.get(key), bool) for key in flags) and isinstance(status.get('reason'), str) and not any(status.get(key) for key in ('error', 'policy_due', 'pending')):
                    return status
            # A directory changed: discover new inputs before taking an answer.
            self.paths = dependencies(self.root, self.home, host=self.host)
            self.before = snapshot(self.paths, host=self.host)
        except (OSError, ValueError, KeyError, TypeError, AttributeError, IndexError, RuntimeError):
            self.before = None
        return None

    def save(self, status):
        # An unsuccessful policy/capability check may be a transient refusal.
        # Retry it rather than retaining it until a file changes.
        if self.before is None or status.get('error') or status.get('policy_due') or status.get('pending'):
            return
        try:
            if not status.get('package_due') and not policy_cacheable(self.host):
                return
            if snapshot(self.paths, host=self.host) != self.before:
                return
            document = {'schema': SCHEMA, 'root': str(self.root), 'tier': self.tier,
                        'uid': os.geteuid(), 'home': str(self.home),
                        'inputs': self.before, 'status': status}
            data = json.dumps(document, separators=(',', ':')).encode()
            if len(data) > LIMIT:
                return
            self.path.parent.mkdir(parents=True, exist_ok=True)
            # No fsync: this is disposable observation, never recovery state.
            import atomic_file
            with atomic_file.replacing(self.path, 'wb') as output:
                os.fchmod(output.fileno(), 0o600)
                output.write(data)
        except OSError:
            pass


def from_arguments(arguments, default_root):
    """Fast JSON path before the package modules are imported; parser still owns errors."""
    if os.geteuid() == 0 or '--json' not in arguments or '--fresh' in arguments:
        return None
    root, tier = default_root, 'install'
    iterator = iter(arguments)
    try:
        for argument in iterator:
            if argument == '--root':
                root = Path(next(iterator))
            elif argument == '--tier':
                tier = next(iterator)
            elif argument != '--json':
                return None
        if tier not in ('install', 'development'):
            return None
        return Probe(root, tier)
    except (StopIteration, OSError, ValueError, KeyError, RuntimeError):
        return None
