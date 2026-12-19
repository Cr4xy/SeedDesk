#!/bin/sh
# Take the VM performance measurements for real, alone, with measurement on.
#
# This is the one place a VM performance measurement is taken. No gate runs
# these opt-in stress cases, and a shared busy host cannot time a benchmark
# fairly. Only this target sets SEEDDESK_MEASURE_PERFORMANCE, and it runs
# nothing but the stress cases. A build must already have published a finished
# runtime (`make job ID=build-runtime-fault`), which is what every run stages.
set -eu
ROOT=$(CDPATH= cd -- "$(/usr/bin/dirname -- "$0")/.." && pwd)
export SEEDDESK_MEASURE_PERFORMANCE=1
cases=$(python3 - "$ROOT" <<'PY'
import os, sys
sys.path.insert(0, os.path.join(sys.argv[1], "tests/vm"))
import vm_test  # noqa: F401  (sets the harness import path)
from vm_acceptance.registry import VM_SCENARIO_GRAPHS
from vm_acceptance.scenario_graph import VmCaseKind
for mode, graph in VM_SCENARIO_GRAPHS.items():
    for case in graph.cases:
        if case.kind == VmCaseKind.STRESS:
            print(f"{mode} {case.case_id}")
PY
)
[ -n "$cases" ] || { echo "no VM stress cases are declared" >&2; exit 1; }
echo "$cases" | while read -r mode case; do
    [ -n "$mode" ] || continue
    echo "== measuring $mode/$case =="
    "$ROOT/scripts/run-vm-layer.sh" --mode "$mode" --case "$case" \
        --production-release-directory "$ROOT/target/release" \
        --fault-release-directory "$ROOT/.artifacts/fault-target/release"
done
