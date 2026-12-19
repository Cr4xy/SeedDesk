#include "tests/sim_fuzzer.hpp"

#include "src/common.hpp"
#include "src/config.hpp"
#include "src/host.hpp"
#include "src/planner.hpp"
#include "src/selection.hpp"
#include "src/service.hpp"
#include "src/storage.hpp"

#include <algorithm>
#include <array>
#include <atomic>
#include <chrono>
#include <cmath>
#include <cstdint>
#include <filesystem>
#include <fstream>
#include <functional>
#include <iostream>
#include <map>
#include <memory>
#include <numeric>
#include <optional>
#include <queue>
#include <random>
#include <set>
#include <sstream>
#include <stdexcept>
#include <string>
#include <thread>
#include <unistd.h>
#include <unordered_map>
#include <unordered_set>
#include <vector>

namespace {

std::atomic<std::uint64_t> simTempCounter{0};

struct SimTempDir
{
    std::filesystem::path path;

    explicit SimTempDir(const std::string& prefix)
    {
        const auto id = simTempCounter.fetch_add(1, std::memory_order_relaxed);
        path = std::filesystem::temp_directory_path() /
            ("sds-sim-" + prefix + "-" + std::to_string(getpid()) + "-" + std::to_string(id));
        std::filesystem::remove_all(path);
        std::filesystem::create_directories(path);
    }

    ~SimTempDir()
    {
        std::error_code ec;
        std::filesystem::remove_all(path, ec);
    }
};

void simFail(std::uint64_t seed, const std::string& message)
{
    throw std::runtime_error("[sim seed=" + std::to_string(seed) + "] " + message +
                             " (reproduce with: SDScheduler-tests --sim-seed " + std::to_string(seed) + ")");
}

JobKey simJobKey(std::uint64_t seed, std::uint64_t requestIdx, std::uint64_t jobIdx)
{
    return {seed ^ 0x9e3779b97f4a7c15ULL, requestIdx + 1, jobIdx + 1, (requestIdx << 16) ^ jobIdx};
}

// Raise memory ceiling above simulated job sizes so runs still record demand estimates.
void holdEveryModelledRun(Config& config, Scheduler& scheduler)
{
    config.jobMemoryLimitBytes = 1'048'576 * mib;
    scheduler.history()->setDefaultJobMemoryLimit(config.jobMemoryLimitBytes);
}

struct SimRunnerSpec
{
    std::string address;
    int cpus = 8;
    float targetPct = 100.0f;
    std::int64_t ramBytes = 32'768 * mib;
    std::int64_t diskBytes = 100'000 * mib;
    std::int64_t diskTotalBytes = 0; // 0 => diskBytes * 2
    std::string diskPath;
    std::string fs;
    struct ExtraDisk
    {
        std::string path;
        std::string fs;
        std::int64_t freeBytes = 0;
        std::int64_t totalBytes = 0;
    };
    std::vector<ExtraDisk> extraDisks{};
    bool vmAllowed = true;
    bool hasPkgAlpha = true;
    bool hasPkgBeta = true;
    bool initiallyOffline = false;
};

struct RunnerChaosState
{
    double foreignCpu = 0.0;
    std::int64_t foreignRam = 0;
    bool probeOutage = false;
    bool probeError = false;
    bool diskFull = false;
    int effectiveCpus = 0; // 0 => spec.cpus
};

struct StaleUsageEntry
{
    std::string runId;
    RunUsage usage;
    double expiresAt = 0.0;
};

std::vector<std::string> runnerDiskPaths(const SimRunnerSpec& spec)
{
    std::vector<std::string> disks{spec.diskPath};
    for (const auto& ed : spec.extraDisks) {
        disks.push_back(ed.path);
    }
    return disks;
}

AvailableResources buildSimResources(const SimRunnerSpec& spec, double freeCpu, int effCpus,
                                     std::int64_t availRam, bool diskFull = false)
{
    const std::int64_t diskFree = diskFull ? (1 * mib) : spec.diskBytes;
    AvailableResources res{};
    res.cpu = static_cast<float>(std::max(0.0, freeCpu));
    res.cpuCount = effCpus;
    res.ram = availRam;
    res.ramTotal = spec.ramBytes;
    res.swap = 4'096 * mib;
    res.disk[spec.diskPath] = {diskFree, spec.fs, spec.diskTotalBytes > 0 ? spec.diskTotalBytes : spec.diskBytes * 2};
    for (const auto& ed : spec.extraDisks) {
        res.disk[ed.path] = {diskFull ? (1 * mib) : ed.freeBytes, ed.fs, ed.totalBytes};
    }
    return res;
}

struct SimEvent
{
    double at = 0.0;
    std::uint64_t seq = 0;
    enum class Kind
    {
        SubmitRequest,
        FinishRun,
        ControlAction,
        RecoverRunner,
    } kind = Kind::FinishRun;

    std::size_t requestTemplateIdx = 0;
    std::string runId;
    std::string runner;
    bool forceLost = false;
    bool forceFail = false;
    bool forceStartFail = false;
    bool forceHostUnusable = false;

    bool operator>(const SimEvent& other) const noexcept
    {
        if (at != other.at) {
            return at > other.at;
        }
        return seq > other.seq;
    }
};

struct ActiveSimRun
{
    std::uint64_t startSeq = 0;
    std::uint64_t requestId = 0;
    std::string runner;
    std::string jobId;
    std::string occId;
    JobKey jobKey{};
    bool extra = false;
    bool exclusive = false;
    double startedAt = 0.0;
    double duration = 1.0;
    bool cancelled = false;
    bool finished = false;
};

struct PreparedReqMeta
{
    std::uint64_t serviceId = 0;
    bool stopOnFailure = false;
    bool stopSiblingsOnFailure = false;
    bool wasCancelled = false;
    bool hadStopAdmission = false;
    bool failedAny = false;
    std::set<std::string> failedBaseJobs;
    std::map<std::string, QueueItem> selectedByOcc;
    std::map<std::string, TestCase> testCases;
    std::map<std::string, JobKeys> completedByRunner;
    JobKeys completedAnywhere;
    JobKeys settledKeys;
    JobKeys forbiddenProofKeys;
    std::set<std::string> failedOccs;
    std::set<std::string> cancelledOccs;
    std::set<std::string> startedOccs;
};

// Computes build groups exactly like selection.cpp (union-find over LocalBuildOutput edges).
void assignBuildGroups(std::vector<QueueItem>& items)
{
    std::unordered_map<JobKey, std::size_t, JobKeyHash> pos;
    for (std::size_t i = 0; i < items.size(); ++i) {
        pos.emplace(items[i].jobKey, i);
    }
    std::vector<std::size_t> parent(items.size());
    std::iota(parent.begin(), parent.end(), std::size_t{0});
    const std::function<std::size_t(std::size_t)> root = [&](std::size_t idx) -> std::size_t {
        while (parent[idx] != idx) {
            parent[idx] = parent[parent[idx]];
            idx = parent[idx];
        }
        return idx;
    };
    std::vector<bool> needed(items.size(), false);
    for (std::size_t i = 0; i < items.size(); ++i) {
        for (const auto& dep : items[i].dependencies) {
            const auto it = pos.find(dep.jobKey);
            if (dep.requirement == DependencyRequirement::LocalBuildOutput && it != pos.end()) {
                needed[it->second] = true;
                parent[root(i)] = root(it->second);
            }
        }
    }
    for (std::size_t i = 0; i < items.size(); ++i) {
        items[i].buildGroup = needed[i] ? root(i) + 1 : 0;
    }
}

std::string simHostRequirementsJson()
{
    return R"({
        "schema": 3,
        "profiles": [
            {
                "id": "simos",
                "backend": "dpkg",
                "releases": [
                    {"id": "sim-linux", "matches": [{"id": "simos", "version_id": "1"}]}
                ],
                "test_environment": [],
                "packages": {
                    "need_alpha": {"name": "pkg-alpha"},
                    "need_beta": {"name": "pkg-beta"}
                }
            }
        ]
    })";
}

RunnerCapabilities makeSimCapabilities(const SimRunnerSpec& spec)
{
    RunnerCapabilities caps;
    caps.probed = true;
    caps.architecture = "x86_64";
    caps.osRelease = {{"ID", "simos"}, {"VERSION_ID", "1"}};
    caps.hostProfile = "sim-linux";
    caps.packageBackend = "dpkg";
    caps.kvmAvailable = spec.vmAllowed;
    caps.qemuAvailable = spec.vmAllowed;
    caps.vmJobsAllowed = spec.vmAllowed;
    if (!spec.vmAllowed) {
        caps.vmReason = "no /dev/kvm in simulation";
    }
    caps.installedPackages["pkg-base"] = "1.0.0-1ubuntu1";
    if (spec.hasPkgAlpha) {
        caps.installedPackages["pkg-alpha"] = "2.4.1-3build1";
    }
    if (spec.hasPkgBeta) {
        caps.installedPackages["pkg-beta"] = "5:3.1.0~rc1-2";
    }
    return caps;
}

struct SimJobModel
{
    double duration = 3.0;
    double cpu = 1.0;
    std::int64_t ramPeak = 256 * mib;
    std::int64_t ramAvg = 128 * mib;
    std::int64_t diskPeak = 64 * mib;
};

struct RequestTemplate
{
    std::shared_ptr<Request> request;
    nlohmann::json submitMsg;
    PreparedReqMeta meta;
};

void populateRequestItems(Request& req, std::vector<QueueItem>& items, PreparedReqMeta* meta = nullptr)
{
    for (auto& item : items) {
        const auto occ = item.effectiveId();
        req.jobs[occ] = RequestJob{};
        req.selected.emplace(occ, item);
        if (meta != nullptr) {
            meta->selectedByOcc.emplace(occ, item);
        }
        req.queue.push_back(std::move(item));
    }
}

struct SimCluster
{
    SimTempDir dir;
    std::filesystem::path stateDir;
    std::filesystem::path wsRoot;
    std::vector<SimRunnerSpec> runnerSpecs;
    Config config;
    std::map<std::string, RunnerSettings> runnerConfigs;
    std::map<std::string, std::unique_ptr<CpuSlice>> slices;
    std::map<std::string, RunnerControlState> initialControls;
    std::map<std::string, RunnerSampler*> samplerPtrs;
    std::set<std::string> offlineRunners;
    std::set<std::string> drainingRunners;
    Clock::time_point baseWallClock = Clock::now();
    double virtualTime = 0.0;
    Scheduler scheduler;
    std::shared_ptr<ExecutionWakeup> wakeup = std::make_shared<ExecutionWakeup>();
    std::unique_ptr<Service> service;
    bool simulatedHooksInstalled = false;
    std::map<std::uint64_t, PreparedReqMeta> metas;
    std::map<std::string, ActiveSimRun> liveRuns;
    std::map<std::string, std::string> simRemoteLogs;
    std::map<std::string, SimJobModel> modelByJob;
    TestCases catalog;
    std::function<void(const std::string&)> fail;

    SimCluster(const std::string& tempPrefix, std::function<void(const std::string&)> failFn)
        : dir(tempPrefix)
        , stateDir(dir.path / "state")
        , wsRoot(dir.path / "ws")
        , fail(std::move(failFn))
    {
        std::filesystem::create_directories(stateDir);
        std::filesystem::create_directories(wsRoot);
    }

    ~SimCluster()
    {
        if (service && simulatedHooksInstalled) {
            ServiceHooks simOnly;
            simOnly.simulated = true;
            service->setHooksForTest(std::move(simOnly));
        }
        service.reset();
    }

    SimCluster(const SimCluster&) = delete;
    SimCluster& operator=(const SimCluster&) = delete;

    Clock::time_point now() const
    {
        return baseWallClock +
            std::chrono::duration_cast<Clock::duration>(std::chrono::duration<double>(virtualTime));
    }

    const SimRunnerSpec& specByAddr(const std::string& addr) const
    {
        for (const auto& s : runnerSpecs) {
            if (s.address == addr) {
                return s;
            }
        }
        fail("unknown runner " + addr);
        return runnerSpecs.front();
    }

    std::unique_ptr<RunnerSampler> makeSampler(const SimRunnerSpec& spec, Clock::time_point sampleAt,
                                               RunnerSettings* outSettings = nullptr, bool setCaps = true) const
    {
        RunnerSettings rs;
        rs.address = spec.address;
        rs.disks = runnerDiskPaths(spec);
        rs.targetCpuPercentage = spec.targetPct;
        rs.enabled = true;
        if (outSettings != nullptr) {
            *outSettings = rs;
        }
        Runner runner;
        runner.init(spec.address.c_str(), rs.disks, spec.targetPct);
        if (setCaps) {
            runner.setCapabilities(makeSimCapabilities(spec));
        }
        auto res = buildSimResources(spec, static_cast<double>(spec.cpus), spec.cpus, spec.ramBytes);
        return std::make_unique<RunnerSampler>(
            std::move(runner), ResourceSample{res, sampleAt, std::chrono::milliseconds(10), nullptr});
    }

    void init(std::vector<SimRunnerSpec> specs, std::size_t maxActiveRequests, const std::string& socketName,
              const std::string& unitPrefix, Clock::duration initialSampleOffset = {},
              bool withHostRequirements = true)
    {
        runnerSpecs = std::move(specs);
        config.stateDir = stateDir;
        config.proofPath = stateDir / "proofs.txt";
        config.historyPath = stateDir / "history";
        config.extraBuildsPath = stateDir / "extra-builds.csv";
        config.socketPath = dir.path / socketName;
        config.maxActiveRequests = maxActiveRequests;
        config.local.address = "local";
        config.local.disks = runnerDiskPaths(runnerSpecs[0]);
        config.local.targetCpuPercentage = runnerSpecs[0].targetPct;
        std::filesystem::create_directories(config.historyPath);

        runnerConfigs["local"] = config.local;
        SampledRunners samplers;
        baseWallClock = Clock::now();
        for (const auto& spec : runnerSpecs) {
            RunnerSettings rs;
            rs.address = spec.address;
            rs.disks = runnerDiskPaths(spec);
            rs.targetCpuPercentage = spec.targetPct;
            rs.enabled = true;
            runnerConfigs[spec.address] = rs;
            if (spec.address != "local") {
                config.servers.push_back(rs);
            }
            if (spec.initiallyOffline) {
                offlineRunners.insert(spec.address);
                initialControls[spec.address] = {RunnerState::Offline, false, true, "simulated offline at start", {},
                                                 baseWallClock, baseWallClock + std::chrono::hours(1)};
                continue;
            }
            auto sampler = makeSampler(spec, baseWallClock + initialSampleOffset, nullptr, withHostRequirements);
            samplerPtrs[spec.address] = sampler.get();
            samplers.push_back(std::move(sampler));
            slices.emplace(spec.address, CpuSlice::makeManualForTest(spec.cpus * (spec.targetPct / 100.0)));
            initialControls[spec.address] = {RunnerState::Online, false, true, {}, {}, baseWallClock, {}};
        }

        scheduler.init(config.historyPath, {}, std::move(samplers));
        holdEveryModelledRun(config, scheduler);
        if (withHostRequirements) {
            scheduler.applyHostRequirements(simHostRequirementsJson());
        }
        service = std::make_unique<Service>(config, runnerConfigs, scheduler, slices, wakeup, std::nullopt,
                                            unitPrefix, std::move(initialControls), false);
    }

    void installHooks(ServiceHooks hooks)
    {
        service->setHooksForTest(std::move(hooks));
        simulatedHooksInstalled = true;
    }

    void registerJob(const std::string& id, const std::string& kind, SimJobModel model, bool seedHistory,
                     bool localOnly = false, std::string wsLock = {}, std::vector<std::string> needs = {})
    {
        TestCase tc;
        tc.id = id;
        tc.kind = kind;
        tc.command = "true";
        tc.description = id;
        tc.localOnly = localOnly;
        tc.workspaceLock = std::move(wsLock);
        tc.hostNeeds = std::move(needs);
        catalog[id] = tc;
        modelByJob[id] = model;
        scheduler.addTestCases({{id, tc}});
        if (seedHistory) {
            for (const auto& spec : runnerSpecs) {
                if (!spec.initiallyOffline) {
                    scheduler.recordRun(
                        id, spec.address,
                        TestRun{1, model.cpu, model.ramPeak, model.ramAvg, model.diskPeak, model.duration, 0});
                }
            }
        }
    }

    void refreshSamples(std::int64_t minAvailRam = 512 * mib,
                        Clock::duration sampleElapsed = std::chrono::milliseconds(10),
                        const std::map<std::string, RunnerChaosState>* chaosByRunner = nullptr,
                        std::map<std::string, std::vector<StaleUsageEntry>>* staleUsageByRunner = nullptr,
                        const std::function<double(const ActiveSimRun&, const SimJobModel&)>& cpuReporter = nullptr)
    {
        const auto sampleTime = now();
        for (const auto& spec : runnerSpecs) {
            if (offlineRunners.count(spec.address) != 0) {
                continue;
            }
            const auto it = samplerPtrs.find(spec.address);
            if (it == samplerPtrs.end()) {
                continue;
            }
            const RunnerChaosState defaultChaos{};
            const auto& cs = chaosByRunner != nullptr ? chaosByRunner->at(spec.address) : defaultChaos;
            if (cs.probeOutage) {
                if (cs.probeError) {
                    AvailableResources empty{};
                    it->second->setSample(ResourceSample{
                        empty, sampleTime, std::chrono::milliseconds(10),
                        std::make_exception_ptr(std::runtime_error("simulated transient probe error"))});
                } else {
                    it->second->setSample(std::nullopt);
                }
                continue;
            }
            const int effCpus = cs.effectiveCpus > 0 ? cs.effectiveCpus : spec.cpus;
            double usedCpu = cs.foreignCpu;
            std::int64_t usedRam = cs.foreignRam;
            std::map<std::string, RunUsage> counted;
            for (const auto& [rid, r] : liveRuns) {
                if (!r.finished && r.runner == spec.address) {
                    const auto dm = modelByJob.find(r.jobId);
                    const SimJobModel fallback{3.0, 1.0, 256 * mib, 128 * mib, 16 * mib};
                    const auto& m = dm != modelByJob.end() ? dm->second : fallback;
                    const double reportedCpu = cpuReporter ? cpuReporter(r, m) : m.cpu;
                    usedCpu += reportedCpu;
                    usedRam += m.ramAvg;
                    counted[rid] = {reportedCpu, m.ramAvg, 0, m.diskPeak};
                }
            }
            // Retain recently-finished run usage for one async probe tick to exercise exit-overlap filtering.
            if (staleUsageByRunner != nullptr) {
                auto& staleVec = (*staleUsageByRunner)[spec.address];
                staleVec.erase(std::remove_if(staleVec.begin(), staleVec.end(),
                                              [&](const StaleUsageEntry& e) { return virtualTime > e.expiresAt; }),
                               staleVec.end());
                for (const auto& e : staleVec) {
                    if (counted.count(e.runId) == 0) {
                        usedCpu += e.usage.cpu.value_or(0.0);
                        usedRam += e.usage.ram;
                        counted[e.runId] = e.usage;
                    }
                }
            }
            const std::int64_t availRam = std::max<std::int64_t>(minAvailRam, spec.ramBytes - usedRam);
            auto res = buildSimResources(spec, static_cast<double>(effCpus) - usedCpu, effCpus, availRam, cs.diskFull);
            res.countedUsage = std::move(counted);
            it->second->setSample(ResourceSample{res, sampleTime, sampleElapsed, nullptr});
        }
    }

    void validateStartInvariants(const Request& req, const Decision& dec, const TestCase& tc, PreparedReqMeta& meta,
                                 bool allowEarlyOrdersOccurrences)
    {
        if (offlineRunners.count(dec.runnerId) != 0 || drainingRunners.count(dec.runnerId) != 0) {
            fail("job " + dec.effectiveId() + " started on non-accepting runner " + dec.runnerId);
        }
        const auto& rspec = specByAddr(dec.runnerId);
        if (tc.kind == "vm" && !rspec.vmAllowed) {
            fail("VM job " + dec.effectiveId() + " started on non-VM runner " + dec.runnerId);
        }
        if (tc.localOnly && dec.runnerId != "local") {
            fail("localOnly job " + dec.effectiveId() + " started on remote runner " + dec.runnerId);
        }
        for (const auto& need : tc.hostNeeds) {
            if ((need == "need_alpha" && !rspec.hasPkgAlpha) || (need == "need_beta" && !rspec.hasPkgBeta)) {
                fail("job " + dec.effectiveId() + " started on runner " + dec.runnerId +
                     " lacking required host_need " + need);
            }
        }
        if (!dec.run.exclusive && !dec.run.estimate.isFallback()) {
            if (const auto dmIt = modelByJob.find(dec.run.jobId); dmIt != modelByJob.end()) {
                if (dmIt->second.ramPeak > rspec.ramBytes) {
                    fail("job " + dec.effectiveId() + " ramPeak=" + std::to_string(dmIt->second.ramPeak) +
                         " exceeds runner " + dec.runnerId + " RAM=" + std::to_string(rspec.ramBytes));
                }
            }
        }
        if (!dec.extra) {
            if (meta.hadStopAdmission) {
                fail("job " + dec.effectiveId() + " started after stop_admission=true on req #" +
                     std::to_string(req.id));
            }
            if (meta.stopOnFailure && meta.failedAny) {
                fail("job " + dec.effectiveId() + " started after failure despite stopOnFailure on req #" +
                     std::to_string(req.id));
            }
            if (meta.stopSiblingsOnFailure && meta.failedBaseJobs.count(dec.run.jobId) != 0) {
                fail("sibling " + dec.effectiveId() +
                     " started after sibling failure despite stopSiblingsOnFailure on req #" + std::to_string(req.id));
            }
        }

        // Dependency & LocalBuildOutput soundness at exact launch instant (including extra builds).
        const QueueItem* matchedSel = nullptr;
        if (!dec.extra) {
            meta.startedOccs.insert(dec.effectiveId());
            if (const auto selIt = meta.selectedByOcc.find(dec.effectiveId()); selIt != meta.selectedByOcc.end()) {
                matchedSel = &selIt->second;
            }
        } else {
            for (const auto& [occ, item] : meta.selectedByOcc) {
                static_cast<void>(occ);
                if (item.jobKey == dec.run.jobKey) {
                    matchedSel = &item;
                    break;
                }
            }
        }
        if (matchedSel != nullptr) {
            for (const auto& dep : matchedSel->dependencies) {
                if (dep.requirement == DependencyRequirement::LocalBuildOutput) {
                    if (meta.completedByRunner[dec.runnerId].count(dep.jobKey) == 0) {
                        fail(std::string(dec.extra ? "extra build " : "job ") + dec.effectiveId() + " started on " +
                             dec.runnerId + " before LocalBuildOutput dependency " + formatJobKey(dep.jobKey) +
                             " completed on that same runner");
                    }
                } else if (dep.requirement == DependencyRequirement::Success) {
                    if (allowEarlyOrdersOccurrences && dep.ordersOccurrences && dec.early && req.earlyStartFloor) {
                        continue;
                    }
                    if (meta.completedAnywhere.count(dep.jobKey) == 0 && meta.settledKeys.count(dep.jobKey) == 0) {
                        fail("job " + dec.effectiveId() + " started before Success dependency " +
                             formatJobKey(dep.jobKey) + " completed");
                    }
                }
            }
        }

        // Workspace-lock exclusivity and exclusive-run isolation.
        for (const auto& [otherId, other] : liveRuns) {
            static_cast<void>(otherId);
            if (other.finished || other.runner != dec.runnerId) {
                continue;
            }
            if (dec.run.exclusive || other.exclusive) {
                fail("exclusive overlap on " + dec.runnerId + ": " + dec.effectiveId() + " vs " + other.occId);
            }
            if (!dec.run.workspaceLock.empty() && other.requestId == req.id) {
                const auto otherTcIt = meta.testCases.find(other.jobId);
                if (otherTcIt != meta.testCases.end() && otherTcIt->second.workspaceLock == dec.run.workspaceLock) {
                    fail("workspaceLock collision on " + dec.runnerId + " req #" + std::to_string(req.id) +
                         " between " + other.occId + " and " + dec.effectiveId() + " on " + dec.run.workspaceLock);
                }
            }
        }
    }

    void recordStart(std::uint64_t startSeq, const Request& req, const Decision& dec, double dur)
    {
        ActiveSimRun ar;
        ar.startSeq = startSeq;
        ar.requestId = req.id;
        ar.runner = dec.runnerId;
        ar.jobId = dec.run.jobId;
        ar.occId = dec.effectiveId();
        ar.jobKey = dec.run.jobKey;
        ar.extra = dec.extra;
        ar.exclusive = dec.run.exclusive;
        ar.startedAt = virtualTime;
        ar.duration = dur;
        liveRuns[dec.run.id] = std::move(ar);
    }

    void handleRunnerTeardown(const std::string& runner)
    {
        samplerPtrs.erase(runner);
        drainingRunners.erase(runner);
        offlineRunners.insert(runner);
        // Simulate startup workspace sweep on torn-down/reconnecting remote runner: its local build outputs are gone.
        for (auto& [rid, meta] : metas) {
            static_cast<void>(rid);
            meta.completedByRunner.erase(runner);
        }
    }

    bool recoverRunner(const std::string& addr)
    {
        if (offlineRunners.erase(addr) == 0) {
            return false;
        }
        drainingRunners.erase(addr);
        const auto& spec = specByAddr(addr);
        RunnerSettings rs;
        auto sampler = makeSampler(spec, now(), &rs);
        samplerPtrs[spec.address] = sampler.get();
        service->addSimulatedRunnerForTest(
            spec.address, rs, std::move(sampler),
            CpuSlice::makeManualForTest(spec.cpus * (spec.targetPct / 100.0)));
        return true;
    }

    std::optional<std::string> fetchRemoteLog(const std::string& runner, const std::string& logPath) const
    {
        const auto it = simRemoteLogs.find(runner + ":" + logPath);
        return it == simRemoteLogs.end() ? std::nullopt : std::optional<std::string>(it->second);
    }

    void materializeFailureLog(const ActiveSimRun& ar, const std::string& bodyPrefix)
    {
        const auto st = service->commandForTest({{"command", "status"}, {"id", ar.requestId}});
        for (const auto& je : st.value("jobs", nlohmann::json::array())) {
            if (je.value("id", std::string{}) == ar.occId && je.contains("log")) {
                const auto logPath = je.at("log").get<std::string>();
                const std::string body = bodyPrefix + ar.occId + "\n";
                if (ar.runner == "local") {
                    std::filesystem::create_directories(std::filesystem::path(logPath).parent_path());
                    std::ofstream out(logPath);
                    out << body;
                } else {
                    simRemoteLogs[ar.runner + ":" + logPath] = body;
                }
                break;
            }
        }
    }

    void completeRunAndTrackFailure(const ActiveSimRun& ar, RunResult result)
    {
        const bool checkFailure =
            !ar.extra && !ar.cancelled && !result.lost && (!result.started || result.exitStatus != 0);
        service->completeRunForTest(std::move(result));
        if (checkFailure) {
            const auto stAfter = service->commandForTest({{"command", "status"}, {"id", ar.requestId}});
            for (const auto& je : stAfter.value("jobs", nlohmann::json::array())) {
                if (je.value("id", std::string{}) == ar.occId && je.value("state", std::string{}) == "failed") {
                    metas[ar.requestId].failedAny = true;
                    metas[ar.requestId].failedBaseJobs.insert(ar.jobId);
                    break;
                }
            }
        }
    }

    struct FinishSpec
    {
        bool forceLost = false;
        bool forceStartFail = false;
        bool forceHostUnusable = false;
        bool forceFail = false;
        std::string cancelMsg;
        std::string startFailMsg;
        std::string hostUnusableMsg;
        std::string failLogPrefix;
        std::string extraFailMsg;
        std::function<void(const ActiveSimRun&)> onFailMeta;
    };

    static std::function<std::shared_ptr<Workspace>(const Request&, const std::string&, const LocalExecutionDisk&)>
    makePrepareWorkspace(std::string prefix)
    {
        return [prefix = std::move(prefix)](const Request& req, const std::string& runner,
                                            const LocalExecutionDisk& disk) -> std::shared_ptr<Workspace> {
            const auto fakeRoot = std::filesystem::path(disk.path) / (prefix + std::to_string(req.id));
            std::filesystem::create_directories(fakeRoot / "logs");
            return Workspace::makeSimulatedForTest(runner, fakeRoot);
        };
    }

    std::vector<std::uint64_t> liveRequestIds() const
    {
        const auto snap = service->snapshotForTest();
        std::vector<std::uint64_t> ids;
        ids.reserve(snap.active.size() + snap.waiting.size());
        for (const auto& a : snap.active) {
            ids.push_back(a.id);
        }
        for (const auto& w : snap.waiting) {
            ids.push_back(w.id);
        }
        return ids;
    }

    void finishRun(ActiveSimRun& ar, const std::string& runId, const FinishSpec& spec, SimStats& stats,
                   std::mt19937_64& rng)
    {
        RunResult result;
        result.runId = runId;
        result.seconds = std::max(0.1, virtualTime - ar.startedAt);
        const auto dm = modelByJob.find(ar.jobId);
        const SimJobModel fallback{3.0, 1.0, 256 * mib, 128 * mib, 16 * mib};
        const auto& m = dm != modelByJob.end() ? dm->second : fallback;
        auto markFail = [&]() {
            if (!ar.extra) {
                metas[ar.requestId].failedOccs.insert(ar.occId);
            }
            if (spec.onFailMeta) {
                spec.onFailMeta(ar);
            }
            ++stats.runsFailed;
        };

        if (ar.cancelled) {
            result.started = true;
            result.exitStatus = 143;
            result.error = spec.cancelMsg;
            if (!ar.extra) {
                metas[ar.requestId].cancelledOccs.insert(ar.occId);
            }
        } else if (spec.forceLost) {
            result.lost = true;
            result.started = false;
            result.exitStatus = 255;
            result.error = "simulated SSH connection drop on " + ar.runner;
            result.failureKind = (rng() % 4 == 0) ? SshFailureKind::TailscaleNeedsLogin
                                                  : SshFailureKind::Unreachable;
            if (result.failureKind == SshFailureKind::TailscaleNeedsLogin) {
                result.loginUrl = "https://login.tailscale.com/sim";
            }
            ++stats.runsLost;
        } else if (spec.forceStartFail) {
            result.started = false;
            result.exitStatus = 1;
            result.error = spec.startFailMsg;
            markFail();
        } else if (spec.forceHostUnusable) {
            result.started = true;
            result.exitStatus = 78;
            result.error = spec.hostUnusableMsg;
            result.history = TestRun{1, m.cpu, m.ramPeak, m.ramAvg, m.diskPeak, result.seconds, 78};
            markFail();
        } else if (spec.forceFail) {
            result.started = true;
            result.exitStatus = 1;
            result.history = TestRun{1, m.cpu, m.ramPeak, m.ramAvg, m.diskPeak, result.seconds, 1};
            if (ar.extra && !spec.extraFailMsg.empty()) {
                result.error = spec.extraFailMsg;
            } else {
                materializeFailureLog(ar, spec.failLogPrefix);
            }
            markFail();
        } else {
            result.started = true;
            result.exitStatus = 0;
            result.history = TestRun{1, m.cpu, m.ramPeak, m.ramAvg, m.diskPeak, result.seconds, 0};
            metas[ar.requestId].completedByRunner[ar.runner].insert(ar.jobKey);
            metas[ar.requestId].completedAnywhere.insert(ar.jobKey);
            ++stats.runsPassed;
        }
        completeRunAndTrackFailure(ar, std::move(result));
    }

    void checkTickInvariants(const ServiceTestSnapshot& snap) const
    {
        // Straggler-tail work-conservation — never starve a waiting request when all active requests
        // have drained their queues and active.size() < 2 * maxActiveRequests.
        if (!snap.waiting.empty() && !snap.draining && !snap.cancelling) {
            const std::size_t activeWithQueued = static_cast<std::size_t>(std::count_if(
                snap.active.begin(), snap.active.end(), [](const auto& a) { return a.queued > 0; }));
            if (hasActivationSlot(snap.active.size(), activeWithQueued, config.maxActiveRequests)) {
                fail("straggler slot starvation: waiting=" + std::to_string(snap.waiting.size()) +
                     " active=" + std::to_string(snap.active.size()) +
                     " activeWithQueued=" + std::to_string(activeWithQueued) +
                     " maxActiveRequests=" + std::to_string(config.maxActiveRequests));
            }
        }

        // Re-check workspaceLock & exclusive invariants across all currently running jobs in Service.
        for (std::size_t i = 0; i < snap.running.size(); ++i) {
            const auto& a = snap.running[i];
            for (std::size_t j = i + 1; j < snap.running.size(); ++j) {
                const auto& b = snap.running[j];
                if (a.runner != b.runner) {
                    continue;
                }
                if (a.exclusive || b.exclusive) {
                    fail("exclusive run overlap on " + a.runner + ": " + a.occId + " vs " + b.occId);
                }
                if (!a.workspaceLock.empty() && a.requestId == b.requestId && a.workspaceLock == b.workspaceLock) {
                    fail("workspaceLock overlap on " + a.runner + " req #" + std::to_string(a.requestId) +
                         ": " + a.occId + " vs " + b.occId + " (" + a.workspaceLock + ")");
                }
            }
        }
    }

    void drainAndCheckNoDeadlock(const std::function<void()>& refreshFn)
    {
        for (int extra = 0; extra < 8; ++extra) {
            refreshFn();
            service->stepForTest();
        }
        const auto finalSnap = service->snapshotForTest();
        if (!finalSnap.active.empty() || !finalSnap.waiting.empty() || !finalSnap.running.empty()) {
            std::ostringstream oss;
            oss << "DEADLOCK / LEAKED WORK at end of simulation: active=" << finalSnap.active.size()
                << " waiting=" << finalSnap.waiting.size() << " running=" << finalSnap.running.size();
            for (const auto& a : finalSnap.active) {
                oss << " [active #" << a.id << " queued=" << a.queued << " running=" << a.running << "]";
                const auto st = service->commandForTest({{"command", "status"}, {"id", a.id}});
                for (const auto& je : st.value("jobs", nlohmann::json::array())) {
                    if (je.value("state", std::string{}) == "waiting") {
                        const auto ww = service->commandForTest({{"command", "why-waiting"}, {"job", je.at("id")}});
                        oss << " waiting_job=" << je.at("id").get<std::string>() << " why=" << ww.dump();
                        break;
                    }
                }
            }
            fail(oss.str());
        }
    }

    void verifyTerminalRequests(
        SimStats& stats, const Proofs* persistedProofs = nullptr,
        const std::function<void(std::uint64_t, const PreparedReqMeta&, const nlohmann::json&,
                                 const std::string&)>& extraReqCheck = nullptr)
    {
        for (const auto& [reqId, meta] : metas) {
            const auto st = service->commandForTest({{"command", "status"}, {"id", reqId}});
            if (st.contains("error")) {
                fail("status for finished req #" + std::to_string(reqId) + " returned error: " + st.dump());
            }
            const auto reqState = st.at("state").get<std::string>();
            if (reqState != "passed" && reqState != "failed" && reqState != "cancelled" && reqState != "replaced") {
                fail("req #" + std::to_string(reqId) + " ended in non-terminal state: " + reqState);
            }
            if (extraReqCheck) {
                extraReqCheck(reqId, meta, st, reqState);
            }
            std::size_t failedJobs = 0;
            std::size_t blockedJobs = 0;
            std::set<std::string> seenOccs;
            for (const auto& je : st.value("jobs", nlohmann::json::array())) {
                const auto occId = je.at("id").get<std::string>();
                seenOccs.insert(occId);
                const auto jstate = je.at("state").get<std::string>();
                if (jstate == "proven") {
                    ++stats.proofReuses;
                }
                if (jstate == "running" ||
                    (reqState != "cancelled" && reqState != "replaced" && jstate == "waiting")) {
                    fail("req #" + std::to_string(reqId) + " (" + reqState + ") has non-terminal job " + occId +
                         " in state " + jstate);
                }
                if (jstate == "failed") {
                    ++failedJobs;
                    if (meta.cancelledOccs.count(occId) == 0 && !meta.wasCancelled) {
                        const int exitCode = je.value("exit", -1);
                        const auto err = je.value("error", std::string{});
                        const auto tail = je.value("log_tail", std::string{});
                        if (exitCode == 0 && err.empty() && tail.empty()) {
                            fail("req #" + std::to_string(reqId) + " failed job " + occId +
                                 " has exit=0, empty error, and empty log_tail");
                        }
                        if (err.empty() && tail.empty()) {
                            fail("req #" + std::to_string(reqId) + " failed job " + occId +
                                 " delivered neither error nor log_tail");
                        }
                        const auto readRep = service->commandForTest(
                            {{"command", "read-log"}, {"id", reqId}, {"job", occId}});
                        if (readRep.contains("error") || readRep.value("text", std::string{}).empty()) {
                            fail("read-log for failed job " + occId + " of req #" + std::to_string(reqId) +
                                 " returned empty/error: " + readRep.dump());
                        }
                    }
                } else if (jstate == "blocked") {
                    ++blockedJobs;
                }
            }
            for (const auto& [occId, _item] : meta.selectedByOcc) {
                static_cast<void>(_item);
                if (seenOccs.count(occId) == 0) {
                    fail("req #" + std::to_string(reqId) + " final status omitted selected job " + occId);
                }
            }
            if (reqState == "passed" && (failedJobs > 0 || blockedJobs > 0)) {
                fail("req #" + std::to_string(reqId) + " marked passed despite failed=" +
                     std::to_string(failedJobs) + " blocked=" + std::to_string(blockedJobs));
            }
            if (persistedProofs != nullptr) {
                for (const auto& forbidden : meta.forbiddenProofKeys) {
                    if (persistedProofs->count(forbidden) != 0) {
                        fail("forbidden proof key " + formatJobKey(forbidden) + " from req #" +
                             std::to_string(reqId) + " leaked into proofs.txt!");
                    }
                }
            }
        }
    }
};

RequestTemplate generateRequestTemplate(std::mt19937_64& rng, std::uint64_t seed, std::size_t reqIdx,
                                        const std::vector<SimRunnerSpec>& runners,
                                        const std::string& worktreeRoot,
                                        std::map<std::string, SimJobModel>& jobDurationModel)
{
    auto req = std::make_shared<Request>();
    req->worktree = worktreeRoot + "/wt-" + std::to_string(reqIdx);
    req->base = "0000000000000000000000000000000000000000";
    req->submittedAt = std::chrono::system_clock::now();
    req->hostRequirementsJson = simHostRequirementsJson();

    const std::array<std::vector<std::int64_t>, 5> priorityTiers{
        std::vector<std::int64_t>{0, 100},
        std::vector<std::int64_t>{0, 50},
        std::vector<std::int64_t>{0, 0},
        std::vector<std::int64_t>{0, -50},
        std::vector<std::int64_t>{0, -200},
    };
    const std::array<const char*, 3> queues{"main", "chat-a", "chat-b"};

    auto prioParts = priorityTiers[rng() % priorityTiers.size()];
    prioParts.push_back(-static_cast<std::int64_t>(1 + (rng() % 20)));
    if (rng() % 3 == 0) {
        prioParts.push_back(-static_cast<std::int64_t>(1 + (rng() % 10)));
    }
    req->priority = PriorityKey(std::move(prioParts));
    req->queueName = (req->priority.at(1) < 0) ? "main" : queues[rng() % queues.size()];
    req->stopOnFailure = (rng() % 5 == 0);
    req->stopSiblingsOnFailure = (rng() % 4 == 0);

    const std::size_t numLeafBuilds = 1 + (rng() % 4);
    const bool hasAggregateBuild = (rng() % 3 != 0); // Multi-level build DAG like build-runtime.
    const std::size_t numTests = 3 + (rng() % 8);
    const std::size_t numClippy = (rng() % 3 == 0) ? (2 + (rng() % 4)) : 0;
    const bool useFlakePasses = (rng() % 4 == 0);

    int maxRunnerCpus = 4;
    std::int64_t minRunnerRam = runners.front().ramBytes;
    for (const auto& r : runners) {
        maxRunnerCpus = std::max(maxRunnerCpus, r.cpus);
        minRunnerRam = std::min(minRunnerRam, r.ramBytes);
    }

    std::vector<QueueItem> items;
    std::uint64_t jobSeq = 0;

    auto addTestCase = [&](const std::string& id, const std::string& kind, const std::string& lock,
                           bool localOnly, std::vector<std::string> hostNeeds, double expectedSec,
                           double expectedCpu, std::int64_t ramPeak = 256 * mib,
                           std::int64_t ramAvg = 128 * mib) {
        TestCase tc;
        tc.id = id;
        tc.kind = kind;
        tc.command = "true";
        tc.description = "simulated " + id;
        tc.localOnly = localOnly;
        tc.workspaceLock = lock;
        tc.hostNeeds = std::move(hostNeeds);
        req->testCases[id] = tc;
        jobDurationModel.emplace(id, SimJobModel{expectedSec, expectedCpu, ramPeak, ramAvg, 16 * mib});
    };

    std::vector<JobKey> leafKeys;
    for (std::size_t b = 0; b < numLeafBuilds; ++b) {
        const std::string id = "build-leaf-" + std::to_string(reqIdx) + "-" + std::to_string(b);
        std::vector<std::string> needs;
        if (rng() % 4 == 0) {
            needs.push_back("need_alpha");
        } else if (rng() % 6 == 0) {
            needs.push_back("need_beta");
        }
        const double dur = 2.0 + static_cast<double>(rng() % 8);
        const double cpu = 1.0 + static_cast<double>(rng() % 3);
        addTestCase(id, "build", "", false, std::move(needs), dur, cpu);
        const auto key = simJobKey(seed, reqIdx, jobSeq++);
        leafKeys.push_back(key);
        QueueItem item{id, key, false, false, {}};
        item.recordHistory = (rng() % 5 != 0); // Occasionally omit history to exercise exclusive runs.
        items.push_back(std::move(item));
    }

    std::optional<JobKey> aggKey;
    if (hasAggregateBuild) {
        const std::string id = "build-runtime-" + std::to_string(reqIdx);
        addTestCase(id, "build", "", false, {}, 3.0 + static_cast<double>(rng() % 5), 2.0);
        aggKey = simJobKey(seed, reqIdx, jobSeq++);
        std::vector<QueueDependency> deps;
        for (const auto& lk : leafKeys) {
            deps.push_back({lk, DependencyRequirement::LocalBuildOutput});
        }
        items.push_back(QueueItem{id, *aggKey, false, false, std::move(deps)});
    }

    // 3. Shared-lock clippy jobs (exercising Cargo --target-dir workspaceLock serialization).
    for (std::size_t c = 0; c < numClippy; ++c) {
        const std::string id = "clippy-pkg-" + std::to_string(reqIdx) + "-" + std::to_string(c);
        const double dur = 4.0 + static_cast<double>(rng() % 12);
        addTestCase(id, "check", "target/seeddesk-checked-tests/root-clippy", false, {}, dur, 2.0);
        const auto key = simJobKey(seed, reqIdx, jobSeq++);
        items.push_back(QueueItem{id, key, false, false, {}});
    }

    for (std::size_t t = 0; t < numTests; ++t) {
        const bool isVm = (aggKey.has_value() && (rng() % 4 == 0));
        const bool isLocalOnly = (!isVm && (rng() % 6 == 0));
        const bool isStraggler = (t == 0 && (rng() % 2 == 0));
        const std::string kind = isVm ? "vm" : (isLocalOnly ? "check" : "tests");
        const std::string id = (isVm ? "vm-case-" : isLocalOnly ? "osv-check-" : "tests-unit-") +
            std::to_string(reqIdx) + "-" + std::to_string(t);
        std::vector<std::string> needs;
        if (!isVm && !isLocalOnly && (rng() % 5 == 0)) {
            needs.push_back("need_alpha");
        }
        const double dur = isStraggler ? (60.0 + static_cast<double>(rng() % 80))
                                       : (isVm ? (15.0 + static_cast<double>(rng() % 25))
                                               : (2.0 + static_cast<double>(rng() % 10)));
        const bool isFullMachineCpu = (!isVm && !isLocalOnly && t == 1 && (rng() % 3 == 0));
        const bool isFullMachineRam = (!isVm && !isLocalOnly && !isFullMachineCpu && t == 2 && (rng() % 3 == 0));
        const double cpu = isFullMachineCpu ? static_cast<double>(maxRunnerCpus)
                                            : (isVm ? 2.0 : (1.0 + static_cast<double>(rng() % 3)));
        const std::int64_t ramPeak = isFullMachineRam ? (minRunnerRam * 85 / 100) : (256 * mib);
        const std::int64_t ramAvg = isFullMachineRam ? (minRunnerRam * 65 / 100) : (128 * mib);
        addTestCase(id, kind, "", isLocalOnly, std::move(needs), dur, cpu, ramPeak, ramAvg);

        std::vector<QueueDependency> baseDeps;
        if (isVm && aggKey.has_value()) {
            baseDeps.push_back({*aggKey, DependencyRequirement::LocalBuildOutput});
        } else if (!isLocalOnly && !leafKeys.empty() && (rng() % 3 != 0)) {
            baseDeps.push_back({leafKeys[rng() % leafKeys.size()], DependencyRequirement::LocalBuildOutput});
        }

        if (useFlakePasses && seed % 2 == 0) {
            req->earlyStartFloor = PriorityKey(std::vector<std::int64_t>{0, -49});
        }
        if (useFlakePasses && !isVm && !isLocalOnly && t < 3) {
            // 3-pass Flake Gate job_specs DAG: pass 2 & pass 3 wait on pass 1 via after_occurrences (Success), or
            // start beside it while nothing else is queued, where the request allows that.
            const auto key1 = simJobKey(seed, reqIdx, jobSeq++);
            QueueItem p1{id, key1, false, false, baseDeps};
            p1.occurrenceId = id + "#run-1";
            p1.passOrder = 1;
            p1.recordHistory = false;
            items.push_back(p1);
            for (std::size_t pass = 2; pass <= 3; ++pass) {
                auto deps = baseDeps;
                deps.push_back({key1, DependencyRequirement::Success, /*ordersOccurrences=*/true});
                QueueItem pn{id, simJobKey(seed, reqIdx, jobSeq++), false, false, std::move(deps)};
                pn.occurrenceId = id + "#run-" + std::to_string(pass);
                pn.passOrder = pass;
                pn.recordHistory = false;
                items.push_back(std::move(pn));
            }
        } else {
            QueueItem item{id, simJobKey(seed, reqIdx, jobSeq++), false, false, std::move(baseDeps)};
            item.recordHistory = (rng() % 6 != 0);
            items.push_back(std::move(item));
        }
    }

    assignBuildGroups(items);

    RequestTemplate tpl;
    tpl.meta.stopOnFailure = req->stopOnFailure;
    tpl.meta.stopSiblingsOnFailure = req->stopSiblingsOnFailure;
    tpl.meta.testCases = req->testCases;

    populateRequestItems(*req, items, &tpl.meta);

    nlohmann::json msg{
        {"command", "submit"},
        {"queue", req->queueName},
        {"priority", priorityKeyToJson(req->priority)},
        {"replaceable", false},
    };
    if (runners.size() > 1 && (rng() % 5 == 0)) {
        req->replaceKey = "sim-replace-" + std::to_string(reqIdx % 2);
    }

    tpl.request = std::move(req);
    tpl.submitMsg = std::move(msg);
    return tpl;
}

}

SimStats runSimulationSeed(std::uint64_t seed, bool verbose)
{
    static_cast<void>(verbose);
    std::mt19937_64 rng(seed);
    SimCluster cluster("seed-" + std::to_string(seed), [&](const std::string& msg) { simFail(seed, msg); });

    const std::size_t numRunners = 2 + (rng() % 3);
    std::vector<SimRunnerSpec> runnerSpecs;
    for (std::size_t r = 0; r < numRunners; ++r) {
        SimRunnerSpec spec;
        spec.address = (r == 0) ? "local" : ("remote-" + std::to_string(r));
        spec.cpus = static_cast<int>(4 + (rng() % 4) * 4);
        spec.targetPct = (r == 0) ? 80.0f : 100.0f;
        spec.ramBytes = static_cast<std::int64_t>(16 + (rng() % 3) * 16) * 1024 * mib;
        spec.diskBytes = 200'000 * mib;
        spec.diskPath = (cluster.wsRoot / spec.address).string();
        spec.fs = "simfs:" + std::to_string(r);
        std::filesystem::create_directories(spec.diskPath);
        spec.vmAllowed = (r == 0) ? (rng() % 5 != 0) : (rng() % 2 == 0);
        spec.hasPkgAlpha = (r == 0) ? (rng() % 3 != 0) : (rng() % 2 == 0);
        spec.hasPkgBeta = (r == 0) ? true : (rng() % 2 == 0);
        spec.initiallyOffline = (r > 0 && rng() % 5 == 0);
        runnerSpecs.push_back(std::move(spec));
    }

    const std::size_t maxActiveRequests = 1 + (rng() % 3);
    cluster.init(std::move(runnerSpecs), maxActiveRequests, "sim.sock", "sdssim", std::chrono::hours(2));
    auto& service = *cluster.service;

    const std::size_t numRequests = 3 + (rng() % 5);
    std::vector<RequestTemplate> templates;
    templates.reserve(numRequests);
    for (std::size_t i = 0; i < numRequests; ++i) {
        templates.push_back(
            generateRequestTemplate(rng, seed, i, cluster.runnerSpecs, cluster.wsRoot.string(), cluster.modelByJob));
    }

    // Systematic duration shift regime per seed: normal jitter, global overrun (2.5x-4.5x), global speedup (0.15x-0.35x), or bimodal.
    const int durationRegime = static_cast<int>(rng() % 10);

    // Seed initial history for ~80% of jobs (leaving ~20% history-less to stress exclusive-run isolation).
    TestCases allCases;
    for (const auto& tpl : templates) {
        for (const auto& [id, tc] : tpl.request->testCases) {
            allCases[id] = tc;
        }
    }
    cluster.scheduler.addTestCases(allCases);
    for (const auto& [id, tc] : allCases) {
        static_cast<void>(tc);
        if (rng() % 5 == 0) {
            continue;
        }
        const auto& model = cluster.modelByJob.at(id);
        for (const auto& spec : cluster.runnerSpecs) {
            if (!spec.initiallyOffline) {
                cluster.scheduler.recordRun(
                    id, spec.address,
                    TestRun{1, model.cpu, model.ramPeak, model.ramAvg, 16 * mib, model.duration, 0});
            }
        }
    }

    SimStats stats;
    stats.seed = seed;
    std::uint64_t eventSeq = 1;
    std::priority_queue<SimEvent, std::vector<SimEvent>, std::greater<SimEvent>> events;

    ServiceHooks hooks;
    hooks.simulated = true;
    hooks.now = [&] { return cluster.now(); };
    hooks.prepareWorkspace = SimCluster::makePrepareWorkspace("sim-ws-");
    hooks.startRun = [&](const Request& req, const Decision& dec, const TestCase& tc) {
        ++stats.runsStarted;
        if (dec.extra) {
            ++stats.extraBuildsStarted;
        }
        auto metaIt = cluster.metas.find(req.id);
        if (metaIt == cluster.metas.end()) {
            simFail(seed, "startRun for unknown request #" + std::to_string(req.id));
        }
        cluster.validateStartInvariants(req, dec, tc, metaIt->second, /*allowEarlyOrdersOccurrences=*/true);

        const auto dm = cluster.modelByJob.find(dec.run.jobId);
        const double baseDur = dm != cluster.modelByJob.end() ? dm->second.duration : 3.0;
        double scale = 1.0;
        if (durationRegime <= 3) {
            scale = 0.5 + static_cast<double>(rng() % 100) / 100.0;
        } else if (durationRegime <= 5) {
            scale = 2.5 + static_cast<double>(rng() % 200) / 100.0; // Global overrun.
        } else if (durationRegime <= 7) {
            scale = 0.15 + static_cast<double>(rng() % 20) / 100.0; // Global speedup.
        } else {
            scale = (rng() % 2 == 0) ? 0.18 : 3.8; // Bimodal swings.
        }
        const double dur = std::max(0.2, baseDur * scale);
        cluster.recordStart(eventSeq++, req, dec, dur);

        SimEvent ev;
        ev.at = cluster.virtualTime + dur;
        ev.seq = eventSeq++;
        ev.kind = SimEvent::Kind::FinishRun;
        ev.runId = dec.run.id;
        ev.runner = dec.runnerId;
        const auto roll = rng() % 100;
        if (dec.runnerId != "local" && roll < 5) {
            ev.forceLost = true; // Simulate mid-job SSH disconnect.
        } else if (!dec.extra && roll >= 5 && roll < 13) {
            ev.forceFail = true;
        } else if (!dec.extra && roll >= 13 && roll < 16) {
            ev.forceStartFail = true;
        } else if (!dec.extra && roll >= 16 && roll < 18) {
            ev.forceHostUnusable = true; // Simulate exit 78
        }
        events.push(std::move(ev));
    };
    hooks.stopRun = [&](const std::string& runner, const std::string& runId) {
        auto it = cluster.liveRuns.find(runId);
        if (it == cluster.liveRuns.end() || it->second.finished || it->second.cancelled) {
            return;
        }
        it->second.cancelled = true;
        ++stats.runsStopped;
        SimEvent ev;
        ev.at = cluster.virtualTime + 0.05;
        ev.seq = eventSeq++;
        ev.kind = SimEvent::Kind::FinishRun;
        ev.runId = runId;
        ev.runner = runner;
        events.push(std::move(ev));
    };
    hooks.onRunnerTeardown = [&](const std::string& runner, RunnerState state) {
        cluster.handleRunnerTeardown(runner);
        if (state == RunnerState::Offline || state == RunnerState::NeedsLogin || state == RunnerState::Disabled) {
            SimEvent rec;
            rec.at = cluster.virtualTime + 15.0 + static_cast<double>(rng() % 25);
            rec.seq = eventSeq++;
            rec.kind = SimEvent::Kind::RecoverRunner;
            rec.runner = runner;
            events.push(std::move(rec));
        }
    };
    hooks.fetchRemoteLog = [&](const std::string& runner, const std::string& logPath) {
        return cluster.fetchRemoteLog(runner, logPath);
    };
    cluster.installHooks(std::move(hooks));

    for (std::size_t i = 0; i < templates.size(); ++i) {
        SimEvent ev;
        ev.at = static_cast<double>(i == 0 ? 0 : (rng() % 25));
        ev.seq = eventSeq++;
        ev.kind = SimEvent::Kind::SubmitRequest;
        ev.requestTemplateIdx = i;
        events.push(std::move(ev));
    }
    const std::size_t numControls = 2 + (rng() % 6);
    for (std::size_t c = 0; c < numControls; ++c) {
        SimEvent ev;
        ev.at = 1.0 + static_cast<double>(rng() % 40);
        ev.seq = eventSeq++;
        ev.kind = SimEvent::Kind::ControlAction;
        events.push(std::move(ev));
    }
    for (const auto& spec : cluster.runnerSpecs) {
        if (spec.initiallyOffline) {
            SimEvent rec;
            rec.at = 5.0 + static_cast<double>(rng() % 20);
            rec.seq = eventSeq++;
            rec.kind = SimEvent::Kind::RecoverRunner;
            rec.runner = spec.address;
            events.push(std::move(rec));
        }
    }

    constexpr std::size_t maxTicks = 50'000;
    while (!events.empty()) {
        if (++stats.ticks > maxTicks) {
            simFail(seed, "exceeded maxTicks (" + std::to_string(maxTicks) + ") — possible livelock");
        }
        const auto ev = events.top();
        events.pop();
        cluster.virtualTime = std::max(cluster.virtualTime, ev.at);
        cluster.refreshSamples();

        if (ev.kind == SimEvent::Kind::SubmitRequest) {
            auto& tpl = templates[ev.requestTemplateIdx];
            const auto reply = service.submitPreparedForTest(tpl.request, tpl.submitMsg);
            if (reply.contains("error")) {
                simFail(seed, "submitPreparedForTest failed: " + reply.dump());
            }
            const auto reqId = reply.at("id").get<std::uint64_t>();
            tpl.meta.serviceId = reqId;
            cluster.metas[reqId] = tpl.meta;
            ++stats.requestsSubmitted;
        } else if (ev.kind == SimEvent::Kind::FinishRun) {
            auto it = cluster.liveRuns.find(ev.runId);
            if (it == cluster.liveRuns.end() || it->second.finished) {
                continue;
            }
            auto& ar = it->second;
            ar.finished = true;
            SimCluster::FinishSpec fspec;
            fspec.forceLost = ev.forceLost;
            fspec.forceStartFail = ev.forceStartFail;
            fspec.forceHostUnusable = ev.forceHostUnusable;
            fspec.forceFail = ev.forceFail;
            fspec.cancelMsg = "stopped by simulation cancel/stop";
            fspec.startFailMsg = "simulated remote start failure before marker";
            fspec.hostUnusableMsg = "SeedDesk host unusable: simulated /dev/kvm missing";
            fspec.failLogPrefix = "simulated failure output for ";
            cluster.finishRun(ar, ev.runId, fspec, stats, rng);
            cluster.refreshSamples();
            service.stepForTest();
        } else if (ev.kind == SimEvent::Kind::RecoverRunner) {
            if (!cluster.recoverRunner(ev.runner)) {
                continue;
            }
            service.stepForTest();
        } else if (ev.kind == SimEvent::Kind::ControlAction) {
            const auto liveReqIds = cluster.liveRequestIds();
            if (liveReqIds.empty()) {
                continue;
            }
            ++stats.controlActions;
            const auto targetId = liveReqIds[rng() % liveReqIds.size()];
            const auto action = rng() % 5;
            if (action == 0) {
                const auto r = service.commandForTest({{"command", "prioritize"}, {"top", targetId}});
                if (r.contains("error")) {
                    simFail(seed, "prioritize top failed unexpectedly: " + r.dump());
                }
            } else if (action == 1) {
                const std::array<std::int64_t, 4> tiers{100, 50, 0, -200};
                const auto r = service.commandForTest(
                    {{"command", "prioritize"},
                     {"updates", nlohmann::json::array({{{"id", targetId},
                                                         {"priority", nlohmann::json::array(
                                                                          {0, tiers[rng() % tiers.size()],
                                                                           -static_cast<std::int64_t>(1 + (rng() % 50))})}}})}});
                if (r.contains("error")) {
                    simFail(seed, "batch prioritize failed unexpectedly: " + r.dump());
                }
            } else if (action == 2) {
                const bool killRunning = (rng() % 2 == 0);
                const auto r = service.commandForTest({{"command", "stop-jobs"},
                                                       {"id", targetId},
                                                       {"stop_admission", true},
                                                       {"kill_running", killRunning}});
                if (r.contains("error")) {
                    simFail(seed, "stop-jobs failed unexpectedly: " + r.dump());
                }
                cluster.metas[targetId].hadStopAdmission = true;
            } else if (action == 3 && (rng() % 3 == 0)) {
                const auto r = service.commandForTest({{"command", "cancel"}, {"id", targetId}});
                if (r.contains("error")) {
                    simFail(seed, "cancel failed unexpectedly: " + r.dump());
                }
                cluster.metas[targetId].wasCancelled = true;
            } else if (cluster.runnerSpecs.size() > 1) {
                const auto& remote = cluster.runnerSpecs[1 + (rng() % (cluster.runnerSpecs.size() - 1))].address;
                if (cluster.offlineRunners.count(remote) == 0) {
                    static_cast<void>(service.commandForTest({{"command", "drain"}, {"runner", remote}}));
                    static_cast<void>(service.commandForTest({{"command", "resume"}, {"runner", remote}}));
                }
            }
        }

        cluster.refreshSamples();
        service.stepForTest();
        cluster.checkTickInvariants(service.snapshotForTest());
    }

    cluster.drainAndCheckNoDeadlock([&] { cluster.refreshSamples(); });
    cluster.verifyTerminalRequests(stats);

    const auto overall = service.commandForTest({{"command", "status"}});
    if (overall.contains("error") || !overall.at("active").empty() || !overall.at("waiting").empty()) {
        simFail(seed, "overall status not clean after simulation: " + overall.dump());
    }

    return stats;
}

SimStats runContinuousArrivalStarvationSeed(std::uint64_t seed, bool verbose)
{
    static_cast<void>(verbose);
    std::mt19937_64 rng(seed ^ 0xa5a5a5a55a5a5a5aULL);
    SimCluster cluster("starve-" + std::to_string(seed), [&](const std::string& msg) { simFail(seed, msg); });

    const std::size_t numRunners = 1 + (rng() % 3);
    std::vector<SimRunnerSpec> runnerSpecs;
    int maxCpus = 4;
    std::int64_t minRam = 16'384 * mib;
    for (std::size_t r = 0; r < numRunners; ++r) {
        SimRunnerSpec spec;
        spec.address = (r == 0) ? "local" : ("remote-" + std::to_string(r));
        spec.cpus = static_cast<int>(4 + (rng() % 3) * 4);
        spec.targetPct = (r == 0) ? 80.0f : 100.0f;
        spec.ramBytes = static_cast<std::int64_t>(16 + (rng() % 2) * 16) * 1024 * mib;
        spec.diskBytes = 200'000 * mib;
        spec.diskPath = (cluster.wsRoot / spec.address).string();
        spec.fs = "simfs:" + std::to_string(r);
        std::filesystem::create_directories(spec.diskPath);
        maxCpus = std::max(maxCpus, spec.cpus);
        minRam = std::min(minRam, spec.ramBytes);
        runnerSpecs.push_back(std::move(spec));
    }

    const int durationRegime = static_cast<int>(seed % 4);
    const int queueRegime = static_cast<int>((seed / 4) % 3);
    const char* durationLabel = (durationRegime == 0) ? "overrun-3x"
                              : (durationRegime == 1) ? "speedup-0.2x"
                              : (durationRegime == 2) ? "bimodal-0.2x-4x"
                                                      : "alternating-2.2x-0.3x";
    const char* queueLabel = (queueRegime == 0) ? "same-queue"
                           : (queueRegime == 1) ? "three-queues"
                                                : "fresh-queue-per-request";

    const std::size_t maxActiveRequests = 1 + (rng() % 3);
    cluster.init(std::move(runnerSpecs), maxActiveRequests, "starve.sock", "sdsstarve");
    auto& service = *cluster.service;

    // Pre-register a shared catalog of small, medium, full-CPU, full-RAM, and exclusive jobs so newly
    // streaming requests can be minted dynamically at any virtual timestamp.
    cluster.registerJob("small-1", "tests", {4.0, 1.0, 256 * mib, 128 * mib, 16 * mib}, true);
    cluster.registerJob("small-2", "tests", {6.0, 1.5, 512 * mib, 256 * mib, 16 * mib}, true);
    cluster.registerJob("med-1", "tests", {10.0, 2.0, 1'024 * mib, 512 * mib, 16 * mib}, true);
    cluster.registerJob("full-cpu", "build", {15.0, static_cast<double>(maxCpus), 1'024 * mib, 512 * mib, 16 * mib}, true);
    cluster.registerJob("full-ram", "tests", {14.0, 2.0, minRam * 88 / 100, minRam * 72 / 100, 16 * mib}, true);
    cluster.registerJob("exclusive-no-hist", "", {12.0, 2.0, 512 * mib, 256 * mib, 16 * mib}, false);

    SimStats stats;
    stats.seed = seed;
    struct StarveEvent
    {
        double at = 0.0;
        std::uint64_t seq = 0;
        bool isArrival = false;
        std::string runId;
        bool operator>(const StarveEvent& o) const noexcept { return at != o.at ? at > o.at : seq > o.seq; }
    };
    std::priority_queue<StarveEvent, std::vector<StarveEvent>, std::greater<StarveEvent>> events;
    std::uint64_t eventSeq = 1;
    std::uint64_t jobKeySeq = 1;

    std::size_t runCounter = 0;
    ServiceHooks hooks;
    hooks.simulated = true;
    hooks.now = [&] { return cluster.now(); };
    hooks.prepareWorkspace = SimCluster::makePrepareWorkspace("starve-ws-");
    hooks.startRun = [&](const Request& req, const Decision& dec, const TestCase&) {
        ++stats.runsStarted;
        for (const auto& [otherId, other] : cluster.liveRuns) {
            static_cast<void>(otherId);
            if (!other.finished && other.runner == dec.runnerId && (dec.run.exclusive || other.exclusive)) {
                simFail(seed, "starvation-sim exclusive overlap on " + dec.runnerId);
            }
        }
        const auto& m = cluster.modelByJob.at(dec.run.jobId);
        double scale = 1.0;
        const std::size_t idx = runCounter++;
        if (durationRegime == 0) {
            scale = 3.0;
        } else if (durationRegime == 1) {
            scale = 0.2;
        } else if (durationRegime == 2) {
            scale = (rng() % 2 == 0) ? 0.2 : 4.0;
        } else {
            scale = (idx % 2 == 0) ? 2.2 : 0.3;
        }
        const double dur = std::max(0.2, m.duration * scale);
        cluster.recordStart(eventSeq++, req, dec, dur);
        events.push({cluster.virtualTime + dur, eventSeq++, false, dec.run.id});
    };
    hooks.stopRun = [&](const std::string&, const std::string& runId) {
        if (auto it = cluster.liveRuns.find(runId); it != cluster.liveRuns.end() && !it->second.finished) {
            it->second.cancelled = true;
            events.push({cluster.virtualTime + 0.05, eventSeq++, false, runId});
        }
    };
    cluster.installHooks(std::move(hooks));

    std::size_t nextReqNum = 0;
    auto submitStreamRequest = [&](bool isInitialThree) -> std::uint64_t {
        const auto idx = nextReqNum++;
        auto req = std::make_shared<Request>();
        req->worktree = (cluster.wsRoot / ("req-" + std::to_string(idx))).string();
        req->base = "0000000000000000000000000000000000000000";
        req->submittedAt = std::chrono::system_clock::now() + std::chrono::milliseconds(static_cast<int>(idx));
        req->hostRequirementsJson = simHostRequirementsJson();
        req->priority = PriorityKey{0};
        if (queueRegime == 0) {
            req->queueName = "main";
        } else if (queueRegime == 1) {
            req->queueName = "chat-" + std::to_string(idx % 3);
        } else {
            req->queueName = "stream-" + std::to_string(idx);
        }
        req->testCases = cluster.catalog;

        std::vector<std::string> jobNames;
        if (isInitialThree) {
            jobNames = {"small-1", "full-cpu", "full-ram", "small-2"};
            if (idx == 0 && (seed % 2 == 0)) {
                jobNames.push_back("exclusive-no-hist");
            }
        } else {
            // Continuously arriving requests bring small/medium jobs that can tempt backfill.
            jobNames = {"small-1", "small-2", "med-1"};
            if (rng() % 3 == 0) {
                jobNames.push_back("small-1");
            }
        }
        std::vector<QueueItem> items;
        items.reserve(jobNames.size());
        for (std::size_t j = 0; j < jobNames.size(); ++j) {
            const auto& jname = jobNames[j];
            QueueItem item{jname, simJobKey(seed ^ 0x7777ULL, idx, jobKeySeq++), false, false, {}};
            if (j > 0 && jobNames[j] == jobNames[0]) {
                item.occurrenceId = jname + "#dup-" + std::to_string(j);
            }
            // Don't record history on exclusive-no-hist or overwrite history during stream so estimates stay shifted.
            item.recordHistory = (jname != "exclusive-no-hist");
            items.push_back(std::move(item));
        }
        populateRequestItems(*req, items);

        const auto rep = service.submitPreparedForTest(
            req, {{"command", "submit"},
                  {"queue", req->queueName},
                  {"priority", nlohmann::json::array({0})},
                  {"replaceable", false}});
        if (rep.contains("error")) {
            simFail(seed, "starvation submit failed: " + rep.dump());
        }
        ++stats.requestsSubmitted;
        return rep.at("id").get<std::uint64_t>();
    };

    std::array<std::uint64_t, 3> firstThree{};
    for (std::size_t i = 0; i < 3; ++i) {
        firstThree[i] = submitStreamRequest(true);
    }

    auto allFirstThreeDone = [&]() -> bool {
        for (const auto id : firstThree) {
            const auto st = service.commandForTest({{"command", "status"}, {"id", id}});
            if (st.value("state", std::string{}) != "passed") {
                return false;
            }
        }
        return true;
    };

    constexpr std::size_t maxStreamFollowups = 200;
    std::size_t streamInjected = 0;
    events.push({3.0, eventSeq++, true, ""});

    cluster.refreshSamples();
    service.stepForTest();

    constexpr std::size_t maxTicks = 50'000;
    while (!events.empty()) {
        if (++stats.ticks > maxTicks) {
            simFail(seed, "starvation-sim exceeded maxTicks");
        }
        const auto ev = events.top();
        events.pop();
        cluster.virtualTime = std::max(cluster.virtualTime, ev.at);
        cluster.refreshSamples();

        if (ev.isArrival) {
            if (!allFirstThreeDone()) {
                if (streamInjected >= maxStreamFollowups) {
                    std::ostringstream oss;
                    oss << "STARVATION DETECTED under continuous arrivals (" << durationLabel << ", " << queueLabel
                        << ", runners=" << numRunners << ", slots=" << cluster.config.maxActiveRequests
                        << "): after " << streamInjected
                        << " continuous follow-up requests, at least one of the first 3 requests still has not finished:";
                    for (const auto id : firstThree) {
                        const auto st = service.commandForTest({{"command", "status"}, {"id", id}});
                        oss << " [req #" << id << "=" << st.value("state", std::string{"?"});
                        for (const auto& je : st.value("jobs", nlohmann::json::array())) {
                            if (je.value("state", std::string{}) == "waiting") {
                                const auto ww = service.commandForTest({{"command", "why-waiting"}, {"job", je.at("id")}});
                                oss << " waiting=" << je.at("id").get<std::string>() << " why=" << ww.dump();
                                break;
                            }
                        }
                        oss << "]";
                    }
                    throw std::runtime_error("[starve seed=" + std::to_string(seed) + "] " + oss.str() +
                                             " (reproduce with: SDScheduler-tests --starvation-seed " +
                                             std::to_string(seed) + ")");
                }
                submitStreamRequest(false);
                ++streamInjected;
                events.push({cluster.virtualTime + 3.0, eventSeq++, true, ""});
            }
        } else {
            auto it = cluster.liveRuns.find(ev.runId);
            if (it == cluster.liveRuns.end() || it->second.finished) {
                continue;
            }
            auto& ar = it->second;
            ar.finished = true;
            const auto& m = cluster.modelByJob.at(ar.jobId);
            RunResult res;
            res.runId = ev.runId;
            res.started = true;
            res.exitStatus = ar.cancelled ? 143 : 0;
            res.seconds = std::max(0.1, cluster.virtualTime - ar.startedAt);
            res.history = TestRun{1, m.cpu, m.ramPeak, m.ramAvg, 16 * mib, res.seconds, res.exitStatus};
            if (!ar.cancelled) {
                ++stats.runsPassed;
            }
            service.completeRunForTest(std::move(res));
        }

        cluster.refreshSamples();
        service.stepForTest();
    }

    if (!allFirstThreeDone()) {
        simFail(seed, "starvation-sim ended without completing all first 3 requests");
    }
    const auto finalSnap = service.snapshotForTest();
    if (!finalSnap.active.empty() || !finalSnap.waiting.empty() || !finalSnap.running.empty()) {
        simFail(seed, "starvation-sim left unfinished work at drain end");
    }
    return stats;
}

const char* toString(ScenarioMode mode) noexcept
{
    switch (mode) {
    case ScenarioMode::PureGeneral: return "general";
    case ScenarioMode::PureStarvation: return "starvation";
    case ScenarioMode::PureLocalForeignLoad: return "local-foreign-load";
    case ScenarioMode::PureFlapping: return "flapping";
    case ScenarioMode::PurePriorityInversion: return "priority-inversion";
    case ScenarioMode::PureResourceChaos: return "resource-chaos";
    case ScenarioMode::PureReplaceStorm: return "replace-storm";
    case ScenarioMode::PureProofReuse: return "proofs";
    case ScenarioMode::PureHeteroFleet: return "hetero";
    case ScenarioMode::PureAsyncProbes: return "async-probes";
    case ScenarioMode::PureLifecycle: return "lifecycle";
    case ScenarioMode::PureWorkConservation: return "work-conservation";
    case ScenarioMode::PureLongVmMix: return "long-vm-mix";
    case ScenarioMode::RandomMix: return "random-mix";
    }
    return "unknown";
}

bool parseScenarioMode(std::string_view name, ScenarioMode& out) noexcept
{
    static constexpr std::array<std::pair<std::string_view, ScenarioMode>, 25> kModes{{
        {"general", ScenarioMode::PureGeneral},
        {"starvation", ScenarioMode::PureStarvation},
        {"local-foreign-load", ScenarioMode::PureLocalForeignLoad},
        {"foreign-load", ScenarioMode::PureLocalForeignLoad},
        {"flapping", ScenarioMode::PureFlapping},
        {"priority-inversion", ScenarioMode::PurePriorityInversion},
        {"priority", ScenarioMode::PurePriorityInversion},
        {"resource-chaos", ScenarioMode::PureResourceChaos},
        {"resource", ScenarioMode::PureResourceChaos},
        {"replace-storm", ScenarioMode::PureReplaceStorm},
        {"replace", ScenarioMode::PureReplaceStorm},
        {"proofs", ScenarioMode::PureProofReuse},
        {"proof-reuse", ScenarioMode::PureProofReuse},
        {"hetero", ScenarioMode::PureHeteroFleet},
        {"hetero-fleet", ScenarioMode::PureHeteroFleet},
        {"async-probes", ScenarioMode::PureAsyncProbes},
        {"probes", ScenarioMode::PureAsyncProbes},
        {"lifecycle", ScenarioMode::PureLifecycle},
        {"drain-lifecycle", ScenarioMode::PureLifecycle},
        {"work-conservation", ScenarioMode::PureWorkConservation},
        {"wc", ScenarioMode::PureWorkConservation},
        {"long-vm-mix", ScenarioMode::PureLongVmMix},
        {"long-vm", ScenarioMode::PureLongVmMix},
        {"random-mix", ScenarioMode::RandomMix},
        {"mix", ScenarioMode::RandomMix},
    }};
    for (const auto& [label, mode] : kModes) {
        if (name == label) {
            out = mode;
            return true;
        }
    }
    return false;
}

namespace {

struct ScenarioProfile
{
    ScenarioMode mode = ScenarioMode::RandomMix;
    std::size_t minRunners = 2;
    std::size_t maxRunners = 5;
    int localForeignLoadPct = 0;   // 0..100: foreign non-scheduler load on local
    int dynamicForeignLoadPct = 0; // 0..100: foreign load hits after local already became home
    int flappingPct = 0;           // 0..100: repeated runner drop/recovery cycles
    int priorityInversionPct = 0;  // 0..100: Hunt/AppRebuild backlog + High/MergeManager burst
    int resourceChaosPct = 0;      // 0..100: transient probe outage, disk full, CPU quota shrink
    int replaceStormPct = 0;       // 0..100: rapid replace_key bursts + cancel/stop-jobs
    int continuousStreamPct = 0;   // 0..100: continuous arrival stream while first 3 run
    int proofReusePct = 0;         // 0..100: shared keys, proof reuse/forbid, dirty/only/focus, pass chains
    int heteroFleetPct = 0;        // 0..100: 8 GiB vs 32-64 GiB RAM, multi-disk local, huge jobs, ad-hoc TestCase drift
    int asyncProbesPct = 0;        // 0..100: 1s ProbeTick, exit-overlap countedUsage, CPU dips, remote foreign load
    int lifecyclePct = 0;          // 0..100: delayed drain->Disabled->resume, targeted stop-jobs, partial flap, ws/extra fail
    int fullMachineJobPct = 35;    // 0..100: probability of full-CPU / full-RAM jobs
    int durationDriftPct = 50;     // 0..100: probability of global overrun / speedup / bimodal
    int jobFailurePct = 10;        // 0..100: job exit-1 / start-fail / exit-78 rate

    std::string describe(std::size_t actualRunners, std::size_t slots, const char* driftLabel) const
    {
        std::ostringstream oss;
        oss << toString(mode) << "[runners=" << actualRunners << ",slots=" << slots
            << ",foreign=" << localForeignLoadPct << "%(dyn=" << dynamicForeignLoadPct << "%)"
            << ",flap=" << flappingPct << "%,prio=" << priorityInversionPct
            << "%,rchaos=" << resourceChaosPct << "%,replace=" << replaceStormPct
            << "%,stream=" << continuousStreamPct << "%,proof=" << proofReusePct
            << "%,hetero=" << heteroFleetPct << "%,probes=" << asyncProbesPct
            << "%,life=" << lifecyclePct << "%,full=" << fullMachineJobPct
            << "%,drift=" << driftLabel << ",fail=" << jobFailurePct << "%]";
        return oss.str();
    }
};

ScenarioProfile buildScenarioProfile(ScenarioMode mode, std::mt19937_64& rng)
{
    ScenarioProfile p;
    p.mode = mode;
    switch (mode) {
    case ScenarioMode::PureLocalForeignLoad:
        p.minRunners = 2;
        p.maxRunners = 4;
        p.localForeignLoadPct = 90 + static_cast<int>(rng() % 11);
        p.dynamicForeignLoadPct = (rng() % 2 == 0) ? 100 : 0;
        p.fullMachineJobPct = 40;
        p.durationDriftPct = 50;
        p.jobFailurePct = 0;
        break;
    case ScenarioMode::PureFlapping:
        p.minRunners = 2;
        p.maxRunners = 5;
        p.flappingPct = 80 + static_cast<int>(rng() % 21);
        p.fullMachineJobPct = 30;
        p.durationDriftPct = 50;
        p.jobFailurePct = 5;
        break;
    case ScenarioMode::PurePriorityInversion:
        p.minRunners = 2;
        p.maxRunners = 4;
        p.priorityInversionPct = 100;
        p.fullMachineJobPct = 75;
        p.durationDriftPct = 80;
        p.jobFailurePct = 0;
        break;
    case ScenarioMode::PureResourceChaos:
        p.minRunners = 2;
        p.maxRunners = 4;
        p.resourceChaosPct = 100;
        p.fullMachineJobPct = 40;
        p.durationDriftPct = 50;
        p.jobFailurePct = 5;
        break;
    case ScenarioMode::PureReplaceStorm:
        p.minRunners = 1;
        p.maxRunners = 4;
        p.replaceStormPct = 100;
        p.fullMachineJobPct = 30;
        p.durationDriftPct = 40;
        p.jobFailurePct = 10;
        break;
    case ScenarioMode::PureProofReuse:
        p.minRunners = 2;
        p.maxRunners = 4;
        p.proofReusePct = 100;
        p.fullMachineJobPct = 20;
        p.durationDriftPct = 40;
        p.jobFailurePct = 10;
        break;
    case ScenarioMode::PureHeteroFleet:
        p.minRunners = 3;
        p.maxRunners = 5;
        p.heteroFleetPct = 100;
        p.fullMachineJobPct = 50;
        p.durationDriftPct = 50;
        p.jobFailurePct = 5;
        break;
    case ScenarioMode::PureAsyncProbes:
        p.minRunners = 2;
        p.maxRunners = 4;
        p.asyncProbesPct = 100;
        p.fullMachineJobPct = 45;
        p.durationDriftPct = 70;
        p.jobFailurePct = 5;
        break;
    case ScenarioMode::PureLifecycle:
        p.minRunners = 3;
        p.maxRunners = 5;
        p.lifecyclePct = 100;
        p.flappingPct = 40;
        p.fullMachineJobPct = 30;
        p.durationDriftPct = 50;
        p.jobFailurePct = 10;
        break;
    case ScenarioMode::PureWorkConservation:
        p.minRunners = 2;
        p.maxRunners = 4;
        p.priorityInversionPct = (rng() % 3 == 0) ? 50 : 0;
        p.replaceStormPct = (rng() % 4 == 0) ? 40 : 0;
        p.flappingPct = (rng() % 4 == 0) ? 45 : 0;
        p.localForeignLoadPct = (rng() % 4 == 0) ? 85 : 0;
        p.dynamicForeignLoadPct = p.localForeignLoadPct > 0 ? static_cast<int>(rng() % 101) : 0;
        p.continuousStreamPct = (rng() % 5 == 0) ? 50 : 0;
        p.fullMachineJobPct = 45;
        p.durationDriftPct = 50;
        p.jobFailurePct = 5;
        break;
    case ScenarioMode::PureLongVmMix:
        p.minRunners = 2;
        p.maxRunners = 4;
        p.priorityInversionPct = (rng() % 3 == 0) ? 40 : 0;
        p.replaceStormPct = (rng() % 5 == 0) ? 35 : 0;
        p.flappingPct = (rng() % 5 == 0) ? 40 : 0;
        p.localForeignLoadPct = (rng() % 5 == 0) ? 80 : 0;
        p.dynamicForeignLoadPct = p.localForeignLoadPct > 0 ? 100 : 0;
        p.fullMachineJobPct = 40;
        p.durationDriftPct = 40;
        p.jobFailurePct = (rng() % 4 == 0) ? 5 : 0;
        break;
    case ScenarioMode::RandomMix: {
        p.minRunners = 2;
        p.maxRunners = 5;
        auto drawPct = [&]() -> int { return (rng() % 3 == 0) ? (15 + static_cast<int>(rng() % 86)) : 0; };
        p.localForeignLoadPct = drawPct();
        p.dynamicForeignLoadPct = p.localForeignLoadPct > 0 ? static_cast<int>(rng() % 101) : 0;
        p.flappingPct = drawPct();
        p.priorityInversionPct = drawPct();
        p.resourceChaosPct = drawPct();
        p.replaceStormPct = drawPct();
        p.continuousStreamPct = drawPct();
        p.proofReusePct = drawPct();
        p.heteroFleetPct = drawPct();
        p.asyncProbesPct = drawPct();
        p.lifecyclePct = drawPct();
        // Guarantee at least 2 distinct stressors are mixed so RandomMix always exercises genuine combinations.
        int* axes[10] = {
            &p.localForeignLoadPct, &p.flappingPct, &p.priorityInversionPct, &p.resourceChaosPct,
            &p.replaceStormPct, &p.continuousStreamPct, &p.proofReusePct, &p.heteroFleetPct,
            &p.asyncProbesPct, &p.lifecyclePct,
        };
        int activeAxes = 0;
        for (int* ax : axes) {
            if (*ax > 0) {
                ++activeAxes;
            }
        }
        while (activeAxes < 2) {
            const int pick = static_cast<int>(rng() % 10);
            if (*axes[pick] == 0) {
                *axes[pick] = 25 + static_cast<int>(rng() % 76);
                if (pick == 0) {
                    p.dynamicForeignLoadPct = static_cast<int>(rng() % 101);
                }
                ++activeAxes;
            }
        }
        if (p.heteroFleetPct > 0) {
            p.minRunners = 3;
        }
        p.fullMachineJobPct = 15 + static_cast<int>(rng() % 76);
        p.durationDriftPct = 20 + static_cast<int>(rng() % 81);
        p.jobFailurePct = static_cast<int>(rng() % 20);
        break;
    }
    case ScenarioMode::PureGeneral:
    case ScenarioMode::PureStarvation:
        break;
    }
    return p;
}

}

SimStats runScenarioSeed(ScenarioMode mode, std::uint64_t seed, bool verbose)
{
    if (mode == ScenarioMode::PureGeneral) {
        auto st = runSimulationSeed(seed, verbose);
        st.mode = mode;
        st.profileSummary = "general";
        return st;
    }
    if (mode == ScenarioMode::PureStarvation) {
        auto st = runContinuousArrivalStarvationSeed(seed, verbose);
        st.mode = mode;
        st.profileSummary = "starvation";
        return st;
    }

    static_cast<void>(verbose);
    std::mt19937_64 rng(seed ^ (static_cast<std::uint64_t>(mode) * 0x9e3779b97f4a7c15ULL + 0x517cc1b727220a95ULL));
    const ScenarioProfile profile = buildScenarioProfile(mode, rng);

    const std::size_t numRunners =
        profile.minRunners + (rng() % (profile.maxRunners - profile.minRunners + 1));
    const std::size_t slots = 1 + (rng() % 3);

    int durationRegime = 0;
    if (static_cast<int>(rng() % 100) < profile.durationDriftPct) {
        durationRegime = 1 + static_cast<int>(rng() % 3);
    }
    const char* driftLabel = (durationRegime == 0) ? "jitter"
                           : (durationRegime == 1) ? "overrun-3x"
                           : (durationRegime == 2) ? "speedup-0.2x"
                                                   : "bimodal";
    const std::string profDesc = profile.describe(numRunners, slots, driftLabel);
    auto failScenario = [&](const std::string& msg) {
        throw std::runtime_error("[scenario=" + profDesc + " seed=" + std::to_string(seed) + "] " + msg +
                                 " (reproduce with: SDScheduler-tests --scenario " + std::string(toString(mode)) +
                                 " --sim-seed " + std::to_string(seed) + ")");
    };

    SimCluster cluster(std::string("scen-") + toString(mode) + "-" + std::to_string(seed), failScenario);

    std::vector<SimRunnerSpec> runnerSpecs;
    int maxRunnerCpus = 4;
    std::int64_t minRunnerRam = 64'000 * mib;
    const bool heteroMode = profile.heteroFleetPct > 0;
    const bool localSmallRam = heteroMode && (rng() % 2 == 0);
    for (std::size_t r = 0; r < numRunners; ++r) {
        SimRunnerSpec spec;
        spec.address = (r == 0) ? "local" : ("remote-" + std::to_string(r));
        if (mode == ScenarioMode::PureLongVmMix) {
            spec.cpus = static_cast<int>(16 + (rng() % 3) * 8); // 16, 24, or 32 cores (realistic production fleet)
            spec.targetPct = (r == 0) ? ((rng() % 2 == 0) ? 80.0f : 100.0f) : 100.0f;
        } else {
            spec.cpus = static_cast<int>(4 + (rng() % 4) * 4);
            spec.targetPct = (r == 0) ? 80.0f : 100.0f;
        }
        spec.diskPath = (cluster.wsRoot / spec.address).string();
        spec.fs = "simfs:" + std::to_string(r);
        std::filesystem::create_directories(spec.diskPath);
        if (mode == ScenarioMode::PureLongVmMix) {
            spec.ramBytes = static_cast<std::int64_t>(60 + (rng() % 4) * 12) * 1024 * mib;
            spec.diskBytes = 250'000 * mib;
            spec.diskTotalBytes = 500'000 * mib;
        } else if (heteroMode) {
            // Heterogeneous RAM & disk fleet: ensure at least one 8 GiB runner and one 32-64 GiB runner,
            // plus multi-disk on local (small primary disk vs large secondary disk on distinct filesystem).
            if (r == 0) {
                spec.ramBytes = (localSmallRam ? 8 : 32) * 1024 * mib;
                spec.diskBytes = 20'000 * mib;
                spec.diskTotalBytes = 40'000 * mib;
                const auto bigDiskPath = (cluster.wsRoot / "local-big").string();
                std::filesystem::create_directories(bigDiskPath);
                spec.extraDisks.push_back({bigDiskPath, "simfs:0b", 180'000 * mib, 240'000 * mib});
            } else if (r == 1) {
                spec.ramBytes = (localSmallRam ? 64 : 8) * 1024 * mib;
                spec.diskBytes = 200'000 * mib;
                spec.diskTotalBytes = 400'000 * mib;
            } else {
                spec.ramBytes = static_cast<std::int64_t>((r % 2 == 0) ? 48 : 16) * 1024 * mib;
                spec.diskBytes = 200'000 * mib;
                spec.diskTotalBytes = 400'000 * mib;
            }
        } else {
            spec.ramBytes = static_cast<std::int64_t>(16 + (rng() % 2) * 16) * 1024 * mib;
            spec.diskBytes = 200'000 * mib;
            spec.diskTotalBytes = 400'000 * mib;
        }
        // Keep fleet capable in pure offloading/priority/hetero/proof/work-conservation/long-vm tests so targeted invariants are unambiguous.
        if (mode == ScenarioMode::PureLocalForeignLoad || mode == ScenarioMode::PurePriorityInversion ||
            mode == ScenarioMode::PureHeteroFleet || mode == ScenarioMode::PureProofReuse ||
            mode == ScenarioMode::PureLongVmMix) {
            spec.vmAllowed = true;
            spec.hasPkgAlpha = true;
            spec.hasPkgBeta = true;
            spec.initiallyOffline = false;
        } else if (mode == ScenarioMode::PureWorkConservation) {
            spec.vmAllowed = (r == 0) ? true : (rng() % 3 != 0);
            spec.hasPkgAlpha = true;
            spec.hasPkgBeta = true;
            spec.initiallyOffline = false;
        } else {
            spec.vmAllowed = (r == 0) ? (rng() % 4 != 0) : (rng() % 3 != 0);
            spec.hasPkgAlpha = (r == 0) ? true : (rng() % 3 != 0);
            spec.hasPkgBeta = (r == 0) ? true : (rng() % 3 != 0);
            spec.initiallyOffline = (r > 0 && numRunners > 2 && rng() % 6 == 0);
        }
        maxRunnerCpus = std::max(maxRunnerCpus, spec.cpus);
        minRunnerRam = std::min(minRunnerRam, spec.ramBytes);
        runnerSpecs.push_back(std::move(spec));
    }

    cluster.init(std::move(runnerSpecs), slots, "scen.sock", "sdsscen");
    auto& service = *cluster.service;

    cluster.registerJob("bld-leaf-a", "build", {5.0, 2.0, 512 * mib, 256 * mib, 64 * mib}, true);
    cluster.registerJob("bld-leaf-b", "build", {6.0, 2.0, 512 * mib, 256 * mib, 64 * mib}, true, false, "", {"need_alpha"});
    cluster.registerJob("bld-runtime", "build", {7.0, 2.5, 1'024 * mib, 512 * mib, 128 * mib}, true);
    cluster.registerJob("bld-huge", "build", {8.0, 2.0, 14'336 * mib, 10'240 * mib, 24'576 * mib}, true);
    cluster.registerJob("unit-fast", "tests", {3.5, 1.0, 256 * mib, 128 * mib, 64 * mib}, true);
    cluster.registerJob("unit-med", "tests", {7.0, 2.0, 512 * mib, 256 * mib, 64 * mib}, true);
    cluster.registerJob("adhoc-var", "check", {4.0, 1.0, 256 * mib, 128 * mib, 32 * mib}, true);
    cluster.registerJob("clippy-a", "check", {6.0, 2.0, 512 * mib, 256 * mib, 64 * mib}, true, false, "target/root-clippy");
    cluster.registerJob("clippy-b", "check", {6.0, 2.0, 512 * mib, 256 * mib, 64 * mib}, true, false, "target/root-clippy");
    cluster.registerJob("vm-smoke", "vm", {12.0, 2.0, 1'024 * mib, 512 * mib, 256 * mib}, true);
    cluster.registerJob("local-osv", "check", {4.0, 1.0, 256 * mib, 128 * mib, 64 * mib}, true, true);
    cluster.registerJob("full-cpu", "build", {12.0, static_cast<double>(maxRunnerCpus), 1'024 * mib, 512 * mib, 64 * mib}, true);
    cluster.registerJob("full-ram", "tests", {11.0, 2.0, minRunnerRam * 84 / 100, minRunnerRam * 68 / 100, 64 * mib}, true);
    cluster.registerJob("excl-no-hist", "", {8.0, 2.0, 512 * mib, 256 * mib, 64 * mib}, false);
    if (mode == ScenarioMode::PureWorkConservation || mode == ScenarioMode::PureLongVmMix) {
        const double longDurA = (mode == ScenarioMode::PureLongVmMix)
            ? static_cast<double>(700 + (rng() % 501))  // 700..1200 s (realistic vm-full-session-chain)
            : static_cast<double>(120 + (rng() % 181));
        const double longDurB = (mode == ScenarioMode::PureLongVmMix)
            ? static_cast<double>(450 + (rng() % 451))
            : static_cast<double>(80 + (rng() % 121));
        cluster.registerJob("vm-long-a", "vm", {longDurA, 0.25, 4'800 * mib, 4'200 * mib, 256 * mib}, true);
        cluster.registerJob("vm-long-b", "vm", {longDurB, 0.50, 4'096 * mib, 3'500 * mib, 256 * mib}, true);
        cluster.registerJob("vm-excl-new", "vm", {18.0, 2.0, 2'048 * mib, 1'536 * mib, 256 * mib}, false);
        cluster.registerJob("split-fmt-new", "format", {4.0, 1.0, 128 * mib, 64 * mib, 16 * mib}, false);
        cluster.registerJob("split-check-new", "check", {12.0, 2.0, 1'024 * mib, 768 * mib, 32 * mib}, false);
        cluster.registerJob("split-tests-new", "tests", {15.0, 2.0, 1'024 * mib, 768 * mib, 32 * mib}, false);
        cluster.registerJob("split-build-new", "build", {25.0, 4.0, 2'048 * mib, 1'536 * mib, 128 * mib}, false);
        cluster.registerJob("short-t1", "tests", {5.0, 1.0, 256 * mib, 128 * mib, 32 * mib}, true);
        cluster.registerJob("short-t2", "tests", {18.0, 2.0, 512 * mib, 256 * mib, 32 * mib}, true);
        cluster.registerJob("med-t1", "tests", {45.0, 2.5, 2'048 * mib, 1'536 * mib, 64 * mib}, true);
        TestCase adhocTc{{}, "focused-adhoc", "check", "true", "ad-hoc focused"};
        adhocTc.adHoc = true;
        cluster.catalog["focused-adhoc"] = adhocTc;
        cluster.modelByJob["focused-adhoc"] = {14.0, 2.0, 1'024 * mib, 768 * mib, 32 * mib};
    }

    SimStats stats;
    stats.seed = seed;
    stats.mode = mode;
    stats.profileSummary = profDesc;

    std::map<std::string, RunnerChaosState> chaosByRunner;
    for (const auto& spec : cluster.runnerSpecs) {
        chaosByRunner[spec.address] = {};
    }
    std::map<std::string, std::vector<StaleUsageEntry>> staleUsageByRunner;

    bool localForeignActive = false;
    auto setLocalForeignLoad = [&](bool enable) {
        localForeignActive = enable;
        auto& st = chaosByRunner["local"];
        if (enable) {
            const auto& loc = cluster.runnerSpecs.front();
            const double frac = std::min(1.0, 0.85 + 0.15 * (static_cast<double>(profile.localForeignLoadPct) / 100.0));
            const int loadKind = static_cast<int>(rng() % 3);
            st.foreignCpu = (loadKind == 0 || loadKind == 2) ? (loc.cpus * frac) : 0.0;
            st.foreignRam = (loadKind == 1 || loadKind == 2) ? static_cast<std::int64_t>(loc.ramBytes * 0.90) : 0;
        } else {
            st.foreignCpu = 0.0;
            st.foreignRam = 0;
        }
    };
    if (profile.localForeignLoadPct > 0 && static_cast<int>(rng() % 100) >= profile.dynamicForeignLoadPct) {
        setLocalForeignLoad(true);
    }

    const JobKey sharedBldKey = simJobKey(seed ^ 0xbeef01ULL, 0, 1);
    const JobKey sharedTestKeyA = simJobKey(seed ^ 0xbeef01ULL, 0, 2);
    const JobKey sharedTestKeyB = simJobKey(seed ^ 0xbeef01ULL, 0, 3);
    const JobKey sharedCheckKey = simJobKey(seed ^ 0xbeef01ULL, 0, 4);

    std::set<std::uint64_t> priorityReqIds;
    std::set<std::uint64_t> replaceChainFinalIds;
    std::set<std::uint64_t> proofSeedReqIds;
    std::vector<std::uint64_t> initialTargetIds;
    std::set<std::pair<std::uint64_t, std::string>> injectedWsFailures;
    // Macro tracking for PureLongVmMix (WC-4): tracks each long-VM request's VM finish time & short jobs completed before it.
    struct LongVmTrack
    {
        std::size_t shortTotal = 0;
        std::set<std::string> shortOccs;
        std::size_t shortFinishedWhileVmActive = 0;
        bool vmStarted = false;
        bool vmFinished = false;
        double vmStartedAt = 0.0;
        double vmFinishedAt = 0.0;
        std::map<std::string, double> shortFinishedAt;
    };
    std::map<std::uint64_t, LongVmTrack> longVmTracks;

    auto refreshSamples = [&]() {
        const auto sampleElapsed =
            profile.asyncProbesPct > 0 ? std::chrono::milliseconds(10) : std::chrono::milliseconds(0);
        cluster.refreshSamples(
            128 * mib, sampleElapsed, &chaosByRunner,
            profile.asyncProbesPct > 0 ? &staleUsageByRunner : nullptr,
            [&](const ActiveSimRun& r, const SimJobModel& m) -> double {
                // In async-probes mode, occasionally dip measured CPU to simulate an I/O-waiting probe sample.
                if (profile.asyncProbesPct > 0 && static_cast<int>(rng() % 100) < (profile.asyncProbesPct / 4)) {
                    return 0.05;
                }
                if (r.jobId == "vm-long-a" || r.jobId == "vm-long-b") {
                    // Realistic long-running VM idling on guest I/O (like vm-full-session-chain at 0.025 CPU).
                    return 0.025 + static_cast<double>(rng() % 40) * 0.01;
                }
                return m.cpu;
            });
    };

    enum class ScenEventKind
    {
        SubmitWork,
        StreamArrival,
        FinishRun,
        ForeignLoadOn,
        ForeignLoadOff,
        RemoteForeignToggle,
        FlapDrop,
        DrainRunner,
        ResumeRunner,
        RecoverRunner,
        ChaosStart,
        ChaosEnd,
        ControlAction,
        ProbeTick,
    };
    struct ScenEvent
    {
        double at = 0.0;
        std::uint64_t seq = 0;
        ScenEventKind kind = ScenEventKind::FinishRun;
        std::string runner;
        std::string runId;
        int chaosType = 0; // 0=probeOutage, 1=diskFull, 2=cpuShrink
        int submitVariant = 0; // 0=standard, 1=proof-seed, 2=proof-consumer, 3=hetero-adhoc, 4=pass-chain
        PriorityKey submitPriority{};
        std::string submitQueue = "main";
        std::string replaceKey;
        bool isFullMachineHeavy = false;
        bool includeLocalOnly = false;
        bool trackAsHigh = false;
        bool trackAsInitial = false;
        bool trackAsReplaceFinal = false;
        bool enableToggle = false;
        bool forceFail = false;
        bool forceStartFail = false;
        bool forceHostUnusable = false;
        bool operator>(const ScenEvent& o) const noexcept { return at != o.at ? at > o.at : seq > o.seq; }
    };
    std::priority_queue<ScenEvent, std::vector<ScenEvent>, std::greater<ScenEvent>> events;
    std::uint64_t eventSeq = 1;
    std::uint64_t reqSeq = 0;
    std::uint64_t keySeq = 1;
    std::size_t pendingNonProbeEvents = 0;
    auto pushEvent = [&](ScenEvent ev) {
        if (ev.kind != ScenEventKind::ProbeTick) {
            ++pendingNonProbeEvents;
        }
        events.push(std::move(ev));
    };
    auto pushSimple = [&](double at, ScenEventKind kind, std::string runner = {}) {
        ScenEvent ev;
        ev.at = at;
        ev.seq = eventSeq++;
        ev.kind = kind;
        ev.runner = std::move(runner);
        pushEvent(std::move(ev));
    };

    ServiceHooks hooks;
    hooks.simulated = true;
    hooks.now = [&] { return cluster.now(); };
    hooks.prepareWorkspace = [&](const Request& req, const std::string& runner,
                                 const LocalExecutionDisk& disk) -> std::shared_ptr<Workspace> {
        // In lifecycle mode, occasionally inject a workspace-prep failure on a remote runner to exercise exclusion.
        if (profile.lifecyclePct > 0 && runner != "local" && priorityReqIds.count(req.id) == 0 &&
            proofSeedReqIds.count(req.id) == 0 && injectedWsFailures.count({req.id, runner}) == 0 &&
            static_cast<int>(rng() % 100) < (profile.lifecyclePct / 6)) {
            injectedWsFailures.insert({req.id, runner});
            ++stats.workspacePrepFailures;
            throw std::runtime_error("simulated prepareWorkspace failure on " + runner);
        }
        const auto fakeRoot = std::filesystem::path(disk.path) / ("scen-ws-" + std::to_string(req.id));
        std::filesystem::create_directories(fakeRoot / "logs");
        return Workspace::makeSimulatedForTest(runner, fakeRoot);
    };
    hooks.startRun = [&](const Request& req, const Decision& dec, const TestCase& tc) {
        ++stats.runsStarted;
        if (dec.extra) {
            ++stats.extraBuildsStarted;
        }
        if (localForeignActive && dec.runnerId != "local") {
            ++stats.remoteRunsUnderLocalForeignLoad;
        }
        auto metaIt = cluster.metas.find(req.id);
        if (metaIt == cluster.metas.end()) {
            failScenario("startRun for unknown req #" + std::to_string(req.id));
        }
        cluster.validateStartInvariants(req, dec, tc, metaIt->second, /*allowEarlyOrdersOccurrences=*/false);

        const auto& m = cluster.modelByJob.at(dec.run.jobId);
        double scale = 1.0;
        if (durationRegime == 0) {
            scale = 0.6 + static_cast<double>(rng() % 80) / 100.0;
        } else if (durationRegime == 1) {
            scale = 2.5 + static_cast<double>(rng() % 100) / 100.0;
        } else if (durationRegime == 2) {
            scale = 0.2;
        } else {
            scale = (rng() % 2 == 0) ? 0.2 : 3.5;
        }
        const double dur = std::max(0.2, m.duration * scale);
        cluster.recordStart(eventSeq++, req, dec, dur);
        if (dec.run.jobId == "vm-long-a") {
            if (auto trIt = longVmTracks.find(req.id); trIt != longVmTracks.end() && !trIt->second.vmStarted) {
                trIt->second.vmStarted = true;
                trIt->second.vmStartedAt = cluster.virtualTime;
            }
        }

        ScenEvent ev;
        ev.at = cluster.virtualTime + dur;
        ev.seq = eventSeq++;
        ev.kind = ScenEventKind::FinishRun;
        ev.runId = dec.run.id;
        ev.runner = dec.runnerId;
        if (dec.extra && profile.lifecyclePct > 0 && priorityReqIds.count(req.id) == 0 &&
            proofSeedReqIds.count(req.id) == 0 && static_cast<int>(rng() % 100) < (profile.lifecyclePct / 5)) {
            ev.forceFail = true; // Inject occasional extra-build failure to exercise runner exclusion + recovery.
        } else if (!dec.extra && profile.jobFailurePct > 0 && priorityReqIds.count(req.id) == 0 &&
                   proofSeedReqIds.count(req.id) == 0) {
            const int roll = static_cast<int>(rng() % 100);
            if (roll < profile.jobFailurePct) {
                const int kindRoll = static_cast<int>(rng() % 10);
                if (kindRoll < 6) {
                    ev.forceFail = true;
                } else if (kindRoll < 8) {
                    ev.forceStartFail = true;
                } else {
                    ev.forceHostUnusable = true;
                }
            }
        }
        pushEvent(std::move(ev));
    };
    hooks.stopRun = [&](const std::string& runner, const std::string& runId) {
        if (auto it = cluster.liveRuns.find(runId);
            it != cluster.liveRuns.end() && !it->second.finished && !it->second.cancelled) {
            it->second.cancelled = true;
            ++stats.runsStopped;
            ScenEvent ev;
            ev.at = cluster.virtualTime + 0.05;
            ev.seq = eventSeq++;
            ev.kind = ScenEventKind::FinishRun;
            ev.runId = runId;
            ev.runner = runner;
            pushEvent(std::move(ev));
        }
    };
    hooks.onRunnerTeardown = [&](const std::string& runner, RunnerState st) {
        cluster.handleRunnerTeardown(runner);
        staleUsageByRunner.erase(runner);
        if (st == RunnerState::Offline || st == RunnerState::NeedsLogin) {
            pushSimple(cluster.virtualTime + 5.0 + static_cast<double>(rng() % 10), ScenEventKind::RecoverRunner,
                       runner);
        }
    };
    hooks.fetchRemoteLog = [&](const std::string& runner, const std::string& logPath) {
        return cluster.fetchRemoteLog(runner, logPath);
    };
    cluster.installHooks(std::move(hooks));

    auto submitSyntheticRequest = [&](PriorityKey priority, const std::string& queueName, const std::string& replaceKey,
                                      bool heavy, bool includeLocalOnly, bool compact, int variant = 0,
                                      std::optional<PriorityKey> fixedPriority = std::nullopt) -> std::uint64_t {
        const auto idx = reqSeq++;
        auto req = std::make_shared<Request>();
        req->worktree = (cluster.wsRoot / ("req-" + std::to_string(idx))).string();
        req->base = "0000000000000000000000000000000000000000";
        req->submittedAt = std::chrono::system_clock::now() + std::chrono::milliseconds(static_cast<int>(idx));
        req->hostRequirementsJson = simHostRequirementsJson();
        req->queueName = queueName;
        if (fixedPriority) {
            req->priority = *fixedPriority;
        } else {
            auto parts = priority.values;
            parts.push_back(-static_cast<std::int64_t>(1 + (rng() % 7)));
            req->priority = PriorityKey(std::move(parts));
        }
        req->replaceKey = replaceKey;
        req->testCases = cluster.catalog;

        PreparedReqMeta meta;
        std::vector<QueueItem> items;
        auto addItem = [&](const char* name, std::uint64_t salt, std::vector<QueueDependency> deps = {},
                           bool recordHistory = true, std::string occ = {}) -> JobKey {
            const auto key = simJobKey(seed ^ salt, idx, keySeq++);
            QueueItem q{name, key, false, false, std::move(deps)};
            q.recordHistory = recordHistory;
            q.occurrenceId = std::move(occ);
            items.push_back(std::move(q));
            return key;
        };
        if (variant == 5) {
            // Work-conservation stress request: mixes long VM, short/med jobs, exclusive VM/no-hist,
            // new Option-A split jobs, build DAG, and workspaceLock pairs.
            if (rng() % 2 == 0) {
                addItem("vm-long-a", 0x8101ULL);
            }
            if (rng() % 2 == 0) {
                addItem("vm-excl-new", 0x8101ULL, {}, false);
            }
            if (rng() % 2 == 0) {
                addItem("excl-no-hist", 0x8101ULL, {}, false);
            }
            const std::size_t shortCount = 6 + (rng() % 10);
            for (std::size_t s = 0; s < shortCount; ++s) {
                const char* jn = (s % 3 == 0) ? "short-t1" : ((s % 3 == 1) ? "short-t2" : "med-t1");
                addItem(jn, 0x8102ULL, {}, true, std::string(jn) + "#" + std::to_string(s));
            }
            if (rng() % 2 == 0) {
                for (const char* sn : {"split-fmt-new", "split-check-new", "split-tests-new"}) {
                    addItem(sn, 0x8103ULL, {}, rng() % 2 == 0);
                }
            }
            const auto kB = addItem("bld-leaf-a", 0x8104ULL);
            addItem("unit-fast", 0x8104ULL, {{kB, DependencyRequirement::LocalBuildOutput}});
            addItem("clippy-a", 0x8104ULL);
            addItem("clippy-b", 0x8104ULL);
            if (includeLocalOnly) {
                addItem("local-osv", 0x8104ULL);
            }
            if (heavy) {
                addItem("full-cpu", 0x8104ULL);
            }
        } else if (variant == 6) {
            // Long-runner VM Mix request: 1-2 long VMs (700-1200 s) + 25-40 short/med ready jobs +
            // 4-8 brand-new split jobs + 1-2 exclusive history-less VM jobs + build DAG & lock pairs.
            addItem("vm-long-a", 0x9101ULL);
            if (rng() % 2 == 0) {
                addItem("vm-long-b", 0x9101ULL);
            }
            const std::size_t exclCount = 1 + (rng() % 2);
            for (std::size_t e = 0; e < exclCount; ++e) {
                addItem("vm-excl-new", 0x9102ULL, {}, false, "vm-excl-new#" + std::to_string(e));
            }
            const std::size_t shortCount = 24 + (rng() % 17);
            for (std::size_t s = 0; s < shortCount; ++s) {
                const char* jn = (s % 4 == 0) ? "short-t1" : ((s % 4 == 3) ? "med-t1" : "short-t2");
                addItem(jn, 0x9103ULL, {}, true, std::string(jn) + "#" + std::to_string(s));
            }
            const std::array<const char*, 4> splitKinds{"split-fmt-new", "split-check-new", "split-tests-new",
                                                        "split-build-new"};
            const std::size_t splitCount = 4 + (rng() % 5);
            for (std::size_t s = 0; s < splitCount; ++s) {
                const char* jn = splitKinds[s % splitKinds.size()];
                addItem(jn, 0x9104ULL, {}, s % 2 == 0, std::string(jn) + "#" + std::to_string(s));
            }
            const auto kB = addItem("bld-leaf-a", 0x9105ULL);
            addItem("unit-fast", 0x9105ULL, {{kB, DependencyRequirement::LocalBuildOutput}});
            addItem("clippy-a", 0x9105ULL);
            addItem("clippy-b", 0x9105ULL);
            if (includeLocalOnly) {
                addItem("local-osv", 0x9105ULL);
            }
        } else if (variant == 7) {
            // Ad-hoc (`make focused`) request with varied memoryLimit (must run non-exclusively).
            req->adHoc = true;
            auto& tc = req->testCases["focused-adhoc"];
            tc.adHoc = true;
            const std::array<std::int64_t, 4> limits{0, 2'048 * mib, 4'096 * mib, 8'192 * mib};
            tc.memoryLimit = limits[rng() % limits.size()];
            addItem("focused-adhoc", 0x9201ULL, {}, false);
        } else if (variant == 1) {
            // Proof seed request: produces clean recorded proofs for shared keys.
            items.push_back(QueueItem{"bld-leaf-a", sharedBldKey, true, true, {}});
            items.push_back(QueueItem{"unit-fast", sharedTestKeyA, true, true,
                                      {{sharedBldKey, DependencyRequirement::LocalBuildOutput}}});
            items.push_back(QueueItem{"unit-med", sharedTestKeyB, true, true, {}});
            items.push_back(QueueItem{"clippy-a", sharedCheckKey, true, true, {}});
        } else if (variant == 2) {
            // Proof consumer + forbidden-proof stress request. Guarantee at least one clean proof-consumer
            // and one dirty forbidden-proof request in PureProofReuse so both invariants are always tested.
            const bool isDirtyReq = (idx == 2) ? false : ((idx == 3) ? true : (rng() % 2 == 0));
            req->dirty = isDirtyReq;
            req->stopSiblingsOnFailure = (rng() % 2 == 0);
            if (!isDirtyReq) {
                // Should hit proof reuse on sharedCheckKey & sharedTestKeyB.
                items.push_back(QueueItem{"clippy-a", sharedCheckKey, true, true, {}});
                items.push_back(QueueItem{"unit-med", sharedTestKeyB, true, true, {}});
                // Proven build needed for LocalBuildOutput by an unproven/no-reuse test -> the build must still run.
                items.push_back(QueueItem{"bld-leaf-a", sharedBldKey, true, true, {}});
                items.push_back(QueueItem{"unit-fast", sharedTestKeyA, false, false,
                                          {{sharedBldKey, DependencyRequirement::LocalBuildOutput}}});
                // Narrowed only/focus and recordProof=false items -> their keys must never be written to proofs.txt.
                meta.forbiddenProofKeys.insert(addItem("unit-fast", 0x4444ULL, {}, true, "unit-fast#norec"));

                const auto kOnly = addItem("unit-med", 0x4444ULL, {}, false, "unit-med#only");
                items.back().onlyTests = {"suite::case_a"};
                meta.forbiddenProofKeys.insert(kOnly);

                const auto kFocus = addItem("unit-med", 0x4444ULL, {}, false, "unit-med#focus");
                items.back().focusTests = {"suite::flake_b"};
                meta.forbiddenProofKeys.insert(kFocus);
            } else {
                // Dirty request: allowProofReuse=false, recordProof=false, dirtyRun=true -> must never record proofs.
                const auto kDirtyA = addItem("bld-leaf-a", 0x5555ULL);
                items.back().dirtyRun = true;
                const auto kDirtyB = addItem("unit-fast", 0x5555ULL, {{kDirtyA, DependencyRequirement::LocalBuildOutput}});
                items.back().dirtyRun = true;
                meta.forbiddenProofKeys.insert(kDirtyA);
                meta.forbiddenProofKeys.insert(kDirtyB);
            }
        } else if (variant == 3) {
            // Heterogeneous RAM/disk + per-request TestCase mutation request.
            // Alternate adhoc-var's localOnly / hostNeeds / workspaceLock across requests to test per-request isolation.
            auto& adhocTc = req->testCases["adhoc-var"];
            adhocTc.localOnly = (idx % 2 == 0);
            adhocTc.hostNeeds = (idx % 2 == 1) ? std::vector<std::string>{"need_alpha"} : std::vector<std::string>{};
            adhocTc.workspaceLock = (idx % 3 == 0) ? "target/adhoc-lock" : "";
            const auto kHuge = addItem("bld-huge", 0x6666ULL);
            addItem("unit-fast", 0x6666ULL, {{kHuge, DependencyRequirement::LocalBuildOutput}});
            for (const char* jn : {"adhoc-var", "full-ram", "clippy-a", "clippy-b"}) {
                addItem(jn, 0x6666ULL);
            }
        } else if (variant == 4) {
            // Multi-pass Flake-Gate-style after_occurrences chain (Success deps) + build DAG.
            req->stopSiblingsOnFailure = (rng() % 2 == 0);
            const auto kBld = addItem("bld-leaf-a", 0x7777ULL);
            JobKey prevKey{};
            for (std::size_t pass = 1; pass <= 3; ++pass) {
                std::vector<QueueDependency> deps{{kBld, DependencyRequirement::LocalBuildOutput}};
                if (pass > 1) {
                    deps.push_back({prevKey, DependencyRequirement::Success});
                }
                prevKey = addItem("unit-fast", 0x7777ULL, std::move(deps), pass == 1,
                                  "unit-fast#p" + std::to_string(pass));
                items.back().passOrder = pass;
            }
            addItem("unit-med", 0x7777ULL);
        } else if (compact) {
            for (const char* jn : {"unit-fast", "unit-med"}) {
                addItem(jn, 0x3333ULL);
            }
        } else {
            req->stopOnFailure = (profile.lifecyclePct > 0 && rng() % 4 == 0);
            const auto kLeafA = addItem("bld-leaf-a", 0x3333ULL);
            const auto kLeafB = addItem("bld-leaf-b", 0x3333ULL);
            const auto kRuntime = addItem("bld-runtime", 0x3333ULL,
                                          {{kLeafA, DependencyRequirement::LocalBuildOutput},
                                           {kLeafB, DependencyRequirement::LocalBuildOutput}});
            addItem("unit-fast", 0x3333ULL, {{kLeafA, DependencyRequirement::LocalBuildOutput}});
            for (const char* jn : {"unit-med", "clippy-a", "clippy-b"}) {
                addItem(jn, 0x3333ULL);
            }
            if (rng() % 2 == 0) {
                addItem("vm-smoke", 0x3333ULL, {{kRuntime, DependencyRequirement::LocalBuildOutput}});
            }
            if (includeLocalOnly) {
                addItem("local-osv", 0x3333ULL);
            }
            if (heavy || static_cast<int>(rng() % 100) < profile.fullMachineJobPct) {
                addItem("full-cpu", 0x3333ULL);
                if (rng() % 2 == 0) {
                    addItem("full-ram", 0x3333ULL);
                }
                if (idx == 0 && (rng() % 2 == 0)) {
                    addItem("excl-no-hist", 0x3333ULL, {}, false);
                }
            }
        }
        assignBuildGroups(items);

        meta.stopOnFailure = req->stopOnFailure;
        meta.stopSiblingsOnFailure = req->stopSiblingsOnFailure;
        meta.testCases = req->testCases;
        populateRequestItems(*req, items, &meta);

        const auto rep = service.submitPreparedForTest(
            req, {{"command", "submit"},
                  {"queue", queueName},
                  {"priority", priorityKeyToJson(req->priority)},
                  {"replaceable", !replaceKey.empty()}});
        if (rep.contains("error")) {
            failScenario("submit failed: " + rep.dump());
        }
        const auto id = rep.at("id").get<std::uint64_t>();
        meta.serviceId = id;
        if (variant == 6) {
            LongVmTrack tr;
            for (const auto& [occ, item] : meta.selectedByOcc) {
                if (item.dependencies.empty() &&
                    (item.testCaseId == "short-t1" || item.testCaseId == "short-t2" || item.testCaseId == "med-t1")) {
                    tr.shortOccs.insert(occ);
                }
            }
            tr.shortTotal = tr.shortOccs.size();
            longVmTracks[id] = std::move(tr);
        }
        cluster.metas[id] = std::move(meta);
        ++stats.requestsSubmitted;
        return id;
    };

    const auto prioHigh = PriorityKey({0, 100});
    const auto prioMergeManager = PriorityKey({0, 50});
    const auto prioNormal = PriorityKey({0, 0});
    const auto prioAppRebuild = PriorityKey({0, -50});
    const auto prioHunt = PriorityKey({0, -200});

    auto makeWork = [&](double at, PriorityKey prio, std::string queue, int variant = 0) {
        ScenEvent ev;
        ev.at = at;
        ev.seq = eventSeq++;
        ev.kind = ScenEventKind::SubmitWork;
        ev.submitPriority = std::move(prio);
        ev.submitQueue = std::move(queue);
        ev.submitVariant = variant;
        return ev;
    };

    if (mode == ScenarioMode::PureWorkConservation) {
        const std::size_t reqCount = 3 + (rng() % 3);
        const std::array<const char*, 3> wcQueues{"main", "chat-a", "chat-b"};
        for (std::size_t i = 0; i < reqCount; ++i) {
            const double at = (i < 2) ? 0.0 : static_cast<double>(2 + (rng() % 18));
            const auto prio = (profile.priorityInversionPct > 0 && i == 0)
                ? prioHigh
                : ((profile.priorityInversionPct > 0 && i == reqCount - 1) ? prioHunt : prioNormal);
            const std::string q = (prio.at(1) < 0) ? "main" : wcQueues[i % wcQueues.size()];
            auto ev = makeWork(at, prio, q, (i == reqCount - 1 && rng() % 2 == 0) ? 7 : 5);
            ev.isFullMachineHeavy = (i == 0 && rng() % 2 == 0);
            ev.includeLocalOnly = (i == 1 && rng() % 2 == 0);
            ev.trackAsInitial = (i < 2);
            pushEvent(std::move(ev));
        }
    } else if (mode == ScenarioMode::PureLongVmMix) {
        // Primary long-VM gate request at t=0 (variant 6).
        auto mainEv = makeWork(0.0, prioNormal, "main", 6);
        mainEv.includeLocalOnly = (rng() % 2 == 0);
        mainEv.trackAsInitial = true;
        pushEvent(std::move(mainEv));

        // Concurrent second gate request (competing home + helper spillover across local & remotes).
        const double secondAt = static_cast<double>(3 + (rng() % 15));
        const auto secondPrio = (profile.priorityInversionPct > 0 && rng() % 2 == 0) ? prioHigh : prioNormal;
        auto secondEv = makeWork(secondAt, secondPrio, "chat-b", (rng() % 2 == 0) ? 5 : 6);
        secondEv.trackAsInitial = true;
        pushEvent(std::move(secondEv));

        // 1..3 ad-hoc (`make focused`) requests arriving while long VMs & exclusive VMs are queued.
        const std::size_t adHocCount = 1 + (rng() % 3);
        for (std::size_t a = 0; a < adHocCount; ++a) {
            pushEvent(makeWork(static_cast<double>(5 + a * 12 + (rng() % 10)), prioNormal,
                               "focused-" + std::to_string(a), 7));
        }
    } else if (profile.priorityInversionPct > 0) {
        const std::size_t huntCount = 3 + (profile.priorityInversionPct / 30);
        for (std::size_t h = 0; h < huntCount; ++h) {
            auto ev = makeWork(static_cast<double>(h) * 0.5, (h % 3 == 2) ? prioAppRebuild : prioHunt, "main");
            ev.isFullMachineHeavy = (h == 0);
            pushEvent(std::move(ev));
        }
        // Inject High / MergeManager burst right onto the saturated Hunt/AppRebuild fleet in main.
        const std::size_t highCount = 1 + (rng() % 2);
        for (std::size_t hi = 0; hi < highCount; ++hi) {
            auto ev = makeWork(3.0 + static_cast<double>(hi * 4), (hi == 0) ? prioHigh : prioMergeManager, "main");
            ev.isFullMachineHeavy = true;
            ev.trackAsHigh = true;
            ev.trackAsInitial = true;
            pushEvent(std::move(ev));
        }
    } else if (mode == ScenarioMode::PureProofReuse) {
        // Seed proofs at t=0, then fire overlapping & post-completion proof consumers + dirty/narrowed requests.
        auto seedEv = makeWork(0.0, prioHigh, "proof-seed", 1);
        seedEv.trackAsInitial = true;
        pushEvent(std::move(seedEv));

        for (std::size_t k = 0; k < 4; ++k) {
            pushEvent(makeWork((k == 0) ? 2.0 : (14.0 + static_cast<double>(k * 8)), prioNormal,
                               "proof-cons-" + std::to_string(k), (k == 3) ? 4 : 2));
        }
    } else {
        const std::size_t baseReqs = 3 + (rng() % 3);
        const std::array<const char*, 3> baseQueues{"main", "chat-a", "chat-b"};
        for (std::size_t i = 0; i < baseReqs; ++i) {
            const double at = (i < 3) ? 0.0 : static_cast<double>(2 + (rng() % 12));
            const auto prio = (profile.heteroFleetPct > 0 && profile.continuousStreamPct == 0 && i == 2)
                                  ? prioAppRebuild
                                  : prioNormal;
            const std::string q = (prio.at(1) < 0) ? "main" : baseQueues[i % baseQueues.size()];
            const int variant = (profile.heteroFleetPct > 0 && (i % 2 == 0))
                ? 3
                : ((profile.lifecyclePct > 0 && (i % 2 == 1)) ? 4 : 0);
            auto ev = makeWork(at, prio, q, variant);
            ev.isFullMachineHeavy = (i < 2);
            ev.includeLocalOnly = (profile.localForeignLoadPct > 0 && i == 0);
            ev.trackAsInitial = (i < 3);
            pushEvent(std::move(ev));
        }
        if (profile.proofReusePct > 0) {
            pushEvent(makeWork(0.5, prioNormal, "mix-proof", 1));
            pushEvent(makeWork(18.0, prioNormal, "mix-proof-2", 2));
        }
    }

    // Dynamic foreign load activation & eventual release (so localOnly can always complete after offloading is proven).
    if (profile.localForeignLoadPct > 0) {
        double foreignOnAt = 0.0;
        if (!localForeignActive) {
            foreignOnAt = 3.0 + static_cast<double>(rng() % 6);
            pushSimple(foreignOnAt, ScenEventKind::ForeignLoadOn);
        }
        auto during = makeWork(foreignOnAt + 1.0, prioNormal, "foreign-window");
        during.isFullMachineHeavy = true;
        pushEvent(std::move(during));

        pushSimple(85.0 + static_cast<double>(rng() % 45), ScenEventKind::ForeignLoadOff);
    }

    if (profile.asyncProbesPct > 0 && numRunners > 1) {
        const auto targetRemote = cluster.runnerSpecs[1 + (rng() % (numRunners - 1))].address;
        for (const auto& [at, en] : {std::pair{4.0, true}, std::pair{28.0, false}}) {
            ScenEvent ev;
            ev.at = at;
            ev.seq = eventSeq++;
            ev.kind = ScenEventKind::RemoteForeignToggle;
            ev.runner = targetRemote;
            ev.enableToggle = en;
            pushEvent(std::move(ev));
        }
    }

    if (profile.flappingPct > 0 && numRunners > 1) {
        const std::size_t flapCount = 2 + static_cast<std::size_t>(profile.flappingPct / 18);
        for (std::size_t f = 0; f < flapCount; ++f) {
            const double at = 4.0 + static_cast<double>(f * 9 + (rng() % 5));
            pushSimple(at, ScenEventKind::FlapDrop, cluster.runnerSpecs[1 + (rng() % (numRunners - 1))].address);
        }
    }

    if (profile.lifecyclePct > 0 && numRunners > 1) {
        const std::size_t drainCount = 2 + static_cast<std::size_t>(profile.lifecyclePct / 45);
        for (std::size_t d = 0; d < drainCount; ++d) {
            const auto targetRemote = cluster.runnerSpecs[1 + ((d + rng()) % (numRunners - 1))].address;
            const double drainAt = 3.0 + static_cast<double>(d * 18 + (rng() % 4));
            pushSimple(drainAt, ScenEventKind::DrainRunner, targetRemote);
            pushSimple(drainAt + 12.0 + static_cast<double>(rng() % 8), ScenEventKind::ResumeRunner, targetRemote);
        }
    }

    if (profile.resourceChaosPct > 0) {
        const std::size_t chaosCount = 2 + static_cast<std::size_t>(profile.resourceChaosPct / 25);
        for (std::size_t c = 0; c < chaosCount; ++c) {
            const auto targetRunner = cluster.runnerSpecs[rng() % numRunners].address;
            const int ctype = static_cast<int>(c % 3);
            const double startAt = 3.0 + static_cast<double>(c * 10 + (rng() % 5));
            const double dur = (ctype == 0) ? 6.0 : 16.0;
            for (const auto& [at, kind] :
                 {std::pair{startAt, ScenEventKind::ChaosStart}, std::pair{startAt + dur, ScenEventKind::ChaosEnd}}) {
                ScenEvent ev;
                ev.at = at;
                ev.seq = eventSeq++;
                ev.kind = kind;
                ev.runner = targetRunner;
                ev.chaosType = ctype;
                pushEvent(std::move(ev));
            }
        }
    }

    // Replace-key storm: rapid-fire commits sharing replace_key while earlier slots are full.
    if (profile.replaceStormPct > 0) {
        const std::size_t burstLen = 4 + static_cast<std::size_t>(profile.replaceStormPct / 20);
        const std::string rkey = "storm-chat-main";
        for (std::size_t b = 0; b < burstLen; ++b) {
            auto ev = makeWork(1.0 + static_cast<double>(b) * 0.7, prioNormal, "storm");
            ev.replaceKey = rkey;
            ev.trackAsReplaceFinal = (b + 1 == burstLen);
            pushEvent(std::move(ev));
        }
    }

    // Continuous arrival stream in RandomMix. Scale the follow-up budget with overrun duration regimes so
    // legitimate 3x-overrun serial heavy work isn't mistaken for starvation while true starvation still fails fast.
    const std::size_t overrunFactor = (durationRegime == 1 || durationRegime == 3) ? 2 : 1;
    const std::size_t maxStreamFollowups =
        profile.continuousStreamPct > 0 ? ((100 + static_cast<std::size_t>(profile.continuousStreamPct)) * overrunFactor)
                                        : 0;
    std::size_t streamInjected = 0;
    if (maxStreamFollowups > 0) {
        pushSimple(4.0, ScenEventKind::StreamArrival);
    }

    const std::size_t ctrlCount =
        (mode == ScenarioMode::PureLocalForeignLoad || mode == ScenarioMode::PurePriorityInversion)
            ? 1
            : (profile.lifecyclePct > 0 ? (4 + (rng() % 5)) : (2 + (rng() % 5)));
    for (std::size_t c = 0; c < ctrlCount; ++c) {
        pushSimple(3.5 + static_cast<double>(rng() % 35), ScenEventKind::ControlAction);
    }
    for (const auto& spec : cluster.runnerSpecs) {
        if (spec.initiallyOffline) {
            pushSimple(6.0 + static_cast<double>(rng() % 15), ScenEventKind::RecoverRunner, spec.address);
        }
    }

    refreshSamples();
    if (profile.asyncProbesPct > 0) {
        pushSimple(1.0, ScenEventKind::ProbeTick);
    }

    auto allInitialTerminal = [&]() -> bool {
        if (initialTargetIds.empty()) {
            return false;
        }
        for (const auto id : initialTargetIds) {
            const auto st = service.commandForTest({{"command", "status"}, {"id", id}});
            const auto s = st.value("state", std::string{});
            if (s != "passed" && s != "failed" && s != "cancelled" && s != "replaced") {
                return false;
            }
        }
        return true;
    };

    constexpr std::size_t maxTicks = 80'000;
    while (!events.empty()) {
        if (++stats.ticks > maxTicks) {
            failScenario("exceeded maxTicks — possible livelock");
        }
        const auto ev = events.top();
        events.pop();
        if (ev.kind != ScenEventKind::ProbeTick && pendingNonProbeEvents > 0) {
            --pendingNonProbeEvents;
        }
        cluster.virtualTime = std::max(cluster.virtualTime, ev.at);
        if (profile.asyncProbesPct == 0) {
            refreshSamples();
        }

        switch (ev.kind) {
        case ScenEventKind::ProbeTick: {
            refreshSamples();
            const auto snap = service.snapshotForTest();
            if (pendingNonProbeEvents > 0 || !snap.active.empty() || !snap.waiting.empty() || !snap.running.empty()) {
                pushSimple(cluster.virtualTime + 1.0, ScenEventKind::ProbeTick);
            }
            break;
        }
        case ScenEventKind::SubmitWork: {
            // In continuous-stream starvation checks, keep initial targets at equal priority [0] so we test
            // starvation-freedom against equal-priority continuous arrivals rather than strict preemption.
            const std::optional<PriorityKey> fixedPrio =
                (profile.continuousStreamPct > 0 && ev.trackAsInitial)
                    ? std::optional<PriorityKey>{PriorityKey{0}}
                    : std::nullopt;
            const auto id = submitSyntheticRequest(ev.submitPriority, ev.submitQueue, ev.replaceKey,
                                                   ev.isFullMachineHeavy, ev.includeLocalOnly, false, ev.submitVariant,
                                                   fixedPrio);
            if (ev.submitVariant == 1) {
                proofSeedReqIds.insert(id);
            }
            if (ev.trackAsHigh) {
                priorityReqIds.insert(id);
            }
            if (ev.trackAsInitial) {
                initialTargetIds.push_back(id);
            }
            if (ev.trackAsReplaceFinal) {
                replaceChainFinalIds.insert(id);
            }
            break;
        }
        case ScenEventKind::StreamArrival: {
            if (!allInitialTerminal()) {
                if (streamInjected >= maxStreamFollowups) {
                    bool anyWaiting = false;
                    for (const auto id : initialTargetIds) {
                        const auto st = service.commandForTest({{"command", "status"}, {"id", id}});
                        const auto reqState = st.value("state", std::string{});
                        if (reqState == "waiting") {
                            anyWaiting = true;
                            break;
                        }
                        for (const auto& je : st.value("jobs", nlohmann::json::array())) {
                            if (je.value("state", std::string{}) == "waiting") {
                                anyWaiting = true;
                                break;
                            }
                        }
                        if (anyWaiting) {
                            break;
                        }
                    }
                    if (!anyWaiting) {
                        // Every job of every initial target has already launched (e.g. a 3.5x-overrun long VM
                        // still executing); stop injecting follow-ups and let active runs drain.
                        break;
                    }
                    std::ostringstream diag;
                    diag << "STARVATION in mixed continuous stream after " << streamInjected << " follow-ups (t="
                         << cluster.virtualTime << "s):";
                    for (const auto id : initialTargetIds) {
                        const auto st = service.commandForTest({{"command", "status"}, {"id", id}});
                        diag << " [req #" << id << " state=" << st.value("state", std::string{"?"})
                             << " home=" << st.value("home", std::string{"?"});
                        int wcount = 0;
                        for (const auto& je : st.value("jobs", nlohmann::json::array())) {
                            if (je.value("state", std::string{}) == "waiting" && wcount++ < 2) {
                                const auto ww = service.commandForTest({{"command", "why-waiting"}, {"job", je.at("id")}});
                                diag << " wait=" << je.at("id").get<std::string>() << ":" << ww.dump();
                            }
                        }
                        diag << "]";
                    }
                    const auto overall = service.commandForTest({{"command", "status"}});
                    diag << " machines=" << overall.value("machines", nlohmann::json::array()).dump();
                    failScenario(diag.str());
                }
                const auto streamPrio = (profile.priorityInversionPct > 0) ? prioHunt : PriorityKey{0};
                const std::string queueName = (profile.priorityInversionPct > 0 || rng() % 2 == 0)
                    ? "main"
                    : ("mix-stream-" + std::to_string(streamInjected));
                static_cast<void>(submitSyntheticRequest(streamPrio, queueName, "", false, false, true, 0, streamPrio));
                ++streamInjected;
                const double streamStep =
                    (mode == ScenarioMode::PureWorkConservation || mode == ScenarioMode::PureLongVmMix) ? 8.0 : 4.0;
                pushSimple(cluster.virtualTime + streamStep, ScenEventKind::StreamArrival);
            }
            break;
        }
        case ScenEventKind::FinishRun: {
            auto it = cluster.liveRuns.find(ev.runId);
            if (it == cluster.liveRuns.end() || it->second.finished) {
                break;
            }
            auto& ar = it->second;
            ar.finished = true;
            if (ar.jobId == "vm-long-a") {
                if (auto trIt = longVmTracks.find(ar.requestId); trIt != longVmTracks.end()) {
                    trIt->second.vmFinished = true;
                    trIt->second.vmFinishedAt = cluster.virtualTime;
                }
            } else if (auto trIt = longVmTracks.find(ar.requestId); trIt != longVmTracks.end()) {
                if (trIt->second.shortOccs.count(ar.occId) != 0) {
                    trIt->second.shortFinishedAt[ar.occId] = cluster.virtualTime;
                    if (!trIt->second.vmFinished) {
                        ++trIt->second.shortFinishedWhileVmActive;
                        ++stats.shortJobsBackfilledDuringLongVm;
                    }
                }
            }
            const auto& m = cluster.modelByJob.at(ar.jobId);
            if (profile.asyncProbesPct > 0) {
                staleUsageByRunner[ar.runner].push_back(
                    {ev.runId, {m.cpu, m.ramAvg, 0, m.diskPeak}, cluster.virtualTime + 1.05});
            }
            SimCluster::FinishSpec fspec;
            fspec.forceStartFail = ev.forceStartFail;
            fspec.forceHostUnusable = ev.forceHostUnusable;
            fspec.forceFail = ev.forceFail;
            fspec.cancelMsg = "stopped";
            fspec.startFailMsg = "simulated start failure";
            fspec.hostUnusableMsg = "SeedDesk host unusable";
            fspec.failLogPrefix = "scenario failure log for ";
            fspec.extraFailMsg = "simulated extra build failure";
            fspec.onFailMeta = [&](const ActiveSimRun& failedRun) {
                if (!failedRun.extra && failedRun.jobKey != sharedBldKey && failedRun.jobKey != sharedTestKeyA &&
                    failedRun.jobKey != sharedTestKeyB && failedRun.jobKey != sharedCheckKey) {
                    cluster.metas[failedRun.requestId].forbiddenProofKeys.insert(failedRun.jobKey);
                }
            };
            cluster.finishRun(ar, ev.runId, fspec, stats, rng);
            break;
        }
        case ScenEventKind::ForeignLoadOn:
            setLocalForeignLoad(true);
            break;
        case ScenEventKind::ForeignLoadOff:
            setLocalForeignLoad(false);
            break;
        case ScenEventKind::RemoteForeignToggle: {
            auto& cs = chaosByRunner[ev.runner];
            const auto& rspec = cluster.specByAddr(ev.runner);
            if (ev.enableToggle) {
                cs.foreignCpu = rspec.cpus * 0.85;
                cs.foreignRam = static_cast<std::int64_t>(rspec.ramBytes * 0.75);
            } else {
                cs.foreignCpu = 0.0;
                cs.foreignRam = 0;
            }
            break;
        }
        case ScenEventKind::FlapDrop: {
            if (cluster.offlineRunners.count(ev.runner) != 0) {
                break;
            }
            ++stats.runnerFlaps;
            std::vector<std::string> liveOnRunner;
            for (const auto& [rid, ar] : cluster.liveRuns) {
                if (!ar.finished && ar.runner == ev.runner) {
                    liveOnRunner.push_back(rid);
                }
            }
            // Sort by deterministic start sequence rather than random runId so partial flaps replay identically.
            std::sort(liveOnRunner.begin(), liveOnRunner.end(), [&](const std::string& a, const std::string& b) {
                return cluster.liveRuns.at(a).startSeq < cluster.liveRuns.at(b).startSeq;
            });
            if (!liveOnRunner.empty()) {
                // In lifecycle/mixed modes, half the time only drop a strict subset immediately (partial flap)
                // so the remaining runs report lost asynchronously after teardown.
                const bool partial = (profile.lifecyclePct > 0 && liveOnRunner.size() > 1 && rng() % 2 == 0);
                const std::size_t dropNow = partial ? (liveOnRunner.size() / 2) : liveOnRunner.size();
                for (std::size_t idx = 0; idx < dropNow; ++idx) {
                    const auto& rid = liveOnRunner[idx];
                    cluster.liveRuns[rid].finished = true;
                    RunResult lost;
                    lost.runId = rid;
                    lost.lost = true;
                    lost.started = false;
                    lost.exitStatus = 255;
                    lost.error = "flapping SSH drop on " + ev.runner;
                    lost.failureKind = (rng() % 3 == 0) ? SshFailureKind::TailscaleNeedsLogin
                                                        : SshFailureKind::Unreachable;
                    if (lost.failureKind == SshFailureKind::TailscaleNeedsLogin) {
                        lost.loginUrl = "https://login.tailscale.com/flap";
                    }
                    ++stats.runsLost;
                    service.completeRunForTest(std::move(lost));
                }
            } else {
                const auto dr = service.commandForTest({{"command", "drain"}, {"runner", ev.runner}});
                if (!dr.contains("error")) {
                    const auto res = service.commandForTest({{"command", "resume"}, {"runner", ev.runner}});
                    if (!res.contains("error") && res.value("state", std::string{}) == "offline") {
                        pushSimple(cluster.virtualTime + 4.0, ScenEventKind::RecoverRunner, ev.runner);
                    }
                }
            }
            break;
        }
        case ScenEventKind::DrainRunner: {
            if (cluster.offlineRunners.count(ev.runner) != 0) {
                break;
            }
            const auto dr = service.commandForTest({{"command", "drain"}, {"runner", ev.runner}});
            if (!dr.contains("error") && dr.value("state", std::string{}) == "draining") {
                cluster.drainingRunners.insert(ev.runner);
            }
            break;
        }
        case ScenEventKind::ResumeRunner: {
            // Erase before commandForTest because it runs stepOnce() and may immediately schedule
            // on the resumed runner.
            const bool wasDraining = cluster.drainingRunners.erase(ev.runner) > 0;
            const auto res = service.commandForTest({{"command", "resume"}, {"runner", ev.runner}});
            if (res.contains("error")) {
                if (wasDraining) {
                    cluster.drainingRunners.insert(ev.runner);
                }
            } else {
                const auto st = res.value("state", std::string{});
                if (st == "draining") {
                    cluster.drainingRunners.insert(ev.runner);
                } else if (st == "offline") {
                    pushSimple(cluster.virtualTime + 2.0, ScenEventKind::RecoverRunner, ev.runner);
                }
            }
            break;
        }
        case ScenEventKind::RecoverRunner:
            static_cast<void>(cluster.recoverRunner(ev.runner));
            break;
        case ScenEventKind::ChaosStart: {
            auto& cs = chaosByRunner[ev.runner];
            if (ev.chaosType == 0) {
                cs.probeOutage = true;
                cs.probeError = (rng() % 2 == 0);
            } else if (ev.chaosType == 1) {
                cs.diskFull = true;
            } else {
                cs.effectiveCpus = std::max(2, cluster.specByAddr(ev.runner).cpus / 3);
            }
            break;
        }
        case ScenEventKind::ChaosEnd: {
            auto& cs = chaosByRunner[ev.runner];
            if (ev.chaosType == 0) {
                cs.probeOutage = false;
                cs.probeError = false;
            } else if (ev.chaosType == 1) {
                cs.diskFull = false;
            } else {
                cs.effectiveCpus = 0;
            }
            break;
        }
        case ScenEventKind::ControlAction: {
            const auto liveIds = cluster.liveRequestIds();
            if (liveIds.empty()) {
                break;
            }
            ++stats.controlActions;
            const auto target = liveIds[rng() % liveIds.size()];
            const auto act = rng() % 5;
            const bool protectedReq = priorityReqIds.count(target) != 0 || replaceChainFinalIds.count(target) != 0 ||
                                      proofSeedReqIds.count(target) != 0;
            if (act == 0) {
                static_cast<void>(service.commandForTest({{"command", "prioritize"}, {"top", target}}));
            } else if (act == 1 && !protectedReq && mode != ScenarioMode::PureLocalForeignLoad &&
                       mode != ScenarioMode::PureProofReuse) {
                const auto rep = service.commandForTest(
                    {{"command", "stop-jobs"}, {"id", target}, {"stop_admission", true}, {"kill_running", rng() % 2 == 0}});
                if (!rep.contains("error")) {
                    cluster.metas[target].hadStopAdmission = true;
                }
            } else if (act == 2 && !protectedReq && profile.lifecyclePct > 0) {
                const auto st = service.commandForTest({{"command", "status"}, {"id", target}});
                std::vector<std::string> candidateOccs;
                for (const auto& je : st.value("jobs", nlohmann::json::array())) {
                    const auto js = je.value("state", std::string{});
                    if (js == "waiting" || js == "running") {
                        candidateOccs.push_back(je.at("id").get<std::string>());
                    }
                }
                if (!candidateOccs.empty()) {
                    const auto chosen = candidateOccs[rng() % candidateOccs.size()];
                    const bool killRunning = (rng() % 2 == 0);
                    std::optional<JobKey> preSettledKey;
                    if (const auto selIt = cluster.metas[target].selectedByOcc.find(chosen);
                        selIt != cluster.metas[target].selectedByOcc.end() &&
                        cluster.metas[target].settledKeys.count(selIt->second.jobKey) == 0) {
                        preSettledKey = selIt->second.jobKey;
                        cluster.metas[target].settledKeys.insert(*preSettledKey);
                    }
                    const auto rep = service.commandForTest({{"command", "stop-jobs"},
                                                             {"id", target},
                                                             {"jobs", nlohmann::json::array({chosen})},
                                                             {"stop_admission", false},
                                                             {"kill_running", killRunning}});
                    if (!rep.contains("error")) {
                        ++stats.targetedStopJobs;
                    } else if (preSettledKey) {
                        cluster.metas[target].settledKeys.erase(*preSettledKey);
                    }
                }
            } else if (act == 3 && !protectedReq && mode != ScenarioMode::PureLocalForeignLoad &&
                       mode != ScenarioMode::PurePriorityInversion && mode != ScenarioMode::PureProofReuse) {
                const auto rep = service.commandForTest({{"command", "cancel"}, {"id", target}});
                if (!rep.contains("error")) {
                    cluster.metas[target].wasCancelled = true;
                }
            } else if (numRunners > 1 && profile.lifecyclePct == 0) {
                const auto& rem = cluster.runnerSpecs[1 + (rng() % (numRunners - 1))].address;
                if (cluster.offlineRunners.count(rem) == 0 && cluster.drainingRunners.count(rem) == 0) {
                    const auto dr = service.commandForTest({{"command", "drain"}, {"runner", rem}});
                    if (!dr.contains("error")) {
                        const auto res = service.commandForTest({{"command", "resume"}, {"runner", rem}});
                        if (!res.contains("error") && res.value("state", std::string{}) == "offline") {
                            pushSimple(cluster.virtualTime + 2.0, ScenEventKind::RecoverRunner, rem);
                        }
                    }
                }
            }
            break;
        }
        }

        if (profile.asyncProbesPct == 0) {
            refreshSamples();
        }
        service.stepForTest();

        const auto snap = service.snapshotForTest();
        cluster.checkTickInvariants(snap);

        if ((mode == ScenarioMode::PureWorkConservation || mode == ScenarioMode::PureLongVmMix) &&
            profile.asyncProbesPct == 0 && !snap.draining && !snap.cancelling) {
            const auto nowTp = cluster.now();
            std::map<std::string, std::vector<Run>> activeByRunner;
            for (const auto& r : snap.running) {
                activeByRunner[r.runner].push_back(r.run);
            }
            for (const auto& spec : cluster.runnerSpecs) {
                const auto& addr = spec.address;
                if (cluster.offlineRunners.count(addr) != 0 || cluster.drainingRunners.count(addr) != 0) {
                    continue;
                }
                const auto& cs = chaosByRunner[addr];
                if (cs.probeOutage || cs.diskFull) {
                    continue;
                }
                const auto sampIt = cluster.samplerPtrs.find(addr);
                if (sampIt == cluster.samplerPtrs.end()) {
                    continue;
                }
                const auto rawOpt = cluster.scheduler.resources(addr);
                if (!rawOpt) {
                    continue;
                }
                const auto& rRuns = activeByRunner[addr];
                const bool hasActive = !rRuns.empty();
                bool hasExclusive = false;
                bool hasUnknownEnd = false;
                Clock::time_point minEnd = Clock::time_point::max();
                for (const auto& r : rRuns) {
                    if (r.exclusive) {
                        hasExclusive = true;
                    }
                    if (!r.expectedEnd) {
                        hasUnknownEnd = true;
                    } else {
                        const auto effEnd = std::max(nowTp, *r.expectedEnd);
                        if (effEnd < minEnd) {
                            minEnd = effEnd;
                        }
                    }
                }
                if (hasExclusive || hasUnknownEnd) {
                    continue;
                }
                const auto budget = sampIt->second->getRunner().getAvailableResources(*rawOpt, nowTp, rRuns);
                std::int64_t maxFreeDisk = 0;
                for (const auto& [fsId, db] : budget.filesystems) {
                    static_cast<void>(fsId);
                    maxFreeDisk = std::max(maxFreeDisk, db.freeBytes);
                }
                ++stats.workConservationChecks;

                for (const auto& a : snap.active) {
                    const auto metaIt = cluster.metas.find(a.id);
                    if (metaIt == cluster.metas.end()) {
                        continue;
                    }
                    const auto& meta = metaIt->second;
                    if (a.cancelling || meta.wasCancelled || meta.hadStopAdmission ||
                        (meta.stopOnFailure && meta.failedAny) || a.excludedRunners.count(addr) != 0) {
                        continue;
                    }
                    for (const auto& q : a.queuedItems) {
                        if (q.onlyOn && *q.onlyOn != addr) {
                            continue;
                        }
                        const auto codeIt = q.waitCodes.find(addr);
                        if (codeIt == q.waitCodes.end()) {
                            continue;
                        }
                        const auto& code = codeIt->second;
                        const auto tcIt = meta.testCases.find(q.jobId);
                        if (tcIt == meta.testCases.end()) {
                            continue;
                        }
                        const auto& tc = tcIt->second;
                        std::optional<RunEstimate> est = tc.adHoc
                            ? estimateDemand(tc, addr)
                            : cluster.scheduler.expectedEstimate(q.jobId, addr);
                        const bool isExcl = !est.has_value();

                        auto fitsOnBudget = [&]() -> bool {
                            if (isExcl) {
                                const std::int64_t minExclRam =
                                    std::min<std::int64_t>(128 * mib, std::max<std::int64_t>(1, budget.ramTotal / 8));
                                return !hasActive && budget.ram >= minExclRam && budget.ram > 0 && maxFreeDisk >= 1;
                            }
                            auto e = *est;
                            const std::int64_t minExclRam =
                                std::min<std::int64_t>(128 * mib, std::max<std::int64_t>(1, budget.ramTotal / 8));
                            if (e.isFallback() && budget.ramTotal > 0 && budget.peakTotal > 0) {
                                const std::int64_t maxFbRam =
                                    std::max<std::int64_t>(128 * mib, budget.ramTotal * 3 / 4);
                                const std::int64_t maxFbPeak =
                                    std::max<std::int64_t>(128 * mib, budget.peakTotal * 3 / 4);
                                e.ram_avg = std::min(e.ram_avg, std::min(budget.ramTotal, maxFbRam));
                                e.ram_peak = std::min(e.ram_peak, std::min(budget.peakTotal, maxFbPeak));
                                if (!hasActive && budget.ram >= minExclRam && budget.peak >= minExclRam) {
                                    e.ram_avg = std::min(e.ram_avg, budget.ram);
                                    e.ram_peak = std::min(e.ram_peak, budget.peak);
                                }
                            }
                            const double plannedCpu = std::min(e.cpu_avg, budget.cpuLimit * 0.95);
                            const std::int64_t diskNeed = e.kindFallback ? 1 : e.disk_peak.value_or(0);
                            return budget.cpu >= plannedCpu + 1e-6 && budget.ram >= e.ram_avg &&
                                budget.peak >= e.ram_peak && maxFreeDisk >= diskNeed;
                        };

                        auto readyAndEligibleOnRunner = [&]() -> bool {
                            bool eligible = (!tc.localOnly || addr == "local") &&
                                (tc.kind != "vm" || spec.vmAllowed);
                            for (const auto& need : tc.hostNeeds) {
                                if ((need == "need_alpha" && !spec.hasPkgAlpha) ||
                                    (need == "need_beta" && !spec.hasPkgBeta)) {
                                    eligible = false;
                                }
                            }
                            if (!eligible) {
                                return false;
                            }
                            if (!tc.workspaceLock.empty()) {
                                for (const auto& r : rRuns) {
                                    if (r.requestId == a.id && r.workspaceLock == tc.workspaceLock) {
                                        return false;
                                    }
                                }
                            }
                            if (const auto selIt = meta.selectedByOcc.find(q.occId); selIt != meta.selectedByOcc.end()) {
                                for (const auto& dep : selIt->second.dependencies) {
                                    if (dep.requirement == DependencyRequirement::LocalBuildOutput) {
                                        const auto cbIt = meta.completedByRunner.find(addr);
                                        if (cbIt == meta.completedByRunner.end() || cbIt->second.count(dep.jobKey) == 0) {
                                            return false;
                                        }
                                    } else if (meta.settledKeys.count(dep.jobKey) == 0) {
                                        return false;
                                    }
                                }
                            }
                            return true;
                        };

                        auto appendActiveSummary = [&](std::ostringstream& detail, bool includePrio) {
                            detail << " active=[";
                            for (const auto& oa : snap.active) {
                                detail << " #" << oa.id << "(home=" << oa.home.value_or("none");
                                if (includePrio) {
                                    detail << ",prio=" << formatPriorityKey(oa.priority);
                                }
                                detail << ",q={";
                                for (const auto& oq : oa.queuedItems) {
                                    const auto itW = oq.waitCodes.find(addr);
                                    detail << oq.occId << ":" << (itW == oq.waitCodes.end() ? "-" : itW->second) << ",";
                                }
                                detail << "})";
                            }
                            detail << " ]";
                        };

                        // WC-1: A non-exclusive job that fits right now and finishes strictly before the earliest
                        // finishing active run (`minEnd`) can never legitimately be blocked by `backfill`,
                        // `exclusive` (no active exclusive run), or `home` (with 0 foreign load).
                        const bool illegalActiveBlock = (code == "backfill") || (code == "exclusive") ||
                            (code == "home" && cs.foreignCpu == 0.0 && cs.foreignRam == 0 && readyAndEligibleOnRunner());
                        if (hasActive && !isExcl && illegalActiveBlock && fitsOnBudget()) {
                            const auto dur = std::chrono::ceil<Clock::duration>(
                                std::chrono::duration<double>(est->duration_seconds));
                            if (nowTp + dur + std::chrono::milliseconds(50) < minEnd) {
                                const double remMin = std::chrono::duration<double>(minEnd - nowTp).count();
                                std::ostringstream detail;
                                detail << "WORK-CONSERVATION VIOLATION (WC-1): req #" << a.id
                                       << " (home=" << a.home.value_or("none") << ") job " << q.occId
                                       << " (est_dur=" << est->duration_seconds << "s) fits on " << addr
                                       << " (freeCpu=" << budget.cpu << ", cpuLimit=" << budget.cpuLimit
                                       << ", freeRam=" << (budget.ram / mib) << "MiB) and ends before minActiveEnd(+"
                                       << remMin << "s), yet blocked by code=" << code << "! runsOn=" << rRuns.size();
                                appendActiveSummary(detail, false);
                                failScenario(detail.str());
                            }
                        }

                        // WC-2: A completely idle zero-foreign-load runner must not leave a ready eligible fitting job waiting.
                        if (!hasActive && cs.foreignCpu == 0.0 && cs.foreignRam == 0 &&
                            (code == "backfill" || code == "home" || code == "exclusive" || code == "not_examined" ||
                             code == "queue_fairness" || code == "cpu" || code == "memory" || code == "memory_reserved" ||
                             code == "cpu_and_memory" || code == "cpu_and_memory_reserved")) {
                            if (readyAndEligibleOnRunner() && fitsOnBudget()) {
                                failScenario("WORK-CONSERVATION VIOLATION (WC-2): runner " + addr +
                                             " is completely IDLE (0 active, 0 foreign load), yet ready eligible"
                                             " fitting job " + q.occId + " of active req #" + std::to_string(a.id) +
                                             " waited with code=" + code);
                            }
                        }

                        // WC-3: No helper-runner drain leak. If a home==addr request gets `backfill` on `addr`,
                        // there must be at least one active request with home==addr, homeless, or
                        // an item strictly required on `addr` that is waiting on resources/exclusive on `addr`.
                        if (hasActive && !isExcl && code == "backfill" && a.home && *a.home == addr) {
                            bool legitimateHolderFound = false;
                            for (const auto& other : snap.active) {
                                bool canProtect = (!other.home || *other.home == addr);
                                if (!canProtect) {
                                    const auto oMetaIt = cluster.metas.find(other.id);
                                    if (oMetaIt != cluster.metas.end()) {
                                        for (const auto& oq : other.queuedItems) {
                                            if (oq.onlyOn && *oq.onlyOn == addr) {
                                                canProtect = true;
                                                break;
                                            }
                                            if (const auto otcIt = oMetaIt->second.testCases.find(oq.jobId);
                                                otcIt != oMetaIt->second.testCases.end()) {
                                                const auto& otc = otcIt->second;
                                                if (otc.localOnly && addr == "local") {
                                                    canProtect = true;
                                                    break;
                                                }
                                                if (otc.kind == "vm" && spec.vmAllowed && other.home &&
                                                    !cluster.specByAddr(*other.home).vmAllowed) {
                                                    canProtect = true;
                                                    break;
                                                }
                                            }
                                        }
                                    }
                                }
                                if (!canProtect) {
                                    continue;
                                }
                                for (const auto& oq : other.queuedItems) {
                                    if (const auto ocIt = oq.waitCodes.find(addr); ocIt != oq.waitCodes.end()) {
                                        const auto& oc = ocIt->second;
                                        if (oc == "cpu" || oc == "memory" || oc == "memory_reserved" ||
                                            oc == "cpu_and_memory" || oc == "cpu_and_memory_reserved" ||
                                            oc == "exclusive" || oc == "disk") {
                                            legitimateHolderFound = true;
                                            break;
                                        }
                                    }
                                }
                                if (legitimateHolderFound) {
                                    break;
                                }
                            }
                            if (!legitimateHolderFound) {
                                std::ostringstream detail;
                                detail << "WORK-CONSERVATION VIOLATION (WC-3): home request #" << a.id
                                       << " job " << q.occId << " blocked by code=backfill on " << addr
                                       << " with NO home/homeless/required resource-waiting holder on " << addr
                                       << " (helper-runner drain leak!)";
                                appendActiveSummary(detail, true);
                                failScenario(detail.str());
                            }
                        }
                    }
                }
            }
        }
    }

    cluster.drainAndCheckNoDeadlock(refreshSamples);

    if (mode == ScenarioMode::PureLongVmMix && profile.jobFailurePct == 0 && profile.flappingPct == 0 &&
        profile.localForeignLoadPct == 0 && durationRegime != 3) {
        for (const auto& [reqId, tr] : longVmTracks) {
            const auto metaIt = cluster.metas.find(reqId);
            if (metaIt == cluster.metas.end() || metaIt->second.wasCancelled || metaIt->second.hadStopAdmission ||
                !tr.vmFinished || tr.shortTotal < 15) {
                continue;
            }
            const double vmActualDur = tr.vmFinishedAt - tr.vmStartedAt;
            if (vmActualDur < 400.0) {
                continue;
            }
            const double frac = static_cast<double>(tr.shortFinishedWhileVmActive) / static_cast<double>(tr.shortTotal);
            if (frac < 0.70) {
                failScenario("LONG-VM UTILIZATION VIOLATION (WC-4): req #" + std::to_string(reqId) + " finished only " +
                             std::to_string(tr.shortFinishedWhileVmActive) + "/" + std::to_string(tr.shortTotal) +
                             " (" + std::to_string(static_cast<int>(frac * 100.0)) +
                             "%) independent short jobs before long VM (dur=" + std::to_string(vmActualDur) +
                             "s) finished at t=" + std::to_string(tr.vmFinishedAt) + "s!");
            }
        }
    }
    if (mode == ScenarioMode::PureLocalForeignLoad && numRunners > 1 && stats.remoteRunsUnderLocalForeignLoad == 0) {
        failScenario("OFFLOADING FAILURE: local was saturated by foreign load, yet 0 jobs offloaded to remote servers!");
    }
    const Proofs persistedProofs = loadProofs(cluster.config.proofPath.string());
    cluster.verifyTerminalRequests(
        stats, &persistedProofs,
        [&](std::uint64_t reqId, const PreparedReqMeta&, const nlohmann::json& st, const std::string& reqState) {
            if (reqState == "replaced") {
                ++stats.replacedRequests;
                const auto repBy = st.value("replacedBy", std::uint64_t{0});
                if (repBy == 0 || cluster.metas.count(repBy) == 0) {
                    failScenario("replaced req #" + std::to_string(reqId) + " has invalid replacedBy=" +
                                 std::to_string(repBy));
                }
            }
            if (mode == ScenarioMode::PurePriorityInversion && priorityReqIds.count(reqId) != 0 &&
                reqState != "passed") {
                failScenario("High-priority req #" + std::to_string(reqId) + " ended as " + reqState +
                             " instead of passed");
            }
            if (replaceChainFinalIds.count(reqId) != 0 && reqState == "replaced") {
                failScenario("Final request #" + std::to_string(reqId) + " of replace_key chain was wrongly replaced");
            }
        });
    if (mode == ScenarioMode::PureProofReuse && stats.proofReuses == 0) {
        failScenario("PureProofReuse expected at least one proven job reuse, observed 0");
    }
    return stats;
}

void runParserPropertyFuzz(std::uint64_t seed, std::size_t iterations)
{
    std::mt19937_64 rng(seed);
    SimTempDir dir("parser-prop-" + std::to_string(seed));

    auto randomString = [&](std::size_t maxLen, bool includeBinary) {
        static constexpr char asciiAlphabet[] =
            "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789"
            " -_./:=~+^'\"\\;|&$(){}[],<>?!@#%*\t\n";
        const std::size_t len = rng() % (maxLen + 1);
        std::string s;
        s.reserve(len);
        for (std::size_t i = 0; i < len; ++i) {
            if (includeBinary && (rng() % 12 == 0)) {
                s.push_back(static_cast<char>(rng() & 0xff));
            } else {
                s.push_back(asciiAlphabet[rng() % (sizeof(asciiAlphabet) - 1)]);
            }
        }
        return s;
    };

    const std::array<const char*, 3> backends{"dpkg", "dnf", "pacman"};
    if (parseId("18446744073709551615") != std::numeric_limits<std::uint64_t>::max()) {
        throw std::runtime_error("parseId failed on UINT64_MAX");
    }
    if (parseId("18446744073709551616").has_value() || parseId("").has_value() || parseId("-1").has_value()) {
        throw std::runtime_error("parseId accepted overflow, empty, or negative");
    }
    for (std::size_t i = 0; i < iterations; ++i) {
        const auto s = randomString(64, true);
        const auto backend = backends[i % backends.size()];

        const auto upstream = upstreamPackageVersion(s, backend);
        if (upstream.size() > s.size()) {
            throw std::runtime_error("upstreamPackageVersion grew input for backend=" + std::string(backend) +
                                     " input=" + s + " first=" + upstream);
        }
        // For hyphen-free upstream versions with optional epoch and packaging revision, stripping is idempotent.
        if (upstream.find('-') == std::string::npos && upstreamPackageVersion(upstream, backend) != upstream) {
            throw std::runtime_error("upstreamPackageVersion not idempotent on hyphen-free upstream for backend=" +
                                     std::string(backend) + " input=" + s + " first=" + upstream);
        }

        if (validPackageName(s, backend)) {
            const auto cmd = packageQueryCommand(backend, {s});
            if (cmd.empty()) {
                throw std::runtime_error("packageQueryCommand returned empty for valid package on " +
                                         std::string(backend));
            }
        }
        const auto osMap = parseOsRelease(s);
        static_cast<void>(parsePackageVersionsOutput(s, backend, {"pkg-a", "pkg-b"}));
        static_cast<void>(parseRunnerCapabilitiesOutput(s));
        static_cast<void>(parseCpuListCount(s));
        if (const auto parsedId = parseId(s)) {
            if (parseId(std::to_string(*parsedId)) != parsedId) {
                throw std::runtime_error("parseId round-trip mismatch for: " + s);
            }
        }
        if (const auto parsedKey = parsePriorityKey(s)) {
            if (parsePriorityKey(formatPriorityKey(*parsedKey)) != parsedKey) {
                throw std::runtime_error("parsePriorityKey round-trip mismatch for: " + s);
            }
        }
        static_cast<void>(parseJobKey(s));
        static_cast<void>(parsePositiveSize(s));
        static_cast<void>(parseCpuPercent(s));
        if (validExtraEnvName(s)) {
            static constexpr std::string_view denied[] = {
                "BASH_ENV", "ENV", "IFS", "SHELLOPTS", "BASHOPTS", "LD_PRELOAD", "LD_AUDIT",
                "LD_LIBRARY_PATH", "PYTHONSTARTUP", "PYTHONPATH", "SSL_CERT_FILE", "SEEDDESK_APP_REPOSITORIES",
            };
            for (const auto& bad : denied) {
                if (s == bad) {
                    throw std::runtime_error("validExtraEnvName accepted denied variable: " + s);
                }
            }
        }
        static_cast<void>(validCacheName(s));
        static_cast<void>(validServerAlias(s));
        static_cast<void>(isFullCommit(s));
        static_cast<void>(isLocalOnlyDependencyJob(s, "check", s));
        static_cast<void>(workspaceOwnerTag(std::filesystem::path(s)));
        static_cast<void>(isWithin(std::filesystem::path(s), dir.path));
        try {
            static_cast<void>(parseHistoryRow(s));
        } catch (const std::exception&) {
        }
        const auto usageRep = parseFinalUsageReport(s);
        if (usageRep.oomCeilingReached() && (usageRep.oomLocal <= 0 || usageRep.oomKill <= 0)) {
            throw std::runtime_error("parseFinalUsageReport oomCeilingReached inconsistent");
        }
        const auto escaped = escapeSystemdExecArg(s);
        const std::size_t dollarCount = static_cast<std::size_t>(std::count(s.begin(), s.end(), '$'));
        if (escaped.size() != s.size() + dollarCount) {
            throw std::runtime_error("escapeSystemdExecArg length mismatch");
        }
        const auto tag = shortHash(s);
        if (remoteSlicePrefix(s.substr(0, std::min<std::size_t>(s.size(), 16)), tag).empty() ||
            remoteGitRef(tag, i, s.substr(0, std::min<std::size_t>(s.size(), 16))).rfind("refs/sds/", 0) != 0) {
            throw std::runtime_error("remoteSlicePrefix / remoteGitRef violated naming invariant");
        }
        try {
            static_cast<void>(matchHostProfile(simHostRequirementsJson(), osMap));
            static_cast<void>(matchHostProfile(s, osMap));
        } catch (const std::exception&) {
        }
        try {
            static_cast<void>(extractGlobalOptions({s, "--max-active", s}));
        } catch (const std::exception&) {
        }

        // shellQuote invariant: output is always non-empty, starts and ends with single quote,
        // and never contains an unescaped NUL-less break outside '\'' escapes.
        if (s.find('\0') == std::string::npos) {
            const auto quoted = shellQuote(s);
            if (quoted.size() < 2 || quoted.front() != '\'' || quoted.back() != '\'') {
                throw std::runtime_error("shellQuote violated quoting invariant for: " + s);
            }
        }

        if (validRelativeSubpath(s)) {
            if (s.empty() || s.front() == '/' || s.find('\0') != std::string::npos || s == ".." ||
                s.find("/../") != std::string::npos ||
                (s.size() >= 3 && s.rfind("/..") == s.size() - 3)) {
                throw std::runtime_error("validRelativeSubpath accepted unsafe path: " + s);
            }
        }

        // cargoTargetLock invariant: never returns trailing slash or "$PWD/" prefix; never crashes.
        const auto cmd = (i % 2 == 0)
            ? ("./scripts/cargo.sh --target-dir \"" + s + "\" clippy --release")
            : s;
        const auto lock = cargoTargetLock(cmd);
        if (!lock.empty() && (lock.back() == '/' || lock.rfind("$PWD/", 0) == 0)) {
            throw std::runtime_error("cargoTargetLock returned unnormalized lock: " + lock);
        }

        std::istringstream probeIn(s);
        try {
            static_cast<void>(Runner::parseResourceProbeOutput(probeIn, {"/tmp"}));
        } catch (const std::exception&) {
            // Expected on malformed probe text; must never crash or invoke UB.
        }
    }

    for (std::size_t i = 0; i < std::min<std::size_t>(iterations / 4, 80); ++i) {
        const auto f = dir.path / ("torn-" + std::to_string(i));
        {
            std::ofstream out(f, std::ios::binary);
            out << randomString(256, i % 2 == 0);
        }
        try {
            static_cast<void>(loadStandaloneConfigFile(f));
        } catch (const std::exception&) {
        }
        try {
            static_cast<void>(loadServersConfigFile(f, false));
        } catch (const std::exception&) {
        }
        try {
            static_cast<void>(loadProofs(f.string()));
        } catch (const std::exception&) {
        }
        std::vector<TestRun> runs;
        try {
            loadHistoryFile(f, runs);
        } catch (const std::exception&) {
        }
    }

    SimCluster ipcCluster("parser-ipc-" + std::to_string(seed),
                          [](const std::string& msg) { throw std::runtime_error(msg); });
    SimRunnerSpec localSpec;
    localSpec.address = "local";
    localSpec.cpus = 8;
    localSpec.targetPct = 80.0f;
    localSpec.ramBytes = 16'000 * mib;
    localSpec.diskBytes = 50'000 * mib;
    localSpec.diskPath = ipcCluster.wsRoot.string();
    localSpec.fs = "ext4:1";
    ipcCluster.init({localSpec}, 2, "ipc.sock", "sdsjobs", std::chrono::hours(1), false);
    auto& service = *ipcCluster.service;
    std::thread loop([&] { service.run(); });

    const std::vector<nlohmann::json> adversarialPayloads{
        nlohmann::json::object(),
        nlohmann::json::array(),
        nlohmann::json(42),
        nlohmann::json("not-an-object"),
        {{"command", 123}},
        {{"command", ""}},
        {{"command", "no-such-command"}},
        {{"command", "status"}, {"id", "bad-id"}},
        {{"command", "status"}, {"id", 999999}},
        {{"command", "cancel"}},
        {{"command", "cancel"}, {"id", -5}},
        {{"command", "cancel"}, {"id", "abc"}},
        {{"command", "prioritize"}},
        {{"command", "prioritize"}, {"updates", "not-an-array"}},
        {{"command", "prioritize"}, {"updates", nlohmann::json::array({nlohmann::json::object()})}},
        {{"command", "prioritize"}, {"updates", nlohmann::json::array({{{"id", 0}, {"priority", 1}}})}},
        {{"command", "prioritize"}, {"id", 99999}, {"priority", "bogus"}},
        {{"command", "prioritize"}, {"id", 99999}, {"priority", nlohmann::json::array({1, "bad"})}},
        {{"command", "prioritize"}, {"id", 99999}, {"queue", "../bad queue!"}},
        {{"command", "prioritize"}, {"top", 99999}},
        {{"command", "stop-jobs"}},
        {{"command", "stop-jobs"}, {"id", 99999}, {"jobs", "not-a-list"}},
        {{"command", "stop-jobs"}, {"id", 99999}, {"jobs", nlohmann::json::array({"j1"})}},
        {{"command", "read-log"}},
        {{"command", "read-log"}, {"id", 99999}, {"job", "missing"}, {"max_bytes", 999999999}},
        {{"command", "fetch-artifacts"}},
        {{"command", "fetch-artifacts"}, {"id", 99999}, {"job", "j"}, {"dest", "../escape"}},
        {{"command", "why-waiting"}},
        {{"command", "why-waiting"}, {"job", "nonexistent"}},
        {{"command", "drain"}, {"runner", "no-such-runner"}},
        {{"command", "resume"}, {"runner", "no-such-runner"}},
        {{"command", "submit"}},
        {{"command", "submit"}, {"worktree", "/nonexistent/path"}, {"base", "deadbeef"}},
        {{"command", "submit"}, {"worktree", "/nonexistent/path"}, {"priority", nlohmann::json(std::vector<int>(40, 1))}},
        {{"command", "submit"}, {"worktree", "/nonexistent/path"}, {"queue", "../evil"}},
        {{"command", "submit"}, {"worktree", "/nonexistent/path"}, {"job_specs", "not-an-array"}},
        {{"command", "run"}},
        {{"command", "run"}, {"workdir", "/nonexistent"}, {"exec", "true"}, {"kind", "invalid"}},
        {{"command", "run"}, {"workdir", "/nonexistent"}, {"exec", "true"}, {"cache", "../escape"}},
        {{"command", "status"}, {"id", nullptr}},
        {{"command", "prioritize"}, {"updates", nlohmann::json::array({{{"id", "x"}, {"priority", nullptr}}})}},
        {{"command", "stop-jobs"}, {"id", 99999}, {"jobs", nlohmann::json::array({123, nullptr})}},
        {{"command", "submit"}, {"worktree", 42}, {"jobs", nullptr}, {"dirty", "yes"}},
        {{"command", "run"}, {"workdir", nullptr}, {"exec", 123}, {"env", "not-an-object"}},
        {{"command", "fetch-artifacts"}, {"id", nullptr}, {"job", 99}, {"dest", nullptr}},
        {{"command", "drain"}, {"runner", 123}},
        {{"command", "resume"}, {"runner", nullptr}},
        {{"command", "why-waiting"}, {"job", nullptr}},
        {{"command", "status"}, {"id", std::string("\xff\xfe\x80", 3)}},
    };

    try {
        for (const auto& payload : adversarialPayloads) {
            const auto reply = service.answer(payload, nullptr);
            if (!reply.is_object() || !reply.contains("done")) {
                throw std::runtime_error("Service::answer returned non-protocol JSON for payload " +
                                         payload.dump(-1, ' ', false, nlohmann::json::error_handler_t::replace) +
                                         ": " + reply.dump(-1, ' ', false, nlohmann::json::error_handler_t::replace));
            }
            static_cast<void>(reply.dump(-1, ' ', false, nlohmann::json::error_handler_t::replace));
        }
        const std::array<const char*, 9> cmds{"status", "cancel", "prioritize", "stop-jobs", "read-log",
                                              "fetch-artifacts", "why-waiting", "submit", "run"};
        for (std::size_t i = 0; i < std::min<std::size_t>(iterations / 2, 200); ++i) {
            nlohmann::json msg{{"command", cmds[rng() % cmds.size()]}};
            if (rng() % 2 == 0) {
                msg["id"] = (rng() % 2 == 0) ? nlohmann::json(rng() % 50) : nlohmann::json(randomString(12, false));
            }
            if (rng() % 2 == 0) {
                msg["job"] = randomString(20, false);
            }
            if (rng() % 3 == 0) {
                msg["queue"] = randomString(20, false);
            }
            if (rng() % 3 == 0) {
                msg["priority"] = (rng() % 2 == 0)
                    ? nlohmann::json::array({0, static_cast<int>(rng() % 200) - 100})
                    : nlohmann::json(randomString(12, false));
            }
            if (rng() % 3 == 0) {
                msg["dest"] = randomString(24, false);
            }
            const auto reply = service.answer(msg, nullptr);
            if (!reply.is_object() || !reply.contains("done")) {
                throw std::runtime_error("Service::answer returned malformed reply for random payload " + msg.dump() +
                                         ": " + reply.dump());
            }
        }
    } catch (...) {
        service.answer({{"command", "drain"}}, nullptr);
        loop.join();
        throw;
    }
    service.answer({{"command", "drain"}}, nullptr);
    loop.join();
}
