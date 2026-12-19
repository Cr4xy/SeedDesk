"""Resolve app-owned test capability declarations from job-model trees or explicit runner
sources/manifests, never from host repository configuration.
"""
from __future__ import annotations

import json
import os
from pathlib import Path, PurePosixPath
import re
import shlex
import tomllib

import host_requirements
import test_capabilities as caps
from capability_source_check import owned_source
from test_job_model import Tree

CAPABILITIES = "test-capabilities.json"
EXCLUSIONS = "test-exclusions.json"


class AppTree(Tree):
    def __init__(self, contents):
        self.contents = contents

    def files(self):
        return dict.fromkeys(self.contents)

    def read_many(self, paths):
        return {path: self.contents[path] for path in paths}


def directory_tree(directory):
    contents = {}
    for parent, directories, files in os.walk(directory):
        directories[:] = sorted(name for name in directories
                                 if name not in {".git", "target", "third-party", "__pycache__"}
                                 and not (Path(parent) / name).is_symlink())
        for name in sorted(files):
            path = Path(parent) / name
            if (name.endswith((".rs", ".py")) or name in {"Cargo.toml", "seeddesk-app.toml", CAPABILITIES, EXCLUSIONS}) and path.is_file() and not path.is_symlink():
                contents[path.relative_to(directory).as_posix()] = path.read_bytes()
    return AppTree(contents)


def app_policy(data, shared):
    document = json.loads(data)
    caps.require(isinstance(document, dict) and set(document) in
                 ({"schema", "skips"}, {"schema", "skips", "probes"}),
                 "app test-capabilities.json needs schema, skips and optional probes; vocabulary is shared")
    policy = caps.parse(json.dumps({**document, "capabilities": shared.vocabulary}))
    caps.require(all(entry["runner"] != "vm" for entry in policy.skips),
                 "an app declares Python or Rust tests, never SeedDesk VM cases")
    for name, definition in policy.probes.items():
        caps.require(name not in shared.probes or definition == shared.probes[name],
                     f"app probe {name} contradicts the shared capability probe")
    return policy


def scope_policy(tree, shared):
    policy = app_policy(tree.read(CAPABILITIES), shared) if CAPABILITIES in tree.files() else caps.Policy(shared.vocabulary, ())
    packages = {tomllib.loads(data.decode()).get("package", {}).get("name")
                for path, data in tree.read_many(path for path in tree.files() if path.endswith("Cargo.toml")
                                                and owned_source(path)).items()}
    for entry in policy.skips:
        caps.require(entry["runner"] != "rust" or entry["package"] in packages,
                     "app skip names a Rust package outside its own app")
        if entry["runner"] == "python":
            suffix = entry["module"].replace(".", "/") + ".py"
            paths = [path for path in tree.files() if path == suffix or path.endswith("/" + suffix)]
            import check_identity
            caps.require(paths and any(check_identity.harness_checks(path, tree.read(path).decode()) for path in paths),
                         f"app skip names no Python tests in module {entry['module']}")
    caps.validate_selectors(policy, tree)
    return policy


def root_policy(tree, policy):
    """Root selectors leave with the built-in app a repository replaces."""
    import app_location
    packages = set()
    for directory in app_location.app_directories(tree.files()).values():
        if directory.startswith("app-repositories/") or directory + "/" + CAPABILITIES in tree.files():
            path = directory + "/Cargo.toml"
            if path in tree.files():
                packages.add(tomllib.loads(tree.read(path).decode()).get("package", {}).get("name"))
    return caps.Policy(policy.vocabulary, tuple(entry for entry in policy.skips if entry.get("package") not in packages),
                       policy.probes, policy.providers)


def tree_policy(tree, policy=None):
    """Compose capability declarations from `tree`, retaining each Python owner via `_app_directory`
    (internal key-planning metadata, not an accepted declaration field); Rust identities already
    belong to one app in the job model.
    """
    import app_location
    shared = caps.parse(tree.read(caps.POLICY_FILE)) if policy is None else policy
    entries, probes = list(root_policy(tree, shared).skips), dict(shared.probes)
    files = tree.files()
    for directory in app_location.app_directories(files).values():
        prefix = directory + "/"
        contents = {path[len(prefix):]: data for path, data in tree.read_many(
            path for path in files if path.startswith(prefix) and owned_source(path[len(prefix):])).items()}
        app = AppTree(contents)
        declared = scope_policy(app, shared)
        packages = {tomllib.loads(data.decode()).get("package", {}).get("name")
                    for path, data in contents.items() if path.endswith("Cargo.toml")}
        if directory.startswith("app-repositories/") or CAPABILITIES in contents:
            entries = [entry for entry in entries if entry.get("package") not in packages]
        entries.extend({**entry, "_app_directory": directory} if entry["runner"] == "python" else entry
                       for entry in declared.skips)
        for name, definition in declared.probes.items():
            caps.require(name not in probes or probes[name] == definition,
                         f"apps disagree about probe {name}")
            probes[name] = definition
    return caps.Policy(shared.vocabulary, tuple(entries), probes, shared.providers)


def runtime_policy(root, directory=None):
    """Use the app containing a runner's source; never consult host config."""
    root = Path(root).resolve()
    shared = caps.load(root)
    if directory is None:
        return shared
    directory = Path(directory).resolve()
    owner = next((parent for parent in (directory, *directory.parents)
                  if (parent / "seeddesk-app.toml").is_file()), None)
    if owner is None:
        return shared
    check_app(root, owner)
    tree = directory_tree(owner)
    declared = scope_policy(tree, shared)
    # A built-in app with no local declaration retains the central inventory.
    if CAPABILITIES not in tree.files() and owner.parent == root / "apps":
        return shared
    return caps.Policy(shared.vocabulary, declared.skips, {**shared.probes, **declared.probes}, shared.providers)


def check_app(root, directory):
    _check_app_tree(root, directory, directory_tree(directory))


def _check_app_tree(root, directory, tree):
    shared = caps.load(root)
    declared = scope_policy(tree, shared)
    distributions = set()
    requirements = Path(root) / "config/host-requirements.json"
    if requirements.is_file():
        document = json.loads(requirements.read_bytes())
        for profile in document.get("profiles", ()):
            distributions.update((profile["id"], *host_requirements.release_ids(profile)))
            distributions.update(rule["id"] for rule in host_requirements.distribution_rules(profile))
    for entry in declared.skips:
        caps.require(not set(re.findall(r"[a-z0-9.-]+", json.dumps(entry).lower())) & distributions,
                     "app skip names a distribution instead of a capability")
    inventory = {"schema": 1, "rust_ignored": [], "rust_helpers": []}
    if EXCLUSIONS in tree.files():
        inventory = json.loads(tree.read(EXCLUSIONS))
    elif directory.parent == Path(root) / "apps" and (Path(root) / caps.EXCLUSIONS_FILE).is_file():
        central = json.loads((Path(root) / caps.EXCLUSIONS_FILE).read_bytes())
        prefix = "apps/" + directory.name + "/"
        for key in ("rust_ignored", "rust_helpers"):
            inventory[key] = [{**entry, "path": entry["path"][len(prefix):]}
                              for entry in central.get(key, ()) if entry["path"].startswith(prefix)]
    caps.require(isinstance(inventory, dict) and set(inventory) in
                 ({"schema", "rust_ignored"}, {"schema", "rust_ignored", "rust_helpers"})
                 and type(inventory["schema"]) is int and inventory["schema"] == 1,
                 "app test-exclusions.json needs schema 1 and rust_ignored")
    helpers = {}
    for key in ("rust_ignored", "rust_helpers"):
        entries = inventory.get(key, [])
        caps.require(isinstance(entries, list), f"{key} must be an array")
        seen = set()
        for entry in entries:
            caps.require(isinstance(entry, dict) and set(entry) == {"path", "function", "reason"}
                         and all(caps.nonempty(value) for value in entry.values()), "invalid app participation entry")
            path = PurePosixPath(entry["path"])
            caps.require(not path.is_absolute() and ".." not in path.parts and entry["path"] in tree.files(),
                         "app participation entry must name its own source")
            caps.require((entry["path"], entry["function"]) not in seen, "duplicate app participation entry")
            seen.add((entry["path"], entry["function"]))
            caps.require(caps.exclusion_reason(entry["reason"]), "app exclusion needs a participation contract")
            caps.require(not set(re.findall(r"[a-z0-9.-]+", entry["reason"].lower())) & (shared.vocabulary.keys() | distributions),
                         "participation exclusion names a distribution or capability")
            if key == "rust_helpers":
                caps.require(entry["reason"].startswith("parent-launched helper"), "helper needs its parent-launched contract")
                import check_identity
                masked, _ = check_identity.mask_rust(tree.read(entry["path"]).decode())
                caps.require(re.search(r"\bfn\s+" + re.escape(entry["function"]) + r"\b", masked),
                             "helper exemption names no function")
            if key == "rust_helpers" or re.search(r"parent|owned.*(?:entry|namespace)|subprocess.*entry", entry["reason"], re.I):
                helpers.setdefault(entry["path"], []).append(entry["function"])
    actual = caps.rust_exclusions(tree.read_many(path for path in tree.files() if path.endswith(".rs") and owned_source(path)))
    caps.require(inventory["rust_ignored"] == actual,
                 "app Rust #[ignore] entries differ from test-exclusions.json; "
                 "give each ignored test an explicit participation reason, then create or update "
                 "test-exclusions.json with " + shlex.join([
                     "python3", os.fspath(Path(root) / "scripts/asset_repository.py"), "declare-tests", os.fspath(directory)]))
    for path, data in tree.read_many(path for path in tree.files() if owned_source(path) and path.endswith((".py", ".rs"))).items():
        findings = caps.source_findings(path, data, parent_helpers=helpers.get(path, ()))
        caps.require(not findings, f"{path}: " + "; ".join(findings))
