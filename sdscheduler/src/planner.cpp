#include "src/planner.hpp"
#include "src/host.hpp"
#include "src/storage.hpp"
#include "src/proof_store.hpp"

#include <algorithm>
#include <cmath>
#include <iomanip>
#include <iostream>
#include <limits>
#include <queue>
#include <random>
#include <set>
#include <sstream>
#include <stdexcept>
#include <unordered_set>

namespace {

constexpr char resourceProbe[] = R"sh(
set -eu
cpu_group=$1
shift

cpu_snapshot() {
    printf 'sample\n'
    awk '
        /^cpu[0-9]+ / {
            total = 0
            for (i = 2; i <= 9; ++i) total += $i
            printf "pcpu %s %.0f %.0f\n", substr($1, 4), total, $5 + $6
        }
        /^cpu / {
            total = 0
            for (i = 2; i <= 9; ++i) total += $i
            printf "host %.0f %.0f\n", total, $5 + $6
        }
    ' /proc/stat
    if [ -n "$cpu_group" ]; then
        for stats in "$cpu_group"/sds-run-*.service/cpu.stat; do
            [ -r "$stats" ] || continue
            unit=${stats%/cpu.stat}
            unit=${unit##*/}
            run=${unit#sds-run-}
            run=${run%.service}
            while read -r key value; do
                if [ "$key" = usage_usec ]; then
                    printf 'job %s %s\n' "$run" "$value"
                    break
                fi
            done 2>/dev/null < "$stats" || :
        done
    fi
}

# Read effective CPUs from the slice's cgroup (tracks Dedicated Cores dynamically),
# falling back to this process's cgroup, the root cgroup, and finally _NPROCESSORS_ONLN.
cpu_list=
self_group=$(awk -F: '$1 == 0 { print $3; exit }' /proc/self/cgroup 2>/dev/null || :)
for cand in "${cpu_group:+$cpu_group/cpuset.cpus.effective}" \
            "${self_group:+/sys/fs/cgroup$self_group/cpuset.cpus.effective}" \
            /sys/fs/cgroup/cpuset.cpus.effective; do
    if [ -n "$cand" ] && [ -r "$cand" ]; then
        val=$(tr -d '[:space:]' < "$cand" 2>/dev/null || :)
        if [ -n "$val" ]; then
            cpu_list=$val
            break
        fi
    fi
done

cores=$(getconf _NPROCESSORS_ONLN)
ticks_per_second=$(getconf CLK_TCK)
{ cpu_snapshot; sleep 0.25; cpu_snapshot; } | awk -v fallback_cores="$cores" -v cpu_list="$cpu_list" -v hz="$ticks_per_second" '
    BEGIN {
        eff_cores = 0
        if (cpu_list != "") {
            n = split(cpu_list, parts, ",")
            for (i = 1; i <= n; ++i) {
                if (parts[i] ~ /^[0-9]+-[0-9]+$/) {
                    split(parts[i], bounds, "-")
                    for (c = bounds[1] + 0; c <= bounds[2] + 0; ++c) {
                        if (!(c in eff)) { eff[c] = 1; ++eff_cores }
                    }
                } else if (parts[i] ~ /^[0-9]+$/) {
                    c = parts[i] + 0
                    if (!(c in eff)) { eff[c] = 1; ++eff_cores }
                }
            }
        }
    }
    $1 == "sample" { ++sample; next }
    $1 == "host" { total[sample] = $2; idle[sample] = $3; next }
    $1 == "pcpu" {
        c = $2 + 0
        if (c in eff) {
            etotal[sample] += $3
            eidle[sample] += $4
        }
        next
    }
    $1 == "job" && $3 ~ /^[0-9]+$/ {
        if (sample == 1) first[$2] = $3
        if (sample == 2 && $2 in first && $3 >= first[$2]) delta[$2] = $3 - first[$2]
    }
    END {
        if (hz <= 0) exit 1
        if (eff_cores > 0 && (1 in etotal) && (2 in etotal) && (etotal[2] - etotal[1]) > 0) {
            cores = eff_cores
            ticks = etotal[2] - etotal[1]
            idle_ticks = eidle[2] - eidle[1]
        } else {
            if (!(1 in total) || !(2 in total) || fallback_cores <= 0) exit 1
            cores = fallback_cores
            ticks = total[2] - total[1]
            idle_ticks = idle[2] - idle[1]
        }
        if (ticks <= 0) exit 1
        if (idle_ticks < 0) idle_ticks = 0
        if (idle_ticks > ticks) idle_ticks = ticks
        count = 0
        for (run in delta) ++count
        printf "%.6f %d %d\n", cores * idle_ticks / ticks, cores, count
        for (run in delta) printf "%s %.6f\n", run, delta[run] * cores * hz / (ticks * 1000000)
    }'

awk '
    /^MemAvailable:/ { ram = $2 }
    /^MemTotal:/ { total = $2 }
    /^SwapFree:/ { swap = $2 }
    END {
        if (ram == "" || total <= 0 || swap == "") exit 1
        printf "%.0f %.0f %.0f\n", ram * 1024, total * 1024, swap * 1024
    }' /proc/meminfo

# What each run holds now, in RAM (excluding reclaimable inactive file cache so accounting aligns with MemAvailable)
# and in swap: available RAM and free swap already exclude it.
runs=0
memory=
if [ -n "$cpu_group" ]; then
    for group in "$cpu_group"/sds-run-*.service; do
        current=$(cat "$group/memory.current" 2>/dev/null) || continue
        inactive_file=0
        if [ -r "$group/memory.stat" ]; then
            inactive_file=$(awk '$1 == "inactive_file" { print $2; exit }' "$group/memory.stat" 2>/dev/null)
            case "$inactive_file" in ''|*[!0-9]*) inactive_file=0 ;; esac
        fi
        if [ "$current" -gt "$inactive_file" ]; then
            current=$((current - inactive_file))
        else
            current=0
        fi
        swapped=$(cat "$group/memory.swap.current" 2>/dev/null) || swapped=0
        run=${group##*/}
        run=${run#sds-run-}
        run=${run%.service}
        memory="$memory$run $current $swapped
"
        runs=$((runs + 1))
    done
fi
printf '%d\n%s' "$runs" "$memory"

for disk do
    if info=$(df -B1 --output=avail,size -- "$disk" 2>/dev/null) &&
       filesystem=$(stat -f -c '%t:%i' -- "$disk" 2>/dev/null); then
        case "$filesystem" in
            *:0)
                dev_id=$(stat -c '%d' -- "$disk" 2>/dev/null || printf '0')
                filesystem="$filesystem:$dev_id"
                ;;
        esac
        printf '%s\n' "$info" | awk -v filesystem="$filesystem" 'NR == 2 { print ($1 < 0 ? 0 : $1), filesystem, ($2 < 0 ? 0 : $2) }'
    else
        printf '%s\n' -1
    fi
done
)sh";

}

void Runner::init(const char* addr, const std::vector<std::string>& disks, float targetCpuPercentage,
                  std::vector<Run> activeRuns)
{
    if (!(targetCpuPercentage >= 0.0f && targetCpuPercentage <= 100.0f)) {
        throw std::invalid_argument("CPU target must be between 0 and 100 percent");
    }
    this->addr = addr;
    this->disks = disks;
    this->targetCpuPercentage = targetCpuPercentage;
    currentRuns = std::move(activeRuns);
}

void Runner::setTargetCpuPercentage(float value)
{
    if (!(value >= 0.0f && value <= 100.0f)) {
        throw std::invalid_argument("CPU target must be between 0 and 100 percent");
    }
    targetCpuPercentage = value;
}

AvailableResources Runner::parseResourceProbeOutput(std::istream& output, const std::vector<std::string>& disks)
{
    AvailableResources resources{};
    std::size_t measuredRuns;
    if (!(output >> resources.cpu >> resources.cpuCount >> measuredRuns) ||
        resources.cpuCount <= 0 || resources.cpu < 0 || resources.cpu > resources.cpuCount) {
        throw std::runtime_error("Invalid CPU data from resource probe");
    }
    for (std::size_t i = 0; i < measuredRuns; ++i) {
        std::string id;
        double cpu;
        if (!(output >> id >> cpu) || !std::isfinite(cpu) || cpu < 0) {
            throw std::runtime_error("Invalid job CPU data from resource probe");
        }
        resources.countedUsage[id].cpu = cpu;
    }
    if (!(output >> resources.ram >> resources.ramTotal >> resources.swap) ||
        resources.ram < 0 || resources.ram > resources.ramTotal || resources.ramTotal <= 0 ||
        resources.swap < 0) {
        throw std::runtime_error("Invalid memory data from resource probe");
    }
    std::size_t memoryRuns;
    if (!(output >> memoryRuns)) {
        throw std::runtime_error("Invalid job memory data from resource probe");
    }
    for (std::size_t i = 0; i < memoryRuns; ++i) {
        std::string id;
        std::int64_t ram;
        std::int64_t swap;
        if (!(output >> id >> ram >> swap) || ram < 0 || swap < 0) {
            throw std::runtime_error("Invalid job memory data from resource probe");
        }
        resources.countedUsage[id].ram = ram;
        resources.countedUsage[id].swap = swap;
    }
    for (const auto& disk : disks) {
        std::string line;
        while (std::getline(output, line) && line.empty()) {
        }
        std::istringstream fields(line);
        std::int64_t freeBytes = 0;
        if (!(fields >> freeBytes)) {
            throw std::runtime_error("Invalid disk data from resource probe for " + disk);
        }
        if (freeBytes >= 0) {
            std::string filesystem;
            if (!(fields >> filesystem)) {
                throw std::runtime_error("Missing filesystem identity for " + disk);
            }
            std::int64_t totalBytes = 0;
            if (fields >> totalBytes) {
                if (totalBytes < 0) {
                    throw std::runtime_error("Invalid filesystem capacity for " + disk);
                }
            }
            resources.disk.emplace(disk, DiskSpace{freeBytes, std::move(filesystem), totalBytes});
        }
    }
    return resources;
}

AvailableResources Runner::getAvailableRawResources(const std::string& cpuCgroup,
                                                    const std::vector<std::string>& probeDisks) const
{
    std::vector<std::string> command{"env", "LC_ALL=C", "sh", "-c", resourceProbe, "resource-probe", cpuCgroup};
    command.insert(command.end(), probeDisks.begin(), probeDisks.end());
    std::istringstream output(probeOutput(addr, command, 10));
    return parseResourceProbeOutput(output, probeDisks);
}

AvailableResources Runner::getAvailableRawResources(const std::string& cpuCgroup) const
{
    return getAvailableRawResources(cpuCgroup, disks);
}

Clock::time_point nextSampleTime(Clock::time_point start, Clock::time_point sampledAt,
                                 Clock::duration interval) noexcept
{
    const auto scheduled = start + interval;
    if (scheduled > sampledAt) {
        return scheduled;
    }
    return sampledAt + std::chrono::milliseconds(50);
}

bool isSampleFresh(Clock::time_point now, Clock::time_point sampledAt, Clock::duration elapsed,
                   Clock::duration interval) noexcept
{
    const auto maxAge = std::max(2 * interval, elapsed + interval + std::chrono::seconds(1));
    return now - sampledAt <= maxAge;
}

RunnerBudget Runner::getAvailableResources(const AvailableResources& raw, Clock::time_point plannedAt,
                                           const std::vector<Run>& additionalRuns) const
{
    const double cpuLimit = raw.cpuCount * (targetCpuPercentage / 100.0);
    // Any run present in raw.countedUsage that is no longer active has already exited,
    // yet its CPU is still included in busyCores until the next probe sample arrives.
    std::unordered_set<std::string_view> activeIds;
    activeIds.reserve(currentRuns.size() + additionalRuns.size());
    for (const auto& run : currentRuns) {
        activeIds.insert(run.id);
    }
    for (const auto& run : additionalRuns) {
        activeIds.insert(run.id);
    }
    double finishedCpu = 0.0;
    for (const auto& [id, usage] : raw.countedUsage) {
        if (usage.cpu && activeIds.count(id) == 0) {
            finishedCpu += *usage.cpu;
        }
    }
    const double busyCores = std::max(0.0, (raw.cpuCount - raw.cpu) - finishedCpu);
    RunnerBudget budget{plannedAt, cpuLimit - busyCores, cpuLimit, raw.ram, raw.ramTotal, {}, {}};
    budget.peak = raw.ram;
    budget.peakTotal = raw.ramTotal;
    for (const auto& [path, disk] : raw.disk) {
        const auto [position, inserted] = budget.filesystems.try_emplace(
            disk.filesystem, DiskBudget{path, disk.freeBytes, disk.totalBytes});
        if (!inserted) {
            position->second.freeBytes = std::min(position->second.freeBytes, disk.freeBytes);
            if (disk.totalBytes > 0) {
                position->second.totalBytes = position->second.totalBytes > 0
                    ? std::min(position->second.totalBytes, disk.totalBytes)
                    : disk.totalBytes;
            }
        }
    }
    const auto reserve = [&](const Run& run) {
        const auto sample = raw.countedUsage.find(run.id);
        budget.reserve(run, sample == raw.countedUsage.end() ? RunUsage{} : sample->second);
    };
    for (const auto& run : currentRuns) {
        reserve(run);
    }
    for (const auto& run : additionalRuns) {
        if (std::none_of(currentRuns.begin(), currentRuns.end(), [&](const auto& current) {
            return current.id == run.id;
        })) {
            reserve(run);
        }
    }
    return budget;
}

void RunnerSampler::sampleLoop()
{
    std::unique_lock lock(mutex);
    while (!stopping) {
        const auto group = cpuCgroup;
        const auto probeDisks = runner.getDisks();
        lock.unlock();
        const auto start = Clock::now();
        ResourceSample sample{};
        try {
            sample.resources = runner.getAvailableRawResources(group, probeDisks);
        } catch (...) {
            sample.error = std::current_exception();
        }
        sample.sampledAt = Clock::now();
        sample.elapsed = sample.sampledAt - start;
        const auto next = nextSampleTime(start, sample.sampledAt, interval);

        lock.lock();
        latestSample = std::move(sample);
        changed.notify_all();
        if (const auto wakeup = executionWakeup.lock()) {
            // The execution wait predicate reads the latest sample with its own mutex held.
            lock.unlock();
            {
                const std::lock_guard notifyLock(wakeup->mutex);
                wakeup->changed.notify_one();
            }
            lock.lock();
        }
        changed.wait_until(lock, next, [this] { return stopping; });
    }
}

RunnerSampler::RunnerSampler(Runner runner)
    : runner(std::move(runner)), worker([this] { sampleLoop(); })
{
}

RunnerSampler::RunnerSampler(Runner runner, std::optional<ResourceSample> manualSample)
    : runner(std::move(runner)), latestSample(std::move(manualSample)), manualMode(true)
{
}

RunnerSampler::~RunnerSampler()
{
    {
        const std::lock_guard lock(mutex);
        stopping = true;
    }
    changed.notify_all();
    if (worker.joinable()) {
        worker.join();
    }
}

void RunnerSampler::monitorCpuCgroup(const std::string& path, const std::shared_ptr<ExecutionWakeup>& wakeup)
{
    const std::lock_guard lock(mutex);
    cpuCgroup = path;
    executionWakeup = wakeup;
}

void RunnerSampler::updateTargetCpuPercentage(float value)
{
    const std::lock_guard lock(mutex);
    runner.setTargetCpuPercentage(value);
}

void RunnerSampler::updateDisks(std::vector<std::string> newDisks)
{
    const std::lock_guard lock(mutex);
    runner.setDisks(std::move(newDisks));
}

RunnerCapabilities RunnerSampler::getCapabilities() const
{
    return *getCapabilitiesPtr();
}

std::shared_ptr<const RunnerCapabilities> RunnerSampler::getCapabilitiesPtr() const
{
    const std::lock_guard lock(mutex);
    return runner.getCapabilitiesPtr();
}

void RunnerSampler::setCapabilities(RunnerCapabilities value)
{
    std::shared_ptr<const RunnerCapabilities> previous;
    {
        const std::lock_guard lock(mutex);
        previous = runner.getCapabilitiesPtr();
        runner.setCapabilities(std::move(value));
    }
    previous.reset();
}

void RunnerSampler::setSample(std::optional<ResourceSample> sample)
{
    std::shared_ptr<ExecutionWakeup> wakeup;
    {
        const std::lock_guard lock(mutex);
        latestSample = std::move(sample);
        wakeup = executionWakeup.lock();
    }
    changed.notify_all();
    if (wakeup) {
        {
            const std::lock_guard notifyLock(wakeup->mutex);
            wakeup->changed.notify_one();
        }
    }
}

ResourceSample RunnerSampler::waitForFirstSample()
{
    std::unique_lock lock(mutex);
    changed.wait(lock, [this] { return latestSample.has_value(); });
    return *latestSample;
}

std::optional<ResourceSample> RunnerSampler::getFreshSample() const
{
    const std::lock_guard lock(mutex);
    if (!latestSample) {
        return std::nullopt;
    }
    if (!manualMode && !isSampleFresh(Clock::now(), latestSample->sampledAt, latestSample->elapsed, interval)) {
        return std::nullopt;
    }
    return latestSample;
}

std::exception_ptr RunnerSampler::latestError() const
{
    const std::lock_guard lock(mutex);
    if (!latestSample) {
        return nullptr;
    }
    return latestSample->error;
}

bool CpuWait::canStart(const std::vector<Run>& active, Clock::time_point now)
{
    if (!sampler) {
        return false;
    }
    const auto sample = sampler->getFreshSample();
    if (!sample || sample->sampledAt <= sampledAt) {
        return false;
    }
    sampledAt = sample->sampledAt;
    if (sample->error) {
        return false;
    }
    if (wakeOnAnyFreshSample) {
        return true;
    }
    const auto budget = sampler->getRunner().getAvailableResources(sample->resources, now, active);
    return budget.cpu >= minimumCpu ||
        (minimumSustainedCpu > 0.0 && budget.cpuLimit > 0.0 &&
         budget.activeSustainedCpu <= budget.cpuLimit * 0.20 &&
         budget.sustainedFreeCpu() >= minimumSustainedCpu);
}

std::map<std::string, DiskBudget>::const_iterator chooseDisk(const RunnerBudget& budget, std::int64_t bytes,
                                                             const std::optional<BackfillReservation>& reservation)
{
    auto best = budget.filesystems.end();
    for (auto disk = budget.filesystems.begin(); disk != budget.filesystems.end(); ++disk) {
        const auto freeBytes = disk->second.freeBytes;
        if (freeBytes < bytes) {
            continue;
        }
        if (reservation && disk->first == reservation->filesystem && freeBytes - bytes < reservation->diskBytes) {
            continue;
        }
        if (best == budget.filesystems.end() || freeBytes > best->second.freeBytes) {
            best = disk;
        }
    }
    return best;
}

std::optional<BackfillReservation> earliestStart(RunnerBudget& budget, const RunEstimate& estimate,
                                                 const std::string& filesystem)
{
    std::sort(budget.releases.begin(), budget.releases.end(),
              [](const auto& left, const auto& right) { return left.at < right.at; });
    auto cpu = budget.cpu;
    auto ram = budget.ram;
    auto peak = budget.peak;
    auto release = budget.releases.begin();
    while (release != budget.releases.end()) {
        const auto at = release->at;
        do {
            cpu = std::min(budget.cpuLimit, cpu + release->cpu);
            ram = std::min(budget.ramTotal, ram + release->ram);
            peak = std::min(budget.peakTotal, peak + release->peak);
            ++release;
        } while (release != budget.releases.end() && release->at == at);
        if (cpu >= estimate.cpu_avg && ram >= estimate.ram_avg && peak >= estimate.ram_peak) {
            return BackfillReservation{at, cpu - estimate.cpu_avg, ram - estimate.ram_avg, peak - estimate.ram_peak,
                                       filesystem, estimate.disk_peak.value_or(0)};
        }
    }
    return std::nullopt;
}

void Scheduler::moveFieldsFrom(Scheduler&& other) noexcept
{
    testCases = std::move(other.testCases);
    estimatesByRunner = std::move(other.estimatesByRunner);
    runners = std::move(other.runners);
    proofs = std::move(other.proofs);
    historyPath = std::move(other.historyPath);
    historyStore = std::move(other.historyStore);
    latestHostRequirementsHash = std::move(other.latestHostRequirementsHash);
    hostRequirementsByHash = std::move(other.hostRequirementsByHash);
    hostRequirementsOrder = std::move(other.hostRequirementsOrder);
    hostProfilesByHash = std::move(other.hostProfilesByHash);
}

Scheduler::Scheduler(Scheduler&& other) noexcept
{
    const std::lock_guard lock(other.runnersMutex);
    moveFieldsFrom(std::move(other));
}

Scheduler& Scheduler::operator=(Scheduler&& other) noexcept
{
    if (this != &other) {
        std::scoped_lock lock(runnersMutex, other.runnersMutex);
        moveFieldsFrom(std::move(other));
    }
    return *this;
}

std::vector<std::shared_ptr<RunnerSampler>> Scheduler::snapshotRunners() const
{
    const std::lock_guard lock(runnersMutex);
    return runners;
}

std::shared_ptr<RunnerSampler> Scheduler::findRunner(const std::string& address) const
{
    const std::lock_guard lock(runnersMutex);
    for (const auto& sampler : runners) {
        if (sampler && sampler->getRunner().getAddress() == address) {
            return sampler;
        }
    }
    return nullptr;
}

void Scheduler::estimate(const std::string& id, const TestCase& job)
{
    for (const auto& sampler : snapshotRunners()) {
        const auto& runner = sampler->getRunner().getAddress();
        estimatesByRunner[runner][id] =
            estimateDemand(job, runner, historyStore ? historyStore->defaultJobMemoryLimit() : defaultJobMemoryLimitBytes);
    }
}

void Scheduler::init(const std::filesystem::path& historyPath, Proofs proofs, SampledRunners initialRunners)
{
    this->historyPath = historyPath;
    this->proofs = std::move(proofs);
    if (!historyStore) {
        historyStore = std::make_shared<HistoryStore>();
    }
    historyStore->loadAll(historyPath);
    std::vector<std::shared_ptr<RunnerSampler>> converted;
    converted.reserve(initialRunners.size());
    for (auto& sampler : initialRunners) {
        if (sampler) {
            converted.emplace_back(std::move(sampler));
        }
    }
    const std::lock_guard lock(runnersMutex);
    runners = std::move(converted);
}

// Adds unknown jobs with disk history and refreshes mutable metadata (e.g. kind, privateScratch,
// hostNeeds, workspaceLock) on known non-ad-hoc jobs while preserving history so branch updates
// take effect without restarting.
// Ad-hoc runs never overwrite real job definitions or share history across requests.
std::size_t Scheduler::addTestCases(const TestCases& jobs)
{
    TestCases added;
    for (const auto& [id, testCase] : jobs) {
        if (historyStore && !testCase.adHoc) {
            historyStore->noteDeclaredJobMemoryLimit(id, testCase.memoryLimit);
        }
        const auto existing = testCases.find(id);
        if (existing == testCases.end()) {
            auto& job = added[id];
            job = testCase;
            job.pastRuns.clear();
        } else if (!testCase.adHoc && !existing->second.adHoc) {
            auto pastRuns = std::move(existing->second.pastRuns);
            existing->second = testCase;
            existing->second.pastRuns = std::move(pastRuns);
            estimate(id, existing->second);
        }
    }
    for (auto& [id, job] : added) {
        if (job.adHoc) {
            job.pastRuns.clear();
        } else if (historyStore) {
            job.pastRuns = historyStore->copyJobRuns(id);
        }
        const auto& stored = testCases.emplace(id, std::move(job)).first->second;
        estimate(id, stored);
    }
    return added.size();
}

void Scheduler::recordRun(const std::string& jobId, const std::string& runner, const TestRun& run)
{
    if (historyStore) {
        historyStore->recordRun(jobId, runner, run);
    }
    const auto job = testCases.find(jobId);
    if (job != testCases.end()) {
        job->second.pastRuns[runner].push_back(run);
        estimate(jobId, job->second);
    }
}

void Scheduler::recordProof(const std::string& path, const JobKey& key)
{
    if (proofs.count(key) == 0) {
        if (ProofLines(path).append(formatJobKey(key)).trimmed) {
            // The file dropped its oldest lines; the proofs held are what it holds now.
            proofs = loadProofs(path);
        }
        proofs.insert(key);
    }
}

std::optional<double> Scheduler::expectedDuration(const std::string& id, const std::string& address) const
{
    const auto est = expectedEstimate(id, address);
    return est ? std::optional<double>(est->duration_seconds) : std::nullopt;
}

std::optional<RunEstimate> Scheduler::expectedEstimate(const std::string& id, const std::string& address) const
{
    const auto runner = estimatesByRunner.find(address);
    if (runner == estimatesByRunner.end()) {
        return std::nullopt;
    }
    const auto estimate = runner->second.find(id);
    if (estimate == runner->second.end() || !estimate->second) {
        return std::nullopt;
    }
    return estimate->second;
}

std::optional<RunEstimate> Scheduler::expectedAdHocEstimate(const TestCase& tc, const std::string& address) const
{
    const std::int64_t defaultLimit = historyStore ? historyStore->defaultJobMemoryLimit() : defaultJobMemoryLimitBytes;
    if (historyStore && !tc.historyKey.empty()) {
        auto withHistory = tc;
        withHistory.pastRuns = historyStore->copyJobRuns(tc.historyKey);
        return estimateDemand(withHistory, address, defaultLimit);
    }
    return estimateDemand(tc, address, defaultLimit);
}

// The runners in their configured order, this PC first.
std::vector<std::string> Scheduler::runnerAddresses() const
{
    std::vector<std::string> addresses;
    for (const auto& sampler : snapshotRunners()) {
        addresses.push_back(sampler->getRunner().getAddress());
    }
    return addresses;
}

std::optional<AvailableResources> Scheduler::resources(const std::string& address) const
{
    if (const auto sampler = findRunner(address)) {
        const auto sample = sampler->getFreshSample();
        if (sample && !sample->error) {
            return sample->resources;
        }
    }
    return std::nullopt;
}

std::exception_ptr Scheduler::latestSampleError(const std::string& address) const
{
    if (const auto sampler = findRunner(address)) {
        return sampler->latestError();
    }
    return nullptr;
}

void Scheduler::monitorCpuCgroup(const std::string& address, const std::string& path,
                                 const std::shared_ptr<ExecutionWakeup>& wakeup) const
{
    if (const auto sampler = findRunner(address)) {
        sampler->monitorCpuCgroup(path, wakeup);
    }
}

void Scheduler::prioritizeQueue(std::deque<QueueItem>& queue) const
{
    if (queue.size() < 2) {
        return;
    }

    const auto count = queue.size();
    std::unordered_map<JobKey, std::size_t, JobKeyHash> positions;
    positions.reserve(count);
    std::vector<double> durations(count, 0.0);
    for (std::size_t i = 0; i < count; ++i) {
        const auto& item = queue[i];
        positions.emplace(item.jobKey, i);
        for (const auto& [runner, estimates] : estimatesByRunner) {
            const auto estimate = estimates.find(item.testCaseId);
            if (estimate != estimates.end() && estimate->second) {
                durations[i] = std::max(durations[i], estimate->second->duration_seconds);
            }
        }
    }

    std::vector<std::size_t> prerequisites(count, 0);
    std::vector<std::vector<std::size_t>> dependents(count);
    for (std::size_t i = 0; i < count; ++i) {
        for (const auto& dependency : queue[i].dependencies) {
            const auto position = positions.find(dependency.jobKey);
            if (position != positions.end() && position->second != i) {
                dependents[position->second].push_back(i);
                ++prerequisites[i];
            }
        }
    }

    // Kahn's order first, to find a cycle and to compute the ranks from the end backwards.
    std::vector<std::size_t> topological;
    topological.reserve(count);
    {
        auto remaining = prerequisites;
        std::vector<std::size_t> ready;
        for (std::size_t i = 0; i < count; ++i) {
            if (remaining[i] == 0) {
                ready.push_back(i);
            }
        }
        while (!ready.empty()) {
            const auto index = ready.back();
            ready.pop_back();
            topological.push_back(index);
            for (const auto dependent : dependents[index]) {
                if (--remaining[dependent] == 0) {
                    ready.push_back(dependent);
                }
            }
        }
    }
    if (topological.size() != count) {
        throw std::invalid_argument("Test job dependency cycle in queue");
    }

    // Rank = own duration + max dependent rank (longest waiting chain), so short builds blocking
    // long chains start early for parallelism.
    // Ties break by total work behind the job, then earlier selection.
    std::vector<double> rank(count, 0.0);
    std::vector<double> behind(count, 0.0);
    for (auto position = topological.rbegin(); position != topological.rend(); ++position) {
        const auto index = *position;
        double longest = 0.0;
        double work = 0.0;
        for (const auto dependent : dependents[index]) {
            longest = std::max(longest, rank[dependent]);
            work += durations[dependent];
        }
        rank[index] = durations[index] + longest;
        behind[index] = work;
    }
    const auto lowerPriority = [&](std::size_t left, std::size_t right) {
        if (queue[left].passOrder != queue[right].passOrder) {
            return queue[left].passOrder > queue[right].passOrder;
        }
        if (rank[left] != rank[right]) {
            return rank[left] < rank[right];
        }
        if (behind[left] != behind[right]) {
            return behind[left] < behind[right];
        }
        return left > right;
    };
    std::priority_queue<std::size_t, std::vector<std::size_t>, decltype(lowerPriority)> ready(lowerPriority);
    for (std::size_t i = 0; i < count; ++i) {
        if (prerequisites[i] == 0) {
            ready.push(i);
        }
    }

    std::vector<std::size_t> order;
    order.reserve(count);
    while (!ready.empty()) {
        const auto index = ready.top();
        ready.pop();
        order.push_back(index);
        for (const auto dependent : dependents[index]) {
            if (--prerequisites[dependent] == 0) {
                ready.push(dependent);
            }
        }
    }

    std::deque<QueueItem> ordered(count);
    for (std::size_t i = 0; i < count; ++i) {
        ordered[i] = std::move(queue[order[i]]);
    }
    queue.swap(ordered);
}

std::optional<std::int64_t> Scheduler::expectedDiskPeak(const std::string& id, const std::string& address) const
{
    if (const auto estimate = expectedEstimate(id, address)) {
        return estimate->disk_peak;
    }
    return std::nullopt;
}

std::optional<LocalExecutionDisk> Scheduler::selectExecutionDisk(const std::string& address,
                                                                 const std::vector<Run>& activeRuns,
                                                                 std::int64_t requiredCapacityBytes) const
{
    const auto sampler = findRunner(address);
    if (!sampler) {
        return std::nullopt;
    }
    const auto& runner = sampler->getRunner();
    const bool local = address == "local";
    const auto sample = sampler->getFreshSample();
    if (!sample || sample->error) {
        return std::nullopt;
    }
    const auto budget = runner.getAvailableResources(sample->getResources(), Clock::now(), activeRuns);
    auto best = budget.filesystems.end();
    const auto diskCapacity = [&](const DiskBudget& db) -> std::uintmax_t {
        if (db.totalBytes > 0) {
            return static_cast<std::uintmax_t>(db.totalBytes);
        }
        if (local) {
            std::error_code ec;
            const auto info = std::filesystem::space(db.path, ec);
            if (!ec) {
                return info.capacity;
            }
        }
        return std::numeric_limits<std::uintmax_t>::max();
    };
    for (auto it = budget.filesystems.begin(); it != budget.filesystems.end(); ++it) {
        const auto cap = diskCapacity(it->second);
        if (requiredCapacityBytes > 0 && cap < static_cast<std::uintmax_t>(requiredCapacityBytes)) {
            continue;
        }
        if (best == budget.filesystems.end() || it->second.freeBytes > best->second.freeBytes) {
            best = it;
        }
    }
    if (best == budget.filesystems.end()) {
        best = chooseDisk(budget, 0, std::nullopt);
    }
    if (best == budget.filesystems.end()) {
        return std::nullopt;
    }
    return LocalExecutionDisk{best->second.path, best->first, budget.cpuLimit, budget.ramTotal, budget.peakTotal,
                              diskCapacity(best->second)};
}

double Scheduler::cpuLimit(const std::string& address) const
{
    if (const auto sampler = findRunner(address)) {
        const auto& runner = sampler->getRunner();
        const auto sample = sampler->waitForFirstSample();
        return runner.getAvailableResources(sample.getResources(), Clock::now()).cpuLimit;
    }
    throw std::runtime_error("No runner " + address + " is available");
}

std::optional<RunnerCapabilities> Scheduler::capabilities(const std::string& address) const
{
    if (const auto caps = capabilitiesPtr(address)) {
        return *caps;
    }
    return std::nullopt;
}

std::shared_ptr<const RunnerCapabilities> Scheduler::capabilitiesPtr(const std::string& address) const
{
    if (const auto sampler = findRunner(address)) {
        return sampler->getCapabilitiesPtr();
    }
    return nullptr;
}

bool Scheduler::hasRunner(const std::string& address) const
{
    return findRunner(address) != nullptr;
}

void Scheduler::eraseRunnerHostProfiles(const std::string& address)
{
    for (auto& [hash, profiles] : hostProfilesByHash) {
        static_cast<void>(hash);
        profiles.erase(address);
    }
}

void Scheduler::addOrUpdateRunner(std::unique_ptr<RunnerSampler> sampler)
{
    if (!sampler) {
        return;
    }
    std::shared_ptr<RunnerSampler> shared(std::move(sampler));
    const auto address = shared->getRunner().getAddress();
    std::shared_ptr<RunnerSampler> replacedOld;
    {
        const std::lock_guard lock(runnersMutex);
        bool replaced = false;
        for (auto& existing : runners) {
            if (existing->getRunner().getAddress() == address) {
                replacedOld = std::move(existing);
                existing = std::move(shared);
                replaced = true;
                break;
            }
        }
        if (!replaced) {
            runners.push_back(std::move(shared));
        }
    }
    // Destroy any replaced sampler outside runnersMutex so ~RunnerSampler()'s worker.join() never stalls readers.
    replacedOld.reset();
    eraseRunnerHostProfiles(address);
    auto& runnerEstimates = estimatesByRunner[address];
    for (const auto& [id, job] : testCases) {
        runnerEstimates[id] = estimateDemand(job, address);
    }
}

std::shared_ptr<RunnerSampler> Scheduler::detachRunner(const std::string& address)
{
    std::shared_ptr<RunnerSampler> removed;
    {
        const std::lock_guard lock(runnersMutex);
        const auto it = std::find_if(runners.begin(), runners.end(), [&](const auto& sampler) {
            return sampler->getRunner().getAddress() == address;
        });
        if (it == runners.end()) {
            return nullptr;
        }
        removed = std::move(*it);
        runners.erase(it);
    }
    eraseRunnerHostProfiles(address);
    estimatesByRunner.erase(address);
    return removed;
}

bool Scheduler::removeRunner(const std::string& address)
{
    // Destroy removed sampler outside runnersMutex so ~RunnerSampler()'s worker.join() never blocks readers.
    auto removed = detachRunner(address);
    return removed != nullptr;
}

bool Scheduler::updateRunnerTargetCpu(const std::string& address, float targetCpuPercentage)
{
    if (const auto sampler = findRunner(address)) {
        sampler->updateTargetCpuPercentage(targetCpuPercentage);
        return true;
    }
    return false;
}

bool Scheduler::updateRunnerDisks(const std::string& address, std::vector<std::string> newDisks)
{
    if (const auto sampler = findRunner(address)) {
        sampler->updateDisks(std::move(newDisks));
        return true;
    }
    return false;
}

void Scheduler::updateRunnerCapabilities(const std::string& address, RunnerCapabilities caps)
{
    if (const auto sampler = findRunner(address)) {
        const auto prev = sampler->getCapabilitiesPtr();
        const bool profileChanged = !prev || (prev->osRelease != caps.osRelease) || (prev->hostProfile != caps.hostProfile);
        sampler->setCapabilities(std::move(caps));
        if (profileChanged) {
            eraseRunnerHostProfiles(address);
        }
    }
}

const std::map<std::string, HostProfileMatch>* Scheduler::profilesForHash(std::string_view hostRequirementsHash) const
{
    const std::string key = hostRequirementsHash.empty() ? latestHostRequirementsHash : std::string(hostRequirementsHash);
    if (key.empty()) {
        return nullptr;
    }
    const auto it = hostProfilesByHash.find(key);
    return it == hostProfilesByHash.end() ? nullptr : &it->second;
}

void Scheduler::matchHostRequirementsFor(const std::string& digest, const std::string& requirementsJson,
                                         bool alwaysUpdateProfile)
{
    auto& profiles = hostProfilesByHash[digest];
    for (const auto& sampler : snapshotRunners()) {
        const auto& addr = sampler->getRunner().getAddress();
        if (profiles.count(addr) != 0) {
            continue;
        }
        const auto capsPtr = sampler->getCapabilitiesPtr();
        if (!capsPtr || !capsPtr->probed || capsPtr->osRelease.empty()) {
            continue;
        }
        try {
            auto match = matchHostProfile(requirementsJson, capsPtr->osRelease);
            auto caps = *capsPtr;
            if (alwaysUpdateProfile || digest == latestHostRequirementsHash || caps.hostProfile.empty()) {
                caps.hostProfile = match.profileId;
            }
            if (caps.packageBackend.empty() && !match.backend.empty()) {
                caps.packageBackend = match.backend;
            }
            profiles[addr] = std::move(match);
            sampler->setCapabilities(std::move(caps));
        } catch (const std::exception& error) {
            std::cerr << addr << ": could not match host requirements: " << error.what() << '\n';
        }
    }
}

std::string Scheduler::applyHostRequirements(const std::string& requirementsJson)
{
    constexpr std::size_t maxCachedHostRequirements = 64;
    const auto digest = sha256Hex(requirementsJson);
    latestHostRequirementsHash = digest;
    if (hostRequirementsByHash.find(digest) == hostRequirementsByHash.end()) {
        hostRequirementsByHash.emplace(digest, requirementsJson);
        hostRequirementsOrder.push_back(digest);
        while (hostRequirementsOrder.size() > maxCachedHostRequirements) {
            const auto oldest = hostRequirementsOrder.front();
            hostRequirementsOrder.pop_front();
            if (oldest != latestHostRequirementsHash) {
                hostRequirementsByHash.erase(oldest);
                hostProfilesByHash.erase(oldest);
            }
        }
    }
    matchHostRequirementsFor(digest, requirementsJson, /*alwaysUpdateProfile=*/true);
    return digest;
}

void Scheduler::reapplyHostRequirements()
{
    for (const auto& [digest, requirementsJson] : hostRequirementsByHash) {
        matchHostRequirementsFor(digest, requirementsJson, /*alwaysUpdateProfile=*/false);
    }
}

std::string Scheduler::runnerEligibilityBlocker(const Runner& runner, const TestCase& testCase,
                                                std::string_view hostRequirementsHash) const
{
    const auto& addr = runner.getAddress();
    if (testCase.localOnly && addr != "local") {
        return "must run on local (its outputs or crate standing stay on this machine)";
    }
    const auto& caps = runner.getCapabilities();
    if (!caps.probed) {
        return {};
    }
    if (testCase.kind == "vm" && !caps.vmJobsAllowed) {
        return "cannot run VM jobs: " + (caps.vmReason.empty() ? std::string("KVM/QEMU unavailable") : caps.vmReason);
    }
    for (const auto& capName : testCase.capabilityRequirements) {
        const auto found = caps.capabilities.find(capName);
        if (found != caps.capabilities.end() && found->second.broken) {
            return "capability '" + capName + "' is broken on " + addr + ": " + found->second.reason;
        }
    }
    const auto* profiles = profilesForHash(hostRequirementsHash);
    const auto localCaps = (addr != "local") ? capabilitiesPtr("local") : nullptr;
    if (addr != "local") {
        if (localCaps && localCaps->probed) {
            if (!localCaps->architecture.empty() && !caps.architecture.empty() &&
                caps.architecture != localCaps->architecture) {
                return "architecture mismatch (" + caps.architecture + " != " + localCaps->architecture + ")";
            }
            std::string localProfile = localCaps->hostProfile;
            std::string remoteProfile = caps.hostProfile;
            if (profiles) {
                if (const auto lp = profiles->find("local"); lp != profiles->end() && !lp->second.profileId.empty()) {
                    localProfile = lp->second.profileId;
                }
                if (const auto rp = profiles->find(addr); rp != profiles->end() && !rp->second.profileId.empty()) {
                    remoteProfile = rp->second.profileId;
                }
            }
            if (!localProfile.empty() && !remoteProfile.empty() && remoteProfile != localProfile) {
                return "host profile mismatch (" + remoteProfile + " != " + localProfile + ")";
            }
        }
    }
    if (!testCase.hostNeeds.empty() && profiles) {
        const auto profileIt = profiles->find(addr);
        if (profileIt != profiles->end()) {
            const auto& profile = profileIt->second;
            const bool compareWithLocal = localCaps && localCaps->probed && !localCaps->installedPackages.empty() &&
                !caps.installedPackages.empty();
            for (const auto& need : testCase.hostNeeds) {
                const auto needIt = profile.needPackages.find(need);
                if (needIt == profile.needPackages.end() || !needIt->second) {
                    return "host need '" + need + "' is unavailable on " + addr;
                }
                const auto& candidates = *needIt->second;
                if (candidates.empty()) {
                    continue; // not_applicable
                }
                if (!caps.installedPackages.empty()) {
                    const bool anyInstalled = std::any_of(candidates.begin(), candidates.end(), [&](const auto& pkg) {
                        return caps.installedPackages.count(pkg) != 0;
                    });
                    if (!anyInstalled) {
                        return "missing package '" + candidates.front() + "' for host need '" + need + "' on " + addr;
                    }
                    if (compareWithLocal) {
                        for (const auto& pkg : candidates) {
                            const auto localVer = localCaps->installedPackages.find(pkg);
                            const auto remoteVer = caps.installedPackages.find(pkg);
                            const bool localHas = localVer != localCaps->installedPackages.end();
                            const bool remoteHas = remoteVer != caps.installedPackages.end();
                            if (localHas != remoteHas) {
                                return "package '" + pkg + "' presence differs from local on " + addr;
                            }
                            if (localHas && remoteHas) {
                                const auto lv = upstreamPackageVersion(localVer->second, profile.backend);
                                const auto rv = upstreamPackageVersion(remoteVer->second, profile.backend);
                                if (lv != rv) {
                                    return "package '" + pkg + "' upstream version mismatch on " + addr + " (" + rv +
                                        " != local " + lv + ")";
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    return {};
}

std::string Scheduler::runnerEligibilityBlocker(const std::string& address, const TestCase& testCase,
                                                std::string_view hostRequirementsHash) const
{
    if (const auto sampler = findRunner(address)) {
        return runnerEligibilityBlocker(sampler->getRunner(), testCase, hostRequirementsHash);
    }
    return {};
}

std::string Scheduler::runnerCapacityBlocker(const std::string& address, const std::string& testCaseId,
                                             const std::optional<LocalExecutionDisk>& pinnedDisk) const
{
    const auto sampler = findRunner(address);
    if (!sampler) {
        return "runner " + address + " is not available";
    }
    const auto estimate = expectedEstimate(testCaseId, address);
    if (!estimate) {
        return {};
    }
    const auto sample = sampler->getFreshSample();
    if (!sample || sample->error) {
        return {};
    }
    const auto& raw = sample->resources;
    if (!estimate->isFallback() && (estimate->ram_avg > raw.ramTotal || estimate->ram_peak > raw.ramTotal)) {
        return "historical memory estimate (" + formatBytes(static_cast<double>(estimate->ram_peak)) +
            ") exceeds RAM capacity (" + formatBytes(static_cast<double>(raw.ramTotal)) + ")";
    }
    const auto diskNeed = estimate->disk_peak.value_or(0);
    if (diskNeed > 0) {
        if (pinnedDisk) {
            if (pinnedDisk->capacity < static_cast<std::uintmax_t>(diskNeed)) {
                return "historical disk estimate (" + formatBytes(static_cast<double>(diskNeed)) +
                    ") exceeds workspace disk capacity (" +
                    formatBytes(static_cast<double>(pinnedDisk->capacity)) + ")";
            }
        } else if (!raw.disk.empty()) {
            bool anyDiskFits = false;
            std::int64_t bestCap = 0;
            for (const auto& [path, space] : raw.disk) {
                static_cast<void>(path);
                if (space.totalBytes <= 0) {
                    anyDiskFits = true;
                    break;
                }
                bestCap = std::max(bestCap, space.totalBytes);
                if (space.totalBytes >= diskNeed) {
                    anyDiskFits = true;
                    break;
                }
            }
            if (!anyDiskFits) {
                return "historical disk estimate (" + formatBytes(static_cast<double>(diskNeed)) +
                    ") exceeds disk capacity (" + formatBytes(static_cast<double>(bestCap)) + ")";
            }
        }
    }
    return {};
}

std::string Scheduler::localPlacementBlocker(const QueueItem& item, const LocalExecutionDisk& disk,
                                             std::string_view hostRequirementsHash) const
{
    if (item.allowProofReuse && item.onlyTests.empty() && proofs.count(item.jobKey)) {
        return {};
    }
    if (const auto tcIt = testCases.find(item.testCaseId); tcIt != testCases.end()) {
        if (const auto sampler = findRunner("local")) {
            if (const auto capBlocker =
                    runnerEligibilityBlocker(sampler->getRunner(), tcIt->second, hostRequirementsHash);
                !capBlocker.empty()) {
                return capBlocker;
            }
        }
    }
    const auto& estimate = estimatesByRunner.at("local").at(item.testCaseId);
    // CPU is elastic and capped by the slice quota; only memory and disk are hard capacity limits.
    if (estimate && ((!estimate->isFallback() &&
                      (estimate->ram_avg > disk.ramTotal || estimate->ram_peak > disk.peakTotal)) ||
                     (!estimate->kindFallback &&
                      static_cast<std::uintmax_t>(estimate->disk_peak.value_or(0)) > disk.capacity))) {
        return "historical resource estimate exceeds this runner's capacity";
    }
    return {};
}

JobKeys requiredKeysForUnprovenDependents(const std::deque<QueueItem>& queue, const Proofs& proofs)
{
    const auto canBypassWithProof = [&](const QueueItem& item) {
        return !item.onlyOn && item.allowProofReuse && item.onlyTests.empty() && item.focusTests.empty() &&
               proofs.count(item.jobKey) != 0;
    };
    JobKeys mustStay;
    bool changed = true;
    while (changed) {
        changed = false;
        for (const auto& item : queue) {
            if (canBypassWithProof(item) && mustStay.count(item.jobKey) == 0) {
                continue;
            }
            for (const auto& dep : item.dependencies) {
                if (dep.requirement == DependencyRequirement::LocalBuildOutput ||
                    dep.requirement == DependencyRequirement::Success) {
                    if (mustStay.insert(dep.jobKey).second) {
                        changed = true;
                    }
                }
            }
        }
    }
    return mustStay;
}

std::string Scheduler::placementBlocker(const QueueItem& item, const std::set<std::string>& usableRunners,
                                        const std::set<std::string>& excludedRunners,
                                        const TestCases* requestTestCases,
                                        const std::map<std::string, LocalExecutionDisk>* pinnedDisks,
                                        bool allowProofBypass,
                                        std::string_view hostRequirementsHash) const
{
    if (allowProofBypass && item.allowProofReuse && item.onlyTests.empty() && item.focusTests.empty() &&
        proofs.count(item.jobKey)) {
        return {};
    }
    const TestCase* testCasePtr = nullptr;
    if (requestTestCases) {
        if (const auto reqIt = requestTestCases->find(item.testCaseId); reqIt != requestTestCases->end()) {
            testCasePtr = &reqIt->second;
        }
    }
    if (!testCasePtr) {
        if (const auto tcIt = testCases.find(item.testCaseId); tcIt != testCases.end()) {
            testCasePtr = &tcIt->second;
        }
    }
    if (!testCasePtr) {
        return "unknown job definition " + item.testCaseId;
    }
    const auto& testCase = *testCasePtr;
    std::vector<std::string> reasons;
    std::size_t candidates = 0;

    for (const auto& sampler : snapshotRunners()) {
        const auto& runner = sampler->getRunner();
        const auto& addr = runner.getAddress();
        if (!usableRunners.empty() && usableRunners.count(addr) == 0) {
            continue;
        }
        if (excludedRunners.count(addr) != 0) {
            continue;
        }
        if (item.onlyOn && *item.onlyOn != addr) {
            continue;
        }
        ++candidates;
        if (const auto capBlocker = runnerEligibilityBlocker(runner, testCase, hostRequirementsHash);
            !capBlocker.empty()) {
            reasons.push_back(addr + ": " + capBlocker);
            continue;
        }
        if (testCase.adHoc) {
            return {};
        }
        std::optional<LocalExecutionDisk> pinned;
        if (pinnedDisks) {
            if (const auto pinIt = pinnedDisks->find(addr); pinIt != pinnedDisks->end()) {
                pinned = pinIt->second;
            }
        }
        if (const auto capReason = runnerCapacityBlocker(addr, item.testCaseId, pinned); !capReason.empty()) {
            reasons.push_back(addr + ": " + capReason);
            continue;
        }
        return {};
    }

    if (candidates == 0) {
        return "no available runner can accept this job";
    }
    std::string combined = "no available runner can run this job (";
    for (std::size_t i = 0; i < reasons.size(); ++i) {
        if (i > 0) {
            combined += "; ";
        }
        combined += reasons[i];
    }
    combined += ")";
    return combined;
}

StartRules::StartRules(const Scheduler& scheduler, const std::deque<QueueItem>& queue,
                       const CompletedJobsByRunner& completed, const TestCases* requestTestCases,
                       const std::set<std::string>* acceptingRunners, std::string_view hostRequirementsHash)
    : scheduler(scheduler),
      completed(completed),
      requestTestCases(requestTestCases),
      acceptingRunners(acceptingRunners),
      hostRequirementsHash(hostRequirementsHash),
      requiredForDependents(requiredKeysForUnprovenDependents(queue, scheduler.getProofs()))
{
    for (const auto& item : queue) {
        if (!item.onlyOn) {
            queuedByKey.emplace(item.jobKey, &item);
        }
    }
}

const TestCase* StartRules::testCase(const std::string& jobId) const
{
    if (requestTestCases) {
        if (const auto found = requestTestCases->find(jobId); found != requestTestCases->end()) {
            return &found->second;
        }
    }
    const auto& known = scheduler.getTestCases();
    const auto found = known.find(jobId);
    return found == known.end() ? nullptr : &found->second;
}

// Whether the machine a build group is pinned to still accepts work and can actually execute `item` (both
// capability and RAM/disk capacity) along with every queued transitive LocalBuildOutput dependency that has not
// already completed there. If not, ignoring the group pin prevents deadlocking a build another machine can handle.
bool StartRules::groupRunnerCanRun(const std::string& groupRunner, const QueueItem& item) const
{
    if (acceptingRunners && acceptingRunners->count(groupRunner) == 0) {
        return false;
    }
    if (!scheduler.hasRunner(groupRunner)) {
        return acceptingRunners == nullptr;
    }
    const auto groupCompleted = completed.find(groupRunner);
    const auto doneOnGroup = [&](const JobKey& key) {
        return groupCompleted != completed.end() && groupCompleted->second.count(key) != 0;
    };
    std::unordered_set<JobKey, JobKeyHash> visited;
    std::deque<const QueueItem*> worklist;
    worklist.push_back(&item);
    visited.insert(item.jobKey);
    while (!worklist.empty()) {
        const auto* current = worklist.front();
        worklist.pop_front();
        if (const auto* tc = testCase(current->testCaseId)) {
            if (!scheduler.runnerEligibilityBlocker(groupRunner, *tc, hostRequirementsHash).empty()) {
                return false;
            }
            if (!tc->adHoc && !scheduler.runnerCapacityBlocker(groupRunner, current->testCaseId).empty()) {
                return false;
            }
        }
        for (const auto& dep : current->dependencies) {
            if (dep.requirement != DependencyRequirement::LocalBuildOutput || doneOnGroup(dep.jobKey)) {
                continue;
            }
            if (!visited.insert(dep.jobKey).second) {
                continue;
            }
            if (const auto depIt = queuedByKey.find(dep.jobKey); depIt != queuedByKey.end()) {
                worklist.push_back(depIt->second);
            }
        }
    }
    return true;
}

std::optional<std::string> StartRules::buildGroupElsewhere(const QueueItem& item, const std::string& runner) const
{
    if (item.groupOn && *item.groupOn != runner && !item.onlyOn && groupRunnerCanRun(*item.groupOn, item)) {
        return item.groupOn;
    }
    return std::nullopt;
}

bool StartRules::provenByProof(const QueueItem& item) const
{
    return !item.onlyOn && item.allowProofReuse && item.onlyTests.empty() && item.focusTests.empty() &&
        requiredForDependents.count(item.jobKey) == 0 && scheduler.getProofs().count(item.jobKey) != 0;
}

bool StartRules::waitsForRunningProof(const QueueItem& item, const std::set<JobKey>& inFlightProofKeys) const
{
    if (item.onlyOn || !item.allowProofReuse || !item.onlyTests.empty() || !item.focusTests.empty() ||
        requiredForDependents.count(item.jobKey) != 0 || inFlightProofKeys.count(item.jobKey) == 0) {
        return false;
    }
    const auto* tc = testCase(item.testCaseId);
    return !tc || tc->kind != "build";
}

const QueueDependency* StartRules::missingDependency(const QueueItem& item, const std::string& runner) const
{
    const auto completedHere = completed.find(runner);
    const auto& proofs = scheduler.getProofs();
    for (const auto& dependency : item.dependencies) {
        if (item.mayStartEarly && dependency.ordersOccurrences) {
            continue;
        }
        if (dependency.requirement == DependencyRequirement::LocalBuildOutput) {
            if (completedHere != completed.end() && completedHere->second.count(dependency.jobKey) != 0) {
                continue;
            }
            return &dependency;
        }
        if (dependency.requirement == DependencyRequirement::ProofOrSuccess &&
            proofs.count(dependency.jobKey) != 0) {
            continue;
        }
        if (!std::any_of(completed.begin(), completed.end(),
                         [&](const auto& entry) { return entry.second.count(dependency.jobKey) != 0; })) {
            return &dependency;
        }
    }
    return nullptr;
}

bool StartRules::startsEarly(const QueueItem& item) const
{
    return item.mayStartEarly &&
        std::any_of(item.dependencies.begin(), item.dependencies.end(), [&](const QueueDependency& dependency) {
            return dependency.ordersOccurrences &&
                std::none_of(completed.begin(), completed.end(),
                             [&](const auto& entry) { return entry.second.count(dependency.jobKey) != 0; });
        });
}

bool StartRules::mayStart(const QueueItem& item, const std::string& runner,
                          const std::set<JobKey>* inFlightProofKeys) const
{
    if (item.onlyOn && *item.onlyOn != runner) {
        return false;
    }
    if (buildGroupElsewhere(item, runner) || provenByProof(item) ||
        (inFlightProofKeys && waitsForRunningProof(item, *inFlightProofKeys))) {
        return false;
    }
    if (const auto* tc = testCase(item.testCaseId);
        tc && !scheduler.runnerEligibilityBlocker(runner, *tc, hostRequirementsHash).empty()) {
        return false;
    }
    return missingDependency(item, runner) == nullptr;
}

std::vector<Decision> Scheduler::determineLaunchTargets(std::deque<QueueItem>& queue,
                                                       const CompletedJobsByRunner& completed,
                                                       const ActiveRunsByRunner& active,
                                                       std::string_view filesystem,
                                                       std::string_view runnerAddress,
                                                       CpuWait* cpuWait,
                                                       std::optional<BackfillReservation>* reservation,
                                                       std::size_t maxStarts,
                                                       bool* waitingForResources,
                                                       std::optional<Clock::time_point> lastFinished,
                                                       std::optional<Clock::time_point> now,
                                                       std::uint64_t requestId,
                                                       const TestCases* requestTestCases,
                                                       const std::set<std::string>* acceptingRunners,
                                                       std::string_view hostRequirementsHash,
                                                       const std::set<JobKey>* inFlightProofKeys,
                                                       bool allowNewReservation) const
{
    constexpr std::size_t maxConsecutiveMisses = 1'000;
    if (cpuWait) {
        *cpuWait = {};
    }
    if (waitingForResources) {
        *waitingForResources = false;
    }
    const auto runnerList = snapshotRunners();
    if (runnerList.empty() || queue.empty()) {
        return {};
    }

    std::random_device random;
    std::string planId = std::to_string(random());
    for (int i = 0; i < 3; ++i) {
        planId += "-" + std::to_string(random());
    }
    std::vector<Decision> decisions;
    std::vector<bool> removed(queue.size(), false);
    std::size_t prefixSize = 0;
    const std::vector<Run> noActiveRuns;

    const auto decidedAt = std::chrono::system_clock::now();
    std::unordered_map<JobKey, std::string, JobKeyHash> queuedNames;
    std::unordered_map<JobKey, std::string, JobKeyHash> runningNames;
    for (const auto& item : queue) {
        queuedNames.emplace(item.jobKey, item.effectiveId());
    }
    const StartRules rules(*this, queue, completed, requestTestCases, acceptingRunners, hostRequirementsHash);
    for (const auto& [address, runs] : active) {
        for (const auto& run : runs) {
            runningNames.emplace(run.jobKey, run.jobId);
        }
    }
    const auto cores = [](double value) {
        std::ostringstream text;
        text << std::fixed << std::setprecision(1) << value;
        return text.str();
    };

    for (const auto& sampler : runnerList) {
        const auto& runner = sampler->getRunner();
        if (!runnerAddress.empty() && runner.getAddress() != runnerAddress) {
            continue;
        }
        const auto waits = [&](std::size_t index, std::string code, std::string reason,
                               std::string blockerJob = {}, std::string targetRunner = {}) {
            queue[index].waitReasons[runner.getAddress()] = {
                std::move(reason), decidedAt, std::move(code), std::move(blockerJob), std::move(targetRunner)};
        };
        const auto allWait = [&](const std::string& code, const std::string& reason) {
            for (std::size_t i = 0; i < queue.size(); ++i) {
                if (!removed[i]) {
                    waits(i, code, reason);
                }
            }
        };
        const auto running = active.find(runner.getAddress());
        const auto& activeRuns = running == active.end() ? noActiveRuns : running->second;
        if (std::any_of(activeRuns.begin(), activeRuns.end(), [](const Run& run) { return run.exclusive; })) {
            allWait("exclusive", "a job without history runs alone on " + runner.getAddress());
            continue;
        }
        const auto sample = sampler->getFreshSample();
        if (!sample) {
            std::cerr << runner.getAddress() << ": No recent resource sample\n";
            allWait("probe", "there is no recent resource sample of " + runner.getAddress());
            if (cpuWait && !cpuWait->sampler) {
                *cpuWait = {sampler, Clock::time_point{}, 0.0, true};
            }
            continue;
        }
        RunnerBudget budget;
        std::int64_t rawFreeRam = 0;
        try {
            const auto& rawResources = sample->getResources();
            rawFreeRam = rawResources.ram;
            budget = runner.getAvailableResources(rawResources, now.value_or(Clock::now()), activeRuns);
        } catch (const std::exception& error) {
            std::cerr << runner.getAddress() << ": " << error.what() << '\n';
            allWait("probe", "the resources of " + runner.getAddress() + " cannot be read: " + error.what());
            if (cpuWait && !cpuWait->sampler) {
                *cpuWait = {sampler, sample->sampledAt, 0.0, true};
            }
            continue;
        }
        const bool sampleOverlappedExit = lastFinished && (sample->sampledAt - sample->elapsed) < *lastFinished;
        if (!filesystem.empty()) {
            for (auto disk = budget.filesystems.begin(); disk != budget.filesystems.end();) {
                if (disk->first != filesystem) {
                    disk = budget.filesystems.erase(disk);
                } else {
                    ++disk;
                }
            }
        }

        const auto& estimates = estimatesByRunner.at(runner.getAddress());
        std::optional<BackfillReservation> ownReservation;
        auto& backfill = reservation ? *reservation : ownReservation;
        std::size_t consecutiveMisses = 0;
        bool plannedHere = false;
        // What this pass does not reach keeps this reason: the loop stops after many misses in a row, after a job
        // without history starts, or once nothing behind could start before the earliest waiting job.
        for (std::size_t i = 0, ahead = 0; i < queue.size(); ++i) {
            if (!removed[i]) {
                waits(i, "not_examined", "not examined in this pass, " + std::to_string(ahead++) + " jobs ahead");
            }
        }
        for (std::size_t i = 0; i < queue.size() && consecutiveMisses < maxConsecutiveMisses; ++i) {
            if (removed[i]) {
                continue;
            }
            auto& item = queue[i];
            if (item.onlyOn && *item.onlyOn != runner.getAddress()) {
                waits(i, "only_on", "is built again only on " + *item.onlyOn, {}, *item.onlyOn);
                continue;
            }
            if (const auto groupRunner = rules.buildGroupElsewhere(item, runner.getAddress())) {
                waits(i, "build_group", "builds on " + *groupRunner + ", beside the other builds the same jobs need",
                      {}, *groupRunner);
                continue;
            }
            const auto& jobId = item.testCaseId;
            const auto* activeTc = rules.testCase(jobId);
            const auto demand = estimates.find(jobId);
            if (!activeTc && demand == estimates.end()) {
                throw std::invalid_argument("Unknown job ID in queue: " + jobId);
            }
            if (rules.provenByProof(item)) {
                removed[i] = true;
                prefixSize = std::max(prefixSize, i + 1);
                continue;
            }
            if (inFlightProofKeys && rules.waitsForRunningProof(item, *inFlightProofKeys)) {
                waits(i, "dependency",
                      "waits for an identical running job whose proof this job will reuse",
                      item.effectiveId());
                continue;
            }
            std::string workspaceLock;
            if (activeTc) {
                if (const auto ineligible = runnerEligibilityBlocker(runner, *activeTc, hostRequirementsHash);
                    !ineligible.empty()) {
                    waits(i, "capability", ineligible);
                    continue;
                }
                workspaceLock = activeTc->workspaceLock;
            }
            if (!workspaceLock.empty() && requestId != 0) {
                std::string holder;
                for (const auto& run : activeRuns) {
                    if (run.requestId == requestId && run.workspaceLock == workspaceLock) {
                        holder = run.jobId;
                        break;
                    }
                }
                if (holder.empty()) {
                    for (const auto& dec : decisions) {
                        if (dec.runnerId == runner.getAddress() && dec.run.requestId == requestId &&
                            dec.run.workspaceLock == workspaceLock) {
                            holder = dec.run.jobId;
                            break;
                        }
                    }
                }
                if (!holder.empty()) {
                    waits(i, "workspace_lock",
                          "waits for " + holder + " using Cargo target dir " + workspaceLock + " in this workspace",
                          holder);
                    continue;
                }
            }
            if (const auto* missing = rules.missingDependency(item, runner.getAddress())) {
                // A queued job of this request comes first: the same key may run for another request meanwhile.
                if (const auto queued = queuedNames.find(missing->jobKey); queued != queuedNames.end()) {
                    waits(i, "dependency", "waits for " + queued->second + ", which has not started yet",
                          queued->second);
                } else if (const auto running = runningNames.find(missing->jobKey); running != runningNames.end()) {
                    waits(i, "dependency", "waits for " + running->second + ", which is running", running->second);
                } else if (missing->requirement == DependencyRequirement::LocalBuildOutput) {
                    std::string builtOn;
                    bool builtOnDeparted = false;
                    for (const auto& [where, keys] : completed) {
                        if (keys.count(missing->jobKey) != 0) {
                            if (!where.empty()) {
                                builtOn = where;
                                break;
                            }
                            builtOnDeparted = true;
                        }
                    }
                    if (!builtOn.empty()) {
                        waits(i, "dependency", "needs the outputs of a build that ran on " + builtOn + ", not on " +
                                                   runner.getAddress(),
                              {}, builtOn);
                    } else if (builtOnDeparted) {
                        waits(i, "dependency", "needs the outputs of a build from a disconnected machine, not on " +
                                                   runner.getAddress());
                    } else {
                        waits(i, "dependency", "waits for a job it needs that has not succeeded yet");
                    }
                } else {
                    waits(i, "dependency", "waits for a job it needs that has not succeeded yet");
                }
                continue;
            }
            ++consecutiveMisses;
            const bool isAdHoc = activeTc && activeTc->adHoc;
            std::optional<RunEstimate> jobDemand =
                (!isAdHoc && demand != estimates.end()) ? demand->second : std::nullopt;
            if (isAdHoc) {
                jobDemand = expectedAdHocEstimate(*activeTc, runner.getAddress());
            }
            const bool exclusive = !jobDemand.has_value();
            if (!exclusive && budget.hasExclusiveRun) {
                waits(i, "backfill",
                      "waiting for an exclusive job without history to finish on " + runner.getAddress());
                if (waitingForResources) {
                    *waitingForResources = true;
                }
                continue;
            }
            const std::int64_t minExclusiveRam =
                std::min<std::int64_t>(128 * mib, std::max<std::int64_t>(1, budget.ramTotal / 8));
            if (exclusive && (budget.ram < minExclusiveRam || budget.ram <= 0)) {
                waits(i, "memory", "not enough free memory on " + runner.getAddress() + " for a job without history");
                if (waitingForResources) {
                    *waitingForResources = true;
                }
                if (cpuWait) {
                    *cpuWait = {sampler, sample->sampledAt, 0.0, true};
                }
                continue;
            }
            if (exclusive && (filesystem.empty() || plannedHere || runner.hasActiveRuns() ||
                              !activeRuns.empty())) {
                waits(i, "exclusive", "has no history, so it waits to run alone on an idle " + runner.getAddress());
                if (!filesystem.empty() && (plannedHere || runner.hasActiveRuns() || !activeRuns.empty())) {
                    if (waitingForResources) {
                        *waitingForResources = true;
                    }
                    if (allowNewReservation && !backfill) {
                        // Reserve this runner to drain to idle at the earliest instant all active runs can
                        // finish (EASY-backfilling): shorter jobs finishing before `exclusiveStart` still pack
                        // into idle room without delaying the exclusive job or allowing starvation.
                        Clock::time_point exclusiveStart = budget.plannedAt;
                        if (!budget.hasUnknownEndRun) {
                            for (const auto& release : budget.releases) {
                                if (release.at > exclusiveStart) {
                                    exclusiveStart = release.at;
                                }
                            }
                        }
                        backfill = BackfillReservation{exclusiveStart, 0.0, 0, 0, std::string(filesystem), 0};
                    }
                }
                continue;
            }
            // A job without history gets an idle runner and reserves its available CPU and RAM.
            auto estimate = jobDemand.value_or(
                RunEstimate{std::max(budget.cpu, std::numeric_limits<double>::min()),
                            budget.peak, budget.ram, std::nullopt, 0});
            if (estimate.isFallback() && budget.ramTotal > 0 && budget.peakTotal > 0) {
                const std::int64_t maxFallbackRam = std::max<std::int64_t>(128 * mib, budget.ramTotal * 3 / 4);
                const std::int64_t maxFallbackPeak = std::max<std::int64_t>(128 * mib, budget.peakTotal * 3 / 4);
                estimate.ram_avg = std::min(estimate.ram_avg, std::min(budget.ramTotal, maxFallbackRam));
                estimate.ram_peak = std::min(estimate.ram_peak, std::min(budget.peakTotal, maxFallbackPeak));
                const bool idleForFallback = !plannedHere && !runner.hasActiveRuns() && activeRuns.empty() &&
                    !sampleOverlappedExit;
                if (idleForFallback && budget.ram >= minExclusiveRam && budget.peak >= minExclusiveRam) {
                    estimate.ram_avg = std::min(estimate.ram_avg, budget.ram);
                    estimate.ram_peak = std::min(estimate.ram_peak, budget.peak);
                }
            }
            if (estimate.ram_avg > budget.ramTotal || estimate.ram_peak > budget.peakTotal) {
                waits(i, "capacity_memory", "needs more than " + runner.getAddress() + " has in all");
                continue;
            }
            // Elastic admission (<=20% active, >=65% free) prevents a small active job from
            // stalling a large build while blocking double-packing during lulls.
            const double plannedCpu = exclusive ? estimate.cpu_avg : std::min(estimate.cpu_avg, budget.cpuLimit * 0.95);
            const double elasticFloor = budget.cpuLimit * 0.65;
            const bool elasticAllowed = !exclusive && !sampleOverlappedExit && budget.cpuLimit > 0.0 &&
                budget.activeSustainedCpu <= budget.cpuLimit * 0.20;
            const double effectiveCpuNeed = elasticAllowed
                ? std::min(plannedCpu, elasticFloor + budget.activeReboundCpu)
                : plannedCpu;
            const double elasticWaitNeed =
                (!exclusive && budget.cpuLimit > 0.0 && plannedCpu > elasticFloor) ? elasticFloor : 0.0;
            auto plannedEstimate = estimate;
            plannedEstimate.cpu_avg = plannedCpu;
            const std::int64_t diskNeedBytes = (exclusive || estimate.kindFallback) ? 1 : estimate.disk_peak.value_or(0);
            const auto disk = chooseDisk(budget, diskNeedBytes, backfill);
            if (disk == budget.filesystems.end()) {
                // The forecast has no disk cleanup event that would make this job fit.
                waits(i, "disk", exclusive
                      ? ("no filesystem on " + runner.getAddress() + " has free space for a job without history")
                      : ("no filesystem has the " + formatBytes(static_cast<double>(estimate.disk_peak.value_or(0))) +
                         " free that it needs"));
                if (cpuWait) {
                    cpuWait->merge(CpuWait{sampler, sample->sampledAt, 0.0, true, 0.0});
                }
                continue;
            }
            if (budget.cpu < effectiveCpuNeed || !budget.fitsMemory(estimate)) {
                const bool lacksCpu = budget.cpu < effectiveCpuNeed;
                const bool lacksMem = !budget.fitsMemory(estimate);
                const bool memReservedByRunning =
                    lacksMem && rawFreeRam >= estimate.ram_avg && rawFreeRam >= estimate.ram_peak;
                std::string reason;
                if (lacksCpu) {
                    reason = "not enough CPU: needs " + cores(effectiveCpuNeed) + " cores, " +
                        cores(std::max(0.0, budget.cpu)) + " free within the CPU limit";
                }
                if (lacksMem) {
                    reason += std::string(reason.empty() ? "" : "; ") +
                        (memReservedByRunning ? "memory is reserved for running jobs: needs "
                                              : "not enough memory: needs ") +
                        formatBytes(static_cast<double>(estimate.ram_avg)) + " on average and " +
                        formatBytes(static_cast<double>(estimate.ram_peak)) + " at its peak, " +
                        formatBytes(static_cast<double>(std::max<std::int64_t>(0, budget.ram))) + " and " +
                        formatBytes(static_cast<double>(std::max<std::int64_t>(0, budget.peak))) +
                        (memReservedByRunning ? " unreserved" : " free for it");
                }
                const std::string waitCode = (lacksCpu && lacksMem)
                    ? (memReservedByRunning ? "cpu_and_memory_reserved" : "cpu_and_memory")
                    : (lacksCpu ? "cpu" : (memReservedByRunning ? "memory_reserved" : "memory"));
                waits(i, waitCode, std::move(reason));
                if (waitingForResources && !exclusive) {
                    *waitingForResources = true;
                }
                if (cpuWait) {
                    if (lacksMem) {
                        // Memory can free when foreign processes or page cache drop; wake on the next fresh sample.
                        cpuWait->merge(CpuWait{sampler, sample->sampledAt, 0.0, true, 0.0});
                    } else if (lacksCpu) {
                        cpuWait->merge(CpuWait{sampler, sample->sampledAt, effectiveCpuNeed, false, elasticWaitNeed});
                    }
                }
                if (!exclusive && allowNewReservation && !backfill) {
                    backfill = earliestStart(budget, plannedEstimate, disk->first);
                    if (!backfill && sampleOverlappedExit) {
                        // Recent exit may still sit in busyCores; hold runner only until next probe
                        // sample (~1s) instead of blocking until unrelated runs finish.
                        backfill = BackfillReservation{budget.plannedAt, 0.0, 0, 0, disk->first,
                                                       estimate.disk_peak.value_or(0)};
                    }
                    if (!backfill && (!budget.releases.empty() || budget.hasUnknownEndRun)) {
                        // Reserve drain at earliest release with zero spare so lower-priority long
                        // jobs cannot pile on behind transient load or unknown-end runs.
                        Clock::time_point drainAt = budget.plannedAt;
                        if (!budget.hasUnknownEndRun && !budget.releases.empty()) {
                            drainAt = budget.releases.front().at;
                            for (const auto& release : budget.releases) {
                                if (release.at < drainAt) {
                                    drainAt = release.at;
                                }
                            }
                        }
                        backfill = BackfillReservation{drainAt, 0.0, 0, 0, disk->first,
                                                       estimate.disk_peak.value_or(0)};
                    }
                    if (!backfill && filesystem.empty()) {
                        break;
                    }
                }
                continue;
            }

            std::optional<Clock::time_point> end;
            if (!exclusive) {
                const std::chrono::duration<double> duration{estimate.duration_seconds};
                if (duration >= Clock::time_point::max() - budget.plannedAt) {
                    waits(i, "duration", "its expected run time is too long to plan");
                    continue;
                }
                end = budget.plannedAt + std::chrono::ceil<Clock::duration>(duration);
            }
            if (backfill && (!end || *end > backfill->start)) {
                if (backfill->spareCpu < plannedCpu || backfill->spareRam < estimate.ram_avg ||
                    backfill->sparePeak < estimate.ram_peak) {
                    waits(i, "backfill", "the room it would take is held for an earlier job that waits for CPU or memory");
                    if (cpuWait && sampleOverlappedExit) {
                        *cpuWait = {sampler, sample->sampledAt, 0.0, true};
                    }
                    continue;
                }
                backfill->spareCpu -= plannedCpu;
                backfill->spareRam -= estimate.ram_avg;
                backfill->sparePeak -= estimate.ram_peak;
            }

            if (!exclusive) {
                estimate.cpu_avg = std::min(estimate.cpu_avg, budget.cpuLimit);
            }
            const auto id = planId + "-" + std::to_string(decisions.size() + 1);
            Run run{id, jobId, "sds-run-" + id + ".service", disk->second.path, disk->first,
                    estimate, end, item.jobKey, exclusive, requestId, workspaceLock};
            budget.reserve(run);
            const bool narrowed = !item.onlyTests.empty() || !item.focusTests.empty();
            const bool allowReuse = item.allowProofReuse && !narrowed;
            const bool allowRecord = item.recordProof && !narrowed;
            const bool allowHistory = item.recordHistory && !narrowed;
            decisions.push_back({runner.getAddress(), std::move(run), allowReuse, allowRecord,
                                 item.onlyOn.has_value(), item.speculative, item.occurrenceId, item.passOrder,
                                 allowHistory, item.onlyTests, item.focusTests, item.contentionSeed, item.extraEnv,
                                 item.dirtyRun, item.flakeTargets, item.acceptKnownAdvisories,
                                 rules.startsEarly(item)});
            decisions.back().acceptUnreadableAudits = item.acceptUnreadableAudits;
            if (activeTc && !activeTc->historyKey.empty()) {
                decisions.back().historyKey = activeTc->historyKey;
            }
            removed[i] = true;
            prefixSize = std::max(prefixSize, i + 1);
            consecutiveMisses = 0;
            plannedHere = true;
            if (exclusive || (maxStarts && decisions.size() >= maxStarts)) {
                break;
            }
        }
        if (maxStarts && decisions.size() >= maxStarts) {
            break;
        }
    }

    // Compact the affected prefix from the back so the rest of the queue stays in place.
    auto write = prefixSize;
    for (auto read = prefixSize; read > 0; --read) {
        if (!removed[read - 1]) {
            queue[--write] = std::move(queue[read - 1]);
        }
    }
    queue.erase(queue.begin(), queue.begin() + static_cast<std::ptrdiff_t>(write));
    return decisions;
}

std::pair<RunnerSettings, std::unique_ptr<RunnerSampler>> probeRemoteServer(const RunnerSettings& server)
{
    // Must run before any other remote command in case the login shell mangles arguments.
    requireShellRunsCommandsAsWritten(Host(server.address));
    RunnerSettings settings = server;
    const bool needsBase = settings.disks.empty() || settings.vmCache.empty() ||
        settings.failedVmArtifacts.empty() || settings.repositories.empty();
    if (needsBase) {
        std::string base;
        if (settings.remoteDirectory) {
            base = *settings.remoteDirectory;
        } else {
            auto home = probeOutput(settings.address,
                                    {"sh", "-c", "getent passwd \"$(id -u)\" | cut -d: -f6"}, 15);
            while (!home.empty() && (home.back() == '\n' || home.back() == '\r')) {
                home.pop_back();
            }
            if (home.empty() || home.front() != '/') {
                throw std::runtime_error("Could not determine remote home directory");
            }
            base = home + "/sdscheduler";
        }
        if (settings.disks.empty()) {
            settings.disks.push_back(base + "/workspaces");
        }
        if (settings.vmCache.empty()) {
            settings.vmCache = base + "/vm-cache";
        }
        if (settings.failedVmArtifacts.empty()) {
            settings.failedVmArtifacts = base + "/failed-vm-artifacts";
        }
        if (settings.repositories.empty()) {
            settings.repositories = base + "/repositories";
        }
    }
    // Its folders, so that the probe can measure them; nothing else is put there in advance.
    std::vector<std::string> folders{"mkdir", "-p", settings.repositories, settings.vmCache,
                                     settings.failedVmArtifacts};
    folders.insert(folders.end(), settings.disks.begin(), settings.disks.end());
    probeOutput(settings.address, folders, 15);
    Runner runner;
    runner.init(settings.address.c_str(), settings.disks, settings.targetCpuPercentage);
    try {
        runner.setCapabilities(probeRunnerCapabilities(Host(settings.address)));
    } catch (const ConnectionLost&) {
        throw;
    } catch (const std::exception& error) {
        throw std::runtime_error(std::string("its capability probe failed: ") + error.what());
    }
    return {std::move(settings), std::make_unique<RunnerSampler>(std::move(runner))};
}

TryRunnersResult tryRunners(const Config& config)
{
    TryRunnersResult result;
    auto& runners = result.runners;
    auto& resolved = result.resolved;
    auto& failures = result.failures;

    // Prepare local runner disks without creating directories on unmounted mount points.
    {
        RunnerSettings local = config.local;
        std::set<std::string> verifiedPaths;
        for (const auto& base : config.verifiedStorageBases) {
            if (ensureVerifiedWorkspacesDir(base)) {
                verifiedPaths.insert(base.workspacesDir.string());
            } else {
                std::cerr << "Skipping storage base " << base.storageDir.string()
                          << ": could not prepare private workspaces directory\n";
            }
        }
        std::vector<std::string> usableDisks;
        std::set<std::string> seen;
        const auto addDisk = [&](const std::string& path) {
            if (seen.insert(path).second) {
                usableDisks.push_back(path);
            }
        };
        for (const auto& disk : local.disks) {
            if (disk == config.fallbackLocalDisk.string()) {
                std::filesystem::create_directories(disk);
                addDisk(disk);
            } else if (verifiedPaths.count(disk) != 0) {
                addDisk(disk);
            } else {
                std::error_code error;
                if (std::filesystem::is_directory(disk, error) && !error) {
                    addDisk(disk);
                } else {
                    std::cerr << "Skipping unavailable local disk " << disk << '\n';
                }
            }
        }
        if (usableDisks.empty()) {
            std::filesystem::create_directories(config.fallbackLocalDisk);
            addDisk(config.fallbackLocalDisk.string());
        }
        local.disks = std::move(usableDisks);
        if (!local.vmCache.empty()) {
            std::filesystem::create_directories(local.vmCache);
        }
        if (!local.failedVmArtifacts.empty()) {
            std::filesystem::create_directories(local.failedVmArtifacts);
        }
        Runner runner;
        runner.init(local.address.c_str(), local.disks, local.targetCpuPercentage);
        try {
            runner.setCapabilities(probeRunnerCapabilities(Host(local.address)));
        } catch (const std::exception& error) {
            std::cerr << local.address << ": capability probe failed: " << error.what() << '\n';
        }
        resolved.emplace(local.address, std::move(local));
        runners.push_back(std::make_unique<RunnerSampler>(std::move(runner)));
    }

    for (const auto& server : config.servers) {
        if (!server.enabled) {
            continue;
        }
        try {
            auto [settings, sampler] = probeRemoteServer(server);
            resolved.emplace(settings.address, std::move(settings));
            runners.push_back(std::move(sampler));
        } catch (const ConnectionLost& error) {
            std::cerr << server.address << " is not used: " << error.what() << '\n';
            failures.emplace(server.address, InitialRunnerFailure{error.failureKind, error.what(), error.loginUrl});
        } catch (const std::exception& error) {
            std::cerr << server.address << " is not used: " << error.what() << '\n';
            failures.emplace(server.address, InitialRunnerFailure{SshFailureKind::Other, error.what(), {}});
        }
    }

    using Milliseconds = std::chrono::duration<double, std::milli>;
    for (const auto& sampler : runners) {
        const auto sample = sampler->waitForFirstSample();
        const auto& runner = sampler->getRunner();
        const Milliseconds elapsed = sample.elapsed;
        try {
            const auto& resources = sample.getResources();
            std::cout << runner.getAddress() << '\n'
                      << "  CPU:  " << resources.cpu << " available cores\n"
                      << "  RAM:  " << resources.ram << " bytes available\n"
                      << "  Swap: " << resources.swap << " bytes free\n";
            for (const auto& disk : runner.getDisks()) {
                const auto available = resources.disk.find(disk);
                std::cout << "  Disk " << disk << ": ";
                if (available == resources.disk.end()) {
                    std::cout << "unavailable\n";
                } else {
                    std::cout << available->second.freeBytes << " bytes available\n";
                }
            }
            std::cout << "  Probe time: " << elapsed.count() << " ms\n";
            if (const auto& caps = runner.getCapabilities(); caps.probed) {
                const auto osIt = caps.osRelease.find("ID");
                const auto osId = osIt == caps.osRelease.end() ? std::string("unknown") : osIt->second;
                std::cout << "  Capabilities: arch=" << (caps.architecture.empty() ? "unknown" : caps.architecture)
                          << ", os=" << osId
                          << ", backend=" << (caps.packageBackend.empty() ? "unknown" : caps.packageBackend)
                          << ", vm_jobs=" << (caps.vmJobsAllowed ? "yes" : "no (" + caps.vmReason + ")") << '\n';
            }
            std::cout << std::flush;
        } catch (const ConnectionLost& error) {
            std::cerr << runner.getAddress() << ": " << error.what() << " (" << elapsed.count() << " ms)\n";
            if (runner.getAddress() != "local") {
                failures.emplace(runner.getAddress(),
                                 InitialRunnerFailure{error.failureKind, error.what(), error.loginUrl});
            }
        } catch (const std::exception& error) {
            std::cerr << runner.getAddress() << ": " << error.what() << " (" << elapsed.count() << " ms)\n";
        }
    }
    return result;
}

Scheduler tryScheduler(SampledRunners runners, Proofs proofs, const std::filesystem::path& historyPath)
{
    Scheduler scheduler;
    scheduler.init(historyPath, std::move(proofs), std::move(runners));
    std::cout << "Loaded " << scheduler.getProofCount() << " proofs\n";
    return scheduler;
}

void loadRequestJobs(Scheduler& scheduler, const Request& request)
{
    const auto start = std::chrono::steady_clock::now();
    const auto added = scheduler.addTestCases(request.testCases);
    const std::chrono::duration<double, std::milli> elapsed = std::chrono::steady_clock::now() - start;
    if (added) {
        std::cout << '[' << request.id << "] Loaded the history of " << added << " new jobs (" << elapsed.count()
                  << " ms)\n";
    }
}
