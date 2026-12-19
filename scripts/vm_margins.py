#!/usr/bin/env python3
"""Read what a VM layer's bounded waits had left of their budgets.

Every VM layer writes `.artifacts/vm-margins/<run>/margins.json`: for each
instrumented wait site, the budget it ran against, how long its slowest sample
took, and the least that was ever left. A check that meets a five-second
deadline with two hundred milliseconds to spare is a future flake, and this is
the command that says which checks those are.

    python3 scripts/vm_margins.py report .artifacts/vm-margins/desktop-0007
    python3 scripts/vm_margins.py compare <earlier> <later>

Both are descriptive. This command stores nothing, keeps no history, compares
nothing to a baseline, and never decides that a run is acceptable: that
judgement belongs with whoever owns per-check history, and the rules for it are
not here. It reads retained evidence and prints it.
"""

from __future__ import annotations

import argparse
import json
import math
from pathlib import Path
import sys

MARGIN_LEAF = "margins.json"
SUPPORTED_SCHEMAS = (1,)

LIMITS = [
    "Descriptive only: a tight margin is a warning about a machine slightly "
    "slower than this one, not a failure and not a measured flake rate.",
    "One run per document. Nothing here estimates how much a boundary varies "
    "between runs, and two runs differing is not yet a regression.",
    "Host load moves every margin at once. `budget_dilation` says how much "
    "this run's budgets were already stretched for it.",
    "Only the boundaries a document names can be compared; each keeps its "
    "tightest, and the rest are covered by the totals beside them.",
    "A settle window has no margin by construction. Those are reported apart, "
    "by how early anything ever arrived inside one.",
]


class MarginError(ValueError):
    pass


def read_document(path: Path) -> dict:
    """One margin document, from its own path, its run directory, or a root."""
    candidate = path
    if candidate.is_dir():
        direct = candidate / MARGIN_LEAF
        if direct.is_file():
            candidate = direct
        else:
            found = sorted(candidate.glob(f"*/{MARGIN_LEAF}"))
            if not found:
                raise MarginError(f"{path}: no {MARGIN_LEAF} below this directory")
            candidate = found[-1]
    try:
        document = json.loads(candidate.read_text(encoding="utf-8"))
    except (OSError, UnicodeError, ValueError) as error:
        raise MarginError(f"{candidate}: unreadable margin document: {error}") from error
    if not isinstance(document, dict):
        raise MarginError(f"{candidate}: expected a margin document object")
    schema = document.get("schema")
    if schema not in SUPPORTED_SCHEMAS:
        raise MarginError(
            f"{candidate}: margin schema {schema!r} is not one this command reads "
            f"({', '.join(str(value) for value in SUPPORTED_SCHEMAS)})"
        )
    document["path"] = str(candidate)
    return document


def identity(boundary: dict) -> tuple[str, str, str, str]:
    return (
        str(boundary.get("kind")),
        str(boundary.get("case_id")),
        str(boundary.get("helper_id")),
        str(boundary.get("call_site_id")),
    )


def name(boundary: dict) -> str:
    return (
        f"{boundary.get('kind')} {boundary.get('case_id')} "
        f"{boundary.get('call_site_id')}"
    )


def number(value: object) -> float | None:
    if type(value) not in (int, float) or not math.isfinite(float(value)):
        return None
    return float(value)


def tightest(document: dict) -> list[dict]:
    margins = document.get("margins", {})
    entries = margins.get("tightest", [])
    return [entry for entry in entries if isinstance(entry, dict)]


def never_matched(document: dict) -> list[dict]:
    margins = document.get("margins", {})
    return [entry for entry in margins.get("never_matched", []) if isinstance(entry, dict)]


def settle_windows(document: dict) -> dict:
    margins = document.get("margins", {})
    windows = margins.get("settle_windows", {})
    return windows if isinstance(windows, dict) else {}


def header(document: dict) -> str:
    margins = document.get("margins", {})
    windows = settle_windows(document)
    selection = document.get("selected_case") or "complete mode"
    instrumentation = document.get("instrumentation", {})
    return "\n".join(
        [
            f"{document.get('standing', 'unknown')} {document.get('mode')} VM layer"
            f" ({selection}), outcome {document.get('outcome')}",
            f"  {document['path']}",
            f"  budget dilation {document.get('budget_dilation')}",
            f"  {margins.get('boundaries', 0)} deadline boundaries over "
            f"{margins.get('samples', 0)} samples: {margins.get('matched', 0)} matched, "
            f"{margins.get('deadlines', 0)} ran out, {margins.get('errors', 0)} raised"
            + (
                f", {margins['unbudgeted']} had no budget to have a margin of"
                if margins.get("unbudgeted")
                else ""
            )
            + (
                f", {margins['omitted_boundaries']} boundaries omitted"
                if margins.get("omitted_boundaries")
                else ""
            ),
            f"  {windows.get('boundaries', 0)} settle windows over "
            f"{windows.get('samples', 0)} samples: {windows.get('held', 0)} held, "
            f"{windows.get('disturbed', 0)} disturbed",
            f"  instrumentation cost ≈ {instrumentation.get('estimated_seconds')}s "
            f"({instrumentation.get('per_sample_nanoseconds')}ns per sample, "
            f"{instrumentation.get('basis')})",
        ]
    )


def report_lines(document: dict, top: int, kind: str | None) -> list[str]:
    lines = [header(document), ""]
    entries = tightest(document)
    if kind is not None:
        entries = [entry for entry in entries if entry.get("kind") == kind]
    lines.append(f"Least margin first ({min(top, len(entries))} of {len(entries)}):")
    if not entries:
        lines.append("  (no deadline boundary in this run ever matched)")
    for entry in entries[:top]:
        remaining = number(entry.get("least_remaining_seconds"))
        fraction = number(entry.get("least_remaining_fraction"))
        widest = entry.get("widest_budget_seconds")
        spread = (
            f" (widest {widest}s)"
            if widest is not None and widest != entry.get("budget_seconds")
            else ""
        )
        lines.append(
            f"  {remaining:8.3f}s left of {entry.get('budget_seconds')}s"
            f" ({0.0 if fraction is None else fraction * 100:5.1f}%){spread}"
            f"  slowest {entry.get('slowest_seconds')}s"
            f"  {entry.get('samples')} samples  {name(entry)}"
        )
    never = never_matched(document)
    if kind is not None:
        never = [entry for entry in never if entry.get("kind") == kind]
    if never:
        lines += [
            "",
            f"Never matched ({min(top, len(never))} of {len(never)}) — usually a "
            "deliberate step inside a retry loop, occasionally a check that has "
            "stopped observing anything:",
        ]
        for entry in never[:top]:
            lines.append(
                f"  {entry.get('samples'):5d} samples of {entry.get('budget_seconds')}s"
                f"  {name(entry)}"
            )
    disturbed = [
        entry
        for entry in settle_windows(document).get("earliest_disturbed", [])
        if isinstance(entry, dict) and (kind is None or entry.get("kind") == kind)
    ]
    if disturbed:
        lines += [
            "",
            f"Settle windows something arrived inside ({len(disturbed)}), earliest first:",
        ]
        for entry in disturbed[:top]:
            arrived = number(entry.get("earliest_disturbance_seconds"))
            lines.append(
                f"  {0.0 if arrived is None else arrived:8.3f}s into "
                f"{entry.get('window_seconds')}s  {entry.get('disturbed')} of "
                f"{entry.get('samples')} disturbed  {name(entry)}"
            )
    return lines


def comparison(before: dict, after: dict) -> dict:
    earlier = {identity(entry): entry for entry in tightest(before)}
    later = {identity(entry): entry for entry in tightest(after)}
    shared = []
    for key in sorted(earlier.keys() & later.keys()):
        one, two = earlier[key], later[key]
        first = number(one.get("least_remaining_fraction"))
        second = number(two.get("least_remaining_fraction"))
        if first is None or second is None:
            continue
        shared.append(
            {
                "boundary": name(two),
                "kind": two.get("kind"),
                "before_fraction": first,
                "after_fraction": second,
                "fraction_change": second - first,
                "before_budget_seconds": one.get("budget_seconds"),
                "after_budget_seconds": two.get("budget_seconds"),
                "budget_changed": one.get("budget_seconds") != two.get("budget_seconds"),
                "before_remaining_seconds": one.get("least_remaining_seconds"),
                "after_remaining_seconds": two.get("least_remaining_seconds"),
            }
        )
    shared.sort(key=lambda entry: entry["fraction_change"])
    return {
        "before": {"path": before["path"], "mode": before.get("mode")},
        "after": {"path": after["path"], "mode": after.get("mode")},
        "modes_agree": before.get("mode") == after.get("mode"),
        "cases_agree": before.get("selected_case") == after.get("selected_case"),
        "before_dilation": before.get("budget_dilation"),
        "after_dilation": after.get("budget_dilation"),
        "shared_boundaries": len(shared),
        "only_before": sorted(name(earlier[key]) for key in earlier.keys() - later.keys()),
        "only_after": sorted(name(later[key]) for key in later.keys() - earlier.keys()),
        "boundaries": shared,
        "limits": LIMITS,
    }


def compare_lines(result: dict, top: int) -> list[str]:
    lines = [
        f"before {result['before']['path']} ({result['before']['mode']}, "
        f"dilation {result['before_dilation']})",
        f"after  {result['after']['path']} ({result['after']['mode']}, "
        f"dilation {result['after_dilation']})",
    ]
    if not result["modes_agree"] or not result["cases_agree"]:
        lines.append(
            "  These documents are not the same selection. Their boundaries are "
            "named the same way, but they did not run the same work."
        )
    lines += [
        "",
        f"{result['shared_boundaries']} boundaries both documents name; "
        f"{len(result['only_before'])} only in the earlier one, "
        f"{len(result['only_after'])} only in the later one.",
        "",
        "Largest loss of margin first:",
    ]
    entries = result["boundaries"]
    if not entries:
        lines.append("  (no boundary is named with a margin in both documents)")
    for entry in entries[:top]:
        marker = "  budget changed" if entry["budget_changed"] else ""
        lines.append(
            f"  {entry['fraction_change'] * 100:+7.1f}%"
            f"  {entry['before_fraction'] * 100:5.1f}% -> "
            f"{entry['after_fraction'] * 100:5.1f}%"
            f"  of {entry['before_budget_seconds']}s -> "
            f"{entry['after_budget_seconds']}s"
            f"  {entry['boundary']}{marker}"
        )
    lines += ["", "Limits:"] + [f"  - {limit}" for limit in LIMITS]
    return lines


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    commands = parser.add_subparsers(dest="command", required=True)
    one = commands.add_parser("report", help="what one run's waits had left")
    one.add_argument("document", type=Path)
    one.add_argument("--top", type=int, default=20)
    one.add_argument("--kind", default=None, help="only this bounded-wait family")
    one.add_argument("--json", action="store_true")
    two = commands.add_parser("compare", help="how one run's margins moved against another's")
    two.add_argument("before", type=Path)
    two.add_argument("after", type=Path)
    two.add_argument("--top", type=int, default=20)
    two.add_argument("--json", action="store_true")
    args = parser.parse_args(argv)
    if args.top <= 0:
        print("--top must be positive", file=sys.stderr)
        return 2
    try:
        if args.command == "report":
            document = read_document(args.document)
            if args.json:
                print(json.dumps(document, indent=2, sort_keys=True))
            else:
                print("\n".join(report_lines(document, args.top, args.kind)))
            return 0
        result = comparison(read_document(args.before), read_document(args.after))
        if args.json:
            print(json.dumps(result, indent=2, sort_keys=True))
        else:
            print("\n".join(compare_lines(result, args.top)))
        return 0
    except MarginError as error:
        print(str(error), file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.dont_write_bytecode = True
    raise SystemExit(main(sys.argv[1:]))
