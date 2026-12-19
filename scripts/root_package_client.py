"""Value-only client for the privileged tree's account build process."""
from __future__ import annotations

import base64
from dataclasses import dataclass, fields, is_dataclass
import json
import os
from pathlib import Path
import subprocess
from typing import Any


CACHEABLE_OPERATIONS = frozenset({
    ("backend", "claim_hooks"),
    ("backend", "claim_snapshot"),
    ("backend", "control"),
    ("backend", "development_files"),
    ("backend", "install_script"),
    ("backend", "scriptlets"),
    ("backend", "version"),
    ("contract", "snapshot"),
    ("host_console_login", "files"),
    ("host_ddc_access", "files"),
    ("host_dependency_packages", "claims"),
    ("host_media_access", "files"),
    ("host_network_service", "files"),
    ("host_power_access", "files"),
    ("host_privileged_service", "files"),
    ("host_privileged_service", "census_identity"),
    ("host_spawner", "files"),
    ("host_spawner", "identity"),
    ("privileged_service.network.bpf", "machine_program"),
    ("privileged_service.operations.hid_grant.descriptor", "safe_report"),
    ("root_helper_build", "version"),
})


@dataclass(frozen=True)
class Account:
    user: str
    uid: int


@dataclass(frozen=True)
class Claim:
    name: str
    tier: str
    dependencies: tuple[str, ...]
    files: tuple[tuple[str, str], ...]
    maintainer_scripts: tuple[tuple[str, str], ...] = ()
    backend: str = "dpkg"
    native_root: Path | None = None
    guest_spawner: Path | None = None
    guest_census: Path | None = None
    file_modes: tuple[tuple[str, int], ...] = ()
    file_access: tuple[tuple[str, int, str], ...] = ()

    def payload_mode(self, path):
        return dict(self.file_modes).get(path, 0o755 if path in (
            "usr/lib/seeddesk/console-login", "usr/lib/seeddesk/spawner/seeddesk-spawner",
            "usr/lib/seeddesk/privileged-census.so") else 0o644)

    def __getattr__(self, name):
        if name == "pkginfo":
            return self.control
        if name in ("version", "install_script", "control"):
            computed = self.__dict__.get("_computed")
            if computed is None:
                computed = {}
                object.__setattr__(self, "_computed", computed)
            if name not in computed:
                snapshot = call(
                    "backend",
                    "claim_snapshot",
                    self.backend,
                    self,
                    include_control=(name == "control"),
                )
                computed.update(snapshot)
            if name in computed:
                return computed[name]
            raise NotImplementedError(f"{self.backend} claim has no {name}")
        raise AttributeError(name)


@dataclass(frozen=True)
class InstalledClaim:
    version: str
    dependencies: str
    held: bool = False
    configured: bool = True

    def matches(self, claim):
        import host_requirements
        return host_requirements.BACKENDS[claim.backend].matches_claim(self, claim)


def encode(value):
    if isinstance(value, Path):
        return {"path": str(value)}
    if isinstance(value, bytes):
        return {"bytes": base64.b64encode(value).decode()}
    if is_dataclass(value):
        return {"type": type(value).__name__, "fields": {
            field.name: encode(getattr(value, field.name)) for field in fields(value)
        }}
    if isinstance(value, dict):
        return {name: encode(item) for name, item in value.items()}
    if isinstance(value, (tuple, list)):
        return [encode(item) for item in value]
    return value


def decode(value):
    if isinstance(value, list):
        return tuple(decode(item) for item in value)
    if not isinstance(value, dict):
        return value
    if set(value) == {"path"}:
        return Path(value["path"])
    if set(value) == {"bytes"}:
        return base64.b64decode(value["bytes"], validate=True)
    if "type" in value and "fields" in value:
        constructors = {"Account": Account, "Claim": Claim, "InstalledClaim": InstalledClaim}
        instance = constructors[value["type"]](**{name: decode(item) for name, item in value["fields"].items()})
        if "computed" in value:
            object.__setattr__(instance, "_computed", dict(value["computed"]))
        return instance
    return {name: decode(item) for name, item in value.items()}


def _paths_stay_in_checkout(checkout: Path, value: Any) -> bool:
    """Only cache calls whose Path inputs resolve to the static checkout; tests mutate files in
    temporary directories between calls, so external paths stay uncached without opt-out.
    """
    if isinstance(value, Path):
        return value.resolve() == checkout
    if is_dataclass(value):
        return all(_paths_stay_in_checkout(checkout, getattr(value, field.name)) for field in fields(value))
    if isinstance(value, dict):
        return all(_paths_stay_in_checkout(checkout, item) for item in value.values())
    if isinstance(value, (tuple, list)):
        return all(_paths_stay_in_checkout(checkout, item) for item in value)
    return True


def _clone_cached(value: Any) -> Any:
    """Return a copy of cached mutable containers/Claims so callers cannot mutate cache state."""
    if isinstance(value, Claim):
        cloned = Claim(**{field.name: getattr(value, field.name) for field in fields(value)})
        computed = value.__dict__.get("_computed")
        if computed is not None:
            object.__setattr__(cloned, "_computed", dict(computed))
        return cloned
    if isinstance(value, dict):
        return {key: _clone_cached(item) for key, item in value.items()}
    if isinstance(value, tuple):
        return tuple(_clone_cached(item) for item in value)
    return value


class Client:
    """Caching subprocess client for `root/scripts/package_api.py` preserving the strict process
    boundary (never importing from `root/`), batching read-only queries, and memoizing immutable
    checkout results.
    """

    def __init__(self, checkout: Path | None = None) -> None:
        self._checkout = (Path(__file__).resolve().parents[1] if checkout is None else checkout).resolve()
        self._cache: dict[str, Any] = {}

    def clear_cache(self) -> None:
        self._cache.clear()

    def _cache_key(self, module: str, operation: str, encoded_args, encoded_kwargs, args, kwargs) -> str | None:
        if (module, operation) not in CACHEABLE_OPERATIONS:
            return None
        if not (_paths_stay_in_checkout(self._checkout, args) and _paths_stay_in_checkout(self._checkout, kwargs)):
            return None
        return json.dumps(
            [module, operation, encoded_args, encoded_kwargs],
            sort_keys=True,
            separators=(",", ":"),
        )

    def _invoke(self, payload: dict[str, Any]) -> dict[str, Any]:
        if os.geteuid() == 0:
            raise ValueError("Run account tools without sudo; root setup uses sudo make run-fast.")
        completed = subprocess.run(
            ["/usr/bin/python3", "-I", "-B", str(self._checkout / "root/scripts/package_api.py")],
            input=json.dumps(payload),
            stdout=subprocess.PIPE,
            text=True,
            cwd="/",
            check=True,
        )
        return json.loads(completed.stdout)

    def call(self, module: str, operation: str, *args, **kwargs):
        encoded_args, encoded_kwargs = encode(args), encode(kwargs)
        key = self._cache_key(module, operation, encoded_args, encoded_kwargs, args, kwargs)
        if key is not None and key in self._cache:
            return _clone_cached(self._cache[key])
        request = dict(
            version=1,
            module=module,
            operation=operation,
            args=encoded_args,
            kwargs=encoded_kwargs,
        )
        answer = self._invoke(request)
        if set(answer) != {"version", "result"} or answer["version"] != 1:
            raise ValueError("unsupported host package interface answer")
        result = decode(answer["result"])
        if key is not None:
            self._cache[key] = _clone_cached(result)
        return result

    def batch(self, calls: list[tuple[str, str, tuple[Any, ...], dict[str, Any]]]) -> list[Any]:
        """Execute a batch of operations, issuing at most one subprocess for all cache misses."""
        if not calls:
            return []
        results: list[Any] = [None] * len(calls)
        pending: list[tuple[int, str | None, dict[str, Any]]] = []
        for index, (module, operation, args, kwargs) in enumerate(calls):
            encoded_args, encoded_kwargs = encode(args), encode(kwargs)
            key = self._cache_key(module, operation, encoded_args, encoded_kwargs, args, kwargs)
            if key is not None and key in self._cache:
                results[index] = _clone_cached(self._cache[key])
            else:
                pending.append((
                    index,
                    key,
                    {
                        "module": module,
                        "operation": operation,
                        "args": encoded_args,
                        "kwargs": encoded_kwargs,
                    },
                ))
        if pending:
            answer = self._invoke({"version": 1, "batch": [entry for _, _, entry in pending]})
            if (
                set(answer) != {"version", "results"}
                or answer["version"] != 1
                or not isinstance(answer["results"], list)
                or len(answer["results"]) != len(pending)
            ):
                raise ValueError("unsupported host package interface answer")
            for (index, key, _), raw in zip(pending, answer["results"]):
                decoded = decode(raw)
                if key is not None:
                    self._cache[key] = _clone_cached(decoded)
                results[index] = decoded
        return results

    def package_snapshot(
        self,
        profile_id: str,
        tier: str,
        *,
        account: Account | None = None,
        pulse_drop_ins: bool = False,
        apparmor: bool = True,
        include_spawner_identity: bool = True,
        include_helper_version: bool = True,
    ) -> dict[str, Any]:
        """Fetch claims and host-package metadata in one bundled subprocess and cache every entry."""
        claim_kwargs: dict[str, Any] = {"pulse_drop_ins": pulse_drop_ins, "apparmor": apparmor}
        if account is not None:
            claim_kwargs["account"] = account
        requests: list[tuple[str, str, tuple[Any, ...], dict[str, Any]]] = [
            ("host_dependency_packages", "claims", (profile_id, tier), claim_kwargs),
        ]
        names = ["claims"]
        if include_spawner_identity:
            requests.append(("host_spawner", "identity", (self._checkout,), {}))
            names.append("spawner_identity")
        if include_helper_version:
            requests.append(("root_helper_build", "version", (self._checkout,), {}))
            names.append("helper_version")
        values = self.batch(requests)
        return dict(zip(names, values))


_DEFAULT_CLIENT = Client()


def call(module, operation, *args, **kwargs):
    return _DEFAULT_CLIENT.call(module, operation, *args, **kwargs)


def batch(calls):
    return _DEFAULT_CLIENT.batch(calls)


def package_snapshot(*args, **kwargs):
    return _DEFAULT_CLIENT.package_snapshot(*args, **kwargs)


def clear_cache():
    _DEFAULT_CLIENT.clear_cache()
