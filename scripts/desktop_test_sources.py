"""Pre-compile tree-check counterpart to authoritative desktop_test_registration.py: scans Rust
sources in seconds to catch unregistered or stale tests early. Configuration-agnostic (accepts any
list or exemption match) and defers macro-generated tests to the compiled check.
"""

from __future__ import annotations

from collections.abc import Callable, Iterable, Mapping
import json
import posixpath

import check_identity
from desktop_test_registration import DIRECTORY, EXEMPTIONS, LISTS, policy
from desktop_tests import TestListError

FAMILY = "crates/seeddesk-desktop/family.json"
Target = tuple[str, str]
Read = Callable[[str], bytes | None]
REMEDY = (f"Register each test in {LISTS['no-default-features']} or {LISTS['all-features']}; intentional "
          f"helpers and opt-in workloads need an exact exception with a reason in {EXEMPTIONS}.")
SOURCE_WORDS = ("read from the sources before compiling (scripts/desktop_test_sources.py); "
                "the Desktop test build jobs would refuse the same")


def family_packages(read: Read) -> tuple[str, ...]:

    data = read(FAMILY)
    if data is None:
        return ()
    packages = json.loads(data.decode("utf-8")).get("packages")
    if not isinstance(packages, dict):
        raise ValueError(f"{FAMILY}: expected a packages table")
    return tuple(packages)


def watched(path: str, directories: Iterable[str]) -> bool:

    return (path == FAMILY or path.startswith(f"{DIRECTORY}/")
            or any(path.startswith(f"{directory}/") for directory in directories))


def declared_tests(targets: Mapping[Target, str], files: Iterable[str],
                   read: Read) -> dict[Target, dict[str, str]]:
    """Maps each Desktop test target's root file to declared libtest names and their declaring
    files; masks each source file once even when multiple targets reach it.
    """

    present = set(files)
    texts: dict[str, str | None] = {}
    masks: dict[str, str] = {}
    declarations: dict[str, list] = {}

    def text(path: str) -> str | None:
        if path not in texts:
            data = read(path) if path in present else None
            texts[path] = None if data is None else data.decode("utf-8")
            if texts[path] is not None:
                masks[path] = check_identity.mask_rust(texts[path])[0]
                declarations[path] = check_identity.rust_declarations(texts[path], masks[path])
        return texts[path]

    found: dict[Target, dict[str, str]] = {}
    for target, root in targets.items():
        tests = found.setdefault(target, {})
        for path, modules in check_identity.rust_module_paths((root,), text, declarations=declarations).items():
            source = text(path)
            if source is None:
                continue
            for module in modules:
                for name in check_identity.rust_test_names(path, source, module=module, masked=masks[path]):
                    tests.setdefault(name, path)
    return found


def registration_problems(declared: Mapping[Target, Mapping[str, str]],
                          read: Read) -> list[tuple[str, str]]:
    """Returns (path, problem) mismatches: undeclared registrations/exemptions are reported at the
    file naming them, and unregistered declared tests at the list they would join.
    """

    try:
        lists, exemptions = policy(lambda path: read(path) or b"")
    except (TestListError, ValueError) as error:
        # The authoritative check refuses the same; say it here, before any build.
        return [(DIRECTORY, f"Desktop test lists cannot be read: {error}")]
    # Each list's registrations, by target: a test may deliberately stand in both.
    registered: dict[Target, dict[str, set[str]]] = {}
    for config, targets in lists.items():
        for item in targets:
            registered.setdefault((item["kind"], item["name"]), {})[LISTS[config]] = set(item["tests"])
    exempt: dict[Target, set[str]] = {}
    for targets in exemptions.values():
        for target, names in targets.items():
            exempt.setdefault(target, set()).update(names)

    problems: list[tuple[str, str]] = []
    for target, tests in sorted(declared.items()):
        listed = set().union(*registered.get(target, {}).values())
        if missing := sorted(set(tests) - listed - exempt.get(target, set())):
            problems.append((LISTS["no-default-features"], (
                f"Desktop {target[0]}:{target[1]} declares tests that no list registers, {SOURCE_WORDS}:\n"
                + "\n".join(f"      {test}  ({tests[test]})" for test in missing)
                + f"\n    {REMEDY}")))
    for target, by_list in sorted(registered.items()):
        for path, names in sorted(by_list.items()):
            if target not in declared:
                problems.append((path, (
                    f"{path}: registers tests for {target[0]}:{target[1]}, which no Desktop package declares "
                    f"as a test target, {SOURCE_WORDS}; remove its [[target]] table")))
            elif absent := sorted(names - set(declared[target])):
                problems.append((path, (
                    f"{path}: {target[0]}:{target[1]} registers tests its sources do not declare, "
                    f"{SOURCE_WORDS}:\n" + "\n".join(f"      {test}" for test in absent)
                    + "\n    Remove each line, or rename it to the test's new name.")))
    for target, names in sorted(exempt.items()):
        if stale := sorted(names - set(declared.get(target, {}))):
            problems.append((EXEMPTIONS, (
                f"{EXEMPTIONS}: exceptions for {target[0]}:{target[1]} name tests its sources do not declare, "
                f"{SOURCE_WORDS}:\n" + "\n".join(f"      {test}" for test in stale)
                + "\n    Remove each [[exception]], or rename it to the test's new name.")))
    return problems


def test_targets(manifests: Mapping[str, str], files: Mapping[str, object] | Iterable[str],
                 read: Read) -> dict[Target, str]:
    """Maps each Desktop family package's test-enabled Cargo target to its root file from manifests;
    intentionally leaves missing members or unreadable manifests to the checks that own them.
    """

    import tomllib

    from test_job_coverage import RustPackage, rust_test_targets

    present = files if isinstance(files, Mapping) else dict.fromkeys(files)
    targets: dict[Target, str] = {}
    for package in family_packages(read):
        manifest = manifests.get(package)
        data = None if manifest is None else read(manifest)
        if data is None:
            continue
        try:
            document = tomllib.loads(data.decode("utf-8"))
        except (UnicodeDecodeError, tomllib.TOMLDecodeError):
            continue
        for target in rust_test_targets(RustPackage(package, manifest, "root"), document, present):
            targets[(target.kind, target.name)] = target.path
    return targets


def tree_problems(manifests: Mapping[str, str], files: Mapping[str, object] | Iterable[str],
                  read: Read) -> list[tuple[str, str]]:

    try:
        targets = test_targets(manifests, files, read)
    except (ValueError, UnicodeDecodeError) as error:
        return [(FAMILY, f"{FAMILY} cannot be read: {error}")]
    return registration_problems(declared_tests(targets, files, read), read)


def directories(manifests: Mapping[str, str], read: Read) -> tuple[str, ...]:

    try:
        packages = family_packages(read)
    except (ValueError, UnicodeDecodeError):
        return ()
    return tuple(posixpath.dirname(manifests[package]) for package in packages if package in manifests)
