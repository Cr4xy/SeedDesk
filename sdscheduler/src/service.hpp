#pragma once

#include "src/attempts.hpp"
#include "src/common.hpp"
#include "src/config.hpp"
#include "src/host.hpp"
#include "src/planner.hpp"
#include "src/proof_store.hpp"
#include "third-party/nlohmann/json.hpp"

#include <atomic>
#include <condition_variable>
#include <cstdint>
#include <deque>
#include <filesystem>
#include <functional>
#include <future>
#include <map>
#include <memory>
#include <mutex>
#include <optional>
#include <set>
#include <string>
#include <string_view>
#include <sys/socket.h>
#include <sys/un.h>
#include <thread>
#include <vector>

struct RunningJob
{
    Decision decision;
    std::shared_ptr<Request> request;
    Clock::time_point startedAt{};
    // Which start of this service it was, counted from one: what orders it against a failed flake run.
    std::uint64_t startSequence = 0;
    std::thread worker;
    // Its unit was asked to stop, because nothing needs it any more or stop-jobs settled it.
    bool stopping = false;
    // True when `stop-jobs` intentionally stopped this non-extra job as already settled (should settle as Proven).
    bool settledStop = false;
    Clock::time_point lastStopAt{};
    std::shared_ptr<std::atomic<bool>> cancelFlag = std::make_shared<std::atomic<bool>>(false);
    std::shared_ptr<RunLiveTelemetry> live = std::make_shared<RunLiveTelemetry>();

    ~RunningJob()
    {
        if (worker.joinable()) {
            worker.join();
        }
    }
};

inline constexpr std::size_t maxIpcLineBytes = 64 << 20;

// A client from before the queues were renamed (a Mutator until Restart SeedDesk, or a chat branch that has not
// merged canonical since) still names a request's queue in this field. See "Renamed queue fields" in
// docs/agents/reference/GATE_RESOURCE_SCHEDULING.md for when it can go.
inline constexpr const char* kLegacyQueueField = "canal";

// Works around the 107-byte sockaddr_un limit via O_PATH on the parent dir and
// /proc/self/fd/<folder>/<name> (file lives at full path; only read-back address is short).
// Keep alive until bind or connect returns so the dir fd stays open; throws if even the socket's
// own name does not fit.
class SocketAddress
{
public:
    explicit SocketAddress(const std::filesystem::path& path);
    ~SocketAddress();
    SocketAddress(const SocketAddress&) = delete;
    SocketAddress& operator=(const SocketAddress&) = delete;
    const sockaddr* get() const { return reinterpret_cast<const sockaddr*>(&address); }
    socklen_t size() const { return length; }

private:
    sockaddr_un address{};
    socklen_t length = 0;
    int folder = -1;
};

// bind(2) and connect(2) of `fd` to the pathname socket at `path`, whatever its length; they answer as the system
// calls do, with errno set.
int bindUnixSocket(int fd, const std::filesystem::path& path);
int connectUnixSocket(int fd, const std::filesystem::path& path);
int bindUnixListenSocket(const std::filesystem::path& path, const char* removePrefix, const char* listenPrefix,
                         const std::filesystem::path& secondName = {});
bool verifyPeerUid(int fd, uid_t expectedUid);
bool sendRawLine(int fd, std::string_view text, const std::function<bool()>& shouldAbort,
                 std::chrono::milliseconds stallLimit = std::chrono::seconds(300));
bool sendLine(int fd, const nlohmann::json& message);
bool sendLine(int fd, const nlohmann::json& message, const std::function<bool()>& shouldAbort,
              std::chrono::milliseconds stallLimit = std::chrono::seconds(300));
std::optional<std::string> receiveLine(int fd, std::string& buffer);
void notifyReady(const std::string& socketPath);
nlohmann::json errorReply(const std::string& message);
std::optional<PriorityKey> parsePriorityKeyJson(const nlohmann::json& value);
nlohmann::json priorityKeyToJson(const PriorityKey& key);
// The `plan` reply for a plan summary; `withEnvironments` adds each pending job's verdict environment document.
nlohmann::json planSummaryToJson(const PlanSummary& summary, bool withEnvironments);
// The selection options of a `plan` message (its proof store excluded).
SelectionOptions planQueryOptions(const nlohmann::json& message);
// The selection a submit message asks for, into `selOpts`, or the refusal of a malformed message.
std::optional<std::string> parseSubmitSelection(const nlohmann::json& message, SelectionOptions& selOpts);
std::vector<AssetRepository> parseAssetsField(const nlohmann::json& message);
// Returns why accept_known_advisories or accept_unreadable_audits is refused, or nullopt if
// allowed.
// Allowed only for a person's runtime build (explicit jobs, local build+export, no
// proof/attempt/requestKind/chat/narrowing/repetition/extraEnv); refused for gates, Flake Gate,
// focused runs, and merge-manager validation.
std::optional<std::string> acceptKnownAdvisoriesRefusal(const SelectionOptions& selOpts, const std::string& attemptId,
                                                        const std::string& requestKind, const std::string& chatId,
                                                        const std::vector<std::string>& exportPaths,
                                                        bool exportEvidenceOnly);
// The `flake-plan` reply for a flake plan, with how many passing runs `flakes` holds of each proof.
nlohmann::json flakePlanToJson(const FlakePlanSummary& summary, const ProofLines* flakes);
// Validates that `rawExportDir` lies inside `rawWorktree` without traversing `..` or any symbolic link below the
// worktree root, returning the resolved export directory path.
std::string resolveExportDirWithinWorktree(const std::string& rawExportDir, const std::string& rawWorktree);

// Lines for a client that follows a request, handed from the service loop to the client's connection thread.
class Follower
{
public:
    void push(nlohmann::json line);
    nlohmann::json next();
    void close() noexcept;
    bool isClosed() const noexcept;

private:
    mutable std::mutex mutex;
    std::condition_variable changed;
    std::deque<nlohmann::json> lines;
    bool closed = false;
};

// Coalesced single-slot push subscriber for `{"command": "subscribe"}`: holds at most one serialized
// `overallStatus()` line in O(1) memory and signals its connection thread via an eventfd.
class StatusSubscriber
{
public:
    StatusSubscriber();
    ~StatusSubscriber();

    StatusSubscriber(const StatusSubscriber&) = delete;
    StatusSubscriber& operator=(const StatusSubscriber&) = delete;

    int fd() const noexcept { return notifyFd; }
    void publish(std::shared_ptr<const std::string> payload, std::uint64_t revision);
    std::optional<std::shared_ptr<const std::string>> take(std::uint64_t& lastSentRevision);
    void close() noexcept;
    bool isClosed() const noexcept;

private:
    mutable std::mutex mutex;
    std::shared_ptr<const std::string> latestPayload;
    std::uint64_t latestRevision = 0;
    bool closed = false;
    int notifyFd = -1;
};

// Serialized single-worker background task queue used for off-loop cleanup and persistence.
class BackgroundTaskQueue
{
public:
    BackgroundTaskQueue(std::string errorLabel, bool clearOnStop, std::function<void()> onTaskFinished = {});
    ~BackgroundTaskQueue();

    BackgroundTaskQueue(const BackgroundTaskQueue&) = delete;
    BackgroundTaskQueue& operator=(const BackgroundTaskQueue&) = delete;

    void enqueue(std::function<void()> task);
    void waitForFlush() const;
    void stop() noexcept;

private:
    std::string errorLabel;
    bool clearOnStop = false;
    std::function<void()> onTaskFinished;
    mutable std::mutex mutex;
    std::condition_variable cv;
    mutable std::condition_variable doneCv;
    std::deque<std::function<void()>> queue;
    std::uint64_t enqueued = 0;
    std::uint64_t completed = 0;
    bool stopping = false;
    std::thread worker;
};

// Deferred off-loop status augmentation (local log stat + incremental events.jsonl) executed on connection threads.
struct LiveStatusAugment
{
    std::size_t jobIndex = 0;
    std::filesystem::path logPath;
    std::filesystem::path eventsPath;
    std::shared_ptr<RunLiveTelemetry> live;
};

struct FetchArtifactsPlan
{
    std::uint64_t id = 0;
    std::string jobId;
    std::string runner;
    std::string vmArtifacts;
    std::filesystem::path dest;
    // The bound of the fetch: the request's `max_bytes`, at most `fetchCeilingBytes`, and that ceiling when it asks
    // for none. Only the smallest files within it come; the reply names the rest.
    std::uint64_t maxBytes = 0;
    // `dest` as the asking program sees it, when it asked from another view (a sandbox).
    std::optional<CallerFolder> destFolder;
};

// No fetch of a failed job's kept files brings more than this, whatever the request asks for.
inline constexpr std::uint64_t fetchCeilingBytes = 1024ull * 1024 * 1024;
std::uint64_t fetchMaxBytes(const nlohmann::json& message);

nlohmann::json fetchArtifactsReply(const FetchArtifactsPlan& plan);

struct ReadLogPlan
{
    std::uint64_t id = 0;
    std::string jobId;
    std::string runner;
    std::filesystem::path readablePath;
    bool localLogTruncated = false;
    std::string remoteLog;
    std::string fallbackTail;
    std::size_t maxBytes = 0;
    // Set when the client reads the complete log window by window rather than
    // its tail; only the complete log itself can answer such a read.
    std::optional<std::uint64_t> offset;
};

struct AttemptEvent
{
    enum class Kind
    {
        // The connection opened the attempt (or took over an earlier opening of it).
        Open,
        // The holder sent its whole latest report.
        Report,
        Release
    };
    Kind kind = Kind::Report;
    // The connection's token; only the attempt's latest holder changes it.
    std::uint64_t holder = 0;
    AttemptIdentity identity;
    AttemptReport report;
};

struct Command
{
    nlohmann::json message;
    bool isAdmin = false;
    // A submitted request, its jobs already selected.
    std::shared_ptr<Request> request;
    // Pre-loaded Config for off-loop `reload` commands.
    std::optional<Config> preloadedConfig;
    // Refreshed local package DB snapshot (stamp, installedPackages) probed off-loop on `submit` when changed.
    std::optional<std::pair<std::string, std::map<std::string, std::string>>> refreshedLocalPackages;
    std::promise<nlohmann::json> reply;
    // Set for a wait that follows its request: progress lines and the final answer go here instead of reply.
    std::shared_ptr<Follower> follower;
    std::shared_ptr<StatusSubscriber> subscriber;
    // Phase-2 off-loop work plans populated by handle() on the event loop and executed on the client thread.
    bool needEndedDiskLookup = false;
    std::vector<LiveStatusAugment> statusAugments;
    std::optional<FetchArtifactsPlan> fetchPlan;
    std::optional<ReadLogPlan> readLogPlan;
    // The folder the request names to write into (`export_dir`, `dest`), judged in the asking program's view when the
    // request arrived (`callerCheckFor`).
    std::optional<CallerFolder> callerFolder;
    std::optional<AttemptEvent> attemptEvent;

    // The final answer, which carries "done".
    void answer(nlohmann::json value);
};

// Watches parent directories of configuration files with Linux inotify so direct edits and atomic renames
// immediately trigger a live reload.
class ConfigWatcher
{
public:
    ConfigWatcher(std::vector<std::filesystem::path> files, std::function<void()> onChange);
    ~ConfigWatcher();

    ConfigWatcher(const ConfigWatcher&) = delete;
    ConfigWatcher& operator=(const ConfigWatcher&) = delete;

    bool active() const noexcept { return inotifyFd >= 0; }

private:
    int inotifyFd = -1;
    int stopFd = -1;
    std::map<int, std::set<std::string>> watchedNames;
    std::function<void()> onChange;
    std::thread worker;

    void loop();
};

std::vector<std::filesystem::path> watchedConfigPaths(const Config& config, const CliOptions& options);
// The compiler store a workspace used, with every disk configured for its machine among its workspace folders beside
// the one it was made on: a pass must see the workspaces on all of them. None when the workspace used none.
std::optional<CompilerStoreSite> compilerStoreSiteOf(const Workspace& workspace,
                                                     const std::map<std::string, RunnerSettings>& runnerConfigs);
bool hasActivationSlot(std::size_t activeCount, std::size_t activeWithQueued, std::size_t maxActiveRequests) noexcept;
std::optional<QueueItem> findReadyExtraBuild(const Request& request, const std::string& machine, const JobKey& key,
                                             const JobKeys& runningOnMachine, const JobKeys& queuedOnMachine);

struct RunnerControlState
{
    RunnerState state = RunnerState::Online;
    bool manualDrain = false;
    bool configured = true;
    std::string statusMessage;
    std::string loginUrl;
    Clock::time_point lastProbeAt{};
    Clock::time_point nextProbeAt{};
};

struct ServiceHooks
{
    bool simulated = false;
    std::function<Clock::time_point()> now;
    std::function<std::shared_ptr<Workspace>(const Request&, const std::string&, const LocalExecutionDisk&)>
        prepareWorkspace;
    std::function<void(const Request&, const Decision&, const TestCase&)> startRun;
    std::function<void(const std::string& runner, const std::string& runId)> stopRun;
    std::function<void(const std::string& runner, RunnerState state)> onRunnerTeardown;
    std::function<std::optional<std::string>(const std::string& runner, const std::string& logPath)> fetchRemoteLog;
    std::function<void()> trimHeap;
    // The bytes free where a result export writes (`availableBytesAt` when unset).
    FreeBytesAt freeBytesAt;
};

struct ServiceTestSnapshot
{
    struct QueuedInfo
    {
        std::string occId;
        std::string jobId;
        std::optional<std::string> onlyOn;
        std::map<std::string, std::string> waitCodes;
    };
    struct ActiveInfo
    {
        std::uint64_t id = 0;
        PriorityKey priority{};
        std::string queueName;
        std::size_t queued = 0;
        std::size_t running = 0;
        std::optional<std::string> home;
        bool cancelling = false;
        std::set<std::string> excludedRunners;
        std::vector<QueuedInfo> queuedItems;
    };
    struct WaitingInfo
    {
        std::uint64_t id = 0;
        PriorityKey priority{};
        std::string queueName;
    };
    struct RunningInfo
    {
        std::string runId;
        std::uint64_t requestId = 0;
        std::string runner;
        std::string jobId;
        std::string occId;
        JobKey jobKey{};
        bool exclusive = false;
        bool extra = false;
        bool stopping = false;
        std::string workspaceLock;
        Run run{};
    };

    std::vector<ActiveInfo> active;
    std::vector<WaitingInfo> waiting;
    std::vector<RunningInfo> running;
    std::size_t endedCount = 0;
    bool draining = false;
    bool cancelling = false;
};

bool validAttemptId(const std::string& value);
bool validRequestKind(const std::string& value);
bool validChatId(const std::string& value);

struct RequestIdentityFields
{
    std::string attemptId;
    std::string requestKind;
    std::string chatId;
};

class Service
{
public:
    static constexpr std::chrono::seconds kHeapTrimIdleDelay{30};
    static constexpr std::chrono::minutes kHeapTrimBusyInterval{3};

    Service(Config config, std::map<std::string, RunnerSettings>& runnerConfigs, Scheduler& scheduler,
            std::map<std::string, std::unique_ptr<CpuSlice>>& slices, std::shared_ptr<ExecutionWakeup> wakeup,
            std::optional<CliOptions> reloadOptions = std::nullopt, std::string slicePrefix = "sdsjobs",
            std::map<std::string, RunnerControlState> initialControls = {}, bool enableAutoDiscovery = false);
    ~Service();

    Service(const Service&) = delete;
    Service& operator=(const Service&) = delete;

    nlohmann::json answer(const nlohmann::json& message, const std::function<bool(const nlohmann::json&)>& send,
                          bool isAdmin = false, std::optional<CallerFolder> callerFolder = std::nullopt,
                          std::optional<RequestIdentityFields> callerIdentity = std::nullopt);
    void serveSubscribe(int fd, const std::function<bool()>& shouldAbort);
    // Holds an `attempt` connection opened by `opening` until it closes, reading its reports from `buffer` and `fd`.
    void serveAttempt(int fd, const nlohmann::json& opening, std::string& buffer,
                      const std::function<bool()>& shouldAbort,
                      std::optional<RequestIdentityFields> callerIdentity = std::nullopt);
    void requestConfigReload(std::optional<Config> preloaded = std::nullopt);
    void run(const std::function<void()>& ending = {});
    void fail(const std::string& message) noexcept;

    void setHooksForTest(ServiceHooks hooks);
    bool stepForTest();
    nlohmann::json submitPreparedForTest(std::shared_ptr<Request> request, nlohmann::json message = nlohmann::json::object());
    nlohmann::json commandForTest(const nlohmann::json& message, bool isAdmin = false);
    nlohmann::json attemptEventForTest(AttemptEvent event);
    void completeRunForTest(RunResult result);
    ServiceTestSnapshot snapshotForTest() const;
    void addSimulatedRunnerForTest(std::string address, RunnerSettings settings,
                                   std::unique_ptr<RunnerSampler> sampler, std::unique_ptr<CpuSlice> slice);
    void simulateWorkspacePrepPendingForTest(std::uint64_t requestId, std::string runner);
    void finishSimulatedWorkspacePrepForTest(std::uint64_t requestId, std::string runner);
    void waitForHeapTrimForTest() const;
    static std::vector<std::string> pushCommitsForTest(std::uint64_t requestId,
                                                       const std::vector<ExecutionCheckout>& checkouts,
                                                       const RunnerSettings& settings, const std::string& ownerTag)
    {
        return pushCommits(requestId, checkouts, settings, ownerTag);
    }

private:
    struct ActiveRequest
    {
        std::shared_ptr<Request> request;
        // This PC's disk, against whose capacity a job is judged runnable at all.
        LocalExecutionDisk localDisk{};
        // The disk of the request's workspace on each machine that has one.
        std::map<std::string, LocalExecutionDisk> disks;
    };

    struct DiscoveryOutcome
    {
        std::string address;
        RunnerSettings resolvedSettings;
        bool reachable = false;
        SshFailureKind failureKind = SshFailureKind::Other;
        std::string message;
        std::string loginUrl;
        std::unique_ptr<RunnerSampler> sampler;
        std::unique_ptr<CpuSlice> slice;
    };

    struct WorkspacePrepResult
    {
        std::uint64_t requestId = 0;
        std::string runner;
        LocalExecutionDisk disk{};
        bool helping = false;
        std::shared_ptr<Workspace> workspace;
        std::string error;
        double pushMs = 0.0;
        double prepareMs = 0.0;
    };

    struct ExportOutcome
    {
        std::uint64_t requestId = 0;
        // How the request ended before its export: an evidence export follows a failure or cancellation as well.
        RequestState endState = RequestState::Passed;
        std::vector<std::string> exportedPaths;
        std::string error;
        bool evidence = false;
        std::size_t evidenceFiles = 0;
        std::uint64_t evidenceBytes = 0;
        std::string evidenceRunner;
        std::vector<EvidenceFile> omitted;
        std::uint64_t omittedBytes = 0;
        std::vector<std::string> results;
        std::uint64_t resultBytes = 0;
    };
    using ExportCandidates = std::vector<std::pair<std::string, std::shared_ptr<Workspace>>>;
    struct ExportPlan
    {
        std::vector<std::string> paths;
        std::vector<std::string> excludes;
        std::vector<std::string> results;
        std::string worktree;
        std::string exportDir;
        // `exportDir` as the asking program sees it, when it asked from a sandbox.
        std::optional<CallerFolder> exportFolder;
        bool evidence = false;
        RequestState endState = RequestState::Passed;
    };
    static ExportPlan exportPlanFor(const Request& request, RequestState endState);
    // Copies a request's build outputs (after a pass), evidence and results out of the first candidate workspace
    // holding them; a result only when `freeBytesAt` its destination leaves room for all of it.
    static ExportOutcome exportRequestPaths(const ExportCandidates& candidates, const ExportPlan& plan,
                                            const FreeBytesAt& freeBytesAt);
    RequestState settleExport(Request& request, ExportOutcome&& outcome);

    struct StopSlot
    {
        std::mutex mutex;
        std::condition_variable cv;
        std::set<std::string> pendingUnits;
        bool stopping = false;
        std::thread worker;
    };

    struct HeapTrimScope
    {
        const Service* service;
        ~HeapTrimScope() { service->noteHeapTrimNeeded(); }
    };

    Config config;
    std::map<std::string, RunnerSettings>& runnerConfigs;
    Scheduler& scheduler;
    std::map<std::string, std::unique_ptr<CpuSlice>>& slices;
    std::shared_ptr<ExecutionWakeup> wakeup;
    std::optional<CliOptions> reloadOptions;
    std::string slicePrefix;
    std::string ownerTag;
    std::string selfBinarySha256;
    bool enableAutoDiscovery = false;
    ProofStore proofStore;
    // Guards the scheduler's proofs between the loop, which records them, and connection threads that copy them.
    mutable std::mutex proofsMutex;
    // One line per passing Flake Gate run of each flake key (`proofs_flake.txt`, beside the job proofs).
    ProofLines flakeProofs;
    // How many runs this service started, and, for each flake key whose run failed, how many it had started then:
    // a run that started before that failure and passes after it counts for nothing.
    std::uint64_t runStarts = 0;
    std::mutex flakeFailuresMutex;
    std::unordered_map<std::string, std::uint64_t> flakeFailedAfterStarts;

    // Guarded by wakeup->mutex.
    std::deque<std::shared_ptr<Command>> inbox;
    std::deque<RunResult> results;
    std::deque<DiscoveryOutcome> discoveries;
    std::deque<WorkspacePrepResult> workspacePreps;
    std::deque<ExportOutcome> exportOutcomes;
    std::deque<std::string> finishedTeardowns;
    bool reloadRequested = false;
    std::optional<Config> pendingReloadConfig;
    bool closed = false;

    // Only the loop's thread uses these.
    std::uint64_t nextId = 1;
    std::map<std::uint64_t, std::shared_ptr<Request>> requests;
    std::deque<std::uint64_t> endedOrder;
    std::deque<std::shared_ptr<Request>> waiting;
    std::vector<ActiveRequest> active;
    std::map<std::string, RunningJob> running;
    std::map<std::uint64_t, std::vector<std::shared_ptr<Command>>> waiters;
    std::map<std::uint64_t, std::vector<std::shared_ptr<Follower>>> followers;
    std::vector<std::shared_ptr<Command>> submitted;
    std::uint64_t statusRevision = 1;
    std::map<std::string, Attempt> attempts;
    // Counts every change of an attempt, for `Attempt::sequence`.
    std::uint64_t attemptChanges = 0;
    // At most this many attempts nobody holds any more (detached or ended) are remembered; the oldest go first.
    static constexpr std::size_t kMaxUnheldAttempts = 256;
    Clock::time_point lastSubscriberPublish{};
    mutable std::mutex subscribersMutex;
    std::vector<std::shared_ptr<StatusSubscriber>> subscribers;
    std::atomic<std::size_t> subscriberCount{0};
    // Tokens for `attempt` connections, handed out on their own threads.
    std::atomic<std::uint64_t> nextAttemptHolder{1};
    bool cancelling = false;
    // Starts nothing new and ends once the running jobs have ended.
    bool draining = false;
    // Per-machine CPU wakeups so a high-CPU job waiting on one machine is not hidden behind a smaller one on another.
    std::map<std::string, CpuWait> cpuWaits;
    // When the last run finished on each machine, to recognize probe samples that overlapped its exit.
    std::map<std::string, Clock::time_point> lastFinishedAt;
    // Most recent runner that passed each build job's exact JobKey (bounded FIFO), so subsequent requests
    // (such as Merge Manager after a chat gate) prefer the runner holding the warm checked-test/build cache.
    static constexpr std::size_t kMaxRecentBuildRunners = 4096;
    std::unordered_map<JobKey, std::string, JobKeyHash> recentBuildRunners;
    std::deque<JobKey> recentBuildRunnerOrder;
    void noteRecentBuildRunner(const JobKey& key, const std::string& runner);
    std::vector<std::string> orderedHomelessRunners(const Request& request) const;
    // Reserves a busy machine for a stalled active request while it drains so a newer queue with
    // lower cluster CPU cannot snatch it.
    // Uses a monotonic deadline so early exits, overruns, or bursting backfill jobs cannot push its
    // start forward indefinitely.
    struct RunnerDrainOwner
    {
        std::uint64_t requestId = 0;
        Clock::time_point reservedUntil{};
        bool hasDeadline = false;
    };
    std::map<std::string, RunnerDrainOwner> runnerDrainOwner;
    // Virtual-clock fair-share CPU-seconds accounting across contending queues (reset when idle).
    double fairVClock = 0.0;
    std::map<std::string, double> queueVRuntime;
    std::map<std::string, double> runnerFairVClock;
    std::map<std::string, std::map<std::string, double>> runnerQueueVRuntime;
    std::optional<Clock::time_point> lastQueueAccountAt;
    std::optional<Clock::time_point> nextQueueDrainCheckAt;
    // The runs of the last pass, by machine, for waking up when CPU frees there.
    ActiveRunsByRunner plannedRuns;
    // Count of dropped request refs per remote bare repository, for periodic git gc --auto.
    std::mutex remoteGcMutex;
    std::map<std::string, std::uint64_t> remoteGcCounters;
    // All configured remote servers (enabled, disabled, offline, online) by SSH address/alias.
    std::map<std::string, RunnerSettings> configuredServers;
    // Live availability and drain state of every known runner (including "local").
    std::map<std::string, RunnerControlState> runnerControls;
    std::map<std::string, std::thread> discoveryThreads;
    std::map<std::string, std::thread> teardownThreads;
    std::map<std::pair<std::uint64_t, std::string>, std::thread> workspacePrepThreads;
    std::set<std::pair<std::uint64_t, std::string>> simulatedWorkspacePrepsForTest;
    std::map<std::uint64_t, std::thread> exportThreads;
    // Per-runner coalescing async stop workers so stopping local units never blocks behind dead remote SSH hosts.
    std::map<std::string, std::unique_ptr<StopSlot>> stopSlots;
    // Periodic & rescan-triggered remote server package update scanner (writes notice for desktop warning triangle).
    std::mutex updateScannerMutex;
    std::condition_variable updateScannerCv;
    bool updateScannerStopping = false;
    bool updateScannerDirty = false;
    std::vector<std::string> updateScannerEnabledServers;
    std::set<std::string> updateScannerConfiguredServers;
    std::set<std::string> updateScannerPriorityAliases;
    std::filesystem::path serverUpdatesNoticePath;
    std::thread updateScannerThread;
    // Off-loop glibc heap trimming so freed arena pages from selection/status bursts return via MADV_DONTNEED.
    mutable std::atomic<bool> heapTrimNeeded{false};
    std::atomic<bool> heapTrimInFlight{false};
    std::optional<Clock::time_point> heapTrimDirtySince;
    std::optional<Clock::time_point> heapTrimIdleSince;
    Clock::time_point lastHeapTrimAt{};
    mutable std::mutex heapTrimMutex;
    std::condition_variable heapTrimCv;
    mutable std::condition_variable heapTrimDoneCv;
    bool heapTrimRequested = false;
    bool heapTrimStopping = false;
    std::thread heapTrimWorker;
    // Dedicated lightweight persistence worker for ended-request JSON and extra-builds.csv (off-loop; drains on stop).
    BackgroundTaskQueue persistenceTasks;
    // Serialized background worker for post-request cleanup (forgetCommits, workspace removal, sweeps; drops queued
    // non-essential remote cleanup tasks on daemon shutdown because startup sweep reclaims orphaned data).
    BackgroundTaskQueue cleanupTasks;
    ServiceHooks hooks{};
    // The compiler stores of the repositories this service's workspaces used, on every machine, kept collected
    // off the event loop and outside the job slots; made with the first one.
    std::unique_ptr<CompilerStoreCollection> compilerStores;

    bool stepOnce();
    void rememberCompilerStore(const Workspace& workspace);
    Clock::time_point currentNow() const;
    const RunnerSettings& settingsOf(const std::string& address) const;
    bool isRunnerAcceptingWork(const std::string& address) const;
    std::size_t runningJobsOn(const std::string& address) const;
    // Keys of proof-recording jobs running anywhere in the pool whose proof an identical queued job will reuse.
    std::set<JobKey> inFlightProofKeys() const;
    std::set<std::string> usableRunners() const;
    void teardownRunner(const std::string& address, RunnerState targetState, std::string message = {},
                        std::string loginUrl = {}, bool eraseIfUnconfigured = false);
    bool processTeardowns();
    void finishDrainedRunners();
    nlohmann::json drainRunner(const std::string& address);
    nlohmann::json resumeRunner(const std::string& address);
    nlohmann::json reloadConfig(std::optional<Config> preloaded = std::nullopt);
    void syncSliceQuota(const std::string& runner, float targetCpuPercentage,
                        const AvailableResources* preSampled = nullptr);
    void checkRunnerHealth();
    bool processDiscoveries();
    void maybeLaunchDiscoveries();
    bool processWorkspacePreps();
    // Whether a request ending in `state` exports: build outputs only when it passed, evidence however it ended,
    // unless the service itself is stopping.
    bool exportsAtEnd(const Request& request, RequestState state) const;
    void launchExportAsync(const std::shared_ptr<Request>& request, RequestState endState);
    bool processExportOutcomes();
    bool hasWorkspacePrepFor(std::uint64_t requestId) const;
    std::vector<std::string> preparingRunnersFor(std::uint64_t requestId) const;
    void stopAsyncWorkers() noexcept;
    void noteHeapTrimNeeded() const noexcept;
    void maybeScheduleHeapTrim();
    void heapTrimLoop();
    void stopHeapTrimWorker() noexcept;
    void stopAllStopSlots() noexcept;
    void publishStatusToSubscribers(bool force = false);
    void removeSubscriber(const std::shared_ptr<StatusSubscriber>& sub) noexcept;
    void closeAllSubscribers() noexcept;
    void startServerUpdateScanner();
    void stopServerUpdateScanner() noexcept;
    void notifyServerUpdateScanner(const std::string& priorityAlias = {});
    void serverUpdateScannerLoop();
    std::optional<nlohmann::json> lookupEndedRecord(std::uint64_t id) const;
    nlohmann::json executePhase2(const std::shared_ptr<Command>& command, nlohmann::json reply) const;
    void evictEndedRequests();
    void report(const Request& request, const std::string& text, bool problem = false);
    void reportEvent(const Request& request, const std::string& text, nlohmann::json event, bool problem = false);
    nlohmann::json stopJobs(const nlohmann::json& message);
    std::size_t dropQueuedJobs(Request& request, const std::function<bool(const QueueItem&)>& matches,
                               const std::string& reason, bool markBlocked = true);
    Proofs proofSnapshot() const;
    bool holdsProof(const std::string& key) const;
    void recordProofLine(const std::string& key);
    // Records a passing Flake Gate run of `key`, the `startSequence`th run this service started; the lines of `key`
    // held after it, or none when the run started before the key's latest failure.
    std::optional<std::size_t> recordFlakePass(const std::string& key, std::uint64_t startSequence);
    // A failed run of `key`: every passing run of it recorded so far counts for nothing.
    void recordFlakeFailure(const std::string& key);
    bool post(const std::shared_ptr<Command>& command);
    static nlohmann::json verdict(const Request& request);
    static bool validQueueName(const std::string& name);
    std::map<std::string, AvailableResources> samples() const;
    static double measuredRunCores(const std::string& runId, const RunningJob& job,
                                   const std::map<std::string, AvailableResources>& sampled);
    void accountQueueUsage(const std::map<std::string, AvailableResources>& sampled);
    double queueCpu(const std::string& queueName, const std::map<std::string, AvailableResources>& sampled) const;
    double queueFairScore(const std::string& queueName, double liveCpu) const;
    double queueSpentDisplay(const std::string& queueName) const;
    static bool ranksBefore(const Request& left, const Request& right);
    void sortByRank();
    static bool ended(const Request& request);
    void handle(const std::shared_ptr<Command>& command);
    void cancel(const std::shared_ptr<Command>& command, std::uint64_t id, bool wait = true);
    static double secondsSince(std::chrono::system_clock::time_point then);
    nlohmann::json overallStatus() const;
    void handleAttemptEvent(const std::shared_ptr<Command>& command);
    // Keeps an ended request's final counts in its attempt, for as long as the attempt is remembered.
    void noteAttemptRequestEnded(const Request& request);
    void forgetOldestUnheldAttempts();
    // The request `attempt` follows, the one its holder names, as it shows now; `liveViews` holds what each live
    // request shows (by request).
    std::optional<AttemptRequestView> attemptRequestView(
        const Attempt& attempt, const std::map<std::uint64_t, AttemptRequestView>& liveViews) const;
    nlohmann::json attemptStatus(const std::string& attemptId) const;
    // The attempt a request names when nobody opened it: the request alone stands for it.
    static Attempt implicitAttempt(const Request& request);
    nlohmann::json prioritize(const nlohmann::json& message);
    nlohmann::json whyWaiting(const std::string& jobId) const;
    nlohmann::json fetchArtifactsPlan(const std::shared_ptr<Command>& command) const;
    nlohmann::json readLogPlan(const std::shared_ptr<Command>& command) const;
    nlohmann::json readJobLogOffLoop(const ReadLogPlan& plan) const;
    nlohmann::json readJobLogRangeOffLoop(const ReadLogPlan& plan) const;
    nlohmann::json recentRequests(const nlohmann::json& message) const;
    nlohmann::json requestStatus(const Request& request,
                                 std::vector<LiveStatusAugment>* augments = nullptr) const;
    void enqueue(const std::shared_ptr<Command>& command);
    void replyToSubmits();
    void endRequest(const std::shared_ptr<Request>& request, RequestState state);
    bool hasRuns(const Request& request) const;
    void endFinishedRequests();
    bool allowEarlyStarts();
    bool activate();
    void collect(RunResult& result);
    void requeueLost(const RunningJob& run, const std::string& why);
    void leaveRunner(Request& request, const std::string& runner, bool exclude = true, bool permanent = false);
    void onRunnerCameOnline(const std::string& address);
    bool canRunnerExecuteItem(const Request& request, const std::string& runner, const QueueItem& item,
                              const LocalExecutionDisk* pinnedDisk = nullptr) const;
    bool hasOtherEligibleRunner(const Request& request, const std::string& machine, const QueueItem& item) const;
    bool hasRunsOn(const Request& request, const std::string& runner) const;
    std::int64_t maxQueuedDiskPeakForRunner(const Request& request, const std::string& runner) const;
    void clearGroupPinsForRunner(const std::string& runner);
    void requeue(Request& request, const std::string& id, const std::string& ignoredRun = {});
    void requeueMissingBuilds(Request& request, const std::string& ignoredRun = {});
    static std::vector<std::string> pushCommits(std::uint64_t requestId,
                                                const std::vector<ExecutionCheckout>& checkouts,
                                                const RunnerSettings& settings, const std::string& ownerTag);
    void forgetCommits(std::uint64_t requestId, const std::vector<ExecutionCheckout>& checkouts,
                       const RunnerSettings& settings) noexcept;
    bool isRunnerEligibleFor(const Request& request, const std::string& runner) const;
    std::optional<LocalExecutionDisk> selectDiskForRunner(const ActiveRequest& entry, const std::string& runner,
                                                          const ActiveRunsByRunner& activeRuns) const;
    bool anyRunnerHasAllLocalDeps(const Request& request, const QueueItem& item,
                                  const std::vector<std::string>& allRunners) const;
    void handleWorkspacePrepFailure(Request& request, const std::string& runner, bool helping,
                                    const std::string& error, const std::set<std::string>& usable);
    static std::shared_ptr<Workspace> createWorkspaceOn(
        std::uint64_t requestId, const std::string& runner, const LocalExecutionDisk& disk,
        const RunnerSettings& settings, const std::vector<ExecutionCheckout>& checkouts,
        const DirtyOverlays& dirtyOverlays, bool adHocOrDirty, const std::string& cacheName,
        const std::filesystem::path& stateDir, const std::string& vmOverlaysDir, const std::string& ownerTag,
        double* pushMs = nullptr, double* prepareMs = nullptr);
    std::shared_ptr<Workspace> workspaceOn(ActiveRequest& entry, const std::string& runner,
                                           const LocalExecutionDisk& disk);
    void launchWorkspacePrepAsync(const Request& request, const std::string& runner,
                                  const LocalExecutionDisk& disk, bool helping);
    void plan();
    void recordExtraBuild(const Request& request, std::string_view event, const std::string& job,
                          const std::string& machine, bool onLuck, std::optional<double> waiting,
                          std::optional<double> worth, std::optional<double> duration);
    void dropUnneededExtraBuilds();
    void queueRequiredExtraBuilds(const ActiveRunsByRunner& activeRuns);
    bool queueExtraBuild(const ActiveRunsByRunner& activeRuns,
                         std::map<std::string, std::optional<BackfillReservation>>& reservations,
                         const std::set<std::string>& homeWaitingForResources,
                         const std::set<std::string>& skippedMachines = {});
    std::optional<QueueItem> extraBuildFor(Request& request, const std::string& machine, const JobKey& key);
    void start(const std::shared_ptr<Request>& request, Decision decision, std::size_t queued);
    void stopRuns(const std::function<bool(const RunningJob&)>& matches = {}) noexcept;
    nlohmann::json handleAdminFlakeSignOff(const nlohmann::json& message, bool oneRunOnly);
    nlohmann::json handleAdminAcceptRepository(const nlohmann::json& message);
    nlohmann::json handleReadOnlyProofQuery(const std::string& name, const nlohmann::json& message) const;
    nlohmann::json handlePlanQuery(const nlohmann::json& message) const;
    nlohmann::json handleFlakePlanQuery(const nlohmann::json& message) const;
};

// Client connections in progress, so that the service can let them finish their answers before it ends.
class Connections
{
public:
    bool add(int fd);
    void remove(int fd);
    bool isForceClosing() const noexcept;
    void closeAll();

private:
    mutable std::mutex mutex;
    std::condition_variable idle;
    std::set<int> fds;
    bool closing = false;
    bool forceClose = false;
};

// The program on the other end of a connection: its process number and a pidfd that fences its identity, -1 when the
// kernel offers none (SO_PEERPIDFD needs Linux 6.5).
struct PeerProcess
{
    pid_t pid = -1;
    int pidfd = -1;
};

struct ProcessRelation
{
    pid_t parent = 0;
    std::size_t namespaceDepth = 0;
};

struct ProcessView
{
    std::function<std::optional<ProcessRelation>(pid_t)> relation;
    std::function<int(pid_t)> hold;
    std::function<void(int)> release;
    std::function<bool(int)> stillRuns;
    std::function<bool(pid_t)> sameUserNamespace;
    std::function<std::optional<std::string>(pid_t)> environment;
};

const ProcessView& defaultProcessView();
// Who is asking on a connection: `std::nullopt` for a host program outside every sandbox, otherwise the identity
// read from the starting environment of the sandbox's outer process (or `requestKind = "unconfirmed"` when the
// caller or its outer process cannot be confirmed or carries neither a chat nor a request kind).
std::optional<RequestIdentityFields> callerIdentityFor(const PeerProcess& caller,
                                                       const ProcessView& view = defaultProcessView());
// Judges the folder a request names to write into (`export_dir` of `submit` and `run`, `dest` of `fetch-artifacts`) in
// the asking program's own view, on the connection's thread while the program waits for the reply. Throws the
// refusal; answers nothing for a request that names no such folder. A new request field naming a folder SDScheduler
// writes into must be judged here. A sandbox that holds the socket shows its export and fetch folders writable, at the
// same path as outside, lays no read-only or other mount over `target/` or `.artifacts/` below them, and an export
// folder must exist when the request is sent.
std::optional<CallerFolder> callerCheckFor(const nlohmann::json& message, const PeerProcess& caller);
// Serves one connection and closes it, and the caller's pidfd.
void serveConnection(int fd, Service& service, Connections& connections, bool isAdmin = false,
                     PeerProcess caller = {});

class Acceptor
{
public:
    Acceptor(int listening, Service& service, Connections& connections, bool isAdmin = false,
             std::function<void(int)> onRefusalForTest = {});
    ~Acceptor();

    Acceptor(const Acceptor&) = delete;
    Acceptor& operator=(const Acceptor&) = delete;

private:
    int listening;
    bool isAdmin = false;
    std::function<void(int)> onRefusalForTest;
    FileDescriptor stopping;
    std::thread thread;

    void accept(Service& service, Connections& connections);
};

// Limits glibc's per-thread arena pool unless MALLOC_ARENA_MAX is explicitly set in the environment.
bool configureServiceAllocator(const char* arenaMaxEnv) noexcept;
bool configureServiceAllocator() noexcept;
void trimProcessHeap() noexcept;

int runService(const Config& config, const CliOptions& cliOptions = {});
std::optional<nlohmann::json> ask(const Config& config, const nlohmann::json& message,
                                  const std::function<void(const nlohmann::json&)>& progress = {});
std::string notRunningMessage(const Config& config);
