#!/usr/bin/env python3
"""Carry out one complete Cargo dependency upgrade without a model.

This is the program a dependency-update chat runs as its first turn. It
resolves a batch of crates.io releases old enough for SeedDesk's policy,
carries SeedDesk's changes to each vendored crate over to its newest eligible
release, moves the X server's pinned sources to their newest eligible releases
whose upstream signatures verify, authenticates every final lockfile before
any crate archive is read, reads every owner's third-party notices from the
new lockfiles' checked archives, commits one commit naming what it adopted,
and finishes with the authoritative clean-commit `make check`.

A vendored crate whose changes conflict with the new release, an X server
release SeedDesk's patch no longer applies to, or an X server source whose
release switched build systems while its recipe passes it options, is the
model's work. A source that switched build systems with no options to
translate moves its recipe by itself, and the commit says so. Everything
else is committed as usual; that work is then written into the worktree,
uncommitted, conflict markers and all, and the program stops before the gate
with an account of it. A release younger than 30 days is adopted only when the
freshness exception list already names it; this program never adds an entry.

The batch covers the apps of every asset repository the host names whose apps
keep SeedDesk's dependency policy, because a requirement raised in a shared
crate leaves their lockfiles to write as well. Their files are published into,
and committed in, this chat's own worktree in each such repository, and the
one gate judges every worktree together. With `--asset-repositories-only`,
which a press of the warning runs for someone without Maintainer Mode, the
batch covers those apps alone: SeedDesk's own lockfiles, manifests, vendored
crates and X server sources stay as they are.

Everything it prints on standard output is a plain sentence the chat shows
its reader. The complete output of every command it runs, including the
gate's, goes to the log file named by `--log`. When a step fails it writes
the exact step, command, bounded output tail and log location into the
document named by `--result` and exits nonzero. The chat reports that failure
without starting a model.
"""

from __future__ import annotations

import argparse
import base64
from contextlib import contextmanager, redirect_stdout, redirect_stderr
from dataclasses import dataclass
from datetime import datetime, timezone
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import tomllib
import traceback
import time
from pathlib import PurePosixPath


_SCRIPTS_DIRECTORY = Path(__file__).resolve().parent
if str(_SCRIPTS_DIRECTORY) not in sys.path:
    sys.path.insert(0, str(_SCRIPTS_DIRECTORY))
import app_location  # noqa: E402
import atomic_file  # noqa: E402
import dependency_updates  # noqa: E402
import dependency_security  # noqa: E402
import third_party_notices  # noqa: E402
import scripted_turn_support  # noqa: E402
from scripted_turn_support import (  # noqa: E402
    MAX_GATE_ATTEMPTS,
    Log,
    TurnFailure,
    bounded_tail,
    changed_paths,
    commit_everything,
    git,
    run,
    say,
    worktree_is_clean,
    write_result,
)


class Progress:
    """Track changes already made by this run for failure transcripts and persisted across restarts
    in the saved plan so recovery and final reports match.
    """

    def __init__(self) -> None:
        self.applied_summary = "Nothing had been applied when it stopped."
        self.changed_paths: list[str] = []
        #: SeedDesk's own commits, the gate's included.
        self.commits: list[str] = []
        self.repository_commits: dict[str, str] = {}
        self.new_crate_names: list[str] = []

    def described_commits(self) -> list[str]:
        return [*self.commits, *(f"{commit} in {name}" for name, commit in sorted(self.repository_commits.items()))]

    def document(self) -> dict[str, object]:
        return {
            "applied_summary": self.applied_summary,
            "changed_paths": list(self.changed_paths),
            "commits": self.described_commits(),
            "new_crate_names": list(self.new_crate_names),
        }




def host_named_repositories() -> tuple[app_location.HostRepository, ...]:
    """The asset repositories the host names for this chat: its own worktree
    in each one it opened, the read-only clone of any other."""
    try:
        return app_location.host_repositories()
    except app_location.HostInputError as error:
        raise TurnFailure("reading which asset repositories this chat works in",
                          app_location.HOST_REPOSITORIES_ENVIRONMENT, str(error)) from error


def own_branch(checkout: Path) -> str | None:
    """Return checkout's branch name or None if detached; all worktrees opened by this chat share
    one branch name, whereas a read-only clone is on its own branch.
    """
    try:
        return git(checkout, "symbolic-ref", "--quiet", "--short", "HEAD").strip()
    except TurnFailure:
        return None


@contextmanager
def preparation_checkout(root: Path, scratch: Path, repositories: tuple[app_location.HostRepository, ...]):
    """Create disposable Git copies of root and all host-named asset repos under scratch with a
    process-local host input, isolating resolution, authentication, and notice reads from real
    checkouts until the plan is saved.
    """
    mirror = scratch / "checkout"
    dependency_updates._mirror_checkout(root, root, mirror)
    copies = []
    for repository in repositories:
        copy = scratch / "repositories" / repository.name
        dependency_updates._mirror_checkout(repository.checkout, repository.checkout, copy)
        copies.append(app_location.HostRepository(repository.name, copy))
    # The app Makefiles and manifest inventory need real checkouts. These
    # disposable repositories have no remote or acceptance authority.
    for checkout in (mirror, *(copy.checkout for copy in copies)):
        git(checkout, "init", "-q")
        git(checkout, "add", "-A")
        git(checkout, "-c", "user.name=SeedDesk dependency updater", "-c",
            "user.email=dependency-updater@invalid", "commit", "-q", "--allow-empty", "-m", "Preparation input")
    if not copies:
        yield mirror
        return
    host_input = scratch / "host-input.json"
    atomic_file.write_text(host_input, json.dumps({"schema": 1, "repositories": [
        {"name": copy.name, "checkout": os.fspath(copy.checkout)} for copy in copies]}), encoding="utf-8")
    previous = os.environ.get(app_location.HOST_REPOSITORIES_ENVIRONMENT)
    os.environ[app_location.HOST_REPOSITORIES_ENVIRONMENT] = os.fspath(host_input)
    try:
        app_location.link_repositories(mirror, tuple(copies))
        yield mirror
    finally:
        if previous is None:
            os.environ.pop(app_location.HOST_REPOSITORIES_ENVIRONMENT, None)
        else:
            os.environ[app_location.HOST_REPOSITORIES_ENVIRONMENT] = previous


def notice_scopes(root: Path) -> list[str]:
    """The notice owners whose lockfiles the upgrade may change: SeedDesk's
    own, and the apps of every named repository that keeps SeedDesk's
    dependency policy."""
    kept = {repository.name for repository in dependency_updates.named_repositories(root)}
    return [scope for scope in third_party_notices.scopes(root)
            if (named := app_location.repository_of(scope)) is None or named[0] in kept]


def locked_crate_names(root: Path) -> set[str]:
    return {package["name"] for scope in notice_scopes(root)
            for package in third_party_notices.packages(root, scope)}




@contextmanager
def measured(log: Log, step: str):
    """Retain preparation wall time, including any I/O waits, without a threshold."""
    started = time.monotonic()
    log.write(f"\nStarting {step} at {datetime.now(timezone.utc).isoformat()}\n")
    try:
        yield
    finally:
        log.write(f"Finished {step}: {time.monotonic() - started:.3f} seconds elapsed.\n")


def authenticate_lockfiles(log: Log, root: Path, scopes, *, records=None) -> None:
    """Apply full dependency policy to final locks before consuming archives; shares
    PublicRecordCache within this run to avoid refetching, without passing any receipt or check
    cache to the authoritative gate.
    """
    records = records or dependency_security.PublicRecords(
        cache=dependency_security.PublicRecordCache()
    )
    for scope in scopes:
        step = f"authenticating {scope.label}'s final lockfile"
        say(f"Checking release age, withdrawal, checksums and known vulnerabilities for {scope.label}.")
        log.tail.clear()
        with measured(log, step), redirect_stdout(log), redirect_stderr(log):
            try:
                status = dependency_security.run_precheck(scope.manifest, None, records=records)
            except dependency_security.PrecheckError as error:
                raise TurnFailure(step, "scripts/dependency_security.py", str(error)) from error
        if status:
            raise TurnFailure(step, "scripts/dependency_security.py",
                              "The final dependency batch failed the supply-chain policy. "
                              f"See {log.path} for the exact rejected releases.\n\n" + bounded_tail(log.tail))


def read_notices(log: Log, root: Path, before: set[str]) -> list[str]:
    """Read third-party notices for new lockfiles (none are committed) to verify archive evidence is
    readable and populate the notice cache for the gate; returns newly added crate names.
    """

    log.write("\n$ third_party_notices check\n")
    cache = third_party_notices.NoticeCache(root)
    after: set[str] = set()
    try:
        for scope in notice_scopes(root):
            inventory = third_party_notices.read_inventory(root, scope, cache)
            after.update(package["name"] for package in inventory["crates"])
    except (OSError, ValueError, KeyError, TypeError) as error:
        log.write(traceback.format_exc())
        raise TurnFailure("reading the third-party notices of the new lockfiles",
                          "scripts/third_party_notices.py check", str(error)) from error
    return sorted(after - before)


def commit_message(report, new_crates: list[str]) -> str:
    lines = ["Update Cargo dependencies to the newest releases old enough to use", ""]
    for change in report.lock_changes:
        removed = ", ".join(change.removed_versions) or "nothing"
        added = ", ".join(change.added_versions) or "nothing"
        lines.append(f"{change.name} {removed} -> {added}")
    if not report.lock_changes:
        lines.append("No lockfile version changed.")
    if report.exempted:
        lines.append("")
        lines.append(
            "Younger than 30 days, admitted only by the maintainer's freshness "
            "exception list:"
        )
        for release in report.exempted:
            lines.append(dependency_updates.describe_exempted_release(release))
    if report.manifest_changes:
        lines.append("")
        lines.append("Raised manifest requirements:")
        for change in report.manifest_changes:
            requirements = ", ".join(change.previous_requirements) or "none"
            lines.append(f"{change.name} {requirements} -> {change.version}")
    adopted = [outcome for outcome in report.pinned if outcome.adopted and not outcome.handover]
    if adopted:
        lines.append("")
        lines.append("Vendored crates and X server sources:")
        for outcome in adopted:
            lines.append(f"{outcome.name} {outcome.current} -> {outcome.adopted}: {outcome.detail}")
    if new_crates:
        lines.append("")
        lines.append("New to the third-party notices: " + ", ".join(new_crates))
    held = [outcome for outcome in report.pinned if outcome.adopted and outcome.handover]
    if held:
        lines.append("")
        lines.append("Left uncommitted for this chat's model, which finishes it:")
        lines += [f"{outcome.name} {outcome.current} -> {outcome.adopted}"
                  + (f": {outcome.detail}" if outcome.detail else "") for outcome in held]
    if report.skipped:
        lines.append("")
        lines.append("Left alone:")
        for item in report.skipped:
            lines.append(f"{item.name} {item.version}: {item.reason}")
    lines += [
        "",
        "SeedDesk's dependency upgrade program applied and committed this by "
        "itself. No model read it; the authoritative clean-commit build and "
        "test gate is its only review.",
    ]
    return "\n".join(lines) + "\n"


def run_the_gate(log: Log, root: Path, message: str, commits: list[str]) -> None:

    scripted_turn_support.run_the_gate(
        log, root, "Record what the dependency upgrade build generated\n\n" + message.splitlines()[0] + "\n", commits)


def summary(report, new_crates: list[str], commits: list[str]) -> str:

    lines = [
        f"{len(report.lock_changes)} lockfile version changes and "
        f"{len(report.manifest_changes)} raised manifest requirements were "
        f"adopted; {len(report.skipped)} eligible releases were left alone, "
        "each named above with the reason."
    ]
    moved = [outcome for outcome in report.pinned if outcome.adopted and not outcome.handover]
    if moved:
        lines.append("Vendored crates and X server sources moved: "
                     + ", ".join(f"{outcome.name} {outcome.current} -> {outcome.adopted}" for outcome in moved) + ".")
    if new_crates:
        lines.append(
            "New to the third-party notices: " + ", ".join(new_crates) + "."
        )
    else:
        lines.append("No crate is new to the third-party notices.")
    if commits:
        lines.append("Commits: " + ", ".join(commit[:12] for commit in commits) + ".")
    else:
        lines.append("Nothing was committed.")
    return "\n".join(lines)


def committed_bytes(root: Path, revision: str, name: str) -> bytes | None:
    listed = subprocess.run(
        ["/usr/bin/git", "-C", str(root), "ls-tree", "--name-only", revision, "--", name],
        capture_output=True, check=False,
    )
    if listed.returncode:
        raise TurnFailure("reading the upgrade's original input", "git ls-tree",
                          listed.stderr.decode("utf-8", "replace"))
    if not listed.stdout.strip():
        return None
    completed = subprocess.run(
        ["/usr/bin/git", "-C", str(root), "show", f"{revision}:{name}"],
        capture_output=True, check=False,
    )
    if completed.returncode:
        raise TurnFailure("reading the upgrade's original input", "git show",
                          completed.stderr.decode("utf-8", "replace"))
    return completed.stdout


def encoded(data: bytes | None) -> str | None:
    return None if data is None else base64.b64encode(data).decode("ascii")


def decoded_bytes(text: str | None) -> bytes | None:
    return None if text is None else base64.b64decode(text, validate=True)


def present_bytes(path: Path) -> bytes | None:
    try:
        return path.read_bytes()
    except FileNotFoundError:
        return None


def upgrade_paths(root: Path) -> set[str]:
    """Source paths besides manifests and lockfiles an upgrade may write (vendored crate dirs and X
    server version files); excludes the freshness exception list, which requires direct person
    approval.
    """
    paths: set[str] = set()
    native, _ = dependency_updates._optional("native_sources")
    if native is not None:
        paths.add(native.RECIPE)
        paths.update(copy.path for source in native.UPSTREAMS for copy in source.stated)
    return paths


def vendored_directories(root: Path) -> set[str]:
    try:
        document = tomllib.loads((root / "Cargo.toml").read_text(encoding="utf-8"))
    except (OSError, UnicodeDecodeError, tomllib.TOMLDecodeError):
        return set()
    patches = document.get("patch", {}).get("crates-io", {})
    return {value["path"] for value in patches.values()
            if isinstance(value, dict) and isinstance(value.get("path"), str)
            and value["path"].startswith("third-party/") and ".." not in value["path"]}


def allowed_upgrade_files(root: Path):
    sources = upgrade_paths(root)
    directories = vendored_directories(root)

    def allowed(name: str) -> bool:
        path = PurePosixPath(name)
        if path.is_absolute() or ".." in path.parts:
            return False
        if path.name in ("Cargo.toml", "Cargo.lock") or name in sources:
            return True
        return any(name.startswith(directory + "/") for directory in directories)

    return allowed


def prepare_upgrade(log: Log, root: Path, directory: Path, progress: Progress, *, refresh_count: int = 0,
                    asset_repositories_only: bool = False):
    """Run fallible preparation in a disposable copy before journaling the plan; restarts discard
    scratch before planning, and once planned only original or planned destination bytes may be
    overwritten.
    """
    repositories = host_named_repositories()
    for checkout, where in ((root, "the checkout"), *(
            (repository.checkout, f"this chat's checkout of asset repository {repository.name}")
            for repository in repositories)):
        if not worktree_is_clean(checkout):
            raise TurnFailure(
                "checking this chat's checkout before changing anything", "git status --porcelain",
                f"{where} already carries changes: " + ", ".join(changed_paths(checkout)),
            )
    base = git(root, "rev-parse", "HEAD").strip()
    repository_bases = {repository.name: git(repository.checkout, "rev-parse", "HEAD").strip()
                        for repository in repositories}
    say(
        ("Preparing Cargo updates for your asset repositories' apps; SeedDesk's own dependencies stay "
         "as they are. " if asset_repositories_only else
         "Preparing Cargo updates for SeedDesk, repository apps and shared app crates, "
         "its vendored crates and the X server's pinned sources. ") +
        "Nothing withdrawn can enter a lockfile here, and nothing younger "
        "either unless the freshness exception list names that exact release. "
        "The entire batch will be compiled and tested by the final gate; source migrations are reported there."
    )
    directory.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="prepare-", dir=directory) as temporary, \
            preparation_checkout(root, Path(temporary), repositories) as mirror:
        # The copy still holds the old lockfiles here; reading the checkout
        # itself would link its repositories into it before the plan exists.
        crates_before = locked_crate_names(mirror)
        records = dependency_security.PublicRecords(cache=dependency_security.PublicRecordCache())
        with measured(log, "resolving the dependency batch"):
            report = dependency_updates.apply_updates(
                mirror, records=records, asset_repositories_only=asset_repositories_only)
        dependency_updates.write_apply_summaries(report, directory)
        progress.applied_summary = dependency_updates.apply_report_text(report).strip()
        for line in progress.applied_summary.splitlines():
            if line.strip():
                say(line)
        changed = set(report.changed_paths)
        new_crates = []
        if changed:
            with measured(log, "authenticating the dependency batch"):
                authenticate_lockfiles(log, mirror, report.scopes, records=records)
            with measured(log, "reading every notice owner's third-party notices"):
                new_crates = read_notices(log, mirror, crates_before)
        checkouts = {repository.name: repository.checkout for repository in repositories}
        files = {}
        touched = set()
        for name in sorted(changed):
            located = app_location.repository_of(name)
            if located is None:
                before = committed_bytes(root, base, name)
            else:
                repository, inside = located
                before = committed_bytes(checkouts[repository], repository_bases[repository], inside)
            after = present_bytes(mirror / name)
            if before != after:
                files[name] = {"before": encoded(before), "after": encoded(after)}
                if after is not None:
                    files[name]["executable"] = bool((mirror / name).stat().st_mode & 0o111)
                if located is not None:
                    touched.add(located[0])
        refuse_repositories_without_a_worktree(root, checkouts, touched, files)
        progress.new_crate_names = new_crates
        progress.changed_paths = sorted(files)
        handover = handover_plan(root, base, report, files, directory)
        plan = {
            "base": base, "files": files, "message": commit_message(report, new_crates),
            "repositories": {name: repository_bases[name] for name in sorted(touched)},
            "repository_commits": dict(progress.repository_commits),
            "refresh_count": refresh_count,
            "asset_repositories_only": asset_repositories_only,
            "applied": dependency_updates.apply_report_json(report),
            "summary": summary(report, new_crates, []), **progress.document(),
        }
        if handover:
            plan["handover"] = handover
        # This precedes the first branch write. Neither a partial publication
        # nor a crash between commit and journal update requires a model.
        write_result(directory / "plan.json", plan)
        if handover:
            # The releases the model's share names were kept in the
            # preparation copy, which goes when this block ends.
            keep_handover_archives(log, root, handover["archives"], preparation=mirror)
        return plan


def handover_plan(root: Path, base: str, report, files, directory: Path) -> dict | None:
    """Build the uncommitted handover state left on top of the committed batch for a model,
    including the stop account and verified archives for keep_handover_archives.
    """

    if not report.handover_files:
        return None
    planned = {}
    for name, data in sorted(report.handover_files.items()):
        before = decoded_bytes(files[name]["after"]) if name in files else committed_bytes(root, base, name)
        if before == data:
            continue
        planned[name] = {"before": encoded(before), "after": encoded(data)}
    held = [outcome for outcome in report.pinned if outcome.adopted and outcome.handover]
    names = ", ".join(f"{outcome.name} {outcome.adopted}" for outcome in held)
    detail = [f"The upgrade committed everything else it adopted, did not run the gate, and left "
              f"{names} in this worktree uncommitted for this chat's model to finish:", ""]
    for outcome in held:
        detail += [outcome.handover, ""]
    detail += [
        "The files it left: " + ", ".join(sorted(planned)) + ".",
        "",
        "To finish: do what each item above asks: resolve every conflict marker, rewrite the patch, or "
        "translate a source's build options. Keep each SeedDesk change `python3 scripts/vendored_crates.py "
        "diff` showed against the old base, and keep the comment beside each change true where the new "
        "release changed what it has to do. Then resolve the lockfiles through the age filter "
        "with `python3 -I scripts/dependency_updates.py --apply --summary-directory "
        ".artifacts/dependency-upgrade/finish`, commit, and run make check on that clean commit. The "
        "30-day rule, the checksum, signature and vulnerability checks and the freshness exception "
        "list's approval rule all still hold.",
    ]
    step = ("carrying SeedDesk's changes over to " if held and held[0].kind == "vendored"
            else "moving the X server source ") + names
    command = held[0].handover_command if held and held[0].handover_command else (
        "git merge-file" if held and held[0].kind == "vendored"
        else "patch --dry-run --strip=1 --input scripts/xwayland-cursor-shapes.patch && "
        "patch --dry-run --strip=1 --input scripts/xwayland-client-handoff.patch")
    return {"files": planned, "step": step, "command": command, "detail": "\n".join(detail),
            "archives": dependency_updates.handover_archives(report.pinned)}


_ARCHIVE_NAME = re.compile(r"[A-Za-z0-9][A-Za-z0-9._+-]*")


def handover_archives(handover) -> list[dict[str, str]]:
    """The verified X server source releases a saved handover names, each
    checked to be one the upgrade could have fetched: an HTTPS URL ending in
    a plain file name, and a SHA-256."""

    archives = handover.get("archives", [])
    if not isinstance(archives, list) or not all(
            isinstance(archive, dict)
            and all(isinstance(archive.get(key), str) for key in ("source", "version", "url", "sha256"))
            and archive["url"].startswith("https://")
            and _ARCHIVE_NAME.fullmatch(archive["url"].rsplit("/", 1)[-1])
            and re.fullmatch(r"[0-9a-f]{64}", archive["sha256"]) for archive in archives):
        raise TurnFailure("resuming the upgrade", "read plan", "The saved upgrade names an unexpected archive.")
    return archives


def kept_archive(root: Path, archive) -> Path:
    """Where the checkout at `root` keeps one handed-over release: where the
    X server recipe's own download looks first, named as it names it."""

    import native_sources

    return dependency_updates._kept_archive(native_sources, root, archive["sha256"],
                                            archive["url"].rsplit("/", 1)[-1])


def git_ignores(root: Path, path: Path) -> bool:
    completed = subprocess.run(
        ["/usr/bin/git", "-C", str(root), "check-ignore", "--quiet", "--", os.fspath(path.relative_to(root))],
        capture_output=True, check=False,
    )
    return completed.returncode == 0


def keep_handover_archives(log: Log, root: Path, archives, *,
                           preparation: Path | None = None) -> list[tuple[dict[str, str], Path, str | None]]:
    """Stage handover archives in root's cache from preparation or upstream only after verifying
    their signature-backed SHA-256; skips unignored cache paths so archives are never committed.
    """

    import native_sources

    kept = []
    for archive in archives:
        destination = kept_archive(root, archive)
        kept.append((archive, destination.relative_to(root),
                     _keep_archive(log, root, archive, destination, preparation, native_sources)))
    return kept


def _keep_archive(log: Log, root: Path, archive, destination: Path, preparation: Path | None,
                  native_sources) -> str | None:

    expected = archive["sha256"]
    present = present_bytes(destination)
    if present is not None and hashlib.sha256(present).hexdigest() == expected:
        return None
    if not git_ignores(root, destination):
        return (f"this checkout's Git does not ignore {destination.parent.relative_to(root)}, so keeping it "
                "there could commit it")
    # A file under a release's checksum that does not match it is no copy of
    # that release; the recipe's own download discards it the same way.
    destination.unlink(missing_ok=True)
    raw = present_bytes(kept_archive(preparation, archive)) if preparation is not None else None
    if raw is None or hashlib.sha256(raw).hexdigest() != expected:
        say(f"Fetching the {archive['source']} {archive['version']} release again, because this worktree no "
            "longer holds it; it is kept only if it matches the one the upgrade verified.")
        log.write(f"\n$ fetch {archive['url']}\n")
        try:
            raw = native_sources.download(dependency_security.PublicRecords(), archive["url"],
                                          native_sources.MAX_ARCHIVE_BYTES)
        except native_sources.NativeSourceError as error:
            log.write(f"{error}\n")
            return f"fetching it again failed: {error}"
        if hashlib.sha256(raw).hexdigest() != expected:
            return "what its upstream URL sent this time is not the release the upgrade verified"
    try:
        destination.parent.mkdir(parents=True, exist_ok=True)
        atomic_file.write_bytes(destination, raw)
    except OSError as error:
        return f"it could not be written there: {error}"
    return None


def publish_handover(log: Log, root: Path, plan) -> None:
    """Write uncommitted handover files on top of the committed batch and stop with the archive
    paths; idempotent across retries by requiring each file to match batch output or the handover
    itself.
    """

    handover = plan["handover"]
    files = handover["files"]
    archives = handover_archives(handover)
    allowed = set(files)
    unexpected = set(changed_paths(root)) - allowed
    if unexpected:
        raise TurnFailure("resuming the upgrade", "git status",
                          "The checkout has changes outside this upgrade's handover: " + ", ".join(sorted(unexpected)))
    permitted = allowed_upgrade_files(root)
    for name, versions in sorted(files.items()):
        if not permitted(name):
            raise TurnFailure("resuming the upgrade", "read plan", "The saved upgrade names an unexpected file.")
        destination = root / name
        before, after = decoded_bytes(versions["before"]), decoded_bytes(versions["after"])
        present = present_bytes(destination)
        if present not in (before, after):
            raise TurnFailure("resuming the upgrade", "read plan",
                              f"{name} changed outside this upgrade; it was left untouched.")
        if present == after:
            continue
        if after is None:
            destination.unlink()
        else:
            destination.parent.mkdir(parents=True, exist_ok=True)
            atomic_file.write_bytes(destination, after)
    detail, command = handover["detail"], handover["command"]
    for archive, path, missing in keep_handover_archives(log, root, archives):
        release = f"The {archive['source']} {archive['version']} release the upgrade verified"
        if missing is None:
            detail += (f"\n\n{release} is kept at {path}, where the X server build looks for it first, so "
                       "nothing needs downloading again.")
            continue
        detail += (f"\n\n{release} is not in this worktree: {missing}. It is {archive['url']}; check that its "
                   f"SHA-256 is {archive['sha256']} before reading it.")
        if os.fspath(path) in command:
            # The command lists that very archive, so it could only fail.
            command = ""
    say("The rest of this upgrade needs a model; it was written into this worktree uncommitted, "
        "and the gate did not run.")
    raise TurnFailure(handover["step"], command, detail)


def refuse_repositories_without_a_worktree(root: Path, checkouts: dict[str, Path], touched: set[str], files) -> None:
    """Stop before anything is published when the batch changes an app
    repository this chat has no worktree of its own in: its checkout is then
    the read-only clone, and committing there is nobody's to do."""
    branch = own_branch(root)
    missing = sorted(name for name in touched if branch is None or own_branch(checkouts[name]) != branch)
    if missing:
        names = ", ".join(missing)
        paths = ", ".join(name for name in sorted(files) if app_location.repository_of(name)
                          and app_location.repository_of(name)[0] in missing)
        raise TurnFailure(
            "preparing the dependency upgrade", "dependency update preparation",
            f"The batch changes the asset repository {names} as well ({paths}), but this chat has no "
            "worktree of its own there to commit it in, so nothing was changed. An upgrade chat "
            "prepared from the dependency warning now opens one in every configured asset repository.",
        )


@dataclass(frozen=True)
class Publication:

    #: `None` for SeedDesk; the asset repository's name otherwise.
    repository: str | None
    root: Path
    base: str
    #: The plan's files below `root`, by their path inside it.
    files: dict[str, dict[str, str]]

    @property
    def where(self) -> str:
        return "The checkout" if self.repository is None else \
            f"This chat's checkout of asset repository {self.repository}"

    def plan_name(self, name: str) -> str:
        return name if self.repository is None else app_location.repository_path(self.repository, name)


def publications(root: Path, plan) -> list[Publication]:
    """Where each of the saved plan's files is published: SeedDesk's first,
    then each asset repository the plan changes, through the checkout the
    host names for it now."""
    bases = plan.get("repositories", {})
    split: dict[str | None, dict[str, dict[str, str]]] = {None: {}}
    for name, versions in plan["files"].items():
        located = app_location.repository_of(name)
        if located is not None and (located[0] not in bases or not located[1]):
            raise TurnFailure("resuming the upgrade", "read plan", "The saved upgrade names an unexpected file.")
        repository, inside = (None, name) if located is None else located
        split.setdefault(repository, {})[inside] = versions
    found = [Publication(None, root, plan["base"], split[None])]
    checkouts = {repository.name: repository.checkout for repository in host_named_repositories()} if bases else {}
    for name in sorted(bases):
        if name not in checkouts:
            raise TurnFailure("resuming the upgrade", app_location.HOST_REPOSITORIES_ENVIRONMENT,
                              f"This chat no longer names asset repository {name}, which the saved upgrade changes.")
        found.append(Publication(name, checkouts[name], bases[name], split.get(name, {})))
    return found


def _staged(publication: Publication, handover_files: dict | None = None):
    """Check that `publication`'s checkout holds this plan's input or its
    exact output, and decode what to write there."""
    root, base, files = publication.root, publication.base, publication.files
    head = git(root, "rev-parse", "HEAD").strip()
    # A process can die halfway through writing a sibling temporary file.
    # Its name is derived from the saved plan before any file is created, so
    # recovery recognizes only this publication's own partial writes.
    temporaries = {
        name: str(Path(name).with_name(
            "." + Path(name).name + ".seeddesk-upgrade-" +
            hashlib.sha256((versions["after"] or "").encode()).hexdigest()[:16]
        )) for name, versions in files.items()
    }
    # A handover the model is to finish is written on top of the commit;
    # only SeedDesk's own checkout ever holds one.
    handover = {name: versions for name, versions in (handover_files or {}).items()} \
        if publication.repository is None else {}
    if set(changed_paths(root)) - set(files) - set(temporaries.values()) - set(handover):
        raise TurnFailure("resuming the upgrade", "git status", f"{publication.where} has unrelated changes.")
    if head != base:
        # A commit can finish immediately before a restart loses its receipt.
        parents = git(root, "show", "-s", "--format=%P", "HEAD").strip().split()
        # Without rename detection a moved file is its two paths, as the plan
        # records them; NUL-separated, so no name is quoted.
        committed_paths = set(filter(None, git(root, "diff", "--no-renames", "--name-only", "-z",
                                                base, head).split("\0")))
        if parents != [base] or committed_paths != set(files) or set(changed_paths(root)) - set(handover):
            raise TurnFailure("resuming the upgrade", "git status",
                              f"{publication.where} moved beyond this upgrade's recorded input.")
    decoded = {}
    permitted = allowed_upgrade_files(root) if publication.repository is None else None
    for name, versions in files.items():
        path = Path(name)
        allowed = path.name in ("Cargo.toml", "Cargo.lock") or (permitted is not None and permitted(name))
        if path.is_absolute() or ".." in path.parts or not allowed:
            raise TurnFailure("resuming the upgrade", "read plan", "The saved upgrade names an unexpected file.")
        destination = root / path
        if destination.is_symlink() or destination.resolve() != root.resolve() / path:
            raise TurnFailure("resuming the upgrade", "read plan", "An upgrade destination is no longer a regular checkout file.")
        before = decoded_bytes(versions["before"])
        after = decoded_bytes(versions["after"])
        present = present_bytes(destination)
        accepted = (before, after) if head == base else (after,)
        if name in handover:
            accepted = (*accepted, decoded_bytes(handover[name]["after"]))
        if present not in accepted:
            raise TurnFailure("resuming the upgrade", "read plan",
                              f"{publication.plan_name(name)} changed outside this upgrade; it was left untouched.")
        temporary = root / temporaries[name]
        if temporary.exists() or temporary.is_symlink():
            if after is None or temporary.is_symlink() or not temporary.is_file() \
                    or not after.startswith(temporary.read_bytes()):
                raise TurnFailure("resuming the upgrade", "read plan", "A publication temporary file has unrelated contents; it was left untouched.")
        decoded[destination] = (after, temporary, versions.get("executable"))
    return head, decoded


def publish_upgrade(log: Log, root: Path, plan, progress: Progress) -> None:
    targets = publications(root, plan)
    # Every checkout is checked before anything is written to any of them.
    staged = [(publication, *_staged(publication, plan.get("handover", {}).get("files")))
              for publication in targets]
    for publication, head, decoded in staged:
        if head != publication.base:
            continue
        for path, (raw, temporary, executable) in decoded.items():
            if raw is None:
                path.unlink(missing_ok=True)
                continue
            path.parent.mkdir(parents=True, exist_ok=True)
            try:
                with temporary.open("wb") as stream:  # atomic-write: exempt staged sibling; os.replace publishes it whole
                    stream.write(raw)
                mode = (0o755 if executable else 0o644) if executable is not None else (
                    path.stat().st_mode & 0o777 if path.exists() else 0o644)
                os.chmod(temporary, mode)
                os.replace(temporary, path)
            finally:
                temporary.unlink(missing_ok=True)
    if plan["files"]:
        try:
            third_party_notices.check(root)
        except (OSError, ValueError) as error:
            raise TurnFailure("reading the published lockfiles' third-party notices",
                              "scripts/third_party_notices.py check", str(error)) from error
    for publication, head, decoded in staged:
        if not decoded:
            continue
        if head == publication.base:
            if publication.repository is None:
                say("Committing the dependency batch.")
            else:
                say(f"Committing the dependency batch in this chat's worktree of asset repository "
                    f"{publication.repository}.")
            head = commit_everything(log, publication.root, "committing the upgrade", plan["message"])
        if publication.repository is None:
            progress.commits[:] = [head]
        else:
            progress.repository_commits[publication.repository] = head


def refresh_against_canonical(log: Log, root: Path, directory: Path, plan, progress: Progress):
    """Merge canonical using a durable pre-Git intent, replacing SeedDesk's recorded dependency
    inputs with canonical's before re-resolving (never hand-merging lockfiles); committed asset-repo
    updates remain intact.
    """
    refresh = plan["refresh"]
    own = {name for name in plan["files"] if app_location.repository_of(name) is None}
    canonical, source = refresh["canonical"], refresh["source"]
    head = git(root, "rev-parse", "HEAD").strip()
    merge_path = Path(git(root, "rev-parse", "--git-path", "MERGE_HEAD").strip())
    if not merge_path.is_absolute():
        merge_path = root / merge_path
    if head == source:
        if not merge_path.exists():
            if not worktree_is_clean(root):
                raise TurnFailure("refreshing the update", "git status", "The checkout has intervening changes.")
            say("Merging the exact newer project revision named by the gate, then regenerating the dependency update.")
            try:
                run(log, "merging the newer project", [
                    "/usr/bin/git", "merge", "--no-commit", "--no-ff", "-X", "theirs", canonical,
                ], cwd=root)
            except TurnFailure:
                # Delete/modify conflicts are legitimate generated-input
                # conflicts too. Other Git failures never authorize cleanup.
                if not merge_path.exists():
                    raise
        if merge_path.read_text().strip() != canonical:
            raise TurnFailure("refreshing the update", "git merge", "A different Git merge is in progress.")
        unresolved = set(git(root, "diff", "--name-only", "--diff-filter=U").splitlines())
        unstaged = set(git(root, "diff", "--name-only").splitlines())
        if (unresolved - own or unstaged - unresolved
                or git(root, "ls-files", "--others", "--exclude-standard").strip()):
            raise TurnFailure("refreshing the update", "git diff", "The merge has changes outside the recorded dependency conflict; they were left untouched.")
        for name in sorted(own):
            # --source removes an indexed path too when canonical removed it.
            if git(root, "ls-tree", "--name-only", canonical, "--", name).strip():
                git(root, "restore", "--source", canonical, "--staged", "--worktree", "--", name)
            else:
                git(root, "rm", "-f", "--ignore-unmatch", "--", name)
        if git(root, "write-tree").strip() != git(root, "rev-parse", canonical + "^{tree}").strip():
            raise TurnFailure("refreshing the update", "git write-tree", "The merged tree contains work beyond the recorded update; it was left untouched.")
        head = commit_everything(log, root, "committing the project merge",
            "Merge current project before regenerating automatic dependency updates\n")
    else:
        # A restart can arrive immediately after Git committed the merge.
        parents = git(root, "show", "-s", "--format=%P", "HEAD").strip().split()
        if parents != [source, canonical]:
            raise TurnFailure("refreshing the update", "git status", "The checkout moved outside the saved project merge.")
    if not worktree_is_clean(root) or git(root, "rev-parse", head + "^{tree}").strip() != git(root, "rev-parse", canonical + "^{tree}").strip():
        raise TurnFailure("refreshing the update", "git status", "The project merge no longer matches its recorded input.")
    return prepare_upgrade(log, root, directory, progress, refresh_count=plan.get("refresh_count", 0) + 1,
                           asset_repositories_only=plan.get("asset_repositories_only", False))


PRESS_APPROVAL_REFUSAL = (
    "This upgrade was prepared to admit releases younger than 30 days because a warning was pressed. "
    "SeedDesk no longer admits a young release that way, so nothing of it was published. To adopt one, "
    "start a chat and tell it which release to adopt."
)


def perform(log: Log, root: Path, summary_directory: Path, progress: Progress, *,
            gate: bool = True, asset_repositories_only: bool = False) -> dict[str, object]:
    saved = summary_directory / "plan.json"
    try:
        if saved.exists():
            say("Resuming the saved dependency upgrade without starting a model.")
            plan = json.loads(saved.read_text())
        else:
            plan = prepare_upgrade(log, root, summary_directory, progress,
                                   asset_repositories_only=asset_repositories_only)
    except (dependency_updates.UpdateAuditError, OSError, ValueError, subprocess.SubprocessError) as error:
        raise TurnFailure("preparing the dependency upgrade", "dependency update preparation", str(error)) from error
    if plan.get("approvals"):
        raise TurnFailure("resuming the upgrade", "the saved upgrade plan", PRESS_APPROVAL_REFUSAL)
    progress.repository_commits.update(plan.get("repository_commits", {}))
    if "refresh" in plan:
        plan = refresh_against_canonical(log, root, summary_directory, plan, progress)
    progress.applied_summary = plan["applied_summary"]
    progress.changed_paths = plan["changed_paths"]
    progress.new_crate_names = plan["new_crate_names"]
    completed = plan.get("completed_commit")
    if completed and worktree_is_clean(root) and git(root, "rev-parse", "HEAD").strip() == completed:
        progress.commits[:] = plan.get("commits", [])
        say("This exact update already finished; restoring its recorded result.")
    elif completed:
        raise TurnFailure("resuming the upgrade", "git status", "The checkout no longer matches the completed update.")
    else:
        publish_upgrade(log, root, plan, progress)
    if plan.get("handover"):
        progress.changed_paths = sorted({*plan["changed_paths"], *plan["handover"]["files"]})
        publish_handover(log, root, plan)
    requires_gate = bool(plan["files"]) or bool(plan.get("refresh_count"))
    if requires_gate and not completed and gate:
        if not plan["files"]:
            # The canonical merge is a new commit even when no further
            # dependency update can be adopted. It still needs acceptance.
            progress.commits[:] = [git(root, "rev-parse", "HEAD").strip()]
        try:
            run_the_gate(log, root, plan["message"], progress.commits)
        except TurnFailure as failure:
            named = re.search(r"\bgit merge ([0-9a-f]{40})\b", failure.detail)
            if "The authoritative gate refused this commit" not in failure.detail or named is None:
                if re.search(r"error\[E[0-9]+\]|error: could not compile", failure.detail) and not any(
                    marker in failure.detail.lower() for marker in (
                        "no space left", "signal:", "out of memory", "permission denied",
                        "failed to download", "failed to run custom build command",
                    )
                ):
                    raise TurnFailure(failure.step, failure.command,
                        "The dependency batch needs source migration. Its commit was retained; "
                        "no update was silently discarded and no model was started.\n\n" + failure.detail) from failure
                raise
            if plan.get("refresh_count", 0) >= MAX_GATE_ATTEMPTS:
                raise TurnFailure("refreshing the update", "make check", "The project kept changing during three automatic refreshes. No model was started.") from failure
            # Revalidate that only this plan's exact generated contribution
            # stands here before permitting automatic conflict resolution.
            publish_upgrade(log, root, plan, progress)
            plan["refresh"] = {"canonical": named[1], "source": git(root, "rev-parse", "HEAD").strip()}
            plan["repository_commits"] = dict(progress.repository_commits)
            write_result(saved, plan)
            return perform(log, root, summary_directory, progress, gate=gate,
                           asset_repositories_only=asset_repositories_only)
        plan["completed_commit"] = git(root, "rev-parse", "HEAD").strip()
        plan["commits"] = list(progress.commits)
        plan["repository_commits"] = dict(progress.repository_commits)
        write_result(saved, plan)
    elif not requires_gate:
        say("No eligible update was adopted, so there is nothing to commit. Deferred releases are listed above.")
    return {
        "outcome": "succeeded", "nothing_to_do": not requires_gate,
        "applied": plan["applied"],
        "summary": plan["summary"].replace("Nothing was committed.",
            "Commits: " + ", ".join(progress.described_commits()) + "."
            if progress.described_commits() else "Nothing was committed."),
        **progress.document(),
    }


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--root", type=Path, required=True)
    parser.add_argument("--log", type=Path, required=True)
    parser.add_argument("--result", type=Path, required=True)
    parser.add_argument("--asset-repositories-only", action="store_true",
                        help="update only the apps of the asset repositories, as a press without "
                             "Maintainer Mode asks")
    arguments = parser.parse_args()
    root = arguments.root.resolve()
    log = Log(arguments.log)
    progress = Progress()
    try:
        document = perform(log, root, arguments.log.parent / "dependency-upgrade", progress,
                           asset_repositories_only=arguments.asset_repositories_only)
    except TurnFailure as failure:
        log.write(f"\nfailed while {failure.step}\n")
        write_result(
            arguments.result,
            {
                "outcome": "failed",
                "step": failure.step,
                "command": failure.command,
                "output_tail": failure.detail,
                "log": str(arguments.log),
                **progress.document(),
            },
        )
        say(f"This upgrade stopped while {failure.step}.")
        return 1
    finally:
        log.close()
    document["log"] = str(arguments.log)
    write_result(arguments.result, document)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
