# Measuring Take Over latency

```sh
make test-vm VM_MODE=mutator VM_CASE=takeover-latency
```

Opt-in offline diagnostic needing no interactive VM grant. The fixture grants control via its picker and Allow control presses, using a pinned browser and `tests/vm/window_input_client.py` on Wayland and X11, with no live provider or public website and GPU acceleration disabled. Normal acceptance never runs the workload or applies timing thresholds.

- **Strategies** (one serial MCP connection initialized before measurement; 3 cycles/backend; setup, navigation, and grants excluded):
  - `separate_calls`: select, observe, type, observe, submit, observe across the fixture's host coordination boundary.
  - `serial_calls`: same six calls in one synthetic-provider invocation.
  - `serial_sequence`: select, type, submit, and snapshot in one invocation via ordinary calls, not native `operation: "sequence"` (the live adapter accepts the native helper: gateway/portal/bridge spans cover the sequence, `broker_timing` is null, and the broker records underlying calls).
  - These compare orchestration and observation costs, not model speed.
- **Success & retries**: requires both the expected callback and a changed captured colour marker, alternated on every submission. Dispatch receipt proves only dispatch; changed capture proves surface response, not physical input-to-photon time. Retries only the exact busy refusal explicitly reporting no unknown delivery (30 s patience/step, 50–500 ms exponential backoff; refusals stay in call counts and elapsed time); other failed or uncertain input stops immediately. Visual observations continue until the marker appears or a 30 s wait expires; an in-flight call keeps its transport deadline.
- **Artifacts** (`.artifacts/performance/vm/`, printed by the command; successful, failed, and cancelled reports survive):
  - `takeover-performance-{wayland,x11}.json`: per-call durations/sizes, refusals, task-to-callback and task-to-visible-capture observations, median/nearest-rank p95/p99. Failed samples stay visible outside successful distributions; three samples do not estimate tails reliably. Gap distributions omit each sample's first call (predecessor belongs to setup or another sample), while raw rows retain it. `dispatch_to_visible_capture_ns` ends at image capture, before encoding, transfer, and pixel checking; task wall time also includes SSH coordination, callback polling, and the pixel oracle (excluded from inner spans).
  - `report.json`: identifies source and dirty state.

## Live-provider trace

Ordinary `window_control` replies carry `broker_timing`, `gateway_timing`, `portal_timing`, and `bridge_timing` in structured content and compatibility JSON; MCP `_meta.seeddesk_window_timing` also carries bridge timing. Inner timestamps use Linux `CLOCK_MONOTONIC` ns (compare only within one boot; `null` = unobserved or inapplicable). `configured_provider` and `configured_model` identify configuration (including in synthetic fixtures) and do not prove a live model ran.

| Boundary | Evidence and limit |
| --- | --- |
| Request/reply | Bridge receipt of complete request through reply readiness, before final JSON encoding/writing. |
| Portal/gateway | Inclusive private-portal/compositor exchanges; subtract nested spans only for successful, clock-compatible records. |
| Broker | Handling, dispatch, capture composition, PNG/base64 encoding and sizes; dispatch completion is no app acknowledgement. |
| Reply writing | Next consecutive reply reports previous request, JSON encoding, completed stdout write, and byte count; no receipt follows a final reply or replaced bridge. |
| Provider gap | Next request minus previous reply write (includes transport, scheduling, model work, orchestration, human delay); intervening answered non-window tools clear the pair. |
| Consumption/visible success | Live model-consumed and causal application-update boundaries remain null; only the synthetic fixture verifies consumption and a changed marker. |

Load `performance/takeover_trace.js` with an authorized `window_control` and private durable `saveReport`, routing calls through `invoke(arguments)`:

```js
const trace = createSeedDeskTakeoverTrace(
    args => tools.mcp__seeddesk_vm__window_control(args),
    saveReport,
    {source: "live_provider"} // or "synthetic_replay"
);
const reply = await trace.invoke({operation: "status"});
```

The adapter passes calls/results unchanged and retains <=128 calls plus dropped count, outer Unix ms, adapter gaps, and allowlisted numeric inner fields (no URLs, titles, input, images, digests, or error text). A failed save sets `report.persistence_failed` without replacing the tool result; check it before relying on persistence. Retain one adapter across turns when supported (a serial loop omits model turns). Result receipt is not model consumption. The adapter grants no control, retries no input, and infers no visual success.

## Continuous record and overhead

Continuous `window_control` recording is described in [PERFORMANCE.md](PERFORMANCE.md#take-over-request-timing). Adds bounded memory and clock reads only (no per-call writes, syncs, pollers, captures, retries, or app waits). Snapshot worker publishes. Capture timing measures only caller-requested captures; clock failures remain null. Neither trace nor recorder creates consent.
