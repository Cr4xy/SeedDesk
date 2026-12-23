#!/usr/bin/env python3
"""Record a demo script as footage: `make footage SCRIPT=<path> [OUT=<dir>]`.

Run it from a host terminal or through `make focused`, which hands the line
to this script unwrapped:

    make focused CMD='make footage SCRIPT=footage/examples/calculator.footage OUT=.artifacts/footage/calculator' EXPORT=.artifacts/footage/calculator

A recording needs the release test builds of the root package and of the
desktop generation, whose fault executables the recorder runs, and the
Mutator's when the script declares `app mutator`. Each is submitted to the
Test Worker Pool as a request of its own (as `make job ID=<build job>`, on this
machine, whose store keeps it), admitted with its own peak; from a committed checkout it is kept in the shared build
store, so every other recording and gate of the same sources restores it
instead of compiling it. Only then is the recording itself submitted, an
ad-hoc request on this machine declaring the small memory it needs
(`memory_mib`), told the builds' environments as SDScheduler describes them
here. There the builds are restored from the store SDScheduler shows it
read-only, never compiled (`SEEDDESK_CHECKED_TEST_ADMISSION=restore`),
each app the script declares with `app` gets its build made for footage (the
shared toolkit's `footage` feature, in a Cargo target of its own beside the
ordinary payload), each `change` a chat's work makes to one of those apps
gets one too, from a copy of the app with the change's diff applied, the
script is copied into the output directory, and the
opt-in recorder test `compositor::footage::record_script` runs as the gate
job `tests-root-footage` runs its module, writing `footage.mkv`,
`footage.wav`, `footage.json` and `marks/*.png` there.

The script travels with that request as its text, not its path: what is
submitted is a snapshot of the checkout, which holds neither a script kept
outside it (a chat's `INPUTS`, `$SEEDDESK_DIAGNOSTIC_INPUTS/…`) nor one Git
ignores.

With uncommitted changes in the checkout or an asset repository the host
names, no build can be kept for others, so the recording request compiles the
builds itself and declares their peak. Should the recording be placed where
the builds are not kept, it is submitted again in that form.

The output stays below this checkout's `.artifacts/`, the only place the test
seal lets a recording write; it defaults to `.artifacts/footage/<script>/`.
Under `make focused` (which sets `SEEDDESK_FOCUSED_EXPORT`, empty without
`EXPORT`) a recording comes back only from the folder `EXPORT` names, whole and
however it ends, so the output must be that folder: anything else is refused
before anything builds. After recording, `footage.mkv` must hold as many frames
as the sidecar names and `footage.wav` must be exactly as long; the duration, frame rate, frame count and file size end
the output.
Into `.artifacts/footage/<scene>/<take>/`, a recording that arrived whole then
removes the whole takes of its scene but the two newest (`remove_old_takes`).
With `VERIFY=1` (`--verify`) the script is recorded a second time, into
`verify/` beside the first, and the two are compared frame by frame: the
first differing frame, and the mark before it, are named.
`docs/agents/reference/FOOTAGE.md` describes the script and the files. This is
a diagnostic: it reads and writes no Test Job proof and accepts nothing.
"""
from __future__ import annotations

import argparse
import base64
import json
import os
from pathlib import Path
import re
import shlex
import shutil
import stat
import subprocess
import sys
import tempfile
import time
import tomllib
import wave
import zlib

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "scripts"))
import app_location  # noqa: E402
import atomic_file  # noqa: E402
STORE = Path(".artifacts/footage")
SCRIPT_FILE = "script.footage"
#: The recording's own files, replaced by each recording in that directory.
RECORDED = ("footage.mkv", "footage.json", SCRIPT_FILE, "footage.wav", "marks", "verify", "repository-apps.json")
#: How many whole takes of a scene stay: the one just made and the one before it.
KEPT_TAKES = 2
#: The built-in apps the recorder starts, the list its script reader embeds too.
APPS_FILE = "footage/apps.json"
ADAPTERS = tuple(json.loads((ROOT / APPS_FILE).read_text(encoding="utf-8")))
REPOSITORY_PREFIX = "repository:"
REPOSITORY_WORD = re.compile(r"repository:([A-Za-z0-9._-]+):([A-Za-z0-9._-]+)\Z")
#: The crates of the shared toolkit that carry the `footage` feature, in the
#: order an app is asked which one it depends on directly: Cargo enables a
#: feature only of a package's own dependency.
FEATURE_CRATES = ("seeddesk-app-window", "seeddesk-app-file-browser", "seeddesk-app-commons",
                  "seeddesk-app-toolkit")
#: What names the repository apps of a recording to the recorder, beside the
#: script (`player.rs`, `REPOSITORY_APPS_FILE`).
REPOSITORY_APPS_FILE = "repository-apps.json"
#: The one adapter that is no toolkit app: the Mutator window plays its footage
#: role in its own test executable, which this build job records.
MUTATOR = "mutator"
MUTATOR_BUILD_JOB = "build-rust-mutator"
#: The web browser a script may launch: no footage build, but Chrome for
#: Testing's current Stable, which `footage_browser.py` fetches and which draws
#: in real time.
BROWSER = "browser"
#: What the browser holds beside the recording: its browser, renderer and
#: utility processes on a video page, drawing in software.
BROWSER_MIB = 1536
INTERNET_LINE = re.compile(r"^\s*internet\s*(#.*)?$")
#: The builds every recording runs from: the root package's release test
#: executable, whose tests validate and record the script, and the desktop
#: generation's fault build. Root comes first so the script is validated before
#: the desktop, Mutator or any app is built.
ROOT_BUILD_JOB = "build-rust-root-all-features"
DESKTOP_BUILD_JOB = "build-rust-desktop-all-features"
BUILD_JOBS = (ROOT_BUILD_JOB, DESKTOP_BUILD_JOB)
CHECK_TEST = "compositor::footage::check_script"
TEST = "compositor::footage::record_script"
#: What the standalone script-validation request holds when restoring only the
#: root build and running `CHECK_TEST`.
CHECK_MIB = 1024
#: The record the root build writes and the recorder test runs from, as the
#: gate job `tests-root-footage` runs its module.
RECORD = ("python3", "-B", "scripts/test_job_rust.py", "run", "--record", "root-all-features",
          "--package", "seeddesk", "--target", "lib:seeddesk")
#: RAM for headless Mesa software session, desktop generation, apps, and video encoder once builds
#: are restored: Mutator at 2560x1440@60 stayed near 1.8 GiB (peaked 1.97 GiB); adds 50% margin plus
#: video page cache.
RECORDING_MIB = 3072
#: What one app's footage build holds where no build job names its figure
#: (`build-<app>-footage`); Calculator's measured peak.
APP_BUILD_MIB = 4224
#: The standing whole-job memory ceiling (`test_job_model.JOB_MEMORY_CEILING_BYTES`).
CEILING_MIB = 16 * 1024
#: Set on the builds of a recording whose builds were submitted before it
#: (`checked_test_reuse.ADMISSION_ENVIRONMENT`): restore, never compile.
ADMISSION_ENVIRONMENT = "SEEDDESK_CHECKED_TEST_ADMISSION"
#: What a build admitted only to restore exits with when nothing was kept for
#: it (`checked_test_reuse.RESTORE_MISSED_STATUS`, passed on by `test_jobs.py job`).
RESTORE_MISSED_STATUS = 86
#: The builds' environments as SDScheduler describes them to this submitter
#: (`checked_test_reuse.GIVEN_ENVIRONMENTS`): an ad-hoc recording is no job of
#: SDScheduler's own, so nothing else tells its builds what to restore.
ENVIRONMENTS_VARIABLE = "SEEDDESK_CHECKED_TEST_ENVIRONMENTS"
#: The script's bytes as the recording request carries them: compressed, in
#: base64. One variable of a process's environment holds at most 128 KiB.
SCRIPT_VARIABLE = "SEEDDESK_FOOTAGE_SCRIPT"
CARRIED_SCRIPT_BYTES = 96 * 1024
DEFINITIONS = "TestJobDefinitions.json"
APP_LINE = re.compile(r"^\s*app\s+([^#]*)")
#: The lines whose last words open a block of lines of their own, which ends
#: at the line holding only the word after `<<`: what is inside is a chat's
#: messages, a file, a diff or an answer, never a line of the script.
BLOCK_VERBS = ("chat", "file", "change", "reply", "shell")
#: Where the copy of an app a `change` changes is built from: below the
#: checkout's `target/`, the one place a recording request may write besides
#: `.artifacts/`, which `scripts/cargo.sh` admits for this build alone.
CHANGES_DIRECTORY = "target/footage-changes"
CHANGE_DIRECTORY = "{number}-{app}"
#: What the recorder says every 100 kept frames (`player.rs`, `PROGRESS_FRAMES`).
PROGRESS_PREFIX = "footage: frame "
PROGRESS_LINE = re.compile(r"footage: frame (\d+) kept")
#: Set by `make focused` in the command's environment: the folder below
#: `.artifacts/` its result comes back in (scripts/focused.sh), empty without one.
FOCUSED_EXPORT = "SEEDDESK_FOCUSED_EXPORT"
#: Reads the frames of the recorder's video without decoding them: the recorder
#: keeps every frame as a packet of its own (each a key frame), and ffmpeg, which
#: wrote the file, is a declared package of the test environment.
FFPROBE = "/usr/bin/ffprobe"


class FootageError(Exception):
    pass


def script_lines(text: str):
    lines = iter(text.splitlines())
    for line in lines:
        try:
            words = shlex.split(line, comments=True)
        except ValueError:
            words = []
        marker = next((word[2:] for word in words[1:] if word.startswith("<<") and len(word) > 2), None)
        if not words or words[0] not in BLOCK_VERBS or marker is None:
            yield line, words, None
            continue
        block = []
        for body in lines:
            if body.rstrip() == marker:
                break
            block.append(body)
        yield line, words, block


#: Matches `shell "COMMAND" from "FILE" [OPTIONS]` for SeedTerm's sealed shell; because a recording
#: request carries only the script, inline_shell_outputs embeds the file's lines into the script
#: first.
SHELL_FROM_LINE = re.compile(r'^(\s*shell\s+"(?:[^"\\]|\\.)*"\s+)from\s+"((?:[^"\\]|\\.)*)"(.*)$')


def text_lines(text: str) -> list[str]:
    """`text`'s lines as the recorder reads them (Rust's `str::lines`): split at
    line feeds, a carriage return before one dropped, any other kept, as a
    progress line's is."""
    lines = text.split("\n")
    if lines and lines[-1] == "":
        lines.pop()
    return [line[:-1] if line.endswith("\r") else line for line in lines]


def inline_shell_outputs(text: str, folder: Path) -> str:
    """Inline each `shell "COMMAND" from "FILE"` (resolved relative to scene `folder`) into `shell
    "COMMAND" <<END ... END` for the recorder, preserving all other lines, blocks, and line endings
    verbatim.
    """
    lines = re.findall(r"[^\n]*\n|[^\n]+\Z", text)
    out: list[str] = []
    index = 0
    while index < len(lines):
        written = lines[index]
        line = written.rstrip("\n").removesuffix("\r")
        index += 1
        matched = SHELL_FROM_LINE.match(line)
        if matched is None:
            out.append(written)
            try:
                words = shlex.split(line, comments=True)
            except ValueError:
                words = []
            marker = next((word[2:] for word in words[1:] if word.startswith("<<") and len(word) > 2), None)
            if words and words[0] in BLOCK_VERBS and marker is not None:
                while index < len(lines):
                    out.append(lines[index])
                    index += 1
                    if out[-1].rstrip() == marker:
                        break
            continue
        prefix, name, rest = matched.groups()
        path = folder / re.sub(r"\\(.)", r"\1", name)
        try:
            output = text_lines(path.read_bytes().decode("utf-8"))
        except (OSError, UnicodeDecodeError) as error:
            raise FootageError(f"line {index}: the output file {path} cannot be read as text: {error}") from None
        marker = "END"
        number = 1
        while any(body.rstrip() == marker for body in output):
            number += 1
            marker = f"END{number}"
        out.append(f"{prefix}<<{marker}{rest}\n")
        out.extend(f"{body}\n" for body in output)
        out.append(f"{marker}\n")
    return "".join(out)


def declared_apps(text: str) -> list[str]:
    """The apps a script declares with `app`, in order, each once. The
    recorder reads the script itself and refuses it with its line; this only
    learns which footage builds to make first."""
    apps: list[str] = []
    for line, _, _ in script_lines(text):
        match = APP_LINE.match(line)
        if not match:
            continue
        for app in match.group(1).split():
            if app.startswith(REPOSITORY_PREFIX):
                if REPOSITORY_WORD.match(app) is None:
                    raise FootageError(f"write a repository's app as {REPOSITORY_PREFIX}NAME:ID, not {app}")
            elif app not in ADAPTERS and app != BROWSER:
                raise FootageError(f"no adapter starts {app}; the recorder starts {', '.join(ADAPTERS)}, the "
                                   f"browser as {BROWSER}, and an app of an asset repository as "
                                   f"{REPOSITORY_PREFIX}NAME:ID")
            if app not in apps:
                apps.append(app)
    return apps


#: The longest a `time-limit` line may give a recording: the pool's longest run.
LONGEST_TIME_LIMIT = 24 * 60 * 60
TIME_LIMIT_WORD = re.compile(r"([0-9]+)(h|min)")


def declared_time_limit(text: str) -> int | None:
    """Real-time seconds from `time-limit` (`3h`, `90min`, up to 24h) or None for pool default; only
    extracts what to ask the pool for, leaving line validation to the recorder.
    """
    for _, words, _ in script_lines(text):
        if not words or words[0] != "time-limit":
            continue
        matched = TIME_LIMIT_WORD.fullmatch(words[1]) if len(words) == 2 else None
        seconds = int(matched.group(1)) * (3600 if matched.group(2) == "h" else 60) if matched else 0
        if not 0 < seconds <= LONGEST_TIME_LIMIT:
            raise FootageError("write the recording's time limit as `time-limit 3h` or `time-limit 90min`, "
                               "at most 24h")
        return seconds
    return None


def declared_changes(text: str, apps: list[str]) -> list[tuple[str, str]]:
    """Extract (app, diff) pairs from `change "CHAT" APP <<END` blocks in order; order determines
    1-based build numbering matching the recorder, which validates the rest of the line.
    """
    changes: list[tuple[str, str]] = []
    for _, words, block in script_lines(text):
        if not words or words[0] != "change" or block is None:
            continue
        if len(words) != 4:
            raise FootageError('write `change "CHAT" APP <<END`, the diff, then `END`')
        app = words[2]
        if app not in apps or app in (MUTATOR, BROWSER) or app.startswith(REPOSITORY_PREFIX):
            raise FootageError(f"a change changes one of SeedDesk's own apps the script declares with `app`, "
                               f"and {app} is none")
        changes.append((app, "".join(f"{body}\n" for body in block)))
    return changes


def change_directory(root: Path, number: int, app: str) -> Path:
    return root / CHANGES_DIRECTORY / CHANGE_DIRECTORY.format(number=number, app=app)


def prepare_changes(root: Path, changes: list[tuple[str, str]]) -> None:
    """Copies each changed app beside itself and applies the change's diff
    to the copy, as `git apply` applies one outside a repository: the diff's
    paths are the app's own (`git diff --relative` in its directory)."""
    for number, (app, diff) in enumerate(changes, start=1):
        copy = change_directory(root, number, app)
        if copy.exists():
            shutil.rmtree(copy)
        copy.parent.mkdir(parents=True, exist_ok=True)
        shutil.copytree(root / "apps" / app, copy, symlinks=True, ignore=shutil.ignore_patterns("target"))
        # Git looks for no repository above the copy, so it patches the
        # copy's files as plain files.
        environment = {**os.environ, "GIT_CEILING_DIRECTORIES": str(copy.parent)}
        environment.pop("GIT_DIR", None)
        applied = subprocess.run(["git", "apply", "-p1", "--whitespace=nowarn", "-"], cwd=copy, env=environment,
                                 input=diff, text=True, capture_output=True, check=False)
        if applied.returncode != 0:
            shutil.rmtree(copy, ignore_errors=True)
            raise FootageError(f"change {number} of {app} does not apply to {app}: "
                               f"{(applied.stderr or applied.stdout).strip()}")
        # The copy is judged as the app it copies (scripts/cargo.sh): its
        # dependencies stay the app's.
        for name in ("Cargo.toml", "Cargo.lock"):
            if (copy / name).read_bytes() != (root / "apps" / app / name).read_bytes():
                shutil.rmtree(copy, ignore_errors=True)
                raise FootageError(f"change {number} of {app} changes its {name}: a change keeps the app's "
                                   "dependencies")


def remove_changes(root: Path, changes: list[tuple[str, str]]) -> None:
    for number, (app, _) in enumerate(changes, start=1):
        shutil.rmtree(change_directory(root, number, app), ignore_errors=True)


def inexact(text: str, apps: list[str]) -> str | None:
    if BROWSER in apps:
        return f"it shows the browser (`app {BROWSER}`), which draws in real time"
    if any(INTERNET_LINE.match(line) for line in text.splitlines()):
        return "it reaches the internet (`internet`)"
    return None


def output_directory(root: Path, script: Path, requested: str | None) -> Path:
    if requested:
        candidate = Path(requested)
        candidate = candidate if candidate.is_absolute() else root / candidate
    else:
        stem = re.sub(r"[^A-Za-z0-9_-]+", "-", script.stem).strip("-") or "footage"
        candidate = root / STORE / stem
    resolved = candidate.resolve()
    artifacts = (root / ".artifacts").resolve()
    if resolved == artifacts or artifacts not in resolved.parents:
        raise FootageError(
            f"{requested} is not below this checkout's .artifacts/, the only place a sealed "
            "recording may write")
    return resolved


def require_export(root: Path, output: Path, environment: dict[str, str]) -> None:
    if FOCUSED_EXPORT not in environment:
        return
    export = environment[FOCUSED_EXPORT]
    if export and (root / export).resolve() == output:
        return
    named = output.relative_to(root.resolve()).as_posix()
    raise FootageError(
        f"OUT must equal EXPORT: make focused brings a recording back only from the folder EXPORT names, and this "
        f"one records into {named} with EXPORT {export or 'not given'}; run make focused "
        f"CMD='make footage SCRIPT=<script> OUT={named}' EXPORT={named}")


def count_packets(video: Path) -> int:
    finished = subprocess.run(
        [FFPROBE, "-v", "error", "-select_streams", "v:0", "-count_packets",
         "-show_entries", "stream=nb_read_packets", "-of", "csv=p=0", str(video)],
        capture_output=True, text=True, check=False)
    if finished.returncode != 0:
        raise FootageError(f"ffprobe cannot read {video}: {finished.stderr.strip()}")
    try:
        return int(finished.stdout.strip())
    except ValueError:
        raise FootageError(f"ffprobe counted no frames in {video}: {finished.stdout.strip()!r}") from None


def check_audio(output: Path, audio: dict, video: dict) -> None:
    """The sound file is as long as the video, to the nearest sample: the film cutter lays one beside the other."""
    try:
        numerator, denominator = video["rate"]["numerator"], video["rate"]["denominator"]
        expected = (int(video["frames"]) * audio["rate"] * denominator + numerator // 2) // numerator
        with wave.open(str(output / audio["file"]), "rb") as sound:
            held = (sound.getframerate(), sound.getnchannels(), sound.getnframes())
    except (OSError, EOFError, wave.Error, KeyError, TypeError, ZeroDivisionError) as error:
        raise FootageError(f"the sound of the recording in {output} cannot be read: {error}") from None
    if held != (audio["rate"], audio["channels"], expected) or audio["samples"] != expected:
        raise FootageError(f"{audio['file']} in {output} holds {held[2]} samples, but its video is {expected} long")


def size_in_words(size: int) -> str:
    for unit, scale in (("GB", 10**9), ("MB", 10**6), ("kB", 10**3)):
        if size >= scale:
            return f"{size / scale:.2f} {unit}"
    return f"{size} bytes"


def check_recording(output: Path) -> str:
    try:
        sidecar = json.loads((output / "footage.json").read_text(encoding="utf-8"))
        video = sidecar["video"]
        frames = int(video["frames"])
        rate = video["rate"]["numerator"] / video["rate"]["denominator"]
        size = (output / video.get("file", "footage.mkv")).stat().st_size
    except (OSError, ValueError, KeyError, TypeError, ZeroDivisionError) as error:
        raise FootageError(f"the recording in {output} cannot be read: {error}") from None
    counted = count_packets(output / video.get("file", "footage.mkv"))
    if counted != frames:
        raise FootageError(f"footage.mkv in {output} holds {counted} frames, but its sidecar names {frames}")
    # A take made before recordings had sound names none and is whole all the same.
    if "audio" in sidecar:
        check_audio(output, sidecar["audio"], video)
    return (f"{frames / rate:.3f} s at {rate:g} frames per second, {frames} frames, "
            f"{size_in_words(size)} of video")


def arrived_whole(take: Path) -> bool:
    """Whether the recording in `take` ended and is here with every frame: none that failed (its sidecar says
    `incomplete`, or is missing), none being recorded or copied here."""
    try:
        if any(not stat.S_ISREG((take / name).lstat().st_mode) for name in RECORDED[:3]):
            return False
        sidecar = json.loads((take / "footage.json").read_text(encoding="utf-8"))
        if not isinstance(sidecar, dict) or sidecar.get("incomplete"):
            return False
        check_recording(take)
    except (FootageError, OSError, ValueError, KeyError, TypeError, AttributeError):
        return False
    return True


def scene_takes(root: Path, output: Path) -> Path | None:
    """The folder of the takes of the scene `output` is a take of: `.artifacts/footage/<scene>/<take>/` of this
    checkout. A recording elsewhere has no takes beside it."""
    try:
        below = output.relative_to(root.resolve() / STORE)
    except ValueError:
        return None
    return output.parent if len(below.parts) == 2 else None


def remove_old_takes(root: Path, output: Path) -> None:
    takes = scene_takes(root, output)
    if takes is None or not arrived_whole(output):
        return
    try:
        with os.scandir(takes) as entries:
            others = [Path(entry.path) for entry in entries
                      if entry.is_dir(follow_symlinks=False) and entry.name != output.name]
        dated = [((take / "footage.json").lstat().st_mtime_ns, take) for take in others
                 if (take / "footage.json").is_file()]
    except OSError as error:
        print(f"footage: the older takes in {takes} were left alone: {error}", flush=True)
        return
    kept, freed, removed = 1, 0, []
    for _, take in sorted(dated, reverse=True):
        if not arrived_whole(take):
            continue
        if kept < KEPT_TAKES:
            kept += 1
            continue
        try:
            size = (take / "footage.mkv").lstat().st_size
            shutil.rmtree(take)
        except OSError as error:
            print(f"footage: {take} could not be removed: {error}", flush=True)
            continue
        freed += size
        removed.append(take.name)
    if removed:
        print(f"footage: removed the scene's older takes {', '.join(removed)} ({size_in_words(freed)} of video); "
              f"the newest {KEPT_TAKES} stay", flush=True)


def footage_target(root: Path, app: str, change: int | None = None) -> Path:
    """Where `app`'s footage build is made, or with `change` the build of the
    script's change of that number (`player.rs`, `changed_footage_executable`)."""
    name = app
    if app.startswith(REPOSITORY_PREFIX):
        name = "-".join(app.split(":"))
    if change is not None:
        return root / "target" / "seeddesk-app-targets" / f"{name}-footage-change-{change}"
    return root / "target" / "seeddesk-app-targets" / f"{name}-footage"


#: Shared crates an app may depend on beside the toolkit whose own `footage`
#: feature its recording needs too: `seeddesk-app-gpu`'s lets a picture the
#: graphics card draws fall back to software Vulkan on a machine without one.
EXTRA_FEATURE_CRATES = ("seeddesk-app-gpu",)


def footage_feature(manifest: Path) -> str:
    """Build comma-separated footage features from the direct toolkit crate (`/footage`), direct
    EXTRA_FEATURE_CRATES, and the app's own `footage` feature; windowless apps (driver background
    halves) use their own feature alone.
    """
    try:
        document = tomllib.loads(manifest.read_text(encoding="utf-8"))
    except (OSError, ValueError) as error:
        raise FootageError(f"{manifest} cannot be read: {error}") from None
    dependencies = document.get("dependencies", {})
    extra = [f"{crate}/footage" for crate in EXTRA_FEATURE_CRATES if crate in dependencies]
    own = ["footage"] if "footage" in document.get("features", {}) else []
    for crate in FEATURE_CRATES:
        if crate in dependencies:
            return ",".join([f"{crate}/footage", *extra, *own])
    if own:
        return ",".join([*extra, *own])
    raise FootageError(f"{manifest} depends on none of {', '.join(FEATURE_CRATES)}, whose footage feature builds "
                       "an app for the recorder, and declares no footage feature of its own")


def repository_app(root: Path, app: str) -> tuple[str, app_location.AppLocation]:
    """Where the app a script names `repository:NAME:ID` is, among the
    repositories the trusted host named for this process."""
    matched = REPOSITORY_WORD.match(app)
    if matched is None:
        raise FootageError(f"write a repository's app as {REPOSITORY_PREFIX}NAME:ID, not {app}")
    name, identifier = matched.groups()
    try:
        roots = app_location.app_roots(root)
    except app_location.HostInputError as error:
        raise FootageError(f"the asset repositories cannot be read: {error}") from None
    if roots.repository_named(name) is None:
        raise FootageError(f"no asset repository called {name} is configured here")
    location = roots.from_repositories.get(identifier)
    if location is None or location.repository is None or location.repository.name != name:
        raise FootageError(f"the asset repository {name} has no app {identifier}")
    return identifier, location


def write_repository_apps(root: Path, apps: list[str], directory: Path, browser: dict | None = None) -> None:
    """Write repository-apps.json beside the script for the recorder, holding each declared
    repository app's catalog entry, source repository, and built executable, plus `browser`
    executable and icon paths.
    """
    named = [app for app in apps if app.startswith(REPOSITORY_PREFIX)]
    if not named and browser is None:
        return
    import app_catalog

    applications: list[dict] = []
    executables: dict[str, str] = {}
    with tempfile.TemporaryDirectory(prefix="footage-catalog-") as scratch:
        for app in named:
            identifier, location = repository_app(root, app)
            try:
                read = app_catalog.read_app(location.directory)
                written = Path(scratch) / "catalog.json"
                app_catalog.write_repository_catalog(written, (read,), app_catalog.app_build_id(root, read), root=root)
                applications += json.loads(written.read_text(encoding="utf-8"))["applications"]
            except (app_catalog.CatalogError, OSError, ValueError, KeyError) as error:
                raise FootageError(f"the app {app} cannot be catalogued: {error}") from None
            executables[identifier] = str(footage_target(root, app) / "release" / read.binary)
    written = {"applications": applications, "executables": executables}
    if browser is not None:
        written["browser"] = browser
    atomic_file.write_text(directory / REPOSITORY_APPS_FILE, json.dumps(written, sort_keys=True), encoding="utf-8")


def build_jobs(apps: list[str]) -> list[str]:
    return [*BUILD_JOBS, *([MUTATOR_BUILD_JOB] if MUTATOR in apps else [])]


def memory_mib(root: Path, apps: list[str], *, compiling: bool) -> int:
    """Peak MiB across sequential steps (max, not sum), counting builds only when `compiling=True`;
    reads job and app RAM figures from TestJobDefinitions.json like the pool's fallback estimates.
    """
    try:
        estimates = {job["id"]: job.get("estimated_ram_mib")
                     for job in json.loads((root / DEFINITIONS).read_text(encoding="utf-8"))["jobs"]}
    except (OSError, ValueError, KeyError, TypeError):
        estimates = {}

    def estimate(job: str, default: int) -> int:
        value = estimates.get(job)
        return value if isinstance(value, int) and value > 0 else default

    needs = [RECORDING_MIB + (BROWSER_MIB if BROWSER in apps else 0)]
    needs += [estimate(f"build-{app}-footage", APP_BUILD_MIB) for app in apps if app not in (MUTATOR, BROWSER)]
    if compiling:
        needs += [estimate(job, CEILING_MIB) for job in build_jobs(apps)]
    return min(max(needs), CEILING_MIB)


def check_commands(root: Path, output: Path, *, restore: bool = False) -> list[tuple[list[str], dict[str, str]]]:
    """Restore or build only the root test executable and validate the script's syntax."""
    added = {ADMISSION_ENVIRONMENT: "restore"} if restore else {}
    # As `make job ID=…` runs it, without make, which would turn a build's
    # restore-missed status into its own.
    return [
        (["/usr/bin/python3", "-I", "-B", "scripts/test_jobs.py", "--root", str(root), "job", ROOT_BUILD_JOB],
         dict(added)),
        ([*RECORD, "--frame-directory", str(output), "--", "--include-ignored", "--nocapture"],
         {"SEEDDESK_TEST_JOB_ONLY": CHECK_TEST}),
    ]


def commands(root: Path, apps: list[str], output: Path, *, restore: bool = False,
             changes: list[tuple[str, str]] = ()) -> list[tuple[list[str], dict[str, str]]]:
    """Every command the recording request runs, in order, with the
    environment it adds. The root test executable comes first so the script
    is validated before the desktop, Mutator or any app is built. With
    `restore` its builds were submitted before it, so they are only restored
    here. Each of `changes` is built from the copy `prepare_changes` makes,
    after the apps."""
    added = {ADMISSION_ENVIRONMENT: "restore"} if restore else {}
    steps: list[tuple[list[str], dict[str, str]]] = list(check_commands(root, output, restore=restore))
    steps.extend(
        (["/usr/bin/python3", "-I", "-B", "scripts/test_jobs.py", "--root", str(root), "job", job], dict(added))
        for job in build_jobs(apps)[1:]
    )
    for app in apps:
        if app in (MUTATOR, BROWSER):
            continue
        if app.startswith(REPOSITORY_PREFIX):
            # Through the app's own Makefile, which decides how it is built.
            steps.append(([
                "./scripts/cargo.sh", "--app-directory", str(repository_app(root, app)[1].directory),
                "--target-dir", str(footage_target(root, app)), "footage",
            ], {}))
            continue
        manifest = root / "apps" / app / "Cargo.toml"
        steps.append(([
            "./scripts/cargo.sh",
            "--manifest-path", str(manifest),
            "--target-dir", str(footage_target(root, app)),
            "build", "--release", "--locked",
            "--features", footage_feature(manifest),
        ], {}))
    for number, (app, _) in enumerate(changes, start=1):
        manifest = change_directory(root, number, app) / "Cargo.toml"
        steps.append(([
            "./scripts/cargo.sh",
            "--manifest-path", str(manifest),
            "--target-dir", str(footage_target(root, app, number)),
            "build", "--release", "--locked",
            "--features", footage_feature(root / "apps" / app / "Cargo.toml"),
        ], {}))
    # test_job_rust selects the named test and supplies --exact itself.
    steps.append(([*RECORD, "--frame-directory", str(output), "--", "--include-ignored", "--nocapture"],
                  {"SEEDDESK_TEST_JOB_ONLY": TEST}))
    return steps


def inside_pool_job() -> bool:
    import sdscheduler_client
    return (sdscheduler_client.inside_scheduler_job()
            or os.environ.get(sdscheduler_client.PLACED_ENV) == "1")


def sources_are_clean(root: Path) -> bool:
    import test_jobs
    return test_jobs.sources_are_clean(root)


def relative(root: Path, path: Path) -> str:
    """`path` as the recording request names it: below the checkout it is
    submitted from, which its workspace holds at another place."""
    try:
        return str(path.resolve().relative_to(root.resolve()))
    except ValueError:
        return str(path)


def build_environments(root: Path, jobs: list[str]) -> dict | None:
    """Each build job's environment as the running SDScheduler describes this
    machine, or None when it cannot say."""
    import gate_plan
    try:
        planned = gate_plan.plan_document(root, base=None, ignore_proofs=True, key_jobs=tuple(jobs))
    except (gate_plan.PendingError, OSError, ValueError) as error:
        print(f"footage: SDScheduler cannot describe the builds' environment ({error}); the recording "
              "compiles its builds itself.", flush=True)
        return None
    named = dict(planned.get("named_environments") or {})
    return named if all(isinstance(named.get(job), dict) for job in jobs) else None


def results_come_back_whole(root: Path) -> bool:
    import sdscheduler_client
    try:
        return sdscheduler_client.supports_feature(sdscheduler_client.RESULT_EXPORTS_FEATURE, root=root)
    except sdscheduler_client.SchedulerError:
        return False


def carried_script(script: bytes) -> str:
    carried = base64.b64encode(zlib.compress(script, 9)).decode("ascii")
    if len(carried) > CARRIED_SCRIPT_BYTES:
        raise FootageError(f"the script is too long to record: compressed it holds {len(carried)} bytes, and a "
                           f"recording request carries at most {CARRIED_SCRIPT_BYTES}")
    return carried


def check_request(root: Path, script: Path, text: bytes, output: Path, *,
                  environments: dict) -> list[str]:
    """The command submitting a fast script-only syntax check to the pool:
    restores only `ROOT_BUILD_JOB` and runs `CHECK_TEST` before any desktop,
    Mutator or app build is scheduled."""
    inner = ["python3", "-B", "scripts/footage.py", "--check-only", "--restore-builds",
             "--script", relative(root, script), "--output", relative(root, output)]
    return ["/usr/bin/python3", "-B", str(root / "scripts/sdscheduler_client.py"), "run",
            "--root", str(root), "--kind", "check", "--label", "footage-check", "--dirty", "--print-log",
            "--export-evidence", "--env", f"{SCRIPT_VARIABLE}={carried_script(text)}",
            "--memory-mib", str(CHECK_MIB), "--local-only", "--env",
            f"{ENVIRONMENTS_VARIABLE}={json.dumps(environments, sort_keys=True, separators=(',', ':'))}",
            "--", *inner]


def recording_request(root: Path, script: Path, text: bytes, output: Path, *, verify: bool,
                      environments: dict | None, memory: int, whole: bool = True) -> list[str]:
    """Build the ad-hoc pool submission command: `whole=True` exports the output folder whole,
    `environments` restricts to build-restore on this machine's store, and `time-limit` overrides
    the pool timeout.
    """
    inner = ["python3", "-B", "scripts/footage.py", "--recording",
             "--script", relative(root, script), "--output", relative(root, output)]
    inner += ["--verify"] if verify else []
    exported = (["--export-result", relative(root, output), "--env", f"{FOCUSED_EXPORT}={relative(root, output)}"]
                if whole else [])
    limit = declared_time_limit(text.decode("utf-8"))
    limited = [] if limit is None else ["--time-limit-seconds", str(limit)]
    restoring = []
    if environments is not None:
        inner += ["--restore-builds"]
        restoring = ["--local-only", "--env",
                     f"{ENVIRONMENTS_VARIABLE}={json.dumps(environments, sort_keys=True, separators=(',', ':'))}"]
    return ["/usr/bin/python3", "-B", str(root / "scripts/sdscheduler_client.py"), "run",
            "--root", str(root), "--kind", "check", "--label", "footage", "--dirty", "--print-log",
            "--stream-progress-prefix", PROGRESS_PREFIX,
            "--export-evidence", *exported, "--env", f"{SCRIPT_VARIABLE}={carried_script(text)}", "--memory-mib", str(memory),
            *limited, *restoring, "--", *inner]


def request_memory_peak() -> int | None:
    """Read cgroup `memory.peak` (or None if unavailable); SDScheduler mounts the cgroup read-only
    across all steps, so a restore-only recording measures recording RAM alone.
    """
    try:
        entry = Path("/proc/self/cgroup").read_text(encoding="ascii").strip().splitlines()[-1]
        path = Path("/sys/fs/cgroup") / entry.split("::", 1)[1].lstrip("/") / "memory.peak"
        return int(path.read_text(encoding="ascii").strip())
    except (OSError, IndexError, ValueError, UnicodeDecodeError):
        return None


def run_step(command: list[str], added: dict[str, str]) -> int:
    named = [f"{SCRIPT_VARIABLE}=…" if word.startswith(f"{SCRIPT_VARIABLE}=") else word for word in command]
    print("footage: " + " ".join(named), flush=True)
    if command[:len(RECORD)] != list(RECORD) or added.get("SEEDDESK_TEST_JOB_ONLY") == CHECK_TEST:
        return subprocess.run(command, cwd=ROOT, env={**os.environ, **added}, check=False).returncode
    status = record(command, added)
    held = request_memory_peak()
    if held is not None:
        print(f"footage: this recording request has held at most {held / (1 << 20):.0f} MiB, every step and "
              f"the page cache of what it wrote counted (it declares {RECORDING_MIB} MiB when it only restores "
              "its builds)", flush=True)
    return status


def record(command: list[str], added: dict[str, str]) -> int:
    # The recorder's progress lines get the rate this process measures: the
    # recorder runs on the session's manual clock and cannot read real time.
    with subprocess.Popen(command, cwd=ROOT, env={**os.environ, **added}, stdout=subprocess.PIPE,
                          stderr=subprocess.STDOUT, text=True, errors="replace") as process:
        assert process.stdout is not None
        last = (0, time.monotonic())
        for line in process.stdout:
            progress = PROGRESS_LINE.search(line)
            if progress:
                frame, now = int(progress.group(1)), time.monotonic()
                if frame > last[0] and now > last[1]:
                    line = f"{line.rstrip()}, {(frame - last[0]) / (now - last[1]):.1f} frames/s\n"
                last = (frame, now)
            print(line, end="", flush=True)
        return process.wait()


def submit(script: Path, text: bytes, apps: list[str], output: Path, *, verify: bool) -> int:
    """Outside the pool: build root and validate the script, then the remaining builds, then the recording."""
    environments = None
    if sources_are_clean(ROOT):
        jobs = build_jobs(apps)
        root_job = jobs[0]
        # On this machine, where the check and recording restore them: a build
        # keeps its outputs in the store of the machine it ran on.
        status = run_step(["/usr/bin/python3", "-I", "-B", "scripts/test_jobs.py", "--root", str(ROOT),
                           "job", root_job, "--local-only"], {})
        if status != 0:
            print(f"footage: the build {root_job} failed with status {status}", file=sys.stderr)
            return status
        environments = build_environments(ROOT, jobs)
        if environments is not None:
            status = run_step(check_request(ROOT, script, text, output,
                                            environments={root_job: environments[root_job]}), {})
            if status == RESTORE_MISSED_STATUS:
                print("footage: the script check found the root build not kept where it runs; continuing "
                      "to the recording.", flush=True)
            elif status != 0:
                print(f"footage: the script failed syntax validation with status {status}", file=sys.stderr)
                return status
        for job in jobs[1:]:
            status = run_step(["/usr/bin/python3", "-I", "-B", "scripts/test_jobs.py", "--root", str(ROOT),
                               "job", job, "--local-only"], {})
            if status != 0:
                print(f"footage: the build {job} failed with status {status}", file=sys.stderr)
                return status
    else:
        print("footage: this checkout or an asset repository has uncommitted changes, so no build can be kept "
              "for other checkouts: the recording compiles its builds itself. Commit to share them.", flush=True)
    whole = results_come_back_whole(ROOT)
    status = run_step(recording_request(ROOT, script, text, output, verify=verify, environments=environments,
                                        memory=memory_mib(ROOT, apps, compiling=environments is None),
                                        whole=whole), {})
    if environments is not None and status == RESTORE_MISSED_STATUS:
        print("footage: the recording found its builds not kept where it runs; submitting it again to "
              "compile them there.", flush=True)
        status = run_step(recording_request(ROOT, script, text, output, verify=verify, environments=None,
                                            memory=memory_mib(ROOT, apps, compiling=True), whole=whole), {})
    return status


def first_difference(first: dict, second: dict) -> str | None:
    one = [frame["sha256"] for frame in first["frames"]]
    other = [frame["sha256"] for frame in second["frames"]]
    for index, (left, right) in enumerate(zip(one, other)):
        if left != right:
            marks = [mark for mark in first["marks"] if mark["frame"] <= index]
            after = f", after mark {marks[-1]['name']}" if marks else ""
            return f"frame {index} ({first['frames'][index]['time']:.3f} s{after}) differs"
    if len(one) != len(other):
        return f"one recording has {len(one)} frames and the other {len(other)}"
    if first["layouts"] != second["layouts"] or [f["layout"] for f in first["frames"]] != [
            f["layout"] for f in second["frames"]]:
        return "the frames match but the windows and controls the sidecars name differ"
    if [first.get(name) for name in ("sounds", "keys")] != [second.get(name) for name in ("sounds", "keys")]:
        return "the frames match but the sounds or keys the sidecars name differ"
    if first.get("audio") != second.get("audio"):
        return "the frames match but the sound differs"
    return None


def prepare(script: bytes, output: Path) -> None:
    output.mkdir(parents=True, exist_ok=True)
    for name in RECORDED:
        path = output / name
        if path.is_dir() and not path.is_symlink():
            shutil.rmtree(path)
        elif path.exists() or path.is_symlink():
            path.unlink()
    atomic_file.write_bytes(output / SCRIPT_FILE, script)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--feature-of", type=Path, metavar="MANIFEST",
                        help="print the footage feature of the app of this manifest and stop (scripts/app.mk)")
    parser.add_argument("--script", type=Path)
    parser.add_argument("--output")
    parser.add_argument("--verify", action="store_true",
                        help="record twice and compare the recordings frame by frame")
    parser.add_argument("--recording", action="store_true",
                        help="this is the recording request: build or restore, then record here")
    parser.add_argument("--check-only", action="store_true",
                        help="validate the script's syntax with the root test build and stop")
    parser.add_argument("--restore-builds", action="store_true",
                        help="with --recording or --check-only: the builds were submitted before, restore them only")
    arguments = parser.parse_args(argv)
    if arguments.feature_of is not None:
        try:
            print(footage_feature(arguments.feature_of))
        except FootageError as error:
            print(f"footage: {error}", file=sys.stderr)
            return 2
        return 0
    if arguments.script is None:
        parser.error("--script names the demo script to record")
    script = arguments.script if arguments.script.is_absolute() else Path.cwd() / arguments.script
    try:
        # A recording or check request is handed the script it validates/records;
        # its path may name nothing in the request's workspace. No step reads it from there.
        carried = os.environ.pop(SCRIPT_VARIABLE, None)
        if (arguments.recording or arguments.check_only) and carried is not None:
            text = zlib.decompress(base64.b64decode(carried, validate=True))
        elif script.is_file():
            text = inline_shell_outputs(script.read_bytes().decode("utf-8"), script.parent).encode("utf-8")
        else:
            raise FootageError(f"{arguments.script} is not a script file")
        apps = declared_apps(text.decode("utf-8"))
        changes = declared_changes(text.decode("utf-8"), apps)
        declared_time_limit(text.decode("utf-8"))
        unequal = inexact(text.decode("utf-8"), apps)
        if arguments.verify and unequal is not None:
            raise FootageError(f"VERIFY=1 compares two recordings frame by frame, and no two recordings of this "
                               f"script are the same: {unequal}")
        carried_script(text)
        for app in apps:
            if app.startswith(REPOSITORY_PREFIX):
                repository_app(ROOT, app)
        output = output_directory(ROOT, script, arguments.output)
        require_export(ROOT, output, dict(os.environ))
        prepare(text, output)
        verify = output / "verify"
        if arguments.verify and not arguments.check_only:
            prepare(text, verify)
    except (FootageError, OSError, ValueError, zlib.error) as error:
        print(f"footage: {error}", file=sys.stderr)
        return 2
    if not arguments.recording and not arguments.check_only and not inside_pool_job():
        # The recording request compares a verified recording itself.
        status = submit(script, text, apps, output, verify=arguments.verify)
        if status != 0:
            print(f"footage: the recording failed with status {status}", file=sys.stderr)
            return status
        print(f"footage: recorded into {output}", flush=True)
        # Here alone, where every take of this checkout is: a request's
        # workspace holds none but its own.
        remove_old_takes(ROOT, output)
        return 0
    elif arguments.check_only:
        for command, added in check_commands(ROOT, output, restore=arguments.restore_builds):
            status = run_step(command, added)
            if status == RESTORE_MISSED_STATUS and added.get(ADMISSION_ENVIRONMENT):
                print(f"footage: {command[-1]} is not kept where this check runs", file=sys.stderr)
                return status
            if status != 0:
                print(f"footage: {command[0]} failed with status {status}", file=sys.stderr)
                return status
        return 0
    else:
        try:
            steps = commands(ROOT, apps, output, restore=arguments.restore_builds, changes=changes)
        except (FootageError, OSError) as error:
            print(f"footage: {error}", file=sys.stderr)
            return 2
        preflight, remaining = steps[:2], steps[2:]
        for command, added in preflight:
            status = run_step(command, added)
            if status == RESTORE_MISSED_STATUS and added.get(ADMISSION_ENVIRONMENT):
                print(f"footage: {command[-1]} is not kept where this recording runs", file=sys.stderr)
                return status
            if status != 0:
                print(f"footage: {command[0]} failed with status {status}", file=sys.stderr)
                return status
        try:
            browser = None
            if BROWSER in apps:
                import footage_browser
                print("footage: fetching the browser, Chrome for Testing's current Stable, unless it is kept",
                      flush=True)
                try:
                    browser = footage_browser.fetch(ROOT)
                except footage_browser.BrowserError as error:
                    raise FootageError(f"the browser: {error}") from None
                print(f"footage: the browser is Chrome for Testing {browser['version']}", flush=True)
            for directory in [output, *([verify] if arguments.verify else [])]:
                write_repository_apps(ROOT, apps, directory, browser)
            prepare_changes(ROOT, changes)
        except (FootageError, OSError) as error:
            print(f"footage: {error}", file=sys.stderr)
            return 2
        if arguments.verify:
            recording, added = remaining[-1]
            again = list(recording)
            again[again.index("--frame-directory") + 1] = str(verify)
            remaining.append((again, added))
        try:
            for command, added in remaining:
                if command[:len(RECORD)] == list(RECORD) and added.get("SEEDDESK_TEST_JOB_ONLY") == TEST:
                    # Their builds are made: nothing records beside the copies.
                    remove_changes(ROOT, changes)
                status = run_step(command, added)
                if status == RESTORE_MISSED_STATUS and added.get(ADMISSION_ENVIRONMENT):
                    print(f"footage: {command[-1]} is not kept where this recording runs", file=sys.stderr)
                    return status
                if status != 0:
                    print(f"footage: {command[0]} failed with status {status}", file=sys.stderr)
                    return status
        finally:
            remove_changes(ROOT, changes)
    print(f"footage: recorded into {output}", flush=True)
    for name in ("footage.mkv", "footage.wav", "footage.json"):
        print(f"footage:   {output / name}", flush=True)
    try:
        summaries = [(output, check_recording(output))]
        if arguments.verify:
            summaries.append((verify, check_recording(verify)))
    except FootageError as error:
        print(f"footage: {error}", file=sys.stderr)
        return 1
    if arguments.verify:
        try:
            difference = first_difference(
                json.loads((output / "footage.json").read_text(encoding="utf-8")),
                json.loads((verify / "footage.json").read_text(encoding="utf-8")))
        except (OSError, ValueError, KeyError) as error:
            print(f"footage: the two recordings cannot be compared: {error}", file=sys.stderr)
            return 1
        if difference is not None:
            print(f"footage: the second recording differs from the first: {difference}; "
                  f"compare {output} with {verify}", file=sys.stderr)
            return 1
        print("footage: a second recording composed the very same frames", flush=True)
    for directory, summary in summaries:
        print(f"footage: {directory.name}: {summary}", flush=True)
    return 0


if __name__ == "__main__":
    sys.exit(main())
