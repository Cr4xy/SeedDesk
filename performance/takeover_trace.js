/* Observe explicit, already-authorized window_control calls. This wrapper grants
 * nothing and never retries, changes arguments, saves images or claims success.
 * Keep one instance for a bounded interaction; use invoke separately across
 * model turns or await it serially in an orchestration loop.
 */
function createSeedDeskTakeoverTrace(call, save, {source} = {}) {
    if (!["live_provider", "synthetic_replay"].includes(source)) {
        throw new Error("Declare live_provider or synthetic_replay explicitly");
    }
    const report = {schema: 1, source, clock: "outer_unix_ms_inner_monotonic_ns",
        records: [], dropped: 0, persistence_failed: false, provider_result_consumed_ns: null,
        model_inference_ns: null, application_visible_success_ns: null};
    let previousConsumed = null;
    let active = false;
    const number = value => Number.isSafeInteger(value) && value >= 0 ? value : null;
    const select = (value, fields) => Object.fromEntries(fields.map(field => [field, number(value?.[field])]));
    const payload = raw => {
        if (raw.structuredContent) return raw.structuredContent;
        for (const block of raw.content || []) {
            if (block.type === "text") {
                try { const value = JSON.parse(block.text); if (value.tool === "window_control") return value; } catch (_) { /* prose */ }
            }
        }
        return {};
    };
    return {
        report,
        async invoke(args) {
            if (active) throw new Error("Await the previous window-control call");
            const operation = args?.operation;
            if (!["status", "snapshot", "input", "type_text", "release", "sequence"].includes(operation)) {
                throw new Error("Expected an ordinary window_control operation");
            }
            active = true;
            const row = {operation, request_unix_ms: Date.now(), reply_unix_ms: null,
                orchestration_gap_ms: previousConsumed === null || Date.now() < previousConsumed ? null : Date.now() - previousConsumed,
                outcome: "unknown"};
            try {
                const raw = await call(args);
                row.reply_unix_ms = Date.now();
                row.call_wall_ms = row.reply_unix_ms >= row.request_unix_ms ? row.reply_unix_ms - row.request_unix_ms : null;
                previousConsumed = row.reply_unix_ms;
                const data = payload(raw);
                row.outcome = ["ok", "failed", "refused", "revoked", "unavailable"].includes(data.outcome) ? data.outcome : "unknown";
                row.broker = select(data.broker_timing, ["request_received_ns", "reply_ready_ns",
                    "dispatch_started_ns", "dispatch_finished_ns", "capture_started_ns", "capture_finished_ns",
                    "png_started_ns", "png_finished_ns", "base64_started_ns", "base64_finished_ns",
                    "png_bytes", "base64_bytes", "target_update_ns", "application_visible_success_ns"]);
                row.gateway = select(data.gateway_timing, ["started_ns", "finished_ns"]);
                row.portal = select(data.portal_timing, ["started_ns", "finished_ns"]);
                const bridge = data.bridge_timing || raw._meta?.seeddesk_window_timing;
                row.bridge = select(bridge, ["request_received_ns", "reply_ready_ns", "provider_result_consumed_ns"]);
                row.previous_reply = select(bridge?.previous_window_reply, ["request_received_ns",
                    "encoding_started_ns", "encoding_finished_ns", "reply_written_ns", "reply_bytes"]);
                // The caller still receives the complete authorized tool result.
                return raw;
            } finally {
                row.finished_unix_ms = Date.now();
                row.call_wall_ms = row.finished_unix_ms >= row.request_unix_ms ? row.finished_unix_ms - row.request_unix_ms : null;
                if (report.records.length === 128) { report.records.shift(); report.dropped++; }
                report.records.push(row);
                try { await save(report); }
                catch (_) { report.persistence_failed = true; }
                finally { active = false; }
            }
        },
    };
}
if (typeof module !== "undefined") module.exports = {createSeedDeskTakeoverTrace};
