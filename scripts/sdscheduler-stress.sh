#!/bin/sh
set -eu

# Manual opt-in 3-layer stress runner (sim + libFuzzer + chaos); never run by make check, make
# test-all, or Test Jobs. Draws and prints fresh seeds up front for deterministic replay (--sim-seed
# / --start-seed).

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
BUILD_DIR="$ROOT/target/sdscheduler-stress"
WORK_BASE="$ROOT/target/sdscheduler-stress-tmp"
CORPUS_DIR="$BUILD_DIR/fuzz-corpus"
JOBS=$(nproc 2>/dev/null || echo 4)

DURATION=300
RUN_SIM=0
RUN_FUZZ=0
RUN_CHAOS=0
SINGLE_SEED=""
START_SEED=""
FUZZ_SEED=""
CHAOS_SEED=""
SCENARIO=""
THREADS=""

random_seed() {
    python3 -I -B -c 'import secrets; print(secrets.randbelow(2147483647) + 1)'
}

while [ "$#" -gt 0 ]; do
    case "$1" in
        --duration)
            DURATION=$2
            shift 2
            ;;
        --sim)
            RUN_SIM=1
            shift
            ;;
        --fuzz)
            RUN_FUZZ=1
            shift
            ;;
        --chaos)
            RUN_CHAOS=1
            shift
            ;;
        --sim-seed)
            SINGLE_SEED=$2
            shift 2
            ;;
        --start-seed)
            START_SEED=$2
            shift 2
            ;;
        --fuzz-seed)
            FUZZ_SEED=$2
            shift 2
            ;;
        --chaos-seed)
            CHAOS_SEED=$2
            shift 2
            ;;
        --scenario)
            SCENARIO=$2
            shift 2
            ;;
        --threads)
            THREADS=$2
            shift 2
            ;;
        -h|--help)
            sed -n '3,16p' "$0"
            exit 0
            ;;
        *)
            echo "Unknown option: $1" >&2
            exit 2
            ;;
    esac
done

if [ -n "$SINGLE_SEED" ]; then
    make -C "$ROOT/sdscheduler" -j"$JOBS" BUILD_DIR="$BUILD_DIR" sim-soak
    if [ -n "$SCENARIO" ]; then
        exec "$BUILD_DIR/SDScheduler-sim-soak" --seed "$SINGLE_SEED" --scenario "$SCENARIO" --verbose
    else
        exec "$BUILD_DIR/SDScheduler-sim-soak" --seed "$SINGLE_SEED" --verbose
    fi
fi

if [ "$RUN_SIM" -eq 0 ] && [ "$RUN_FUZZ" -eq 0 ] && [ "$RUN_CHAOS" -eq 0 ]; then
    RUN_SIM=1
    RUN_FUZZ=1
    RUN_CHAOS=1
fi

MODES=$((RUN_SIM + RUN_FUZZ + RUN_CHAOS))
SLICE=$((DURATION / MODES))
if [ "$SLICE" -lt 10 ]; then
    SLICE=10
fi

if [ "$RUN_SIM" -eq 1 ] && [ -z "$START_SEED" ]; then
    START_SEED=$(random_seed)
fi
if [ "$RUN_FUZZ" -eq 1 ] && [ -z "$FUZZ_SEED" ]; then
    FUZZ_SEED=$(random_seed)
fi
if [ "$RUN_CHAOS" -eq 1 ] && [ -z "$CHAOS_SEED" ]; then
    CHAOS_SEED=$(random_seed)
fi

echo "=== SDScheduler Manual Stress Suite (total ~${DURATION}s, ${SLICE}s per selected layer) ==="
if [ "$RUN_SIM" -eq 1 ]; then
    echo "  sim_start_seed = ${START_SEED}  (replay: ./scripts/sdscheduler-stress.sh --sim --start-seed ${START_SEED} --duration ${SLICE}; single: --sim-seed <S>)"
fi
if [ "$RUN_FUZZ" -eq 1 ]; then
    echo "  fuzz_seed      = ${FUZZ_SEED}  (replay: ./scripts/sdscheduler-stress.sh --fuzz --fuzz-seed ${FUZZ_SEED} --duration ${SLICE})"
fi
if [ "$RUN_CHAOS" -eq 1 ]; then
    echo "  chaos_seed     = ${CHAOS_SEED}  (replay: ./scripts/sdscheduler-stress.sh --chaos --chaos-seed ${CHAOS_SEED} --duration ${SLICE})"
fi

if [ "$RUN_SIM" -eq 1 ]; then
    echo ""
    echo "--- [Layer 1] Building & running ASan+UBSan Deterministic Simulation Soak (${SLICE}s, start_seed=${START_SEED}) ---"
    make -C "$ROOT/sdscheduler" -j"$JOBS" BUILD_DIR="$BUILD_DIR" sim-soak
    set -- --duration "$SLICE" --start-seed "$START_SEED"
    if [ -n "$THREADS" ]; then
        set -- "$@" --threads "$THREADS"
    fi
    if [ -n "$SCENARIO" ]; then
        set -- "$@" --scenario "$SCENARIO"
    fi
    "$BUILD_DIR/SDScheduler-sim-soak" "$@"
fi

if [ "$RUN_FUZZ" -eq 1 ]; then
    echo ""
    echo "--- [Layer 3] Building & running libFuzzer + ASan+UBSan Parser Fuzzer (${SLICE}s, seed=${FUZZ_SEED}) ---"
    if ! command -v clang++ >/dev/null 2>&1; then
        echo "Skipping --fuzz: clang++ is not installed." >&2
    else
        make -C "$ROOT/sdscheduler" -j"$JOBS" BUILD_DIR="$BUILD_DIR" fuzz-parsers
        mkdir -p "$CORPUS_DIR"
        "$BUILD_DIR/SDScheduler-fuzz-parsers" "$CORPUS_DIR" -seed="$FUZZ_SEED" -max_total_time="$SLICE" -print_final_stats=1
    fi
fi

if [ "$RUN_CHAOS" -eq 1 ]; then
    echo ""
    echo "--- [Layer 2] Building & running Live Real-OS Multi-Instance + bwrap Chaos Soak (${SLICE}s, seed=${CHAOS_SEED}) ---"
    make -C "$ROOT/sdscheduler" -j"$JOBS" BUILD_DIR="$BUILD_DIR" all
    mkdir -p "$WORK_BASE"
    python3 -B "$ROOT/scripts/sdscheduler_chaos_soak.py" \
        --binary "$BUILD_DIR/SDScheduler" \
        --duration "$SLICE" \
        --seed "$CHAOS_SEED" \
        --work-base "$WORK_BASE"
fi

echo ""
echo "=== SDScheduler Manual Stress Suite PASSED with 0 violations ==="
