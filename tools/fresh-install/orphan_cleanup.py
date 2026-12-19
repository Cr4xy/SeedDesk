#!/usr/bin/env python3
"""Review disposable guest dependencies without removing any package."""

import argparse
import gzip
import json
import os
import subprocess

from footprint_collect import orphan_names, parse_pacman_packages


class PacmanOrphanBackend:
    def inventory(self, environment):
        return parse_pacman_packages(subprocess.run(
            ["pacman", "--color", "never", "-Q"], env=environment,
            capture_output=True, text=True, timeout=300, check=True).stdout)

    def orphans(self, packages, environment, *, optional=False):
        # A second -t includes optional dependencies (pacman(8), Query Options).
        query = subprocess.run(["pacman", "--color", "never", "-Qdttq" if optional else "-Qdtq"], env=environment,
                               capture_output=True, text=True, timeout=300)
        return orphan_names(query.stdout, packages, query.returncode, query.stderr)

    def dependencies(self, packages, environment):
        query = subprocess.run(["pacman", "--color", "never", "-Qqd"], env=environment,
                               capture_output=True, text=True, timeout=300)
        return orphan_names(query.stdout, packages, query.returncode, query.stderr)

    def can_remove(self, name, environment):
        # pacman (7.1.0.r9.g54d9411 remove.c) checks dependencies before `--print`, so a second
        # provider can make a package removable even when `-Qdtt` still lists it; `checkargs_remove`
        # (pacman.c) forbids `--nosave`/`-n` with `--print`/`--print-format`.
        query = subprocess.run(["pacman", "--color", "never", "-R", "--print", "--print-format", "%n",
                                "--noconfirm", "--", name], env=environment,
                               capture_output=True, text=True, timeout=300)
        if query.returncode == 0:
            if query.stdout.splitlines() != [name] or query.stderr.strip():
                raise ValueError("native dependency review did not select exactly the named target")
            return True
        if (query.returncode == 1
                and query.stderr == "error: failed to prepare transaction (could not satisfy dependencies)\n"
                and all(line.startswith(":: removing " + name + " breaks dependency ")
                        for line in query.stdout.splitlines())
                and query.stdout.strip()):
            print(f"Keeping required guest dependency: {name}", flush=True)
            return False
        raise RuntimeError("native dependency review failed: " + query.stderr.strip())


# APT simulation remains in its guest profile. This helper only reviews
# packages; product uninstall is responsible for its own dependency cleanup.
BACKENDS = {"pacman": PacmanOrphanBackend()}


def package_backend(baseline):
    name = baseline.get("coverage", {}).get("package_backend", "dpkg")
    try:
        backend = BACKENDS[name]
    except KeyError:
        raise ValueError(f"unsupported orphan-cleanup package backend: {name!r}") from None
    if not baseline.get("complete") or baseline.get("errors"):
        raise ValueError("orphan cleanup requires a complete package baseline")
    return backend


def removable_orphans(names: list[str], packages: dict, baseline: dict, installed: dict,
                      strict_names: list[str]) -> list[str]:
    package_backend(baseline)
    package_backend(installed)
    if baseline.get("coverage") != installed.get("coverage") or baseline.get("guest_profile") != installed.get("guest_profile"):
        raise ValueError("orphan snapshots use different collection policies")
    if baseline.get("label") != "before-dependencies" or installed.get("label") != "after-probe-prerequisites":
        raise ValueError("orphan cleanup requires the before/after installation snapshots")
    candidates = baseline["autoremove_candidates"].get("packages", {})
    allowed = []
    for name in names:
        if name.startswith("seeddesk-"):
            raise ValueError("a SeedDesk package remains after uninstall")
        if name in baseline["packages"]:
            if name not in candidates or name not in strict_names:
                continue  # Keep stock packages that newly became optional/unrequired.
            if packages[name] != candidates[name]:
                raise ValueError("a baseline orphan changed since it was recorded")
        elif (installed["packages"].get(name) != packages[name]
              or installed.get("pacman_dependencies", {}).get(name) is not True
              or name in installed.get("pacman_explicit", {})):
            continue  # No proof this installation added this exact dependency.
        allowed.append(name)
    return sorted(allowed)


def review(backend, baseline, installed, environment):
    packages = backend.inventory(environment)
    strict = backend.orphans(packages, environment)
    names = backend.orphans(packages, environment, optional=True)
    candidates = removable_orphans(sorted(set(names) | set(backend.dependencies(packages, environment))),
                                   packages, baseline, installed, strict)
    # Proposals are independent, never a promise they can be removed together:
    # two providers may each satisfy the other's users. Nothing is committed.
    targets = [name for name in candidates if backend.can_remove(name, environment)]
    print("Native package review only; no packages removed. Independently removable: "
          + (" ".join(targets) if targets else "none"), flush=True)
    return 0


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--baseline", required=True)
    parser.add_argument("--installed", required=True)
    args = parser.parse_args()
    if os.geteuid() != 0:
        parser.error("requires root in the disposable guest")
    with gzip.open(args.baseline, "rt") as file:
        baseline = json.load(file)
    with gzip.open(args.installed, "rt") as file:
        installed = json.load(file)
    backend = package_backend(baseline)
    environment = {**os.environ, "LC_ALL": "C", "LANG": "C"}
    return review(backend, baseline, installed, environment)


if __name__ == "__main__":
    raise SystemExit(main())
