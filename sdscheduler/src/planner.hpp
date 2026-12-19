#pragma once

#include "src/common.hpp"
#include "src/host.hpp"
#include "src/selection.hpp"
#include "src/storage.hpp"

#include <chrono>
#include <condition_variable>
#include <cstddef>
#include <deque>
#include <exception>
#include <filesystem>
#include <istream>
#include <map>
#include <memory>
#include <mutex>
#include <optional>
#include <set>
#include <string>
#include <string_view>
#include <thread>
#include <unordered_map>
#include <utility>
#include <vector>

class Runner
{
private:
    std::string addr;
    std::vector<std::string> disks;
    float targetCpuPercentage = 0.f;
    std::vector<Run> currentRuns;
    std::shared_ptr<const RunnerCapabilities> capabilities = std::make_shared<RunnerCapabilities>();

public:
    void init(const char* addr, const std::vector<std::string>& disks, float targetCpuPercentage,
              std::vector<Run> activeRuns = {});

    const std::string& getAddress() const noexcept { return addr; }
    const std::vector<std::string>& getDisks() const noexcept { return disks; }
    float getTargetCpuPercentage() const noexcept { return targetCpuPercentage; }
    void setTargetCpuPercentage(float value);
    void setDisks(std::vector<std::string> newDisks) { disks = std::move(newDisks); }
    bool hasActiveRuns() const noexcept { return !currentRuns.empty(); }
    const RunnerCapabilities& getCapabilities() const noexcept { return *capabilities; }
    std::shared_ptr<const RunnerCapabilities> getCapabilitiesPtr() const noexcept { return capabilities; }
    void setCapabilities(RunnerCapabilities value)
    {
        capabilities = std::make_shared<const RunnerCapabilities>(std::move(value));
    }

    static AvailableResources parseResourceProbeOutput(std::istream& output, const std::vector<std::string>& disks);
    AvailableResources getAvailableRawResources(const std::string& cpuCgroup = {}) const;
    AvailableResources getAvailableRawResources(const std::string& cpuCgroup,
                                                const std::vector<std::string>& probeDisks) const;
    RunnerBudget getAvailableResources(const AvailableResources& raw, Clock::time_point plannedAt,
                                       const std::vector<Run>& additionalRuns = {}) const;
};

Clock::time_point nextSampleTime(Clock::time_point start, Clock::time_point sampledAt,
                                 Clock::duration interval) noexcept;
bool isSampleFresh(Clock::time_point now, Clock::time_point sampledAt, Clock::duration elapsed,
                   Clock::duration interval) noexcept;

struct ResourceSample
{
    AvailableResources resources;
    Clock::time_point sampledAt;
    Clock::duration elapsed;
    std::exception_ptr error;

    const AvailableResources& getResources() const
    {
        if (error) {
            std::rethrow_exception(error);
        }
        return resources;
    }
};

struct ExecutionWakeup
{
    std::mutex mutex;
    std::condition_variable changed;
};

class RunnerSampler
{
private:
    static constexpr auto interval = std::chrono::seconds(1);
    Runner runner;
    mutable std::mutex mutex;
    std::condition_variable changed;
    std::optional<ResourceSample> latestSample;
    std::string cpuCgroup;
    std::weak_ptr<ExecutionWakeup> executionWakeup;
    bool stopping = false;
    bool manualMode = false;
    std::thread worker;

    void sampleLoop();

public:
    explicit RunnerSampler(Runner runner);
    // Deterministic constructor for tests: supplies a manual sample without spawning a polling thread.
    RunnerSampler(Runner runner, std::optional<ResourceSample> manualSample);
    ~RunnerSampler();

    RunnerSampler(const RunnerSampler&) = delete;
    RunnerSampler& operator=(const RunnerSampler&) = delete;

    const Runner& getRunner() const noexcept { return runner; }
    Runner& mutableRunner() noexcept { return runner; }
    RunnerCapabilities getCapabilities() const;
    std::shared_ptr<const RunnerCapabilities> getCapabilitiesPtr() const;
    void setCapabilities(RunnerCapabilities value);
    bool isManual() const noexcept { return manualMode; }
    void monitorCpuCgroup(const std::string& path, const std::shared_ptr<ExecutionWakeup>& wakeup);
    void updateTargetCpuPercentage(float value);
    void updateDisks(std::vector<std::string> newDisks);
    void setSample(std::optional<ResourceSample> sample);
    ResourceSample waitForFirstSample();
    std::optional<ResourceSample> getFreshSample() const;
    std::exception_ptr latestError() const;
};

struct CpuWait
{
    std::shared_ptr<const RunnerSampler> sampler;
    Clock::time_point sampledAt{};
    double minimumCpu = 0;
    bool wakeOnAnyFreshSample = false;
    double minimumSustainedCpu = 0;

    void merge(const CpuWait& other)
    {
        if (!other.sampler) {
            return;
        }
        if (!sampler) {
            *this = other;
            return;
        }
        if (other.wakeOnAnyFreshSample) {
            sampler = other.sampler;
            sampledAt = other.sampledAt;
            wakeOnAnyFreshSample = true;
            return;
        }
        if (wakeOnAnyFreshSample) {
            return;
        }
        if (other.minimumCpu < minimumCpu) {
            sampler = other.sampler;
            sampledAt = other.sampledAt;
            minimumCpu = other.minimumCpu;
        }
        if (other.minimumSustainedCpu > 0.0 &&
            (minimumSustainedCpu <= 0.0 || other.minimumSustainedCpu < minimumSustainedCpu)) {
            sampler = other.sampler;
            sampledAt = other.sampledAt;
            minimumSustainedCpu = other.minimumSustainedCpu;
        }
    }

    bool canStart(const std::vector<Run>& active, Clock::time_point now = Clock::now());
};

using SampledRunners = std::vector<std::unique_ptr<RunnerSampler>>;

struct BackfillReservation
{
    Clock::time_point start;
    double spareCpu;
    std::int64_t spareRam;
    std::int64_t sparePeak;
    std::string filesystem;
    std::int64_t diskBytes;
};

std::map<std::string, DiskBudget>::const_iterator chooseDisk(const RunnerBudget& budget, std::int64_t bytes,
                                                             const std::optional<BackfillReservation>& reservation);
std::optional<BackfillReservation> earliestStart(RunnerBudget& budget, const RunEstimate& estimate,
                                                 const std::string& filesystem);
// Must not prune these Proven keys while unproven dependents remain queued, or dependents deadlock
// waiting for outputs.
JobKeys requiredKeysForUnprovenDependents(const std::deque<QueueItem>& queue, const Proofs& proofs);

class Scheduler
{
private:
    using RunEstimates = std::unordered_map<std::string, std::optional<RunEstimate>>;

    TestCases testCases;
    std::map<std::string, RunEstimates> estimatesByRunner;
    // Guarded by runnersMutex against concurrent RunSampler threads and Service loop edits.
    mutable std::mutex runnersMutex;
    std::vector<std::shared_ptr<RunnerSampler>> runners;
    Proofs proofs;
    std::filesystem::path historyPath;
    std::shared_ptr<HistoryStore> historyStore = std::make_shared<HistoryStore>();
    std::string latestHostRequirementsHash;
    std::map<std::string, std::string> hostRequirementsByHash;
    std::deque<std::string> hostRequirementsOrder;
    // Per-requirementsHash in-memory host profile matches keyed by (requirementsHash -> runnerAddr -> match).
    std::map<std::string, std::map<std::string, HostProfileMatch>> hostProfilesByHash;

    std::vector<std::shared_ptr<RunnerSampler>> snapshotRunners() const;
    std::shared_ptr<RunnerSampler> findRunner(const std::string& address) const;
    const std::map<std::string, HostProfileMatch>* profilesForHash(std::string_view hostRequirementsHash) const;
    void moveFieldsFrom(Scheduler&& other) noexcept;
    void eraseRunnerHostProfiles(const std::string& address);
    void matchHostRequirementsFor(const std::string& digest, const std::string& requirementsJson,
                                  bool alwaysUpdateProfile);
    void estimate(const std::string& id, const TestCase& job);

public:
    Scheduler() = default;
    Scheduler(Scheduler&& other) noexcept;
    Scheduler& operator=(Scheduler&& other) noexcept;
    Scheduler(const Scheduler&) = delete;
    Scheduler& operator=(const Scheduler&) = delete;

    void init(const std::filesystem::path& historyPath, Proofs proofs, SampledRunners runners);
    std::size_t addTestCases(const TestCases& jobs);
    void recordRun(const std::string& jobId, const std::string& runner, const TestRun& run);
    std::uint64_t historyRevision() const noexcept { return historyStore ? historyStore->revision() : 0; }
    const std::shared_ptr<HistoryStore>& history() const noexcept { return historyStore; }

    const TestCases& getTestCases() const noexcept { return testCases; }
    const Proofs& getProofs() const noexcept { return proofs; }
    std::size_t getProofCount() const noexcept { return proofs.size(); }
    void recordProof(const std::string& path, const JobKey& key);

    void prioritizeQueue(std::deque<QueueItem>& queue) const;
    std::optional<double> expectedDuration(const std::string& id, const std::string& address) const;
    std::optional<RunEstimate> expectedEstimate(const std::string& id, const std::string& address) const;
    std::optional<RunEstimate> expectedAdHocEstimate(const TestCase& tc, const std::string& address) const;
    std::vector<std::string> runnerAddresses() const;
    std::optional<LocalExecutionDisk> selectExecutionDisk(const std::string& address,
                                                          const std::vector<Run>& activeRuns = {},
                                                          std::int64_t requiredCapacityBytes = 0) const;
    double cpuLimit(const std::string& address) const;
    std::optional<AvailableResources> resources(const std::string& address) const;
    std::exception_ptr latestSampleError(const std::string& address) const;
    std::optional<RunnerCapabilities> capabilities(const std::string& address) const;
    std::shared_ptr<const RunnerCapabilities> capabilitiesPtr(const std::string& address) const;
    bool hasRunner(const std::string& address) const;
    void addOrUpdateRunner(std::unique_ptr<RunnerSampler> sampler);
    bool removeRunner(const std::string& address);
    // Detaches a runner from the scheduler without joining its sampler worker thread on the caller thread.
    std::shared_ptr<RunnerSampler> detachRunner(const std::string& address);
    bool updateRunnerTargetCpu(const std::string& address, float targetCpuPercentage);
    bool updateRunnerDisks(const std::string& address, std::vector<std::string> newDisks);
    void updateRunnerCapabilities(const std::string& address, RunnerCapabilities caps);
    std::string applyHostRequirements(const std::string& requirementsJson);
    void reapplyHostRequirements();
    std::string runnerEligibilityBlocker(const Runner& runner, const TestCase& testCase,
                                         std::string_view hostRequirementsHash = {}) const;
    std::string runnerEligibilityBlocker(const std::string& address, const TestCase& testCase,
                                         std::string_view hostRequirementsHash = {}) const;
    std::string runnerCapacityBlocker(const std::string& address, const std::string& testCaseId,
                                      const std::optional<LocalExecutionDisk>& pinnedDisk = std::nullopt) const;
    std::optional<std::int64_t> expectedDiskPeak(const std::string& id, const std::string& address) const;
    std::string localPlacementBlocker(const QueueItem& item, const LocalExecutionDisk& disk,
                                      std::string_view hostRequirementsHash = {}) const;
    std::string placementBlocker(const QueueItem& item, const std::set<std::string>& usableRunners,
                                 const std::set<std::string>& excludedRunners = {},
                                 const TestCases* requestTestCases = nullptr,
                                 const std::map<std::string, LocalExecutionDisk>* pinnedDisks = nullptr,
                                 bool allowProofBypass = true,
                                 std::string_view hostRequirementsHash = {}) const;
    void monitorCpuCgroup(const std::string& address, const std::string& path,
                          const std::shared_ptr<ExecutionWakeup>& wakeup) const;

    // Shared reservation across calls in one pass prevents small jobs in one queue from starving a
    // large job in another.
    std::vector<Decision> determineLaunchTargets(std::deque<QueueItem>& queue,
                                                 const CompletedJobsByRunner& completed = {},
                                                 const ActiveRunsByRunner& active = {},
                                                 std::string_view filesystem = {},
                                                 std::string_view runnerAddress = {},
                                                 CpuWait* cpuWait = nullptr,
                                                 std::optional<BackfillReservation>* reservation = nullptr,
                                                 std::size_t maxStarts = 0,
                                                 bool* waitingForResources = nullptr,
                                                 std::optional<Clock::time_point> lastFinished = std::nullopt,
                                                 std::optional<Clock::time_point> now = std::nullopt,
                                                 std::uint64_t requestId = 0,
                                                 const TestCases* requestTestCases = nullptr,
                                                 const std::set<std::string>* acceptingRunners = nullptr,
                                                 std::string_view hostRequirementsHash = {},
                                                 const std::set<JobKey>* inFlightProofKeys = nullptr,
                                                 bool allowNewReservation = true) const;
};

// Rules blocking a job regardless of capacity (only_on, build_group, proof/in-flight reuse,
// capability, dependency), applied before room checks.
// Sharing one copy between planner and activation guarantees activation never counts a machine as
// used that the planner leaves empty.
class StartRules
{
public:
    // Refers to `queue`, `completed` and `requestTestCases`; they must outlive it and keep their items in place.
    StartRules(const Scheduler& scheduler, const std::deque<QueueItem>& queue, const CompletedJobsByRunner& completed,
               const TestCases* requestTestCases = nullptr, const std::set<std::string>* acceptingRunners = nullptr,
               std::string_view hostRequirementsHash = {});

    const TestCase* testCase(const std::string& jobId) const;
    // The machine `item`'s build group runs on, when that is not `runner` and the planner keeps it there.
    std::optional<std::string> buildGroupElsewhere(const QueueItem& item, const std::string& runner) const;
    bool provenByProof(const QueueItem& item) const;
    bool waitsForRunningProof(const QueueItem& item, const std::set<JobKey>& inFlightProofKeys) const;
    // The first dependency of `item` that `runner` does not have yet, or null. One that only orders occurrences is
    // none while the item may start early.
    const QueueDependency* missingDependency(const QueueItem& item, const std::string& runner) const;
    // Whether starting `item` now would start it before an occurrence it only follows has passed.
    bool startsEarly(const QueueItem& item) const;
    // Whether none of these rules refuses `item` on `runner`. Room on the machine and the Cargo target lock of
    // the request's own running jobs are left to the planner's pass: both pass with time, and the second needs
    // the request's own jobs already running there.
    bool mayStart(const QueueItem& item, const std::string& runner,
                  const std::set<JobKey>* inFlightProofKeys = nullptr) const;

private:
    bool groupRunnerCanRun(const std::string& groupRunner, const QueueItem& item) const;

    const Scheduler& scheduler;
    const CompletedJobsByRunner& completed;
    const TestCases* requestTestCases;
    const std::set<std::string>* acceptingRunners;
    std::string hostRequirementsHash;
    std::unordered_map<JobKey, const QueueItem*, JobKeyHash> queuedByKey;
    JobKeys requiredForDependents;
};

struct InitialRunnerFailure
{
    SshFailureKind failureKind = SshFailureKind::Other;
    std::string message;
    std::string loginUrl;
};

struct TryRunnersResult
{
    SampledRunners runners;
    std::map<std::string, RunnerSettings> resolved;
    std::map<std::string, InitialRunnerFailure> failures;
};

std::pair<RunnerSettings, std::unique_ptr<RunnerSampler>> probeRemoteServer(const RunnerSettings& server);
TryRunnersResult tryRunners(const Config& config);
Scheduler tryScheduler(SampledRunners runners, Proofs proofs, const std::filesystem::path& historyPath);
void loadRequestJobs(Scheduler& scheduler, const Request& request);
