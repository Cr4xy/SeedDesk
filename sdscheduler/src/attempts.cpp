#include "src/attempts.hpp"

#include <algorithm>
#include <limits>

namespace
{

// No count a gate reports or forecasts is larger: SeedDesk declares a few thousand jobs.
constexpr std::uint64_t kMaxReportedCount = 1'000'000;
constexpr std::uint32_t kMaxRepetitions = 1000;
constexpr std::int64_t kMaxEtaAheadMs = 30LL * 24 * 60 * 60 * 1000;

bool lowercaseIdentifier(const std::string& value)
{
    if (value.empty() || value.size() > 64) {
        return false;
    }
    return std::all_of(value.begin(), value.end(), [](unsigned char ch) {
        return (ch >= 'a' && ch <= 'z') || (ch >= '0' && ch <= '9') || ch == '_' || ch == '-' || ch == '.';
    });
}

bool printableAscii(const std::string& value, std::size_t maxSize)
{
    return value.size() <= maxSize && std::all_of(value.begin(), value.end(), [](unsigned char ch) {
               return ch >= 0x20 && ch <= 0x7e;
           });
}

// A path as a checkout names it: any UTF-8 (the JSON parser already refused anything else), but no control
// character, which no display could show.
bool displayablePath(const std::string& value, std::size_t maxSize)
{
    return !value.empty() && value.size() <= maxSize && std::none_of(value.begin(), value.end(), [](unsigned char ch) {
        return ch < 0x20 || ch == 0x7f;
    });
}

bool chatIdentity(const std::string& value)
{
    return value.size() == 32 && std::all_of(value.begin(), value.end(), [](unsigned char ch) {
               return (ch >= '0' && ch <= '9') || (ch >= 'a' && ch <= 'f');
           });
}

bool present(const nlohmann::json& message, const char* field)
{
    const auto it = message.find(field);
    return it != message.end() && !it->is_null();
}

std::optional<std::string> readCount(const nlohmann::json& message, const char* field, std::uint64_t& out)
{
    if (!present(message, field)) {
        out = 0;
        return std::nullopt;
    }
    const auto& value = message.at(field);
    if (!value.is_number_unsigned() && !(value.is_number_integer() && value.get<std::int64_t>() >= 0)) {
        return std::string("Field '") + field + "' must be a non-negative integer";
    }
    out = value.get<std::uint64_t>();
    if (out > kMaxReportedCount) {
        return std::string("Field '") + field + "' is larger than any gate has jobs";
    }
    return std::nullopt;
}

std::optional<std::string> readIdentifier(const nlohmann::json& message, const char* field, std::string& out)
{
    out.clear();
    if (!present(message, field)) {
        return std::nullopt;
    }
    const auto& value = message.at(field);
    if (!value.is_string() || !lowercaseIdentifier(value.get<std::string>())) {
        return std::string("Field '") + field + "' must be 1..64 lowercase ASCII identifier characters";
    }
    out = value.get<std::string>();
    return std::nullopt;
}

std::optional<std::string> readCounts(const nlohmann::json& value, AttemptJobCounts& out)
{
    if (!value.is_object()) {
        return std::string("Field 'forecast' must be an object of job counts");
    }
    for (const auto& [field, target] :
         {std::pair<const char*, std::uint64_t*>{"pending", &out.pending}, {"running", &out.running},
          {"passed", &out.passed}, {"proven", &out.proven}, {"failed", &out.failed}}) {
        if (const auto refusal = readCount(value, field, *target)) {
            return refusal;
        }
    }
    return std::nullopt;
}

// Moves up to `judged` passes to the failures: the holder judged them failed after the request passed them.
AttemptJobCounts withJudgement(AttemptJobCounts counts, std::uint64_t judged)
{
    const auto moved = std::min(judged, counts.passed);
    counts.passed -= moved;
    counts.failed += moved;
    return counts;
}

bool requestDecidesPhase(const std::string& phase)
{
    return phase.empty() || phase == "running" || phase == "queued";
}

}

nlohmann::json AttemptJobCounts::toJson() const
{
    return {{"pending", pending}, {"running", running}, {"passed", passed}, {"proven", proven}, {"failed", failed}};
}

bool AttemptJobCounts::operator==(const AttemptJobCounts& other) const noexcept
{
    return pending == other.pending && running == other.running && passed == other.passed &&
        proven == other.proven && failed == other.failed;
}

AttemptJobCounts countsOfJobs(const std::map<std::string, RequestJob>& jobs)
{
    AttemptJobCounts counts;
    for (const auto& [id, job] : jobs) {
        static_cast<void>(id);
        switch (job.state) {
        case JobState::Waiting:
        case JobState::Blocked:
            ++counts.pending;
            break;
        case JobState::Running:
            ++counts.running;
            break;
        case JobState::Passed:
            ++counts.passed;
            break;
        case JobState::Failed:
            if (job.stoppedOnCancellation) {
                ++counts.pending;
            } else {
                ++counts.failed;
            }
            break;
        case JobState::Proven:
            ++counts.proven;
            break;
        }
    }
    return counts;
}

std::optional<std::string> parseAttemptReport(const nlohmann::json& message, AttemptReport& out)
{
    if (!message.is_object()) {
        return std::string("An attempt report is a JSON object");
    }
    AttemptReport report;
    if (const auto refusal = readIdentifier(message, "phase", report.phase)) {
        return refusal;
    }
    if (present(message, "request_id")) {
        std::uint64_t id = 0;
        const auto& value = message.at("request_id");
        if (!value.is_number_unsigned() && !(value.is_number_integer() && value.get<std::int64_t>() > 0)) {
            return std::string("Field 'request_id' must be a positive integer");
        }
        id = value.get<std::uint64_t>();
        if (id == 0) {
            return std::string("Field 'request_id' must be a positive integer");
        }
        report.requestId = id;
    }
    if (const auto refusal = readCount(message, "proven_earlier", report.provenEarlier)) {
        return refusal;
    }
    if (const auto refusal = readCount(message, "judged_failed", report.judgedFailed)) {
        return refusal;
    }
    if (const auto refusal = readCount(message, "not_submitted", report.notSubmitted)) {
        return refusal;
    }
    if (present(message, "forecast")) {
        AttemptJobCounts forecast;
        if (const auto refusal = readCounts(message.at("forecast"), forecast)) {
            return refusal;
        }
        report.forecast = forecast;
    }
    if (present(message, "eta_unix_ms")) {
        const auto& value = message.at("eta_unix_ms");
        if (!value.is_number_integer() || value.get<std::int64_t>() <= 0) {
            return std::string("Field 'eta_unix_ms' must be a positive integer");
        }
        report.etaUnixMs = value.get<std::int64_t>();
    }
    if (present(message, "repetitions")) {
        std::uint64_t repetitions = 0;
        if (const auto refusal = readCount(message, "repetitions", repetitions)) {
            return refusal;
        }
        if (repetitions == 0 || repetitions > kMaxRepetitions) {
            return std::string("Field 'repetitions' must be 1..1000");
        }
        report.repetitions = static_cast<std::uint32_t>(repetitions);
    }
    if (const auto refusal = readIdentifier(message, "outcome", report.outcome)) {
        return refusal;
    }
    out = std::move(report);
    return std::nullopt;
}

std::optional<std::string> parseAttemptOpening(const nlohmann::json& message, AttemptIdentity& identity,
                                               AttemptReport& report)
{
    AttemptIdentity opened;
    if (!present(message, "attempt_id") || !message.at("attempt_id").is_string()) {
        return std::string("An attempt names its 'attempt_id'");
    }
    opened.attemptId = message.at("attempt_id").get<std::string>();
    if (opened.attemptId.empty() || !printableAscii(opened.attemptId, 128)) {
        return std::string("Field 'attempt_id' must be 1..128 printable ASCII characters");
    }
    if (const auto refusal = readIdentifier(message, "request_kind", opened.requestKind)) {
        return refusal;
    }
    if (present(message, "chat_id")) {
        const auto& value = message.at("chat_id");
        if (!value.is_string() || !chatIdentity(value.get<std::string>())) {
            return std::string("Field 'chat_id' must be a 32-character lowercase hex chat identity");
        }
        opened.chatId = value.get<std::string>();
    }
    if (present(message, "worktree")) {
        const auto& value = message.at("worktree");
        if (!value.is_string() || !displayablePath(value.get<std::string>(), 4096)) {
            return std::string("Field 'worktree' must be a path of at most 4096 bytes without control characters");
        }
        opened.worktree = value.get<std::string>();
    }
    if (present(message, "started_unix_ms")) {
        const auto& value = message.at("started_unix_ms");
        if (!value.is_number_integer() || value.get<std::int64_t>() <= 0) {
            return std::string("Field 'started_unix_ms' must be a positive integer");
        }
        opened.startedUnixMs = value.get<std::int64_t>();
    }
    if (const auto refusal = parseAttemptReport(message, report)) {
        return refusal;
    }
    identity = std::move(opened);
    return std::nullopt;
}

const char* toString(AttemptLink link)
{
    switch (link) {
    case AttemptLink::Live:
        return "live";
    case AttemptLink::Detached:
        return "detached";
    case AttemptLink::Ended:
        return "ended";
    }
    return "ended";
}

nlohmann::json attemptToJson(const Attempt& attempt, const std::optional<AttemptRequestView>& followed)
{
    const auto& report = attempt.report;
    const auto updatedUnixMs =
        std::chrono::duration_cast<std::chrono::milliseconds>(attempt.updatedAt.time_since_epoch()).count();
    nlohmann::json entry{{"attempt_id", attempt.identity.attemptId},
                         {"link", toString(attempt.link)},
                         {"started_unix_ms", attempt.identity.startedUnixMs},
                         {"updated_unix_ms", updatedUnixMs},
                         {"queued", false},
                         {"preparing_workspace", false},
                         {"updating", false}};
    if (!attempt.identity.requestKind.empty()) {
        entry["request_kind"] = attempt.identity.requestKind;
    }
    if (!attempt.identity.chatId.empty()) {
        entry["chat_id"] = attempt.identity.chatId;
    }
    if (!attempt.identity.worktree.empty()) {
        entry["worktree"] = attempt.identity.worktree;
    }
    if (!report.outcome.empty()) {
        entry["outcome"] = report.outcome;
    }
    if (report.repetitions) {
        entry["repetitions"] = *report.repetitions;
    }
    std::string phase = report.outcome.empty() ? report.phase : std::string("finished");
    std::optional<AttemptJobCounts> jobs;
    std::optional<std::int64_t> eta;

    if (report.forecast && report.outcome.empty()) {
        // Taking newer code: the forecast stands for the followed request until a new one is followed.
        entry["updating"] = true;
        if (phase.empty()) {
            phase = "updating_canonical";
        }
        jobs = *report.forecast;
        eta = report.etaUnixMs;
    } else {
        const bool live = followed && (followed->waiting || followed->active) && report.outcome.empty();
        // While it runs without following a request, a gate has nothing it could count: the earlier proofs alone
        // would read as a gate with nothing to run. Once it ended without one, what it planned is its whole count.
        if (followed) {
            entry["request_id"] = followed->id;
            jobs = withJudgement(followed->counts, report.judgedFailed);
            jobs->proven += report.provenEarlier;
        } else if (!report.outcome.empty() && !report.requestId) {
            // (A request it names that the service no longer knows, after a restart, leaves it uncounted rather
            // than miscounted.)
            AttemptJobCounts planned;
            planned.pending = report.notSubmitted;
            planned.proven = report.provenEarlier;
            jobs = planned;
        }
        if (live) {
            const bool queued = followed->waiting || followed->phase == "queued";
            entry["queued"] = queued;
            entry["preparing_workspace"] = !queued && followed->preparingWorkspace;
            if (requestDecidesPhase(phase)) {
                phase = followed->waiting ? std::string("queued") : followed->phase;
            }
            if (followed->waiting) {
                // A waiting request has planned nothing yet: all it can say is how many jobs it holds.
                jobs->pending = followed->counts.pending + followed->counts.running + followed->counts.passed +
                    followed->counts.failed;
                jobs->running = 0;
                jobs->passed = 0;
                jobs->failed = 0;
            }
            if (!queued) {
                eta = followed->etaUnixMs ? followed->etaUnixMs : report.etaUnixMs;
            }
            if (followed->failedChecks > 0) {
                entry["failed_checks"] = followed->failedChecks;
            }
            if (followed->pass) {
                entry["repetition"] = *followed->pass;
            }
        } else if (report.outcome.empty()) {
            eta = report.etaUnixMs;
        }
    }
    if (!phase.empty()) {
        entry["phase"] = phase;
    }
    if (jobs) {
        entry["jobs"] = jobs->toJson();
    }
    if (eta && *eta > 0 && *eta - updatedUnixMs <= kMaxEtaAheadMs) {
        entry["eta_unix_ms"] = *eta;
    }
    return entry;
}
