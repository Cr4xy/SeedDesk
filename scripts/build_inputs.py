#!/usr/bin/env python3
"""Compiler dependency facts shared by checked and production output reuse.

These readers describe observed and declared build inputs. They do not select
Test Jobs, compute verdict keys, or classify deployment reachability.
"""
from __future__ import annotations

from collections.abc import Iterable
from pathlib import Path
import functools
import hashlib
import json
import os
import re
import stat

from component_store import StoreError, admit_memory, json_chunks


class Ineligible(RuntimeError):
    """Input evidence is unavailable; ordinary compilation remains valid."""


class ChangedInput(str):
    """A current input differs or disappeared; still a reason for reuse callers.

    Keep malformed witnesses and other read failures as ordinary reasons so
    result authorities can distinguish a source refusal from broken evidence.
    """


def _unescape(token: str) -> str:
    if "\\" not in token:
        return token
    result = []
    index = 0
    while index < len(token):
        character = token[index]
        if character == "\\" and index + 1 < len(token) and token[index + 1] in " \\#:":
            result.append(token[index + 1])
            index += 2
            continue
        if character == "\\":
            raise Ineligible(f"dep-info names a path this reader cannot take apart: {token!r}")
        result.append(character)
        index += 1
    return "".join(result)


def _depinfo_tokens(stream):
    """Tokens and delimiters without hydrating a potentially enormous rule."""
    pending = ""
    separators = re.compile(r"(?<!\\) |[\n\r\v\f\x1c-\x1e\x85\u2028\u2029]")
    while block := stream.read(64 * 1024):
        pending += block
        start = 0
        for match in separators.finditer(pending):
            yield pending[start:match.start()], match.group()
            start = match.end()
        pending = pending[start:]
        try:
            admit_memory(len(pending), expansion=8)
        except StoreError as error:
            raise Ineligible(f"dep-info token cannot fit available memory: {error}") from error
    yield pending, ""


def depinfo_facts(stream):
    """Yield (path, value) or (environment, (name, value)) facts in file order.

    Rule escaping and environment values match parse_depinfo's historical
    grammar. A long dependency rule is consumed one token at a time.
    """
    first = True
    comment = None
    blank = False
    for token, separator in _depinfo_tokens(stream):
        newline = separator != " "
        if first:
            first = False
            if token.startswith("#"):
                comment = token
            elif not token.strip():
                blank = True
            elif not token.endswith(":"):
                raise Ineligible(f"a dep-info line is not a rule: {token[:200]!r}")
        elif comment is not None:
            # Retain environment comments exactly, discard other diagnostics.
            if comment == "#" or comment.startswith("# env-dep:"):
                comment += " " + token
                try:
                    admit_memory(len(comment), expansion=8)
                except StoreError as error:
                    raise Ineligible(str(error)) from error
            else:
                comment = "# ignored"
        elif blank:
            if token.strip():
                raise Ineligible(f"a dep-info line is not a rule: {token[:200]!r}")
        elif token:
            yield "path", _unescape(token)
        if newline:
            if comment is not None and comment.startswith("# env-dep:"):
                name, equals, value = comment[len("# env-dep:"):].partition("=")
                yield "environment", (name, value if equals else None)
            first, comment, blank = True, None, False


def parse_depinfo_stream(stream) -> tuple[list[str], dict[str, str | None]]:
    """Compatibility collection with resource admission, using the token stream."""
    paths, environment = [], {}
    size = 0
    for kind, value in depinfo_facts(stream):
        if kind == "path":
            paths.append(value)
            size += len(value) * 4 + 64
        else:
            name, text = value
            environment[name] = text
            size += (len(name) + len(text or "")) * 4 + 128
        try:
            admit_memory(size)
        except StoreError as error:
            raise Ineligible(str(error)) from error
    return paths, environment


def parse_depinfo(text: str) -> tuple[list[str], dict[str, str | None]]:
    import io
    return parse_depinfo_stream(io.StringIO(text))


def depinfo_paths(filenames: Iterable[str]) -> list[Path]:
    """The dep-info rustc or Cargo wrote beside a unit's outputs: `<crate>-<hash>.d`
    beside a library or test executable, `<name>.d` beside an executable Cargo
    uplifted, and `build_script_build-<hash>.d` beside a build script."""

    found: list[Path] = []
    for filename in filenames:
        path = Path(filename)
        stem = path.name
        if path.suffix in (".rlib", ".rmeta", ".so", ".a", ".dylib"):
            stem = path.stem.removeprefix("lib")
        candidates = [path.with_name(stem + ".d"), path.with_name(path.name + ".d")]
        if path.name == "build-script-build":
            candidates += sorted(path.parent.glob("build_script_build-*.d"))
        for candidate in candidates:
            if candidate.is_file():
                if candidate not in found:
                    found.append(candidate)
                break
    return found


def text_lines(stream):
    """Read compiler text lines with admitted storage for a partial line."""
    pending = ""
    separators = re.compile(r"[\n\r\v\f\x1c-\x1e\x85\u2028\u2029]")
    while block := stream.read(64 * 1024):
        pending += block
        start = 0
        for match in separators.finditer(pending):
            yield pending[start:match.start()]
            start = match.end()
        pending = pending[start:]
        try:
            admit_memory(len(pending), expansion=8)
        except StoreError as error:
            raise Ineligible(str(error)) from error
    if pending:
        yield pending


def build_script_output(out_dir: Path | str) -> Path:
    """Where Cargo recorded a build script's stdout: `run/stdout` in Cargo 1.100+,
    or `output` beside `out/` in earlier Cargo releases."""
    parent = Path(out_dir).parent
    run_stdout = parent / "run" / "stdout"
    if run_stdout.is_file():
        return run_stdout
    return parent / "output"


def build_script_declarations(output: Path) -> tuple[list[str], list[str]]:
    """Every explicit file/environment invalidation, without whole-file reads."""
    changed, environment = [], []
    memory = 0
    try:
        with output.open(encoding="utf-8", errors="replace") as stream:
            for line in text_lines(stream):
                for prefix in ("cargo::", "cargo:"):
                    if line.startswith(prefix):
                        key, _, value = line[len(prefix):].partition("=")
                        if key == "rerun-if-changed":
                            changed.append(value)
                        elif key == "rerun-if-env-changed":
                            environment.append(value)
                        else:
                            break
                        memory += len(value) * 4 + 64
                        try:
                            admit_memory(memory)
                        except StoreError as error:
                            raise Ineligible(str(error)) from error
                        break
    except FileNotFoundError:
        raise Ineligible(f"the build script output {output} is missing") from None
    return changed, environment



def digest(value: object) -> str:
    result = hashlib.sha256()
    for block in json_chunks(value, canonical=True):
        result.update(block)
    return result.hexdigest()


_FILE_DIGESTS: dict[str, tuple[tuple[int, int, int, int, int], str]] = {}


def unchanged_since(path: Path, metadata: os.stat_result, began: int | None) -> None:
    """Refuse inputs changed since this compilation began, even if their
    contents or modification times were subsequently restored."""

    if began is not None and metadata.st_ctime_ns >= began:
        raise Ineligible(f"{path} changed while the test build ran")


def shared_folder(metadata: os.stat_result) -> bool:
    """Whether every process may add and remove entries in this folder:
    sticky and writable by all, as `/tmp`, `/var/tmp` and `/dev/shm` are."""

    mode = metadata.st_mode
    return stat.S_ISDIR(mode) and bool(mode & stat.S_ISVTX) and bool(mode & stat.S_IWOTH)


def absent_since(path: Path, began: int | None) -> None:
    """An absent input may have been removed during compilation. Its nearest
    existing parent shows whether: unchanged since the build began, nothing
    below it appeared or went, including when several parents are absent.

    A folder every process writes to changes with every unrelated file made
    or removed in it, so its change time says nothing about this path, and
    a verdict taken from it followed whatever else ran on the machine. Such
    an absence cannot be shown to have lasted the build: it is refused, every
    time, whatever that folder's change time is."""

    if began is None:
        return
    parent = path.parent
    while True:
        try:
            metadata = parent.stat()
        except FileNotFoundError:
            if parent == parent.parent:
                raise
            parent = parent.parent
            continue
        if shared_folder(metadata):
            raise Ineligible(f"{path} is absent, and {parent}, where it would lie, is a folder every process "
                             "writes to: whether it was there while the build ran cannot be shown")
        unchanged_since(parent, metadata, began)
        return


#: The descriptor view `scripts/cargo.sh` shows Cargo and every compiler it
#: starts the private Cargo home through.
CARGO_HOME_VIEW = "/proc/self/fd/9"
#: That private home's own name: `scripts/cargo.sh` makes one for each Cargo
#: command (`mktemp -d "/tmp/seeddesk-cargo-home.$INVOKING_UID.XXXXXXXXXXXX"`)
#: and removes it when the command ends. `cargo_home_name_check` keeps the
#: two spellings in step.
PRIVATE_CARGO_HOME = re.compile(r"/tmp/seeddesk-cargo-home\.[0-9]+\.[A-Za-z0-9]{12}")
#: Where Cargo unpacks below a Cargo home what a lockfile pins: each crate
#: archive, checked against the checksum the lockfile records, and each Git
#: source at the commit it records.
PINNED_CARGO_SOURCES = ("registry/src", "git/checkouts")


@functools.cache
def _shared_cargo_homes() -> tuple[str, ...]:
    """The account's shared Cargo home, `.cargo` in its home directory as the
    password database names it (`scripts/cargo.sh`'s `TRUSTED_HOME`), by
    that name and by where it really is."""

    import pwd

    try:
        home = os.path.join(pwd.getpwuid(os.geteuid()).pw_dir, ".cargo")
    except KeyError:
        return ()
    return tuple(sorted({home, os.path.realpath(home)}))


def cargo_home_source(path: str) -> bool:
    """Whether a compiler that read the normalized absolute `path` read it
    from a Cargo home, which is not a source to witness.

    Cargo and the compiler see the private home of the build's own Cargo
    command through its view; everything below the view is the home's, as
    always. A build script that resolves links (khronos_api's does) names the
    same files by where they are instead: below the private home's own name,
    where Cargo unpacked what the account's shared cache lacked and which the
    wrapper removes when the command ends, or below the shared Cargo home,
    which the private home links every package it holds from. By those names
    only what Cargo unpacked from the lockfile's pins passes, and nothing else
    of either home: the same files the view shows, judged as the view's are.
    The lockfile itself stays a witnessed input, so a crate that changed is a
    changed lockfile."""

    if path.startswith(CARGO_HOME_VIEW + "/"):
        return True
    private = PRIVATE_CARGO_HOME.match(path)
    homes = (private.group(),) if private else _shared_cargo_homes()
    return any(path.startswith(f"{home}/{pinned}/") for home in homes for pinned in PINNED_CARGO_SOURCES)


def file_digest(path: Path, *, began: int | None = None) -> str:
    """The SHA-256 of a regular file, remembered for as long as it is unchanged."""

    key = os.fspath(path)
    with open(path, "rb") as stream:
        metadata = os.fstat(stream.fileno())
        unchanged_since(path, metadata, began)
        if not stat.S_ISREG(metadata.st_mode):
            raise Ineligible(f"{path} is not a regular file")
        identity = (metadata.st_dev, metadata.st_ino, metadata.st_size, metadata.st_mtime_ns, metadata.st_ctime_ns)
        known = _FILE_DIGESTS.get(key)
        if known is not None and known[0] == identity:
            return known[1]
        value = hashlib.file_digest(stream, "sha256").hexdigest()
        unchanged_since(path, os.fstat(stream.fileno()), began)
    if len(_FILE_DIGESTS) % 256 == 0:
        try:
            admit_memory(len(_FILE_DIGESTS) * (len(key) * 4 + 512))
        except StoreError:
            # An optional memo is disposable; it never truncates input facts.
            _FILE_DIGESTS.clear()
    _FILE_DIGESTS[key] = (identity, value)
    return value


def tree_digest(path: Path, *, began: int | None = None) -> str:
    """The exact sorted file/link witness, with resource-admitted bookkeeping.

    Stream directory entries rather than hydrating one directory in os.walk.
    Payload size affects hashing work, never whether a tree is a valid input.
    """
    rows, visited, pending = [], [], [path]
    memory = 0
    unchanged_since(path, path.stat(), began)
    while pending:
        directory = pending.pop()
        unchanged_since(directory, directory.stat(), began)
        visited.append(directory)
        with os.scandir(directory) as listing:
            for entry in listing:
                full = Path(entry.path)
                metadata = entry.stat(follow_symlinks=False)
                if stat.S_ISDIR(metadata.st_mode) and entry.name in ("target", ".git"):
                    continue
                unchanged_since(full, metadata, began)
                relative = full.relative_to(path).as_posix()
                if stat.S_ISLNK(metadata.st_mode):
                    target = os.readlink(full)
                    rows.append((relative, "link", target))
                    memory += (len(relative) + len(target)) * 4 + 256
                elif stat.S_ISDIR(metadata.st_mode):
                    if entry.name not in ("target", ".git"):
                        pending.append(full)
                elif stat.S_ISREG(metadata.st_mode):
                    rows.append((relative, "file", file_digest(full, began=began)))
                    memory += len(relative) * 4 + 512
                if (len(rows) + len(pending)) % 256 == 0:
                    try:
                        admit_memory(memory + (len(visited) + len(pending)) * 512)
                    except StoreError as error:
                        raise Ineligible(f"input tree comparison needs available memory: {error}") from error
    for directory in visited:
        unchanged_since(directory, directory.stat(), began)
    try:
        admit_memory(memory + len(visited) * 512)
    except StoreError as error:
        raise Ineligible(str(error)) from error
    return digest(sorted(rows))
