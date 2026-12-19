"""Account-only process interface for independently built host package artifacts."""
from __future__ import annotations

import base64
from dataclasses import fields, is_dataclass
import importlib
import json
import os
from pathlib import Path
import sys
import tomllib

sys.path.insert(0, str(Path(__file__).resolve().parent))
sys.path.insert(1, str(Path(__file__).resolve().parents[1]))

# Callers exchange values and artifacts, never Python source or import paths.
OPERATIONS = {
    "privileged_service.operations.hid_grant.descriptor": {"safe_report"},
    "backend": {
        "version",
        "install_script",
        "control",
        "claim_snapshot",
        "stage_claim",
        "build_claim",
        "claim_hooks",
        "scriptlets",
        "development_files",
    },
    "contract": {"snapshot"},
    "host_dependency_packages": {"claims", "build", "payload", "installed_claims", "apparmor_enabled"},
    "host_spawner": {"identity", "binary", "guest_binary", "package_bytes", "files"},
    "host_power_access": {"files"},
    "host_ddc_access": {"files"},
    "host_console_login": {"files"},
    "host_privileged_service": {
        "files", "census_identity", "census_binary", "guest_census_binary", "census_package_bytes",
    },
    "host_network_service": {"files"},
    "host_media_access": {"files"},
    "root_helper_build": {"version"},
    "privileged_service.network.bpf": {"machine_program"},
}


def types():
    import host_dependency_packages as packages
    import host_power_access as power
    import host_requirements as requirements
    return {cls.__name__: cls for cls in (
        packages.Claim, packages.InstalledClaim, power.Account,
        requirements.Package, requirements.Requirements,
    )}


def decode(value, constructors):
    if isinstance(value, list):
        return tuple(decode(item, constructors) for item in value)
    if not isinstance(value, dict):
        return value
    if set(value) == {"path"}:
        return Path(value["path"])
    if set(value) == {"bytes"}:
        return base64.b64decode(value["bytes"], validate=True)
    if set(value) == {"type", "fields"}:
        cls = constructors[value["type"]]
        expected = {field.name for field in fields(cls)}
        if set(value["fields"]) != expected:
            raise ValueError("package interface fields disagree")
        return cls(**{name: decode(item, constructors) for name, item in value["fields"].items()})
    return {name: decode(item, constructors) for name, item in value.items()}


def _can_precompute_control(claim) -> bool:
    if claim.backend != "pacman":
        return True
    if claim.native_root is None:
        return True
    import host_privileged_service
    import host_spawner
    if claim.guest_spawner is None and any(path == host_spawner.EXECUTABLE for path, _ in claim.files):
        return False
    if claim.guest_census is None and any(path == host_privileged_service.CENSUS_LIBRARY for path, _ in claim.files):
        return False
    return True


def _claim_computed(claim, *, include_control: bool = False) -> dict[str, object]:
    import host_requirements
    backend = host_requirements.BACKENDS[claim.backend]
    computed: dict[str, object] = {"version": claim.version}
    if backend.hooks_in_identity:
        computed["install_script"] = claim.install_script
    if include_control or _can_precompute_control(claim):
        computed["control"] = claim.control
    return computed


def encode(value):
    if isinstance(value, Path):
        return {"path": str(value)}
    if isinstance(value, bytes):
        return {"bytes": base64.b64encode(value).decode()}
    if is_dataclass(value):
        result = {"type": type(value).__name__, "fields": {
            field.name: encode(getattr(value, field.name)) for field in fields(value)
        }}
        if type(value).__name__ == "Claim":
            # Precompute every non-compiling claim property in one response so
            # account callers need not spawn a subprocess per attribute read.
            result["computed"] = _claim_computed(value, include_control=False)
        return result
    if isinstance(value, dict):
        return {name: encode(item) for name, item in value.items()}
    if isinstance(value, (tuple, list)):
        return [encode(item) for item in value]
    return value


def _contract_snapshot(source: Path) -> dict[str, object]:
    """Read-only contract values owned by `root/` for cross-boundary checks."""
    import rust_toolchain

    pin = rust_toolchain.read_pin(source)
    host_requirements = json.loads((source / "root/config/host-requirements.json").read_text(encoding="utf-8"))
    locations: dict[str, str] = {}
    for line in (source / "root/config/locations.conf").read_text(encoding="utf-8").splitlines():
        stripped = line.strip()
        if not stripped or stripped.startswith("#"):
            continue
        key, value = stripped.split("=", 1)
        locations[key] = value
    clippy_doc = tomllib.loads((source / "root/clippy.toml").read_text(encoding="utf-8"))
    disallowed = [entry["path"] for entry in clippy_doc.get("disallowed-methods", [])]
    return {
        "toolchain": {
            "channel": pin.release,
            "profile": pin.profile,
            "components": list(pin.components),
        },
        "host_requirements": host_requirements,
        "locations": locations,
        "clippy_disallowed_methods": disallowed,
    }


def _dispatch(module: str, operation: str, raw_args, raw_kwargs, constructors, source: Path):
    if module not in OPERATIONS or operation not in OPERATIONS[module]:
        raise ValueError("unsupported package interface operation")
    args, kwargs = decode(raw_args, constructors), decode(raw_kwargs, constructors)
    if module == "contract" and operation == "snapshot":
        if args or kwargs:
            raise ValueError("contract snapshot accepts no arguments")
        return _contract_snapshot(source)
    if module == "host_dependency_packages" and operation == "claims":
        import host_requirements
        # A profile is a process contract value. Its policies and dependency
        # declarations always come from this implementation's own source tree.
        args = (host_requirements.load(source, profile=args[0]), *args[1:])
        kwargs["root"] = source
    if module == "backend":
        import host_requirements
        backend, *values = args
        if operation == "claim_snapshot":
            include_control = bool(kwargs.pop("include_control", False))
            if kwargs or len(values) != 1:
                raise ValueError("claim_snapshot takes one claim")
            return _claim_computed(values[0], include_control=include_control)
        if operation in {"version", "install_script", "control"}:
            return getattr(values[0], operation)
        return getattr(host_requirements.BACKENDS[backend], operation)(*values, **kwargs)
    return getattr(importlib.import_module(module), operation)(*args, **kwargs)


def main():
    if os.geteuid() == 0:
        raise ValueError("Package preparation runs as the account. Use root/setup.sh for privileged setup.")
    request = json.load(sys.stdin)
    if not isinstance(request, dict) or request.get("version") != 1:
        raise ValueError("unsupported package interface request")
    is_batch = set(request) == {"version", "batch"}
    is_single = set(request) == {"version", "module", "operation", "args", "kwargs"}
    if not is_batch and not is_single:
        raise ValueError("unsupported package interface request")
    if is_batch:
        entries = request["batch"]
        if not isinstance(entries, list) or not entries or len(entries) > 64:
            raise ValueError("unsupported package interface batch")
        for entry in entries:
            if not isinstance(entry, dict) or set(entry) != {"module", "operation", "args", "kwargs"}:
                raise ValueError("unsupported package interface batch entry")
            if entry["module"] not in OPERATIONS or entry["operation"] not in OPERATIONS[entry["module"]]:
                raise ValueError("unsupported package interface operation")
    else:
        if request["module"] not in OPERATIONS or request["operation"] not in OPERATIONS[request["module"]]:
            raise ValueError("unsupported package interface operation")
    constructors = types()
    source = Path(__file__).resolve().parents[2]
    # Keep a private response stream; redirect the descriptor too so native
    # children cannot mix build narration into the JSON response.
    sys.stdout.flush()
    with os.fdopen(os.dup(sys.stdout.fileno()), "w", encoding="utf-8") as output:
        os.dup2(sys.stderr.fileno(), sys.stdout.fileno())
        sys.stdout = sys.stderr
        if is_batch:
            results = [
                encode(_dispatch(entry["module"], entry["operation"], entry["args"], entry["kwargs"], constructors, source))
                for entry in request["batch"]
            ]
            json.dump({"version": 1, "results": results}, output)
        else:
            result = _dispatch(
                request["module"], request["operation"], request["args"], request["kwargs"], constructors, source
            )
            json.dump({"version": 1, "result": encode(result)}, output)
        output.write("\n")


if __name__ == "__main__":
    try:
        main()
    except (ValueError, KeyError, TypeError, OSError) as error:
        print(f"Could not prepare the host package: {error}", file=sys.stderr)
        raise SystemExit(1)
