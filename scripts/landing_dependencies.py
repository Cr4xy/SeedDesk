#!/usr/bin/env python3
"""
Merge Manager runs this from the running SeedDesk commit with candidate lockfiles, X server recipe,
and policies as JSON on stdin (executing nothing from the candidate); outputs `{releases, refusals}`
JSON and exits 0 (judged), 2 (unreachable public record, named on stderr), or 1 (invalid
invocation).
Trust boundary: reads registry/release records only from Merge Manager's `records_directory` (never
the sandbox-writable shared store) and rebuilds crate standing in host-only
`crate_standing.published_directory()`, never using a sandbox view or shared-store table.
"""

from __future__ import annotations

from concurrent.futures import ThreadPoolExecutor, as_completed
from datetime import datetime, timezone
import json
import os
from pathlib import Path
import stat
import sys
import tomllib
from typing import Any


_SCRIPTS_DIRECTORY = Path(__file__).resolve().parent
if str(_SCRIPTS_DIRECTORY) not in sys.path:
    sys.path.insert(0, str(_SCRIPTS_DIRECTORY))

import atomic_file  # noqa: E402
import crate_standing  # noqa: E402
from dependency_record_cache import GlobalRecordCache  # noqa: E402
import dependency_security  # noqa: E402
import native_sources  # noqa: E402


SCHEMA = 1
#: 2: dates kept while the judge read the account's shared record store are
#: read again, once, from records the judge fetched itself.
DATE_CACHE_SCHEMA = 2
MAX_STDIN_BYTES = 64 * 1024 * 1024
MAX_DATE_CACHE_BYTES = 32 * 1024 * 1024
RETRYABLE_EXIT = 2
CRITERIA_ORDER = ("safe-to-run", "safe-to-deploy")


class JudgeUnavailable(RuntimeError):
    """A required public record could not be reached safely; retry later."""


def _parse_utc(text: str, label: str) -> datetime:
    try:
        parsed = datetime.fromisoformat(text.replace("Z", "+00:00"))
    except ValueError as error:
        raise ValueError(f"{label} is not a valid ISO-8601 timestamp: {text!r}") from error
    if parsed.tzinfo is None or parsed.utcoffset() is None:
        raise ValueError(f"{label} must include a UTC offset: {text!r}")
    return parsed.astimezone(timezone.utc)


def _date_cache_key(ecosystem: str, name: str, version: str, sha256: str) -> str:
    key_name = name.casefold() if ecosystem == "crates.io" else name
    return json.dumps([ecosystem, key_name, version, sha256], separators=(",", ":"))


def _load_date_cache(path: Path | None) -> dict[str, datetime]:
    if path is None:
        return {}
    try:
        flags = os.O_RDONLY | getattr(os, "O_CLOEXEC", 0) | getattr(os, "O_NOFOLLOW", 0)
        descriptor = os.open(path, flags)
    except FileNotFoundError:
        return {}
    except OSError as error:
        print(f"Ignoring unreadable dependency date cache {path}: {error}", file=sys.stderr, flush=True)
        return {}
    try:
        with os.fdopen(descriptor, "rb") as stream:
            metadata = os.fstat(stream.fileno())
            if not stat.S_ISREG(metadata.st_mode) or metadata.st_size > MAX_DATE_CACHE_BYTES:
                return {}
            raw = stream.read(MAX_DATE_CACHE_BYTES + 1)
        if len(raw) > MAX_DATE_CACHE_BYTES:
            return {}
        document = json.loads(raw.decode("utf-8"))
        if not isinstance(document, dict) or document.get("schema") != DATE_CACHE_SCHEMA:
            return {}
        entries = document.get("dates")
        if not isinstance(entries, dict):
            return {}
        loaded: dict[str, datetime] = {}
        for key, value in entries.items():
            if not isinstance(key, str) or not isinstance(value, str):
                continue
            try:
                loaded[key] = datetime.strptime(value, "%Y-%m-%dT%H:%M:%SZ").replace(tzinfo=timezone.utc)
            except ValueError:
                continue
        return loaded
    except (OSError, UnicodeDecodeError, ValueError):
        return {}


def _save_date_cache(path: Path | None, dates: dict[str, datetime]) -> None:
    if path is None:
        return
    # parents mode: the Merge Manager creates its own mode-0700 state directory.
    path.parent.mkdir(parents=True, exist_ok=True)
    document = {
        "schema": DATE_CACHE_SCHEMA,
        "dates": {
            key: moment.astimezone(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
            for key, moment in sorted(dates.items())
        },
    }
    payload = json.dumps(document, separators=(",", ":"), sort_keys=True) + "\n"
    atomic_file.write_text(path, payload, encoding="utf-8", permissions=0o600)


def _parse_freshness_list(
    script_text: str | None, source: str, refusals: list[str]
) -> tuple[dict[tuple[str, str], str], dict[tuple[str, str], str]]:
    crates: dict[tuple[str, str], str] = {}
    native: dict[tuple[str, str], str] = {}
    if script_text is None:
        return crates, native
    try:
        entries = dependency_security.listed_freshness_exceptions(script_text)
    except (dependency_security.PrecheckError, SyntaxError, ValueError) as error:
        refusals.append(f"Cannot read FRESHNESS_EXCEPTIONS from {source}: {error}")
        return crates, native
    for name, version, reason, ecosystem in entries:
        if ecosystem == "native":
            native[(name, version)] = str(reason)
        elif ecosystem == "crates.io":
            crates[(name.casefold(), version)] = str(reason)
    return crates, native


def _dependency_policy_enabled(raw: str | None, source: str, refusals: list[str]) -> bool:
    """Whether `seeddesk-app-repository.toml` enables dependency policy (defaults True if missing or
    omitted); malformed files record a refusal and never opt a repository out.
    """
    if raw is None:
        return True
    try:
        document = tomllib.loads(raw)
    except tomllib.TOMLDecodeError as error:
        refusals.append(f"Cannot parse {source}: {error}")
        return True
    if not isinstance(document, dict):
        refusals.append(f"{source} must be a TOML table")
        return True
    value = document.get("dependency_policy", True)
    if not isinstance(value, bool):
        refusals.append(f"{source} dependency_policy must be true or false")
        return True
    return value


def _parse_audits_entries(
    items: list[dict[str, Any]], refusals: list[str]
) -> dict[tuple[str, str], list[str]]:
    declared: dict[tuple[str, str], list[str]] = {}
    for item in items:
        source = str(item.get("source", "supply-chain/audits.toml"))
        content = item.get("content")
        if not isinstance(content, str):
            refusals.append(f"Audit file {source} is not UTF-8 text")
            continue
        raw = content.encode("utf-8")
        try:
            file_declared = crate_standing.declared_audits(raw, source)
        except crate_standing.StandingUnavailable as error:
            refusals.append(str(error))
            continue
        for key, criteria in file_declared.items():
            bucket = declared.setdefault(key, [])
            for criterion in criteria:
                if criterion not in bucket:
                    bucket.append(criterion)
    return declared


def _crate_shortfall(
    name: str, table: crate_standing.StandingTable, now: datetime
) -> str:
    verdict = table.get(name)
    snapshot = table.dump_time.strftime("%Y-%m-%d")
    if verdict is None:
        detail = (
            f"Not in crates.io's database snapshot of {snapshot} "
            "(deleted, renamed, or published after that snapshot)."
        )
    else:
        age = (now.date() - verdict.created).days
        shortfalls = []
        if age < crate_standing.MINIMUM_AGE_DAYS:
            shortfalls.append(
                f"first released {verdict.created.isoformat()} ({age} days old; "
                f"requires {crate_standing.MINIMUM_AGE_DAYS})"
            )
        if verdict.downloads < crate_standing.MINIMUM_DOWNLOADS:
            shortfalls.append(
                f"{verdict.downloads:,} downloads (requires {crate_standing.MINIMUM_DOWNLOADS:,})"
            )
        shortfalls.append(
            f"{verdict.independent_dependents} independent established "
            f"{'dependent' if verdict.independent_dependents == 1 else 'dependents'} "
            f"(requires {crate_standing.MINIMUM_INDEPENDENT_DEPENDENTS} or a recognised audit)"
        )
        detail = "Not established on crates.io: " + "; ".join(shortfalls) + "."
    suggestion = table.suggestion(name)
    if suggestion is not None:
        detail += f" Did you mean `{suggestion}`?"
    return detail


def _lookup_crate_date(
    package: dependency_security.Package, raw: bytes
) -> tuple[datetime | None, str | None]:
    """Extract verified publication time from a crates.io sparse index body only when `cksum ==
    package.checksum` and `pubtime` is valid; otherwise returns `(None, explanation)` so the release
    counts as undated.
    """
    selected: dict[str, Any] | None = None
    try:
        records = dependency_security._registry_records(package.name, raw)
    except dependency_security.PrecheckError as error:
        return None, f"crates.io index record could not be parsed ({error}); release could not be dated."
    for record in records:
        if record.get("vers") == package.version:
            if selected is not None:
                return None, "crates.io index repeats this version; release could not be dated."
            selected = record
    if selected is None:
        return None, "crates.io index has no record for this locked version; release could not be dated."
    registry_checksum = selected.get("cksum")
    if not isinstance(registry_checksum, str) or registry_checksum != package.checksum:
        return (
            None,
            "Cargo.lock's checksum does not match crates.io's index, so this release could not be dated.",
        )
    published_text = selected.get("pubtime")
    if not isinstance(published_text, str):
        return None, "crates.io index has no publication time for this version; release could not be dated."
    try:
        published = datetime.strptime(published_text, "%Y-%m-%dT%H:%M:%SZ").replace(tzinfo=timezone.utc)
    except ValueError:
        return (
            None,
            f"crates.io index has an invalid publication time ({published_text!r}); release could not be dated.",
        )
    return published, None


def judge_document(
    document: dict[str, Any],
    *,
    records: dependency_security.PublicRecords | None = None,
    standing_source: Any | None = None,
) -> dict[str, Any]:
    if not isinstance(document, dict) or document.get("schema") != SCHEMA:
        raise ValueError(f"landing dependency judge requires schema {SCHEMA}")

    now_raw = document.get("now")
    now = (
        _parse_utc(now_raw, "now")
        if isinstance(now_raw, str)
        else datetime.now(timezone.utc)
    )
    date_cache_raw = document.get("date_cache_path")
    date_cache_path = Path(date_cache_raw) if isinstance(date_cache_raw, str) and date_cache_raw else None
    date_cache = _load_date_cache(date_cache_path)
    date_cache_dirty = False

    records_dir_raw = document.get("records_directory")
    records_dir = Path(records_dir_raw) if isinstance(records_dir_raw, str) and records_dir_raw else None

    if records is None:
        if records_dir is None:
            raise ValueError("records_directory is required")
        records = dependency_security.PublicRecords(shared=GlobalRecordCache(records_dir))

    refusals: list[str] = []
    releases: list[dict[str, Any]] = []

    freshness_script = document.get("freshness_script")
    if freshness_script is not None and not isinstance(freshness_script, str):
        raise ValueError("freshness_script must be a string or null")
    root_freshness_script = document.get("root_freshness_script")
    if root_freshness_script is not None and not isinstance(root_freshness_script, str):
        raise ValueError("root_freshness_script must be a string or null")

    user_crate_freshness, user_native_freshness = _parse_freshness_list(
        freshness_script, "scripts/dependency_security.py", refusals
    )
    if root_freshness_script is not None:
        root_crate_freshness, _ = _parse_freshness_list(
            root_freshness_script, "root/scripts/dependency_security.py", refusals
        )
    else:
        root_crate_freshness = user_crate_freshness

    seeddesk_audits = _parse_audits_entries(
        list(document.get("seeddesk_audits") or []), refusals
    )
    root_audits = _parse_audits_entries(
        list(document.get("root_audits") or []), refusals
    )
    repo_audits: dict[str, dict[tuple[str, str], list[str]]] = {}
    for repo_name, items in (document.get("repository_audits") or {}).items():
        repo_audits[str(repo_name)] = _parse_audits_entries(list(items or []), refusals)

    skipped_repositories: set[str] = set()
    for repo_name, pair in (document.get("repository_settings") or {}).items():
        if not isinstance(pair, dict):
            continue
        base_raw = pair.get("base")
        head_raw = pair.get("head")
        # An asset repository with dependency_policy = false is skipped only when
        # both the landed base and the integration explicitly say false.
        base_enabled = (
            True
            if base_raw is None
            else _dependency_policy_enabled(
                str(base_raw), f"{repo_name}/seeddesk-app-repository.toml (base)", refusals
            )
        )
        head_enabled = _dependency_policy_enabled(
            None if head_raw is None else str(head_raw),
            f"{repo_name}/seeddesk-app-repository.toml",
            refusals,
        )
        if base_raw is not None and head_raw is not None and not base_enabled and not head_enabled:
            skipped_repositories.add(str(repo_name))

    unique_crates: dict[tuple[str, str, str], dependency_security.Package] = {}
    crate_scopes: dict[tuple[str, str, str], set[tuple[str, str | None]]] = {}
    for entry in document.get("lockfiles") or []:
        source = str(entry.get("source", "Cargo.lock"))
        scope = str(entry.get("scope", "seeddesk"))
        repository = entry.get("repository")
        repository_name = str(repository) if isinstance(repository, str) else None
        if scope == "repository" and repository_name in skipped_repositories:
            continue
        content = entry.get("content")
        if not isinstance(content, str):
            refusals.append(f"Cargo lockfile {source} is not UTF-8 text")
            continue
        try:
            snapshot = dependency_security.parse_lockfile(content.encode("utf-8"), source)
        except dependency_security.PrecheckError as error:
            refusals.append(str(error))
            continue
        for package in snapshot.packages:
            identity = (package.name.casefold(), package.version, package.checksum)
            unique_crates.setdefault(identity, package)
            crate_scopes.setdefault(identity, set()).add((scope, repository_name))

    crate_dates: dict[tuple[str, str, str], tuple[datetime | None, str | None]] = {}
    uncached_by_name: dict[str, list[tuple[tuple[str, str, str], dependency_security.Package]]] = {}
    for identity, package in sorted(unique_crates.items()):
        cache_key = _date_cache_key("crates.io", package.name, package.version, package.checksum)
        cached = date_cache.get(cache_key)
        if cached is not None:
            crate_dates[identity] = (cached, None)
        else:
            uncached_by_name.setdefault(package.name.casefold(), []).append((identity, package))

    if uncached_by_name:
        with ThreadPoolExecutor(
            max_workers=min(dependency_security.MAX_HTTP_WORKERS, len(uncached_by_name)),
            thread_name_prefix="seeddesk-landing-dates",
        ) as pool:
            pending = {
                pool.submit(records.registry_index_name, group[0][1].name): group
                for group in uncached_by_name.values()
            }
            for future in as_completed(pending):
                group = pending[future]
                sample = group[0][1]
                try:
                    raw = future.result()
                except Exception as error:
                    for other in pending:
                        other.cancel()
                    raise JudgeUnavailable(
                        f"Could not read crates.io index for {sample.name} {sample.version}: {error}"
                    ) from error
                for identity, package in group:
                    published, undated_reason = _lookup_crate_date(package, raw)
                    crate_dates[identity] = (published, undated_reason)
                    if published is not None:
                        cache_key = _date_cache_key("crates.io", package.name, package.version, package.checksum)
                        date_cache[cache_key] = published
                        date_cache_dirty = True

    for identity, package in sorted(unique_crates.items()):
        published, undated_reason = crate_dates[identity]
        scopes = crate_scopes[identity]
        if published is None:
            releases.append(
                {
                    "kind": "young_release",
                    "ecosystem": "crates.io",
                    "name": package.name,
                    "version": package.version,
                    "sha256": package.checksum,
                    "reason": undated_reason or "This release could not be dated from crates.io's index.",
                    "eligible_date": None,
                    "listed": False,
                    "criteria": [],
                }
            )
            continue
        eligible = published + dependency_security.MINIMUM_RELEASE_AGE
        if now < eligible:
            missing_files: list[str] = []
            listed_reason: str | None = None
            needs_root = any(scope == "root" for scope, _ in scopes)
            needs_user = any(scope != "root" for scope, _ in scopes)
            if needs_user:
                reason = user_crate_freshness.get((package.name.casefold(), package.version))
                if reason is None:
                    missing_files.append("scripts/dependency_security.py")
                else:
                    listed_reason = reason
            if needs_root:
                reason = root_crate_freshness.get((package.name.casefold(), package.version))
                if reason is None:
                    missing_files.append("root/scripts/dependency_security.py")
                elif listed_reason is None:
                    listed_reason = reason
            listed = not missing_files
            if listed:
                final_reason = listed_reason or ""
            else:
                where = " and ".join(missing_files)
                final_reason = (
                    f"Published {published:%Y-%m-%d} (less than 30 days ago). "
                    f"The chat must add an entry to FRESHNESS_EXCEPTIONS in {where}."
                )
            releases.append(
                {
                    "kind": "young_release",
                    "ecosystem": "crates.io",
                    "name": package.name,
                    "version": package.version,
                    "sha256": package.checksum,
                    "reason": final_reason,
                    "eligible_date": eligible.strftime("%Y-%m-%d"),
                    "listed": listed,
                    "criteria": [],
                }
            )

    xwayland_recipe = document.get("xwayland_recipe")
    if xwayland_recipe is not None:
        if not isinstance(xwayland_recipe, str):
            raise ValueError("xwayland_recipe must be a string or null")
        try:
            stated = native_sources.pinned_versions(xwayland_recipe)
        except (native_sources.NativeSourceError, SyntaxError, ValueError) as error:
            refusals.append(f"Cannot read pinned X server sources from {native_sources.RECIPE}: {error}")
            stated = {}
        upstreams_by_name = {upstream.name: upstream for upstream in native_sources.UPSTREAMS}
        for name, (version, sha256) in sorted(stated.items()):
            cache_key = _date_cache_key("native", name, version, sha256)
            published = date_cache.get(cache_key)
            if published is None:
                upstream = upstreams_by_name.get(name)
                if upstream is not None:
                    try:
                        published = native_sources._published(upstream, version, records)
                    except Exception as error:
                        if dependency_security.caused_by_unavailable_record(error):
                            raise JudgeUnavailable(
                                f"Could not read upstream release listing for {name} {version}: {error}"
                            ) from error
                        published = None
                    else:
                        date_cache[cache_key] = published
                        date_cache_dirty = True
            listed_reason = user_native_freshness.get((name, version))
            if published is None:
                # A native pin that cannot be dated is asked like a young release.
                if listed_reason is not None:
                    reason = listed_reason
                else:
                    reason = (
                        "Upstream's release listing does not date this pinned X server source, "
                        "so it is treated as younger than 30 days. The chat must add an entry "
                        "to FRESHNESS_EXCEPTIONS in scripts/dependency_security.py."
                    )
                releases.append(
                    {
                        "kind": "young_release",
                        "ecosystem": "native",
                        "name": name,
                        "version": version,
                        "sha256": sha256,
                        "reason": reason,
                        "eligible_date": None,
                        "listed": listed_reason is not None,
                        "criteria": [],
                    }
                )
            else:
                eligible = published + dependency_security.MINIMUM_RELEASE_AGE
                if now < eligible:
                    if listed_reason is not None:
                        reason = listed_reason
                    else:
                        reason = (
                            f"Published {published:%Y-%m-%d} (less than 30 days ago). "
                            "The chat must add an entry to FRESHNESS_EXCEPTIONS in "
                            "scripts/dependency_security.py."
                        )
                    releases.append(
                        {
                            "kind": "young_release",
                            "ecosystem": "native",
                            "name": name,
                            "version": version,
                            "sha256": sha256,
                            "reason": reason,
                            "eligible_date": eligible.strftime("%Y-%m-%d"),
                            "listed": listed_reason is not None,
                            "criteria": [],
                        }
                    )

    if date_cache_dirty:
        try:
            _save_date_cache(date_cache_path, date_cache)
        except OSError as error:
            print(f"Could not save dependency date cache {date_cache_path}: {error}", file=sys.stderr, flush=True)

    if unique_crates:
        if standing_source is None:
            supplied_raw = document.get("standing_supplied") or os.environ.get(
                crate_standing.SUPPLIED_ENVIRONMENT
            )
            if isinstance(supplied_raw, str) and supplied_raw:
                standing_source = crate_standing.SuppliedStanding(Path(supplied_raw))
            else:
                # The judge runs outside every sandbox: it rebuilds the
                # host-only table under the usual rules, never reads a
                # sandbox's view of it or the shared store's table.
                standing_source = crate_standing.HostStanding(
                    opener=dependency_security.urlopen,
                    user_agent=dependency_security.USER_AGENT,
                    published=crate_standing.published_directory(),
                )
        try:
            table = standing_source.table({pkg.name for pkg in unique_crates.values()}, now)
        except crate_standing.StandingUnavailable as error:
            raise JudgeUnavailable(
                f"the crates' standing on crates.io could not be established: {error}"
            ) from error
        for identity, package in sorted(unique_crates.items()):
            verdict = table.get(package.name)
            if verdict is not None and verdict.established:
                continue
            scopes = crate_scopes[identity]
            key = (package.name, package.version)
            common_criteria: set[str] | None = None
            missing_audit_files: list[str] = []
            for scope, repository_name in sorted(scopes, key=lambda pair: (pair[0], pair[1] or "")):
                if scope == "root":
                    scope_criteria = set(root_audits.get(key, ()))
                    if not scope_criteria:
                        missing_audit_files.append("root/supply-chain/audits.toml")
                elif scope == "repository" and repository_name is not None:
                    repo_declared = repo_audits.get(repository_name, {})
                    scope_criteria = set(seeddesk_audits.get(key, ())) | set(repo_declared.get(key, ()))
                    if not scope_criteria:
                        missing_audit_files.append(f"{repository_name}/supply-chain/audits.toml")
                else:
                    scope_criteria = set(seeddesk_audits.get(key, ()))
                    if not scope_criteria:
                        missing_audit_files.append("supply-chain/audits.toml")
                common_criteria = (
                    scope_criteria
                    if common_criteria is None
                    else (common_criteria & scope_criteria)
                )
            ordered_criteria = [
                criterion for criterion in CRITERIA_ORDER if common_criteria and criterion in common_criteria
            ]
            shortfall = _crate_shortfall(package.name, table, now)
            listed = bool(ordered_criteria) and not missing_audit_files
            if listed:
                # SeedDesk's own words alone: the declaration's notes are the
                # change's text, which the card never presents as SeedDesk's.
                reason = shortfall
            else:
                where = " and ".join(dict.fromkeys(missing_audit_files)) or "supply-chain/audits.toml"
                reason = (
                    f"{shortfall} The chat must add a full audit declaration in {where}."
                )
            releases.append(
                {
                    "kind": "unestablished_crate",
                    "ecosystem": "crates.io",
                    "name": package.name,
                    "version": package.version,
                    "sha256": package.checksum,
                    "reason": reason,
                    "eligible_date": None,
                    "listed": listed,
                    "criteria": ordered_criteria if listed else [],
                }
            )

    kind_order = {"young_release": 0, "unestablished_crate": 1}
    releases.sort(
        key=lambda item: (
            kind_order.get(item["kind"], 99),
            item["ecosystem"],
            item["name"].casefold(),
            item["version"],
            item["sha256"],
        )
    )
    return {"schema": SCHEMA, "releases": releases, "refusals": refusals}


def main() -> int:
    raw = sys.stdin.buffer.read(MAX_STDIN_BYTES + 1)
    if len(raw) > MAX_STDIN_BYTES:
        print(f"landing dependency judge input exceeds {MAX_STDIN_BYTES} bytes", file=sys.stderr, flush=True)
        return 1
    try:
        document = json.loads(raw.decode("utf-8"))
        result = judge_document(document)
    except JudgeUnavailable as error:
        print(str(error), file=sys.stderr, flush=True)
        return RETRYABLE_EXIT
    except (UnicodeDecodeError, ValueError, RuntimeError, OSError) as error:
        print(f"landing dependency judge failed: {error}", file=sys.stderr, flush=True)
        return 1
    sys.stdout.write(json.dumps(result, separators=(",", ":"), sort_keys=True) + "\n")
    sys.stdout.flush()
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
