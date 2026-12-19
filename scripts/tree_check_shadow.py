#!/usr/bin/env python3
"""The tree check's results kept and reused per (rule, file).

    tree_check_shadow.py summary STORE      what every check kept in STORE found, summed

A tree that changed still scans its changed files with every rule (`scripts/test_jobs.py check`), while unchanged
files whose code, settled rule context, path and content digest all match reuse their verified per-(rule, file)
results kept below `tree-check-pairs/` of the tree-check cache (`<common>/seeddesk/tree-check-cache/`, which
`SEEDDESK_TREE_CHECK_CACHE` names to a gate). Every check that scans with that cache writable (`check --kept STORE`,
every gate's; `scripts/tree_check_memo.py` names it) keys each rule's result for each file by:

- code: the interpreter and every source below the checker's `scripts/` the check's key read (`code_key`; the rules
  and everything they import live there, and `tree_check_memo` holds the loaded modules to those sources);
- rule, and what it settled from its files together before any file was read (`settle`, digested canonically);
- path, and the digest of exactly the bytes the rule read.

It reports reuse counts (`REUSE_WORDS`, on standard error, beside the check's own words) and records each check below
`records/`; `summary` sums them. A fault here falls back cleanly to a full fresh scan (`FAULT_WORDS`). `Shadow.observe`
also remains available to compare fresh results against kept digests (`WORDS`). The capability audit and the privilege
boundary, whose readings feed checks across files, are not kept; a rule's judgement of its files together
(`stale_findings`) is no reading of one file and is not kept either. A settled context that cannot be digested keeps
nothing of that rule (`unkept`). Only the `MAX_CODES` most recently written codes stay, each with the results of the
trees checked under it, at most `MAX_RESULTS`; the `MAX_RECORDS` newest records stay.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
from pathlib import Path
import secrets
import sys
from typing import Any, Mapping

SCRIPTS = Path(__file__).resolve().parent
if os.fspath(SCRIPTS) not in sys.path:
    sys.path.insert(0, os.fspath(SCRIPTS))
import atomic_file  # noqa: E402

#: Where in the tree-check cache the kept results lie.
DIRECTORY = "tree-check-pairs"
#: The form of a kept document, a record, and every digest here. A change takes a new number.
FORMAT = 2
#: How many codes' results stay, the most recently written (each a few megabytes for SeedDesk's tree).
MAX_CODES = 4
#: The length of the digests a result and a settled context are kept by: 64 bits, so two different ones look
#: equal only by a chance of one in 2**64 per comparison.
SHORT = 16
#: The most results one code's document keeps: the current tree's always, earlier trees' while there is room.
MAX_RESULTS = 400_000
#: How many records stay, the newest.
MAX_RECORDS = 2000
#: What a check that compared in shadow mode says, on standard error.
WORDS = ("Tree check shadow (nothing is taken from it): {compared} of {results} (rule, file) results were kept for "
         "this code, and {differ} differ.")
#: What a check that reused verified per-(rule, file) results says, on standard error.
REUSE_WORDS = ("Tree check pairs: reused {reused} of {results} (rule, file) results for this code, "
               "scanned {scanned}.")
#: What a check says when the shadow/pair cache failed; its verdict is the fresh scan's as always.
FAULT_WORDS = "Tree check shadow: nothing was compared or kept this time; the check's verdict is its own scan's."


class Unreadable(ValueError):
    """A value with no canonical form here: what it settles keeps nothing."""


def _canonical(value: Any) -> Any:
    """`value` as plain JSON whose order does not depend on how it was built."""
    if value is None or isinstance(value, (bool, int, str)):
        return value
    if isinstance(value, float):
        return ["float", value.hex()]
    if isinstance(value, bytes):
        return ["bytes", value.hex()]
    if isinstance(value, (list, tuple)):
        return [type(value).__name__, [_canonical(item) for item in value]]
    if isinstance(value, (set, frozenset)):
        return ["set", sorted((_canonical(item) for item in value), key=_text)]
    if isinstance(value, dict):
        return ["dict", sorted(([_canonical(key), _canonical(item)] for key, item in value.items()),
                               key=lambda pair: _text(pair[0]))]
    raise Unreadable(f"no canonical form for {type(value).__name__}")


def _text(value: Any) -> str:
    return json.dumps(value, sort_keys=True, separators=(",", ":"), ensure_ascii=True)


def _digest(value: Any) -> str:
    return hashlib.sha256(_text([FORMAT, _canonical(value)]).encode("ascii")).hexdigest()


def result_digest(outcome) -> str:
    """What one rule's reading of one file said, or what it raised (its kind and words), as it is kept."""
    if outcome.error is not None:
        return _digest(["raised", type(outcome.error).__name__, str(outcome.error)])[:SHORT]
    return _digest(["said", outcome.result])[:SHORT]


def code_key(observed: Mapping[str, tuple], checker: Path, interpreter: str) -> str:
    """The code a check ran: the interpreter, and every source below the checker's `scripts/` its key read (a
    `tree_check_memo.Key`'s `observed`, by path: a file's content digest first)."""
    below = os.path.join(os.path.realpath(checker), "scripts") + os.sep
    sources = sorted((path[len(below):], seen[0]) for path, seen in observed.items()
                     if path.startswith(below) and seen and seen[0] != "directory")
    return _digest(["code", interpreter, sources])


def _encode_outcome(settled_digest: str, outcome) -> list:
    """Serialize one rule's reading of one file for pair-cache storage.

    Clean passes (`[]`) omit the third element for compactness; non-empty findings store
    `[[finding, rule], ...]`; raised exceptions store `None` and are never reused from cache.
    """
    digest = result_digest(outcome)
    if outcome.error is not None:
        return [settled_digest, digest, None]
    if not outcome.result:
        return [settled_digest, digest]
    encoded = [[str(finding), str(rule)] for finding, rule in outcome.result]
    return [settled_digest, digest, encoded]


def _decode_reusable(entry: Any, expected_settled: str):
    """Return a list of `(finding, rule)` tuples when `entry` is a valid reusable cache record, else None."""
    if not isinstance(entry, list) or len(entry) not in (2, 3):
        return None
    if entry[0] != expected_settled or not isinstance(entry[1], str):
        return None
    if len(entry) == 2:
        return []
    payload = entry[2]
    if payload is None or not isinstance(payload, list):
        return None
    findings = []
    for item in payload:
        if not (isinstance(item, list) and len(item) == 2 and isinstance(item[0], str) and isinstance(item[1], str)):
            return None
        findings.append((item[0], item[1]))
    return findings


class Shadow:
    """The kept results of one tree-check cache, for one code."""

    def __init__(self, store: Path, *, code: str):
        self.directory = Path(store) / DIRECTORY
        self.code = code

    def _document(self) -> Path:
        return self.directory / f"code-{self.code}.json"

    def _kept(self) -> dict:
        try:
            with open(self._document(), "rb") as stream:
                document = json.loads(stream.read().decode("utf-8"))
        except (OSError, ValueError, RecursionError):
            return {}
        if not (isinstance(document, dict) and document.get("format") == FORMAT and document.get("code") == self.code
                and isinstance(document.get("files"), dict)):
            return {}
        return document["files"]

    def prepare(self, contents: Mapping[str, bytes], settled: Mapping[str, Mapping[str, Any]],
                rules: Mapping[str, Any]):
        """Split `rules` into reusable cached outcomes and remaining rules to scan fresh."""
        import tree_scan

        contexts: dict[str, str | None] = {}
        for rule, context in settled.items():
            try:
                contexts[rule] = _digest(["settled", context])[:SHORT]
            except (Unreadable, RecursionError):
                contexts[rule] = None
        kept = self._kept()
        reused: dict[str, dict[str, Any]] = {}
        remaining = dict(rules)
        content_digests: dict[str, str] = {}
        reused_count = 0
        if kept:
            for rule in settled:
                ctx = contexts[rule]
                rule_spec = rules.get(rule)
                if ctx is None or rule_spec is None:
                    continue
                keep_paths = []
                rule_reused: dict[str, Any] = {}
                for path in rule_spec.paths:
                    before = kept.get(path)
                    if not (isinstance(before, dict) and isinstance(before.get("rules"), dict)):
                        keep_paths.append(path)
                        continue
                    digest = content_digests.get(path)
                    if digest is None:
                        digest = hashlib.sha256(contents[path]).hexdigest()
                        content_digests[path] = digest
                    if before.get("content") != digest:
                        keep_paths.append(path)
                        continue
                    decoded = _decode_reusable(before["rules"].get(rule), ctx)
                    if decoded is None:
                        keep_paths.append(path)
                        continue
                    rule_reused[path] = tree_scan.Outcome(decoded)
                    reused_count += 1
                if rule_reused:
                    reused[rule] = rule_reused
                    remaining[rule] = tree_scan.Rule(tuple(keep_paths), rule_spec.read)
        return reused, remaining, contexts, content_digests, kept, reused_count

    def finish(self, contents: Mapping[str, bytes], settled: Mapping[str, Mapping[str, Any]],
               found: Mapping[str, Mapping[str, Any]], contexts: Mapping[str, str | None],
               content_digests: dict[str, str], kept: dict, reused_count: int) -> dict:
        """Persist fresh + reused `(rule, file)` outcomes and record the check summary."""
        fresh: dict[str, dict] = {}
        results = unkept = 0
        for rule in settled:
            ctx = contexts.get(rule)
            for path, outcome in found.get(rule, {}).items():
                if ctx is None:
                    unkept += 1
                    continue
                digest = content_digests.get(path)
                if digest is None:
                    digest = hashlib.sha256(contents[path]).hexdigest()
                    content_digests[path] = digest
                entry = fresh.setdefault(path, {"content": digest, "rules": {}})
                entry["rules"][rule] = _encode_outcome(ctx, outcome)
                results += 1
        self._keep(kept, fresh)
        scanned_count = max(0, results - reused_count)
        record = {
            "format": FORMAT, "code": self.code, "results": results,
            "reused": reused_count, "scanned": scanned_count,
            "compared": 0, "differ": 0, "differences": [], "unkept": unkept,
        }
        self._record(record)
        return record

    def observe(self, contents: Mapping[str, bytes], settled: Mapping[str, Mapping[str, Any]],
                found: Mapping[str, Mapping[str, Any]]) -> dict:
        """Compare every result of `found` ({rule: {path: Outcome}}) of the rules in `settled` ({rule: what it
        settled}) with the one kept, keep the fresh ones and record what was found; the record."""
        contexts: dict[str, str | None] = {}
        for rule, context in settled.items():
            try:
                contexts[rule] = _digest(["settled", context])[:SHORT]
            except (Unreadable, RecursionError):
                contexts[rule] = None
        kept = self._kept()
        fresh: dict[str, dict] = {}
        results = compared = unkept = 0
        differences = []
        content_digests: dict[str, str] = {}
        for rule in settled:
            for path, outcome in found.get(rule, {}).items():
                if contexts[rule] is None:
                    unkept += 1
                    continue
                if path not in content_digests:
                    content_digests[path] = hashlib.sha256(contents[path]).hexdigest()
                entry = fresh.setdefault(path, {"content": content_digests[path], "rules": {}})
                result = result_digest(outcome)
                entry["rules"][rule] = _encode_outcome(contexts[rule], outcome)
                results += 1
                before = kept.get(path)
                if (isinstance(before, dict) and before.get("content") == content_digests[path]
                        and isinstance(before.get("rules"), dict)):
                    earlier = before["rules"].get(rule)
                    if isinstance(earlier, list) and len(earlier) >= 2 and earlier[0] == contexts[rule]:
                        compared += 1
                        if earlier[1] != result:
                            differences.append([rule, path])
        self._keep(kept, fresh)
        record = {"format": FORMAT, "code": self.code, "results": results, "compared": compared,
                  "differ": len(differences), "differences": sorted(differences)[:100], "unkept": unkept}
        self._record(record)
        return record

    def _keep(self, kept: dict, fresh: dict) -> None:
        files = dict(fresh)
        room = MAX_RESULTS - sum(len(entry["rules"]) for entry in fresh.values())
        for path, entry in kept.items():
            if path in files or not (isinstance(entry, dict) and isinstance(entry.get("rules"), dict)):
                continue
            if len(entry["rules"]) > room:
                break
            files[path] = entry
            room -= len(entry["rules"])
        # Kept by path: a file of an earlier tree that this tree holds too stays only with this tree's content.
        self.directory.mkdir(parents=True, exist_ok=True)
        data = json.dumps({"format": FORMAT, "code": self.code, "files": files}, separators=(",", ":"))
        atomic_file.write_text(self._document(), data + "\n")
        self._evict("code-", MAX_CODES)

    def _record(self, record: dict) -> None:
        records = self.directory / "records"
        records.mkdir(parents=True, exist_ok=True)
        numbers = [_sequence(path.name) for path in records.glob("record-*.json")]
        record["sequence"] = max((number for number in numbers if number is not None), default=0) + 1
        name = f"record-{record['sequence']:09d}-{secrets.token_hex(4)}.json"
        atomic_file.write_text(records / name, json.dumps(record, sort_keys=True) + "\n")
        _evict(records, "record-", MAX_RECORDS)

    def _evict(self, prefix: str, keep: int) -> None:
        _evict(self.directory, prefix, keep)


def _sequence(name: str) -> int | None:
    try:
        return int(name.split("-", 2)[1])
    except (IndexError, ValueError):
        return None


def _evict(directory: Path, prefix: str, keep: int) -> None:
    entries = []
    for path in directory.glob(f"{prefix}*.json"):
        try:
            entries.append((path.stat().st_mtime_ns, path.name, path))
        except OSError:
            continue
    entries.sort(reverse=True)
    for _mtime, _name, path in entries[keep:]:
        try:
            path.unlink()
        except OSError:
            continue


def summary(store: Path) -> str:
    """What every recorded check found, summed, and the differences the newest records name."""
    records = []
    directory = Path(store) / DIRECTORY / "records"
    for path in sorted(directory.glob("record-*.json")) if directory.is_dir() else []:
        try:
            record = json.loads(path.read_text(encoding="utf-8"))
        except (OSError, ValueError):
            continue
        if isinstance(record, dict) and record.get("format") in (1, FORMAT):
            records.append(record)
    results = sum(record.get("results", 0) for record in records)
    reused = sum(record.get("reused", 0) for record in records)
    compared = sum(record.get("compared", 0) for record in records)
    differ = sum(record.get("differ", 0) for record in records)
    lines = [f"Tree check shadow: {len(records)} checks, {results} results, {reused} reused, "
             f"{compared} results compared, {differ} differ."]
    for record in records[-20:]:
        for rule, path in record.get("differences", []):
            lines.append(f"  - check {record.get('sequence')}: {rule} on {path}")
    return "\n".join(lines)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("summary", help="what every check kept in STORE found, summed").add_argument("store", type=Path)
    arguments = parser.parse_args(argv)
    print(summary(arguments.store))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
