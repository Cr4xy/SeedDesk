#!/usr/bin/env python3
"""Capture and diff non-test production code coverage for Rust and Python."""

from __future__ import annotations

import argparse
import fnmatch
import json
import os
from pathlib import Path, PurePosixPath
import re
import shutil
import signal
import subprocess
import sys
import trace as trace_module
import types
import unittest
import uuid

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import atomic_file  # noqa: E402

SCHEMA = 1
SNAPSHOT_KIND = "seeddesk-production-coverage-snapshot"
REMAPPED_ROOT = "/seeddesk"
EXTERNAL_RE = re.compile(r"(^/rustc/|/\.cargo/(registry|git)/|/\.rustup/|/third-party/|/\.artifacts/|/target/)")
RUST_TEST_DIRS = frozenset({"tests", "benches", "examples"})
RUST_TEST_NAMES = frozenset({"tests.rs", "test.rs", "test_support.rs", "test_helpers.rs"})
RUST_TEST_SUFFIXES = ("_tests.rs", "_test_support.rs", "_test_helpers.rs")
RUST_ITEM_KW = frozenset({"pub", "async", "unsafe", "const", "extern", "fn", "mod", "impl", "struct", "enum", "trait", "type", "static", "use", "macro_rules", "default"})
PY_TEST_NAMES = frozenset({"tests.py", "conftest.py"})
PY_TEST_SUFFIXES = ("_test.py", "_tests.py")
SKIP_DIRS = frozenset({"__pycache__", ".git", ".artifacts", "target", "node_modules"})
_RUST_TOK_RE = re.compile(
    r"(?P<lcom>//[^\n]*)|(?P<bcom>/\*)|(?P<raw>(?<![A-Za-z0-9_])[bc]?r(?P<hashes>#*)\")"
    r"|(?P<str>(?<![A-Za-z0-9_])[bc]?\"(?:\\.|[^\"\\])*\")"
    r"|(?P<chr>(?<![A-Za-z0-9_])b?'(?:\\(?:x[0-9a-fA-F]{2}|u\{[0-9a-fA-F_]+\}|.)|[^'\\\n])')"
    r"|(?P<ident>[A-Za-z_][A-Za-z0-9_]*)|(?P<punct>[#\[\]{}();,!])",
    re.DOTALL,
)


class CoverageDiffError(RuntimeError):
    """Raised on invalid coverage inputs, tooling errors, or malformed snapshots."""


def normalize_relative_path(path_text: str, root: Path | None = None) -> str | None:
    norm = path_text.replace("\\", "/")
    if norm.startswith(f"{REMAPPED_ROOT}/"):
        rel = norm.removeprefix(f"{REMAPPED_ROOT}/")
    elif root is not None and norm.startswith(prefix := root.resolve().as_posix().rstrip("/") + "/"):
        rel = norm.removeprefix(prefix)
    elif not norm.startswith("/"):
        rel = norm.removeprefix("./")
    else:
        return None
    if not rel or EXTERNAL_RE.search("/" + rel):
        return None
    p = PurePosixPath(rel)
    return None if p.is_absolute() or ".." in p.parts else p.as_posix()


def is_rust_test_file(relative_path: str) -> bool:
    p = PurePosixPath(relative_path)
    return any(part in RUST_TEST_DIRS for part in p.parts[:-1]) or p.name in RUST_TEST_NAMES or p.name.endswith(RUST_TEST_SUFFIXES)


def is_python_test_file(relative_path: str) -> bool:
    p = PurePosixPath(relative_path)
    if p.name in PY_TEST_NAMES or p.name.endswith(PY_TEST_SUFFIXES):
        return True
    if p.name.startswith("test_"):
        return not (len(p.parts) >= 2 and p.parts[0] == "scripts" and "tests" not in p.parts)
    return False


def _matches_prefixes(rel: str, prefixes: tuple[str, ...]) -> bool:
    if not prefixes:
        return True
    for raw in prefixes:
        p = raw.replace("\\", "/").strip().removeprefix("./").rstrip("/")
        if p and (rel == p if p.endswith(".rs") else (rel == p or rel.startswith((p + "/", p + ".")))):
            return True
    return False


def _is_cfg_test_attr(body: str) -> bool:
    compact = re.sub(r"\s+", "", body)
    if not (compact.startswith("cfg(") and compact.endswith(")")):
        return False
    inner = compact[4:-1]
    if inner == "test":
        return True
    if not (inner.startswith("all(") and inner.endswith(")")):
        return False
    depth, start, parts = 0, 0, []
    args = inner[4:-1]
    for i, ch in enumerate(args):
        depth += (ch == "(") - (ch == ")")
        if ch == "," and depth == 0:
            parts.append(args[start:i])
            start = i + 1
    parts.append(args[start:])
    return "test" in parts


def _tokenize_rust(source: str) -> list[tuple[str, str, int]]:
    tokens: list[tuple[str, str, int]] = []
    pos, line, length = 0, 1, len(source)
    while pos < length and (m := _RUST_TOK_RE.search(source, pos)) is not None:
        line += source.count("\n", pos, m.start())
        kind, pos = m.lastgroup, m.end()
        if kind == "bcom":
            depth = 1
            while pos < length and depth > 0:
                if source[pos:pos + 2] == "/*":
                    depth, pos = depth + 1, pos + 2
                elif source[pos:pos + 2] == "*/":
                    depth, pos = depth - 1, pos + 2
                else:
                    line += source[pos] == "\n"
                    pos += 1
        elif kind == "raw":
            closer = '"' + m.group("hashes")
            end = source.find(closer, pos)
            line += source.count("\n", pos, length if end == -1 else end)
            pos = length if end == -1 else end + len(closer)
        elif kind in ("str", "chr", "lcom"):
            line += m.group(0).count("\n")
        else:
            tokens.append((kind or "punct", m.group(0), line))
    return tokens


def find_cfg_test_line_ranges(source: str) -> list[tuple[int, int]]:
    """Return inclusive (start_line, end_line) spans of inline #[cfg(test)] / #![cfg(test)] blocks."""
    tokens = _tokenize_rust(source)
    total_lines, ranges, pos, count, outer_brace = source.count("\n") + 1, [], 0, len(tokens), 0

    def read_attr(start: int) -> tuple[bool, str, int] | None:
        if start + 1 >= count or tokens[start][1] != "#":
            return None
        inner = tokens[start + 1][1] == "!"
        oi = start + 2 if inner else start + 1
        if oi >= count or tokens[oi][1] != "[":
            return None
        depth, idx, parts = 1, oi + 1, []
        while idx < count and depth > 0:
            tok = tokens[idx][1]
            depth += (tok == "[") - (tok == "]")
            if depth == 0:
                return inner, "".join(parts), idx + 1
            parts.append(tok)
            idx += 1
        return None

    while pos < count:
        if (attr := read_attr(pos)) is None:
            outer_brace = max(0, outer_brace + (tokens[pos][1] == "{") - (tokens[pos][1] == "}"))
            pos += 1
            continue
        is_inner, body, idx = attr
        if not _is_cfg_test_attr(body):
            pos = idx
            continue
        start_line = tokens[pos][2]
        if is_inner and outer_brace == 0:
            ranges.append((start_line, total_lines))
            break
        while not is_inner and idx < count and (stk := read_attr(idx)) is not None and not stk[0]:
            idx = stk[2]
        is_item = not is_inner and idx < count and tokens[idx][0] == "ident" and tokens[idx][1] in RUST_ITEM_KW
        brace = paren = bracket = 0
        saw_brace, end_line = False, start_line
        while idx < count:
            tok, tline = tokens[idx][1], tokens[idx][2]
            if tok == "{":
                brace, saw_brace = brace + 1, True
            elif tok == "}":
                if brace == 0:
                    end_line = max(start_line, tline - 1)
                    break
                brace -= 1
                if not is_inner and brace == 0 and saw_brace:
                    end_line, idx = tline, idx + 1
                    break
            elif tok in "()[]":
                paren = max(0, paren + (tok == "(") - (tok == ")"))
                bracket = max(0, bracket + (tok == "[") - (tok == "]"))
            elif not is_inner and brace == paren == bracket == 0 and (tok == ";" or (tok == "," and not is_item)):
                end_line, idx = tline, idx + 1
                break
            end_line, idx = tline, idx + 1
        ranges.append((start_line, end_line))
        pos = idx
    return ranges


def _lines_from_segments(segments: list[list[object]]) -> tuple[set[int], set[int]]:
    by_line: dict[int, list[tuple[int, int, bool, bool, bool]]] = {}
    for seg in segments:
        if isinstance(seg, list) and len(seg) >= 5:
            by_line.setdefault(int(seg[0]), []).append(
                (int(seg[1]), int(seg[2]), bool(seg[3]), bool(seg[4]), bool(seg[5]) if len(seg) > 5 else False)
            )
    covered, uncovered, wrapped, prev_line = set(), set(), None, None
    for line in sorted(by_line):
        entries = sorted(by_line[line], key=lambda item: item[0])
        if prev_line is not None and wrapped and wrapped[1] and not wrapped[2]:
            (covered if wrapped[0] > 0 else uncovered).update(range(prev_line + 1, line))
        entry_counts = [c for _, c, has, is_e, is_g in entries if has and is_e and not is_g]
        wrap_ok = bool(wrapped and wrapped[1] and not wrapped[2] and not (entries[0][0] == 1 and not entries[0][2]))
        if entry_counts:
            best = max(entry_counts + ([wrapped[0]] if wrap_ok and entries[0][0] > 1 else []))
            (covered if best > 0 else uncovered).add(line)
        elif wrap_ok:
            (covered if wrapped[0] > 0 else uncovered).add(line)
        wrapped, prev_line = (entries[-1][1], entries[-1][2], entries[-1][4]), line
    return covered, uncovered


def _lines_from_regions(regions: dict[tuple[int, int, int, int], bool]) -> tuple[set[int], set[int]]:
    best: dict[int, tuple[tuple[int, int], bool]] = {}
    for (sl, sc, el, ec), is_cov in regions.items():
        span = (el - sl, ec - sc if el == sl else 10**9)
        for line in range(sl, el + 1):
            prev = best.get(line)
            if prev is None or span < prev[0]:
                best[line] = (span, is_cov)
            elif span == prev[0]:
                best[line] = (span, prev[1] or is_cov)
    return {ln for ln, (_, c) in best.items() if c}, {ln for ln, (_, c) in best.items() if not c}


def _build_snapshot(language: str, files: dict[str, dict[str, object]]) -> dict[str, object]:
    ordered = {p: files[p] for p in sorted(files)}
    return {
        "schema": SCHEMA,
        "kind": SNAPSHOT_KIND,
        "language": language,
        "files": ordered,
        "summary": {
            "file_count": len(ordered),
            "covered_lines": sum(int(e.get("covered_line_count", len(e.get("covered_lines", ())))) for e in ordered.values()),
            "total_lines": sum(int(e["total_lines"]) for e in ordered.values()),
            "covered_regions": sum(int(e.get("covered_region_count", 0)) for e in ordered.values()),
            "total_regions": sum(int(e.get("total_regions", 0)) for e in ordered.values()),
        },
    }


def parse_llvm_cov_export(
    payload: object, root: Path | None = None, *, module_prefixes: tuple[str, ...] = (), source_texts: dict[str, str] | None = None,
) -> dict[str, object]:
    if not isinstance(payload, dict) or payload.get("type") != "llvm.coverage.json.export":
        raise CoverageDiffError("unsupported llvm-cov export type")
    version = payload.get("version")
    try:
        major = int(version.partition(".")[0]) if isinstance(version, str) else -1
    except ValueError as err:
        raise CoverageDiffError(f"invalid llvm-cov export version: {version!r}") from err
    if major not in (2, 3) or not isinstance(data := payload.get("data"), list) or not data:
        raise CoverageDiffError("unsupported llvm-cov export version or empty data")

    cfg_cache: dict[str, list[tuple[int, int]]] = {}

    def excluded(rel: str) -> list[tuple[int, int]]:
        if rel not in cfg_cache:
            text = source_texts.get(rel) if source_texts is not None else None
            if text is None and root is not None and (cand := root / rel).is_file() and not cand.is_symlink():
                text = cand.read_text(encoding="utf-8", errors="replace")
            cfg_cache[rel] = find_cfg_test_line_ranges(text) if text is not None else []
        return cfg_cache[rel]

    def keep(filename: str) -> str | None:
        rel = normalize_relative_path(filename, root)
        return rel if rel and rel.endswith(".rs") and not is_rust_test_file(rel) and _matches_prefixes(rel, module_prefixes) else None

    file_regions: dict[str, dict[tuple[int, int, int, int], bool]] = {}
    file_seg_lines: dict[str, tuple[set[int], set[int]]] = {}
    file_summaries: dict[str, tuple[int, int, int, int]] = {}
    for unit in data:
        if not isinstance(unit, dict):
            raise CoverageDiffError("invalid llvm-cov data unit")
        for entry in unit.get("files") or ():
            if not isinstance(entry, dict) or not isinstance(entry.get("filename"), str):
                continue
            rel = keep(entry["filename"])
            if rel is None:
                continue
            segments = entry.get("segments")
            if isinstance(segments, list) and segments:
                cov, uncov = _lines_from_segments(segments)
                dst = file_seg_lines.setdefault(rel, (set(), set()))
                dst[0].update(cov)
                dst[1].update(uncov)
            elif isinstance(summary := entry.get("summary"), dict):
                l_sum = summary.get("lines") if isinstance(summary.get("lines"), dict) else {}
                r_sum = summary.get("regions") if isinstance(summary.get("regions"), dict) else {}
                file_summaries[rel] = (
                    int(l_sum.get("covered", 0)),
                    int(l_sum.get("count", 0)),
                    int(r_sum.get("covered", 0)),
                    int(r_sum.get("count", 0)),
                )
        for func in unit.get("functions") or ():
            if not isinstance(func, dict) or not isinstance(func.get("filenames"), list) or not isinstance(func.get("regions"), list):
                continue
            fnames = func["filenames"]
            for reg in func["regions"]:
                if isinstance(reg, list) and len(reg) >= 8 and reg[7] == 0:
                    sl, sc, el, ec, cnt, fidx = (int(reg[i]) for i in range(6))
                    if 0 <= fidx < len(fnames) and (rel := keep(str(fnames[fidx]))) is not None and not any(a <= sl <= b for a, b in excluded(rel)):
                        rmap = file_regions.setdefault(rel, {})
                        rmap[(sl, sc, el, ec)] = rmap.get((sl, sc, el, ec), False) or (cnt > 0)

    files_out: dict[str, dict[str, object]] = {}
    for rel in sorted(set(file_regions) | set(file_seg_lines) | set(file_summaries)):
        excl, rmap = excluded(rel), file_regions.get(rel, {})
        if rel in file_seg_lines or rmap:
            raw_cov, raw_uncov = file_seg_lines[rel] if rel in file_seg_lines else _lines_from_regions(rmap)
            cov_lines = sorted(ln for ln in raw_cov if not any(a <= ln <= b for a, b in excl))
            uncov_lines = sorted(ln for ln in (raw_uncov - raw_cov) if not any(a <= ln <= b for a, b in excl))
            cov_regions = [list(k) for k, hit in sorted(rmap.items()) if hit]
            if cov_lines or uncov_lines or rmap:
                files_out[rel] = {
                    "covered_lines": cov_lines,
                    "uncovered_lines": uncov_lines,
                    "covered_line_count": len(cov_lines),
                    "total_lines": len(cov_lines) + len(uncov_lines),
                    "covered_regions": cov_regions,
                    "covered_region_count": len(cov_regions),
                    "total_regions": len(rmap),
                }
        elif rel in file_summaries:
            l_cov, l_tot, r_cov, r_tot = file_summaries[rel]
            if l_tot or r_tot:
                files_out[rel] = {
                    "covered_line_count": l_cov,
                    "total_lines": l_tot,
                    "covered_region_count": r_cov,
                    "total_regions": r_tot,
                }
    return _build_snapshot("rust", files_out)


def _run_group(command: list[str], cwd: Path, *, stdout: object = None) -> int:
    proc = subprocess.Popen(command, cwd=cwd, stdout=stdout, start_new_session=True)
    try:
        rc = proc.wait()
        return 128 + -rc if rc < 0 else rc
    except KeyboardInterrupt:
        for sig in (signal.SIGTERM, signal.SIGKILL):
            if proc.poll() is None:
                try:
                    os.killpg(proc.pid, sig)
                    proc.wait(timeout=5)
                except (ProcessLookupError, subprocess.TimeoutExpired):
                    continue
        raise


def _compile_rust_objects(command: list[str], root: Path, target_dir: Path) -> tuple[int, list[Path]]:
    proc = subprocess.Popen(command, cwd=root, stdout=subprocess.PIPE, text=True, start_new_session=True)
    test_bins, other_bins, target_root = set(), set(), target_dir.resolve()
    assert proc.stdout is not None
    try:
        for line in proc.stdout:
            try:
                msg = json.loads(line)
            except json.JSONDecodeError:
                print(line, end="")
                continue
            if not isinstance(msg, dict):
                continue
            if msg.get("reason") == "compiler-message" and isinstance(rendered := (msg.get("message") or {}).get("rendered"), str):
                print(rendered, end="" if rendered.endswith("\n") else "\n", file=sys.stderr)
            elif msg.get("reason") == "compiler-artifact":
                exe, prof, kinds = msg.get("executable"), msg.get("profile"), (msg.get("target") or {}).get("kind")
                if isinstance(exe, str) and isinstance(prof, dict) and isinstance(kinds, list) and "custom-build" not in kinds:
                    is_test, is_bin = prof.get("test") is True, prof.get("test") is False and "bin" in kinds
                    if (is_test or is_bin) and (cand := Path(exe).resolve()).is_relative_to(target_root) and os.access(cand, os.X_OK):
                        (test_bins if is_test else other_bins).add(cand)
        rc = proc.wait()
        return (128 + -rc if rc < 0 else rc), [*sorted(test_bins), *sorted(other_bins - test_bins)]
    except KeyboardInterrupt:
        if proc.poll() is None:
            try:
                os.killpg(proc.pid, signal.SIGTERM)
                proc.wait(timeout=5)
            except (ProcessLookupError, subprocess.TimeoutExpired):
                pass
        raise
    finally:
        proc.stdout.close()


def capture_rust(
    root: Path, out_path: Path, cargo_args: list[str], *,
    manifest_path: Path | None = None, packages: list[str] | None = None, modules: list[str] | None = None, target_dir: Path | None = None,
) -> int:
    import feature_coverage

    root = root.resolve()
    identity, tools = feature_coverage.probe_coverage_tools(root)
    if tools is None:
        print(f"coverage_diff: LLVM coverage tools unavailable: {identity.get('status')}", file=sys.stderr)
        return 2
    cov_base = root
    for part in (".artifacts", "feature-coverage", "coverage-diff"):
        cov_base = cov_base / part
        cov_base.mkdir(exist_ok=True)
    resolved_target = (
        (target_dir if target_dir.is_absolute() else root / target_dir).resolve()
        if target_dir is not None
        else cov_base / "target"
    )
    resolved_target.mkdir(parents=True, exist_ok=True)
    work = cov_base / f"run-{os.getpid()}-{uuid.uuid4().hex[:10]}"
    work.mkdir(mode=0o700)
    raw_dir = work / "raw"
    raw_dir.mkdir(mode=0o700)

    full_args = [arg for pkg in (packages or ()) for arg in ("-p", pkg)] + list(cargo_args)
    build_args = full_args[:full_args.index("--")] if "--" in full_args else list(full_args)

    def cargo_cmd(args: list[str]) -> list[str]:
        cmd = [os.fspath(root / "scripts/cargo.sh")]
        if manifest_path is not None:
            resolved_manifest = (manifest_path if manifest_path.is_absolute() else root / manifest_path).resolve()
            cmd.extend(("--manifest-path", os.fspath(resolved_manifest)))
        return [*cmd, "--target-dir", os.fspath(resolved_target), "--rust-coverage-profile-dir", os.fspath(raw_dir), "test", *args]

    try:
        compile_args = [a for a in build_args if a != "--no-run" and not a.startswith("--message-format")]
        compile_args.extend(("--no-run", "--message-format=json-render-diagnostics"))
        status, objects = _compile_rust_objects(cargo_cmd(compile_args), root, resolved_target)
        if status != 0 or not objects:
            if status == 0:
                print("coverage_diff: cargo test --no-run produced no executables", file=sys.stderr)
            return status or 1
        for stale in raw_dir.glob("*.profraw"):
            stale.unlink()
        if (rc := _run_group(cargo_cmd(full_args), root)) != 0:
            return rc
        raw_profiles = sorted(p for p in raw_dir.glob("*.profraw") if p.is_file() and not p.is_symlink())
        if not raw_profiles:
            print("coverage_diff: test execution wrote no .profraw profiles", file=sys.stderr)
            return 1
        plist, merged, export_path = work / "profiles.list", work / "merged.profdata", work / "export.json"
        atomic_file.write_text(plist, "".join(f"{p}\n" for p in raw_profiles), encoding="utf-8")
        if (rc := _run_group([os.fspath(tools.profdata), "merge", "--sparse", f"--input-files={plist}", f"--output={merged}"], root)) != 0:
            return rc
        export_cmd = [
            os.fspath(tools.cov), "export", "--format=text", f"--instr-profile={merged}", "--skip-expansions", "--skip-branches",
            f"--ignore-filename-regex={EXTERNAL_RE.pattern}", os.fspath(objects[0]),
            *(arg for obj in objects[1:] for arg in ("--object", os.fspath(obj))),
        ]
        with atomic_file.replacing(export_path, "wb") as handle:
            if (rc := _run_group(export_cmd, root, stdout=handle)) != 0:
                return rc
        snapshot = parse_llvm_cov_export(json.loads(export_path.read_text(encoding="utf-8")), root, module_prefixes=tuple(modules or ()))
        out_path.parent.mkdir(parents=True, exist_ok=True)
        atomic_file.write_text(out_path, json.dumps(snapshot, indent=2, sort_keys=True) + "\n", encoding="utf-8")
        s = snapshot["summary"]
        print(f"Captured Rust production coverage: {s['file_count']} files, {s['covered_lines']}/{s['total_lines']} lines, {s['covered_regions']}/{s['total_regions']} regions -> {out_path}")
        return 0
    finally:
        shutil.rmtree(work, ignore_errors=True)


def _python_executable_lines(path: Path) -> set[int]:
    lines, stack = set(), [compile(path.read_text(encoding="utf-8", errors="replace"), os.fspath(path), "exec")]
    while stack:
        code = stack.pop()
        lines.update(ln for _, _, ln in code.co_lines() if ln is not None and ln > 0)
        stack.extend(c for c in code.co_consts if isinstance(c, types.CodeType))
    return lines


def _collect_python_sources(root: Path, sources: list[str]) -> dict[str, tuple[str, Path]]:
    resolved_root, tracked = root.resolve(), {}

    def register(path: Path, *, explicit: bool) -> None:
        if path.is_symlink() or not path.is_file() or path.suffix != ".py":
            return
        real_path = Path(os.path.realpath(path))
        rel = real_path.relative_to(resolved_root).as_posix() if real_path.is_relative_to(resolved_root) else real_path.as_posix()
        if explicit or not is_python_test_file(rel):
            tracked[os.fspath(real_path)] = (rel, real_path)

    for raw in sources:
        cand = Path(raw) if Path(raw).is_absolute() else resolved_root / raw
        if not cand.exists():
            raise CoverageDiffError(f"python source path does not exist: {raw}")
        if cand.is_file():
            register(cand, explicit=True)
        else:
            for dirpath, dirnames, filenames in os.walk(cand):
                dirnames[:] = sorted(d for d in dirnames if d not in SKIP_DIRS)
                for name in sorted(filenames):
                    if name.endswith(".py"):
                        register(Path(dirpath) / name, explicit=False)
    if not tracked:
        raise CoverageDiffError("no non-test Python source files matched --source")
    return tracked


def capture_python(root: Path, out_path: Path, sources: list[str], unittest_args: list[str]) -> int:
    if not unittest_args:
        print("coverage_diff: capture-python requires unittest arguments after --", file=sys.stderr)
        return 2
    resolved_root = root.resolve()
    tracked = _collect_python_sources(resolved_root, sources)
    executed: dict[str, set[int]] = {rel: set() for rel, _ in tracked.values()}
    cache: dict[str, str | None] = {}

    def resolve_rel(co_filename: str) -> str | None:
        if co_filename not in cache:
            entry = None if co_filename.startswith("<") else tracked.get(os.path.realpath(co_filename))
            cache[co_filename] = entry[0] if entry is not None else None
        return cache[co_filename]

    argv_tail = list(unittest_args)
    if argv_tail[0].endswith(".py"):
        cand = Path(argv_tail[0])
        resolved_test = cand if cand.is_absolute() else resolved_root / cand
        if resolved_test.is_file():
            argv_tail = [
                "discover", "-s", os.fspath(resolved_test.parent), "-t", os.fspath(resolved_test.parent),
                "-p", resolved_test.name, *argv_tail[1:],
            ]

    orig_sys_path = list(sys.path)
    if os.fspath(resolved_root) not in sys.path:
        sys.path.insert(0, os.fspath(resolved_root))
    mon, tool_id, program = getattr(sys, "monitoring", None), None, None
    if mon is not None:
        for cid in (mon.COVERAGE_ID, 2, 3, 4, 5):
            try:
                mon.use_tool_id(cid, "coverage_diff")
                tool_id = cid
                break
            except ValueError:
                continue
    try:
        try:
            loader = unittest.TestLoader()
            if mon is not None and tool_id is not None:
                disable = mon.DISABLE

                def on_line(code: types.CodeType, lineno: int) -> object:
                    if (rel := resolve_rel(code.co_filename)) is not None:
                        executed[rel].add(lineno)
                    return disable

                mon.register_callback(tool_id, mon.events.LINE, on_line)
                mon.set_events(tool_id, mon.events.LINE)
                mon.restart_events()
                program = unittest.main(module=None, argv=["unittest", *argv_tail], testLoader=loader, exit=False)
            else:
                tracer = trace_module.Trace(count=True, trace=False)
                program = tracer.runfunc(
                    unittest.main, module=None, argv=["unittest", *argv_tail], testLoader=loader, exit=False
                )
                for (fname, lineno), hits in tracer.results().counts.items():
                    if hits > 0 and (rel := resolve_rel(fname)) is not None:
                        executed[rel].add(lineno)
        except SystemExit as exc:
            code = exc.code if isinstance(exc.code, int) else 1
            return code if code != 0 else 0
    finally:
        if mon is not None and tool_id is not None:
            mon.set_events(tool_id, 0)
            mon.register_callback(tool_id, mon.events.LINE, None)
            mon.free_tool_id(tool_id)
        sys.path[:] = orig_sys_path

    if program is None or not program.result.wasSuccessful() or program.result.testsRun == 0:
        if program is not None and program.result.testsRun == 0:
            print("coverage_diff: unittest ran 0 tests", file=sys.stderr)
        return 1

    files_out: dict[str, dict[str, object]] = {}
    for rel, path in sorted(tracked.values()):
        all_lines = _python_executable_lines(path) | executed[rel]
        files_out[rel] = {
            "covered_lines": sorted(executed[rel]),
            "uncovered_lines": sorted(all_lines - executed[rel]),
            "covered_line_count": len(executed[rel]),
            "total_lines": len(all_lines),
        }
    snapshot = _build_snapshot("python", files_out)
    out_path.parent.mkdir(parents=True, exist_ok=True)
    atomic_file.write_text(out_path, json.dumps(snapshot, indent=2, sort_keys=True) + "\n", encoding="utf-8")
    s = snapshot["summary"]
    print(f"Captured Python production coverage: {s['file_count']} files, {s['covered_lines']}/{s['total_lines']} lines -> {out_path}")
    return 0


def format_line_ranges(lines: list[int]) -> list[str]:
    if not lines:
        return []
    ordered = sorted(set(lines))
    ranges, start, prev = [], ordered[0], ordered[0]
    for ln in ordered[1:]:
        if ln == prev + 1:
            prev = ln
        else:
            ranges.append(f"{start}" if start == prev else f"{start}-{prev}")
            start = prev = ln
    ranges.append(f"{start}" if start == prev else f"{start}-{prev}")
    return ranges


def _load_snapshot(path: Path) -> dict[str, object]:
    try:
        data = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as err:
        raise CoverageDiffError(f"failed to load snapshot {path}: {err}") from err
    if not isinstance(data, dict) or data.get("schema") != SCHEMA or data.get("kind") != SNAPSHOT_KIND or not isinstance(data.get("files"), dict):
        raise CoverageDiffError(f"unsupported snapshot format in {path}")
    return data


def diff_snapshots(
    baseline: dict[str, object], candidate: dict[str, object], *,
    allow_drop_files: tuple[str, ...] = (), max_region_drop: int = 0, max_line_drop: int | None = None,
) -> dict[str, object]:
    base_files, cand_files = baseline["files"], candidate["files"]
    assert isinstance(base_files, dict) and isinstance(cand_files, dict)
    has_regions = baseline.get("language") == "rust" or any(
        isinstance(v, dict) and ("covered_regions" in v or "covered_region_count" in v) for v in base_files.values()
    )
    allow_norm = tuple(p.replace("\\", "/").removeprefix("./") for p in allow_drop_files)
    regressions, unintended_lines, unintended_regions = [], 0, 0

    for rel in sorted(base_files):
        base_entry, cand_entry = base_files[rel], cand_files.get(rel) or {}
        if not isinstance(base_entry, dict) or not isinstance(cand_entry, dict):
            continue
        if "covered_lines" in base_entry:
            base_lines = {int(n) for n in base_entry.get("covered_lines", ())}
            cand_lines = {int(n) for n in cand_entry.get("covered_lines", ())}
            lost_lines = sorted(base_lines - cand_lines)
            bline, cline, ldrop = len(base_lines), len(cand_lines), len(lost_lines)
        else:
            lost_lines = []
            bline = int(base_entry.get("covered_line_count", 0))
            cline = int(cand_entry.get("covered_line_count", 0))
            ldrop = max(0, bline - cline)
        lost_regions: list[list[int]] = []
        if has_regions and "covered_regions" in base_entry:
            base_regs = {tuple(int(x) for x in r) for r in base_entry.get("covered_regions", ())}
            cand_regs = {tuple(int(x) for x in r) for r in cand_entry.get("covered_regions", ())}
            lost_regions = [list(r) for r in sorted(base_regs - cand_regs)]
            breg, creg, rdrop = len(base_regs), len(cand_regs), len(lost_regions)
        elif has_regions:
            breg, creg = int(base_entry.get("covered_region_count", 0)), int(cand_entry.get("covered_region_count", 0))
            rdrop = max(0, breg - creg)
        else:
            breg = creg = rdrop = 0

        if ldrop == 0 and rdrop == 0:
            continue
        allowed = any(rel == pat or fnmatch.fnmatch(rel, pat) for pat in allow_norm)
        if not allowed:
            unintended_lines += ldrop
            unintended_regions += rdrop
        regressions.append({
            "file": rel, "allowed": allowed,
            "baseline_covered_lines": bline, "candidate_covered_lines": cline,
            "line_drop": ldrop, "newly_uncovered_lines": lost_lines, "newly_uncovered_line_ranges": format_line_ranges(lost_lines),
            "baseline_covered_regions": breg, "candidate_covered_regions": creg,
            "region_drop": rdrop, "newly_uncovered_regions": lost_regions,
        })

    if has_regions:
        failed = unintended_regions > max_region_drop or (
            unintended_lines > max_line_drop if max_line_drop is not None else (max_region_drop == 0 and unintended_lines > 0)
        )
    else:
        failed = unintended_lines > (max_region_drop if max_line_drop is None else max_line_drop)

    return {
        "schema": SCHEMA, "language": baseline.get("language", "unknown"), "passed": not failed,
        "has_regions": has_regions, "max_region_drop": max_region_drop, "max_line_drop": max_line_drop,
        "unintended_line_drops": unintended_lines, "unintended_region_drops": unintended_regions,
        "regressed_file_count": len(regressions), "regressions": regressions,
    }


def render_diff_report(report: dict[str, object]) -> str:
    regressions = report["regressions"]
    assert isinstance(regressions, list)
    if not regressions:
        return "Production coverage diff: PASS (0 regressions).\n"
    status = "PASS" if report["passed"] else "FAIL"
    lines = [
        f"Production coverage diff: {status} (unintended drops: {report['unintended_line_drops']} lines, "
        f"{report['unintended_region_drops']} regions across {report['regressed_file_count']} file(s))"
    ]
    for row in regressions:
        tag = " [allowed]" if row["allowed"] else ""
        parts = [f"lines {row['baseline_covered_lines']} -> {row['candidate_covered_lines']} (-{row['line_drop']})"]
        if report["has_regions"]:
            parts.append(f"regions {row['baseline_covered_regions']} -> {row['candidate_covered_regions']} (-{row['region_drop']})")
        if row["newly_uncovered_line_ranges"]:
            parts.append(f"uncovered: {', '.join(row['newly_uncovered_line_ranges'])}")
        lines.append(f"  {row['file']}{tag}: {'; '.join(parts)}")
    return "\n".join(lines) + "\n"


def _build_parser() -> argparse.ArgumentParser:
    default_root = Path(__file__).resolve().parent.parent
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="command", required=True)
    rust = sub.add_parser("capture-rust", help="Capture non-test Rust production coverage via scripts/cargo.sh")
    rust.add_argument("--out", type=Path, required=True)
    rust.add_argument("--root", type=Path, default=default_root)
    rust.add_argument("--manifest-path", type=Path, default=None)
    rust.add_argument("-p", "--package", action="append", default=[])
    rust.add_argument("--module", action="append", default=[])
    rust.add_argument("--target-dir", type=Path, default=None)
    rust.add_argument("cargo_args", nargs=argparse.REMAINDER)

    py = sub.add_parser("capture-python", help="Capture non-test Python production line coverage")
    py.add_argument("--out", type=Path, required=True)
    py.add_argument("--source", action="append", required=True)
    py.add_argument("--root", type=Path, default=default_root)
    py.add_argument("unittest_args", nargs=argparse.REMAINDER)

    diff = sub.add_parser("diff", help="Diff baseline and candidate production coverage snapshots")
    diff.add_argument("baseline", type=Path)
    diff.add_argument("candidate", type=Path)
    diff.add_argument("--allow-drop-file", action="append", default=[])
    diff.add_argument("--max-region-drop", type=int, default=0)
    diff.add_argument("--max-line-drop", type=int, default=None)
    diff.add_argument("--json", action="store_true", dest="as_json")
    return parser


def main(argv: list[str] | None = None) -> int:
    args = _build_parser().parse_args(argv)
    try:
        if args.command == "capture-rust":
            rest = args.cargo_args[1:] if args.cargo_args[:1] == ["--"] else args.cargo_args
            return capture_rust(
                args.root, args.out, rest,
                manifest_path=args.manifest_path, packages=args.package, modules=args.module, target_dir=args.target_dir,
            )
        if args.command == "capture-python":
            rest = args.unittest_args[1:] if args.unittest_args[:1] == ["--"] else args.unittest_args
            return capture_python(args.root, args.out, args.source, rest)
        if args.command == "diff":
            if args.max_region_drop < 0 or (args.max_line_drop is not None and args.max_line_drop < 0):
                raise CoverageDiffError("drop thresholds must be non-negative")
            report = diff_snapshots(
                _load_snapshot(args.baseline), _load_snapshot(args.candidate),
                allow_drop_files=tuple(args.allow_drop_file), max_region_drop=args.max_region_drop, max_line_drop=args.max_line_drop,
            )
            print(json.dumps(report, indent=2, sort_keys=True) if args.as_json else render_diff_report(report), end="\n" if args.as_json else "")
            return 0 if report["passed"] else 1
        raise AssertionError(args.command)
    except CoverageDiffError as err:
        print(f"coverage_diff: {err}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    raise SystemExit(main())
