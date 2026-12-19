#!/usr/bin/env python3
"""Shared compiler work and immutable library bytes, never acceptance evidence.

Cargo still owns its private fingerprints, dependency selection and commands.
The rustc wrapper coalesces identical supported library compilations: registry
libraries by their package's content, and the checkout's own path libraries,
and any library a procedural macro runs in, by what a traced compilation
actually read (`compiler_trace`).
Library payloads use one content store, even when targets are on another disk.
Metadata remains private so Cargo observes each target's own build timestamps.
Every compiler invocation detaches its old shared outputs before it can write,
and every library it compiles is remapped, cached or not (`remapping`).
"""
from __future__ import annotations

import argparse
from contextlib import contextmanager, suppress
import fcntl
import hashlib
import json
import mmap
import os
from pathlib import Path
import re
import resource
import selectors
import shutil
import stat
import subprocess
import sys
import tempfile
import time

from lock_context import LockMode, LockPurpose, LockProvenance, acquire_flock, describe_lock, publish_exclusive_context, release_flock
from host_storage import BOOKKEEPING_BYTES
from diagnostic_lifetime import Keep
from compiler_cache_metrics import Observation
import atomic_file
import compiler_trace

OBSERVATION = Observation()

SCHEMA = 1
LIMIT = 512 * 1024 * 1024
HEX = re.compile(r"[0-9a-f]{64}\Z")
NAME = re.compile(r"[A-Za-z_][A-Za-z_0-9]*\Z")
ENVIRONMENT = ("LANG", "LC_ALL", "RUSTUP_TOOLCHAIN", "RUSTFLAGS", "CARGO_ENCODED_RUSTFLAGS")
# The one name every checkout's target profile directory has in an output.
VIRTUAL_TARGET = "/seeddesk-target"
# The one name every checkout has in a path library's output, as a coverage
# build and the app catalog executable already call it.
VIRTUAL_CHECKOUT = "/seeddesk"
# The one name every invocation's private Cargo home has in a key: the
# directory `scripts/cargo.sh` makes for one Cargo command and shows Cargo
# only as a descriptor's view (`/proc/self/fd/9`). A checked test build's HOME
# and XDG directories lie below it.
VIRTUAL_CARGO_HOME = "/seeddesk-cargo-home"
# Stands for the compilation's OUT_DIR in a recorded dep-info file.
GENERATED = "@SEEDDESK_OUT_DIR@"
# Stands for the checkout, as the compiler was shown it, in recorded dep-info.
CHECKOUT = "@SEEDDESK_CHECKOUT@"
# What `run` tells every compilation of its Cargo command: the checkout it
# builds, and the tracer this host offers (empty when it offers none).
CHECKOUT_ENVIRONMENT = "SEEDDESK_COMPILER_CACHE_CHECKOUT"
TRACER_ENVIRONMENT = "SEEDDESK_COMPILER_CACHE_TRACER"
# The link a checked test build shows Cargo the checkout through
# (scripts/checked_test_reuse.py's ALIAS_DIRECTORY, named `r` repeated).
ALIAS = r"/target/seeddesk-checked-tests/\.relocatable/r+"
#: Which scheme of remapping this wrapper applies to what it compiles. Every
#: compilation it remaps carries it as an inert configuration flag,
#: `--cfg seeddesk_path_remap="<scheme>"`, which `scripts/cargo.sh` puts in
#: the flags it hands Cargo (`PATH_REMAP_RUSTFLAGS`). Cargo's fingerprints
#: hold a unit's flags, so a tree compiled under an older scheme -- whose
#: units may name the checkout they were compiled in, and then bind everything
#: compiled from them to it -- is compiled again rather than kept fresh. Bump
#: it, and the flag in `scripts/cargo.sh` with it, whenever what this wrapper
#: remaps changes.
REMAP_SCHEME = "2"
REMAP_FLAGS = ("--cfg", f'seeddesk_path_remap="{REMAP_SCHEME}"')
#: How Cargo separates the flags in CARGO_ENCODED_RUSTFLAGS.
FLAG_SEPARATOR = "\x1f"
#: What `scripts/cargo.sh` hands the compiler that differs from run to run or
#: checkout to checkout without being a path the compilation reads. A key never
#: holds these; a unit whose dep-info depends on one is never recorded.
#: `scripts/checked_test_reuse.py` keeps whole builds by the same list.
VARYING_ENVIRONMENT = frozenset({
    "SEEDDESK_BUILD_ID", "SEEDDESK_APP_BUILD_ID", "SEEDDESK_SHARED_BUILD_ID", "SEEDDESK_APP_REPOSITORIES",
    "SEEDDESK_TEST_WORKER_CPUS", "SEEDDESK_TEST_WORKER_SINCE", "SEEDDESK_TEST_WORKER_CPU_TARGET",
    "SEEDDESK_TEST_WORKER_LEASE", "SEEDDESK_BACKGROUND_WORK_SOCKET", "SEEDDESK_BUILD_TIMING_ATTEMPT",
    "SEEDDESK_NATIVE_TEST_CEILING", "SEEDDESK_NATIVE_TEST_WORKERS", "SEEDDESK_JOB_SCRATCH_DIRECTORY",
    "SEEDDESK_APP_FRAME_DIR", "SEEDDESK_GATE_PROGRESS_DIRECTORY", "SEEDDESK_GATE_PROGRESS_PARENT",
    "SEEDDESK_GATE_CARGO_JOBS", "SEEDDESK_GATE_LANDING", "SEEDDESK_VALIDATION_GATE_LOCK",
    "SEEDDESK_TEST_JOB_CGROUP",
    "SEEDDESK_COMPILER_CACHE", "SEEDDESK_RESOURCE_CLASS", "SEEDDESK_APP_DEPENDENCY_CACHE",
    "SEEDDESK_HOST_TARGET_DIRECTORY", "SEEDDESK_HOST_APP_TARGETS_DIRECTORY",
    "CARGO_BUILD_JOBS", "RUST_TEST_THREADS", "NUM_JOBS", "CARGO_MAKEFLAGS", "MAKEFLAGS", "MFLAGS",
})
# What this wrapper itself adds to a compilation's environment.
WRAPPER_ENVIRONMENT = frozenset({
    "SEEDDESK_COMPILER_CACHE_STATS", "SEEDDESK_COMPILER_CACHE_DISABLED", CHECKOUT_ENVIRONMENT,
    TRACER_ENVIRONMENT, "RUSTC_WRAPPER", "RUSTC_WORKSPACE_WRAPPER",
})
# How many input sets one recipe keeps: a recipe is everything but the
# checkout's sources, so each set is one state of them other checkouts share.
CANDIDATES = 8
# A link attribute that can make rustc bundle a static native library into an
# rlib, the one native input it reads when it writes one: a static `kind`, link
# modifiers, which exist for static libraries, or a kind or argument a macro
# fills in. Only text inside `link(...)` counts, never `let modifiers = ...`.
STATIC_LINK = re.compile(rb'\blink\s*\((?:\s*\$|[^)]*?(?:\bkind\s*=\s*(?:r#*)?"static'
                         rb'|\bkind\s*=\s*\$|\bmodifiers\s*=|,\s*\$))')
# A directory the wrapper remaps or relocates: what rustc's remapping, dep-info
# and the recorded text can carry without escaping.
REMAPPABLE = re.compile(r"/[/A-Za-z0-9_.+-]*\Z")


class Miss(Exception):
    """The compiler must establish this result itself."""


def digest(value):
    return hashlib.sha256(json.dumps(value, sort_keys=True, separators=(",", ":")).encode()).hexdigest()


def file_hash(path):
    with Path(path).open("rb") as stream:
        before = os.fstat(stream.fileno())
        if not stat.S_ISREG(before.st_mode) or before.st_size > LIMIT:
            raise Miss("unsupported compiler input")
        result = hashlib.file_digest(stream, "sha256").hexdigest()
        after = os.fstat(stream.fileno())
    if (before.st_ino, before.st_size, before.st_mtime_ns, before.st_ctime_ns) != (
            after.st_ino, after.st_size, after.st_mtime_ns, after.st_ctime_ns):
        raise Miss("compiler input changed")
    return result


def tree_hash(root):
    files = {}
    total = 0
    for directory, children, names in os.walk(root, followlinks=False):
        if any((Path(directory) / name).is_symlink() for name in children):
            raise Miss("linked compiler input directory")
        for name in names:
            path = Path(directory) / name
            if path.is_symlink():
                raise Miss("linked compiler input")
            total += path.stat().st_size
            if total > LIMIT or len(files) >= 10000:
                raise Miss("compiler input tree is too large")
            files[path.relative_to(root).as_posix()] = file_hash(path)
    return digest(files)


def inherited_descriptors():
    """Keep only descriptors this wrapper itself inherited across exec."""
    result = []
    for name in os.listdir("/proc/self/fd"):
        fd = int(name)
        try:
            if fd > 2 and not fcntl.fcntl(fd, fcntl.F_GETFD) & fcntl.FD_CLOEXEC:
                result.append(fd)
        except OSError:
            pass
    return tuple(result)


def option(arguments, name):
    for index, value in enumerate(arguments):
        if value == name and index + 1 < len(arguments):
            return arguments[index + 1]
        if value.startswith(name + "="):
            return value[len(name) + 1:]
    return None


def outputs(arguments):
    name = option(arguments, "--crate-name")
    directory = option(arguments, "--out-dir")
    suffix = ""
    for index, arg in enumerate(arguments):
        value = arguments[index + 1] if arg == "-C" and index + 1 < len(arguments) else arg.removeprefix("-C")
        if value.startswith("extra-filename="):
            suffix = value.split("=", 1)[1]
    if not name or not NAME.fullmatch(name) or not directory or not re.fullmatch(r"(?:-[0-9a-f]+)?", suffix):
        raise Miss("not a Cargo library invocation")
    root = Path(directory)
    emit = (option(arguments, "--emit") or "link").split(",")
    library = ".so" if option(arguments, "--crate-type") == "proc-macro" else ".rlib"
    extensions = [extension for emission, extension in (("link", library), ("metadata", ".rmeta")) if emission in emit]
    return root, [root / f"lib{name}{suffix}{extension}" for extension in extensions], root / f"{name}{suffix}.d"


def same_directory(first, second):
    try:
        return os.path.samefile(first, second)
    except OSError:
        return False


class Package:
    """Where a compiled package's sources come from, and the checkout the
    build compiles in.

    A registry package is pinned by the lockfile and keyed by its whole
    directory. A path package lies in the checkout `run` builds -- as itself,
    or through the link a checked test build shows Cargo -- and is keyed by
    what its traced compilation read there.
    """

    def __init__(self, directory, checkout=None, alias=None, local=False):
        self.directory = Path(directory)
        self.checkout = checkout
        self.alias = alias
        self.local = local
        names = {checkout, os.path.realpath(checkout), alias} if checkout else set()
        self.names = sorted((name for name in names if name and REMAPPABLE.match(name)), key=len, reverse=True)

    def spellings(self):
        """Every name this build may give the checkout, longest first."""
        return list(self.names)

    def shown(self):
        """The name this build's compiler was given for the checkout."""
        if self.alias and (os.fspath(self.directory) + "/").startswith(self.alias + "/"):
            return self.alias
        return self.checkout

    def relative(self, path):
        """`path` below the checkout, by whichever name reaches it, or None."""
        path = os.fspath(path)
        for name in self.spellings():
            if path == name or path.startswith(name + "/"):
                return path[len(name) + 1:]
        return None


def package_of(environment, arguments=()):
    """The package this compilation builds; a path package outside the
    checkout `run` builds is not one the cache knows how to key."""
    checkout = environment.get(CHECKOUT_ENVIRONMENT) or None
    if checkout and not REMAPPABLE.match(checkout):
        checkout = None
    manifest = environment.get("CARGO_MANIFEST_DIR") or ""
    alias = None
    if checkout:
        for place in (manifest, environment.get("CARGO_TARGET_DIR") or "", option(arguments, "--out-dir") or ""):
            if match := re.match(re.escape(checkout) + ALIAS + r"(?=/|\Z)", place):
                alias = match.group(0)
                break
    try:
        return Package(registry_source(environment), checkout, alias)
    except (ValueError, Miss):
        pass
    if not checkout or not REMAPPABLE.match(manifest):
        raise Miss("local source outside a known checkout")
    package = Package(manifest, checkout, alias, local=True)
    if package.relative(manifest) is None or ".." in Path(manifest).parts:
        raise Miss("local source outside its checkout")
    return package


def profile_directory(directory):
    """The Cargo profile directory owning `--out-dir`, across both Cargo's
    `deps/` layout and its `build/<pkg>/<hash>/out/` layout."""
    if not directory:
        return None
    path = Path(directory)
    if path.name == "deps":
        return path.parent
    if (
        path.name == "out"
        and len(path.parents) >= 4
        and path.parents[2].name == "build"
        and re.fullmatch(r"[0-9a-f]{16}", path.parent.name) is not None
    ):
        return path.parents[3]
    return None


class Relocation:
    """Where one compilation's per-build directories go.

    Cargo runs a registry library's compiler in the package's own directory,
    which the private Cargo home reaches either through a link into the
    account's shared sources or as a copy unpacked for this invocation alone,
    and every target directory lies in its own checkout. rustc writes its
    working directory, and the paths of generated `OUT_DIR` inputs, into what
    it produces. The wrapper remaps both to names every checkout shares -- the
    working directory to the package's logical directory, the target's
    profile directory to `/seeddesk-target/<profile>` -- and keys them by that
    role, never by where this build happens to be. A path package's compiler
    runs in its workspace's directory, inside the checkout, so the checkout
    itself, by every name the build may give it, becomes `/seeddesk`.
    """

    def __init__(self, arguments, environment, source, cwd=None):
        cwd = os.getcwd() if cwd is None else cwd
        self.package = source if isinstance(source, Package) else Package(source)
        self.source = str(self.package.directory)
        package = same_directory(cwd, self.source)
        if self.package.local:
            # A path package's working directory is its workspace's. It
            # enters the key by where it lies in the checkout.
            self.working = None
            below = self.package.relative(cwd)
            if below is None:
                below = self.package.relative(os.path.realpath(cwd))
            self.working_identity = cwd if below is None else "<checkout>/" + below
        else:
            self.working = (cwd if package and cwd != self.source and REMAPPABLE.match(cwd)
                            and REMAPPABLE.match(self.source) else None)
            self.working_identity = "<package>" if package and (self.working or cwd == self.source) else cwd
        directory = option(arguments, "--out-dir")
        profile = profile_directory(directory)
        if profile is None or not REMAPPABLE.match(str(profile)):
            profile = None
        self.profile = None if profile is None else str(profile)
        self.virtual_profile = None if profile is None else f"{VIRTUAL_TARGET}/{profile.name}"
        # The target directory holds the profile, and its name is the build's
        # own: what Cargo names it by in the environment counts by its role.
        targets = {environment.get("CARGO_TARGET_DIR") or "", str(profile.parent) if profile else ""}
        self.targets = sorted(target for target in targets
                              if target and REMAPPABLE.match(target) and ".." not in Path(target).parts)
        # The private Cargo home's own name is the invocation's: a checked
        # test build's HOME below it counts by its role.
        home = environment.get("CARGO_HOME") or ""
        private = os.path.realpath(home) if home.startswith("/proc/self/fd/") else ""
        self.private_home = (private if private and REMAPPABLE.match(private)
                             and not private.startswith("/proc/") and os.path.isdir(private) else None)
        self.generated = environment.get("OUT_DIR")
        self.out_dir = (self.generated if self.generated and profile is not None
                        and REMAPPABLE.match(self.generated) and ".." not in Path(self.generated).parts
                        and Path(self.generated).is_relative_to(profile) else None)

    def arguments(self):
        """What the wrapper adds to Cargo's arguments; rustc uses the last match."""
        result = []
        if self.working:
            result.append(f"--remap-path-prefix={self.working}={self.source}")
        if self.package.local:
            # Shortest first: the link a checked test build compiles through
            # lies inside the checkout, and the more specific name must win.
            result.extend(f"--remap-path-prefix={name}={VIRTUAL_CHECKOUT}"
                          for name in reversed(self.package.spellings()))
        if self.profile:
            result.append(f"--remap-path-prefix={self.profile}={self.virtual_profile}")
        return result

    def executable_arguments(self):
        """What the wrapper adds to Cargo's arguments for one of the
        checkout's executables or test harnesses, which it never stores.

        A checked test build shows Cargo the checkout through its link, and
        relocates every output by rewriting the link's name, byte for byte, to
        the name of the checkout that runs it. rustc, though, records the
        directory it compiles in as the kernel resolves it -- the checkout's
        own name -- as every unit's `comp_dir`, which an executable keeping
        line tables, as a fault executable does, carries; such a build was
        never kept for another checkout, and a restored one named the
        checkout that compiled it. Remapped to the link, the checkout's
        names leave the link the only one an output gives it, and the line
        tables of a restored executable name the checkout it was restored to.
        Every other executable compiles as Cargo asked.
        """
        alias = self.package.alias
        if not self.package.local or not alias or self.package.shown() != alias:
            return []
        # Shortest first, and the link itself last: it lies inside the
        # checkout, and rustc uses the last prefix that matches.
        names = [name for name in reversed(self.package.spellings()) if name != alias]
        return [*(f"--remap-path-prefix={name}={alias}" for name in names), f"--remap-path-prefix={alias}={alias}"]

    def identity(self):
        """The build's locations as the key sees them, by role where remapped."""
        generated = (Path(self.out_dir).relative_to(self.profile).as_posix()
                     if self.out_dir else self.generated)
        result = {"working_directory": self.working_identity, "profile_directory": self.virtual_profile,
                  "generated_directory": generated}
        if self.package.local:
            result["package_directory"] = self.package.relative(self.source)
        return result

    def place(self, path):
        """A directory as the key sees it: below the profile by its role."""
        if self.profile and Path(path).is_relative_to(self.profile) and ".." not in Path(path).parts:
            return self.virtual_profile + path[len(self.profile):]
        return path

    def text(self, value):
        """An argument or environment value as the key sees it: every per-build
        directory in it by its role. Values naming no such directory stay."""
        if value is None:
            return value
        roots = [(self.profile, self.virtual_profile)] if self.profile else []
        roots += [(target, VIRTUAL_TARGET) for target in self.targets]
        roots += [(self.private_home, VIRTUAL_CARGO_HOME)] if self.private_home else []
        roots += [(name, VIRTUAL_CHECKOUT) for name in self.package.spellings()]
        for root, role in sorted(roots, key=lambda pair: len(pair[0]), reverse=True):
            value = re.sub(re.escape(root) + r"(?=/|\Z|[\s=:,;\"'])", role, value)
        return value

    def generated_input(self, name):
        return bool(self.out_dir) and Path(name).is_relative_to(self.out_dir)

    def relocate(self, value):
        """An environment value as a record keeps it: OUT_DIR by its role."""
        if value is not None and self.out_dir and (value == self.out_dir or value.startswith(self.out_dir + "/")):
            return GENERATED + value[len(self.out_dir):]
        return value

    def record_depinfo(self, text, output):
        text = text.replace(str(output) + "/", "@SEEDDESK_OUTPUT@/")
        if self.out_dir:
            text = text.replace(self.out_dir + "/", GENERATED + "/")
            text = re.sub(r"^(# env-dep:[A-Za-z_][A-Za-z_0-9]*=)" + re.escape(self.out_dir) + r"$",
                          lambda match: match.group(1) + GENERATED, text, flags=re.MULTILINE)
        if self.package.local:
            # The checkout last: the output and OUT_DIR usually lie inside it.
            for name in self.package.spellings():
                text = re.sub(re.escape(name) + r"(?=/|\s|$)", CHECKOUT, text, flags=re.MULTILINE)
        return text

    def restore_depinfo(self, text, output):
        if GENERATED in text and not self.out_dir:
            raise Miss("compiler cache entry names generated input this build lacks")
        if CHECKOUT in text and not self.package.local:
            raise Miss("compiler cache entry names a checkout this build lacks")
        text = text.replace("@SEEDDESK_OUTPUT@/", str(output) + "/")
        text = text.replace(GENERATED, self.out_dir) if self.out_dir else text
        return text.replace(CHECKOUT, self.package.shown()) if self.package.local else text

    def build_paths(self):
        """Per-build directories no shared output may still contain."""
        paths = set()
        for path in (self.working, self.profile, self.private_home, *self.targets):
            if path:
                paths.update({path, os.path.realpath(path)})
        paths.update(self.package.spellings())
        return sorted(path.encode() for path in paths)

    def embedded(self, paths):
        """The per-build directories `paths` still contain: the longest name
        each place is found by, so a profile inside the checkout is the
        profile."""
        needles = sorted(self.build_paths(), key=len, reverse=True)
        found = set()
        if not needles:
            return found
        pattern = re.compile(b"|".join(re.escape(needle) for needle in needles))
        for path in paths:
            with path.open("rb") as stream:
                if not os.fstat(stream.fileno()).st_size:
                    continue
                with mmap.mmap(stream.fileno(), 0, access=mmap.ACCESS_READ) as view:
                    found.update(match.group(0) for match in pattern.finditer(view))
        return found


UNRELOCATED = Relocation((), {}, "", cwd="")


def object_path(cache, checksum):
    if not HEX.fullmatch(checksum):
        raise Miss("invalid object identity")
    return cache / "objects" / checksum[:2] / checksum


_IMPLEMENTATION = []


def implementation():
    """What decides a record's meaning: this wrapper and the tracer it reads."""
    if not _IMPLEMENTATION:
        _IMPLEMENTATION.append(digest([file_hash(__file__), file_hash(compiler_trace.__file__)]))
    return _IMPLEMENTATION[0]


def replayable_object(cache, checksum):
    # This provenance is about the bytes' complete macro/native closure, not
    # Cargo freshness. Byte-only imports must never acquire it by migration.
    return cache / "replayable" / implementation() / checksum


def shared_object(path, cache):
    if not path.is_symlink():
        return None
    target = Path(os.readlink(path))
    if not target.is_absolute() or not HEX.fullmatch(target.name) or target != object_path(cache, target.name):
        raise Miss("compiler output points outside the content store")
    return target


def location(root, environment=None):
    environment = os.environ if environment is None else environment
    if value := environment.get("SEEDDESK_COMPILER_CACHE"):
        if value == "disabled":
            raise Miss("disabled diagnostic cache")
        return Path(value)
    common = subprocess.check_output(["git", "-C", str(root), "rev-parse", "--path-format=absolute", "--git-common-dir"], text=True, stderr=subprocess.DEVNULL).strip()
    return Path(common) / "seeddesk/compiler-cache"


def validate_shared_library(path, root):
    if path.suffix not in {".rlib", ".rmeta", ".so"}:
        raise Miss("only library outputs may be shared")
    target = shared_object(path, location(root))
    if target is None or file_hash(target) != target.name:
        raise Miss("invalid shared library")
    return target.stat()


def detach(paths):
    for path in paths:
        if path.is_symlink():
            # Foreign and legacy metadata links must also be detached. Never
            # follow one while preparing a compiler output for writing.
            path.unlink()


def has_private_metadata(path):
    metadata = path.with_suffix(".rmeta")
    return path.suffix in {".rlib", ".so"} and metadata.is_file() and not metadata.is_symlink()


def materialize_object(destination, path, *, share_library):
    # Cargo compares a unit's newest output with its dependencies, and uses
    # .rmeta specifically for pipelined dependencies. Keep that clock private:
    # an older shared object's mtime must neither rewind it nor get advanced
    # behind another target's back. Without metadata, the library stays private.
    descriptor, name = tempfile.mkstemp(prefix=".cache-output-", dir=path.parent)
    os.close(descriptor)
    temporary = Path(name)
    try:
        if share_library and has_private_metadata(path):
            temporary.unlink()
            temporary.symlink_to(destination)
        else:
            # copyfile deliberately gives a cache hit a new local timestamp.
            shutil.copyfile(destination, temporary)
        temporary.replace(path)
    finally:
        temporary.unlink(missing_ok=True)


def event(kind):
    OBSERVATION.kind = kind


def reason(error):
    text = str(error)
    if text == 'unsupported environment dependency':
        return 'untracked_input'
    if 'cannot trace' in text:
        return 'trace_unavailable'
    if 'untraceable' in text:
        return 'trace_refused'
    if 'local source' in text:
        return 'local_source'
    for fragment, category in [('build path', 'output_path'),
            ('compiler driver', 'compiler_driver'), ('incremental', 'incremental'), ('configuration', 'compiler_configuration'),
            ('spelling', 'argument_spelling'), ('escaped', 'output_path'),
            ('native', 'native_input'), ('assembler', 'native_input'), ('macro', 'macro_input'),
            ('provenance', 'dependency_provenance'), ('diagnostics', 'compiler_diagnostics'),
            ('environment', 'environment_changed'), ('input', 'untracked_input')]:
        if fragment in text:
            return category
    return 'storage_unavailable' if isinstance(error, (OSError, Keep)) else 'other'


def environment_dependencies(text, environment, relocation=UNRELOCATED):
    dependencies = {}
    for line in text.splitlines():
        if not line.startswith('# env-dep:'):
            continue
        name = line.removeprefix('# env-dep:').partition('=')[0]
        if not NAME.fullmatch(name) or len(dependencies) >= 4096:
            raise Miss('unsupported environment dependency')
        # Hash None separately from an empty or set value. rustc's dep-info
        # reports env! and option_env!, including names expanded by macros.
        # OUT_DIR counts by its role: a build path that reaches the output
        # itself, as text rather than through remapped paths, refuses it.
        dependencies[name] = digest(relocation.relocate(environment.get(name)))
    return dependencies


def input_change(cache, arguments, environment, components):
    """A bounded advisory prior identity; never used to decide reuse."""
    family = digest([option(arguments, '--crate-name'), environment.get('CARGO_PKG_VERSION'),
                     option(arguments, '--emit')])
    directory = cache / 'observations'
    directory.mkdir(exist_ok=True)
    path = directory / (family[:2] + '.json')  # at most 256 records
    changed = []
    from cache_maintenance import atomic, document
    try:
        prior = document(path, 4096)
        if isinstance(prior, dict) and prior.get('family') == family and isinstance(prior.get('components'), dict):
            changed = [key for key in components if prior['components'].get(key) != components[key]]
    except (OSError, ValueError, KeyError, TypeError, RecursionError, Keep):
        pass
    atomic(path, dict(family=family, components=components))
    return changed


def install_object(cache, path, *, share_library=False):
    checksum = file_hash(path)
    destination = object_path(cache, checksum)
    destination.parent.mkdir(parents=True, exist_ok=True)
    if not destination.exists():
        # The only refusal: the store has no byte cap of its own, and a
        # refused output is still written, privately, by every target that
        # compiled it. Only the gate's reserved free space outranks sharing.
        space = os.statvfs(destination.parent)
        if space.f_bavail * space.f_frsize < BOOKKEEPING_BYTES + path.stat().st_size:
            raise Miss("preserve free space for gate logs and retained results")
        fd, temporary = tempfile.mkstemp(prefix=".publish-", dir=destination.parent)
        os.close(fd)
        try:
            shutil.copy2(path, temporary)
            if file_hash(temporary) != checksum:
                raise Miss("compiler output changed during publication")
            os.chmod(temporary, 0o444)
            try:
                os.link(temporary, destination)
            except FileExistsError:
                pass
        finally:
            os.unlink(temporary)
    if file_hash(destination) != checksum:
        raise Miss("corrupt content store object")
    # Preserve the compiler's private metadata and its original timestamp.
    # Adopting a warm library follows the same rule as a fresh compilation.
    if share_library and has_private_metadata(path):
        share_object(cache, checksum, path)
    return checksum


def share_object(cache, checksum, path):
    """Publish `path`'s reference to a stored object, then link it there.

    The collector deletes an object only while it holds the store's reference
    lock exclusively, after reading again every reference written since it
    looked. Holding that lock shared from the existence check to the link
    means the collector either sees this reference or removed the object
    before, which refuses the link here instead of leaving it dangling.
    """
    from build_cache import object_reference, reference_publication
    destination = object_path(cache, checksum)
    waiting = time.monotonic()
    with reference_publication(cache):
        OBSERVATION.seconds['lifetime_wait'] += time.monotonic() - waiting
        if not stat.S_ISREG(destination.lstat().st_mode):
            raise Miss("corrupt content store object")
        object_reference(cache, path, checksum)
        materialize_object(destination, path, share_library=True)


def adopt_link(cache, path, checksum):
    """Publish the missing reference of an existing link into the store.

    A link whose object is already gone has nothing left to protect; Cargo
    rebuilds a library whose output it cannot read.
    """
    from build_cache import object_reference, reference_publication
    with reference_publication(cache):
        if object_path(cache, checksum).is_file():
            object_reference(cache, path, checksum)


def registry_source(environment):
    home = environment.get("CARGO_HOME")
    manifest = environment.get("CARGO_MANIFEST_DIR")
    if not home or not manifest:
        raise Miss("not a registry library")
    source = Path(manifest)
    relative = source.relative_to(Path(home) / "registry/src")
    if len(relative.parts) != 2:
        raise Miss("not a registry package directory")
    return source


def dynamic_library(value):
    """Whether `-l VALUE` names a library writing an rlib only records.

    rustc reads a native library when it writes an rlib only to bundle a
    static one; a library of unspecified kind or `dylib` is only named in the
    metadata for the final link. Link modifiers are refused with every other
    kind.
    """
    kind, separator, _ = value.partition("=")
    return not separator or kind == "dylib"


def native_search(arguments, relocation=None):
    """Whether rustc may look for a static library outside its own toolchain
    and this unit's OUT_DIR, whose content the key holds.

    rustc finds a library to bundle only in `-L native=` directories and its
    sysroot, which the key holds through the compiler; never through
    LIBRARY_PATH, the working directory or a dependency search path.
    """
    return any(arguments[index + 1].startswith("native=")
               and not (relocation and relocation.generated_input(arguments[index + 1].partition("=")[2]))
               for index, arg in enumerate(arguments[:-1]) if arg == "-L")


def static_native_source(paths):
    """Whether a source rustc read asks it to bundle a static library."""
    for path in paths:
        with Path(path).open("rb") as stream:
            if os.fstat(stream.fileno()).st_size > LIMIT:
                raise Miss("unsupported compiler input")
            if STATIC_LINK.search(stream.read()):
                return True
    return False


class Recipe:
    """A compilation's key before the checkout's sources.

    An untraced registry library is keyed whole by it. A traced compilation
    -- a path library, or one a procedural macro runs in -- is keyed by it
    together with the inputs its trace found (`Observed`), so one recipe has
    one entry for every state of those sources other checkouts compiled.
    """

    def __init__(self, key, traced):
        self.key = key
        self.traced = traced


def macro_externs(arguments):
    return any(arg == "--extern" and Path(value.partition("=")[2]).suffix == ".so"
               for arg, value in zip(arguments, arguments[1:]))


def resolve_compiler(compiler, environment=None):
    """The executable Cargo named, resolved on PATH when Cargo passed a bare
    name such as `rustc`.

    When a toolchain's own bin directory precedes any rustup proxy on PATH,
    Cargo skips proxy resolution and passes bare `rustc` to RUSTC_WRAPPER.
    Hashing the compiler, finding its toolchain manifest, and matching a
    trace's first execve all require the executable's path.
    """
    if os.path.sep in compiler or (os.path.altsep and os.path.altsep in compiler):
        return compiler
    path = (os.environ if environment is None else environment).get("PATH")
    resolved = shutil.which(compiler, path=path)
    return resolved if resolved is not None else compiler


def compilation_key(compiler, arguments, environment, source, components=None, tracer=None):
    compiler = resolve_compiler(compiler, environment)
    if Path(compiler).name != "rustc":
        raise Miss('compiler driver requires ordinary compilation')
    if option(arguments, "--crate-type") not in {"lib", "rlib"} or "--test" in arguments:
        raise Miss("only ordinary Rust libraries are reusable")
    if any("incremental=" in arg or "target-cpu=native" in arg for arg in arguments):
        raise Miss("incremental compiler state stays private")
    if any(arg.startswith(("@", "--sysroot", "-Z")) for arg in arguments):
        raise Miss("external compiler configuration requires ordinary compilation")
    output = option(arguments, "--out-dir") or ""
    if not re.fullmatch(r"[/A-Za-z0-9_.-]+", output):
        # Dep-info and JSON escape these names differently. Ordinary rustc
        # retains exact output spelling; byte sharing still works afterwards.
        raise Miss("escaped output paths require ordinary compilation")
    emit = option(arguments, "--emit")
    if not emit or not set(emit.split(",")) <= {"dep-info", "metadata", "link"}:
        raise Miss("unsupported compiler outputs")
    package = source if isinstance(source, Package) else Package(source)
    # A path library's sources are known only from what it read, and a
    # procedural macro may read any file: only a trace can key either.
    traced = package.local or macro_externs(arguments)
    if traced and not tracer:
        raise Miss("untraceable compilation: this host cannot trace one")
    relocation = Relocation(arguments, environment, package)
    normalized = []
    native = []
    static = False
    index = 0
    while index < len(arguments):
        arg = arguments[index]
        if arg in {"--out-dir", "-L", "--extern", "-l"}:
            if index + 1 >= len(arguments):
                raise Miss("incomplete compiler argument")
            value = arguments[index + 1]
            if arg == "--out-dir":
                value = "<output>"
            elif arg == "--extern":
                name, separator, filename = value.partition("=")
                suffix = Path(filename).suffix
                if separator and suffix == ".so" and traced:
                    # The macro's code, by content; what it reads when it
                    # runs is in the trace.
                    value = [name, "macro", file_hash(filename)]
                elif not separator or suffix not in {".rlib", ".rmeta"}:
                    # Procedural macros may read inputs rustc does not report.
                    raise Miss("procedural macro or implicit external input")
                else:
                    # A dependency is keyed by its bytes. Untraced, it must
                    # also have compiled from accounted inputs, so a macro it
                    # exports cannot hand this unit a native input no check
                    # here sees. A trace sees every file this unit reads, and
                    # needs no such provenance -- which Cargo's pipelining,
                    # starting this unit before its dependency's compilation
                    # has finished, could not have provided yet.
                    checksum = file_hash(filename)
                    if not traced and not replayable_object(
                            Path(environment["SEEDDESK_COMPILER_CACHE"]), checksum).is_file():
                        raise Miss("dependency inputs have no reusable compiler provenance")
                    value = [name, checksum]
            elif arg == "-L":
                kind, separator, directory = value.partition("=")
                if separator and kind == "dependency":
                    value = "dependency=<output>"
                elif separator and kind == "native":
                    # Writing an rlib searches a native directory only for a
                    # static library to bundle.
                    native.append(directory)
                    value = "native=" + relocation.text(relocation.place(directory))
                else:
                    raise Miss("native search paths for crates or frameworks require ordinary compilation")
            elif not dynamic_library(value):
                if not (traced or value.startswith("static=")):
                    raise Miss("static native libraries require ordinary compilation")
                static = True
                value = relocation.text(value)
            normalized.append([arg, value])
            index += 2
        elif arg.startswith(("--out-dir=", "--extern=", "-L", "-l")):
            raise Miss("unsupported compiler argument spelling")
        else:
            normalized.append(relocation.text(arg))
            index += 1
    # A static library rustc bundles comes from a native directory or the
    # toolchain. Untraced, only one OUT_DIR holds -- keyed by its content --
    # may supply it; a traced compilation's trace names the file it read.
    if static and not traced and not (native and all(relocation.generated_input(place) for place in native)):
        raise Miss("static native libraries require ordinary compilation")
    # This includes include! inputs in the registry package. Generated output
    # is keyed by content; its directory, like the working directory and the
    # target profile, by the role Relocation remaps it to.
    out = environment.get("OUT_DIR")
    if traced:
        # A macro reads the environment without rustc hearing of it, so all
        # of it counts but what differs from run to run, which no dep-info
        # may name (`traced_depinfo`), and directories, by their role.
        env = {key: relocation.text(value) for key, value in environment.items()
               if key not in VARYING_ENVIRONMENT and key not in WRAPPER_ENVIRONMENT}
    else:
        env = {key: value for key, value in environment.items()
               if key in ENVIRONMENT or key.startswith(("CARGO_PKG_", "CARGO_CFG_", "CARGO_FEATURE_"))}
    env["CARGO_MANIFEST_DIR"] = relocation.text(str(package.directory))
    resolved_compiler = Path(compiler).resolve()
    if len(resolved_compiler.parents) < 2:
        raise Miss("compiler path has no toolchain directory")
    toolchain = resolved_compiler.parents[1]
    inputs = {"schema": SCHEMA, "implementation": implementation(),
                   "compiler": file_hash(compiler),
                   "distribution": file_hash(toolchain / "lib/rustlib/multirust-channel-manifest.toml"),
                   "arguments": normalized, "environment": env,
                   "cwd": relocation.identity(), "traced": traced,
                   "source": None if package.local else tree_hash(package.directory),
                   # A trace names the generated files it read; untraced,
                   # OUT_DIR counts whole.
                   "generated": tree_hash(Path(out)) if out and not traced else None}
    if components is not None:
        components.update({key: digest(value) for key, value in inputs.items()
                           if key not in ('schema', 'traced')})
    return Recipe(digest(inputs), traced)


def relocatable_depinfo(path, output, source, environment, relocation=UNRELOCATED, native=False):
    text = path.read_text()
    inputs = set()
    for line in text.splitlines():
        if line.startswith("# env-dep:"):
            continue  # Checked against the actual environment at every restore.
        elif ": " in line:
            for name in line.split(": ", 1)[1].split():
                # rustc names `include_str!("../README.md")` from src/ as
                # src/../README.md: judge where a path leads, not how it is
                # spelled. Generated inputs are keyed by OUT_DIR's whole content.
                place = os.path.normpath(name)
                if "\\" in name or not (Path(place).is_relative_to(source) or relocation.generated_input(place)):
                    raise Miss("compiler read an input outside its registry package")
                inputs.add(name)
    # Only what rustc read can ask it to bundle a static library: a file the
    # package carries but never compiles, such as a test, cannot. Every input
    # is keyed by content, and a dependency's macro that writes such a request
    # is refused in that dependency, whose consumers then lack provenance.
    # Without a native search directory a static library can only come from
    # the toolchain, so libc's cfg'd-out musl attributes ask for nothing.
    if native and static_native_source(sorted(inputs)):
        raise Miss("static native libraries require ordinary compilation")
    environment_dependencies(text, environment, relocation)
    return relocation.record_depinfo(text, output)


#: Files the dynamic loader and the allocator read whatever the compiler
#: compiles.
LOADER_FILES = frozenset({"/etc/ld.so.cache", "/etc/ld.so.preload", "/etc/malloc.conf"})
SYSTEM_LIBRARIES = ("/lib", "/lib64", "/usr/lib", "/usr/lib64", "/usr/local/lib")
SHARED_OBJECT = re.compile(r"lib[^/]*\.so(\.[0-9.]+)?\Z")
#: What rustc, its standard library and its allocator read of the kernel to
#: size themselves: the memory map, the CPU quota and the allocator's tuning.
KERNEL_FILES = re.compile(
    r"/proc/(?:self|thread-self|\d+)/(?:cgroup|maps|statm|stat|status|mountinfo|exe|auxv|limits)"
    r"|/proc/sys/vm/overcommit_memory|/proc/sys/kernel/osrelease|/proc/cpuinfo|/proc/meminfo|/proc/stat"
    r"|/sys/kernel/mm/transparent_hugepage/[a-z_]+"
    r"|/sys/fs/cgroup(?:/[^/]+)*/(?:cpu\.max|cgroup\.controllers|cpu\.cfs_quota_us|cpu\.cfs_period_us)"
    r"|/sys/fs/cgroup|/sys/devices/system/cpu/(?:online|possible|present)\Z")
DEVICES = frozenset({"/dev/null", "/dev/zero", "/dev/urandom", "/dev/random", "/dev/tty"})
#: The links a path walk through `/proc/self/fd/N` -- the Cargo home
#: scripts/cargo.sh hands over -- reads on its way to the directory it names,
#: which is then judged by its own place.
PROCESS_LINKS = re.compile(r"/proc(?:/(?:self|thread-self|\d+)(?:/fd(?:/\d+)?)?)?\Z")
#: rustc's own temporary directories, which it creates and removes itself.
COMPILER_TEMPORARY = re.compile(r"rustc[A-Za-z0-9]{6}\Z")


def within(path, prefix):
    return path == prefix or path.startswith(prefix.rstrip("/") + "/")


class Observed:
    """What a traced compilation read, by the role of where it lies.

    The checkout, the target directory and this unit's OUT_DIR are keyed by
    their content below them, wherever this build placed them. The toolchain,
    the registry's pinned sources and this unit's outputs -- which other parts
    of the key already hold -- are passed over, and so are the dynamic
    loader's own files and the few kernel files rustc and its allocator read
    to size themselves. Anything else on the host is keyed by its absolute
    path. A compilation that read its environment block, any other kernel
    file or device, or wrote outside its outputs, is never recorded.

    An input is one record `[kind, role, path, value]`: `file` and its
    content's digest, `absent`, `type` of what a probe found, `listing` of a
    directory's names, `link` and the link's content, and `place`: the name
    of the checkout an output that names it was compiled in.
    """

    def __init__(self, compiler, arguments, environment, relocation):
        self.package = relocation.package
        profile = relocation.profile
        target = environment.get("CARGO_TARGET_DIR") or (str(Path(profile).parent) if profile else None)
        self.target = target if target and REMAPPABLE.match(target) else None
        keyed = []
        if self.target:
            names = {self.target, os.path.realpath(self.target)}
            below = self.package.relative(self.target)
            if below is not None:
                names.update(name + "/" + below for name in self.package.spellings())
            keyed += [(name, "target") for name in names]
        keyed += [(name, "checkout") for name in self.package.spellings()]
        # OUT_DIR by what the compilation read of it: a build script may leave
        # files no compilation reads, such as feature probes it compiled with
        # its own paths in them.
        self.generated = relocation.out_dir
        if self.generated:
            keyed += [(name, "generated") for name in {self.generated, os.path.realpath(self.generated)}]
        self.keyed = sorted(keyed, key=lambda pair: len(pair[0]), reverse=True)
        compiler_path = Path(resolve_compiler(compiler, environment))
        resolved_compiler = compiler_path.resolve()
        output = option(arguments, "--out-dir")
        passed = set()
        if len(compiler_path.parents) >= 2:
            passed.add(os.fspath(compiler_path.parents[1]))
        if len(resolved_compiler.parents) >= 2:
            passed.add(os.fspath(resolved_compiler.parents[1]))
        home = environment.get("CARGO_HOME")
        homes = [home, os.path.realpath(home)] if home else []
        homes.append(os.path.join(os.path.expanduser("~"), ".cargo"))
        for name in homes:
            passed.update({os.path.join(name, "registry/src"), os.path.join(name, "git/checkouts"),
                           os.path.realpath(os.path.join(name, "registry/src"))})
        # A dependency linked into this store is read through its object,
        # named by the digest of the content the key already holds.
        if store := environment.get("SEEDDESK_COMPILER_CACHE"):
            passed.update({os.path.join(store, "objects"), os.path.join(os.path.realpath(store), "objects")})
        # Cargo 1.100+ places each dependency in its own `build/<pkg>/<hash>/out`
        # directory outside this unit's `--out-dir`. Direct `--extern` artifacts
        # are already hashed by content into the recipe key, and `-L dependency=`
        # directories hold Cargo's transitive crate outputs just as `deps/` did.
        for index, arg in enumerate(arguments):
            if arg == "-L" and index + 1 < len(arguments):
                kind, separator, directory = arguments[index + 1].partition("=")
                if separator and kind == "dependency" and directory:
                    passed.update({directory, os.path.realpath(directory)})
            elif arg == "--extern" and index + 1 < len(arguments):
                _name, separator, filename = arguments[index + 1].partition("=")
                if separator and filename:
                    passed.update({filename, os.path.realpath(filename)})
                    artifact = Path(filename)
                    if artifact.suffix in (".rlib", ".rmeta", ".so"):
                        for ext in (".rlib", ".rmeta"):
                            sibling = os.fspath(artifact.with_suffix(ext))
                            passed.update({sibling, os.path.realpath(sibling)})
        self.writable = {output, os.path.realpath(output)} if output else set()
        self.passed = passed | self.writable
        self.temporary = os.path.realpath(environment.get("TMPDIR") or "/tmp")
        # Cargo's jobserver, which the compiler opens by name or reopens by
        # the descriptors it was handed.
        makeflags = environment.get("CARGO_MAKEFLAGS", "")
        self.jobserver = set()
        if fifo := re.search(r"--jobserver-(?:auth|fds)=fifo:(\S+)", makeflags):
            self.jobserver.add(fifo.group(1))
        if pipe := re.search(r"--jobserver-(?:auth|fds)=(\d+),(\d+)", makeflags):
            self.jobserver.update(f"{prefix}/{descriptor}" for prefix in ("/dev/fd", "/proc/self/fd")
                                  for descriptor in pipe.groups())
        self.ancestors = set()
        for root in [name for name, _ in self.keyed] + sorted(self.passed) + [self.temporary]:
            for parent in Path(root).parents:
                self.ancestors.add(os.fspath(parent))
        self.hashes = {}

    def compiler_temporary(self, path):
        below = os.path.relpath(path, self.temporary) if within(path, self.temporary) else None
        return below is not None and COMPILER_TEMPORARY.match(below.split("/", 1)[0]) is not None

    def role(self, path):
        """`(role, path)` for a keyed place, `pass` for one other parts of the
        key hold or no compilation depends on, or None for the rest of the host."""
        for root, role in self.keyed:
            if within(path, root):
                if any(within(path, name) for name in self.passed):
                    return "pass"
                return role, path[len(root) + 1:] if path != root else ""
        if any(within(path, name) for name in self.passed) or self.compiler_temporary(path):
            return "pass"
        return None

    def classify(self, access):
        """The record one access contributes, `pass`, or a refusal."""
        path = access.path
        if path in self.jobserver or path in DEVICES:
            return "pass"
        if access.kind == "write":
            if any(within(path, name) for name in self.writable) or self.compiler_temporary(path):
                return "pass"
            raise Miss("untraceable compilation: it wrote outside its outputs")
        if access.kind in ("probe", "link") and path in self.ancestors:
            # A directory on the way to the build's places, asked about while
            # finding them, wherever this build put them.
            return "pass"
        place = self.role(path)
        if place is None and access.resolved and access.resolved != path:
            place = self.role(access.resolved)
        if place == "pass":
            return "pass"
        if place is None:
            if access.kind in ("probe", "link") and PROCESS_LINKS.match(path):
                return "pass"
            if path in ("/proc/self/environ", "/proc/thread-self/environ") or re.fullmatch(r"/proc/\d+/environ", path):
                raise Miss("untraceable compilation: it read its environment block")
            if within(path, "/proc") or within(path, "/sys"):
                if KERNEL_FILES.fullmatch(path) or (access.kind == "probe" and path in ("/proc", "/sys")):
                    return "pass"
                raise Miss("untraceable compilation: it read the kernel's state")
            if within(path, "/dev"):
                if path in DEVICES:
                    return "pass"
                raise Miss("untraceable compilation: it opened a device")
            if path in LOADER_FILES:
                return "pass"
            if any(within(path, name) for name in SYSTEM_LIBRARIES) and (
                    SHARED_OBJECT.match(Path(path).name) or not access.found or access.kind == "probe"
                    or "glibc-hwcaps" in path):
                return "pass"
            if path in self.ancestors:
                raise Miss("untraceable compilation: it read a directory above the build")
            role, relative = "external", path
        else:
            role, relative = place
        return self.record(access.kind, role, relative, access)

    def location(self, role, relative):
        if role == "external":
            return relative
        root = {"checkout": self.package.checkout, "target": self.target, "generated": self.generated}.get(role)
        if root is None:
            raise Miss("compiler cache entry names a place this build lacks")
        return os.path.join(root, relative) if relative else root

    def record(self, kind, role, relative, access):
        path = self.location(role, relative)
        if kind == "link":
            return ["link", role, relative, access.target]
        if not access.found:
            return ["absent", role, relative, ""]
        if kind == "listing" or (kind == "read" and os.path.isdir(path)):
            return ["listing", role, relative, self.listing(path)]
        if kind == "read":
            return ["file", role, relative, self.content(path)]
        return ["type", role, relative, self.kind_of(path)]

    def content(self, path):
        info = os.stat(path)
        signature = (info.st_dev, info.st_ino, info.st_size, info.st_mtime_ns, info.st_ctime_ns)
        known = self.hashes.get(path)
        if known is None or known[0] != signature:
            known = self.hashes[path] = (signature, file_hash(path))
        return known[1]

    @staticmethod
    def listing(path):
        return digest(sorted(os.listdir(path)))

    @staticmethod
    def kind_of(path):
        mode = os.lstat(path).st_mode
        return ("link" if stat.S_ISLNK(mode) else "directory" if stat.S_ISDIR(mode)
                else "file" if stat.S_ISREG(mode) else "other")

    def inputs(self, accesses, began):
        """Every input of a traced compilation that started at `began`, or a
        refusal. An input that changed after the compiler started may not be
        what it read, so it refuses the record too."""
        records = {}
        for access in accesses:
            entry = self.classify(access)
            if entry == "pass":
                continue
            records[(entry[0], entry[1], entry[2])] = entry
        for kind, role, relative, _ in records.values():
            if kind in ("file", "listing"):
                info = os.stat(self.location(role, relative))
                if info.st_mtime_ns >= began or info.st_ctime_ns >= began:
                    raise Miss("compiler input changed")
        return sorted(records.values())

    def current(self, entry):
        """The value `entry`'s input has here, or None when it is gone."""
        kind, role, relative, _ = entry
        path = self.location(role, relative)
        try:
            if kind == "file":
                return self.content(path) if os.path.isfile(path) else None
            if kind == "absent":
                return "" if not os.path.exists(path) else None
            if kind == "type":
                return self.kind_of(path)
            if kind == "listing":
                return self.listing(path) if os.path.isdir(path) else None
            if kind == "link":
                return os.readlink(path)
            if kind == "place" and role == "checkout" and not relative:
                return self.package.shown()
        except (OSError, Miss):
            return None
        raise Miss("compiler cache entry names an input it cannot check")

    def matches(self, inputs):
        if not isinstance(inputs, list):
            return False
        for entry in inputs:
            if (not isinstance(entry, list) or len(entry) != 4 or not all(isinstance(part, str) for part in entry)
                    or entry[1] not in ("checkout", "target", "generated", "external")
                    or (entry[1] == "external") != entry[2].startswith("/") or ".." in Path(entry[2]).parts):
                return False
            try:
                if self.current(entry) != entry[3]:
                    return False
            except Miss:
                return False
        return True

    def signature(self, inputs):
        """These inputs as this checkout holds them: what two builds compiling
        the very same sources agree on, and others do not."""
        try:
            return digest([list(entry[:3]) + [self.current(entry)] for entry in inputs])
        except (Miss, TypeError, ValueError, IndexError):
            return digest([None, inputs])


def traced_depinfo(path, output, environment, relocation, accesses):
    """A traced compilation's dep-info, once every input rustc reported is
    one the trace saw it read: otherwise the trace is not the whole story."""
    text = path.read_text()
    seen = set()
    for access in accesses:
        if access.kind == "read" and access.found:
            seen.add(access.path)
            if access.resolved:
                seen.add(access.resolved)
    for line in text.splitlines():
        if line.startswith("# env-dep:"):
            name = line.removeprefix("# env-dep:").partition("=")[0]
            if name in VARYING_ENVIRONMENT or name in WRAPPER_ENVIRONMENT:
                raise Miss("unsupported environment dependency")
        elif ": " in line and not line.startswith("#"):
            target = line.split(": ", 1)[0]
            if target.endswith((".d", ".rlib", ".rmeta")):
                for name in line.split(": ", 1)[1].split():
                    if "\\" in name:
                        raise Miss("escaped compiler input requires ordinary compilation")
                    place = os.path.normpath(os.path.join(os.getcwd(), name))
                    if place not in seen and os.path.realpath(place) not in seen:
                        raise Miss("untraceable compilation: the trace missed an input rustc reported")
    environment_dependencies(text, environment, relocation)
    return relocation.record_depinfo(text, output)


def compiler_messages(data, output, relocation=UNRELOCATED):
    """The compiler's messages as a record keeps them, or a refusal.

    Warnings and the future-incompatibility report are kept and replayed on a
    hit, so Cargo shows them exactly as a compilation here would: every path
    in them is one the remapping already made the same in every checkout,
    or the output directory, which a restore puts back where this build has
    it. A message still naming a per-build directory, an error, or anything
    that is not one of rustc's JSON messages is never kept.
    """
    for line in data.splitlines():
        try:
            message = json.loads(line)
        except (ValueError, RecursionError):
            raise Miss('compiler diagnostics require ordinary compilation') from None
        if (not isinstance(message, dict)
                or message.get("$message_type") not in ("artifact", "diagnostic", "future_incompat", "unused_extern")
                or str(message.get("level", "")).startswith("error")
                or message.get("lint_level") in ("deny", "forbid")):
            raise Miss("compiler diagnostics require ordinary compilation")
    text = data.decode().replace(str(output) + "/", "@SEEDDESK_OUTPUT@/")
    if any(needle.decode() in text for needle in relocation.build_paths()):
        raise Miss("compiler diagnostics name a build path")
    return text


@contextmanager
def unit_lock(cache, key):
    fd = None
    try:
        directory = cache / "locks"
        directory.mkdir(parents=True, exist_ok=True)
        # Fixed 256-bucket striping keeps locks/ bounded instead of leaking
        # one lock file per unique 64-hex compilation key.
        lock_file = directory / f"bucket-{key[:2]}"
        fd = os.open(lock_file, os.O_CREAT | os.O_RDWR | os.O_NOFOLLOW, 0o600)
        if not acquire_flock(fd, LockMode.EXCLUSIVE, blocking=False, purpose=LockPurpose.DEPENDENCY_COMPILATION):
            print("Waiting for another build to finish this dependency. "
                  "Requested purpose=dependency_compilation. Published acquisition: "
                  + describe_lock(lock_file), file=sys.stderr, flush=True)
            acquire_flock(fd, LockMode.EXCLUSIVE, blocking=True, purpose=LockPurpose.DEPENDENCY_COMPILATION)
        publish_exclusive_context(fd, LockPurpose.DEPENDENCY_COMPILATION,
                                 provenance=LockProvenance.FORK_INHERITED_PROCESS_TREE_ORIGIN)
    except OSError:
        if fd is not None:
            # A publication that failed after the lock was taken must not
            # leave it held by a child another thread is starting.
            with suppress(OSError):
                release_flock(fd)
            os.close(fd)
        yield None
        return
    try:
        yield fd
    finally:
        release_flock(fd)
        os.close(fd)


def restore(cache, key, paths, depinfo, output, relocation=UNRELOCATED):
    record_path = cache / "units" / (key + ".json")
    if record_path.stat().st_size > 4 * 1024 * 1024:
        raise Miss('oversized compiler cache entry')
    record = json.loads(record_path.read_text())
    if (not isinstance(record, dict) or record.get("schema") != SCHEMA
            or not isinstance(record.get("objects"), dict) or not record["objects"]
            or not isinstance(record.get("depinfo"), str) or not isinstance(record.get("stderr"), str)):
        raise Miss("incomplete compiler cache entry")
    compiler_messages(record['stderr'].encode(), output)
    recorded_environment = record.get('env_dependencies')
    if (not isinstance(recorded_environment, dict) or len(recorded_environment) > 4096
            or any(not isinstance(name, str) or not NAME.fullmatch(name)
                   or not isinstance(value, str) or not HEX.fullmatch(value)
                   for name, value in recorded_environment.items())
            or set(recorded_environment) != set(environment_dependencies(record['depinfo'], os.environ))):
        raise Miss('invalid compiler environment record')
    if any(digest(relocation.relocate(os.environ.get(name))) != value for name, value in recorded_environment.items()):
        raise Miss('compiler environment changed')
    restored_depinfo = relocation.restore_depinfo(record["depinfo"], output)
    allowed = {path.name: path for path in paths}
    if set(record["objects"]) != set(allowed):
        raise Miss("compiler cache entry is missing an output")
    for name, checksum in record["objects"].items():
        if name not in allowed or file_hash(object_path(cache, checksum)) != checksum:
            raise Miss("compiler cache entry failed validation")
    output.mkdir(parents=True, exist_ok=True)
    # Restore metadata first, so only a library with metadata from this exact
    # successful compiler result can become a shared output.
    for name, checksum in sorted(record["objects"].items(), key=lambda item: not item[0].endswith(".rmeta")):
        path = allowed[name]
        if path.with_suffix(".rmeta").name in record["objects"] and has_private_metadata(path):
            share_object(cache, checksum, path)
        else:
            # A copy needs no reference: an object deleted under it fails
            # this restore, which then compiles instead.
            materialize_object(object_path(cache, checksum), path, share_library=False)
    atomic_file.write_text(depinfo, restored_depinfo)
    from cache_maintenance import atomic
    record["last_use"] = time.time()
    atomic(cache / "units" / (key + ".json"), record)
    # Only now announce metadata: Cargo may immediately launch a dependent.
    # No fallible cache bookkeeping may follow this pipeline notification.
    sys.stderr.write(record["stderr"].replace("@SEEDDESK_OUTPUT@/", str(output) + "/"))


class Tracing:
    """A traced recipe's compilation: what it is keyed by before its inputs,
    how those inputs are read, and the tracer that observes it."""

    def __init__(self, recipe, observed, tracer):
        self.recipe = recipe
        self.observed = observed
        self.tracer = tracer


def candidates(cache, recipe):
    """The input sets recorded for `recipe`, most recently used first."""
    directory = cache / "inputs" / recipe
    named = []
    try:
        for entry in os.scandir(directory):
            # Another build may retire an input set while this one looks.
            with suppress(OSError):
                if re.fullmatch(r"[0-9a-f]{64}\.json", entry.name) and entry.is_file(follow_symlinks=False):
                    info = entry.stat(follow_symlinks=False)
                    named.append((info.st_mtime_ns, info.st_size, entry.path))
    except OSError:
        return []
    named.sort(reverse=True)
    found = []
    for _, size, path in named[:2 * CANDIDATES]:
        try:
            if size > 4 * 1024 * 1024:
                continue
            value = json.loads(Path(path).read_text())
        except (OSError, ValueError, RecursionError):
            continue
        if isinstance(value, dict) and isinstance(value.get("inputs"), list):
            found.append((Path(path), value["inputs"]))
    return found


def remember(cache, recipe, unit, inputs):
    """Keep `inputs` as one of `recipe`'s input sets, retiring the least
    recently used beyond CANDIDATES."""
    from cache_maintenance import atomic
    directory = cache / "inputs" / recipe
    directory.mkdir(parents=True, exist_ok=True)
    atomic(directory / (unit + ".json"), {"schema": SCHEMA, "unit": unit, "inputs": inputs})
    kept = sorted(directory.glob("*.json"), key=lambda path: path.stat().st_mtime_ns, reverse=True)
    for stale in kept[CANDIDATES:]:
        stale.unlink(missing_ok=True)


def traced_compile(compiler, arguments, descriptors, relocation, tracing):
    """Compile under the tracer; the accesses it saw, or the refusal that
    keeps this compilation private. A tracer that failed before the
    compiler started is not the compiler's failure: it compiles untraced."""
    with tempfile.TemporaryDirectory(prefix="seeddesk-compiler-trace-") as directory:
        began = time.time_ns()
        command = [*compiler_trace.command(tracing.tracer, directory), compiler, *arguments,
                   *relocation.arguments()]
        result = measured_compile(command[0], command[1:], descriptors)
        if result.returncode and not compiler_trace.launched(directory, compiler):
            result = measured_compile(compiler, [*arguments, *relocation.arguments()], descriptors)
            return result, None, Miss("untraceable compilation: this host cannot trace one"), began
        if result.returncode:
            return result, None, None, began
        try:
            return result, compiler_trace.read(directory, compiler=compiler, cwd=os.getcwd()), None, began
        except (compiler_trace.Refused, OSError, UnicodeDecodeError) as error:
            return result, None, Miss(f"untraceable compilation: {error}"), began


def execute(compiler, arguments, cache, source, key, descriptors, relocation=UNRELOCATED, tracing=None):
    """Restore `key`'s entry, or compile and record one.

    For a traced recipe (`tracing`), `key` is the entry whose inputs matched,
    if any; a miss compiles under the tracer, and the entry it records is
    keyed by the recipe together with the inputs that trace found.
    """
    output, paths, depinfo = outputs(arguments)
    if key:
        try:
            with OBSERVATION.phase('lookup'):
                restore(cache, key, paths, depinfo, output, relocation)
            event("hit")
            return 0
        except (OSError, ValueError, KeyError, TypeError, RecursionError, Miss) as error:
            if isinstance(error, FileNotFoundError) and error.filename == str(cache / 'units' / (key + '.json')):
                OBSERVATION.reason = 'input_changed' if OBSERVATION.changed else 'cold'
            elif isinstance(error, Miss) and str(error) == 'compiler environment changed':
                OBSERVATION.reason = 'environment_changed'
            else:
                OBSERVATION.reason = 'invalid_record'
            # A partially restored entry must never remain a writable alias.
            detach(paths)
    refusal = accesses = began = None
    if tracing:
        result, accesses, refusal, began = traced_compile(compiler, arguments, descriptors, relocation, tracing)
    else:
        result = measured_compile(compiler, [*arguments, *relocation.arguments()], descriptors)
    event("compiled" if key or tracing else "uncacheable")
    if result.returncode:
        return result.returncode if result.returncode > 0 else 128 - result.returncode
    package = relocation.package
    try:
        record = None
        unit = key
        with OBSERVATION.phase('hashing'):
            recipe = (tracing.recipe.key if tracing else key)
            unchanged = recipe and compilation_key(compiler, arguments, os.environ, package,
                                                   tracer=tracing.tracer if tracing else None).key == recipe
        if result.stdout:
            OBSERVATION.reason = 'compiler_diagnostics'
        elif recipe and not unchanged:
            OBSERVATION.reason = 'input_changed'
        elif refusal is not None:
            OBSERVATION.reason = reason(refusal)
        if unchanged and refusal is None and not result.stdout and OBSERVATION.reason != 'compiler_diagnostics':
            try:
                # Remapping covers paths rustc writes as paths; a build path
                # an output carries any other way keeps it out of the store.
                # A path library that names the checkout alone -- a constant
                # its macros compare callers' directories with -- is the same
                # compilation for this checkout, as this build names it, and
                # is kept for that one alone.
                embedded = relocation.embedded([path for path in paths if path.is_file()])
                bound = None
                if embedded:
                    if not tracing or not package.local or embedded - {
                            name.encode() for name in package.spellings()}:
                        raise Miss("compiler output embeds a build path")
                    bound = package.shown()
                if tracing:
                    with OBSERVATION.phase('hashing'):
                        inputs = tracing.observed.inputs(accesses, began)
                        if bound:
                            inputs = sorted([*inputs, ["place", "checkout", "", bound]])
                    unit = digest([recipe, inputs])
                    recorded_depinfo = traced_depinfo(depinfo, output, os.environ, relocation, accesses)
                else:
                    recorded_depinfo = relocatable_depinfo(depinfo, output, package.directory, os.environ,
                                                           relocation, native_search(arguments, relocation))
                record = {"schema": SCHEMA, "last_use": time.time(), "depinfo": recorded_depinfo,
                          "stderr": compiler_messages(result.stderr, output, relocation),
                          "env_dependencies": environment_dependencies(depinfo.read_text(), os.environ, relocation)}
            except (OSError, ValueError, Miss) as error:
                OBSERVATION.reason = reason(error)
        share_library = any(path.suffix == ".rmeta" for path in paths)
        with OBSERVATION.phase('publication'):
            # An unsupported link-only output can neither be replayed nor
            # shared without rewinding Cargo's clock. Do not store a spare copy.
            objects = {path.name: install_object(cache, path, share_library=share_library)
                       for path in paths if path.is_file()
                       and (record is not None or (share_library and has_private_metadata(path)))}
        with OBSERVATION.phase('publication'):
            if record is not None and objects:
                record["objects"] = objects
                for checksum in objects.values():
                    marker = replayable_object(cache, checksum)
                    marker.parent.mkdir(parents=True, exist_ok=True)
                    marker.touch(exist_ok=True)
                directory = cache / "units"
                directory.mkdir(parents=True, exist_ok=True)
                fd, temporary = tempfile.mkstemp(prefix=".unit-", dir=directory)
                try:
                    with os.fdopen(fd, "w") as stream:
                        json.dump(record, stream, sort_keys=True)
                    os.replace(temporary, directory / (unit + ".json"))
                finally:
                    Path(temporary).unlink(missing_ok=True)
                if tracing:
                    remember(cache, recipe, unit, inputs)
    except (OSError, ValueError, Keep, Miss) as error:
        OBSERVATION.reason = reason(error)  # Successful compilation stands.
    return 0


def measured_compile(compiler, arguments, descriptors, stream=True):
    before = resource.getrusage(resource.RUSAGE_CHILDREN)
    started = time.monotonic()
    with OBSERVATION.phase('compiler'):
        if stream:
            result = compile_stream([compiler, *arguments], descriptors)
        else:
            result = subprocess.CompletedProcess([], subprocess.call([compiler, *arguments], pass_fds=descriptors))
    ended = time.monotonic()
    after = resource.getrusage(resource.RUSAGE_CHILDREN)
    OBSERVATION.compiler_cpu += after.ru_utime + after.ru_stime - before.ru_utime - before.ru_stime
    # The largest resident set of any child this wrapper waited for, in KiB:
    # the compiler, which is the one large child a wrapper runs.
    OBSERVATION.compiled(started, ended, after.ru_maxrss * 1024)
    return result


def compile_stream(command, descriptors):
    # Cargo schedules dependent compilations as soon as rustc reports metadata.
    # Retain a copy for possible replay without delaying that live notification.
    captured = {"stdout": bytearray(), "stderr": bytearray()}
    with subprocess.Popen(command, stdout=subprocess.PIPE, stderr=subprocess.PIPE, pass_fds=descriptors) as child:
        with selectors.DefaultSelector() as selector:
            selector.register(child.stdout, selectors.EVENT_READ, ("stdout", sys.stdout.buffer))
            selector.register(child.stderr, selectors.EVENT_READ, ("stderr", sys.stderr.buffer))
            while selector.get_map():
                for ready, _ in selector.select():
                    data = os.read(ready.fd, 65536)
                    if not data:
                        selector.unregister(ready.fileobj)
                        continue
                    name, destination = ready.data
                    destination.write(data)
                    destination.flush()
                    if len(captured[name]) < 4 * 1024 * 1024:
                        captured[name].extend(data)
                    else:
                        # Streaming remains exact; a truncated observation may
                        # never become a reusable compiler diagnostic record.
                        OBSERVATION.reason = 'compiler_diagnostics'
        status = child.wait()
    return subprocess.CompletedProcess(command, status, bytes(captured["stdout"]), bytes(captured["stderr"]))


def build_script(arguments):
    """Whether this is the compilation of a package's build script."""
    return (option(arguments, "--crate-name") or "").startswith("build_script_")


def remapping(compiler, arguments, package):
    """What a compilation of `package` adds to Cargo's arguments however it
    compiles: with the cache or without, recorded or not.

    A library is remapped wherever it is compiled (`Relocation.arguments`).
    One compiled unremapped would name its checkout in its metadata, every
    library inlining its generic code would carry that name too, and a tree
    Cargo keeps fresh would bind them to the checkout for as long as it
    lives. An executable or test harness of the checkout's own is remapped
    to the checked-test link where it compiles through it
    (`Relocation.executable_arguments`). A lint of the checkout's own
    libraries and a build script compile as Cargo asked.
    """
    if package is None:
        return []
    relocation = Relocation(arguments, os.environ, package)
    rustc = Path(compiler).name == "rustc"
    if option(arguments, "--crate-type") in {"lib", "rlib", "proc-macro"} and "--test" not in arguments:
        return relocation.arguments() if rustc or not package.local else []
    if package.local and rustc and not build_script(arguments):
        return relocation.executable_arguments()
    return []


def _rustc(compiler, arguments):
    compiler = resolve_compiler(compiler, os.environ)
    cache = Path(os.environ["SEEDDESK_COMPILER_CACHE"])
    descriptors = inherited_descriptors()
    try:
        _, paths, _ = outputs(arguments)
        detach(paths)
    except (ValueError, Miss):
        OBSERVATION.reason = 'compiler_probe'
        return measured_compile(compiler, arguments, descriptors, False).returncode
    crate_type = option(arguments, "--crate-type")
    try:
        package = package_of(os.environ, arguments)
    except (ValueError, Miss):
        package = None
    if os.environ.get("SEEDDESK_COMPILER_CACHE_DISABLED") == "1":
        OBSERVATION.reason = 'disabled'
        return measured_compile(compiler, [*arguments, *remapping(compiler, arguments, package)],
                                descriptors, False).returncode
    if package is None:
        OBSERVATION.reason = 'local_source'
        return measured_compile(compiler, arguments, descriptors, False).returncode
    if package.local and (crate_type not in {"lib", "rlib"} or "--test" in arguments
                          or Path(compiler).name != "rustc"):
        # The checkout's executables, tests, build scripts and lints are
        # never stored; their cost is measured apart.
        OBSERVATION.reason = 'local_source'
        OBSERVATION.scope = 'path_test' if "--test" in arguments else 'path_executable'
        return measured_compile(compiler, [*arguments, *remapping(compiler, arguments, package)],
                                descriptors, False).returncode
    if crate_type not in {"lib", "rlib", "proc-macro"}:
        OBSERVATION.reason = 'executable'
        return measured_compile(compiler, arguments, descriptors, False).returncode
    OBSERVATION.scope = 'path' if package.local else 'registry'
    # Every library is remapped, cached or not, so even a unit only sharing
    # its bytes writes the same bytes in every checkout.
    relocation = Relocation(arguments, os.environ, package)
    tracer = os.environ.get(TRACER_ENVIRONMENT) or None
    components = {}
    try:
        with OBSERVATION.phase('hashing'):
            recipe = compilation_key(compiler, arguments, os.environ, package, components, tracer)
        try:
            OBSERVATION.changed = input_change(cache, arguments, os.environ, components)
        except (OSError, ValueError, TypeError):
            pass
    except (OSError, ValueError, Miss) as error:
        OBSERVATION.reason = 'macro_input' if crate_type == 'proc-macro' else reason(error)
        recipe = None
    if recipe is None:
        return execute(compiler, arguments, cache, package, None, descriptors, relocation)
    if not recipe.traced:
        with timed_unit_lock(cache, recipe.key) as lock:
            return execute(compiler, arguments, cache, package, recipe.key if lock is not None else None,
                           (*descriptors, lock) if lock is not None else descriptors, relocation)
    observed = Observed(compiler, arguments, os.environ, relocation)
    with OBSERVATION.phase('lookup'):
        known = candidates(cache, recipe.key)
        # Builds compiling the very same sources wait for one another; builds
        # compiling different sources of the same recipe do not.
        locking = digest([recipe.key, observed.signature(known[0][1])]) if known else recipe.key
    with timed_unit_lock(cache, locking) as lock:
        if lock is None:
            return execute(compiler, arguments, cache, package, None, descriptors, relocation)
        unit = None
        with OBSERVATION.phase('lookup'):
            known = candidates(cache, recipe.key)
            for path, inputs in known:
                if observed.matches(inputs):
                    unit = digest([recipe.key, inputs])
                    with suppress(OSError):
                        os.utime(path)
                    break
        if unit is None:
            OBSERVATION.reason = 'input_changed' if known else 'cold'
        return execute(compiler, arguments, cache, package, unit, (*descriptors, lock), relocation,
                       Tracing(recipe, observed, tracer))


@contextmanager
def timed_unit_lock(cache, key):
    started = time.monotonic()
    with unit_lock(cache, key) as lock:
        OBSERVATION.seconds['lock_wait'] += time.monotonic() - started
        yield lock


def observed_rustc(compiler, arguments):
    from build_cache import reference_lock_available, rustc_observation
    if (os.environ.get("SEEDDESK_COMPILER_CACHE_DISABLED") != "1"
            and not reference_lock_available(Path(os.environ["SEEDDESK_COMPILER_CACHE"]))):
        # No reference lock means no reuse or publication. Detach old
        # aliases exactly as in explicit disabled mode before compiling.
        os.environ['SEEDDESK_COMPILER_CACHE_DISABLED'] = '1'
    with rustc_observation(arguments) as observation:
        status = _rustc(compiler, arguments)
        observation['success'] = status == 0
        return status


def rustc(compiler, arguments):
    try:
        status = observed_rustc(compiler, arguments)
        return status if status >= 0 else 128 - status
    finally:
        OBSERVATION.finish()


def unmarked(environment):
    """`environment` without the remapping scheme's flag: a Cargo command
    this wrapper does not compile remaps nothing, so none of its units may
    claim the scheme."""
    flags = environment.get("CARGO_ENCODED_RUSTFLAGS")
    if not flags:
        return environment
    parts = flags.split(FLAG_SEPARATOR)
    kept = []
    index = 0
    while index < len(parts):
        if tuple(parts[index:index + len(REMAP_FLAGS)]) == REMAP_FLAGS:
            index += len(REMAP_FLAGS)
            continue
        kept.append(parts[index])
        index += 1
    result = dict(environment)
    if kept:
        result["CARGO_ENCODED_RUSTFLAGS"] = FLAG_SEPARATOR.join(kept)
    else:
        del result["CARGO_ENCODED_RUSTFLAGS"]
    return result


def run(root, command):
    environment = os.environ.copy()
    from compiler_cache_metrics import begin_job_report, finish_job_report
    job_report = begin_job_report(environment)
    if environment.get("SEEDDESK_COMPILER_CACHE") == "disabled" and not environment.get("RUSTC_WRAPPER"):
        # Even a disabled cache must detach existing aliases before rustc
        # writes, and remaps what it compiles as always. No store is created
        # or read by this diagnostic mode.
        environment["SEEDDESK_COMPILER_CACHE"] = str(root / "unused-disabled-cache")
        environment["SEEDDESK_COMPILER_CACHE_DISABLED"] = "1"
        environment["RUSTC_WRAPPER"] = str(root / "scripts/dependency_rustc.py")
        environment["SEEDDESK_APP_DEPENDENCY_CACHE"] = "disabled"
        environment[CHECKOUT_ENVIRONMENT] = str(root)
        os.execvpe(command[0], command, environment)
    if environment.get("RUSTC_WRAPPER") or environment.get("SEEDDESK_APP_DEPENDENCY_CACHE"):
        environment = unmarked(environment)
        os.execvpe(command[0], command, environment)
    try:
        cache = location(root, environment)
        if (not environment.get("SEEDDESK_COMPILER_CACHE") and cache.parent.exists()
                and cache.parent.stat().st_dev != cache.parent.parent.stat().st_dev):
            # An old broker masks shared state with tmpfs. Publishing there
            # would leave dangling target links when that sandbox exits.
            raise Miss("installed sandbox does not expose the durable store")
        cache.mkdir(mode=0o700, parents=True, exist_ok=True)
        metadata = cache.lstat()
        if not stat.S_ISDIR(metadata.st_mode) or metadata.st_uid != os.getuid():
            raise Miss("compiler cache is not an owned directory")
        # Old running brokers have not exposed the new shared directory yet.
        # They keep ordinary compilation until the installed session restarts.
        with tempfile.TemporaryFile(dir=cache):
            pass
        environment["SEEDDESK_COMPILER_CACHE"] = str(cache)
        environment["RUSTC_WRAPPER"] = str(root / "scripts/dependency_rustc.py")
        # The old per-app copying cache remains available for its explicit
        # diagnostic, but must not duplicate a globally supplied payload.
        environment["SEEDDESK_APP_DEPENDENCY_CACHE"] = "disabled"
        # The checkout's own libraries are keyed below it, and only where this
        # host can trace what a compilation read.
        environment[CHECKOUT_ENVIRONMENT] = str(root)
        environment[TRACER_ENVIRONMENT] = compiler_trace.available() or ""
    except (OSError, subprocess.SubprocessError, Miss):
        # Target links can outlive the process which exposed their store.
        # Ordinary compilation must still detach them when caching is absent,
        # and remap what it compiles as always.
        environment["SEEDDESK_COMPILER_CACHE"] = str(root / "unused-disabled-cache")
        environment["SEEDDESK_COMPILER_CACHE_DISABLED"] = "1"
        environment["RUSTC_WRAPPER"] = str(root / "scripts/dependency_rustc.py")
        environment[CHECKOUT_ENVIRONMENT] = str(root)
        os.execvpe(command[0], command, environment)
    with tempfile.NamedTemporaryFile(prefix="seeddesk-compiler-cache-") as statistics:
        environment["SEEDDESK_COMPILER_CACHE_STATS"] = statistics.name
        from build_cache import reference_lock_available
        migration_seconds = 0.0
        migration_lock_wait = 0.0
        # The command holds no store lease: every link it makes is published
        # with its reference under the short shared reference lock instead.
        usable = reference_lock_available(cache)
        if not usable:
            environment['SEEDDESK_COMPILER_CACHE_DISABLED'] = '1'
        result = subprocess.run(command, env=environment, pass_fds=inherited_descriptors())
        shared = 0
        if result.returncode == 0 and usable:
            migrating = time.monotonic()
            waited = OBSERVATION.seconds['lock_wait'] + OBSERVATION.seconds['lifetime_wait']
            try:
                shared = migrate_target(cache, environment)
            except (OSError, ValueError, Keep, Miss):
                pass
            migration_seconds = time.monotonic() - migrating
            migration_lock_wait = OBSERVATION.seconds['lock_wait'] + OBSERVATION.seconds['lifetime_wait'] - waited
        from compiler_cache_metrics import MAX_BYTES, summarize, retain
        evidence = summarize(statistics.read(MAX_BYTES + 1))
        evidence['seconds'].update(warm_migration=migration_seconds)
        evidence['seconds']['lock_wait'] = evidence['seconds'].get('lock_wait', 0.0) + migration_lock_wait
        retain(root, environment.get('CARGO_TARGET_DIR'), evidence)
        counters = evidence['counts']
    if counters or shared:
        print(f"Dependency cache: {counters.get('hit', 0)} compilations reused, "
              f"{counters.get('compiled', 0)} compiled, {counters.get('uncacheable', 0)} require ordinary compilation; "
              f"{shared / (1024 * 1024):.1f} MiB of existing libraries moved to shared storage.", file=sys.stderr)
    print('Compiler cache evidence: ' + json.dumps(evidence, sort_keys=True), file=sys.stderr)
    finish_job_report(job_report, evidence, result.returncode)
    return result.returncode if result.returncode >= 0 else 128 - result.returncode


def migrate_target(cache, environment):
    """Adopt warm registry libraries only while owning Cargo's target lock."""
    target = environment.get("CARGO_TARGET_DIR")
    home = environment.get("CARGO_HOME")
    if not target or not home:
        return 0
    shared = 0
    profiles = [Path(target) / name for name in ("debug", "release")]
    profiles.extend(path for name in ("debug", "release") for path in Path(target).glob(f"*/{name}"))
    for profile in profiles:
        try:
            fd = os.open(profile / ".cargo-lock", os.O_RDWR | os.O_NOFOLLOW)
        except OSError:
            continue
        held = False
        try:
            held = acquire_flock(fd, LockMode.EXCLUSIVE, blocking=False, purpose=LockPurpose.DEPENDENCY_COMPILATION)
            if not held:
                continue
            publish_exclusive_context(fd, LockPurpose.DEPENDENCY_COMPILATION)
            for path in (*(profile / "deps").glob("lib*.*"), *(profile / "build").glob("*/*/out/lib*.*")):
                if path.suffix not in {".rlib", ".rmeta", ".so"} or not path.is_file():
                    continue
                if path.is_symlink():
                    try:
                        adopt_link(cache, path, shared_object(path, cache).name)
                    except (OSError, Miss, AttributeError):
                        pass
                    continue
                if not has_private_metadata(path):
                    continue
                try:
                    depinfo = path.with_name(path.stem.removeprefix("lib") + ".d").read_text()
                    if not any(line.partition(": ")[0] == str(path.with_suffix(".rmeta"))
                               for line in depinfo.splitlines()):
                        # A leftover .rmeta from a different emission mode is
                        # not this library's Cargo clock.
                        continue
                    inputs = [item for line in depinfo.splitlines() if ": " in line and not line.startswith("#")
                              for item in line.split(": ", 1)[1].split()]
                    if not inputs or any(not Path(item).is_relative_to(Path(home) / "registry/src") for item in inputs):
                        continue
                    size = path.stat().st_size
                    install_object(cache, path, share_library=True)
                    shared += size
                except (OSError, ValueError, Keep, Miss):
                    continue
        finally:
            # Unlock before closing: a child another thread is starting holds
            # a copy of this description until its exec, and a close alone
            # would leave Cargo locked out for that long. Neither can unlock
            # a contending Cargo, whose description is its own.
            try:
                if held:
                    release_flock(fd)
            finally:
                os.close(fd)
    return shared


def main():
    if sys.argv[1:2] == ["rustc"]:
        return rustc(sys.argv[2], sys.argv[3:])
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", type=Path, required=True)
    parser.add_argument("command", nargs=argparse.REMAINDER)
    args = parser.parse_args()
    return run(args.root, args.command[1:] if args.command[:1] == ["--"] else args.command)


if __name__ == "__main__":
    sys.modules["compiler_cache"] = sys.modules[__name__]
    raise SystemExit(main())
