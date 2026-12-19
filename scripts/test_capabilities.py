#!/usr/bin/env python3
"""Omitted capabilities are assumed available—absence must be explicit (`{available: false,
reason}`), never inferred from a failed probe—while missing packages and broken recipes remain
failures.
"""
from __future__ import annotations

# fixture-dependency: config/test-capabilities.json
# fixture-dependency: config/test-exclusions.json
# fixture-dependency: crates/seeddesk-host-paths/src/package_paths.rs

import ast
from contextvars import ContextVar
from dataclasses import dataclass, field
import json
import hashlib
import hmac
import os
import subprocess
import tempfile
import shlex
import fnmatch
from contextlib import contextmanager
from pathlib import Path
import re
import sys
import tomllib
from collections.abc import Mapping

POLICY_FILE = "config/test-capabilities.json"
EXCLUSIONS_FILE = "config/test-exclusions.json"
ROOT = Path(__file__).resolve().parents[1]
ID = re.compile(r"[a-z][a-z0-9]*(?:-[a-z0-9]+)*\Z")
MODULE = re.compile(r"[A-Za-z_][A-Za-z0-9_]*(?:\.[A-Za-z_][A-Za-z0-9_]*)*\Z")
TEST = re.compile(r"[A-Za-z_][A-Za-z0-9_]*(?:::[A-Za-z_][A-Za-z0-9_]*)*\Z")
REPORT_PREFIX = "Capability skip: "
AUTH_PREFIX = "Capability receipt: "
REPORT_KEY_ENV = "SEEDDESK_CAPABILITY_REPORT_KEY"
CONTEXT_ENV = "SEEDDESK_TEST_CAPABILITY_CONTEXT"
HOST_CONDITION_ENV = "SEEDDESK_TEST_JOB_HOST_CONDITION"
_report_key = None


class CapabilityError(ValueError):
    """A declaration cannot safely select or report tests."""


class CapabilityHostUnavailable(RuntimeError):
    """A selected test needs installed support that the host cannot use."""


def require(condition, message):
    if not condition:
        raise CapabilityError(message)


def nonempty(value):
    return isinstance(value, str) and bool(value.strip()) and "\n" not in value


@dataclass(frozen=True)
class Policy:
    vocabulary: dict[str, str]
    skips: tuple[dict, ...]
    probes: dict[str, dict] = field(default_factory=dict)
    # Maps each probed capability to a user-facing name and either per-family packages (installed on
    # gate runner servers) or why no package provides it.
    providers: dict[str, dict] = field(default_factory=dict)

    def absent(self, capabilities: Mapping) -> dict[str, str]:
        require(isinstance(capabilities, Mapping), "capabilities must be an object")
        absent = {}
        for name, state in capabilities.items():
            require(name in self.vocabulary, f"unknown capability {name!r}")
            if isinstance(state, Mapping) and set(state) == {'broken'}:
                require(nonempty(state['broken']), f"broken capability {name!r} needs a reason")
                continue
            require(isinstance(state, Mapping) and type(state.get("available")) is bool,
                    f"capability {name!r} needs boolean available")
            fields = {"available"} if state["available"] else {"available", "reason"}
            require(set(state) == fields, f"capability {name!r} has wrong fields")
            if not state["available"]:
                require(nonempty(state["reason"]), f"absent capability {name!r} needs a reason")
                absent[name] = state["reason"]
        return absent

    def requires(self, runner: str, capabilities: Mapping, **selector) -> dict | None:
        absent = self.absent(capabilities)
        for entry in self.skips:
            if (entry["runner"] == runner
                    and {k: v for k, v in entry.items() if k not in {"runner", "capability", "reason", "_app_directory"}} == selector):
                capability = entry["capability"]
                if 'broken' in capabilities.get(capability, {}):
                    raise CapabilityHostUnavailable(f"capability {capability} is broken: {capabilities[capability]['broken']}")
                if capability in absent:
                    return {"capability": capability, "reason": absent[capability],
                            "requires": entry["reason"]}
        return None

    def decision(self, runner: str, capabilities: Mapping, **selector):
        return self.requires(runner, capabilities, **selector)


def parse(data: bytes | str) -> Policy:
    try:
        document = json.loads(data)
    except (ValueError, UnicodeError) as error:
        raise CapabilityError(f"{POLICY_FILE}: {error}") from error
    require(isinstance(document, dict) and {"schema", "capabilities", "skips"} <= set(document)
            <= {"schema", "capabilities", "skips", "probes", "providers"}
            and type(document["schema"]) is int and document["schema"] == 1,
            f"{POLICY_FILE} needs schema 1, capabilities and skips only")
    vocabulary = document["capabilities"]
    require(isinstance(vocabulary, dict), "capabilities vocabulary must be an object")
    for name, meaning in vocabulary.items():
        require(isinstance(name, str) and ID.fullmatch(name) and nonempty(meaning),
                "each capability needs a neutral id and its meaning")
    probes = document.get("probes", {})
    require(isinstance(probes, dict), "capability probes must be an object")
    for name, probe in probes.items():
        require(name in vocabulary and isinstance(probe, dict), "probe needs a known capability")
        import test_capability_probes
        try:
            test_capability_probes.validate(probe)
        except ValueError as error:
            raise CapabilityError(str(error)) from error
    providers = document.get("providers", {})
    require(isinstance(providers, dict), "capability providers must be an object")
    for name, provider in providers.items():
        require(name in probes and isinstance(provider, dict) and nonempty(provider.get("name"))
                and set(provider) in ({"name", "packages"}, {"name", "none"}),
                "a provider names a probed capability, its plain name, and its packages or why none provides it")
        if "none" in provider:
            require(nonempty(provider["none"]), "a capability no package provides must say why")
        else:
            packages = provider["packages"]
            require(isinstance(packages, dict) and packages and all(
                isinstance(family, str) and ID.fullmatch(family) and isinstance(names, list) and names
                and all(isinstance(package, str) and package.strip() == package and package for package in names)
                and len(set(names)) == len(names) for family, names in packages.items()),
                "provider packages map each host profile family to its package names")
    entries = document["skips"]
    require(isinstance(entries, list), "skips must be an array")
    seen = set()
    selectors = {"python": {"module"}, "rust": {"package", "target", "test"}, "vm": {"mode", "case"}}
    for entry in entries:
        require(isinstance(entry, dict) and isinstance(entry.get("runner"), str)
                and entry["runner"] in selectors, "skip needs a known runner")
        runner = entry["runner"]
        fields = selectors[runner] | ({"check"} if runner == "vm" and "check" in entry else set())
        require(set(entry) == fields | {"runner", "capability", "reason"},
                "skip has wrong fields; distribution selectors are forbidden")
        require(isinstance(entry["capability"], str) and entry["capability"] in vocabulary and nonempty(entry["reason"]),
                "skip needs a known capability and a reason why the test needs it")
        if runner == "python":
            require(isinstance(entry["module"], str) and MODULE.fullmatch(entry["module"]), "invalid Python module")
        elif runner == "rust":
            require(isinstance(entry["package"], str) and ID.fullmatch(entry["package"]), "invalid Rust package")
            require(isinstance(entry["target"], str) and
                    re.fullmatch(r"(?:lib|bin|test|example|bench):[A-Za-z0-9_-]+", entry["target"]), "invalid Rust target")
            require(isinstance(entry["test"], str) and TEST.fullmatch(entry["test"]), "invalid exact Rust test")
        else:
            require(isinstance(entry["mode"], str) and entry["mode"] in {"vkms", "full", "desktop", "mutator"},
                    "invalid VM mode")
            require(isinstance(entry["case"], str) and ID.fullmatch(entry["case"]), "invalid VM case")
        if "check" in entry:
            require(isinstance(entry["check"], str) and ID.fullmatch(entry["check"]), "invalid VM check")
        key = (runner, *(entry[k] for k in sorted(fields)), entry["capability"])
        require(key not in seen, "duplicate capability skip")
        seen.add(key)
    return Policy(vocabulary, tuple(entries), probes, providers)


def provider_problems(policy, profiles):
    """Every probe has a provider; packaged providers name valid packages
    for every profile family, except where that family declares the
    capability unavailable, and name no family that does not exist."""
    import host_requirements
    for name in policy.probes:
        require(name in policy.providers, f"probed capability {name} needs a provider: its packages or why none provides it")
    families = {}
    for requirements, _rules in profiles.values():
        families.setdefault(requirements.family or requirements.profile_id, requirements)
    for name, provider in policy.providers.items():
        if "none" in provider:
            continue
        require(set(provider["packages"]) <= set(families), f"provider of {name} names an unknown host profile family")
        for family, requirements in families.items():
            declared = requirements.capabilities.get(name, {})
            if declared.get("available") is False:
                require(family not in provider["packages"], f"provider of {name} lists packages for {family}, which declares it unavailable")
                continue
            names = provider["packages"].get(family)
            require(names is not None, f"provider of {name} lists no packages for {family}")
            backend = host_requirements.BACKENDS[requirements.backend]
            require(all(backend.valid_name(package) for package in names), f"provider of {name} names an invalid {family} package")


def load(root: Path = ROOT) -> Policy:
    # Historical and minimal fixture trees predate this policy. They have no
    # capability skips; once present, the declaration must be valid.
    path = root / POLICY_FILE
    return parse(path.read_bytes()) if path.is_file() else Policy({}, ())


def host_capabilities(root: Path = ROOT, *, os_release: Path | None = None, needed=None, policy=None) -> dict:
    import host_requirements

    policy = load(root) if policy is None else policy
    if not (root / host_requirements.REQUIREMENTS_FILE).is_file():
        return probed_capabilities(policy, {}, needed=needed)
    options = {} if os_release is None else {"os_release": os_release}
    declared = host_requirements.load(root, **options).capabilities
    return probed_capabilities(policy, declared, needed=needed)


def initialize_reports():
    """Avoid accidental inheritance; Python tests still share this interpreter."""
    global _report_key
    key = os.environ.pop(REPORT_KEY_ENV, None)
    if key is not None:
        require(re.fullmatch(r"[0-9a-f]{64}", key) is not None, "invalid capability report signing key")
        _report_key = bytes.fromhex(key)


def consume_runner_context():
    """Read the job handoff once, before importing or launching any test."""
    handed = os.environ.pop(CONTEXT_ENV, None)
    condition = os.environ.pop(HOST_CONDITION_ENV, None)
    return (None if handed is None else states_from_context(json.loads(handed))), condition


#: Set in the gate runner service and its probes: they observe this machine
#: themselves, and must never ask the service, which is themselves.
LOCAL_PROBES_ENV = "SEEDDESK_CAPABILITY_PROBES_LOCAL"


def probe_state(declaration):
    import test_capability_probes
    return test_capability_probes.read_subprocess(declaration)


class CachedProbes:
    """One isolated observation per definition per gate, shared by both trees."""
    def __init__(self, read=probe_state):
        self.read = read
        self.results = {}

    def __call__(self, declaration):
        key = json.dumps(declaration, sort_keys=True)
        if key not in self.results:
            try:
                self.results[key] = self.read(declaration)
            except Exception as error:
                from test_capability_probes import broken
                self.results[key] = broken(error)
        return self.results[key]


def probed_capabilities(policy, declared, *, probe=probe_state, needed=None):
    states = dict(declared)
    policy.absent(states)
    needed = {entry["capability"] for entry in policy.skips} if needed is None else set(needed)
    for name, definition in policy.probes.items():
        if name in needed and states.get(name, {}).get("available", True):
            try:
                states[name] = probe(definition)
                policy.absent({name: states[name]})
            except Exception as error:
                from test_capability_probes import broken
                states[name] = broken(error)
    policy.absent(states)
    return states


def states_from_context(context):
    return {**{name: {'available': False, 'reason': reason}
               for name, reason in context.get('host_absent', {}).items()},
            **{name: {'broken': reason} for name, reason in context.get('host_broken', {}).items()}}


def host_condition(document):
    context = document.get('test_capabilities', {})
    broken = context.get('host_broken', {})
    if broken:
        return '; '.join(f"capability {name} is broken: {reason}" for name, reason in sorted(broken.items()))
    image = document.get('vm_image')
    if isinstance(image, dict) and 'guest_unavailable' in image:
        return 'guest unavailable: ' + image['guest_unavailable']
    return None


def inconsistent_skips(document, records):
    context = document.get('test_capabilities', {})
    for record in records:
        absent = set(context.get('guest_absent' if record['test'].startswith('vm:') else 'host_absent', {}))
        if record['capability'] not in absent:
            return (f"recorded skip of {record['test']} names capability {record['capability']}, "
                    "but this job's key does not list it as absent; no pass or proof is recorded")
    return None


def report(identity: str, decision: dict, observer=None, *, name: str | None = None) -> dict:
    record = {"test": identity, **decision}
    payload = json.dumps(record, sort_keys=True)
    print(REPORT_PREFIX + payload, flush=True)
    if _report_key is not None:
        signature = hmac.new(_report_key, payload.encode(), hashlib.sha256).hexdigest()
        print(AUTH_PREFIX + signature + " " + payload, flush=True)
    if observer is not None:
        observed = name or identity
        observer.start(observed, identity)
        observer.finish(observed, True, "skipped")
    return record


def report_lines(records, say=print):
    for record in records:
        say(f"Skipped {record['test']}: missing capability {record['capability']} "
            f"({record['reason']}); {record['requires']}.")


def report_records(records) -> tuple[dict, ...]:
    require(isinstance(records, (list, tuple)), "capability skip reports must be an array")
    for record in records:
        require(isinstance(record, dict) and set(record) == {"test", "capability", "reason", "requires"}
                and all(nonempty(v) for v in record.values()) and ID.fullmatch(record["capability"]),
                "malformed capability skip report")
    return tuple(records)


def read_report(log: Path, key: bytes) -> tuple[dict, ...]:
    records = []
    seen = set()
    with log.open(encoding="utf-8", errors="replace") as stream:
        for line in stream:
            if not line.startswith(AUTH_PREFIX):
                continue
            signature, _, payload = line[len(AUTH_PREFIX):].rstrip("\n").partition(" ")
            expected = hmac.new(key, payload.encode(), hashlib.sha256).hexdigest()
            # Test output is untrusted. Invalid or replayed lines are output, not verdicts.
            if not hmac.compare_digest(signature, expected) or payload in seen:
                continue
            seen.add(payload)
            records.append(json.loads(payload))
    return report_records(records)


def recipe_states(tree, recipe_name):
    """Imports this revision's recipe in an isolated disposable tree and interpreter (no
    current-checkout imports, host selection, or provisioning); memoized on `test_job_model.keep`
    because it reads only the tree.
    """
    from test_job_model import kept
    memo = kept(tree)
    if memo is not None and ("recipe_states", recipe_name) in memo:
        return memo[("recipe_states", recipe_name)]
    states = _recipe_states(tree, recipe_name)
    if memo is not None:
        memo[("recipe_states", recipe_name)] = states
    return states


#: Program run by `_recipe_states` in a tree copy that blocks reading real host identity; kept as a
#: module constant so `scripts/tree_check_memo.py` recognizes it.
RECIPE_PROBE = """import os,sys,json
sys.path[:0] = ['scripts','tests/vm']
def guard_identity(event, args):
    if event == 'open' and args and isinstance(args[0], (str, bytes)):
        if os.path.realpath(args[0]) in ('/etc/os-release', '/usr/lib/os-release'):
            raise ValueError('recipe capabilities must not read the real host identity')
sys.addaudithook(guard_identity)
""" + (
    "import vm_acceptance.guest_recipes as recipes; "
    "registered=getattr(recipes,'RECIPES',tuple(value for value in vars(recipes).values() "
    "if not isinstance(value,type) and hasattr(value,'name') and hasattr(value,'capabilities'))); "
    "states={recipe.name:dict(recipe.capabilities) for recipe in registered}; "
    "print(json.dumps(states[sys.argv[1]] if sys.argv[1] else states,sort_keys=True))")


def _recipe_states(tree, recipe_name):
    files = tree.files()
    wanted = [path for path in files if (path.startswith(("scripts/", "tests/vm/vm_acceptance/", "config/"))
                                        and path.endswith((".py", ".json", ".toml")))]
    wanted += [path for path in files if path == "src/locations.conf"]
    with tempfile.TemporaryDirectory(prefix="cap-recipe-") as temporary:
        root = Path(temporary)
        for path, data in tree.read_many(wanted).items():
            destination = root / path
            destination.parent.mkdir(parents=True, exist_ok=True)
            import atomic_file
            atomic_file.write_bytes(destination, data)
        completed = subprocess.run([sys.executable, "-I", "-B", "-c", RECIPE_PROBE, recipe_name], cwd=root,
                                   capture_output=True, text=True, timeout=60, check=False)
        require(completed.returncode == 0, f"capability recipe {recipe_name!r} in {tree.label} failed: "
                + completed.stderr[-1000:])
        return json.loads(completed.stdout)


def tree_key_context(tree, profile_id: str, recipe_name: str = "", *, probe=probe_state, jobs=None) -> dict | None:
    """Key each revision's declaration and states, not HEAD's for both trees."""
    parts = tree_declarations(tree)
    if parts is None:
        return None
    policy, profiles, selected = parts
    if profile_id not in profiles:
        # Historical base trees can predate this host. This sentinel can never
        # equal a runnable profile's context or reuse its skip proof.
        context = {"declaration": list(policy.skips), "host_profile_unavailable": profile_id}
    else:
        entries = policy.skips if jobs is None or selected is None else [
            entry for job in jobs for entry in selected.get(job, ())]
        states = probed_capabilities(policy, profiles[profile_id][0].capabilities, probe=probe,
                                     needed={entry['capability'] for entry in entries if entry['runner'] != 'vm'})
        context = {"declaration": list(policy.skips), "host_absent": policy.absent(states)}
        broken = {name: state['broken'] for name, state in states.items() if 'broken' in state}
        if broken:
            context['host_broken'] = broken
    if policy.probes:
        context["probes"] = policy.probes
    if recipe_name and any(entry["runner"] == "vm" for entry in policy.skips):
        context["guest_absent"] = policy.absent(recipe_states(tree, recipe_name))
    if selected is not None:
        context["job_declarations"] = selected
    return context


def tree_declarations(tree):
    """Returns a tree's shared capability policy, host profiles, and job declarations (`None` when
    no skips are declared); memoized on `test_job_model.keep`.
    """
    from test_job_model import kept
    memo = kept(tree)
    if memo is not None and "declarations" in memo:
        return memo["declarations"]
    parts = None
    if POLICY_FILE in tree.files():
        from app_test_capabilities import tree_policy
        policy = tree_policy(tree, parse(tree.read(POLICY_FILE)))
        if policy.skips:
            import host_requirements
            raw = (tree.read(host_requirements.REQUIREMENTS_FILE)
                   if host_requirements.REQUIREMENTS_FILE in tree.files() else None)
            profiles = host_requirements.parse_profiles(json.loads(raw)) if raw else {}
            parts = (policy, profiles, job_declarations(tree, policy.skips))
    if memo is not None:
        memo["declarations"] = parts
    return parts


def job_declarations(tree, declarations):
    from test_job_model import kept, read_snapshot
    if "TestJobDefinitions.json" not in tree.files():
        return None  # Minimal historical fixtures carry their context directly.
    memo = kept(tree)
    snapshot = memo.get("snapshot") if memo is not None else None
    if snapshot is None:
        snapshot = read_snapshot(tree)
    module_under = _tree_module_under(tree)
    selected = {}
    for job in snapshot.definitions.jobs:
        if job.kind not in {"tests", "vm"}:
            continue
        entries = declarations_for_job(declarations, job, module_under=module_under)
        if entries:
            selected[job.id] = entries
    return selected


def _tree_module_under(tree):
    by_name: dict[str, list[str]] = {}
    for path in tree.files():
        by_name.setdefault(path.rsplit("/", 1)[-1], []).append(path)

    def module_under(start, name):
        candidates = by_name.get(name)
        if not candidates:
            return False
        prefix = "" if start in ("", ".") else start.rstrip("/") + "/"
        if not prefix:
            return True
        return any(path.startswith(prefix) for path in candidates)

    return module_under


def _directory_module_under(root):
    def module_under(start, name):
        directory = Path(root) / start
        return directory.is_dir() and any(directory.rglob(name))
    return module_under


def declarations_for_job(declarations, job, module_under=None):
    """Computes capability declarations a job can hit; `module_under` restricts Python declarations
    to jobs discovering their module instead of inheriting every Python declaration when `--pattern`
    is omitted.
    """
    words = shlex.split(job.command)
    def values(option):
        return [words[i + 1] for i, word in enumerate(words[:-1]) if word == option] + [
            word.partition('=')[2] for word in words if word.startswith(option + '=')]
    entries = []
    for entry in declarations:
        runner = entry['runner']
        matches = False
        if runner == 'python' and 'checkpoint_unittest.py' in job.command:
            patterns = values('--pattern') or ['test_*.py']
            matches = any(fnmatch.fnmatchcase(entry['module'].split('.')[-1] + '.py', pattern)
                          for pattern in patterns)
            owner = entry.get("_app_directory")
            starts = [os.path.normpath(path.removeprefix("$PWD/").removeprefix("${PWD}/"))
                      for path in values("--start-directory")]
            if owner:
                matches &= any(path == owner or path.startswith(owner + "/") for path in starts)
            elif matches and module_under is not None and starts:
                name = entry['module'].split('.')[-1] + '.py'
                matches = any(module_under(start, name) for start in starts)
        elif runner == 'rust' and 'test_job_rust.py' in job.command:
            matches = entry['package'] in values('--package') and entry['target'] in values('--target')
            modules, excluded = values('--module'), values('--except-module')
            if modules:
                matches &= any(entry['test'] == module or entry['test'].startswith(module + '::') for module in modules)
            matches &= not any(entry['test'] == module or entry['test'].startswith(module + '::') for module in excluded)
        elif runner == 'vm' and job.kind == 'vm':
            matches = entry['mode'] in values('--mode') and (not values('--case') or entry['case'] in values('--case'))
        if matches:
            entries.append(entry)
    return entries


def runtime_job_context(root, job, only=()):
    # Only the executor can resolve ONLY against its discovered test names.
    # It also knows the guest recipe; VM capability states never come from here.
    if only or job.kind == 'vm':
        return None
    from app_test_capabilities import runtime_policy
    words = shlex.split(job.command)
    directory = None
    for index, word in enumerate(words):
        value = words[index + 1] if word == '--start-directory' and index + 1 < len(words) else word.partition('=')[2] if word.startswith('--start-directory=') else None
        if value is not None:
            directory = root / value.removeprefix('$PWD/').removeprefix('${PWD}/')
            break
    policy = runtime_policy(root, directory)
    entries = declarations_for_job(policy.skips, job, module_under=_directory_module_under(root))
    if not entries:
        # A standalone Rust runner learns its app owner from the executable's
        # Cargo manifest. Leave discovery to it when the job has no root needs.
        return None
    states = host_capabilities(root, policy=policy, needed={entry['capability'] for entry in entries})
    context = {'declaration': entries, 'host_absent': policy.absent(states)}
    broken = {name: state['broken'] for name, state in states.items() if 'broken' in state}
    if broken:
        context['host_broken'] = broken
    return context


def context_for_job(context, job):
    if not context:
        return None
    context = dict(context)
    selected = context.pop("job_declarations", None)
    declarations = context["declaration"] if selected is None else selected.get(job.id, [])
    if not declarations:
        return None
    context["declaration"] = declarations
    needed = {entry["capability"] for entry in declarations}
    for key in ("host_absent", "host_broken", "guest_absent", "probes"):
        if key in context:
            context[key] = {name: value for name, value in context[key].items() if name in needed}
    if job.kind != "vm":
        context.pop("guest_absent", None)
    else:
        for key in ('host_absent', 'host_broken', 'host_profile_unavailable', 'probes'):
            context.pop(key, None)
    if not context.get('host_broken'):
        context.pop('host_broken', None)
    return context


def rust_declarations(policy, environment):
    package = environment.get("CARGO_PKG_NAME", "")
    target = environment.get("SEEDDESK_RUST_TEST_TARGET", "")
    return [entry for entry in policy.skips if entry["runner"] == "rust"
            and entry["package"] == package and entry["target"] == target]


def rust_selection(names, environment, observer=None, *, policy=None, capabilities=None):
    """Filter exact libtest identities, keeping their order and executor."""
    if policy is None:
        from app_test_capabilities import runtime_policy
        policy = runtime_policy(ROOT, environment.get("CARGO_MANIFEST_DIR"))
    # A nested runner inherits the test identity guard. Unselected tests in
    # the same target must not make its planning read the real host identity.
    selected_declarations = [entry for entry in rust_declarations(policy, environment) if entry["test"] in names]
    if not selected_declarations:
        return names
    capabilities = host_capabilities(policy=policy, needed={entry['capability'] for entry in selected_declarations}) if capabilities is None else capabilities
    package = environment.get("CARGO_PKG_NAME", "")
    target = environment.get("SEEDDESK_RUST_TEST_TARGET", "")
    retained = []
    for name in names:
        decision = policy.requires("rust", capabilities, package=package, target=target, test=name)
        if decision:
            report(f"rust:{package}:{target}:{name}", decision, observer, name=name)
        else:
            retained.append(name)
    return retained


def rust_target(executable: str, environment: dict) -> str:
    """The job names its exact target; a focused Cargo run uses Cargo facts."""
    if environment.get("SEEDDESK_RUST_TEST_TARGET"):
        return environment["SEEDDESK_RUST_TEST_TARGET"]
    package = environment.get("CARGO_PKG_NAME", "")
    if not package:
        return ""
    name = re.sub(r"-[0-9a-f]{8,}$", "", Path(executable).name)
    if environment.get("CARGO_BIN_NAME"):
        return "bin:" + environment["CARGO_BIN_NAME"]
    directory = environment.get("CARGO_MANIFEST_DIR", "")
    if not directory:
        return ""
    try:
        manifest = tomllib.loads((Path(directory) / "Cargo.toml").read_text())
    except (OSError, ValueError):
        return ""
    for kind in ("test", "example", "bench"):
        for target in manifest.get(kind, ()):
            if target.get("name", "").replace("-", "_") == name:
                return kind + ":" + target["name"]
        below = {"test": "tests", "example": "examples", "bench": "benches"}[kind]
        parent = Path(directory) / below
        if parent.is_dir():
            for candidate in sorted(parent.iterdir()):
                target_name = candidate.stem if candidate.is_file() and candidate.suffix == ".rs" else candidate.name
                if target_name.replace("-", "_") == name and (candidate.is_file() or (candidate / "main.rs").is_file()):
                    return kind + ":" + target_name
    library = manifest.get("lib", {}).get("name", package.replace("-", "_"))
    if name == library and (Path(directory) / manifest.get("lib", {}).get("path", "src/lib.rs")).is_file():
        return "lib:" + library
    return ""


def vm_selection(cases, mode, capabilities, *, policy=None, observer=None):
    """Retain the declared closure; refuse undeclared dependency skips."""
    policy = load() if policy is None else policy
    skipped = {}
    for case in cases:
        decision = policy.requires("vm", capabilities, mode=mode, case=case.case_id)
        if decision:
            skipped[case.case_id] = decision
    for case in cases:
        blocked = set(case.depends_on).intersection(skipped)
        blocked.update(other.case_id for other in cases if other.case_id in skipped
                       and set(case.requires).intersection(other.provides))
        if blocked:
            require(case.case_id in skipped,
                    f"VM case {mode}/{case.case_id} depends on skipped {sorted(blocked)}; "
                    "declare its missing capability centrally too")
    retained = []
    for case in cases:
        if case.case_id in skipped:
            from vm_acceptance.scenario_graph import vm_case_identity
            report(vm_case_identity(mode, case.case_id), skipped[case.case_id], observer,
                   name=f"{mode}: {case.case_id}")
        else:
            retained.append(case)
    require(retained, "The VM job executed no case; every selected case was skipped")
    return tuple(retained)


_vm_check_context = ContextVar("vm_check_context", default=None)


@contextmanager
def vm_check_scope(mode, case, capabilities, *, policy=None):
    policy = load() if policy is None else policy
    policy.absent(capabilities)
    checks = {check.check_id: check.function for check in case.checks}
    require(len(checks) == len(case.checks), "duplicate VM check")
    token = _vm_check_context.set((mode, case.case_id, checks, capabilities, policy))
    try:
        yield
    finally:
        _vm_check_context.reset(token)


def vm_check(check_id, *arguments, **keywords):
    """Runs one registered VM check or records its declared recipe skip via the signed report API;
    refuses unknown or out-of-scope checks, and the enclosing case must still finish all remaining
    assertions.
    """
    scope = _vm_check_context.get()
    require(scope is not None, "VM check needs the runner's active case scope")
    mode, case, checks, capabilities, policy = scope
    require(check_id in checks, f"unknown VM check {mode}/{case}/{check_id}")
    decision = policy.requires("vm", capabilities, mode=mode, case=case, check=check_id)
    if decision:
        from vm_acceptance.scenario_graph import vm_case_identity
        report(vm_case_identity(mode, case) + ":check:" + check_id, decision)
        return False
    checks[check_id](*arguments, **keywords)
    return True


_identity_guard_depth = 0
_identity_hook_installed = False
IDENTITY_GUARD_ENV = "SEEDDESK_TEST_FIXTURE_IDENTITIES"


def _identity_read_guard(event, arguments):
    if event != "open" or not (_identity_guard_depth or os.environ.get(IDENTITY_GUARD_ENV)) or not arguments:
        return
    path = arguments[0]
    if isinstance(path, (str, bytes, os.PathLike)):
        path = os.path.realpath(os.fsdecode(path))
        if path in {"/etc/os-release", "/usr/lib/os-release"}:
            raise CapabilityError("tests must inject an os-release identity or guest recipe; real host identity is forbidden")


@contextmanager
def fixture_identities_only():
    """Guard discovery, bodies and fixtures, including indirect Python reads."""
    global _identity_guard_depth, _identity_hook_installed
    if not _identity_hook_installed:
        sys.addaudithook(_identity_read_guard)
        _identity_hook_installed = True
    _identity_guard_depth += 1
    previous = os.environ.get(IDENTITY_GUARD_ENV)
    os.environ[IDENTITY_GUARD_ENV] = "1"
    try:
        yield
    finally:
        _identity_guard_depth -= 1
        if previous is None:
            os.environ.pop(IDENTITY_GUARD_ENV, None)
        else:
            os.environ[IDENTITY_GUARD_ENV] = previous


def exclusion_reason(reason):
    # Require a participation contract, rather than an unavailable environment.
    return bool(re.search(r"opt-in.*workload|manual.*diagnostic|for a person to look at|run by hand|"
                          r"(?:owned|test-owned|subprocess).*entry|invoked.*(?:parent|test namespace)|"
                          r"child.*parent", reason.lower()))


def rust_source_findings(data, parent_helpers=(), *, masked=None):
    from capability_source_check import rust_findings
    return rust_findings(data, parent_helpers, masked=masked)


def source_findings(path: str, data: bytes, *, parent_helpers=(), masked=None) -> list[str]:
    from capability_source_check import python_findings
    if path.endswith(".rs"):
        return rust_source_findings(data, parent_helpers, masked=masked)
    return python_findings(path, data) if path.endswith(".py") else []


def rust_exclusions(contents) -> list[dict]:
    """Read only attributes in code, excluding comments and fixture strings."""
    entries = []
    for path, data in sorted(contents.items()):
        entries.extend(rust_file_exclusions(path, data))
    return entries


def rust_file_exclusions(path: str, data: bytes, masked: str | None = None) -> list[dict]:
    """`rust_exclusions` of one file; `masked` is its text as
    `check_identity.mask_rust` blanks it, when the caller has it already."""
    import check_identity

    source = data.decode("utf-8")
    if masked is None:
        masked, _comments = check_identity.mask_rust(source)
    entries = []
    require(not re.search(r"#\[\s*cfg_attr\b[^\]]*\bignore\b", masked),
            f"{path}: conditional Rust ignore bypasses {EXCLUSIONS_FILE}")
    for match in re.finditer(r"#\[\s*ignore\b[^\]]*\]", masked):
        raw = source[match.start():match.end()]
        reason = re.search(r'ignore\s*=\s*"([^"]*)"', raw)
        function = re.search(r"\bfn\s+(\w+)", masked[match.end():])
        require(reason is not None and function is not None,
                f"{path}: ignored Rust entry needs a function and a declared reason")
        entries.append({"path": path, "function": function[1], "reason": reason[1]})
    return entries


def validate_selectors(policy: Policy, tree, declared=None):
    """Refuses stale Rust/VM skip selectors without building tests or importing VM code; `declared`
    reuses already-parsed `check_identity.rust_declarations` by path.
    """
    import check_identity

    files = tree.files()
    if any(entry["runner"] == "vm" for entry in policy.skips):
        registry = "tests/vm/vm_acceptance/registry.py"
        declarations = check_identity.vm_case_declarations(tree.read(registry).decode())
        cases = {(case.mode, case.case_id): case for case in declarations}
        for entry in policy.skips:
            if entry["runner"] != "vm":
                continue
            key = entry["mode"], entry["case"]
            require(key in cases and not cases[key].stress, f"skip names no mandatory VM case {key}")
            producer = cases[key]
            if "check" in entry:
                require(entry["check"] in producer.checks,
                        f"skip names no registered VM check {entry['mode']}/{entry['case']}/{entry['check']}")
                continue  # A partial check leaves the case and its dependencies running.
            for dependent in declarations:
                if dependent.mode != producer.mode:
                    continue
                if (producer.case_id in dependent.depends_on or
                        set(producer.provides).intersection(dependent.requires)):
                    require(any(item["runner"] == "vm" and item["mode"] == dependent.mode
                                and item["case"] == dependent.case_id and "check" not in item
                                and item["capability"] == entry["capability"] for item in policy.skips),
                            f"VM skip {key} needs a central declaration for dependent {dependent.case_id}")
    rust = [entry for entry in policy.skips if entry["runner"] == "rust"]
    if not rust:
        return
    contents = tree.read_many(path for path in files if path.endswith(("Cargo.toml", ".rs")))
    manifests = {}
    for path, data in contents.items():
        if path.endswith("Cargo.toml"):
            document = tomllib.loads(data.decode())
            package = document.get("package", {})
            if isinstance(package.get("name"), str):
                manifests[package["name"]] = (path, document)
    module_trees = {}
    walked = dict(declared or {})
    checked_files = {}
    for entry in rust:
        require(entry["package"] in manifests, f"skip names missing Rust package {entry['package']}")
        manifest, document = manifests[entry["package"]]
        directory = str(Path(manifest).parent)
        prefix = "" if directory == "." else directory + "/"
        kind, name = entry["target"].split(":")
        if kind == "lib":
            target = document.get("lib", {})
            require(name == target.get("name", entry["package"].replace("-", "_")), "skip names wrong lib target")
            root = prefix + target.get("path", "src/lib.rs")
        else:
            targets = {target.get("name"): target for target in document.get(kind, [])}
            if name in targets:
                root = prefix + targets[name].get("path", f"src/bin/{name}.rs" if kind == "bin" else f"{kind}s/{name}.rs")
            elif kind == "bin" and name == entry["package"] and document["package"].get("autobins") is not False:
                root = prefix + "src/main.rs"
            else:
                below = {"bin": "src/bin", "test": "tests", "bench": "benches", "example": "examples"}[kind]
                root = prefix + f"{below}/{name}.rs"
                if root not in files:
                    root = prefix + f"{below}/{name}/main.rs"
        require(root in files, f"skip names missing Rust target {entry['target']}")
        key = (entry["package"], entry["target"])

        def read(path):
            return contents[path].decode() if path in contents else None
        if key not in module_trees:
            module_trees[key] = check_identity.rust_module_paths((root,), read, declarations=walked)
        # Only files containing the test's function name can declare it (others' checks aren't
        # built); a whitespace-containing `package` name matches no check identity, requiring every
        # file to be read.
        function = entry["test"].rsplit("::", 1)[-1]
        whole = any(character.isspace() for character in entry["package"])
        found = False
        for path, names in module_trees[key].items():
            source = read(path)
            if not whole and function not in source:
                continue
            for module in names:
                checked = (key, path, module)
                if checked not in checked_files:
                    checked_files[checked] = check_identity.rust_checks(
                        path, source, package=entry["package"], tier="root", container=entry["target"], module=module)
                if any(check.selector == entry["test"] and not check.excluded for check in checked_files[checked]):
                    found = True
        require(found, f"skip names no mandatory Rust test {entry['package']} {entry['target']} {entry['test']}")


def distribution_vocabulary(tree, document):
    import host_requirements

    values = {'mint', 'debian'}  # Family names absent from the current profile data.
    for profile in document.get('profiles', []):
        values.update((profile['id'], profile['backend'], *host_requirements.release_ids(profile)))
        for rule in host_requirements.distribution_rules(profile):
            for key, value in rule.items():
                if key not in ('version_id', 'version_id_prefix', 'release_from'):
                    values.update(value.lower().split())
    path = 'crates/seeddesk-host-paths/src/package_paths.rs'
    if path in tree.files():
        source = tree.read(path).decode()
        values.update(re.findall(r'\bid:\s*"([^"]+)"', source))
        values.update(Path(path).name for path in re.findall(r'"(/[^"\n]+/bin/[^"\n]+)"', source))
    return {value.lower() for value in values}


def checker_problems(tree) -> list:
    """Tree-only validation: never reads the host's identity or starts a VM."""
    return TreeCapabilities(tree).problems()


@dataclass
class SourceRead:
    """Per-file result from `TreeCapabilities.read` storing findings/exclusions or their exceptions,
    so `TreeCapabilities.problems` can raise or report them in whole-tree order.
    """
    findings: list | None = None
    findings_error: BaseException | None = None
    exclusions: list | None = None
    exclusions_error: BaseException | None = None
    declarations: list | None = None


class TreeCapabilities:
    """Splits `checker_problems` into policy parsing (`__init__`), parallelizable per-file `read`,
    and ordered whole-tree reporting (`problems`).
    """

    def __init__(self, tree):
        import host_requirements

        self.tree = tree
        self.files = tree.files()
        self.parent_helpers = {}
        self.error = None
        self.policy = self.exclusions = None
        self.selectors: tuple[BaseException | None] | None = None
        if POLICY_FILE not in self.files:
            return
        try:
            policy = parse(tree.read(POLICY_FILE))
            from app_test_capabilities import root_policy
            policy = root_policy(tree, policy)
            self.policy = policy
            distributions = set()
            files = self.files
            raw = (tree.read(host_requirements.REQUIREMENTS_FILE)
                   if host_requirements.REQUIREMENTS_FILE in files else None)
            if raw:
                document = json.loads(raw)
                profiles = host_requirements.parse_profiles(document) if document.get("schema") == 3 else {}
                distributions = distribution_vocabulary(tree, document)
                for profile, rules in profiles.values():
                    policy.absent(profile.capabilities)
                if profiles:
                    provider_problems(policy, profiles)
                for entry in policy.skips:
                    # Conditions must be neutral, and explanations describe a need.
                    words = set(re.findall(r"[a-z0-9.-]+", json.dumps(entry).lower()))
                    require(not words.intersection(distributions), "skip names a distribution instead of a capability")
            require(EXCLUSIONS_FILE in files, f"{EXCLUSIONS_FILE} is missing")
            exclusions = json.loads(tree.read(EXCLUSIONS_FILE))
            require(isinstance(exclusions, dict) and set(exclusions) in ({"schema", "rust_ignored"}, {"schema", "rust_ignored", "rust_helpers"})
                    and exclusions["schema"] == 1 and isinstance(exclusions["rust_ignored"], list),
                    f"{EXCLUSIONS_FILE} needs schema 1 and rust_ignored")
            for entry in exclusions["rust_ignored"]:
                require(isinstance(entry, dict) and set(entry) == {"path", "function", "reason"}
                        and all(nonempty(value) for value in entry.values()), "invalid Rust participation exclusion")
                require(exclusion_reason(entry["reason"]), "participation exclusion must name an opt-in workload, manual diagnostic or parent-launched helper contract")
                words = set(re.findall(r"[a-z0-9.-]+", entry["reason"].lower()))
                require(not words.intersection(distributions | policy.vocabulary.keys()),
                        "participation exclusion names a distribution or host capability")
            parent_helpers = self.parent_helpers
            for entry in exclusions["rust_ignored"]:
                if re.search(r"parent|owned.*(?:entry|namespace)|subprocess.*entry", entry["reason"], re.I):
                    parent_helpers.setdefault(entry["path"], []).append(entry["function"])
            helpers = exclusions.get("rust_helpers", [])
            require(isinstance(helpers, list), "rust_helpers must be an array")
            for entry in helpers:
                require(isinstance(entry, dict) and set(entry) == {"path", "function", "reason"}
                        and all(nonempty(value) for value in entry.values())
                        and entry["reason"].startswith("parent-launched helper"),
                        "helper exemption needs its parent-launched participation contract")
                require(entry["path"] in files, "helper exemption names no source")
                require(re.search(r"\bfn\s+" + re.escape(entry["function"]) + r"\b", tree.read(entry["path"]).decode()),
                        "helper exemption names no function")
                parent_helpers.setdefault(entry["path"], []).append(entry["function"])
            self.exclusions = exclusions
        except (CapabilityError, host_requirements.RequirementsError, ValueError, TypeError, SyntaxError) as error:
            self.error = error

    def check_selectors(self, reads=None) -> None:
        """Pre-validates Rust and VM skip selectors from policy, tree, and any pre-parsed `reads`
        declarations, deferring error reporting until `problems`.
        """
        if self.error is not None or self.selectors is not None:
            return
        declarations = {path: read.declarations for path, read in (reads or {}).items()
                        if read.declarations is not None}
        try:
            validate_selectors(self.policy, self.tree, declarations)
            self.selectors = (None,)
        except Exception as error:
            self.selectors = (error,)

    def source_paths(self) -> list[str]:
        from capability_source_check import owned_source

        if POLICY_FILE not in self.files:
            return []
        return [path for path in self.files if path.endswith((".py", ".rs")) and owned_source(path)]

    def read(self, path: str, data: bytes) -> SourceRead:
        """Read one file of `source_paths`: Rust is masked once for both its readings."""
        import check_identity

        read = SourceRead()
        masked = None
        if path.endswith(".rs"):
            try:
                source = data.decode("utf-8")
                masked, _comments = check_identity.mask_rust(source)
            except UnicodeDecodeError:
                masked = None
            try:
                read.exclusions = rust_file_exclusions(path, data, masked)
            except Exception as error:
                read.exclusions_error = error
            if masked is not None and self.policy is not None and any(
                    isinstance(entry, dict) and entry.get("runner") == "rust" for entry in self.policy.skips):
                try:
                    read.declarations = check_identity.rust_declarations(source, masked)
                except Exception:
                    read.declarations = None  # validate_selectors reads it again and meets the same.
        try:
            read.findings = source_findings(path, data, parent_helpers=self.parent_helpers.get(path, ()), masked=masked)
        except Exception as error:
            read.findings_error = error
        return read

    def problems(self, reads=None) -> list:
        """Returns all problems in `checker_problems` order, reusing precomputed `SourceRead`
        results in `reads` when supplied.
        """
        from test_job_model import Problem
        import host_requirements

        files = self.files
        tree = self.tree
        if POLICY_FILE not in files:
            return ([Problem(POLICY_FILE, "central capability declaration is missing")]
                    if "scripts/test_capabilities.py" in files else [])
        if reads is None:
            reads = {path: self.read(path, data)
                     for path, data in tree.read_many(self.source_paths()).items()}
        problems = []
        try:
            if self.error is not None:
                raise self.error
            policy, exclusions = self.policy, self.exclusions
            # A composed asset repository owns its own participation contract. Never
            # pin another repository's paths or content in SeedDesk's inventory.
            actual = []
            for path in sorted(path for path in self.source_paths() if path.endswith(".rs")):
                if reads[path].exclusions_error is not None:
                    raise reads[path].exclusions_error
                actual.extend(reads[path].exclusions)
            require(exclusions["rust_ignored"] == actual,
                    f"Rust #[ignore] entries differ from {EXCLUSIONS_FILE}; "
                    "only declared opt-in diagnostics, workloads and parent-owned entries may be ignored")
            import check_identity
            for entry in policy.skips:
                if entry["runner"] == "python":
                    suffix = entry["module"].replace(".", "/") + ".py"
                    paths = [path for path in files if path.endswith("/" + suffix) or path == suffix]
                    require(paths, f"skip names missing Python module {entry['module']}")
                    require(any(check_identity.harness_checks(path, tree.read(path).decode()) for path in paths),
                            f"skip names no Python tests in module {entry['module']}")
            if self.selectors is None:
                validate_selectors(policy, tree)
            elif self.selectors[0] is not None:
                raise self.selectors[0]
            if "tests/vm/vm_acceptance/guest_recipes.py" in files:
                for states in recipe_states(tree, "").values():
                    policy.absent(states)

        except (CapabilityError, host_requirements.RequirementsError, ValueError, TypeError, SyntaxError) as error:
            problems.append(Problem(POLICY_FILE, str(error)))
        for path in self.source_paths():
            # Application repositories own participation inventories; the new Rust
            # audit covers SeedDesk sources, like its Rust exclusion inventory.
            if reads[path].findings_error is not None:
                raise reads[path].findings_error
            for finding in reads[path].findings:
                problems.append(Problem(path, f"{path}: {finding}"))
        return problems
