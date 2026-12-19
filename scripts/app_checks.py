#!/usr/bin/env python3
"""The checks SeedDesk makes of one app, run as that app's own Test Job.

    app_checks.py APP_DIRECTORY

Every app's `standard_jobs` stand for a `check-app-<id>` job
(`app_job_template` in the root `TestJobDefinitions.json`) that runs this
over the app's directory, so what SeedDesk requires of each app is a job of
that app rather than part of a root job that reads every app at once. It
reads what the app declares and builds nothing:

* its catalog entry: `seeddesk-app.toml` and the icon it names, the binary
  its Cargo manifest declares, its Makefile and lockfile, and a tree of
  regular files (`scripts/app_catalog.py`, `read_app`);
* its own packages carry SeedDesk's MIT license, and so does any copy of a
  SeedDesk protocol it keeps (`scripts/license_policy.py`);
* the third-party notices of every crate it locks and of its own material can
  be read whole, checked by the app's directory wherever it lies
  (`scripts/third_party_notices.py`), and every third-party license it takes
  is permissive or excepted for it (`scripts/third_party_licenses.py`);
* its Makefile answers SeedDesk's app recipe (`scripts/app.mk`): every
  compilation its gate goals start is a release one and the production build
  comes last, the explicit debug goals keep their profiles, a performance
  workload compiles with the production code generation its manifest
  declares, its manifest declares the release profile every app ships with,
  it keeps no formatting goal of its own, because `make fmt` formats every
  app (`scripts/rust_formatting.py`), and outside a SeedDesk checkout it asks
  for `SEEDDESK_ROOT` instead of guessing where SeedDesk lies;
* the performance workloads it declares in `performance.json` are its own
  and name sources that exist, its own below its directory and the shared
  crates' below theirs (`scripts/app_workloads.py`);
* a window it draws shows its text through the shared `Text`, which records
  every line so the person can select and copy it, rather than through a
  glyph rasterizer of its own (“Visible text is copyable” in
  `docs/agents/reference/DESIGN_PHILOSOPHY.md`).

What compares apps with each other — an identity, title, file kind or
workload identifier claimed twice — is the root `app-catalog` job's, over
every app its gate sees (`app_catalog.py validate`). What only the built app
can answer is its build jobs': `build-app-<id>` probes the release payload,
which must also record its frame stalls when the app draws a window, and
`build-rust-app-<id>` holds the declared workloads to ignored tests its test
executables really have (`scripts/test_job_apps.py`).

An app of an asset repository the trusted host names (`scripts/app_location.py`)
is checked by its directory, wherever its repository was checked out, exactly
as it was below SeedDesk's `apps/`, and only its own exceptions can except one
of its third-party files. A repository whose
`seeddesk-app-repository.toml` says `permissive_licenses = false` keeps its own
licensing: neither the MIT license on its packages nor the permissive-license
policy on what it takes from elsewhere is checked for its apps.
"""

from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import tomllib

ROOT = Path(__file__).resolve().parents[1]
SCRIPTS = ROOT / "scripts"
if os.fspath(SCRIPTS) not in sys.path:
    sys.path.insert(0, os.fspath(SCRIPTS))
import app_catalog  # noqa: E402
import app_location  # noqa: E402
import app_workloads  # noqa: E402
import atomic_file  # noqa: E402
import app_test_capabilities  # noqa: E402
import license_policy  # noqa: E402
import third_party_licenses  # noqa: E402
import third_party_notices  # noqa: E402
import theme_ratchet  # noqa: E402

RECORDER = '#!/usr/bin/python3\nimport json, sys\nwith open({log!r}, "a") as out: out.write(json.dumps(sys.argv[1:]) + "\\n")\n'
COMPILING = frozenset({"build", "test", "clippy", "check"})
# Production codegen settings restored by perf workloads over `scripts/cargo.sh`'s checked-test
# release policy. Built-in apps use 16 codegen units (matching root workspace); external
# asset-repository apps may still declare 1.
RELEASE_PROFILE = {"lto": "thin", "codegen-units": 16}
ALLOWED_CODEGEN_UNITS = (16, 1)
WORKLOAD_OVERRIDES = [
    "profile.release.debug-assertions=false",
    "profile.release.overflow-checks=false",
    'profile.release.lto="thin"',
    "profile.release.codegen-units=16",
]
# A goal that writes the app's formatting, which only `make fmt` may do.
FORMATTING_GOAL = re.compile(r"(?m)^format:")


class AppCheckError(RuntimeError):
    """One thing SeedDesk requires of an app that it does not do."""


THEME_BASELINE = "theme-ratchet.json"
# Crates that turn a font's glyphs into pixels. Text an app draws through one
# of them never reaches the record the shared `Text` keeps of every line it
# shows, so the person could not select or copy it.
GLYPH_RASTERIZERS = frozenset({
    "ab_glyph", "ab_glyph_rasterizer", "cosmic-text", "fontdue", "glyph_brush", "rusttype", "swash",
})


def check_text_painting(directory: Path, app: app_catalog.App) -> None:

    if app.noninteractive:
        return
    manifest = tomllib.loads((directory / "Cargo.toml").read_text(encoding="utf-8"))
    tables = [manifest.get("dependencies", {})]
    tables += [target.get("dependencies", {}) for target in manifest.get("target", {}).values()]
    found = sorted({name for table in tables for name, spec in table.items()
                    if (spec.get("package", name) if isinstance(spec, dict) else name)
                    in GLYPH_RASTERIZERS})
    if found:
        raise AppCheckError(f"it depends on {', '.join(found)}, which draws text the person cannot "
                            "select or copy; draw text with the shared `text::Text`")


def check_theme_ratchet(directory: Path) -> None:
    """Enforce an app's interface-literal baseline, which may only decrease. Apps without a baseline
    file are noted but remain eligible while migrating.
    """

    path = directory / THEME_BASELINE
    counts = theme_ratchet.count_directory(directory)
    if not path.exists():
        return
    baseline = json.loads(path.read_text(encoding="utf-8"))
    if (not isinstance(baseline, dict) or set(baseline) != {"schema", *theme_ratchet.KINDS}
            or baseline["schema"] != 1 or type(baseline["schema"]) is not int
            or any(type(baseline[kind]) is not int or baseline[kind] < 0
                   for kind in theme_ratchet.KINDS)):
        raise AppCheckError(f"{THEME_BASELINE} must declare schema 1 and nonnegative integer "
                            "colours and radii counts")
    risen = [kind for kind in theme_ratchet.KINDS if getattr(counts, kind) > baseline[kind]]
    if risen:
        detail = "; ".join(f"{kind} rose from {baseline[kind]} to {getattr(counts, kind)}" for kind in risen)
        places = "\n".join(f"{item.path}:{item.line}: {item.text}" for item in counts.found
                           if item.kind in risen)
        raise AppCheckError(f"{detail}; take interface values from the theme or mark content "
                            f"`// {theme_ratchet.CONTENT_MARKER}`.\n{places}")


def _goal(root: Path, directory: Path, recorder: Path, log: Path, goal: str,
          *extra: str) -> list[list[str]]:

    atomic_file.write_text(log, "")
    completed = subprocess.run(
        ["make", "-s", "-C", os.fspath(directory), goal, f"CARGO={recorder}",
         f"SEEDDESK_ROOT={root}", *extra],
        stdin=subprocess.DEVNULL, capture_output=True, text=True, check=False,
    )
    if completed.returncode != 0:
        raise AppCheckError(f"its Makefile's `{goal}` goal failed: {completed.stderr.strip()[-2000:]}")
    return [json.loads(line) for line in log.read_text(encoding="utf-8").splitlines()]


def check_outside_a_checkout(directory: Path) -> None:
    """The app's Makefile, alone outside any SeedDesk checkout and without
    `SEEDDESK_ROOT`, stops and asks for it: an app names nothing about where
    SeedDesk lies, so it may not guess."""

    with tempfile.TemporaryDirectory(prefix="seeddesk-app-makefile-") as temporary:
        base = Path(temporary)
        alone = base / directory.name
        alone.mkdir()
        shutil.copyfile(directory / "Makefile", alone / "Makefile")
        environment = {key: value for key, value in os.environ.items()
                       if key not in ("SEEDDESK_ROOT", "MAKEFLAGS", "MAKELEVEL", "MFLAGS")}
        environment["GIT_CEILING_DIRECTORIES"] = os.fspath(base)
        completed = subprocess.run(
            ["make", "--no-print-directory", "-n", "-C", os.fspath(alone), "build"], env=environment,
            stdin=subprocess.DEVNULL, capture_output=True, text=True, check=False,
        )
    if completed.returncode == 0 or "SEEDDESK_ROOT" not in completed.stderr:
        raise AppCheckError("its Makefile, outside a SeedDesk checkout and without SEEDDESK_ROOT, does not stop "
                            "and ask for SEEDDESK_ROOT; begin it with the header scripts/app.mk shows")


def check_recipe(root: Path, directory: Path) -> None:

    makefile = directory / "Makefile"
    if FORMATTING_GOAL.search(makefile.read_text(encoding="utf-8")):
        raise AppCheckError("its Makefile keeps a `format` goal of its own; `make fmt` formats every app")
    manifest = tomllib.loads((directory / "Cargo.toml").read_text(encoding="utf-8"))
    release = manifest.get("profile", {}).get("release", {})
    declared = {key: release.get(key) for key in RELEASE_PROFILE}
    codegen_units = declared["codegen-units"]
    if (declared["lto"] != RELEASE_PROFILE["lto"]
            or type(codegen_units) is not int
            or codegen_units not in ALLOWED_CODEGEN_UNITS):
        raise AppCheckError(f"its Cargo.toml declares the release profile {declared}; every app ships with "
                            f"lto={RELEASE_PROFILE['lto']!r} and codegen-units in {ALLOWED_CODEGEN_UNITS}")
    expected_overrides = [
        "profile.release.debug-assertions=false",
        "profile.release.overflow-checks=false",
        'profile.release.lto="thin"',
        f"profile.release.codegen-units={codegen_units}",
    ]
    with tempfile.TemporaryDirectory(prefix="seeddesk-app-recipe-") as temporary:
        recorder = Path(temporary) / "cargo"
        log = Path(temporary) / "commands.jsonl"
        atomic_file.write_text(recorder, RECORDER.format(log=os.fspath(log)))
        recorder.chmod(0o755)
        commands = _goal(root, directory, recorder, log, "test-all",
                         f"CARGO_TARGET_DIR={Path(temporary) / 'target'}")
        compiled = [arguments for arguments in commands if arguments[:1] and arguments[0] in COMPILING]
        if not compiled:
            raise AppCheckError("its Makefile's `test-all` goal compiles nothing")
        for arguments in compiled:
            if "--release" not in arguments:
                raise AppCheckError(f"its gate compiles `cargo {' '.join(arguments)}` without --release")
            if "--config" in arguments:
                # The checked-test compilation policy is the wrapper's; an
                # app's own gate neither restates nor overrides it.
                raise AppCheckError(f"its gate overrides the compilation policy: `cargo {' '.join(arguments)}`")
        if compiled[-1][0] != "build":
            raise AppCheckError("its `test-all` goal must end with the production build")
        production = compiled[-1]
        commands = _goal(root, directory, recorder, log, "production-check")
        if commands != [["check", *production[1:]]]:
            raise AppCheckError("its `production-check` goal must check exactly its production build's "
                                f"selection without linking: {commands}")
        for goal, profile in (("debug-build", "--profile=dev"), ("debug-test", "--profile=test")):
            commands = _goal(root, directory, recorder, log, goal)
            if not commands or profile not in commands[-1]:
                raise AppCheckError(f"its `{goal}` goal does not compile with {profile}")
        commands = _goal(root, directory, recorder, log, "perf-build")
        if len(commands) != 1 or commands[0][:1] != ["test"] or not all(
                option in commands[0] for option in ("--release", "--no-run", "--locked")):
            raise AppCheckError(f"its `perf-build` goal must compile its workloads once, without running "
                                f"them: {commands}")
        workload = commands[0]
        overrides = [workload[index + 1] for index, argument in enumerate(workload[:-1]) if argument == "--config"]
        if overrides != expected_overrides:
            raise AppCheckError(f"its `perf-build` goal compiles with {overrides}, not the production code "
                                f"generation {expected_overrides}")
    check_outside_a_checkout(directory)


def check(root: Path, directory: Path) -> list[str]:

    root = root.resolve()
    directory = directory.resolve()
    problems: list[str] = []
    try:
        app = app_catalog.read_app(directory)
    except app_catalog.CatalogError as error:
        return [f"its catalog entry: {error}"]
    try:
        location = app_location.app_roots(root).containing(directory)
        settings = (app_location.repository_settings(location.repository.checkout)
                    if location is not None and location.repository is not None
                    else app_location.RepositorySettings())
    except app_location.HostInputError as error:
        return [f"its asset repository: {error}"]
    notices = "its third-party notices"
    checks = [
        ("its license", lambda: license_policy.validate_app_license(directory)),
        (notices, lambda: third_party_notices.check_app_directory(root, directory)),
        ("its third-party licenses", lambda: third_party_licenses.check_app_directory(root, directory)),
        ("its recipe", lambda: check_recipe(root, directory)),
        ("its performance workloads",
         lambda: app_workloads.read(root, directory, app.identifier)),
        ("its test participation", lambda: app_test_capabilities.check_app(root, directory)),
        ("its theme literals", lambda: check_theme_ratchet(directory)),
        ("its text painting", lambda: check_text_painting(directory, app)),
    ]
    if not settings.permissive_licenses:
        checks = [(label, run) for label, run in checks
                  if label not in ("its license", "its third-party licenses")]
    for label, run in checks:
        # Every goal of the recipe checks the notices first, so with notices
        # that cannot be read it could only say that again.
        if label == "its recipe" and any(problem.startswith(f"{notices}: ") for problem in problems):
            continue
        try:
            run()
        except (AppCheckError, license_policy.LicensePolicyError, third_party_licenses.LicensePolicyError,
                OSError, ValueError, KeyError) as error:
            problems.append(f"{label}: {error}")
    return problems


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("directory", type=Path, help="the app's directory, relative to the checkout")
    parser.add_argument("--root", type=Path, default=ROOT, help="the SeedDesk checkout; default: this one")
    arguments = parser.parse_args(argv)
    root = arguments.root
    directory = arguments.directory if arguments.directory.is_absolute() else root / arguments.directory
    problems = check(root, directory)
    name = directory.name
    if problems:
        print(f"App {name} does not meet what SeedDesk requires of every app:", file=sys.stderr)
        for problem in problems:
            print(f"- {problem}", file=sys.stderr)
        return 1
    if not (directory / THEME_BASELINE).exists():
        counts = theme_ratchet.count_directory(directory)
        print(f"App {name}: no {THEME_BASELINE} yet "
              f"({counts.colours} literal colours, {counts.radii} corner radii); "
              "record a baseline when its appearance is migrated.")
    print(f"App {name} meets what SeedDesk requires of every app: its catalog entry, license, third-party "
          "notices and licenses, recipe, performance workloads and recorded theme literals.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
