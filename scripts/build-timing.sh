# A fixed set of diagnostic markers, enabled only by the classified broker.
# Never launch Python, create output, or account durations without its marker.
build_timing() {
    if [ -n "${SEEDDESK_BUILD_TIMING_ATTEMPT:-}" ]; then
        /usr/bin/python3 -I -B "$ROOT/scripts/build_timing.py" "$@" || true
    fi
}
