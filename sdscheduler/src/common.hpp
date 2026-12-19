#pragma once

#include <algorithm>
#include <array>
#include <chrono>
#include <cstddef>
#include <cstdint>
#include <deque>
#include <filesystem>
#include <map>
#include <memory>
#include <optional>
#include <ostream>
#include <set>
#include <stdexcept>
#include <string>
#include <string_view>
#include <unordered_map>
#include <unordered_set>
#include <vector>

#include <sys/types.h>

constexpr std::int64_t mib = 1024 * 1024;
// The size of a memory scratch whose job names none, as SeedDesk's own test runner gives it.
constexpr std::int64_t defaultPrivateScratchSize = 4'096 * mib;
// Default whole-job memory ceiling (`MemoryMax=`): 16 GiB, matching SeedDesk's Test Worker Pool.
constexpr std::int64_t defaultJobMemoryLimitBytes = 16'384 * mib;

using Clock = std::chrono::steady_clock;

struct TestRun
{
    std::optional<std::int64_t> timestamp_ms;
    std::optional<double> cpu_avg;
    std::optional<std::int64_t> ram_peak;
    std::optional<std::int64_t> ram_avg;
    std::optional<std::int64_t> disk_peak;
    std::optional<double> duration_seconds;
    std::optional<int> exit_status;
    bool dirty = false;
};

struct RunEstimate
{
    double cpu_avg;
    // The most memory a run is expected to reach; planned strictly against physical RAM.
    std::int64_t ram_peak;
    std::int64_t ram_avg;
    std::optional<std::int64_t> disk_peak;
    double duration_seconds;
    // Minimum CPU cores kept reserved while this run executes, even when a probe catches it idle.
    double cpu_floor = 0.0;
    // True when produced from a generic kind/ad-hoc fallback rather than recorded history or explicit estimated_ram_mib.
    bool kindFallback = false;
    // True when produced from a static TestJobDefinitions.json fallback estimate rather than recorded history.
    bool definitionFallback = false;

    bool isFallback() const noexcept
    {
        return kindFallback || definitionFallback;
    }
};

struct CapabilityState
{
    bool available = true;
    std::string reason;
    bool broken = false;
};

struct RunnerCapabilities
{
    bool probed = false;
    std::string architecture;
    std::map<std::string, std::string> osRelease;
    std::string hostProfile;
    std::string packageBackend;
    bool kvmAvailable = false;
    std::string kvmReason;
    bool qemuAvailable = false;
    std::string qemuReason;
    bool vmJobsAllowed = false;
    std::string vmReason;
    std::map<std::string, CapabilityState> capabilities;
    std::map<std::string, std::string> installedPackages;
    std::string packageDbStamp;
    std::map<std::string, std::string> rustcByChannel;
};

struct CapabilitySkipRecord
{
    std::string test;
    std::string capability;
    std::string reason;
    std::string requirement;
};

struct IoUsage
{
    std::optional<std::int64_t> readBytes;
    std::optional<std::int64_t> writtenBytes;
    std::optional<std::int64_t> readOperations;
    std::optional<std::int64_t> writeOperations;
    std::optional<std::int64_t> ioSomeMs;
    std::optional<std::int64_t> ioFullMs;

    bool empty() const noexcept
    {
        return !readBytes && !writtenBytes && !readOperations && !writeOperations && !ioSomeMs && !ioFullMs;
    }
};

struct CheckFailureRecord
{
    std::string check;
    std::string outcome;
    std::string lane;
    std::optional<int> repetition;
    double offsetSeconds = 0.0;
};

struct CheckTelemetry
{
    std::vector<std::string> executed;
    std::size_t skipped = 0;
    std::size_t unidentified = 0;
    std::vector<CheckFailureRecord> failures;
    std::size_t failuresDropped = 0;
    std::vector<std::string> failedSteps;
    // check identity -> {total_seconds, execution_count}
    std::map<std::string, std::pair<double, std::size_t>> durations;

    bool empty() const noexcept
    {
        return executed.empty() && skipped == 0 && unidentified == 0 && failures.empty() &&
            failedSteps.empty() && durations.empty();
    }
};

struct FlakeTarget
{
    std::string key;
    std::string path;
    std::string blob;
    int run = 1;
    std::string profile;
    std::string seed;
    std::string verdictEnvJson;
};

// Explicit read-only external files supplied to an ad-hoc focused diagnostic (`make focused INPUTS=...`).
// Validated and frozen before execution; never Git or build graph inputs, and never retained after the run.
inline constexpr std::size_t diagnosticInputsMaxFiles = 16;
inline constexpr std::uint64_t diagnosticInputsMaxBytes = 8'000'000;
inline constexpr std::size_t diagnosticInputsManifestMaxBytes = 65536;
inline constexpr std::string_view diagnosticInputsSandboxPath = "/tmp/seeddesk-diagnostic-inputs";
inline constexpr std::string_view diagnosticScratchSandboxPath = "/tmp/seeddesk-diagnostic-scratch";
inline constexpr std::string_view diagnosticInputsEnvName = "SEEDDESK_DIAGNOSTIC_INPUTS";
inline constexpr std::string_view diagnosticScratchEnvName = "SEEDDESK_DIAGNOSTIC_SCRATCH";

struct DiagnosticInputFile
{
    std::string name;
    std::string source;
    std::uint64_t sizeBytes = 0;
    std::string sha256;
    std::string data;
};

struct DiagnosticInputPackage
{
    int schema = 1;
    std::vector<DiagnosticInputFile> files;
    // Canonical compact JSON of manifest.json (keys sorted, without payload bytes).
    std::string manifestJson;
    // Lowercase 64-hex SHA-256 of manifestJson.
    std::string manifestSha256;
};

struct TestCase
{
    std::map<std::string, std::vector<TestRun>> pastRuns;

    std::string id;
    std::string kind;
    std::string command;
    std::string description;
    // What its definition says of a memory scratch: what it held in a measured run, and the filesystem's size when
    // the job names one (private_scratch_mib and private_scratch_size_mib, in bytes here); 0 for none.
    std::int64_t privateScratch = 0;
    std::int64_t privateScratchSize = 0;
    // Whole-job memory limit from TestJobDefinitions.json (`memory_mib`, in bytes); 0 means default ceiling.
    std::int64_t memoryLimit = 0;
    // Host package need IDs declared in TestJobDefinitions.json (`host_needs`).
    std::vector<std::string> hostNeeds{};
    // Runtime capabilities from config/test-capabilities.json referenced by skips for this job.
    std::vector<std::string> capabilityRequirements{};
    // Compact canonical JSON of `test_capabilities.context_for_job` handed via `SEEDDESK_TEST_CAPABILITY_CONTEXT`.
    std::string capabilityContextJson{};
    // Optional host condition string (`SEEDDESK_TEST_JOB_HOST_CONDITION`) when a required capability is broken or
    // guest image is unavailable.
    std::string hostCondition{};
    // Compact canonical JSON of this job's environment document (verdict_document or output_document), handed to its
    // clean runs as `SEEDDESK_JOB_ENVIRONMENT`.
    std::string environmentDocJson{};
    // The job's own key (64 hex digits) handed via `SEEDDESK_JOB_KEY`, with its environment document via
    // `SEEDDESK_JOB_ENVIRONMENT`, to clean runs: what a job keys its own outputs by (`runtime_components.py`,
    // `checked_test_reuse.py`) comes from SDScheduler, which alone keys jobs. Empty when the job has no reusable key.
    std::string jobKeyHex{};
    // Pinned to local execution (e.g. dependency/OSV crate-standing checks that must not download the ~2 GiB
    // crates.io database dump onto remote servers).
    bool localOnly = false;
    // Ad-hoc diagnostic command (`SDScheduler run`): skips Zero-Test Guard and may set a working subdirectory.
    bool adHoc = false;
    // Optional namespaced history key (`adhoc:<key>`) for repeatable ad-hoc workloads; empty disables history.
    std::string historyKey{};
    // Optional relative subdirectory inside /mnt/sds/checkout to execute in.
    std::string subdir{};
    // Optional persistent cache name mounted at /mnt/sds/cache/<name> (`SDSCHEDULER_CACHE_DIR`), with per-disk
    // parts at /mnt/sds/cache-parts/<name>/<id> (`SDSCHEDULER_CACHE_PARTS_DIR`, `SDSCHEDULER_CACHE_DISK_DIR`).
    std::string cacheName{};
    // Normalized Cargo --target-dir when the job invokes a locking Cargo build/check/clippy/test step.
    // Two jobs of the same request sharing a workspaceLock serialize cleanly on the same runner instead of
    // wasting CPU/RAM reservations waiting on Cargo's .cargo-lock.
    std::string workspaceLock{};
    // Optional fallback RAM and disk peak estimates from TestJobDefinitions.json (`estimated_ram_mib`,
    // `estimated_disk_mib`, in bytes); applied with a +50% safety margin only when no local/cluster history exists.
    std::optional<std::int64_t> estimatedRam = std::nullopt;
    std::optional<std::int64_t> estimatedDisk = std::nullopt;
    // Optional per-run time limit override in seconds for ad-hoc commands; 0 means config.runTimeLimit.
    std::int64_t timeLimitSeconds = 0;
    // Optional validated diagnostic input package staged read-only for an ad-hoc focused command.
    std::shared_ptr<const DiagnosticInputPackage> diagnosticInputs{};
};

using TestCases = std::map<std::string, TestCase>;

// The most memory a run of a job may hold, its unit's `MemoryMax=`: what its definition declares (`memory_mib`, 0 for
// nothing), which may lower the default ceiling but never raise it, else that default.
std::int64_t effectiveJobMemoryLimit(std::int64_t declaredBytes, std::int64_t defaultLimitBytes = defaultJobMemoryLimitBytes);
std::int64_t effectiveJobMemoryLimit(const TestCase& testCase,
                                     std::int64_t defaultLimitBytes = defaultJobMemoryLimitBytes);

// True if a run's combined RAM+swap peak exceeds its RAM-only ceiling, indicating runaway
// allocation/swapping rather than real demand. SDScheduler records such runs without memory
// measurements and excludes them from history estimates.
bool exceedsJobMemoryCeiling(const TestRun& run, std::int64_t ceilingBytes) noexcept;

struct ExecutionCheckout
{
    std::string path;
    std::string head;
    std::string name;
    std::optional<std::string> base;
    // An asset repository read with its uncommitted changes outside a dirty request: its working tree is overlaid
    // on its snapshot, and no job its files reach reads or writes a proof.
    bool dirty = false;
    // An asset repository given as a commit of its clone (`AssetRepository::commit`): `head` is that commit, and
    // its working tree is never read.
    bool pinnedCommit = false;
};

// An asset repository whose Test Jobs are selected together with SeedDesk's, as SeedDesk finds it under
// app-repositories/<name>/. Without a base commit, every job of its files is selected.
struct AssetRepository
{
    std::string name;
    std::string checkout;
    std::optional<std::string> base;
    // A full object name: the repository is read at this commit of `checkout`, a clone that holds it, in place of
    // its checked-out commit and never as a working tree. A gate sends its pinned repositories this way.
    std::optional<std::string> commit = std::nullopt;
};

using JobKey = std::array<std::uint64_t, 4>;

struct JobKeyHash
{
    std::size_t operator()(const JobKey& key) const noexcept
    {
        return std::hash<std::uint64_t>{}(key.front());
    }
};

using JobKeys = std::unordered_set<JobKey, JobKeyHash>;
using Proofs = JobKeys;

// Successful jobs for this queue. Build outputs must still be available on the listed runner.
using CompletedJobsByRunner = std::map<std::string, JobKeys>;

enum class DependencyRequirement
{
    ProofOrSuccess,
    Success,
    LocalBuildOutput
};

struct QueueDependency
{
    JobKey jobKey;
    DependencyRequirement requirement;
    // An `after_occurrences` edge: it orders occurrences of a request and hands over no output, so a request that
    // allows early starts (`Request::earlyStartFloor`) may start past it while nothing else needs the room.
    bool ordersOccurrences = false;
};

struct WaitReason
{
    std::string reason{};
    std::chrono::system_clock::time_point at{};
    std::string code{};
    std::string blockerJob{};
    std::string targetRunner{};
};

struct QueueItem
{
    std::string testCaseId;
    JobKey jobKey;
    bool allowProofReuse = true;
    // Whether a pass of this key is recorded as a proof. A build that must run for its outputs is
    // still proven by passing.
    bool recordProof = true;
    std::vector<QueueDependency> dependencies{};
    // An extra build: the job passed already, and runs again only on this machine, for its build outputs there, so
    // that the request's waiting jobs that need them can run there too.
    std::optional<std::string> onlyOn{};
    // An extra build queued on luck, without an estimate that it pays off; one per machine at a time.
    bool speculative = false;
    // Build group ID (0 for none): builds needed together by any job chain form one group and pin
    // to the machine where the first started so downstream jobs find all outputs together;
    // independent groups spread across machines.
    std::size_t buildGroup = 0;
    // The machine its build group runs on, once one of the group's builds started.
    std::optional<std::string> groupOn{};
    // Whether this job may start before the occurrences it only follows (QueueDependency::ordersOccurrences) have
    // passed; Service::allowEarlyStarts decides it before every activation and planning pass.
    bool mayStartEarly = false;
    // Why the last launch decision on each machine did not start this job, and when that decision was made.
    std::map<std::string, WaitReason> waitReasons{};
    // Unique occurrence ID within a request (e.g. "tests-foo#2" when repeat > 1); empty means testCaseId.
    std::string occurrenceId{};
    // Optional pass tier for Flake Gate ordering (0 for builds and ordinary jobs; lower runs first when ready).
    std::size_t passOrder = 0;
    // Whether runs record duration/CPU/RAM measurements into job history (false for narrowed only/focus or ad-hoc runs).
    bool recordHistory = true;
    // Whether this item runs on a dirty working tree (tagged as dirty in history; used for demand only when no clean runs exist).
    bool dirtyRun = false;
    // Optional diagnostic narrowing (`SEEDDESK_TEST_JOB_ONLY`); non-empty disables proof reuse/recording & history.
    std::vector<std::string> onlyTests{};
    // Optional Flake Gate test focus (`SEEDDESK_TEST_JOB_FOCUS`); non-empty disables proof reuse/recording & history.
    std::vector<std::string> focusTests{};
    // Optional 64-bit seed (`SEEDDESK_LOCK_CONTENTION_SEED`) for lock-contention fault injection.
    std::optional<std::uint64_t> contentionSeed = std::nullopt;
    // Optional extra validated environment variables forwarded into the sandbox.
    std::map<std::string, std::string> extraEnv{};
    // Runtime build continuing past a known security advisory (`accept_known_advisories`,
    // `ACCEPT_KNOWN_ADVISORIES=1` on `make run-fast`): forwards `acceptKnownAdvisoriesEnv`, skips
    // proofs and component store read/write, and is refused on gates
    // (`acceptKnownAdvisoriesRefusal`).
    bool acceptKnownAdvisories = false;
    // The same for a person's runtime build accepting a crate only an unreadable audit set might vouch for
    // (`accept_unreadable_audits`, ACCEPT_UNREADABLE_AUDITS=1 on make run-fast): its sandbox gets
    // `acceptUnreadableAuditsEnv`, under the same admission and with the same consequences.
    bool acceptUnreadableAudits = false;
    // Flake proof targets resolved from the immutable Git checkout for Flake Gate occurrences.
    std::vector<FlakeTarget> flakeTargets{};

    const std::string& effectiveId() const noexcept { return occurrenceId.empty() ? testCaseId : occurrenceId; }
};

enum class RunnerState
{
    Online,
    Draining,
    Disabled,
    Offline,
    NeedsLogin,
};

const char* toString(RunnerState state);

// Variable-length lexicographic priority key: higher wins at the first differing slot, with missing
// trailing slots implicitly padded with 0 (so [a, b] == [a, b, 0] and [] == [0]).
struct PriorityKey
{
    static constexpr std::size_t kMaxDepth = 32;
    std::vector<std::int64_t> values{0};

    PriorityKey() = default;
    explicit PriorityKey(std::int64_t single) : values{single} {}
    explicit PriorityKey(std::vector<std::int64_t> parts)
        : values(parts.empty() ? std::vector<std::int64_t>{0} : std::move(parts))
    {
    }

    std::int64_t at(std::size_t index) const noexcept
    {
        return index < values.size() ? values[index] : 0;
    }

    int compare(const PriorityKey& other) const noexcept
    {
        const std::size_t len = std::max(values.size(), other.values.size());
        for (std::size_t i = 0; i < len; ++i) {
            const std::int64_t a = at(i);
            const std::int64_t b = other.at(i);
            if (a != b) {
                return a < b ? -1 : 1;
            }
        }
        return 0;
    }

    bool operator==(const PriorityKey& other) const noexcept { return compare(other) == 0; }
    bool operator!=(const PriorityKey& other) const noexcept { return compare(other) != 0; }
    bool operator<(const PriorityKey& other) const noexcept { return compare(other) < 0; }
    bool operator<=(const PriorityKey& other) const noexcept { return compare(other) <= 0; }
    bool operator>(const PriorityKey& other) const noexcept { return compare(other) > 0; }
    bool operator>=(const PriorityKey& other) const noexcept { return compare(other) >= 0; }
};

std::optional<PriorityKey> parsePriorityKey(std::string_view text);
std::string formatPriorityKey(const PriorityKey& key);

inline std::ostream& operator<<(std::ostream& os, const PriorityKey& key)
{
    return os << formatPriorityKey(key);
}

enum class RequestState
{
    Waiting,
    Active,
    Passed,
    Failed,
    Cancelled,
    Replaced
};

enum class JobState
{
    Waiting,
    Running,
    Passed,
    Failed,
    Blocked,
    // Left the queue without running because a proof of its key stands in for it.
    Proven
};

struct RequestJob
{
    JobState state = JobState::Waiting;
    std::string runner;
    std::string runId;
    // Optional namespaced history key (`adhoc:<key>`) retained across ended-request pruning.
    std::string historyKey{};
    std::filesystem::path log;
    // Local mirror of a failed remote run's log (under <stateDir>/remote-logs/).
    std::filesystem::path localLog;
    // True when `localLog` holds only the trailing 16 MiB of a larger remote log.
    bool localLogTruncated = false;
    // Bounded UTF-8-safe tail of a failed run's log for sandboxed clients that cannot read host paths.
    std::string failureLogTail;
    // Path on `runner` where a failed VM job's artifacts or sealed Rust failure evidence were preserved, if any.
    std::string vmArtifacts;
    // Bounded list of relative file paths inside `vmArtifacts` captured when preserving artifacts.
    std::vector<std::string> vmArtifactFiles{};
    // Process exit status once finished (-1 while waiting/running/blocked).
    int exitStatus = -1;
    // Scheduler-level error message (e.g. memory ceiling, time limit, zero-test guard, start failure).
    std::string error;
    // True when this job ended because the scheduler intentionally stopped it on cancellation
    // with zero observed check failures, so attempt progress does not count it as failed.
    bool stoppedOnCancellation = false;
    // Number of failed checks observed in progress/events.jsonl for this job.
    std::size_t failedChecks = 0;
    // Local post-run resource and check measurements reported back to gates for `.git/seeddesk/check-history/`.
    std::optional<std::int64_t> ramPeakBytes;
    std::optional<double> cpuAvg;
    std::optional<std::int64_t> diskPeakBytes;
    IoUsage ioUsage{};
    // Normalized JSON object strings for each guest recorded in `vm-runs.jsonl`.
    std::vector<std::string> vmRunsJson{};
    std::size_t vmRunsDropped = 0;
    CheckTelemetry checkTelemetry{};
};

struct Workspace;

// Captured working-tree modifications relative to a Git checkout (or full directory snapshot for non-Git runs).
struct DirtyOverlay
{
    DirtyOverlay() = default;
    DirtyOverlay(DirtyOverlay&&) = default;
    DirtyOverlay& operator=(DirtyOverlay&&) = default;

    std::vector<std::string> deletedPaths;
    std::string tarBytes;
};

using DirtyOverlays = std::map<std::string, DirtyOverlay>;

// Move- and copy-safe lazy JobKey -> QueueItem* index for Request::selected (reset on move/copy so
// pointers never dangle into another Request's std::map).
struct SelectedKeyIndex
{
    std::size_t sourceSize = 0;
    std::unordered_map<JobKey, const QueueItem*, JobKeyHash> byKey;

    SelectedKeyIndex() = default;
    SelectedKeyIndex(const SelectedKeyIndex&) {}
    SelectedKeyIndex& operator=(const SelectedKeyIndex&)
    {
        sourceSize = 0;
        byKey.clear();
        return *this;
    }
    SelectedKeyIndex(SelectedKeyIndex&&) noexcept {}
    SelectedKeyIndex& operator=(SelectedKeyIndex&&) noexcept
    {
        sourceSize = 0;
        byKey.clear();
        return *this;
    }
};

// A folder a request asks SDScheduler to write into, judged in the asking program's own view when the request
// arrives (`callerFolderFor`). Every write below it goes through `openExportFolder` with this record, so it stays
// in the folder that program could write itself. It lives in memory only.
struct CallerFolder
{
    bool restricted = false;    // false: the program sees what SDScheduler sees
    std::filesystem::path path;
    dev_t device = 0;
    ino_t inode = 0;
    std::uint64_t mountId = 0; // SDScheduler's own mount of that folder (statx STATX_MNT_ID)
};

struct Request
{
    std::uint64_t id = 0;
    std::string worktree;
    std::string base;
    std::vector<AssetRepository> assetRepositories;
    // The commits resolved when the request was made; runs use these, not the checkouts' later state.
    std::vector<ExecutionCheckout> checkouts;
    TestCases testCases;
    std::deque<QueueItem> queue;
    std::map<std::string, RequestJob> jobs;
    RequestState state = RequestState::Waiting;
    std::chrono::system_clock::time_point submittedAt;
    double selectionMilliseconds = 0;
    // For a submit that asked for it, the plan of the jobs it queued (the `plan` reply, compact JSON): why each
    // is pending, its key, and the run order, from the one selection that queued them.
    std::string planJson;
    std::optional<std::chrono::system_clock::time_point> activatedAt;
    std::optional<std::chrono::system_clock::time_point> endedAt;

    CompletedJobsByRunner completed;
    std::unordered_map<JobKey, std::string, JobKeyHash> unsuccessful;
    std::size_t succeeded = 0;
    std::size_t failed = 0;
    std::size_t blocked = 0;
    bool proofWriteFailed = false;
    bool historyWriteFailed = false;
    // Why the request could not run, when it failed before any job started.
    std::string error;
    std::uint64_t replacedBy = 0;
    std::uint64_t replacedId = 0;
    // Higher runs first (lexicographic tuple comparison with 0-padding for missing trailing elements);
    // requests of equal priority run in the order they were submitted. A request that replaces a waiting one
    // keeps that one's submission time, and its priority too unless it names its own.
    PriorityKey priority{};
    // The queue the request runs in. Priorities order requests within one queue; the queues share the CPU fairly.
    std::string queueName = "main";
    // Optional replacement scope key: a newly queued request with a non-empty replaceKey replaces an earlier
    // waiting request carrying the exact same replaceKey. Empty disables replacement.
    std::string replaceKey;
    // Optional opaque caller attempt identifier (for example Mutator's gate attempt_id) so callers can
    // inspect or cancel only the exact attempt they launched.
    std::string attemptId;
    // Optional caller-declared request kind (e.g. "authoritative_gate", "flake_gate", "merge_manager", "app_build",
    // "flake_hunt", "diagnostic", "adhoc"). Named `request_kind` in JSON to avoid colliding with
    // ad-hoc `run`'s job `kind`.
    std::string requestKind;
    // Optional Mutator chat identity (32 lowercase hex digits) owning this request.
    std::string chatId;
    bool cancelRequested = false;
    // When true, the first failed non-extra job stops admitting any further queued jobs (in-flight jobs finish).
    bool stopOnFailure = false;
    // When set (`early_occurrences_over`), an occurrence may start before the occurrences it only follows have passed
    // while no other request at or above this priority has an unstarted job.
    std::optional<PriorityKey> earlyStartFloor;
    // When true, a failed non-extra job drops remaining queued occurrences of the same testCaseId (in-flight finish).
    bool stopSiblingsOnFailure = false;
    // Base job IDs (`testCaseId`) that already had a non-extra failure while `stopSiblingsOnFailure` is enabled;
    // prevents lost in-flight siblings from being requeued and re-started after an earlier sibling failed.
    std::set<std::string> stoppedSiblingBaseJobs;
    // Set once admission of new queued jobs has stopped (by stopOnFailure or `stop-jobs`).
    bool stopAdmission = false;
    std::map<std::string, std::shared_ptr<Workspace>> workspaces;
    // The machine its jobs run on, from the start of its first job there.
    std::optional<std::string> home;
    // Machines it does not use currently (transiently while a dropped runner tears down, or permanently on failure).
    std::set<std::string> excludedRunners;
    // Machines permanently excluded for this request (workspace/extra-build failure or repeated lost runs).
    std::set<std::string> permanentlyExcludedRunners;
    // Count of lost runs per runner for this request, bounding transient reconnect retries.
    std::map<std::string, std::size_t> lostRunsOnRunner;
    // Every selected job as it was selected, to queue it again when its run was lost with its machine.
    std::map<std::string, QueueItem> selected;
    // Build outputs that extra builds made, by machine, to record the jobs that used them.
    std::map<std::string, JobKeys> extraBuilt;
    // The machine each build group runs on, once one of its builds started (QueueItem::buildGroup).
    std::map<std::size_t, std::string> groupMachines;
    // The worktree's config/host-requirements.json content, if present, for per-runner profile matching.
    std::optional<std::string> hostRequirementsJson;
    // SHA-256 digest of hostRequirementsJson, indexing Scheduler's per-hash profile match cache.
    std::string hostRequirementsHash;
    // Whether uncommitted/untracked files are overlaid onto the workspace snapshot (forbids proofs & history).
    bool dirty = false;
    bool adHoc = false;
    // Optional persistent cache directory name (`SDSCHEDULER_CACHE_DIR`, `SDSCHEDULER_CACHE_PARTS_DIR`,
    // `SDSCHEDULER_CACHE_DISK_DIR`).
    std::string cacheName;
    // Every runner, including a replacement, uses the same capture keyed by checkout name ("" for the root
    // checkout or a non-Git snapshot). Each preparation keeps it alive independently of the request.
    inline static const auto emptyDirtyOverlays = std::make_shared<const DirtyOverlays>();
    std::shared_ptr<const DirtyOverlays> dirtyOverlays = emptyDirtyOverlays;
    // Explicit diagnostic input package for an ad-hoc focused run; cleared when the request finishes.
    std::shared_ptr<const DiagnosticInputPackage> diagnosticInputs{};
    // Canonical SHA-256 of the diagnostic input manifest when diagnosticInputs was supplied (metadata only).
    std::string diagnosticInputsManifestSha256;
    // Optional relative workspace output paths to copy out on pass (e.g. target/release/seeddesk), or, as evidence,
    // at every end.
    std::vector<std::string> exportPaths;
    std::string exportDir;
    // `exportDir` as the asking program sees it, when it asked from another view (a sandbox). In memory only: never
    // written into the request's record.
    std::optional<CallerFolder> exportFolder;
    // The exported paths are evidence that is read here, never run or installed (`export_evidence_only`), so a gate
    // runner server may produce them. Otherwise the request stays on this machine and exports only its workspace.
    // Evidence is exported however the request ends, added to what the destination holds and bounded in size.
    bool exportEvidenceOnly = false;
    // Paths below the evidence export paths that are left out of it (`export_exclude`): build outputs and locks.
    std::vector<std::string> exportExcludes;
    // Results copied whole into exportDir however the request ends (`export_results`): a recording, not evidence.
    // Each replaces the destination folder of its name, is left out of an evidence export of the same request, is
    // copied only when the destination has room for all of it, and keeps the request on this machine.
    std::vector<std::string> exportResults;
    std::vector<std::string> exportedPaths;
    // True while an async post-pass workspace export is in flight before transitioning to Passed/Failed.
    bool exporting = false;
    mutable SelectedKeyIndex selectedByKeyCache;

    const QueueItem* findSelectedByKey(const JobKey& key) const
    {
        if (selectedByKeyCache.sourceSize != selected.size()) {
            selectedByKeyCache.byKey.clear();
            selectedByKeyCache.byKey.reserve(selected.size());
            for (const auto& [id, item] : selected) {
                static_cast<void>(id);
                selectedByKeyCache.byKey.try_emplace(item.jobKey, &item);
            }
            selectedByKeyCache.sourceSize = selected.size();
        }
        const auto it = selectedByKeyCache.byKey.find(key);
        return it == selectedByKeyCache.byKey.end() ? nullptr : it->second;
    }
};

struct DiskSpace
{
    std::int64_t freeBytes = 0;
    std::string filesystem;
    // Total capacity of the filesystem in bytes; 0 when unknown.
    std::int64_t totalBytes = 0;
};

struct RunUsage
{
    std::optional<double> cpu;
    std::int64_t ram = 0;
    std::int64_t swap = 0;
    std::int64_t disk = 0;
};

struct AvailableResources
{
    float cpu;
    int cpuCount;
    int64_t ram;
    int64_t ramTotal;
    // Free swap; swap in use is never counted as room.
    int64_t swap;
    std::map<std::string, DiskSpace> disk;
    // Current usage already reflected in this snapshot, keyed by run ID.
    std::map<std::string, RunUsage> countedUsage;
};

struct Run
{
    std::string id;
    std::string jobId;
    std::string systemdName;
    std::string disk;
    std::string filesystem;
    RunEstimate estimate;
    std::optional<Clock::time_point> expectedEnd;
    JobKey jobKey{};
    bool exclusive = false;
    std::uint64_t requestId = 0;
    std::string workspaceLock{};
};

using ActiveRunsByRunner = std::map<std::string, std::vector<Run>>;

struct ResourceRelease
{
    Clock::time_point at;
    double cpu;
    std::int64_t ram;
    std::int64_t peak;
};

struct DiskBudget
{
    std::string path;
    std::int64_t freeBytes = 0;
    std::int64_t totalBytes = 0;
};

struct RunnerBudget
{
    Clock::time_point plannedAt;
    double cpu;
    double cpuLimit;
    // Planned strictly against physical RAM, never swap: `ram` subtracts active runs' expected
    // remaining growth to average and `peak` subtracts growth to peak, since available RAM already
    // excludes current holdings.
    std::int64_t ram;
    std::int64_t ramTotal;
    std::map<std::string, DiskBudget> filesystems;
    std::vector<ResourceRelease> releases;
    std::int64_t peak = 0;
    // Physical RAM capacity for peaks (swap is never counted as planning headroom).
    std::int64_t peakTotal = 0;
    bool hasUnknownEndRun = false;
    bool hasExclusiveRun = false;
    // Unexpressed CPU headroom of sampled active runs (`sum(max(0, min(estimate.cpu_avg, cpuLimit)
    // - max(*current.cpu, estimate.cpu_floor)))`). Kept out of `cpu` so backfill can use idle
    // cores, while `sustainedFreeCpu()` subtracts it to prevent double-packing during lulls.
    double activeReboundCpu = 0.0;
    // Total sustained CPU demand of all active SDScheduler runs on this runner
    // (measured/floor/expected, capped per run at cpuLimit when positive).
    double activeSustainedCpu = 0.0;

    double sustainedFreeCpu() const noexcept
    {
        return cpu - activeReboundCpu;
    }

    bool fitsMemory(const RunEstimate& estimate) const
    {
        return ram >= estimate.ram_avg && peak >= estimate.ram_peak;
    }

    void reserve(const Run& run, RunUsage current = {})
    {
        const auto& estimate = run.estimate;
        if (run.exclusive) {
            hasExclusiveRun = true;
        }
        // Host load already includes measured CPU use. Reserve the estimate until the first sample,
        // and keep any declared CPU floor reserved even when a live sample catches the run idle.
        const double expected = cpuLimit > 0.0 ? std::min(estimate.cpu_avg, cpuLimit) : estimate.cpu_avg;
        if (!current.cpu) {
            cpu -= estimate.cpu_avg;
            activeSustainedCpu += std::max(expected, estimate.cpu_floor);
        } else {
            const double accounted = std::max(*current.cpu, estimate.cpu_floor);
            if (estimate.cpu_floor > *current.cpu) {
                cpu -= estimate.cpu_floor - *current.cpu;
            }
            if (expected > accounted) {
                activeReboundCpu += expected - accounted;
            }
            activeSustainedCpu += std::max(accounted, expected);
        }
        ram -= std::max<std::int64_t>(0, estimate.ram_avg - current.ram);
        peak -= std::max<std::int64_t>(0, estimate.ram_peak - current.ram);
        const auto disk = filesystems.find(run.filesystem);
        if (estimate.disk_peak && disk != filesystems.end()) {
            disk->second.freeBytes -= std::max<std::int64_t>(0, *estimate.disk_peak - current.disk);
        }

        if (run.expectedEnd) {
            // Artifacts can outlive the run. Only CPU and RAM are forecast to return here.
            // A run past its expected end is still about to finish, so treat it as releasing now
            // rather than holding its resources forever.
            releases.push_back({std::max(*run.expectedEnd, plannedAt),
                                std::max(estimate.cpu_floor, current.cpu.value_or(estimate.cpu_avg)),
                                std::max(estimate.ram_avg, current.ram),
                                std::max(estimate.ram_peak, current.ram)});
        } else {
            hasUnknownEndRun = true;
        }
    }
};

struct Decision
{
    std::string runnerId;
    Run run;
    bool allowProofReuse = false;
    bool recordProof = false;
    bool extra = false;
    bool speculative = false;
    std::string occurrenceId{};
    std::size_t passOrder = 0;
    bool recordHistory = true;
    std::vector<std::string> onlyTests{};
    std::vector<std::string> focusTests{};
    std::optional<std::uint64_t> contentionSeed = std::nullopt;
    std::map<std::string, std::string> extraEnv{};
    bool dirtyRun = false;
    // Flake proof targets settled by this occurrence on pass/fail.
    std::vector<FlakeTarget> flakeTargets{};
    bool acceptKnownAdvisories = false;
    bool early = false;
    bool acceptUnreadableAudits = false;
    // Optional namespaced history key (`adhoc:<key>`) when an ad-hoc job opted into recording history.
    std::string historyKey{};

    // Whether a person's own-risk choice shaped this run, so that nothing it does may stand in for a gate's.
    bool personOverride() const noexcept { return acceptKnownAdvisories || acceptUnreadableAudits; }

    const std::string& effectiveId() const noexcept { return occurrenceId.empty() ? run.jobId : occurrenceId; }
    const std::string& historyId() const noexcept { return historyKey.empty() ? run.jobId : historyKey; }
};

struct LocalExecutionDisk
{
    std::string path;
    std::string filesystem;
    double cpuLimit;
    std::int64_t ramTotal;
    std::int64_t peakTotal;
    std::uintmax_t capacity;
};

// Where a machine keeps what SDScheduler gives it, and how much of its CPU runs may use. This PC is "local"; another
// machine is its SSH address or alias. Nothing of SDScheduler is installed on another machine: the service sends every
// command it runs there.
struct RunnerSettings
{
    std::string address;
    // Where requests' workspaces go; the one with the most free room is taken.
    std::vector<std::string> disks;
    float targetCpuPercentage = 80.0f;
    std::string vmCache;
    std::string failedVmArtifacts;
    // Bare repositories that hold the commits of requests running there; empty for this PC, which uses the checkouts.
    std::string repositories;
    // Optional remote base directory (from gate-runner-servers.json or config.json). When remote paths above are
    // omitted, they derive from this directory, or from "$HOME/sdscheduler" resolved on the remote host at connect.
    std::optional<std::string> remoteDirectory;
    bool enabled = true;
};

struct VerifiedStorageBase
{
    std::filesystem::path storageDir;
    std::filesystem::path workspacesDir;
};

struct RetentionPolicy
{
    std::size_t maxEntries = 0;
    std::chrono::seconds maxAge{0};
    std::uint64_t maxBytes = 0;
};

struct SweepSummary
{
    std::size_t orphanedDataRemoved = 0;
    std::size_t dirsPruned = 0;
    std::uint64_t bytesReclaimed = 0;
};

struct Config
{
    std::optional<std::filesystem::path> configFile;
    std::optional<std::filesystem::path> repoRoot;
    std::optional<std::filesystem::path> commonGitDir;
    std::optional<std::filesystem::path> serversConfigFile;
    std::optional<std::filesystem::path> mutatorSettingsFile;

    std::filesystem::path runtimeDir;
    std::filesystem::path socketPath;
    // Host-only admin Unix socket (parent dir 0700, socket 0600, never mounted into any sandbox)
    // exclusively serving privileged proof-store mutations such as human flake sign-offs.
    std::filesystem::path adminSocketPath;
    // A second name of socketPath in a folder that holds nothing else, so that a sandbox can show
    // that folder and find the socket of every later start in it. Empty when the socket lies outside the state folder.
    std::filesystem::path sandboxSocketPath;
    std::filesystem::path lockPath;
    std::filesystem::path sshControlDir;

    std::filesystem::path stateDir;
    std::optional<std::filesystem::path> backgroundWorkStatusPath;
    std::filesystem::path proofPath;
    // Unified SeedDesk proof store directory (`<common>/seeddesk/proofs/` in repo mode, `<stateDir>/proofs` otherwise).
    std::filesystem::path sharedProofDir;
    std::filesystem::path historyPath;
    std::filesystem::path extraBuildsPath;
    std::filesystem::path vmOverlaysDir;
    std::filesystem::path fallbackLocalDisk;

    std::size_t maxActiveRequests = 3;
    std::chrono::seconds runTimeLimit{3600};
    std::int64_t jobMemoryLimitBytes = defaultJobMemoryLimitBytes;
    bool idleSlicePriority = true;
    std::chrono::seconds rediscoveryInterval{30};

    std::size_t maxRetainedLogDirs = 128;
    std::chrono::hours retainedLogMaxAge{24 * 7};
    std::uint64_t retainedLogMaxBytes = 512ULL * 1024 * 1024;
    std::size_t maxRetainedVmArtifacts = 64;
    std::chrono::hours retainedVmArtifactMaxAge{24 * 14};
    std::size_t maxRetainedRequests = 512;

    RunnerSettings local;
    std::vector<VerifiedStorageBase> verifiedStorageBases;
    std::vector<RunnerSettings> servers;
    std::vector<std::string> warnings;

    RetentionPolicy logRetentionPolicy() const
    {
        return {maxRetainedLogDirs, std::chrono::duration_cast<std::chrono::seconds>(retainedLogMaxAge),
                retainedLogMaxBytes};
    }

    RetentionPolicy vmArtifactRetentionPolicy() const
    {
        return {maxRetainedVmArtifacts, std::chrono::duration_cast<std::chrono::seconds>(retainedVmArtifactMaxAge), 0};
    }
};

class FileDescriptor
{
public:
    explicit FileDescriptor(int fd) : fd(fd) {}
    ~FileDescriptor();
    FileDescriptor(const FileDescriptor&) = delete;
    FileDescriptor& operator=(const FileDescriptor&) = delete;
    int get() const { return fd; }

private:
    int fd;
};

struct UsageError : std::runtime_error
{
    using std::runtime_error::runtime_error;
};

const char* toString(RequestState state);
const char* toString(JobState state);
std::optional<JobKey> parseJobKey(const std::string& text);
std::string formatJobKey(const JobKey& key);
std::array<unsigned char, 32> sha256Raw(std::string_view bytes);
std::string sha256Hex(std::string_view bytes);
std::string hmacSha256Hex(std::string_view keyBytes, std::string_view message);
std::string randomHexBytes(std::size_t byteCount);
bool constantTimeEqual(std::string_view a, std::string_view b) noexcept;
std::string utcIsoTimestamp(std::time_t seconds);
std::string shortHash(std::string_view text);
std::string leaseToken();
std::string shellQuote(const std::string& argument);
std::string joinCommand(const std::vector<std::string>& arguments);
std::string formatBytes(double bytes);
std::string formatSeconds(double seconds);
std::string formatLimit(std::chrono::seconds limit);
std::string formatTime(std::int64_t milliseconds);
std::string timeLimitReason(const Run& run, std::chrono::seconds runTimeLimit);
bool isFullCommit(std::string_view text);
std::optional<std::uint64_t> parseId(const std::string& text);
std::optional<int> parseCpuListCount(std::string_view cpuList);
std::uint64_t deriveContentionSeed(std::uint64_t baseSeed, std::size_t passNumber) noexcept;
// The variable a job of a runtime build that continues past a known security advisory is given, which
// scripts/cargo.sh reads. Reserved: no caller's extra env can set it.
inline constexpr std::string_view acceptKnownAdvisoriesEnv = "SEEDDESK_ACCEPT_KNOWN_ADVISORIES";
// The same for a runtime build that accepts a crate only an unreadable audit set might vouch for. Reserved too.
inline constexpr std::string_view acceptUnreadableAuditsEnv = "SEEDDESK_ACCEPT_UNREADABLE_AUDITS";
bool validExtraEnvName(std::string_view name);
bool decodeStrictBase64(std::string_view encoded, std::size_t expectedBytes, std::string& decoded);
bool isDisallowedDiagnosticScratchFilesystem(std::uint64_t fsType) noexcept;
bool validLowerIdentifier(std::string_view name) noexcept;
// An app identifier, the name of a folder directly below `apps/`: lowercase ASCII letters and digits, in words joined
// by single hyphens (`[a-z0-9]+(-[a-z0-9]+)*`, as `scripts/app_catalog.py` and `scripts/app_location.py` define it).
bool validAppFolderName(std::string_view name) noexcept;
bool validCacheName(std::string_view name);
bool validRelativeSubpath(std::string_view path);
// Jobs see the request's sources read-only, so only `target` and `.artifacts` hold anything a request made.
// They are also the only names an export may replace: below the judged folder, SDScheduler cannot see which
// entries the asking program's sandbox protects with a mount.
bool validExportPath(std::string_view path);
inline bool startsWith(std::string_view text, std::string_view prefix) noexcept
{
    return text.size() >= prefix.size() && text.substr(0, prefix.size()) == prefix;
}
inline bool endsWith(std::string_view text, std::string_view suffix) noexcept
{
    return text.size() >= suffix.size() && text.substr(text.size() - suffix.size()) == suffix;
}
std::string trimAscii(std::string_view value);
std::string sanitizeFilenameToken(std::string_view text);
template<typename ThreadMap>
void joinAndClearThreads(ThreadMap& threads) noexcept
{
    for (auto& [key, thread] : threads) {
        static_cast<void>(key);
        if (thread.joinable()) {
            thread.join();
        }
    }
    threads.clear();
}
std::string cargoTargetLock(std::string_view command);
std::string absolutePath(const std::string& path);
