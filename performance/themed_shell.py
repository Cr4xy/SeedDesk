#!/usr/bin/env python3
"""Composed shell evidence using the workload supervisor and seal. Outer command time includes
startup; read SHELL_RENDER rows for operation timings and never interpret command time as frame
time.
"""
import json
import os
from pathlib import Path
import sys
import tempfile
from statistics import median

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "scripts"))
import performance as harness

OUTPUT = ROOT / ".artifacts/themed-shell"


def checked(result, context):
    if result["status"] != "ok":
        raise RuntimeError(f"{context}: {result['status']}\n{result.get('stdout', '')}\n{result.get('stderr', '')}")
    return result


def prepare():
    OUTPUT.mkdir(parents=True, exist_ok=True)
    # The broker is an opt-in library workload with privileged resources
    # withheld by the seal, not the root algorithm-only integration target.
    harness.PACKAGES["shell-broker"] = ["-p", "seeddesk", "--all-features", "--lib"]
    harness.PACKAGE_TARGETS["shell-broker"] = "seeddesk"
    desktop = harness.build("desktop", OUTPUT, 1800, 4)
    broker = harness.build("shell-broker", OUTPUT, 1800, 4)
    # A HeadlessSession runs the generation on its manual clock. Its ordinary
    # build job publishes that fault executable, separate from timed binaries.
    with (OUTPUT / "build-generation.log").open("wb") as log:  # atomic-write: exempt live diagnostic log
        checked(harness.execute(["make", "job", "ID=build-rust-desktop-all-features"],
                cwd=ROOT, timeout=1800, output_limit=16*1024*1024, output_sink=log), "generation preparation")
    harness.write_report(OUTPUT / "build.json", {"desktop": desktop, "broker": broker})


def measure():
    binaries = json.loads((OUTPUT / "build.json").read_text())
    # The seal's established picture-output directory also holds the serialized
    # scene fixtures. Only this explicitly named output is writable in source.
    with tempfile.TemporaryDirectory(prefix="scenes-", dir=OUTPUT) as temporary:
        environment = dict(os.environ, SEEDDESK_APP_FRAME_DIR=temporary)
        for package, test in [("desktop", "desktop::tests::themed_shell::export_themed_shell_scenes"),
                              ("broker", "compositor::headless::themed_shell::render_themed_shell_scenes")]:
            result = checked(harness.execute([sys.executable, str(ROOT / "scripts/rust_test_runtime.py"),
                            binaries[package], "--exact", test, "--ignored", "--nocapture", "--test-threads=1"],
                            cwd=ROOT, environment=environment, timeout=600, output_limit=16*1024*1024), package)
            if package == "desktop":
                rows = ["SHELL_GENERATION "+line.split("SHELL_GENERATION ",1)[1] for line in result["stdout"].splitlines() if "SHELL_GENERATION " in line]
                if len(rows) != 1:
                    raise RuntimeError("desktop emitted no unique composed-shell fixture record")
                print(rows[0], flush=True)
            if package == "broker":
                rows = ["SHELL_RENDER "+line.split("SHELL_RENDER ",1)[1] for line in result["stdout"].splitlines() if "SHELL_RENDER " in line]
                if len(rows) != 1:
                    raise RuntimeError("broker emitted no unique composed-shell measurement")
                print(rows[0])


def summarize(path):
    report = json.loads(Path(path).read_text())
    print(f"Source: {report['provenance']['revision']}; comparable: {report['comparable']}")
    for result in report["results"]:
        groups = {}
        for sample in result.get("process_samples", []):
            if sample.get("warmup") or sample["status"] != "ok":
                continue
            for line in sample["stdout"].splitlines():
                if not line.startswith("SHELL_RENDER "):
                    continue
                for row in json.loads(line.removeprefix("SHELL_RENDER ")):
                    groups.setdefault((row["theme"], row["scene"]), []).append(row)
        for (theme, scene), rows in groups.items():
            def timing(read):
                values = [read(row) / 1e6 for row in rows]
                return {"median_ms": median(values), "run_range_ms": [min(values), max(values)]}
            first = rows[0]
            # Reports from before placed backdrops carry no backdrop count.
            # Reports from before the moving scenes carry no rungs.
            summary = {key: first.get(key, 0) for key in ("scale_percent", "solids", "rasters", "raster_bytes", "shaped_boxes", "backdrops", "fallbacks_by_surface", "requested_solids", "requested_rasters", "requested_fits", "rungs")}
            if any(any(row.get(key, 0) != value for key, value in summary.items()) for row in rows):
                raise RuntimeError(f"{theme}/{scene}: scene counts differ between process repetitions")
            summary.update(theme=theme, scene=scene, independent_processes=len(rows),
                backend=first["broker"]["backend"],
                cold_generation=timing(lambda r: r["cold_generation_ns"]),
                warm_generation=timing(lambda r: median(r["warm_generation_ns"])))
            # Reports from before the kept blur count no blurs and time no
            # frame that forgets only it.
            for stage in ("cached", "reblur", "repaint"):
                if stage + "_submit_ns" not in first["broker"]:
                    continue
                summary[stage + "_backdrop_blurs_and_kept"] = first["broker"].get(stage + "_backdrop_blurs_and_kept")
                summary[stage + "_submit"] = timing(lambda r: median(r["broker"][stage+"_submit_ns"]))
                summary[stage + "_frame"] = timing(lambda r: median([a+b for a,b in zip(r["broker"][stage+"_submit_ns"], r["broker"][stage+"_complete_ns"])]))
            print(json.dumps(summary))


if __name__ == "__main__":
    if sys.argv[1:] == ["prepare"]:
        prepare()
    elif sys.argv[1:] == ["measure"]:
        measure()
    elif len(sys.argv) == 3 and sys.argv[1] == "summarize":
        summarize(sys.argv[2])
    else:
        raise SystemExit("usage: themed_shell.py prepare|measure|summarize REPORT")
