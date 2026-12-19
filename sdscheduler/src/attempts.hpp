#pragma once

// Single display record for a gate attempt; the open connection is its lease (closing before an
// outcome leaves it unheld/Detached).
// Holder reports phase, followed request, earlier proofs, judged failures, forecast, and outcome;
// scheduler supplies job states, queue standing, workspace prep, ETA, failed checks, and repetition
// from the followed request.

#include "src/common.hpp"
#include "third-party/nlohmann/json.hpp"

#include <chrono>
#include <cstdint>
#include <map>
#include <optional>
#include <string>

struct AttemptJobCounts
{
    // Selected and not started; after a failure, jobs that will no longer start remain here.
    std::uint64_t pending = 0;
    std::uint64_t running = 0;
    std::uint64_t passed = 0;
    // Pending jobs a proof of their key stood in for: proved by an earlier gate or settled while this one ran.
    std::uint64_t proven = 0;
    std::uint64_t failed = 0;

    nlohmann::json toJson() const;
    bool operator==(const AttemptJobCounts& other) const noexcept;
};

AttemptJobCounts countsOfJobs(const std::map<std::string, RequestJob>& jobs);

// What the attempt's holder reported last. Every report is whole, so a holder that reconnects (after its own
// re-execution or a restart of SDScheduler) restores the record by sending its latest report again.
struct AttemptReport
{
    // The holder's phase ("planning", "running", "updating_canonical", "hand_over", ...). "running" and "queued"
    // say only that the followed request decides; any other phase is the holder's own and is shown as it is.
    std::string phase;
    std::optional<std::uint64_t> requestId;
    std::uint64_t provenEarlier = 0;
    // Jobs the followed request passed that the holder judged failed after all (its sources moved, or the tests it
    // skipped did not match the environment it planned).
    std::uint64_t judgedFailed = 0;
    // While the holder takes newer code: the counts it forecasts for the merged code, replacing the followed
    // request's until it follows a new one.
    std::optional<AttemptJobCounts> forecast;
    // Jobs the holder planned and never handed to any request (it ended before it submitted them, or had none to
    // submit); shown as pending, beside the earlier proofs, once it ended without following a request.
    std::uint64_t notSubmitted = 0;
    // The holder's own finish estimate, shown only while no followed request can estimate one.
    std::optional<std::int64_t> etaUnixMs;
    std::optional<std::uint32_t> repetitions;
    std::string outcome;
};

struct AttemptIdentity
{
    std::string attemptId;
    std::string requestKind;
    std::string chatId;
    std::string worktree;
    // When the attempt began, as its launcher measured it; kept from the first opening for every later one.
    std::int64_t startedUnixMs = 0;
};

// Reads the whole report a holder sent. Unknown fields are ignored; a malformed known field is refused.
std::optional<std::string> parseAttemptReport(const nlohmann::json& message, AttemptReport& out);
std::optional<std::string> parseAttemptOpening(const nlohmann::json& message, AttemptIdentity& identity,
                                               AttemptReport& report);

enum class AttemptLink
{
    Live,
    // Its holder's connection closed before it said how the attempt ended.
    Detached,
    Ended
};

const char* toString(AttemptLink link);

struct Attempt
{
    AttemptIdentity identity;
    AttemptReport report;
    AttemptLink link = AttemptLink::Live;
    // The connection holding it (a token the service hands out); a later opening of the same attempt takes over.
    std::uint64_t holder = 0;
    std::chrono::system_clock::time_point updatedAt{};
    // Orders attempts by their latest change, whatever the wall clock does: the attempts nobody holds are forgotten
    // oldest first by it.
    std::uint64_t sequence = 0;
    // The final counts of the attempt's requests that ended, by request; requests leave memory long before their
    // attempt is forgotten.
    std::map<std::uint64_t, AttemptJobCounts> endedRequests;
};

// At most this many ended request counts are kept per attempt (oldest request first out).
inline constexpr std::size_t kMaxAttemptEndedRequests = 16;

struct AttemptRequestView
{
    std::uint64_t id = 0;
    // Waiting for activation: nothing planned yet.
    bool waiting = false;
    // Active: its jobs are planned, running or finishing.
    bool active = false;
    AttemptJobCounts counts;
    // The active request's own phase ("queued", "preparing_workspace", "running", "exporting").
    std::string phase;
    bool preparingWorkspace = false;
    std::optional<std::int64_t> etaUnixMs;
    std::size_t failedChecks = 0;
    // The highest repetition one of its running runs executes, counting from one.
    std::optional<std::uint32_t> pass;
};

// The record every display reads. `followed` is the request the attempt's holder names, live or ended, when known.
nlohmann::json attemptToJson(const Attempt& attempt, const std::optional<AttemptRequestView>& followed);
