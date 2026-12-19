#include "src/storage.hpp"

#include <algorithm>
#include <array>
#include <atomic>
#include <cerrno>
#include <charconv>
#include <cmath>
#include <cstdio>
#include <cstring>
#include <fcntl.h>
#include <fstream>
#include <iomanip>
#include <iostream>
#include <limits>
#include <locale>
#include <memory>
#include <sstream>
#include <stdexcept>
#include <sys/file.h>
#include <system_error>
#include <type_traits>
#include <unistd.h>

namespace {

template<typename Number>
std::optional<Number> parseHistoryNumber(std::string_view text, bool allowNegative = false)
{
    if (text.empty()) {
        return std::nullopt;
    }

    Number value{};
    const auto* last = text.data() + text.size();
    const auto [end, error] = std::from_chars(text.data(), last, value);
    bool valid = error == std::errc{} && end == last && (allowNegative || value >= 0);
    if constexpr (std::is_floating_point_v<Number>) {
        valid = valid && std::isfinite(value);
    }
    if (!valid) {
        throw std::invalid_argument("Invalid number '" + std::string(text) + "'");
    }
    return value;
}

bool readHistoryLine(std::istream& input, std::string& line)
{
    if (!std::getline(input, line)) {
        return false;
    }
    if (!line.empty() && line.back() == '\r') {
        line.pop_back();
    }
    return true;
}

std::optional<double> estimateHistoryMetric(std::vector<double>& values, bool useMaximum)
{
    if (values.empty()) {
        return std::nullopt;
    }

    // Nearest-rank p95 discards the highest five percent, rounded down.
    const auto discarded = useMaximum ? 0 : values.size() / 20;
    if (discarded == 0) {
        return *std::max_element(values.begin(), values.end());
    }
    const auto rank = values.end() - static_cast<std::ptrdiff_t>(discarded) - 1;
    std::nth_element(values.begin(), rank, values.end());
    return *rank;
}

}

Proofs loadProofs(const std::string& path)
{
    std::ifstream input(path);
    if (!input) {
        if (!std::filesystem::exists(path)) {
            return {};
        }
        throw std::runtime_error("Cannot open proof store " + path);
    }

    Proofs proofs;
    for (std::string line; std::getline(input, line);) {
        if (const auto key = parseJobKey(line)) {
            proofs.insert(*key);
        }
    }
    if (input.bad() || !input.eof()) {
        throw std::runtime_error("Cannot read proof store " + path);
    }
    return proofs;
}

void appendRecord(const std::string& path, const std::string& record, std::string_view header,
                  std::string_view legacyHeader)
{
    if (const auto parent = std::filesystem::path(path).parent_path(); !parent.empty()) {
        std::filesystem::create_directories(parent);
    }
    const int fd = open(path.c_str(), O_RDWR | O_APPEND | O_CREAT | O_CLOEXEC, 0600);
    if (fd < 0) {
        throw std::system_error(errno, std::generic_category(), "Cannot open " + path);
    }
    const auto closeFile = [](const int* file) { close(*file); };
    const std::unique_ptr<const int, decltype(closeFile)> file(&fd, closeFile);

    int locked;
    do {
        locked = flock(fd, LOCK_EX);
    } while (locked < 0 && errno == EINTR);
    if (locked < 0) {
        throw std::system_error(errno, std::generic_category(), "Cannot lock " + path);
    }

    const auto size = lseek(fd, 0, SEEK_END);
    char last = '\n';
    if (size < 0 || (size > 0 && pread(fd, &last, 1, size - 1) != 1)) {
        throw std::runtime_error("Cannot read the end of " + path);
    }
    std::string line;
    if (!header.empty() && static_cast<std::uintmax_t>(size) <= header.size()) {
        std::string prefix(static_cast<std::size_t>(size), '\0');
        if (size > 0 && pread(fd, prefix.data(), prefix.size(), 0) != size) {
            throw std::runtime_error("Cannot read the header of " + path);
        }
        const bool hasCompleteLegacyHeader = !legacyHeader.empty() && prefix.size() > legacyHeader.size() &&
            prefix.compare(0, legacyHeader.size(), legacyHeader) == 0 &&
            (prefix[legacyHeader.size()] == '\n' ||
             (prefix[legacyHeader.size()] == '\r' && prefix.size() > legacyHeader.size() + 1 &&
              prefix[legacyHeader.size() + 1] == '\n'));
        if (hasCompleteLegacyHeader) {
            if (last != '\n') {
                line = std::string(interruptedHistoryRow) + '\n';
            }
        } else {
            // An interrupted first append may have written just the start of the header.
            if (size > 0 && header.substr(0, prefix.size()) != prefix) {
                throw std::runtime_error("Invalid CSV header in " + path);
            }
            line = std::string(header.substr(prefix.size())) + '\n';
        }
    } else if (last != '\n') {
        // Delimit the torn record without changing any earlier bytes.
        if (!header.empty()) {
            line = interruptedHistoryRow;
        }
        line += '\n';
    }
    line += record;
    line += '\n';
    ssize_t written;
    do {
        written = write(fd, line.data(), line.size());
    } while (written < 0 && errno == EINTR);
    if (written != static_cast<ssize_t>(line.size())) {
        throw std::system_error(written < 0 ? errno : EIO, std::generic_category(),
                                "Cannot append to " + path);
    }
}

// Each machine's runs go to their own folder: local/ for this PC, server`<address>`/ for another, as loadHistory reads
// them.
void appendJobHistory(const std::filesystem::path& root, const std::string& runner, const std::string& jobId,
                      const TestRun& run)
{
    if (jobId.empty() || jobId.find('/') != std::string::npos || jobId.find('\0') != std::string::npos) {
        throw std::runtime_error("Invalid job ID for the history file: " + jobId);
    }
    if (runner.empty() || runner.find('/') != std::string::npos || runner.find('`') != std::string::npos) {
        throw std::runtime_error("Invalid runner for the history file: " + runner);
    }
    const auto directory = root / (runner == "local" ? std::string("local") : "server`" + runner + "`");
    std::filesystem::create_directories(directory);
    std::ostringstream row;
    row.imbue(std::locale::classic());
    row << std::setprecision(std::numeric_limits<double>::max_digits10);
    const auto field = [&](const auto& value) {
        if (value) {
            row << *value;
        }
    };
    field(run.timestamp_ms);
    row << ',';
    field(run.cpu_avg);
    row << ',';
    field(run.ram_peak);
    row << ',';
    field(run.ram_avg);
    row << ',';
    field(run.disk_peak);
    row << ',';
    field(run.duration_seconds);
    row << ',';
    field(run.exit_status);
    row << ',';
    if (run.dirty) {
        row << "dirty";
    }
    appendRecord((directory / (jobId + ".csv")).string(), row.str(), historyHeader, legacyHistoryHeader);
}

TestRun parseHistoryRow(std::string_view row)
{
    std::array<std::string_view, 8> fields{};
    std::size_t count = 0;
    while (true) {
        if (count >= fields.size()) {
            throw std::invalid_argument("Expected seven or eight columns");
        }
        const auto comma = row.find(',');
        if (comma == std::string_view::npos) {
            fields[count++] = row;
            break;
        }
        fields[count++] = row.substr(0, comma);
        row.remove_prefix(comma + 1);
    }
    if (count != 7 && count != 8) {
        throw std::invalid_argument("Expected seven or eight columns");
    }

    bool dirty = false;
    if (count == 8) {
        if (fields[7] == "dirty" || fields[7] == "1") {
            dirty = true;
        } else if (fields[7].empty() || fields[7] == "clean" || fields[7] == "0") {
            dirty = false;
        } else {
            throw std::invalid_argument("Invalid dirty marker '" + std::string(fields[7]) + "'");
        }
    }

    return {
        parseHistoryNumber<std::int64_t>(fields[0]),
        parseHistoryNumber<double>(fields[1]),
        parseHistoryNumber<std::int64_t>(fields[2]),
        parseHistoryNumber<std::int64_t>(fields[3]),
        parseHistoryNumber<std::int64_t>(fields[4]),
        parseHistoryNumber<double>(fields[5]),
        parseHistoryNumber<int>(fields[6], true),
        dirty,
    };
}

void loadHistoryFile(const std::filesystem::path& path, std::vector<TestRun>& runs)
{
    std::ifstream input(path);
    if (!input) {
        throw std::runtime_error("Cannot open job history " + path.string());
    }

    std::string line;
    const auto readHeader = readHistoryLine(input, line);
    if (input.eof() && !input.bad() && historyHeader.substr(0, line.size()) == line) {
        return;
    }
    if (!readHeader || (line != historyHeader && line != legacyHistoryHeader)) {
        throw std::runtime_error("Invalid CSV header in " + path.string());
    }

    for (std::size_t number = 2; readHistoryLine(input, line) && !input.eof(); ++number) {
        if (line.empty() || line == ",,,,,," || line == ",,,,,,," ||
            (line.size() >= interruptedHistoryRow.size() &&
             line.compare(line.size() - interruptedHistoryRow.size(), interruptedHistoryRow.size(),
                          interruptedHistoryRow) == 0)) {
            continue;
        }
        try {
            runs.push_back(parseHistoryRow(line));
        } catch (const std::invalid_argument& error) {
            throw std::runtime_error(path.string() + ":" + std::to_string(number) + ": " + error.what());
        }
    }
    if (input.bad() || !input.eof()) {
        throw std::runtime_error("Cannot read job history " + path.string());
    }
}

namespace {

std::optional<std::string> unwrapServerRunnerDir(std::string_view dirName)
{
    constexpr std::string_view serverPrefix = "server`";
    if (dirName.size() > serverPrefix.size() + 1 && startsWith(dirName, serverPrefix) && dirName.back() == '`') {
        return std::string(dirName.substr(serverPrefix.size(), dirName.size() - serverPrefix.size() - 1));
    }
    return std::nullopt;
}

bool isJsonNonNegInt(const nlohmann::json& value)
{
    return value.is_number_unsigned() || (value.is_number_integer() && value.get<std::int64_t>() >= 0);
}

}

void loadHistory(const std::filesystem::path& root, std::map<std::string, TestCase>& testCases)
{
    if (!std::filesystem::exists(root)) {
        return;
    }
    for (const auto& runnerDirectory : std::filesystem::directory_iterator(root)) {
        if (!runnerDirectory.is_directory()) {
            continue;
        }
        const auto dirName = runnerDirectory.path().filename().string();
        const auto runner = unwrapServerRunnerDir(dirName).value_or(dirName);

        for (const auto& file : std::filesystem::directory_iterator(runnerDirectory.path())) {
            if (file.path().extension() != ".csv" || !file.is_regular_file()) {
                continue;
            }
            const auto job = testCases.find(file.path().stem().string());
            if (job != testCases.end()) {
                loadHistoryFile(file.path(), job->second.pastRuns[runner]);
            }
        }
    }
}

namespace {

std::optional<nlohmann::json> summarizePassingRuns(const std::vector<const TestRun*>& runs)
{
    std::vector<const TestRun*> passed;
    passed.reserve(runs.size());
    for (const auto* r : runs) {
        if (!r->exit_status || *r->exit_status == 0) {
            passed.push_back(r);
        }
    }
    if (passed.empty()) {
        return std::nullopt;
    }

    struct MetricAccum
    {
        double sum = 0.0;
        std::uint64_t count = 0;
        double maxVal = 0.0;

        void add(double v) noexcept
        {
            sum += v;
            ++count;
            maxVal = std::max(maxVal, v);
        }
        double mean() const noexcept { return sum / static_cast<double>(count); }
    };
    MetricAccum sec, cpu, ram, disk;

    const TestRun* latest = nullptr;
    std::int64_t latestTs = std::numeric_limits<std::int64_t>::min();

    for (const auto* row : passed) {
        if (row->duration_seconds && std::isfinite(*row->duration_seconds) && *row->duration_seconds >= 0.0) {
            sec.add(*row->duration_seconds);
        }
        if (row->cpu_avg && std::isfinite(*row->cpu_avg) && *row->cpu_avg >= 0.0) {
            cpu.add(*row->cpu_avg);
        }
        if (row->ram_peak && *row->ram_peak >= 0) {
            ram.add(static_cast<double>(*row->ram_peak));
        }
        if (row->disk_peak && *row->disk_peak >= 0) {
            disk.add(static_cast<double>(*row->disk_peak));
        }
        const std::int64_t ts = row->timestamp_ms.value_or(std::numeric_limits<std::int64_t>::min());
        if (!latest || ts >= latestTs) {
            latest = row;
            latestTs = ts;
        }
    }

    nlohmann::json out{{"runs", static_cast<std::uint64_t>(passed.size())}};
    if (sec.count > 0) {
        out["mean_seconds"] = sec.mean();
        out["max_seconds"] = sec.maxVal;
    }
    if (cpu.count > 0) {
        const double mean = cpu.mean();
        out["average_cpus"] = mean;
        out["mean_average_cpus"] = mean;
        out["max_average_cpus"] = cpu.maxVal;
    }
    if (ram.count > 0) {
        out["peak"] = static_cast<std::uint64_t>(std::llround(ram.maxVal));
        out["mean_peak"] = ram.mean();
        out["max_peak"] = ram.maxVal;
    }
    if (disk.count > 0) {
        out["disk_peak"] = static_cast<std::uint64_t>(std::llround(disk.maxVal));
        out["mean_disk_peak"] = disk.mean();
        out["max_disk_peak"] = disk.maxVal;
    }
    if (latest) {
        if (latest->duration_seconds && std::isfinite(*latest->duration_seconds)) {
            out["seconds"] = *latest->duration_seconds;
        }
        if (latest->cpu_avg && latest->duration_seconds) {
            const double cpuSec = (*latest->cpu_avg) * (*latest->duration_seconds);
            if (std::isfinite(cpuSec)) {
                out["cpu_seconds"] = cpuSec;
            }
        }
        if (latest->timestamp_ms && *latest->timestamp_ms >= 0) {
            out["at"] = static_cast<std::uint64_t>(*latest->timestamp_ms / 1000);
        }
    }
    return out;
}

}

void HistoryStore::loadAll(const std::filesystem::path& root)
{
    std::map<std::string, std::map<std::string, std::vector<TestRun>>> loaded;
    std::error_code ec;
    if (std::filesystem::is_directory(root, ec) && !ec) {
        for (std::filesystem::directory_iterator rIt(root, ec), rEnd; !ec && rIt != rEnd; rIt.increment(ec)) {
            std::error_code dirEc;
            if (!rIt->is_directory(dirEc) || dirEc) {
                continue;
            }
            const auto dirName = rIt->path().filename().string();
            std::string runner;
            if (auto unwrapped = unwrapServerRunnerDir(dirName)) {
                runner = std::move(*unwrapped);
            } else if (dirName == "local") {
                runner = "local";
            } else {
                continue;
            }
            std::error_code fEc;
            for (std::filesystem::directory_iterator fIt(rIt->path(), fEc), fEnd; !fEc && fIt != fEnd;
                 fIt.increment(fEc)) {
                std::error_code fileEc;
                if (fIt->path().extension() != ".csv" || !fIt->is_regular_file(fileEc) || fileEc) {
                    continue;
                }
                const auto jobId = fIt->path().stem().string();
                if (jobId.empty()) {
                    continue;
                }
                std::vector<TestRun> runs;
                try {
                    loadHistoryFile(fIt->path(), runs);
                } catch (const std::exception& error) {
                    std::cerr << "Ignoring unreadable history file " << fIt->path().string() << ": "
                              << error.what() << '\n';
                    continue;
                }
                if (!runs.empty()) {
                    loaded[jobId][runner] = std::move(runs);
                }
            }
        }
    }
    const std::lock_guard lock(mutex);
    byJob = std::move(loaded);
    revision_ = byJob.empty() ? 0 : 1;
}

std::uint64_t HistoryStore::recordRun(const std::string& jobId, const std::string& runner, const TestRun& run)
{
    const std::lock_guard lock(mutex);
    byJob[jobId][runner].push_back(run);
    return ++revision_;
}

void HistoryStore::setDefaultJobMemoryLimit(std::int64_t bytes)
{
    const std::lock_guard lock(mutex);
    defaultJobMemoryLimit_ = bytes;
}

std::int64_t HistoryStore::defaultJobMemoryLimit() const
{
    const std::lock_guard lock(mutex);
    return defaultJobMemoryLimit_;
}

void HistoryStore::noteDeclaredJobMemoryLimit(const std::string& jobId, std::int64_t bytes)
{
    const std::lock_guard lock(mutex);
    if (bytes > 0) {
        declaredJobMemoryLimits[jobId] = bytes;
    } else {
        declaredJobMemoryLimits.erase(jobId);
    }
}

std::uint64_t HistoryStore::revision() const noexcept
{
    const std::lock_guard lock(mutex);
    return revision_;
}

std::map<std::string, std::vector<TestRun>> HistoryStore::copyJobRuns(const std::string& jobId) const
{
    const std::lock_guard lock(mutex);
    const auto it = byJob.find(jobId);
    if (it == byJob.end()) {
        return {};
    }
    return it->second;
}

nlohmann::json HistoryStore::jobStatsJson(std::uint64_t sinceRevision) const
{
    const std::lock_guard lock(mutex);
    if (sinceRevision != 0 && sinceRevision == revision_) {
        return {{"done", true}, {"unchanged", true}, {"history_revision", revision_}};
    }
    nlohmann::json jobsObj = nlohmann::json::object();
    for (const auto& [jobId, runners] : byJob) {
        std::vector<const TestRun*> combined;
        nlohmann::json byRunnerObj = nlohmann::json::object();
        std::optional<std::int64_t> cleanRamMax;
        std::optional<std::int64_t> cleanDiskMax;
        std::optional<std::int64_t> dirtyRamMax;
        std::optional<std::int64_t> dirtyDiskMax;
        const auto declared = declaredJobMemoryLimits.find(jobId);
        const auto ceiling = effectiveJobMemoryLimit(declared == declaredJobMemoryLimits.end() ? 0 : declared->second,
                                                     defaultJobMemoryLimit_);
        for (const auto& [runner, runs] : runners) {
            std::vector<const TestRun*> ptrs;
            ptrs.reserve(runs.size());
            for (const auto& r : runs) {
                ptrs.push_back(&r);
                combined.push_back(&r);
                if (r.ram_peak && *r.ram_peak >= 0 && !exceedsJobMemoryCeiling(r, ceiling)) {
                    auto& target = r.dirty ? dirtyRamMax : cleanRamMax;
                    target = target ? std::max(*target, *r.ram_peak) : *r.ram_peak;
                }
                if (r.disk_peak && *r.disk_peak >= 0) {
                    auto& target = r.dirty ? dirtyDiskMax : cleanDiskMax;
                    target = target ? std::max(*target, *r.disk_peak) : *r.disk_peak;
                }
            }
            if (auto runnerSummary = summarizePassingRuns(ptrs)) {
                byRunnerObj[runner] = std::move(*runnerSummary);
            }
        }
        nlohmann::json entry = nlohmann::json::object();
        if (auto overall = summarizePassingRuns(combined)) {
            entry["overall"] = std::move(*overall);
        }
        if (!byRunnerObj.empty()) {
            entry["by_runner"] = std::move(byRunnerObj);
        }
        const auto estRam = cleanRamMax ? cleanRamMax : dirtyRamMax;
        const auto estDisk = cleanDiskMax ? cleanDiskMax : dirtyDiskMax;
        if (estRam) {
            entry["estimate_ram_peak_bytes"] = *estRam;
        }
        if (estDisk) {
            entry["estimate_disk_peak_bytes"] = *estDisk;
        }
        if (!entry.empty()) {
            jobsObj[jobId] = std::move(entry);
        }
    }
    return {{"done", true},
            {"unchanged", false},
            {"history_revision", revision_},
            {"jobs", std::move(jobsObj)}};
}

nlohmann::json HistoryStore::jobHistoryJson(const std::string& jobId) const
{
    const std::lock_guard lock(mutex);
    struct RowRef
    {
        std::int64_t sortTs = 0;
        std::string runner;
        const TestRun* run = nullptr;
    };
    std::vector<RowRef> all;
    if (const auto jobIt = byJob.find(jobId); jobIt != byJob.end()) {
        for (const auto& [runner, runs] : jobIt->second) {
            for (const auto& r : runs) {
                all.push_back({r.timestamp_ms.value_or(0), runner, &r});
            }
        }
    }
    std::stable_sort(all.begin(), all.end(), [](const RowRef& left, const RowRef& right) {
        return left.sortTs < right.sortTs;
    });
    auto rows = nlohmann::json::array();
    for (const auto& item : all) {
        const auto& r = *item.run;
        nlohmann::json row{{"runner", item.runner}, {"dirty", r.dirty}};
        if (r.timestamp_ms) {
            row["timestamp_ms"] = *r.timestamp_ms;
        }
        if (r.cpu_avg) {
            row["cpu_avg_cores"] = *r.cpu_avg;
        }
        if (r.ram_peak) {
            row["ram_peak_bytes"] = *r.ram_peak;
        }
        if (r.ram_avg) {
            row["ram_avg_bytes"] = *r.ram_avg;
        }
        if (r.disk_peak) {
            row["disk_peak_bytes"] = *r.disk_peak;
        }
        if (r.duration_seconds) {
            row["duration_seconds"] = *r.duration_seconds;
        }
        if (r.exit_status) {
            row["exit_status"] = *r.exit_status;
        }
        rows.push_back(std::move(row));
    }
    return {{"done", true}, {"job", jobId}, {"history_revision", revision_}, {"rows", std::move(rows)}};
}

// The scratch a run of `job` keeps in a memory /tmp, which counts as memory the run uses, or 0 if its /tmp stays on
// disk. The job's definition says which: their tests write with many small synchronous writes, which on a disk wait
// for the device and in memory cost nothing.
std::int64_t tmpfsScratchEstimate(const TestCase& job)
{
    return job.kind == "tests" ? job.privateScratch : 0;
}

// The size limit of a memory /tmp: the job's own, or 4 GiB. It takes memory only for what is written.
std::int64_t tmpfsScratchSize(const TestCase& job)
{
    return job.privateScratchSize > 0 ? job.privateScratchSize : defaultPrivateScratchSize;
}

std::optional<RunEstimate> estimateDemand(const TestCase& job, const std::string& runner,
                                          std::int64_t defaultJobMemoryLimit)
{
    const std::int64_t ceiling = effectiveJobMemoryLimit(job, defaultJobMemoryLimit);
    struct Measurements
    {
        std::vector<double> cpu;
        std::vector<double> duration;
        std::vector<double> ramAverage;
        std::optional<std::int64_t> ramPeak;
        std::optional<std::int64_t> diskPeak;
    };

    // Prefer clean runs exclusively: when any clean runs exist and provide an estimate, every dirty run is ignored.
    // Only when no clean runs provide an estimate do dirty runs supply the demand estimate.
    const auto estimateFrom = [&](bool dirtyOnly) -> std::optional<RunEstimate> {
        // Duration, CPU, and avg RAM use successful runs (failed runs may hang/end early), falling
        // back to failed runs only if none succeeded; missing exit status counts as successful.
        // Peak RAM/disk include failed runs because OOM/disk-full runs show true maximums.
        Measurements local;
        Measurements fallback;
        Measurements localFailed;
        Measurements fallbackFailed;
        for (const auto& [address, runs] : job.pastRuns) {
            const bool here = address == runner;
            for (const auto& run : runs) {
                if (run.dirty != dirtyOnly) {
                    continue;
                }
                const bool failed = run.exit_status && *run.exit_status != 0;
                auto& measurements = here ? (failed ? localFailed : local) : (failed ? fallbackFailed : fallback);
                if (run.cpu_avg) {
                    measurements.cpu.push_back(*run.cpu_avg);
                }
                if (run.duration_seconds) {
                    measurements.duration.push_back(*run.duration_seconds);
                }
                // A run that swapped past the job's ceiling says nothing about the memory the job needs.
                if (!exceedsJobMemoryCeiling(run, ceiling)) {
                    if (run.ram_avg) {
                        measurements.ramAverage.push_back(static_cast<double>(*run.ram_avg));
                    }
                    measurements.ramPeak = std::max(measurements.ramPeak, run.ram_peak);
                }
                measurements.diskPeak = std::max(measurements.diskPeak, run.disk_peak);
            }
        }
        // This runner's successful runs first, then other runners' successful runs, then failed runs likewise.
        const auto measured = [&](std::vector<double> Measurements::*metric) -> std::vector<double>& {
            for (auto* measurements : {&local, &fallback, &localFailed, &fallbackFailed}) {
                if (!(measurements->*metric).empty()) {
                    return measurements->*metric;
                }
            }
            return local.*metric;
        };
        // Peak RAM/disk prefer successful runs on this runner (or fallback runners if this runner has no
        // successful runs), while letting a higher peak from a failed run on this runner raise the upper bound
        // without letting an early tiny failure shadow cross-runner successful peaks.
        const auto measuredPeak = [&](std::optional<std::int64_t> Measurements::*metric) -> std::optional<std::int64_t> {
            const auto& loc = local.*metric;
            const auto& locFail = localFailed.*metric;
            const auto& fb = fallback.*metric;
            const auto& fbFail = fallbackFailed.*metric;
            if (loc) {
                return std::max(loc, locFail);
            }
            if (fb) {
                return std::max(fb, locFail);
            }
            if (locFail) {
                return locFail;
            }
            return fbFail;
        };

        const bool useMaximum = job.kind == "build";
        const auto cpu = estimateHistoryMetric(measured(&Measurements::cpu), useMaximum);
        const auto duration = estimateHistoryMetric(measured(&Measurements::duration), useMaximum);
        // The peak is the most any run reached, so that every run's peak fits into physical RAM; the
        // average is estimated like CPU.
        const auto ram = measuredPeak(&Measurements::ramPeak);
        const auto average = estimateHistoryMetric(measured(&Measurements::ramAverage), useMaximum);
        const auto disk = measuredPeak(&Measurements::diskPeak);
        if (!cpu || !ram || !duration) {
            return std::nullopt;
        }
        // Every machine gives a run whose definition asks for a memory scratch a tmpfs, which counts towards its memory.
        const auto scratch = tmpfsScratchEstimate(job);
        const auto withScratch = [scratch](std::int64_t bytes) {
            return bytes + std::min(scratch, std::numeric_limits<std::int64_t>::max() - bytes);
        };
        const auto ramPeak = withScratch(*ram);
        // A run without a recorded average is expected to hold its peak throughout.
        const auto ramAverage = average ? std::min(withScratch(std::llround(*average)), ramPeak) : ramPeak;
        // CPU floor prevents overpacking hosts during VM/build low-CPU startup prologues before
        // multi-core bursts.
        constexpr double vmCpuFloor = 2.0;
        constexpr double buildCpuFloor = 2.0;
        const double cpuFloor =
            job.kind == "vm" ? vmCpuFloor : (job.kind == "build" ? std::min(std::max(*cpu, 0.0), buildCpuFloor) : 0.0);
        return RunEstimate{std::max(*cpu, cpuFloor), ramPeak, ramAverage, disk, *duration, cpuFloor};
    };

    if (auto clean = estimateFrom(false)) {
        return clean;
    }
    if (auto dirty = estimateFrom(true)) {
        return dirty;
    }
    const auto scratch = tmpfsScratchEstimate(job);
    const auto withScratch = [scratch](std::int64_t bytes) {
        return bytes + std::min(scratch, std::numeric_limits<std::int64_t>::max() - bytes);
    };

    // Ad-hoc commands without recorded history (unkeyed runs, or the first run of an opted-in
    // `history_key`) plan with a conservative default estimate instead of draining a runner to idle.
    if (job.adHoc) {
        constexpr std::int64_t defaultAdHocRam = 4'096 * mib;
        const std::int64_t adHocRam = (job.memoryLimit > 0)
            ? std::min(job.memoryLimit, defaultJobMemoryLimitBytes)
            : defaultAdHocRam;
        const std::int64_t ramPeak = withScratch(adHocRam);
        const double cpuFloor = job.kind == "vm" ? 2.0 : 0.0;
        return RunEstimate{std::max(2.0, cpuFloor), ramPeak, ramPeak, std::nullopt, 60.0, cpuFloor, true};
    }

    // No recorded history exists yet for this job. When its definition provides fallback RAM/disk estimates,
    // apply a +50% safety margin so fresh installations can schedule jobs in parallel on the very first run.
    // Recorded history (clean or dirty) completely supersedes this fallback.
    if (job.estimatedRam.has_value() && *job.estimatedRam > 0) {
        const auto withSafetyMargin = [](std::int64_t bytes) -> std::int64_t {
            if (bytes <= 0) {
                return 0;
            }
            constexpr std::int64_t maxSafe = (std::numeric_limits<std::int64_t>::max() - 1) / 3;
            if (bytes > maxSafe) {
                return std::numeric_limits<std::int64_t>::max();
            }
            return (bytes * 3 + 1) / 2;
        };
        const std::int64_t safeRam = std::min(ceiling, withSafetyMargin(*job.estimatedRam));
        const std::int64_t ramPeak = withScratch(safeRam);
        std::optional<std::int64_t> diskPeak = std::nullopt;
        if (job.estimatedDisk.has_value() && *job.estimatedDisk >= 0) {
            diskPeak = withSafetyMargin(*job.estimatedDisk);
        }
        constexpr double vmCpuFloor = 2.0;
        constexpr double buildCpuFloor = 2.0;
        double fallbackCpu = 2.0;
        if (job.kind == "format" || job.kind == "check") {
            fallbackCpu = 1.0;
        } else if (job.kind == "build") {
            fallbackCpu = 4.0;
        } else if (job.kind == "vm") {
            fallbackCpu = vmCpuFloor;
        }
        const double cpuFloor =
            job.kind == "vm" ? vmCpuFloor : (job.kind == "build" ? std::min(fallbackCpu, buildCpuFloor) : 0.0);
        constexpr double fallbackDurationSeconds = 30.0;
        return RunEstimate{std::max(fallbackCpu, cpuFloor), ramPeak, ramPeak, diskPeak, fallbackDurationSeconds,
                           cpuFloor, false, true};
    }

    // New non-VM catalog jobs without history or explicit estimated_ram_mib (for example newly split crates)
    // get conservative kind-based fallback estimates so they run in parallel instead of draining a runner
    // repeatedly. VM jobs (and unknown kinds) remain exclusive until measured.
    double kindCpu = 0.0;
    std::int64_t kindRam = 0;
    double kindDuration = 0.0;
    double kindCpuFloor = 0.0;
    if (job.kind == "format") {
        kindCpu = 1.0;
        kindRam = 512 * mib;
        kindDuration = 10.0;
    } else if (job.kind == "check" || job.kind == "tests") {
        kindCpu = 2.0;
        kindRam = 4'096 * mib;
        kindDuration = 60.0;
    } else if (job.kind == "build") {
        kindCpu = 4.0;
        kindRam = 8'192 * mib;
        kindDuration = 120.0;
        kindCpuFloor = 2.0;
    } else {
        return std::nullopt;
    }
    const std::int64_t safeRam = std::min(ceiling, kindRam);
    const std::int64_t ramPeak = withScratch(safeRam);
    return RunEstimate{std::max(kindCpu, kindCpuFloor), ramPeak, ramPeak, std::nullopt, kindDuration, kindCpuFloor,
                       true};
}

void writeFileAtomic(const std::filesystem::path& path, std::string_view content)
{
    if (const auto parent = path.parent_path(); !parent.empty()) {
        std::filesystem::create_directories(parent);
    }
    static std::atomic<std::uint64_t> counter{0};
    const auto tempPath = path.parent_path() /
        ("." + path.filename().string() + ".tmp." + std::to_string(getpid()) + "." +
         std::to_string(counter.fetch_add(1, std::memory_order_relaxed)));
    int fd = open(tempPath.c_str(), O_WRONLY | O_CREAT | O_EXCL | O_CLOEXEC, 0600);
    if (fd < 0) {
        throw std::system_error(errno, std::generic_category(), "Cannot create " + tempPath.string());
    }
    try {
        std::string_view rest = content;
        while (!rest.empty()) {
            const auto written = write(fd, rest.data(), rest.size());
            if (written < 0) {
                if (errno == EINTR) {
                    continue;
                }
                throw std::system_error(errno, std::generic_category(), "Cannot write " + tempPath.string());
            }
            rest.remove_prefix(static_cast<std::size_t>(written));
        }
        if (fsync(fd) != 0) {
            throw std::system_error(errno, std::generic_category(), "Cannot sync " + tempPath.string());
        }
        const int closeResult = close(fd);
        fd = -1;
        if (closeResult != 0) {
            throw std::system_error(errno, std::generic_category(), "Cannot close " + tempPath.string());
        }
    } catch (...) {
        if (fd >= 0) {
            close(fd);
        }
        unlink(tempPath.c_str());
        throw;
    }
    if (std::rename(tempPath.c_str(), path.c_str()) != 0) {
        const int err = errno;
        unlink(tempPath.c_str());
        throw std::system_error(err, std::generic_category(), "Cannot replace " + path.string());
    }
}

namespace {

std::filesystem::path nextRequestIdPath(const std::filesystem::path& stateDir)
{
    return stateDir / "next-request-id";
}

std::filesystem::path requestsDirectory(const std::filesystem::path& stateDir)
{
    return stateDir / "requests";
}

std::filesystem::path requestRecordPath(const std::filesystem::path& stateDir, std::uint64_t id)
{
    return requestsDirectory(stateDir) / (std::to_string(id) + ".json");
}

std::uint64_t directorySizeBytes(const std::filesystem::path& root)
{
    std::uint64_t total = 0;
    std::error_code ec;
    for (std::filesystem::recursive_directory_iterator it(root, std::filesystem::directory_options::skip_permission_denied, ec),
         end;
         !ec && it != end; it.increment(ec)) {
        std::error_code entryEc;
        if (it->is_symlink(entryEc) || entryEc) {
            continue;
        }
        if (it->is_regular_file(entryEc) && !entryEc) {
            const auto size = it->file_size(entryEc);
            if (!entryEc) {
                total += static_cast<std::uint64_t>(size);
            }
        }
    }
    return total;
}

struct RetentionCandidate
{
    std::filesystem::path path;
    std::string name;
    std::filesystem::file_time_type mtime;
    std::uint64_t bytes = 0;
};

void makeTreeWritable(const std::filesystem::path& root) noexcept
{
    std::error_code ec;
    const auto st = std::filesystem::symlink_status(root, ec);
    if (ec || std::filesystem::is_symlink(st) || !std::filesystem::is_directory(st)) {
        return;
    }
    std::filesystem::permissions(
        root, std::filesystem::perms::owner_read | std::filesystem::perms::owner_write |
                  std::filesystem::perms::owner_exec,
        std::filesystem::perm_options::add, ec);
    std::vector<std::filesystem::path> stack{root};
    while (!stack.empty()) {
        const auto current = std::move(stack.back());
        stack.pop_back();
        std::error_code itEc;
        for (std::filesystem::directory_iterator it(current, itEc), end; !itEc && it != end; it.increment(itEc)) {
            std::error_code entryEc;
            const auto entrySt = it->symlink_status(entryEc);
            if (entryEc || std::filesystem::is_symlink(entrySt)) {
                continue;
            }
            if (std::filesystem::is_directory(entrySt)) {
                std::filesystem::permissions(
                    it->path(), std::filesystem::perms::owner_read | std::filesystem::perms::owner_write |
                                    std::filesystem::perms::owner_exec,
                    std::filesystem::perm_options::add, entryEc);
                stack.push_back(it->path());
            }
        }
    }
}

template<typename RemoveFn>
SweepSummary applyRetention(std::vector<RetentionCandidate>& candidates, const RetentionPolicy& policy,
                            std::filesystem::file_time_type now, RemoveFn&& removeEntry)
{
    std::sort(candidates.begin(), candidates.end(), [](const RetentionCandidate& left, const RetentionCandidate& right) {
        if (left.mtime != right.mtime) {
            return left.mtime > right.mtime;
        }
        return left.name > right.name;
    });

    SweepSummary summary;
    std::size_t keptCount = 0;
    std::uint64_t keptBytes = 0;
    for (const auto& candidate : candidates) {
        const bool tooOld = policy.maxAge.count() > 0 && now > candidate.mtime && (now - candidate.mtime) > policy.maxAge;
        const bool tooMany = policy.maxEntries > 0 && keptCount >= policy.maxEntries;
        const bool tooLarge = policy.maxBytes > 0 && keptCount > 0 && keptBytes + candidate.bytes > policy.maxBytes;
        if (tooOld || tooMany || tooLarge) {
            if (removeEntry(candidate.path)) {
                ++summary.dirsPruned;
                summary.bytesReclaimed += candidate.bytes;
            }
        } else {
            ++keptCount;
            keptBytes += candidate.bytes;
        }
    }
    return summary;
}

SweepSummary applyDirectoryRetention(std::vector<RetentionCandidate>& candidates, const RetentionPolicy& policy,
                                     std::filesystem::file_time_type now)
{
    return applyRetention(candidates, policy, now, [](const std::filesystem::path& path) {
        std::error_code ec;
        makeTreeWritable(path);
        std::filesystem::remove_all(path, ec);
        return !ec;
    });
}

SweepSummary pruneLocalEntries(const std::filesystem::path& dir, const RetentionPolicy& policy,
                               std::optional<std::filesystem::file_time_type> now, bool directories)
{
    std::error_code ec;
    if (!std::filesystem::is_directory(dir, ec) || ec) {
        return {};
    }
    const auto referenceNow = now.value_or(std::filesystem::file_time_type::clock::now());
    std::vector<RetentionCandidate> candidates;
    for (std::filesystem::directory_iterator it(dir, ec), end; !ec && it != end; it.increment(ec)) {
        std::error_code entryEc;
        if (it->is_symlink(entryEc) || entryEc) {
            continue;
        }
        const bool rightKind = directories ? it->is_directory(entryEc) : it->is_regular_file(entryEc);
        if (!rightKind || entryEc) {
            continue;
        }
        const auto mtime = std::filesystem::last_write_time(it->path(), entryEc);
        if (entryEc) {
            continue;
        }
        std::uint64_t bytes = 0;
        if (policy.maxBytes > 0) {
            if (directories) {
                bytes = directorySizeBytes(it->path());
            } else {
                const auto fileBytes = std::filesystem::file_size(it->path(), entryEc);
                bytes = entryEc ? 0 : fileBytes;
            }
        }
        candidates.push_back({it->path(), it->path().filename().string(), mtime, bytes});
    }
    if (directories) {
        return applyDirectoryRetention(candidates, policy, referenceNow);
    }
    return applyRetention(candidates, policy, referenceNow, [](const std::filesystem::path& path) {
        std::error_code rmEc;
        return std::filesystem::remove(path, rmEc) && !rmEc;
    });
}

}

std::uint64_t loadNextRequestId(const std::filesystem::path& stateDir)
{
    std::uint64_t nextId = 1;
    std::ifstream input(nextRequestIdPath(stateDir));
    if (input) {
        std::string token;
        if (input >> token) {
            if (const auto parsed = parseId(token); parsed && *parsed >= 1) {
                nextId = std::max(nextId, *parsed);
            }
        }
    }
    std::error_code ec;
    const auto reqDir = requestsDirectory(stateDir);
    if (std::filesystem::is_directory(reqDir, ec) && !ec) {
        for (std::filesystem::directory_iterator it(reqDir, ec), end; !ec && it != end; it.increment(ec)) {
            if (it->path().extension() != ".json") {
                continue;
            }
            if (const auto parsed = parseId(it->path().stem().string()); parsed && *parsed >= nextId) {
                nextId = *parsed + 1;
            }
        }
    }
    return nextId;
}

void saveNextRequestId(const std::filesystem::path& stateDir, std::uint64_t nextId)
{
    writeFileAtomic(nextRequestIdPath(stateDir), std::to_string(std::max<std::uint64_t>(1, nextId)) + "\n");
}

void saveEndedRequestRecord(const std::filesystem::path& stateDir, std::uint64_t id,
                            const nlohmann::json& statusRecord, std::size_t maxRetained)
{
    const auto reqDir = requestsDirectory(stateDir);
    writeFileAtomic(requestRecordPath(stateDir, id),
                    statusRecord.dump(-1, ' ', false, nlohmann::json::error_handler_t::replace) + "\n");
    if (maxRetained == 0) {
        return;
    }
    struct StoredRecord
    {
        std::uint64_t id = 0;
        std::filesystem::file_time_type mtime{};
        std::filesystem::path path;
    };
    std::vector<StoredRecord> stored;
    std::error_code ec;
    for (std::filesystem::directory_iterator it(reqDir, ec), end; !ec && it != end; it.increment(ec)) {
        if (it->path().extension() != ".json") {
            continue;
        }
        if (const auto parsed = parseId(it->path().stem().string())) {
            std::error_code mtEc;
            const auto mtime = std::filesystem::last_write_time(it->path(), mtEc);
            stored.push_back({*parsed, mtEc ? std::filesystem::file_time_type::min() : mtime, it->path()});
        }
    }
    if (stored.size() <= maxRetained) {
        return;
    }
    // Evict oldest-finished records first, never evicting the record that was just written.
    std::sort(stored.begin(), stored.end(), [](const StoredRecord& left, const StoredRecord& right) {
        if (left.mtime != right.mtime) {
            return left.mtime < right.mtime;
        }
        return left.id < right.id;
    });
    std::size_t toRemove = stored.size() - maxRetained;
    for (const auto& entry : stored) {
        if (toRemove == 0) {
            break;
        }
        if (entry.id == id) {
            continue;
        }
        std::error_code rmEc;
        std::filesystem::remove(entry.path, rmEc);
        --toRemove;
    }
}

std::optional<nlohmann::json> loadEndedRequestRecord(const std::filesystem::path& stateDir, std::uint64_t id)
{
    const auto path = requestRecordPath(stateDir, id);
    std::ifstream input(path);
    if (!input) {
        return std::nullopt;
    }
    try {
        auto parsed = nlohmann::json::parse(input);
        if (parsed.is_object() && parsed.contains("id") && isJsonNonNegInt(parsed["id"]) &&
            parsed["id"].get<std::uint64_t>() == id) {
            return parsed;
        }
    } catch (const nlohmann::json::exception&) {
    }
    return std::nullopt;
}

std::optional<nlohmann::json> loadEndedRequestRecordByAttemptId(const std::filesystem::path& stateDir,
                                                                std::string_view attemptId)
{
    if (attemptId.empty()) {
        return std::nullopt;
    }
    const auto reqDir = requestsDirectory(stateDir);
    std::error_code ec;
    if (!std::filesystem::is_directory(reqDir, ec) || ec) {
        return std::nullopt;
    }
    std::vector<std::pair<std::uint64_t, std::filesystem::path>> candidates;
    for (std::filesystem::directory_iterator it(reqDir, ec), end; !ec && it != end; it.increment(ec)) {
        if (it->path().extension() != ".json") {
            continue;
        }
        if (const auto parsedId = parseId(it->path().stem().string())) {
            candidates.emplace_back(*parsedId, it->path());
        }
    }
    std::sort(candidates.begin(), candidates.end(),
              [](const auto& left, const auto& right) { return left.first > right.first; });
    for (const auto& [id, path] : candidates) {
        static_cast<void>(id);
        std::ifstream input(path);
        if (!input) {
            continue;
        }
        try {
            auto parsed = nlohmann::json::parse(input);
            if (parsed.is_object() && parsed.contains("attempt_id") && parsed["attempt_id"].is_string() &&
                parsed["attempt_id"].get<std::string>() == attemptId) {
                return parsed;
            }
        } catch (const nlohmann::json::exception&) {
        }
    }
    return std::nullopt;
}

nlohmann::json verdictFromStatusRecord(const nlohmann::json& statusRecord)
{
    const auto id = (statusRecord.contains("id") && isJsonNonNegInt(statusRecord["id"]))
        ? statusRecord["id"].get<std::uint64_t>()
        : std::uint64_t{0};
    const auto state = (statusRecord.contains("state") && statusRecord["state"].is_string())
        ? statusRecord["state"].get<std::string>()
        : std::string("unknown");
    nlohmann::json reply{
        {"done", true},
        {"id", id},
        {"state", state},
    };
    if (statusRecord.contains("replacedBy") && !statusRecord.at("replacedBy").is_null()) {
        reply["replacedBy"] = statusRecord.at("replacedBy");
    }
    if (statusRecord.contains("reason") && !statusRecord.at("reason").is_null()) {
        reply["reason"] = statusRecord.at("reason");
    }
    return reply;
}

SweepSummary sweepLocalWorkspaces(const std::filesystem::path& diskDir,
                                  const std::set<std::filesystem::path>& activeWorkspaceRoots,
                                  const RetentionPolicy& logPolicy, bool sweepOrphanedData,
                                  std::optional<std::filesystem::file_time_type> now,
                                  const std::string& ownerTag,
                                  std::chrono::hours foreignOrphanMinAge)
{
    SweepSummary total;
    std::error_code ec;
    if (!std::filesystem::is_directory(diskDir, ec) || ec) {
        return total;
    }
    const auto referenceNow = now.value_or(std::filesystem::file_time_type::clock::now());
    std::set<std::filesystem::path> normalizedActive;
    for (const auto& root : activeWorkspaceRoots) {
        std::error_code normEc;
        auto canon = std::filesystem::weakly_canonical(root, normEc);
        normalizedActive.insert(normEc ? root.lexically_normal() : canon);
    }

    std::vector<RetentionCandidate> endedDirs;
    for (std::filesystem::directory_iterator it(diskDir, ec), end; !ec && it != end; it.increment(ec)) {
        std::error_code entryEc;
        if (it->is_symlink(entryEc) || entryEc || !it->is_directory(entryEc) || entryEc) {
            continue;
        }
        const auto name = it->path().filename().string();
        if (name.rfind("sds-execution-", 0) != 0) {
            continue;
        }
        std::error_code canonEc;
        const auto canonPath = std::filesystem::weakly_canonical(it->path(), canonEc);
        const auto& checkPath = canonEc ? it->path().lexically_normal() : canonPath;
        if (normalizedActive.count(checkPath) != 0) {
            continue;
        }

        const auto dataDir = it->path() / "data";
        const bool hasData = std::filesystem::exists(dataDir, entryEc) && !entryEc;
        if (hasData) {
            if (!sweepOrphanedData) {
                continue;
            }
            if (!ownerTag.empty()) {
                std::string dirOwner;
                std::ifstream ownerFile(dataDir / ".sds-owner");
                if (ownerFile) {
                    std::getline(ownerFile, dirOwner);
                    while (!dirOwner.empty() && (dirOwner.back() == '\r' || dirOwner.back() == '\n')) {
                        dirOwner.pop_back();
                    }
                }
                if (dirOwner != ownerTag) {
                    std::error_code mtEc;
                    auto newest = std::filesystem::last_write_time(dataDir, mtEc);
                    if (mtEc) {
                        continue;
                    }
                    const auto logsDir = it->path() / "logs";
                    const auto logsMtime = std::filesystem::last_write_time(logsDir, mtEc);
                    if (!mtEc && logsMtime > newest) {
                        newest = logsMtime;
                    }
                    if (referenceNow <= newest || referenceNow - newest < foreignOrphanMinAge) {
                        continue;
                    }
                }
            }
            const auto dataBytes = directorySizeBytes(dataDir);
            makeTreeWritable(dataDir);
            std::filesystem::remove_all(dataDir, entryEc);
            if (!entryEc) {
                ++total.orphanedDataRemoved;
                total.bytesReclaimed += dataBytes;
            } else {
                continue;
            }
        }

        const auto mtime = std::filesystem::last_write_time(it->path(), entryEc);
        if (entryEc) {
            continue;
        }
        const auto bytes = logPolicy.maxBytes > 0 ? directorySizeBytes(it->path()) : 0;
        endedDirs.push_back({it->path(), name, mtime, bytes});
    }

    const auto pruned = applyDirectoryRetention(endedDirs, logPolicy, referenceNow);
    total.dirsPruned += pruned.dirsPruned;
    total.bytesReclaimed += pruned.bytesReclaimed;
    return total;
}

SweepSummary pruneLocalArtifactDirs(const std::filesystem::path& artifactsDir, const RetentionPolicy& policy,
                                    std::optional<std::filesystem::file_time_type> now)
{
    return pruneLocalEntries(artifactsDir, policy, now, /*directories=*/true);
}

SweepSummary pruneLocalLogFiles(const std::filesystem::path& logsDir, const RetentionPolicy& policy,
                                std::optional<std::filesystem::file_time_type> now)
{
    return pruneLocalEntries(logsDir, policy, now, /*directories=*/false);
}
