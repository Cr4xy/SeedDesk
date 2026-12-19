#pragma once

#include "src/common.hpp"
#include "third-party/nlohmann/json.hpp"

#include <cstdint>
#include <filesystem>
#include <map>
#include <mutex>
#include <optional>
#include <set>
#include <string>
#include <string_view>
#include <vector>

inline constexpr std::string_view legacyHistoryHeader =
    "timestamp_ms,cpu_avg_cores,ram_peak_bytes,ram_avg_bytes,disk_peak_bytes,duration_seconds,exit_status";
inline constexpr std::string_view historyHeader =
    "timestamp_ms,cpu_avg_cores,ram_peak_bytes,ram_avg_bytes,disk_peak_bytes,duration_seconds,exit_status,dirty";
inline constexpr std::string_view interruptedHistoryRow = ",#interrupted";

// Every extra build and what it was used for, one row per event, to judge whether stages 3 and 4 are worth keeping.
// queued: the planner's estimates of the waiting work behind it and its worth (none on luck); built, stopped, failed,
// lost: how long the run took; used: a job that ran on that machine with an extra build's outputs, and how long it ran.
inline constexpr std::string_view extraBuildsHeader =
    "timestamp_ms,request,event,job,machine,on_luck,waiting_seconds,worth_seconds,duration_seconds";

Proofs loadProofs(const std::string& path);
void appendRecord(const std::string& path, const std::string& record, std::string_view header = {},
                  std::string_view legacyHeader = {});
void appendJobHistory(const std::filesystem::path& root, const std::string& runner, const std::string& jobId,
                      const TestRun& run);
TestRun parseHistoryRow(std::string_view row);
void loadHistoryFile(const std::filesystem::path& path, std::vector<TestRun>& runs);
void loadHistory(const std::filesystem::path& root, std::map<std::string, TestCase>& testCases);

// Eager-loaded in-memory store of all per-job CSV run history across runners. Loaded once at daemon
// startup and updated incrementally on every recorded run so `addTestCases`, `job-stats`, and `history`
// RPCs serve directly from RAM with zero directory scans.
class HistoryStore
{
public:
    void loadAll(const std::filesystem::path& root);
    std::uint64_t recordRun(const std::string& jobId, const std::string& runner, const TestRun& run);
    std::uint64_t revision() const noexcept;
    std::map<std::string, std::vector<TestRun>> copyJobRuns(const std::string& jobId) const;
    nlohmann::json jobStatsJson(std::uint64_t sinceRevision = 0) const;
    nlohmann::json jobHistoryJson(const std::string& jobId) const;

    // The memory ceiling of every job that declares none (`job_memory_limit_mib`), and what a job's definition
    // declares (`memory_mib`, 0 for nothing): `job-stats` leaves runs above their job's ceiling out of its estimates.
    void setDefaultJobMemoryLimit(std::int64_t bytes);
    std::int64_t defaultJobMemoryLimit() const;
    void noteDeclaredJobMemoryLimit(const std::string& jobId, std::int64_t bytes);

private:
    mutable std::mutex mutex;
    std::map<std::string, std::map<std::string, std::vector<TestRun>>> byJob;
    std::uint64_t revision_ = 0;
    std::int64_t defaultJobMemoryLimit_ = defaultJobMemoryLimitBytes;
    std::map<std::string, std::int64_t> declaredJobMemoryLimits;
};

std::int64_t tmpfsScratchEstimate(const TestCase& job);
std::int64_t tmpfsScratchSize(const TestCase& job);
// `defaultJobMemoryLimit` is the ceiling of a job that declares none; runs whose memory peak lies above the job's
// ceiling size nothing (`exceedsJobMemoryCeiling`).
std::optional<RunEstimate> estimateDemand(const TestCase& job, const std::string& runner,
                                          std::int64_t defaultJobMemoryLimit = defaultJobMemoryLimitBytes);

// Atomic file persistence (write temp, fsync, rename).
void writeFileAtomic(const std::filesystem::path& path, std::string_view content);

// Persistent monotonic request IDs and ended-request verdicts under <stateDir>.
std::uint64_t loadNextRequestId(const std::filesystem::path& stateDir);
void saveNextRequestId(const std::filesystem::path& stateDir, std::uint64_t nextId);
void saveEndedRequestRecord(const std::filesystem::path& stateDir, std::uint64_t id,
                            const nlohmann::json& statusRecord, std::size_t maxRetained);
std::optional<nlohmann::json> loadEndedRequestRecord(const std::filesystem::path& stateDir, std::uint64_t id);
std::optional<nlohmann::json> loadEndedRequestRecordByAttemptId(const std::filesystem::path& stateDir,
                                                                std::string_view attemptId);
nlohmann::json verdictFromStatusRecord(const nlohmann::json& statusRecord);

// Local disk hygiene for sds-execution-* workspaces/logs and failed VM artifacts.
SweepSummary sweepLocalWorkspaces(const std::filesystem::path& diskDir,
                                  const std::set<std::filesystem::path>& activeWorkspaceRoots,
                                  const RetentionPolicy& logPolicy, bool sweepOrphanedData,
                                  std::optional<std::filesystem::file_time_type> now = std::nullopt,
                                  const std::string& ownerTag = {},
                                  std::chrono::hours foreignOrphanMinAge = std::chrono::hours{24});
SweepSummary pruneLocalArtifactDirs(const std::filesystem::path& artifactsDir, const RetentionPolicy& policy,
                                    std::optional<std::filesystem::file_time_type> now = std::nullopt);
SweepSummary pruneLocalLogFiles(const std::filesystem::path& logsDir, const RetentionPolicy& policy,
                                std::optional<std::filesystem::file_time_type> now = std::nullopt);
