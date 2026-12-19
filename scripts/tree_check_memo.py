"""A tree check's pass, kept for the exact tree it passed for.

Every gate starts with the tree check (`scripts/test_jobs.py check`): the job
definitions, every `tjm.json` and every rule of the repository over every
file. It takes most of a minute and hundreds of processor seconds, the same
for a tree a gate checked minutes before. A caller that names the shared
tree-check cache (`<common>/seeddesk/tree-check-cache/`, which
`SEEDDESK_TREE_CHECK_CACHE` names to a gate; `check --kept STORE`:
`scripts/test-all.sh` for every gate, the Full Repository diagnostic's
`TreeCheck`) keeps each pass there, below
`tree-checks/`, under the digest of everything the check's verdict reads
(`key`). A later check whose key is the same says so (`KEPT_WORDS`) and passes
without scanning. The Flake Gate's check (`scripts/flake_gate.py run`, `check
--kept STORE --take-only`) takes such a pass but keeps none: before its check,
its program asks git whether the checkout is clean and reads its flake
proofs, which no key holds, so the guard would refuse every pass it kept.
`make tree-check` by hand names no store: it always scans, and says nothing
new.

What the verdict reads, and so what the key holds:

- every file the checkout's working tree lists (what `WorkingTree` lists:
  tracked and untracked, unignored), each with its path, its kind (file or
  link), whether it is executable, a link's target and its whole content; the
  same for every asset repository the host composes into it
  (`with_repositories`), by name and base commit, in the host's order;
- every entry below `scripts/` and `tests/vm/` that the tree does not list
  and Python could import (`UNLISTED_SUFFIXES`, and every directory a package
  could be): the check imports from `scripts/`, its VM registry probe from
  both. The check's own code and data are files of the tree; when the check
  runs another checkout's scripts, that checkout's files and its importable
  unlisted entries are part of the key as well (`checker`);
- the interpreter that runs the check and its capability probe, and the one
  that runs its VM registry probe (`PROBE_INTERPRETER`): version, path and
  content;
- the base the check compares changed files with, as
  `gate_plan.composed_base` reads it: none, or its commit and every
  file of the composed base tree by blob. The check reads it once and hands
  that same base to the key, to its comparison and to the key's second reading;
- which composed repositories are left as their bases had them (a clean
  checkout whose HEAD holds its base's tree: `unused_dependencies.
  unchanged_repositories`), which the unused-dependency rule leaves out and
  their working files cannot show. The check reads that once too, and hands
  it to both readings of the key and to the rule.

The code it ran. No bytecode of the checkout reaches the verdict: the check
runs as a program that compiles every module from its source into an empty
private bytecode directory (`sys.pycache_prefix`), by a loader that records
the digest of each source it compiled (`COMPILED_SOURCE`; the `__main__`
beginning of `test_jobs.py` and `flake_gate.py`, which then run as such a
module themselves); its registry probe compiles into another empty directory
(`-X pycache_prefix`), and its capability probe runs in a copy of the tree's
sources. A pass is taken or kept only when every module this process loaded
from the checkout or the checker was compiled by that loader from exactly the
source the key read (`_code_refused`): code that changed after the check had
imported it, or bytecode loaded in its place, keeps nothing. The interpreter's
flags and `-X` options are in the key (`-O` strips assertions). A repository,
SeedDesk's or a composed one, with replacement objects (`refs/replace/`,
`GIT_REPLACE_REF_BASE`) gets no key: one object id would read differently for
different callers.

What it read outside the key. Nothing else reaches the verdict: no file outside
the key, clock, host name, user, working directory, or environment variable
other than those whose effect the key already holds (the asset repositories
the host names, the base declarations, and Git's, through the listing). A rule
added later could read one, so the beginning of `test_jobs.py` installs
`guard`, an audit hook its scan workers inherit: every file the check opens or lists,
every program it runs and every network reach is noted, git's runs with their
directory (where the run began, joined with a relative one), arguments and
the functions that ran them. A check keeps no pass, and says why
(`_inputs_refused`, `REFUSED_WORDS`), when it read anything but what its key
read, the kept passes' directory, its own temporary and bytecode directories,
the host's list of asset repositories, the interpreter's standard library (not
the package directories below it) and `/dev/null`; when it listed a directory
other than those, or one below `scripts/` and `tests/vm/` other than through
the key's own walk or the import system's search; when it ran git for anything
but the answers its key holds (`_git_declared`: the base's tree and objects by
its commit, from anywhere; the listings, the replacement objects, the base's
resolution and whether a composed repository is left as its base had it, only
as the check's own readings take them, never from a rule or a step of the
scan), or any other program but its two probes; when any of its processes
loaded a module from neither the standard library nor the checkouts (the
check's own by its `sys.modules`, a scan worker's by the import system's event
for an extension module and by the open of any other); or when a note was lost
in any of its processes. The guard changes no verdict: such a check scans every
time, and `make tree-check`, which keeps nothing, reaches the verdict a gate
reaches.

What the guard cannot see, which the check must not use to decide: a file's or
a directory's metadata (`os.stat`, `Path.exists`, `os.access`, `os.readlink`,
`shutil.which` raise no audit event); a module's absence (the import system's
search is exempt); the host's name, `sqlite3`, `ctypes` and other calls whose
events it does not watch; a listing without a path; an open relative to a
directory descriptor, which it names by the working directory instead; and
what the two probes read, each a program of its own that imports only listed
modules of the tree today (the recipe probe refuses the host's identity
itself). Environment variables cannot be audited either:
`tests/vm/test_tree_check_memo.py` records which the check of this repository
reads and holds them to a known list, and holds the check to the rest.

When it is read. The key is read before the check reads anything else of the
tree, and again, of a fresh listing, after it. Each reading also notes how
every file, link and directory it read stood (device, inode, size, mode,
modification and change time: `Key.observed`, which is no part of the digest,
as it differs between checkouts of one tree). Only a pass whose two readings
hold the same key and found everything standing as it stood is kept: a tree
that changed while it was checked, an entry gone while either reading read it
among those, keeps nothing and says so, even where the change was undone
before the second reading (the kernel gives a file changed after its
change time was read a new one; ext4, xfs, btrfs and tmpfs do since Linux
6.13). What git answers of the base and of each composed repository (HEAD,
the index, a branch) is read once, before the key, and the key holds the answer
the check decides by: a change of it while the check runs, undone or not,
changes neither. A module of the check may read a file as it is imported,
before the key's first reading (a check reads its job states
lazily now, but the class stays open to the next rule): so nothing the key
read may have changed once the check began, that is, since its private
bytecode directory was made (`_changed_since_start`), or nothing is taken or
kept.

Where change times are coarse, these readings are weaker. With ticks of 10 ms
or less an undone change goes unseen only if it lands in the tick of the
file's last change before the first reading, which a scan of milliseconds
makes rare; on filesystems whose times have a granularity of a second or more,
and on sshfs, whose change time is the settable modification time and whose
inode numbers need not stay, an undone change can go unseen. Every checkout
here lies on ext4; nothing refuses keeping by filesystem type.

A file that is not a regular file once opened (a link to a device, a
directory or a FIFO), or larger than `MAX_KEYED_BYTES`, gives no key: the
check scans, and says why (`REFUSED_WORDS`; `NOT_TAKEN_WORDS` where it only
takes). A document is taken only when it is a regular file, its format,
its digest and its whole key equal the ones computed now; anything else is a
miss and the check scans. Who wrote a document and when are information,
never key. The store keeps the `MAX_KEPT` most recently used documents; an
evicted one is a miss. Writing is atomic (`atomic_file`), so two gates
keeping the same pass at once leave one whole document. The store is the
tree-check cache, apart from SDScheduler's proofs: gates, the merge manager
and canonical write it, and tests never see it (TESTING.md, "The proof
store").
"""

from __future__ import annotations

import contextlib
from dataclasses import dataclass, field
from datetime import datetime, timezone
import hashlib
import json
import os
from pathlib import Path
import stat
import sys
from typing import Iterable, Iterator, Mapping

import atomic_file

#: The form of a kept document and of its key. A change to either takes a new number, which every key holds.
MEMO_FORMAT = 4
#: Where in the tree-check cache kept passes lie.
DIRECTORY = "tree-checks"
#: Advisory flock inside `DIRECTORY` serializing full tree-check scans across concurrent gates.
SCAN_LOCK = ".scan.lock"
#: The chat and attempt of one acquisition, paired with its lock context by nonce.
SCAN_GATE = ".scan.gate"
#: How many kept passes the store holds, the most recently used; adding one beyond removes the least recently used.
MAX_KEPT = 256
#: A kept document is small: its key and a few words. A larger file is no document of this store.
MAX_DOCUMENT_BYTES = 64 * 1024
#: The largest file a key reads whole (sixteen times the largest file the repository holds): a larger one, which
#: the check itself reads only in part, gives no key and the check scans.
MAX_KEYED_BYTES = 256 * 1024 * 1024
#: The interpreter the VM registry probe runs (`test_job_coverage.read_registry`); the check's own and its
#: capability probe's is `sys.executable`.
PROBE_INTERPRETER = "/usr/bin/python3"
#: Where the check and its registry probe import from, below the tree.
IMPORTED_DIRECTORIES = ("scripts", "tests/vm")
#: Runtime cache/artifact directories below `IMPORTED_DIRECTORIES` that are never Python packages and
#: may be written concurrently by running VM jobs while a gate's tree check runs.
IGNORED_UNLISTED_DIRS = frozenset({"tests/vm/cache", "tests/vm/artifacts"})
#: The unlisted files Python could import there: sources, sourceless bytecode beside them, extension modules.
#: Bytecode below `__pycache__` is never read (the module docstring) and is left out.
UNLISTED_SUFFIXES = (".py", ".pyc", ".so")
#: The attribute the check's loader sets on the loader of each module it compiled from source: the source's
#: SHA-256 (the `__main__` beginning of `scripts/test_jobs.py` and `scripts/flake_gate.py`).
COMPILED_SOURCE = "compiled_source"
#: The scripts this check runs from; their checkout is the checker.
SCRIPTS = Path(__file__).resolve().parent
#: What a check that takes a kept pass says before the line a full scan ends with.
KEPT_WORDS = "Tree check: kept pass for this exact tree ({short})."
#: What a check that scanned with a store says, on standard error, when it kept no pass.
REFUSED_WORDS = "Tree check: no pass was kept for this tree: {reason}."
#: What a check that only takes a pass (`KeptPasses.takes`) says there when it could take none it would have.
NOT_TAKEN_WORDS = "Tree check: no kept pass was taken for this tree: {reason}."
#: Why a check whose tree changed while it was checked keeps nothing (`REFUSED_WORDS`).
CHANGED = "the tree changed while it was checked"
#: `key`'s `base` when the caller hands none: the key reads it as the check would.
READ = object()


class KeyUnavailable(RuntimeError):
    """What the verdict reads could not all be read: nothing is taken or kept."""


class TreeChanged(KeyUnavailable):
    """An entry of the tree went while the key read it: the tree changed while it was checked."""


@dataclass(frozen=True)
class Key:
    document: dict
    digest: str
    #: How each file, link and directory the key read stood when it was read, by its path: a file's content digest,
    #: its identity (device, inode, size, mode, modification and change time) and a link's own; a directory's
    #: identity. What `KeptPasses.keep` compares between the two readings, and the sources `_code_refused` holds
    #: the loaded modules to. No part of the digest: it differs between checkouts of one tree.
    observed: Mapping[str, tuple] = field(default_factory=dict, compare=False, repr=False)
    #: What the git runs whose answers the key holds may name (`_git_declared`): the checkout, the checker, each
    #: composed repository's checkout with its base, and the base. No part of the digest either.
    facts: Mapping[str, object] = field(default_factory=dict, compare=False, repr=False)

    @property
    def short(self) -> str:
        return self.digest[:12]


def _canonical(document: object) -> bytes:
    return json.dumps(document, sort_keys=True, separators=(",", ":"), ensure_ascii=True).encode("ascii")


def _identity(metadata: os.stat_result) -> tuple:
    return (metadata.st_dev, metadata.st_ino, metadata.st_size, metadata.st_mode, metadata.st_mtime_ns,
            metadata.st_ctime_ns)


class _Reading:
    """One reading of what the verdict reads: the key's parts, and how each thing read stood (`Key.observed`)."""

    def __init__(self) -> None:
        self.observed: dict[str, tuple] = {}
        self.directories: set[tuple[int, int]] = set()

    def regular(self, path: str, what: str, link: tuple | None = None, *, entry: bool = True) -> tuple[bool, str]:
        """Whether the file at `path`, opened as the check opens it (through a link), is executable, and its
        content's digest. Anything not a regular file once opened, or larger than `MAX_KEYED_BYTES`, gives no key.
        Its identity is read after its content, so a change while it was read shows in the second reading. An
        `entry` of the tree, no link, gone since it was listed is a change of the tree (`TreeChanged`); a link to
        nothing stands as it stood."""
        try:
            descriptor = os.open(path, os.O_RDONLY | os.O_NONBLOCK | os.O_CLOEXEC)
        except FileNotFoundError as error:
            if entry and link is None:
                raise TreeChanged(f"{what} went while it was read") from None
            raise KeyUnavailable(f"{what} cannot be read: {error}") from None
        except OSError as error:
            raise KeyUnavailable(f"{what} cannot be read: {error}") from None
        try:
            metadata = os.fstat(descriptor)
            if not stat.S_ISREG(metadata.st_mode):
                raise KeyUnavailable(f"{what} is no regular file")
            if metadata.st_size > MAX_KEYED_BYTES:
                raise KeyUnavailable(f"{what} is larger than {MAX_KEYED_BYTES} bytes")
            digest = hashlib.sha256()
            while chunk := os.read(descriptor, 1024 * 1024):
                digest.update(chunk)
            metadata = os.fstat(descriptor)
        except OSError as error:
            raise KeyUnavailable(f"{what} cannot be read: {error}") from None
        finally:
            os.close(descriptor)
        self.observed[path] = (digest.hexdigest(), _identity(metadata), link)
        return bool(metadata.st_mode & 0o111), digest.hexdigest()

    def entry(self, top: Path, path: str) -> list:
        """One file: its path, whether it is a link (and to what), whether it is executable, and its content."""
        full = os.path.join(top, path)
        try:
            metadata = os.lstat(full)
            link = os.readlink(full) if stat.S_ISLNK(metadata.st_mode) else None
        except FileNotFoundError:
            raise TreeChanged(f"{path} went while it was read") from None
        except OSError as error:
            raise KeyUnavailable(f"{path} cannot be read: {error}") from None
        executable, content = self.regular(full, path, None if link is None else _identity(metadata))
        return [path, link, executable, content]

    def files(self, top: Path, paths: Iterable[str]) -> dict:
        digest, count = hashlib.sha256(), 0
        for path in paths:
            digest.update(_canonical(self.entry(top, path)) + b"\n")
            count += 1
        return {"files": count, "digest": digest.hexdigest()}

    def unlisted(self, top: Path, listed: Mapping[str, object]) -> dict:
        """Every entry below `IMPORTED_DIRECTORIES` of `top` that is not listed and Python could import: a file
        with an importable name and suffix, or a directory whose name a package could have."""
        digest, count = hashlib.sha256(), 0
        for directory in IMPORTED_DIRECTORIES:
            pending = [directory]
            while pending:
                relative = pending.pop()
                full = os.path.join(top, relative)
                try:
                    with os.scandir(full) as listing:
                        entries = sorted(listing, key=lambda entry: entry.name)
                    metadata = os.stat(full)
                except FileNotFoundError:
                    if relative == directory:
                        self.observed[full] = ("absent",)  # a tree without it: nothing there to import
                        continue
                    raise TreeChanged(f"{relative} went while it was read") from None
                except OSError as error:
                    raise KeyUnavailable(f"{relative} cannot be listed: {error}") from None
                if (metadata.st_dev, metadata.st_ino) in self.directories:
                    raise KeyUnavailable(f"{relative} is a directory reached twice")
                self.directories.add((metadata.st_dev, metadata.st_ino))
                self.observed[full] = ("directory", _identity(metadata))
                for entry in entries:
                    path = f"{relative}/{entry.name}"
                    if path in IGNORED_UNLISTED_DIRS:
                        continue
                    stem = entry.name.split(".", 1)[0]
                    if not stem.isidentifier() or entry.name == "__pycache__":
                        continue
                    if entry.is_dir(follow_symlinks=True) and "." not in entry.name:
                        if path not in listed:
                            digest.update(_canonical([path, "directory"]) + b"\n")
                            count += 1
                        pending.append(path)
                    elif entry.name.endswith(UNLISTED_SUFFIXES) and path not in listed:
                        digest.update(_canonical(self.entry(top, path)) + b"\n")
                        count += 1
        return {"entries": count, "digest": digest.hexdigest()}

    def interpreter(self, path: str) -> dict:
        real = os.path.realpath(path)
        _executable, content = self.regular(real, f"the interpreter {real}", entry=False)
        return {"path": real, "content": content}


def _semantics() -> dict:
    """What of the interpreter's flags and options changes what the check's code does: `-O` strips
    assertions, `-b`, `-W`, `-X dev` and an integer string limit can turn a reading into an error, and the default
    text and file name encodings decide how a file read without one is decoded. The rest (`-I`, `-B`, `-E`, the
    locale's own name) changes none of it, and is left out so that every caller of one tree keeps one key."""
    import codecs
    import locale
    encoding = "utf-8" if sys.flags.utf8_mode else locale.getencoding()
    return {"optimize": sys.flags.optimize, "bytes_warning": sys.flags.bytes_warning,
            "int_max_str_digits": sys.flags.int_max_str_digits, "dev_mode": bool(sys.flags.dev_mode),
            "warnings": list(sys.warnoptions), "options": sorted([str(name), repr(value)]
                                                                for name, value in sys._xoptions.items()),
            "text_encoding": codecs.lookup(encoding).name, "file_names": sys.getfilesystemencoding()}


def _replacements(root: Path, environment: Mapping[str, str]) -> str | None:
    from test_job_model import git
    if environment.get("GIT_REPLACE_REF_BASE"):
        return "Git reads replacement objects from GIT_REPLACE_REF_BASE"
    if git(root, "for-each-ref", "--count=1", "--format=%(refname)", "refs/replace/").strip():
        return "the repository holds replacement objects (refs/replace/)"
    return None


def key(root: Path, tree, *, environment: Mapping[str, str] | None = None, checker: Path | None = None,
        base=READ, unchanged=READ) -> Key:
    """The key of the check of `tree`, the working tree of `root` as the check composes it
    (`with_repositories(root, WorkingTree(root), side="working")`). `checker` is the checkout whose
    scripts run the check (this file's); `base` the `gate_plan.ComposedBase` the check compares with, or
    None, and `unchanged` the composed repositories it takes as left as their bases had them
    (`unused_dependencies.unchanged_repositories`), each as the check read it (read here when not handed). Raises
    `KeyUnavailable` when any of it cannot be read."""
    from test_job_model import CompositeTree, WorkingTree

    values = os.environ if environment is None else environment
    root = Path(os.path.realpath(root))
    checker = Path(os.path.realpath(SCRIPTS.parent if checker is None else checker))
    refused = _replacements(root, values)
    if refused is not None:
        raise KeyUnavailable(refused)
    if isinstance(tree, CompositeTree):
        seeddesk, parts = tree.seeddesk, list(tree.parts.values())
    else:
        seeddesk, parts = tree, []
    if not isinstance(seeddesk, WorkingTree) or Path(os.path.realpath(seeddesk.root)) != root:
        raise KeyUnavailable("the check reads no working tree of this checkout")
    for repository, _part in parts:
        refused = _replacements(Path(repository.checkout), values)
        if refused is not None:
            raise KeyUnavailable(f"asset repository {repository.name}: {refused}")
    if base is READ:
        from gate_plan import composed_base
        base = composed_base(root, environment, repositories=tuple(repository for repository, _ in parts))
    reading = _Reading()
    repositories = []
    for repository, part in parts:
        if not isinstance(part, WorkingTree):
            raise KeyUnavailable(f"asset repository {repository.name} is not read from its working tree")
        repositories.append({"name": repository.name, "base": repository.base,
                             **reading.files(Path(os.path.realpath(part.root)), part.files())})
    listed = seeddesk.files()
    if checker == root:
        # The checker's own files are the tree's when it checks itself, as every gate does.
        checking = "tree"
    else:
        own = WorkingTree(checker).files()
        checking = {**reading.files(checker, own), "unlisted": reading.unlisted(checker, own)}
    # Whether each composed repository is left as its base had it, which the unused-dependency rule decides by
    # (`unused_dependencies.unchanged_repositories`): its working files alone cannot say it.
    if unchanged is READ:
        from unused_dependencies import unchanged_repositories
        unchanged = unchanged_repositories(tree)
    document = {
        "format": MEMO_FORMAT,
        "interpreter": {"version": sys.version, "check": reading.interpreter(sys.executable),
                        "registry_probe": reading.interpreter(PROBE_INTERPRETER),
                        "semantics": _semantics()},
        "base": None if base is None else {
            "commit": base.commit, "files": hashlib.sha256(_canonical(sorted(base.files.items()))).hexdigest()},
        "tree": reading.files(root, listed),
        "unlisted": reading.unlisted(root, listed),
        "repositories": repositories,
        "unchanged_repositories": sorted(unchanged),
        "checker": checking,
    }
    facts = {"root": os.fspath(root), "checker": os.fspath(checker), "base": None if base is None else base.commit,
             "checkouts": {os.path.realpath(repository.checkout): repository.base for repository, _part in parts}}
    return Key(document, hashlib.sha256(_canonical(document)).hexdigest(), reading.observed, facts)


def _code_refused(observed: Mapping[str, tuple], checkouts: Iterable[Path]) -> str | None:
    """Why the code this process ran may not be the code the key holds, or None: every module it loaded from below
    `checkouts` must have been compiled by the check's loader (`COMPILED_SOURCE`) from exactly the source the key
    read. A module loaded from bytecode, or by another loader, or changed after it was compiled, refuses."""
    tops = tuple(os.path.realpath(checkout) + os.sep for checkout in checkouts)
    for name, module in list(sys.modules.items()):
        spec = getattr(module, "__spec__", None)
        origin = getattr(spec, "origin", None)
        # A file's origin is its absolute path; a built-in or frozen module's is a word, which names no file.
        if not isinstance(origin, str) or not os.path.isabs(origin):
            continue
        if not (os.path.normpath(origin).startswith(tops) or os.path.realpath(origin).startswith(tops)):
            # Code from neither the checkouts nor the standard library, loaded once the check had begun (an extension
            # module loads with no open the guard could note), is an input no key holds.
            if (_startup_modules is not None and name not in _startup_modules
                    and not _standard(os.path.realpath(origin))):
                return f"{name} was loaded from {origin}, outside the standard library and the checkouts"
            continue
        compiled = getattr(getattr(spec, "loader", None), COMPILED_SOURCE, None)
        seen = observed.get(os.path.normpath(origin))
        if compiled is None or seen is None or seen[0] != compiled:
            return f"{spec.name} ran from {origin}, not from the source the key read"
    return None


def _changed_since_start(observed: Mapping[str, tuple]) -> str | None:
    """Why something the key read may have changed once this check had begun, or None. A module of the check may read
    a file of the checkout as it is imported, before the key's first reading: a change after that and before the
    key is seen by neither reading. So every file, link and directory the key read must have last changed before
    the check's private bytecode directory was made, which its program's beginning makes before it imports anything
    of the checkout; `guard` reads that moment once, so nothing written there later moves it. Both change times
    follow the kernel's realtime clock: a step of that clock backwards between the start and a change would hide the
    change."""
    began = _began
    if began is None:
        prefix = sys.pycache_prefix
        if not prefix:
            return "the check runs without its private bytecode directory"
        try:
            began = os.stat(prefix).st_ctime_ns
        except OSError:
            return "the check's private bytecode directory is gone"
    for path, seen in observed.items():
        for identity in seen[1:]:
            if isinstance(identity, tuple) and len(identity) == 6 and identity[5] >= began:
                return f"{path} changed once the check had begun"
    return None


#: The audit events by which a process reads, lists, loads, runs or reaches anything (`guard`).
_WATCHED = frozenset({"open", "os.listdir", "os.scandir", "import", "subprocess.Popen", "os.exec", "os.posix_spawn",
                      "os.spawn", "os.system", "os.startfile", "socket.connect", "socket.bind", "socket.getaddrinfo",
                      "socket.sendto", "urllib.Request", "tempfile.mkdtemp", "tempfile.mkstemp"})
#: How many of the functions that ran a program a note holds (`_callers`): enough for the deepest chain a declared
#: git run has (`_git_declared`), the check's own frame included.
_CALLERS = 8
#: The descriptor of the unnamed file this process and its forked scan workers append what they reach to (`guard`).
_inputs: int | None = None
_inputs_file = None
#: Whether a note could not be written: what was reached is then unknown, and nothing is kept.
_lost = False
#: A pipe every process of the check shares, which a process whose note could not be written writes a byte to.
_lost_signals: tuple[int, int] | None = None
#: When the check began: its private bytecode directory's change time, read once by `guard`.
_began: int | None = None
#: The modules the interpreter had loaded before the check began, `guard` noted: its own start, never the check's.
_startup_modules: frozenset[str] | None = None
#: The interpreter's standard library (which moves with the interpreter the key holds), the one fixed place a check may
#: read without a key holding it, apart from `/dev/null`; the package directories below it are not part of it.
_HOST: tuple[str, ...] = ()
_PACKAGES: tuple[str, ...] = ()


def _standard(path: str) -> bool:
    return path.startswith(_HOST) and not path.startswith(_PACKAGES)


def guard(*, notes: bool = True) -> None:
    """Note everything this process, and every scan worker it forks, reads, lists, runs or reaches outside the host's
    fixed places (`_HOST`), so that a check that read anything outside what its key holds keeps no pass
    (`_inputs_refused`). Installed by the beginning of `test_jobs.py` and `flake_gate.py` as programs, before they
    import anything of the checkout but this module; an audit hook stays for the process's life and a fork inherits
    it. It changes no verdict: a rule that reads an outside input is scanned every time. Without `notes` (the Flake
    Gate, whose check only takes a pass: its program reads what no key holds) it reads only what a pass taken is held
    to, when the check began and which modules the interpreter had loaded, and notes nothing: a pass kept there
    would be refused."""
    global _inputs, _inputs_file, _HOST, _PACKAGES, _lost_signals, _began, _startup_modules
    if _startup_modules is not None:
        return
    import tempfile
    # Where `os` was loaded from is the standard library (its extension modules below it); read from the module
    # itself, never from the environment, which `sysconfig` would read.
    standard = os.path.realpath(os.path.dirname(os.__file__)) + os.sep
    _HOST = (standard,)
    _PACKAGES = (standard + "dist-packages" + os.sep, standard + "site-packages" + os.sep)
    if sys.pycache_prefix:
        try:
            _began = os.stat(sys.pycache_prefix).st_ctime_ns
        except OSError:
            _began = None
    _startup_modules = frozenset(sys.modules)
    if not notes:
        return
    _lost_signals = os.pipe2(os.O_NONBLOCK | os.O_CLOEXEC)
    _inputs_file = tempfile.TemporaryFile()
    _inputs = _inputs_file.fileno()
    sys.addaudithook(_note)


def _callers(frame) -> list[str]:
    """The functions that ran a program, innermost first, as "file:qualified name" ("test_job_model.py:
    WorkingTree.__init__"), past `subprocess` and the one helper every git run of the check goes through
    (`test_job_model.git`)."""
    found = []
    while frame is not None and len(found) < _CALLERS:
        code = frame.f_code
        name = os.path.basename(code.co_filename)
        if name != "subprocess.py" and not (name == "test_job_model.py" and code.co_name == "git"):
            found.append(f"{name}:{getattr(code, 'co_qualname', code.co_name)}")
        frame = frame.f_back
    return found


def _note(event: str, arguments: tuple) -> None:
    if event not in _WATCHED or _inputs is None:
        return
    try:
        if event in ("open", "os.listdir", "os.scandir"):
            target = arguments[0] if arguments else None
            if target is None or isinstance(target, int):
                return  # a descriptor: what it names was opened, and noted, before
            target = os.fsdecode(os.fspath(target))
            if target.startswith("<") and target.endswith(">"):
                return  # a name source text was compiled under ("<unknown>"), which a warning's display looks up
            caller = sys._getframe(1).f_code
            if caller.co_name.startswith("_rmtree") and caller.co_filename.endswith(os.sep + "shutil.py"):
                return  # removing a directory, by names relative to its descriptor: nothing is read
            if not target.startswith(os.sep):
                target = os.path.join(os.getcwd(), target)
            if _standard(target) or target == os.devnull:
                return
            # Only the acquisition diagnostic reads our process start ticks. The same read
            # by a rule is still an unkeyed input and must prevent keeping a pass.
            if event == "open" and target.startswith("/proc/") and target == f"/proc/{os.getpid()}/stat":
                callers = _callers(sys._getframe(1))
                if ("lock_context.py:acquisition_context" in callers
                        and "tree_check_memo.py:KeptPasses._publish_scan" in callers):
                    return
            if event != "open" and caller.co_filename.startswith("<frozen importlib"):
                return  # the import system looking for a module: one it finds there is opened, and that is noted
            listed_by_key = event != "open" and caller.co_name == "unlisted" and caller.co_filename == __file__
            line = ["read" if event == "open" else "list", target, "key" if listed_by_key else ""]
        elif event == "import":
            # The import system names the file only of an extension module, which loads with no open to note; a
            # module from source or bytecode is opened, and that is noted. So in a scan worker too, whose modules
            # never reach the check's own `sys.modules` (`_code_refused`).
            if len(arguments) < 2 or arguments[1] is None:
                return
            target = os.path.join(os.getcwd(), os.fsdecode(os.fspath(arguments[1])))
            if _standard(os.path.realpath(target)):
                return
            line = ["load", target, ""]
        elif event in ("tempfile.mkdtemp", "tempfile.mkstemp"):
            line = ["temporary", os.fsdecode(os.fspath(arguments[0])), ""]
        elif event == "subprocess.Popen":
            executable, argv = arguments[0], [os.fsdecode(os.fspath(part)) for part in (arguments[1] or ())]
            program = os.fsdecode(os.fspath(executable)) if executable else (argv[0] if argv else "")
            if os.path.basename(program) == "git":
                # Where git runs and what it is asked, and which functions asked: only answers the key holds count.
                # A relative directory is the run's own, joined as git joins it, never where the note is judged.
                rest = argv[1:]
                directory = os.getcwd()
                if len(arguments) > 2 and arguments[2]:
                    directory = os.path.join(directory, os.fsdecode(os.fspath(arguments[2])))
                while rest[:1] == ["-C"] and len(rest) > 1:
                    directory, rest = os.path.join(directory, rest[1]), rest[2:]
                line = ["git", directory, rest, _callers(sys._getframe(1))]
            else:
                code = argv[argv.index("-c") + 1] if "-c" in argv[:-1] else ""
                line = ["run", program,
                        hashlib.sha256(code.encode("utf-8", "surrogateescape")).hexdigest() if code else ""]
        else:
            line = ["reach", event, ""]
    except Exception:  # noqa: BLE001 - what cannot be named is noted as such, and keeps nothing
        line = ["unreadable", event, ""]
    global _lost
    try:
        os.write(_inputs, (json.dumps(line) + "\n").encode("ascii"))
    except Exception:  # noqa: BLE001 - never into what is being audited: a lost note keeps nothing instead
        _lost = True
        try:
            os.write(_lost_signals[1], b"!")  # so that the check's own process learns it from a scan worker too
        except Exception:  # noqa: BLE001 - a full pipe already says so
            pass


def _probes() -> dict[str, str]:
    """The two programs the check runs beside git, by the digest of the code they are handed: the VM registry probe
    and the capability recipe probe, each of which runs only listed sources of the tree (the module docstring)."""
    import test_capabilities
    import test_job_coverage
    return {hashlib.sha256(code.encode()).hexdigest(): name for name, code in (
        ("the VM registry probe", test_job_coverage.REGISTRY_PROBE),
        ("the capability recipe probe", test_capabilities.RECIPE_PROBE))}


#: The functions whose own readings a listing may serve: the check's composition of the tree it checks
#: (`test_jobs.check`) and the key's two readings (the second from `KeptPasses.keep`).
_LISTING_READERS = frozenset({"test_jobs.py:check", "tree_check_memo.py:key", "tree_check_memo.py:KeptPasses.keep"})


def _entry(callers: list, helpers: tuple[str, ...]) -> tuple[list, str | None]:
    """The innermost `callers` that are functions of the files `helpers` names ("gate_plan.py:"), and the
    function that called the outermost of them, or None."""
    inner = []
    for caller in callers:
        if not caller.startswith(helpers):
            return inner, caller
        inner.append(caller)
    return inner, None


def _git_declared(directory: str, arguments: list, callers: list, facts: Mapping[str, object]) -> bool:
    """Whether a git run is one whose answer the key holds, from the functions that ran it (innermost first, as
    `_callers` records them). Content git names by an id the key holds may be asked by anyone: the base's tree and
    objects by the base's own commit (`CommitTree`). An answer that moves with a repository's state is held only as
    the check's own readings took it: the listing of the checkout, the checker or a composed repository
    (`WorkingTree`), made by the check as it composes its tree and by the key's two readings; the replacement
    objects, which give no key (`_replacements`); and, read once by the check, which hands each answer to the key's
    readings and to what decides by it (`test_jobs.check`), the base the checkout's declarations name, or a linked
    worktree that declares none finds (`gate_plan.composed_base`), and whether a composed repository is left
    as its base had it
    (`unused_dependencies.unchanged_repositories`). The same command from anywhere else, a rule or a step of the
    scan above all, may see a state neither reading saw. Any other run asks git for something no key holds:
    history, the index, configuration, another repository, the network."""
    real = os.path.realpath(directory) if directory else ""
    root, checker = facts.get("root"), facts.get("checker")
    checkouts = dict(facts.get("checkouts") or {})
    called = set(callers)
    if arguments == ["ls-files", "-z", "--cached", "--others", "--exclude-standard"]:
        inner, entry = _entry(callers, ("test_job_model.py:",))
        return (real in {root, checker, *checkouts} and inner[:1] == ["test_job_model.py:WorkingTree.__init__"]
                and set(inner[1:]) <= {"test_job_model.py:with_repositories"} and entry in _LISTING_READERS)
    if arguments == ["for-each-ref", "--count=1", "--format=%(refname)", "refs/replace/"]:
        return real in {root, *checkouts} and callers[:2] == ["tree_check_memo.py:_replacements",
                                                              "tree_check_memo.py:key"]
    if arguments[:4] == ["ls-tree", "-r", "-z", "--full-tree"] and len(arguments) == 5:
        bases = {**checkouts, root: facts.get("base")}
        return (real in bases and bases[real] is not None and arguments[4] == bases[real]
                and "test_job_model.py:CommitTree.__init__" in called)
    if arguments == ["cat-file", "--batch"]:
        # It names only objects of a `CommitTree`, whose own listing is judged above.
        return real in {root, *checkouts} and "test_job_model.py:CommitTree.read_many" in called
    # The base's resolution. A linked worktree that declares no base finds its own where its HEAD meets what the
    # primary checkout stands on, whose HEAD it reads through the repository's common directory (`--git-dir`,
    # `symbolic-ref`): whatever it asks there decides only which base it is, which the key holds.
    command = arguments[1:] if arguments[:1] and arguments[0].startswith("--git-dir=") else arguments
    if command[:1] in (["rev-parse"], ["merge-base"], ["symbolic-ref"]) and real == root:
        inner, entry = _entry(callers, ("gate_plan.py:",))
        if ("gate_plan.py:resolve_base" in inner and inner[-1:] == ["gate_plan.py:composed_base"]
                and entry == "test_jobs.py:check"):
            return True
    if real in checkouts and checkouts[real] is not None:
        if arguments == ["rev-parse", "HEAD^{tree}", f"{checkouts[real]}^{{tree}}"]:
            return callers[:2] == ["unused_dependencies.py:unchanged_repositories", "test_jobs.py:check"]
        if arguments == ["status", "--porcelain", "--untracked-files=normal"]:
            return callers[:3] == ["test_job_model.py:repository_is_clean",
                                   "unused_dependencies.py:unchanged_repositories", "test_jobs.py:check"]
    return False


def _inputs_refused(observed: Mapping[str, tuple], kept: Path | Iterable[Path],
                    facts: Mapping[str, object] | None = None) -> str | None:
    """Why this check read, listed, loaded, ran or reached something its key does not hold, or None (`guard`): every
    file it read must be one the key read, or lie in the kept passes' directory `kept`, its private bytecode directory
    or a temporary directory it made; every directory it listed must be one of those, or one the key listed itself;
    every extension module it loaded from outside the standard library one the key read; every git run must be
    declared (`_git_declared`, by `facts`), and every other program one of the two probes run by an interpreter the
    key holds; nothing may reach the network."""
    if _inputs is None:
        return "the check ran without the guard of what it reads"
    if _lost:
        return "a note of what it read was lost"
    if _lost_signals is not None:
        try:
            if os.read(_lost_signals[0], 1):
                return "a note of what a scan worker read was lost"
        except BlockingIOError:
            pass
    facts = facts or {}
    noted = []
    size = os.fstat(_inputs).st_size
    for raw in os.pread(_inputs, size, 0).splitlines():
        noted.append(json.loads(raw))
    places = [os.path.realpath(place) + os.sep for place in ([kept] if isinstance(kept, (str, os.PathLike)) else kept)]
    if sys.pycache_prefix:
        places.append(os.path.realpath(sys.pycache_prefix) + os.sep)
    places += [os.path.realpath(note[1]) + os.sep for note in noted if note[0] == "temporary"]
    places = tuple(places)
    interpreters = {os.path.realpath(sys.executable), os.path.realpath(PROBE_INTERPRETER)}
    # The host's list of the asset repositories it composes (`app_location.host_input_file`): the key holds what it
    # names, each repository by name, base and every file.
    import app_location
    try:
        declared = app_location.host_input_file()
    except app_location.HostInputError:
        declared = None
    declarations = set() if declared is None else {os.fspath(declared), os.path.realpath(declared)}
    probes = None
    for note in noted:
        kind = note[0]
        if kind == "temporary":
            continue
        if kind == "git":
            _git, directory, arguments, callers = note
            if _git_declared(directory, arguments, callers, facts):
                continue
            return f"it ran git {' '.join(arguments)} in {directory}, whose answer its key does not hold"
        _kind, target, code = note
        if kind == "load":
            if target in observed or os.path.realpath(target) in observed:
                continue
            return f"it loaded {target}, which its key does not hold"
        if kind in ("read", "list"):
            real = os.path.realpath(target)
            keyed = target in observed or real in observed
            # A directory the key lists is read for the entries an import could find, no more: another listing of
            # it could find what no key holds.
            if ((real + os.sep).startswith(places) or real == os.devnull
                    or (kind == "read" and (keyed or real in declarations))
                    or (kind == "list" and keyed and code == "key")):
                continue
            return f"it {'read' if kind == 'read' else 'listed'} {target}, which its key does not hold"
        if kind == "run":
            probes = _probes() if probes is None else probes
            if os.path.realpath(target) in interpreters and code in probes:
                continue
            return f"it ran {target}, which its key does not hold"
        return f"it reached {target}, which its key does not hold" if kind == "reach" else "it did what it cannot name"
    return None


class KeptPasses:
    """The kept passes of one tree-check cache (`STORE/tree-checks/`), for one caller (`by`, information only), which
    takes a pass kept for its tree and, unless it only `takes`, keeps its own."""

    def __init__(self, store: Path, *, by: str, environment: Mapping[str, str] | None = None, takes: bool = False):
        self.directory = Path(store) / DIRECTORY
        self.by = by
        self.environment = environment
        self.takes = takes
        #: Why the last `keep` kept nothing, or None.
        self.refused: str | None = None
        #: The tree-check cache's directories the check reads and writes for itself: its kept passes, and whatever the
        #: check adds of its own (the shadow's, `scripts/tree_check_shadow.py`).
        self.places: list[Path] = [self.directory]

    def _checkouts(self, root: Path) -> tuple[Path, Path]:
        return Path(os.path.realpath(root)), SCRIPTS.parent

    def key(self, root: Path, tree, *, base=READ, unchanged=READ) -> Key | None:
        """The key of this check, or None when it cannot be read (an entry gone while it was read among those: the
        tree changed while it was checked), or this process runs code it does not hold or read something the key
        holds that changed once it began, and why in `refused`: the check then scans, keeps nothing and says why."""
        from test_job_model import ModelError
        self.refused = None
        try:
            found = key(root, tree, environment=self.environment, base=base, unchanged=unchanged)
        except TreeChanged as error:
            self.refused = f"{error}: {CHANGED}"
            return None
        except (KeyUnavailable, ModelError, OSError, ValueError) as error:
            self.refused = f"its key cannot be read: {error}"
            return None
        self.refused = _code_refused(found.observed, self._checkouts(root)) or _changed_since_start(found.observed)
        return None if self.refused is not None else found

    def _path(self, digest: str) -> Path:
        return self.directory / f"{digest}.json"

    def _publish_scan(self, descriptor: int) -> None:
        """Publish only after acquisition. Forked workers can outlive the acquiring process.
        Leave the common lock record readable by lock_context; an old gate label is harmless
        because it can only describe the acquisition with its own nonce."""
        import lock_context

        metadata = os.fstat(descriptor)
        if metadata.st_nlink != 1 or metadata.st_uid != os.geteuid():
            return
        context = lock_context.publish_exclusive_context(
            descriptor, lock_context.LockPurpose.ACCEPTANCE_CPU_WORK,
            provenance=lock_context.LockProvenance.FORK_INHERITED_PROCESS_TREE_ORIGIN)
        environment = os.environ if self.environment is None else self.environment
        chat = environment.get("SEEDDESK_SDSCHEDULER_CHAT_ID", "")
        attempt = environment.get("SEEDDESK_GATE_ATTEMPT_ID", "")
        if not all(len(value) == 32 and all(c in "0123456789abcdef" for c in value)
                   for value in (chat, attempt)):
            return
        # Never follow a link a previous cache user left here. Only the slot holder publishes.
        label = self.directory / SCAN_GATE
        label.unlink(missing_ok=True)
        with atomic_file.replacing(label, replace=False, permissions=0o600) as stream:
            json.dump({"nonce": context["nonce"], "chat_id": chat, "attempt_id": attempt}, stream)

    @contextlib.contextmanager
    def scan_slot(self) -> Iterator[None]:
        """Serialize full tree-check scans sharing this store so concurrent live merges do not
        stampede local CPUs with many multi-process Python scans at once.

        Cache hits return before taking this slot. A take-only caller (`--take-only`) never creates
        or writes the store, and a read-only, unwritable or non-regular lock path falls back to
        scanning unlocked so a check never fails for the lock."""
        if self.takes:
            yield
            return
        import lock_context

        descriptor: int | None = None
        held = False
        try:
            self.directory.mkdir(parents=True, exist_ok=True)
            descriptor = os.open(
                self.directory / SCAN_LOCK,
                os.O_CREAT | os.O_RDWR | os.O_CLOEXEC | os.O_NOFOLLOW | os.O_NONBLOCK,
                0o600,
            )
            if stat.S_ISREG(os.fstat(descriptor).st_mode):
                held = lock_context.acquire_flock(
                    descriptor,
                    lock_context.LockMode.EXCLUSIVE,
                    blocking=True,
                    purpose=lock_context.LockPurpose.ACCEPTANCE_CPU_WORK,
                )
        except OSError:
            if descriptor is not None:
                os.close(descriptor)
                descriptor = None
            held = False
        try:
            if held:
                # A failed publication cannot release the slot early or fail a check.
                with contextlib.suppress(OSError, ValueError, RuntimeError):
                    self._publish_scan(descriptor)
            yield
        finally:
            if descriptor is not None:
                try:
                    if held:
                        lock_context.release_flock(descriptor)
                finally:
                    os.close(descriptor)

    def passed(self, wanted: Key) -> bool:
        """Whether a pass is kept for exactly `wanted`; a document read is marked as just used. Anything but a whole
        regular document of this store is a miss: the check scans."""
        path = self._path(wanted.digest)
        try:
            descriptor = os.open(path, os.O_RDONLY | os.O_NONBLOCK | os.O_NOFOLLOW | os.O_CLOEXEC)
        except OSError:
            return False
        try:
            if not stat.S_ISREG(os.fstat(descriptor).st_mode):
                return False
            data = b""
            while len(data) <= MAX_DOCUMENT_BYTES and (chunk := os.read(descriptor, MAX_DOCUMENT_BYTES + 1)):
                data += chunk
            if len(data) > MAX_DOCUMENT_BYTES:
                return False
            document = json.loads(data.decode("utf-8"))
            if not (isinstance(document, dict) and document.get("format") == MEMO_FORMAT
                    and document.get("digest") == wanted.digest and document.get("key") == wanted.document
                    and hashlib.sha256(_canonical(document["key"])).hexdigest() == wanted.digest):
                return False
            try:
                os.utime(descriptor)  # the document read, never what a name might point to by now
            except OSError:
                pass  # a store this caller only reads: the document stays where the eviction order had it
            return True
        except Exception:  # noqa: BLE001 - a damaged document, however damaged, is a miss: the check scans
            return False
        finally:
            os.close(descriptor)

    def keep(self, before: Key, root: Path, *, base=READ, unchanged=READ, jobs: int, entries: int) -> bool:
        """Keep the pass of the check that read `before` (and `base` and `unchanged`, which the check read once and
        decided by), unless anything it read changed meanwhile, read again from a fresh listing, changed once the
        check had begun, or this process ran code the key does not hold or read anything outside it; whether it
        was kept, and why not in `refused`. Keeping is a record, never part of the verdict: a failure to keep is a
        miss for the next check."""
        from test_job_model import WorkingTree, with_repositories
        self.refused = None
        try:
            after = key(root, with_repositories(root, WorkingTree(root), side="working"),
                        environment=self.environment, base=base, unchanged=unchanged)
            # What the check reached outside its key is said first: it is the one reason a check that keeps
            # nothing every time has, where a change while it was checked comes and goes.
            self.refused = _inputs_refused(after.observed, self.places, after.facts)
            if self.refused is None and (after != before or after.observed != before.observed):
                self.refused = CHANGED
            # What the scan imported is held to the same rule as what the check had imported before it.
            self.refused = (self.refused or _code_refused(after.observed, self._checkouts(root))
                            or _changed_since_start(after.observed))
            if self.refused is not None:
                return False
            document = {"format": MEMO_FORMAT, "digest": before.digest, "key": before.document,
                        "passed": {"jobs": jobs, "entries": entries},
                        "written": {"by": self.by, "checkout": os.fspath(root),
                                    "at": datetime.now(timezone.utc).isoformat(timespec="seconds")}}
            data = json.dumps(document, sort_keys=True, indent=1).encode("utf-8") + b"\n"
            if len(data) > MAX_DOCUMENT_BYTES:
                return False
            self.directory.mkdir(parents=True, exist_ok=True)
            atomic_file.write_bytes(self._path(before.digest), data)
            self._evict()
            return True
        except TreeChanged as error:
            self.refused = f"{error}: {CHANGED}"
            return False
        except KeyUnavailable as error:
            self.refused = f"its key cannot be read again: {error}"
            return False
        except Exception as error:  # noqa: BLE001 - a record only: the check's verdict stands whatever happens here
            self.refused = self.refused or f"keeping failed ({type(error).__name__})"
            return False

    def _evict(self) -> None:
        entries = []
        with os.scandir(self.directory) as listing:
            for entry in listing:
                name = entry.name
                if name.endswith(".json") and len(name) == 69 and all(c in "0123456789abcdef" for c in name[:64]):
                    try:
                        entries.append((entry.stat(follow_symlinks=False).st_mtime_ns, name))
                    except OSError:
                        continue
        entries.sort(reverse=True)
        for _, name in entries[MAX_KEPT:]:
            try:
                os.unlink(self.directory / name)
            except OSError:
                continue
