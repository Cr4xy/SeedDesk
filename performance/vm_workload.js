/* Opt-in, serial VM workload driver for the existing SeedDesk tools.
 * No VM grant, boot, acceptance, shell transport, provider launch or host access.
 * Inject call(name, arguments) using the typed tools already held by the agent.
 * save(report) must persist after every operation; progress(text) is optional.
 * This file can also be required by a Node tool adapter or its contract tests.
 */
async function runSeedDeskPerformance(call, save, options = {}, progress = () => {}) {
    const integer = (value, fallback, maximum) => {
        value = value === undefined ? fallback : value;
        if (!Number.isInteger(value) || value < 1 || value > maximum) {
            throw new Error(`Expected an integer from 1 to ${maximum}`);
        }
        return value;
    };
    const cycles = integer(options.cycles, 2, 20);
    const duration = integer(options.duration_ms, 5000, 30000);
    const allowed = new Set(["scroll", "keyboard_sequence", "move_mouse", "move_mouse_by",
        "touchpad_gesture", "type_text", "click_ui", "wait_for_ui"]);
    const gestures = options.gestures || [];
    if (!Array.isArray(gestures) || gestures.length > 32 ||
        gestures.some(step => !step || !allowed.has(step.tool) || typeof step.arguments !== "object")) {
        throw new Error("At most 32 explicit input/observation gestures are allowed");
    }
    // Gesture call durations include provider transport, input injection and
    // confirmation. They are not input-to-photon latency or application time.
    const report = {schema: 1, kind: "vm-workloads", status: "running", cycles,
        duration_ms: duration, observations: [],
        scope: "Fresh application launches and subsequent frame-accounting intervals; frame counters cover the whole guest session, process costs name the application. Gesture durations include tool transport."};
    let fence;
    let launched;
    let revoked = false;
    let pending = false;
    const payload = reply => {
        if (reply.structuredContent) return reply.structuredContent;
        if (reply.content) {
            for (const entry of reply.content) {
                if (entry.type === "text") {
                    try { return JSON.parse(entry.text); } catch (_) { /* human description */ }
                }
            }
        }
        return reply;
    };
    const invoke = async (tool, args) => {
        progress(`VM measurement: ${tool}${args.application_id ? ` ${args.application_id}` : ""}`);
        const started = Date.now();
        const raw = await call(tool, args);
        const result = payload(raw);
        report.observations.push({tool, tool_wall_ms: Date.now() - started, result});
        await save(report);
        if (result.outcome === "revoked" || result.outcome === "unavailable") revoked = true;
        if (["queued", "running"].includes(result.call?.phase)) {
            pending = true;
            throw new Error("A VM call remains pending; coordinate its retained receipt before further actions");
        }
        if (raw.isError || result.outcome !== "ok") {
            throw new Error(`${tool}: ${result.outcome || "missing explicit outcome"}`);
        }
        return result;
    };
    const check = async () => {
        const state = await invoke("vm_status", {});
        if (!state.granted || state.phase !== "ready" || state.desktop !== "ready") {
            throw new Error("A granted, ready VM with a running desktop is required");
        }
        const current = JSON.stringify([state.incarnation, state.revision_oid]);
        if (fence && fence !== current) {
            revoked = true;
            throw new Error("The guest or revision changed during the measurement");
        }
        fence = current;
        return state;
    };
    const close = async application_id => {
        await invoke("close_app", {application_id});
        await invoke("wait_for_observation", {application_id, condition: "unmapped", timeout_ms: 5000});
        const reply = await invoke("observe_windows", {});
        const observation = reply.observation || {};
        if (!observation.launches_complete || !Array.isArray(observation.launches) ||
            observation.launches.some(item => item.application_id === application_id && item.process)) {
            throw new Error("The previous application process is still present or its absence is unproven");
        }
    };
    try {
        const state = await check();
        report.revision = state.revision_oid;
        report.incarnation = state.incarnation;
        const requested = options.applications || state.applications;
        if (!Array.isArray(requested) || requested.length === 0 || requested.length > 64 ||
            new Set(requested).size !== requested.length ||
            requested.some(id => !state.applications.includes(id))) {
            throw new Error("Choose distinct application IDs from vm_status (at most 64)");
        }
        // Explicit workload input can belong to only one prepared application;
        // blindly typing the same text into every application is not a fixture.
        if (gestures.length && requested.length !== 1) {
            throw new Error("Gestures require exactly one application and an explicitly prepared synthetic fixture");
        }
        for (const application_id of requested) {
            for (let cycle = 0; cycle < cycles; cycle++) {
                await check();
                report.observations.push({application_id, cycle});
                await close(application_id);
                // Even a timed-out launch may have started the process.
                launched = application_id;
                await invoke("launch_app", {application_id});
                await invoke("observe_windows", {});
                for (const step of gestures) await invoke(step.tool, step.arguments);
                await invoke("measure_fps", {application_id, duration_ms: duration});
                await close(application_id);
                launched = undefined;
            }
        }
        report.status = "ok";
    } catch (error) {
        report.status = revoked ? "unavailable_or_revoked" : "failed";
        report.error = String(error.message || error);
    } finally {
        // Never act on a replacement incarnation or after revocation.
        if (launched && !revoked && !pending) {
            try {
                await check();
                await close(launched);
            } catch (error) {
                report.cleanup_error = String(error.message || error);
                report.status = "failed";
            }
        }
        await save(report);
    }
    return report;
}
if (typeof module !== "undefined") module.exports = {runSeedDeskPerformance};
