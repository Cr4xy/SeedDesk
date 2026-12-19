"""Refuse compiled Desktop tests absent from both explicit execution lists.

Both Desktop test build jobs run this after compilation or cache restoration.
Discovery validates registration; it never selects or executes a test. Exact,
reasoned exemptions cover subprocess entry points and opt-in workloads.
"""

from __future__ import annotations

import argparse
from collections.abc import Callable, Mapping
import json
from pathlib import Path
import shlex
import sys
import tomllib

from desktop_tests import TestListError, parse_list


DIRECTORY = "crates/seeddesk-desktop/test-lists"
LISTS = {
    "no-default-features": f"{DIRECTORY}/normal.toml",
    "all-features": f"{DIRECTORY}/features.toml",
}
EXEMPTIONS = f"{DIRECTORY}/exemptions.toml"
Target = tuple[str, str]


def selected_packages(invocation: str) -> set[str]:
    words = shlex.split(invocation)
    return {words[index + 1] for index, word in enumerate(words[:-1])
            if word in ("-p", "--package")}


def target_package(target: Target) -> str:
    """Extracted libraries retain Cargo's default underscore target name."""
    return target[1].replace("_", "-") if target[0] == "lib" else "seeddesk-desktop"


def configuration(invocation: str) -> str:
    flags = set(shlex.split(invocation))
    selected = [name for name in LISTS if f"--{name}" in flags]
    if len(selected) != 1:
        raise TestListError("a Desktop test build must select exactly one of "
                            "--no-default-features and --all-features")
    return selected[0]


def policy(read: Callable[[str], bytes]) -> tuple[dict, dict]:
    lists = {config: parse_list(read(path).decode("utf-8"), path) for config, path in LISTS.items()}
    document = tomllib.loads(read(EXEMPTIONS).decode("utf-8"))
    entries = document.get("exception", [])
    if set(document) - {"exception"} or not isinstance(entries, list):
        raise TestListError(f"{EXEMPTIONS}: expected [[exception]] tables")
    exemptions: dict[str, dict[Target, set[str]]] = {config: {} for config in LISTS}
    for entry in entries:
        if not isinstance(entry, dict) or set(entry) != {"kind", "name", "test", "reason", "configurations"}:
            raise TestListError(f"{EXEMPTIONS}: each exception needs kind, name, test, reason and configurations")
        # Use exactly the same target and test-name grammar as registrations.
        parse_list('[[target]]\nkind = ' + json.dumps(entry["kind"]) + '\nname = ' + json.dumps(entry["name"])
                   + '\ntests = [' + json.dumps(entry["test"]) + ']', EXEMPTIONS)
        reason, configs = entry["reason"], entry["configurations"]
        if not isinstance(reason, str) or not reason.strip():
            raise TestListError(f"{EXEMPTIONS}: {entry['test']} needs a nonempty reason")
        if not isinstance(configs, list) or not configs \
                or any(not isinstance(config, str) or config not in LISTS for config in configs) \
                or len(set(configs)) != len(configs):
            raise TestListError(f"{EXEMPTIONS}: {entry['test']} needs distinct supported configurations")
        target = (entry["kind"], entry["name"])
        registered = {test for targets in lists.values() for item in targets
                      if (item["kind"], item["name"]) == target for test in item["tests"]}
        if entry["test"] in registered:
            raise TestListError(f"{EXEMPTIONS}: {entry['test']} is both registered and exempt in "
                                f"{target[0]}:{target[1]}")
        for config in configs:
            names = exemptions[config].setdefault(target, set())
            if entry["test"] in names:
                raise TestListError(f"{EXEMPTIONS}: duplicate exception {entry['test']} under --{config}")
            names.add(entry["test"])
    return lists, exemptions


def inventory_problems(lists: dict, exemptions: dict, config: str,
                       available: Mapping[Target, set[str]]) -> list[str]:

    problems = []
    for item in lists[config]:
        target = (item["kind"], item["name"])
        if target not in available:
            problems.append(f"{LISTS[config]}: no compiled target {target[0]}:{target[1]} under --{config}")
        elif missing := set(item["tests"]) - available[target]:
            problems.append(f"{LISTS[config]}: {target[0]}:{target[1]} registers absent tests under --{config}:\n"
                            + "\n".join(f"  {test}" for test in sorted(missing)))
    for target, names in exemptions[config].items():
        if missing := names - available.get(target, set()):
            problems.append(f"{EXEMPTIONS}: stale exceptions for {target[0]}:{target[1]} under --{config}:\n"
                            + "\n".join(f"  {test}" for test in sorted(missing)))
    for target, names in sorted(available.items()):
        registered = {test for targets in lists.values() for item in targets
                      if (item["kind"], item["name"]) == target for test in item["tests"]}
        if missing := names - registered - exemptions[config].get(target, set()):
            problems.append(f"Desktop {target[0]}:{target[1]} under --{config} has unregistered tests:\n"
                            + "\n".join(f"  {test}" for test in sorted(missing))
                            + f"\nRegister each test in {LISTS['no-default-features']} or "
                            + f"{LISTS['all-features']}; intentional helpers and opt-in workloads need "
                            + f"an exact exception with a reason in {EXEMPTIONS}.")
    return problems


def check_record(root: Path, document: dict) -> None:
    from test_job_rust import Executable, RustJobError, listed_tests, test_environment

    selected = set().union(*(selected_packages(invocation) for invocation in document["invocations"]))
    entries = [entry for entry in document["executables"] if entry["package"] in selected]
    if not entries:
        raise RustJobError("Desktop test registration: the record holds no Desktop test executable")
    try:
        lists, exemptions = policy(lambda path: (root / path).read_bytes())
        # One global exact policy follows source ownership. Each build record
        # checks only the packages it explicitly compiles, including a missing
        # target for a selected package rather than silently dropping that row.
        lists = {config: [item for item in targets
                          if target_package((item["kind"], item["name"])) in selected]
                 for config, targets in lists.items()}
        exemptions = {config: {target: names for target, names in targets.items()
                               if target_package(target) in selected}
                      for config, targets in exemptions.items()}
        inventories: dict[str, dict[Target, set[str]]] = {}
        for entry in entries:
            config = configuration(document["invocations"][entry["invocation"]])
            executable = Executable(entry["package"], Path(entry["manifest_path"]), entry["kind"],
                                    entry["name"], Path(entry["executable"]))
            names = listed_tests(executable, test_environment(root, document, executable, "registration"))
            inventories.setdefault(config, {}).setdefault((entry["kind"], entry["name"]), set()).update(names)
        problems = [problem for config, available in inventories.items()
                    for problem in inventory_problems(lists, exemptions, config, available)]
        if problems:
            raise TestListError("\n".join(problems))
    except (OSError, ValueError) as error:
        raise RustJobError(f"Desktop test registration: {error}") from error
    for config, available in inventories.items():
        print(f"Desktop --{config}: registration checked for "
              f"{sum(len(names) for names in available.values())} tests in {len(available)} targets.", flush=True)


def main(argv: list[str] | None = None) -> int:
    from test_job_rust import RustJobError, read_record

    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", type=Path, default=Path(__file__).resolve().parents[1])
    parser.add_argument("--record", required=True)
    arguments = parser.parse_args(argv)
    try:
        check_record(arguments.root, read_record(arguments.root, arguments.record))
    except RustJobError as error:
        print(str(error), file=sys.stderr)
        return 2
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
