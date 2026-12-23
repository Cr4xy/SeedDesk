#include "src/common.hpp"
#include "src/config.hpp"
#include "src/host.hpp"
#include "src/planner.hpp"
#include "src/proof_store.hpp"
#include "src/selection.hpp"
#include "src/service.hpp"
#include "src/storage.hpp"
#include "tests/sim_fuzzer.hpp"
#include "third-party/nlohmann/json.hpp"

#include <algorithm>
#include <array>
#include <atomic>
#include <chrono>
#include <cmath>
#include <condition_variable>
#include <cstddef>
#include <cstdlib>
#include <cstring>
#include <ctime>
#include <deque>
#include <fcntl.h>
#include <filesystem>
#include <fstream>
#include <functional>
#include <future>
#include <iomanip>
#include <iostream>
#if defined(__GLIBC__)
#include <malloc.h>
#endif
#include <mutex>
#include <optional>
#include <set>
#include <poll.h>
#include <spawn.h>
#include <sstream>
#include <stdexcept>
#include <string>
#include <string_view>
#include <sys/file.h>
#include <sys/resource.h>
#include <sys/socket.h>
#include <sys/syscall.h>
#include <sys/stat.h>
#include <sys/statfs.h>
#include <sys/un.h>
#include <sys/wait.h>
#include <thread>
#include <tuple>
#include <unistd.h>
#include <vector>

namespace {

struct TestFailure : std::runtime_error
{
    using std::runtime_error::runtime_error;
};

#define REQUIRE(cond)                                                                                                  \
    do {                                                                                                               \
        if (!(cond)) {                                                                                                 \
            throw TestFailure(std::string(__FILE__) + ":" + std::to_string(__LINE__) + ": assertion failed: " #cond);  \
        }                                                                                                              \
    } while (false)

#define REQUIRE_EQ(actual, expected)                                                                                   \
    do {                                                                                                               \
        const auto a_ = (actual);                                                                                      \
        const auto e_ = (expected);                                                                                    \
        if (!(a_ == e_)) {                                                                                             \
            std::ostringstream oss_;                                                                                   \
            oss_ << __FILE__ << ":" << __LINE__ << ": expected (" #actual ") == (" #expected "), got '" << a_          \
                 << "' vs '" << e_ << "'";                                                                             \
            throw TestFailure(oss_.str());                                                                             \
        }                                                                                                              \
    } while (false)

#define REQUIRE_NEAR(actual, expected, tol)                                                                            \
    do {                                                                                                               \
        const double a_ = static_cast<double>(actual);                                                                 \
        const double e_ = static_cast<double>(expected);                                                               \
        if (std::abs(a_ - e_) > (tol)) {                                                                               \
            std::ostringstream oss_;                                                                                   \
            oss_ << __FILE__ << ":" << __LINE__ << ": expected " << a_ << " within " << (tol) << " of " << e_;         \
            throw TestFailure(oss_.str());                                                                             \
        }                                                                                                              \
    } while (false)

#define REQUIRE_THROWS(expr, ExcType)                                                                                  \
    do {                                                                                                               \
        bool threw_ = false;                                                                                           \
        try {                                                                                                          \
            (void)(expr);                                                                                              \
        } catch (const ExcType&) {                                                                                     \
            threw_ = true;                                                                                             \
        }                                                                                                              \
        if (!threw_) {                                                                                                 \
            throw TestFailure(std::string(__FILE__) + ":" + std::to_string(__LINE__) +                                 \
                              ": expected " #ExcType " from: " #expr);                                                 \
        }                                                                                                              \
    } while (false)

struct TempDir
{
    std::filesystem::path path;

    explicit TempDir(std::string_view label)
    {
        static std::atomic<std::uint64_t> counter{0};
        const auto id = counter.fetch_add(1, std::memory_order_relaxed);
        path = std::filesystem::temp_directory_path() /
            ("sds-unit-" + std::string(label) + "-" + std::to_string(getpid()) + "-" + std::to_string(id));
        std::filesystem::remove_all(path);
        std::filesystem::create_directories(path);
    }

    ~TempDir()
    {
        std::error_code ec;
        std::filesystem::remove_all(path, ec);
    }

    TempDir(const TempDir&) = delete;
    TempDir& operator=(const TempDir&) = delete;
};

struct ScopedEnv
{
    std::string name;
    std::optional<std::string> previous;

    ScopedEnv(std::string envName, std::optional<std::string> value) : name(std::move(envName))
    {
        if (const char* old = std::getenv(name.c_str())) {
            previous = std::string(old);
        }
        if (value) {
            setenv(name.c_str(), value->c_str(), 1);
        } else {
            unsetenv(name.c_str());
        }
    }

    ~ScopedEnv()
    {
        if (previous) {
            setenv(name.c_str(), previous->c_str(), 1);
        } else {
            unsetenv(name.c_str());
        }
    }

    ScopedEnv(const ScopedEnv&) = delete;
    ScopedEnv& operator=(const ScopedEnv&) = delete;
};

void writeFile(const std::filesystem::path& path, std::string_view content)
{
    if (const auto parent = path.parent_path(); !parent.empty()) {
        std::filesystem::create_directories(parent);
    }
    std::ofstream out(path, std::ios::binary | std::ios::trunc);
    if (!out) {
        throw std::runtime_error("Cannot write " + path.string());
    }
    out.write(content.data(), static_cast<std::streamsize>(content.size()));
    if (!out) {
        throw std::runtime_error("Failed writing " + path.string());
    }
}

// Selection matches config/host-requirements.json against this machine's os-release, so a fixture tree
// declares one release matching it: a supported dpkg host with no keyed packages and no needs.
void writeHostRequirements(const std::filesystem::path& repo)
{
    std::ifstream release("/etc/os-release");
    if (!release) {
        release.open("/usr/lib/os-release");
    }
    std::ostringstream text;
    text << release.rdbuf();
    const auto os = parseOsRelease(text.str());
    const auto id = os.count("ID") != 0 ? os.at("ID") : std::string{};
    nlohmann::json match = nlohmann::json::object();
    match["id"] = id;
    nlohmann::json fixtureRelease = nlohmann::json::object();
    fixtureRelease["id"] = "fixture-host";
    fixtureRelease["matches"] = nlohmann::json::array({match});
    nlohmann::json profile = nlohmann::json::object();
    profile["id"] = "fixture";
    profile["backend"] = "dpkg";
    profile["releases"] = nlohmann::json::array({fixtureRelease});
    profile["test_environment"] = nlohmann::json::array();
    profile["packages"] = nlohmann::json::object();
    nlohmann::json document = nlohmann::json::object();
    document["schema"] = 3;
    document["needs"] = nlohmann::json::array();
    document["profiles"] = nlohmann::json::array({profile});
    writeFile(repo / "config" / "host-requirements.json", document.dump(2) + "\n");
}

std::string readFile(const std::filesystem::path& path)
{
    std::ifstream in(path, std::ios::binary);
    if (!in) {
        throw std::runtime_error("Cannot read " + path.string());
    }
    return std::string((std::istreambuf_iterator<char>(in)), std::istreambuf_iterator<char>());
}

void runCheckedGit(const std::filesystem::path& repo, const std::vector<std::string>& gitArgs)
{
    std::vector<std::string> cmd{"git", "-C", repo.string()};
    cmd.insert(cmd.end(), gitArgs.begin(), gitArgs.end());
    const auto out = runLocal(cmd);
    if (out.status != 0) {
        throw std::runtime_error("git command failed: " + joinCommand(cmd) + " -> " + out.said());
    }
}

std::string gitHead(const std::filesystem::path& repo)
{
    const auto out = runLocal({"git", "-C", repo.string(), "rev-parse", "HEAD"});
    if (out.status != 0) {
        throw std::runtime_error("git rev-parse HEAD failed: " + out.said());
    }
    return withoutNewline(out.text);
}

bool nestedSandboxAllowed()
{
    static const bool allowed = runLocal({"/usr/bin/bwrap", "--ro-bind", "/", "/", "/bin/true"}).status == 0;
    return allowed;
}

// The words after the user-namespace prefix every bubblewrap start carries.
std::vector<std::string> afterUserNamespacePrefix(const std::vector<std::string>& command)
{
    const auto prefix = userNamespacePrefix();
    REQUIRE(command.size() > prefix.size());
    REQUIRE(std::equal(prefix.begin(), prefix.end(), command.begin()));
    return {command.begin() + static_cast<std::ptrdiff_t>(prefix.size()), command.end()};
}

JobKey makeKey(std::uint64_t a, std::uint64_t b = 0, std::uint64_t c = 0, std::uint64_t d = 0)
{
    return JobKey{a, b, c, d};
}

AvailableResources makeResources(float freeCpu, int cpuCount, std::int64_t freeRam, std::int64_t totalRam,
                                 std::int64_t freeDisk, const std::string& diskPath = "/disk",
                                 const std::string& fsId = "ext4:1")
{
    AvailableResources r{};
    r.cpu = freeCpu;
    r.cpuCount = cpuCount;
    r.ram = freeRam;
    r.ramTotal = totalRam;
    r.swap = 0;
    r.disk.emplace(diskPath, DiskSpace{freeDisk, fsId});
    return r;
}

std::unique_ptr<RunnerSampler> makeManualSampler(const std::string& address, float targetCpuPct,
                                                 const AvailableResources& resources, Clock::time_point sampledAt,
                                                 Clock::duration elapsed = std::chrono::milliseconds(250),
                                                 std::optional<RunnerCapabilities> caps = std::nullopt,
                                                 RunnerSampler** outSampler = nullptr)
{
    std::vector<std::string> disks;
    for (const auto& [path, space] : resources.disk) {
        static_cast<void>(space);
        disks.push_back(path);
    }
    Runner runner;
    runner.init(address.c_str(), disks, targetCpuPct);
    if (caps) {
        runner.setCapabilities(*caps);
    }
    auto sampler = std::make_unique<RunnerSampler>(std::move(runner), ResourceSample{resources, sampledAt, elapsed, nullptr});
    if (outSampler) {
        *outSampler = sampler.get();
    }
    return sampler;
}

SampledRunners makeManualRunners(const std::string& address, float targetCpuPct, const AvailableResources& resources,
                                 Clock::time_point sampledAt, Clock::duration elapsed = std::chrono::milliseconds(250),
                                 RunnerSampler** outSampler = nullptr)
{
    SampledRunners result;
    result.push_back(makeManualSampler(address, targetCpuPct, resources, sampledAt, elapsed, std::nullopt, outSampler));
    return result;
}

void initGitRepo(const std::filesystem::path& repo, bool withHostReq = false)
{
    std::filesystem::create_directories(repo);
    runCheckedGit(repo, {"init", "-q"});
    // SDScheduler plans only repositories it trusts; a test's own are named to it.
    trustGitDirectoryForTests(repo / ".git");
    runCheckedGit(repo, {"config", "user.email", "test@example.com"});
    runCheckedGit(repo, {"config", "user.name", "Test"});
    if (withHostReq) {
        writeHostRequirements(repo);
    }
}

std::string commitAll(const std::filesystem::path& repo, const std::string& message = "init")
{
    runCheckedGit(repo, {"add", "-A"});
    runCheckedGit(repo, {"commit", "-q", "-m", message});
    return gitHead(repo);
}

void writeSimpleJobDefs(const std::filesystem::path& repo, const nlohmann::json& jobs,
                        const nlohmann::json& groups = nlohmann::json::object(),
                        const nlohmann::json& hubFiles = nlohmann::json::array(),
                        const nlohmann::json& appJobSlots = nlohmann::json::object())
{
    const nlohmann::json doc{
        {"groups", groups},
        {"hub_files", hubFiles},
        {"app_job_slots", appJobSlots},
        {"jobs", jobs},
    };
    writeFile(repo / "TestJobDefinitions.json", doc.dump(2) + "\n");
}

// A repository whose rustup is a fixed fake, so keys never depend on the host's toolchains.
struct PlanFixture
{
    TempDir dir;
    std::filesystem::path repo;
    std::optional<ScopedEnv> pathGuard;

    explicit PlanFixture(std::string_view label = "plan") : dir(label), repo(dir.path / "repo")
    {
        const auto fakeBin = dir.path / "bin";
        const auto fakeRustup = fakeBin / "rustup";
        writeFile(fakeRustup,
                  "#!/bin/sh\n"
                  "echo 'rustc 1.99.0 (000000000 2026-01-01)'\n"
                  "echo 'commit-hash: 0123456789abcdef0123456789abcdef01234567'\n");
        REQUIRE_EQ(chmod(fakeRustup.c_str(), 0755), 0);
        const char* oldPath = std::getenv("PATH");
        pathGuard.emplace("PATH", fakeBin.string() + ":" + (oldPath ? oldPath : "/usr/bin:/bin"));
        initGitRepo(repo, true);
    }

    std::string commit(const std::string& message) { return commitAll(repo, message); }
};

RunnerCapabilities makeTestCaps(bool vmAllowed = true, const std::string& arch = "x86_64")
{
    RunnerCapabilities caps;
    caps.probed = true;
    caps.architecture = arch;
    caps.kvmAvailable = vmAllowed;
    caps.qemuAvailable = vmAllowed;
    caps.vmJobsAllowed = vmAllowed;
    return caps;
}

RunResult makeRunResult(std::string runId, int exitStatus = 0, double seconds = 1.0, bool started = true,
                        std::string error = {}, std::optional<TestRun> history = std::nullopt)
{
    RunResult r;
    r.runId = std::move(runId);
    r.started = started;
    r.exitStatus = exitStatus;
    r.seconds = seconds;
    r.error = std::move(error);
    if (history) {
        r.history = std::move(*history);
    }
    return r;
}

void enqueueRequestItem(Request& req, QueueItem item)
{
    const auto id = item.effectiveId();
    req.selected.emplace(id, item);
    req.jobs[id] = {};
    req.queue.push_back(std::move(item));
}

std::shared_ptr<Request> makePreparedRequest(const std::filesystem::path& worktree, const TestCases& cases,
                                             std::vector<QueueItem> items = {}, std::string queueName = "main",
                                             PriorityKey priority = PriorityKey{0})
{
    auto req = std::make_shared<Request>();
    req->worktree = worktree.string();
    req->base = "0000000000000000000000000000000000000000";
    req->submittedAt = std::chrono::system_clock::now();
    req->queueName = std::move(queueName);
    req->priority = std::move(priority);
    req->testCases = cases;
    for (auto& item : items) {
        enqueueRequestItem(*req, std::move(item));
    }
    return req;
}

FileDescriptor bindUnixListener(const std::filesystem::path& path, mode_t mode = 0)
{
    const int fd = socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0);
    REQUIRE(fd >= 0);
    try {
        REQUIRE_EQ(bindUnixSocket(fd, path), 0);
        if (mode != 0) {
            REQUIRE_EQ(chmod(path.c_str(), mode), 0);
        }
        REQUIRE_EQ(listen(fd, 16), 0);
    } catch (...) {
        ::close(fd);
        throw;
    }
    return FileDescriptor(fd);
}

nlohmann::json rpcUnixSocket(const std::filesystem::path& path, const nlohmann::json& payload)
{
    const auto ctx = [&] {
        return "rpcUnixSocket(" + path.string() + ", cmd=" + payload.value("command", std::string{"?"}) + "): ";
    };
    const FileDescriptor fd(socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0));
    if (fd.get() < 0) {
        throw TestFailure(ctx() + "socket() failed");
    }
    if (connectUnixSocket(fd.get(), path) != 0) {
        throw TestFailure(ctx() + "connect() failed");
    }
    if (!sendLine(fd.get(), payload)) {
        throw TestFailure(ctx() + "sendLine() failed");
    }
    std::string buf;
    const auto line = receiveLine(fd.get(), buf);
    if (!line.has_value()) {
        throw TestFailure(ctx() + "receiveLine() returned EOF");
    }
    return nlohmann::json::parse(*line);
}

// RAII wrapper for `service.run()` on a background thread; guarantees `drain` + `join` even on assertion failure.
struct ScopedServiceLoop
{
    Service& service;
    std::thread loop;
    bool drained = false;

    explicit ScopedServiceLoop(Service& svc) : service(svc), loop([&] { service.run(); }) {}

    nlohmann::json drain()
    {
        if (drained) {
            return nlohmann::json{{"done", true}};
        }
        drained = true;
        auto reply = service.answer({{"command", "drain"}}, nullptr);
        if (loop.joinable()) {
            loop.join();
        }
        return reply;
    }

    ~ScopedServiceLoop()
    {
        if (!drained) {
            try {
                service.answer({{"command", "drain"}}, nullptr);
            } catch (...) {
            }
        }
        if (loop.joinable()) {
            loop.join();
        }
    }

    ScopedServiceLoop(const ScopedServiceLoop&) = delete;
    ScopedServiceLoop& operator=(const ScopedServiceLoop&) = delete;
};

struct RunnerOpts
{
    float freeCpu = 8.0f;
    int cpuCount = 8;
    float targetPct = 100.0f;
    std::int64_t freeRam = 16'000 * mib;
    std::int64_t totalRam = -1;
    std::int64_t freeDisk = 50'000 * mib;
    std::optional<RunnerCapabilities> caps;
    std::optional<double> sliceCpu;
    bool withOnlineControl = false;
    Clock::duration sampleOffset = std::chrono::hours(1);
    Clock::duration sampleElapsed = std::chrono::milliseconds(5);
    std::string fsId;
    std::filesystem::path diskDir;
    bool addToServers = true;

    RunnerOpts& cpu(float free, int count, float pct = 100.0f)
    {
        freeCpu = free;
        cpuCount = count;
        targetPct = pct;
        return *this;
    }
    RunnerOpts& ram(std::int64_t free, std::int64_t total = -1)
    {
        freeRam = free;
        totalRam = total;
        return *this;
    }
    RunnerOpts& disk(std::int64_t free, std::string fs = {}, std::filesystem::path dir = {})
    {
        freeDisk = free;
        fsId = std::move(fs);
        diskDir = std::move(dir);
        return *this;
    }
    RunnerOpts& withCaps(RunnerCapabilities c)
    {
        caps = std::move(c);
        return *this;
    }
    RunnerOpts& slice(double c)
    {
        sliceCpu = c;
        return *this;
    }
    RunnerOpts& onlineControl()
    {
        withOnlineControl = true;
        return *this;
    }
    RunnerOpts& sampleAt(Clock::duration offset, Clock::duration elapsed = std::chrono::milliseconds(5))
    {
        sampleOffset = offset;
        sampleElapsed = elapsed;
        return *this;
    }
    RunnerOpts& configOnly()
    {
        addToServers = false;
        return *this;
    }
};

struct SimulatedServiceFixture
{
    std::optional<TempDir> ownedDir;
    std::filesystem::path root;
    Clock::time_point simNow{std::chrono::seconds(3600)};
    Config config;
    std::map<std::string, RunnerSettings> runnerConfigs;
    std::map<std::string, std::unique_ptr<CpuSlice>> slices;
    std::map<std::string, RunnerControlState> initialControls;
    std::map<std::string, RunnerSampler*> samplers;
    std::map<std::string, AvailableResources> resources;
    SampledRunners pendingSamplers;
    TestCases cases;
    Scheduler scheduler;
    std::shared_ptr<ExecutionWakeup> wakeup = std::make_shared<ExecutionWakeup>();
    std::unique_ptr<Service> service;
    std::vector<Decision> started;
    std::vector<std::pair<std::string, std::string>> stopped;
    bool simulatedHooksInstalled = false;

    explicit SimulatedServiceFixture(std::string_view label,
                                     Clock::time_point t0 = Clock::time_point{std::chrono::seconds(3600)},
                                     std::size_t maxActiveRequests = 2)
        : ownedDir(std::in_place, label), root(ownedDir->path), simNow(t0)
    {
        initPaths(root / "state", maxActiveRequests);
    }

    SimulatedServiceFixture(const std::filesystem::path& baseDir, const std::string& stateSubdir,
                            Clock::time_point t0 = Clock::time_point{std::chrono::seconds(3600)},
                            std::size_t maxActiveRequests = 2)
        : root(baseDir), simNow(t0)
    {
        initPaths(root / stateSubdir, maxActiveRequests);
    }

    ~SimulatedServiceFixture()
    {
        if (service && simulatedHooksInstalled) {
            ServiceHooks simOnly;
            simOnly.simulated = true;
            service->setHooksForTest(std::move(simOnly));
        }
        service.reset();
    }

    SimulatedServiceFixture(const SimulatedServiceFixture&) = delete;
    SimulatedServiceFixture& operator=(const SimulatedServiceFixture&) = delete;

    void initPaths(const std::filesystem::path& stateDir, std::size_t maxActiveRequests)
    {
        config.stateDir = stateDir;
        config.proofPath = stateDir / "proofs.txt";
        config.historyPath = stateDir / "history";
        config.extraBuildsPath = stateDir / "extra-builds.csv";
        config.socketPath = root / "sds.sock";
        config.maxActiveRequests = maxActiveRequests;
        std::filesystem::create_directories(config.historyPath);
    }

    void addRunnerWithResources(const std::string& address, std::vector<std::string> disks, float targetPct,
                                AvailableResources res, RunnerOpts opts = {})
    {
        for (const auto& d : disks) {
            if (isWithin(d, root)) {
                std::filesystem::create_directories(d);
            }
        }
        RunnerSettings rs;
        rs.address = address;
        rs.disks = std::move(disks);
        rs.targetCpuPercentage = targetPct;
        rs.enabled = true;
        if (address == "local") {
            config.local = rs;
        } else if (opts.addToServers) {
            config.servers.push_back(rs);
        }
        runnerConfigs[address] = rs;
        resources[address] = res;
        RunnerSampler* ptr = nullptr;
        pendingSamplers.push_back(makeManualSampler(address, targetPct, res, simNow + opts.sampleOffset,
                                                    opts.sampleElapsed, std::move(opts.caps), &ptr));
        samplers[address] = ptr;
        slices.emplace(address, CpuSlice::makeManualForTest(opts.sliceCpu.value_or(res.cpuCount * (targetPct / 100.0))));
        if (opts.withOnlineControl) {
            initialControls[address] = RunnerControlState{RunnerState::Online, false, true, {}, {}, simNow, {}};
        }
    }

    std::filesystem::path addRunner(const std::string& address, RunnerOpts opts = {})
    {
        const std::int64_t totalRam = opts.totalRam < 0 ? opts.freeRam : opts.totalRam;
        const std::filesystem::path diskDir = opts.diskDir.empty() ? (root / ("ws-" + address)) : opts.diskDir;
        const std::string fsId = opts.fsId.empty() ? ("ext4:" + address) : opts.fsId;
        const float targetPct = opts.targetPct;
        auto res = makeResources(opts.freeCpu, opts.cpuCount, opts.freeRam, totalRam, opts.freeDisk, diskDir.string(), fsId);
        addRunnerWithResources(address, {diskDir.string()}, targetPct, std::move(res), std::move(opts));
        return diskDir;
    }

    std::filesystem::path addDynamicRunner(const std::string& address, RunnerOpts opts = {})
    {
        const std::int64_t totalRam = opts.totalRam < 0 ? opts.freeRam : opts.totalRam;
        const std::filesystem::path diskDir = opts.diskDir.empty() ? (root / ("ws-" + address)) : opts.diskDir;
        std::filesystem::create_directories(diskDir);
        const std::string fsId = opts.fsId.empty() ? ("ext4:" + address) : opts.fsId;
        RunnerSettings rs;
        rs.address = address;
        rs.disks = {diskDir.string()};
        rs.targetCpuPercentage = opts.targetPct;
        rs.enabled = true;
        auto res = makeResources(opts.freeCpu, opts.cpuCount, opts.freeRam, totalRam, opts.freeDisk, diskDir.string(), fsId);
        resources[address] = res;
        RunnerSampler* ptr = nullptr;
        auto sampler = makeManualSampler(address, opts.targetPct, res, simNow + opts.sampleOffset, opts.sampleElapsed,
                                         std::move(opts.caps), &ptr);
        samplers[address] = ptr;
        service->addSimulatedRunnerForTest(
            address, rs, std::move(sampler),
            CpuSlice::makeManualForTest(opts.sliceCpu.value_or(opts.cpuCount * (opts.targetPct / 100.0))));
        return diskDir;
    }

    TestCase& addJob(const std::string& id, const std::string& kind = "tests", const std::string& cmd = "true")
    {
        auto& tc = cases[id];
        tc = TestCase{{}, id, kind, cmd, ""};
        return tc;
    }

    void start(const Proofs& initialProofs = {}, bool installDefaultHooks = true,
               std::optional<CliOptions> reloadOptions = std::nullopt, std::string slicePrefix = "sdsjobs")
    {
        scheduler.init(config.historyPath, initialProofs, std::move(pendingSamplers));
        if (!cases.empty()) {
            scheduler.addTestCases(cases);
        }
        service = std::make_unique<Service>(config, runnerConfigs, scheduler, slices, wakeup, std::move(reloadOptions),
                                            std::move(slicePrefix), std::move(initialControls));
        if (installDefaultHooks) {
            installSimulatedHooks();
        }
    }

    ServiceHooks defaultHooks()
    {
        ServiceHooks hooks;
        hooks.simulated = true;
        hooks.now = [this] { return simNow; };
        hooks.prepareWorkspace = [this](const Request& req, const std::string& runner, const LocalExecutionDisk&) {
            return Workspace::makeSimulatedForTest(
                runner, root / ("sim-ws-" + runner + "-" + std::to_string(req.id)));
        };
        hooks.startRun = [this](const Request&, const Decision& dec, const TestCase&) { started.push_back(dec); };
        hooks.stopRun = [this](const std::string& runner, const std::string& runId) {
            stopped.emplace_back(runner, runId);
        };
        return hooks;
    }

    void setHooks(ServiceHooks hooks)
    {
        simulatedHooksInstalled = hooks.simulated;
        service->setHooksForTest(std::move(hooks));
    }

    void installSimulatedHooks(
        std::function<std::shared_ptr<Workspace>(const Request&, const std::string&, const LocalExecutionDisk&)> prepWs =
            nullptr,
        std::function<void(const Request&, const Decision&, const TestCase&)> onStart = nullptr,
        std::function<void(const std::string&, const std::string&)> onStop = nullptr)
    {
        auto hooks = defaultHooks();
        if (prepWs) {
            hooks.prepareWorkspace = std::move(prepWs);
        }
        if (onStart) {
            hooks.startRun = std::move(onStart);
        }
        if (onStop) {
            hooks.stopRun = std::move(onStop);
        }
        setHooks(std::move(hooks));
    }

    void setSample(const std::string& addr, const AvailableResources& res,
                   Clock::duration offset = std::chrono::hours(1),
                   Clock::duration elapsed = std::chrono::milliseconds(5))
    {
        resources[addr] = res;
        samplers.at(addr)->setSample(ResourceSample{res, simNow + offset, elapsed, nullptr});
    }

    void recordRun(const std::string& jobId, const std::string& runner, double cpu, double duration,
                   std::int64_t ramPeak = 256 * mib, std::int64_t ramAvg = 128 * mib,
                   std::int64_t diskPeak = 16 * mib, int exitCode = 0)
    {
        scheduler.recordRun(jobId, runner, TestRun{1, cpu, ramPeak, ramAvg, diskPeak, duration, exitCode});
    }

    void recordRunOnAll(const std::string& jobId, double cpu, double duration, std::int64_t ramPeak = 256 * mib,
                        std::int64_t ramAvg = 128 * mib, std::int64_t diskPeak = 16 * mib)
    {
        for (const auto& [addr, samplerPtr] : samplers) {
            static_cast<void>(samplerPtr);
            recordRun(jobId, addr, cpu, duration, ramPeak, ramAvg, diskPeak);
        }
    }

    std::shared_ptr<Request> makeReq(const std::string& wtName, std::vector<QueueItem> items = {},
                                     std::string queueName = "main", PriorityKey priority = PriorityKey{0}) const
    {
        return makePreparedRequest(root / wtName, cases, std::move(items), std::move(queueName), std::move(priority));
    }

    void completeOk(const std::string& runId, double seconds = 1.0, std::optional<TestRun> history = std::nullopt)
    {
        service->completeRunForTest(makeRunResult(runId, 0, seconds, true, {}, std::move(history)));
    }

    void completeFail(const std::string& runId, int exitStatus = 1, std::string error = {}, double seconds = 1.0,
                      bool startedFlag = true, std::optional<TestRun> history = std::nullopt)
    {
        service->completeRunForTest(
            makeRunResult(runId, exitStatus, seconds, startedFlag, std::move(error), std::move(history)));
    }
};


void testSha256NistVectors()
{
    REQUIRE_EQ(sha256Hex(""), "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
    REQUIRE_EQ(sha256Hex("abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    REQUIRE_EQ(sha256Hex("abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
               "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1");
    // Padding boundary cases: 55, 56, 63, 64 bytes.
    REQUIRE_EQ(sha256Hex(std::string(55, 'a')),
               "9f4390f8d30c2dd92ec9f095b65e2b9ae9b0a925a5258e241c9f1e910f734318");
    REQUIRE_EQ(sha256Hex(std::string(56, 'a')),
               "b35439a4ac6f0948b6d6f9e3c6af0f5f590ce20f1bde7090ef7970686ec6738a");
    REQUIRE_EQ(sha256Hex(std::string(64, 'a')),
               "ffe054fe7ae0cb6dc65c3af9b61d5209f439851db43d0ba5997337df154668eb");
    REQUIRE_EQ(sha256Hex(std::string(1'000'000, 'a')),
               "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0");
    REQUIRE_EQ(shortHash("abc"), "ba7816bf8f01");
}

void testLeaseTokenFormatAndUniqueness()
{
    const auto t1 = leaseToken();
    const auto t2 = leaseToken();
    REQUIRE_EQ(t1.size(), std::size_t{32});
    REQUIRE_EQ(t2.size(), std::size_t{32});
    REQUIRE(t1 != t2);
    REQUIRE(t1.find_first_not_of("0123456789abcdef") == std::string::npos);
    REQUIRE(t2.find_first_not_of("0123456789abcdef") == std::string::npos);
}

void testJobKeyAndFormattingHelpers()
{
    const JobKey key{0x0123456789abcdefULL, 0x0ULL, 0xfedcba9876543210ULL, 0x1ULL};
    const auto text = formatJobKey(key);
    REQUIRE_EQ(text.size(), std::size_t{64});
    const auto parsed = parseJobKey(text);
    REQUIRE(parsed.has_value());
    REQUIRE(*parsed == key);
    REQUIRE(!parseJobKey("too-short").has_value());
    REQUIRE(!parseJobKey(std::string(64, 'g')).has_value());

    REQUIRE_EQ(shellQuote("simple"), "'simple'");
    REQUIRE_EQ(shellQuote("it's ok"), "'it'\\''s ok'");
    REQUIRE_EQ(joinCommand({"echo", "a b", "c'd"}), "'echo' 'a b' 'c'\\''d'");

    REQUIRE_EQ(formatBytes(512.0), "512 B");
    REQUIRE_EQ(formatBytes(2048.0), "2.0 KiB");
    REQUIRE_EQ(formatBytes(5.0 * 1024 * 1024 * 1024), "5.0 GiB");
    REQUIRE_EQ(formatSeconds(42.0), "42 s");
    REQUIRE_EQ(formatSeconds(125.0), "2m 05s");
    REQUIRE_EQ(formatSeconds(3720.0), "1h 02m");
    REQUIRE_EQ(formatLimit(std::chrono::seconds(3600)), "1 h");
    REQUIRE_EQ(formatLimit(std::chrono::seconds(180)), "3 min");
    REQUIRE_EQ(formatLimit(std::chrono::seconds(45)), "45 s");

    Run exclusiveRun{};
    exclusiveRun.exclusive = true;
    REQUIRE(timeLimitReason(exclusiveRun, std::chrono::seconds(600)).find("10 min") != std::string::npos);
    REQUIRE(timeLimitReason(exclusiveRun, std::chrono::seconds(600)).find("unknown") != std::string::npos);

    Run estimatedRun{};
    estimatedRun.exclusive = false;
    estimatedRun.estimate.duration_seconds = 90.0;
    REQUIRE(timeLimitReason(estimatedRun, std::chrono::seconds(3600)).find("1m 30s") != std::string::npos);

    REQUIRE(isFullCommit(std::string(40, 'a')));
    REQUIRE(isFullCommit(std::string(64, '0')));
    REQUIRE(!isFullCommit(std::string(39, 'a')));
    REQUIRE(!isFullCommit(std::string(40, 'A')));
    REQUIRE_EQ(*parseId("42"), std::uint64_t{42});
    REQUIRE(!parseId("").has_value());
    REQUIRE(!parseId("-1").has_value());
    REQUIRE_EQ(*parsePriorityKey("-5"), PriorityKey(-5));
    REQUIRE_EQ(*parsePriorityKey("0,100,-19"), PriorityKey(std::vector<std::int64_t>{0, 100, -19}));
    REQUIRE(!parsePriorityKey("12x").has_value());
}


void testProofsLoadAppendAndMissing()
{
    TempDir dir("proofs");
    const auto proofFile = dir.path / "nested" / "proofs.txt";
    REQUIRE(loadProofs(proofFile.string()).empty());

    const auto k1 = makeKey(1, 2, 3, 4);
    const auto k2 = makeKey(5, 6, 7, 8);
    appendRecord(proofFile.string(), formatJobKey(k1));
    appendRecord(proofFile.string(), "not-a-valid-key");
    appendRecord(proofFile.string(), formatJobKey(k2));
    appendRecord(proofFile.string(), formatJobKey(k1));

    const auto loaded = loadProofs(proofFile.string());
    REQUIRE_EQ(loaded.size(), std::size_t{2});
    REQUIRE(loaded.count(k1) == 1);
    REQUIRE(loaded.count(k2) == 1);
}

void testHistoryTornLineAndHeaderRecovery()
{
    TempDir dir("history-recovery");
    const auto csv = dir.path / "job.csv";
    // Simulate a torn initial header (first 12 bytes only).
    writeFile(csv, historyHeader.substr(0, 12));
    appendRecord(csv.string(), "1000,1.5,1048576,524288,4096,12.5,0", historyHeader);

    // Simulate a torn line without trailing newline.
    {
        std::ofstream out(csv, std::ios::binary | std::ios::app);
        out << "2000,1.0,999";
    }
    appendRecord(csv.string(), "3000,2.5,2097152,1048576,8192,20.0,0", historyHeader);

    std::vector<TestRun> runs;
    loadHistoryFile(csv, runs);
    REQUIRE_EQ(runs.size(), std::size_t{2});
    REQUIRE_EQ(*runs[0].timestamp_ms, std::int64_t{1000});
    REQUIRE_NEAR(*runs[0].cpu_avg, 1.5, 1e-6);
    REQUIRE_EQ(*runs[1].timestamp_ms, std::int64_t{3000});
    REQUIRE_EQ(*runs[1].ram_peak, std::int64_t{2097152});

    const auto badCsv = dir.path / "bad.csv";
    writeFile(badCsv, std::string(historyHeader) + "\n1000,not_a_number,1,1,1,1,0\n");
    std::vector<TestRun> badRuns;
    REQUIRE_THROWS(loadHistoryFile(badCsv, badRuns), std::runtime_error);
}

void testHistoryAppendAndLoadRunners()
{
    TempDir dir("history-runners");
    TestRun rLocal{1000, 2.0, 500 * mib, 300 * mib, 100 * mib, 15.0, 0};
    TestRun rRemote{2000, 3.0, 600 * mib, 350 * mib, 120 * mib, 10.0, 0};
    appendJobHistory(dir.path, "local", "unit-core", rLocal);
    appendJobHistory(dir.path, "builder@host", "unit-core", rRemote);

    REQUIRE(std::filesystem::exists(dir.path / "local" / "unit-core.csv"));
    REQUIRE(std::filesystem::exists(dir.path / "server`builder@host`" / "unit-core.csv"));

    REQUIRE_THROWS(appendJobHistory(dir.path, "bad/runner", "unit-core", rLocal), std::runtime_error);
    REQUIRE_THROWS(appendJobHistory(dir.path, "bad`runner", "unit-core", rLocal), std::runtime_error);
    REQUIRE_THROWS(appendJobHistory(dir.path, "local", "bad/job", rLocal), std::runtime_error);

    TestCases cases;
    cases["unit-core"] = TestCase{{}, "unit-core", "tests", "true", ""};
    loadHistory(dir.path, cases);
    REQUIRE_EQ(cases["unit-core"].pastRuns["local"].size(), std::size_t{1});
    REQUIRE_EQ(cases["unit-core"].pastRuns["builder@host"].size(), std::size_t{1});
    REQUIRE_NEAR(*cases["unit-core"].pastRuns["builder@host"][0].duration_seconds, 10.0, 1e-6);
}

void testEstimateDemandPercentilesPeaksScratchAndVmFloor()
{
    // Empty history on VM job -> nullopt (exclusive).
    TestCase empty{{}, "empty", "vm", "true", ""};
    REQUIRE(!estimateDemand(empty, "local").has_value());

    // 20 runs: p95 discards 20/20 = 1 outlier for tests, keeps max for build.
    TestCase testJob{{}, "t1", "tests", "true", "", 128 * mib, 2048 * mib};
    for (int i = 1; i <= 19; ++i) {
        testJob.pastRuns["local"].push_back(TestRun{i, 2.0, 500 * mib, 400 * mib, 50 * mib, 10.0, 0});
    }
    testJob.pastRuns["local"].push_back(TestRun{20, 8.0, 600 * mib, 550 * mib, 50 * mib, 100.0, 0});
    // Failed run with huge RAM/disk peak and huge duration: peaks count, duration/CPU do not.
    testJob.pastRuns["local"].push_back(TestRun{21, 16.0, 900 * mib, 800 * mib, 300 * mib, 999.0, 1});

    const auto testEst = estimateDemand(testJob, "local");
    REQUIRE(testEst.has_value());
    REQUIRE_NEAR(testEst->cpu_avg, 2.0, 1e-6);
    REQUIRE_NEAR(testEst->duration_seconds, 10.0, 1e-6);
    REQUIRE_EQ(testEst->ram_peak, (900 + 128) * mib);
    REQUIRE_EQ(testEst->ram_avg, (400 + 128) * mib);
    REQUIRE_EQ(*testEst->disk_peak, 300 * mib);
    REQUIRE_NEAR(testEst->cpu_floor, 0.0, 1e-6);
    REQUIRE_EQ(tmpfsScratchEstimate(testJob), 128 * mib);
    REQUIRE_EQ(tmpfsScratchSize(testJob), 2048 * mib);

    // Same history with kind == "build": uses maximum instead of p95 and ignores privateScratch.
    TestCase buildJob = testJob;
    buildJob.kind = "build";
    buildJob.privateScratchSize = 0;
    const auto buildEst = estimateDemand(buildJob, "local");
    REQUIRE(buildEst.has_value());
    REQUIRE_NEAR(buildEst->cpu_avg, 8.0, 1e-6);
    REQUIRE_NEAR(buildEst->duration_seconds, 100.0, 1e-6);
    REQUIRE_EQ(buildEst->ram_peak, 900 * mib);
    REQUIRE_EQ(tmpfsScratchEstimate(buildJob), std::int64_t{0});
    REQUIRE_EQ(tmpfsScratchSize(buildJob), defaultPrivateScratchSize);

    // VM job enforces 2.0 vCPU floor even when measured CPU is near zero.
    TestCase vmJob{{}, "vm-boot", "vm", "true", ""};
    vmJob.pastRuns["other-host"].push_back(TestRun{1, 0.25, 2048 * mib, 1500 * mib, 512 * mib, 45.0, 0});
    const auto vmEst = estimateDemand(vmJob, "local"); // falls back to other-host
    REQUIRE(vmEst.has_value());
    REQUIRE_NEAR(vmEst->cpu_floor, 2.0, 1e-6);
    REQUIRE_NEAR(vmEst->cpu_avg, 2.0, 1e-6);
    REQUIRE_NEAR(vmEst->duration_seconds, 45.0, 1e-6);
}

void testFallbackResourceEstimatesMarginHistoryOverrideAndKeyInvariance()
{
    // 1. VM job lacking both history and fallback estimate -> nullopt (exclusive);
    //    non-VM catalog jobs (format/check/tests/build) and ad-hoc jobs get kind-based fallback estimates.
    TestCase noEst{{}, "no-est", "vm", "true", ""};
    REQUIRE(!estimateDemand(noEst, "local").has_value());
    TestCase kindFmt{{}, "k-fmt", "format", "true", ""};
    const auto fmtEst = estimateDemand(kindFmt, "local");
    REQUIRE(fmtEst.has_value() && fmtEst->kindFallback);
    REQUIRE_NEAR(fmtEst->cpu_avg, 1.0, 1e-6);
    REQUIRE_EQ(fmtEst->ram_peak, 512 * mib);
    REQUIRE_NEAR(fmtEst->duration_seconds, 10.0, 1e-6);
    TestCase kindTests{{}, "k-tests", "tests", "true", ""};
    const auto testsEst = estimateDemand(kindTests, "local");
    REQUIRE(testsEst.has_value() && testsEst->kindFallback);
    REQUIRE_NEAR(testsEst->cpu_avg, 2.0, 1e-6);
    REQUIRE_EQ(testsEst->ram_peak, 4'096 * mib);
    REQUIRE_NEAR(testsEst->duration_seconds, 60.0, 1e-6);
    TestCase kindBuild{{}, "k-build", "build", "true", ""};
    const auto buildEst = estimateDemand(kindBuild, "local");
    REQUIRE(buildEst.has_value() && buildEst->kindFallback);
    REQUIRE_NEAR(buildEst->cpu_avg, 4.0, 1e-6);
    REQUIRE_EQ(buildEst->ram_peak, 8'192 * mib);
    REQUIRE_NEAR(buildEst->duration_seconds, 120.0, 1e-6);
    REQUIRE_NEAR(buildEst->cpu_floor, 2.0, 1e-6);

    // 2. Fallback estimate applies +50% safety margin, adds privateScratch, and caps at memory ceiling.
    TestCase fbJob{{}, "fb-test", "tests", "true", "", 64 * mib, 0, 1024 * mib};
    fbJob.estimatedRam = 400 * mib;
    fbJob.estimatedDisk = 20 * mib;
    const auto fbEst = estimateDemand(fbJob, "local");
    REQUIRE(fbEst.has_value());
    REQUIRE(!fbEst->kindFallback && fbEst->definitionFallback && fbEst->isFallback());
    REQUIRE_EQ(fbEst->ram_peak, (600 + 64) * mib);
    REQUIRE_EQ(fbEst->ram_avg, (600 + 64) * mib);
    REQUIRE(fbEst->disk_peak.has_value());
    REQUIRE_EQ(*fbEst->disk_peak, 30 * mib);
    REQUIRE_NEAR(fbEst->cpu_avg, 2.0, 1e-6);

    // Ceiling cap: 900 MiB * 1.5 = 1350 MiB, capped at 1024 MiB memoryLimit before adding 64 MiB scratch.
    fbJob.estimatedRam = 900 * mib;
    const auto cappedEst = estimateDemand(fbJob, "local");
    REQUIRE(cappedEst.has_value());
    REQUIRE(cappedEst->definitionFallback && cappedEst->isFallback());
    REQUIRE_EQ(cappedEst->ram_peak, (1024 + 64) * mib);

    // 3. Any recorded history (clean or dirty) completely supersedes the fallback estimate.
    fbJob.pastRuns["local"].push_back(TestRun{1000, 1.25, 220 * mib, 150 * mib, 4 * mib, 6.0, 0, false});
    const auto histEst = estimateDemand(fbJob, "local");
    REQUIRE(histEst.has_value());
    REQUIRE(!histEst->isFallback());
    REQUIRE_EQ(histEst->ram_peak, (220 + 64) * mib);
    REQUIRE_EQ(histEst->ram_avg, (150 + 64) * mib);
    REQUIRE_EQ(*histEst->disk_peak, 4 * mib);
    REQUIRE_NEAR(histEst->cpu_avg, 1.25, 1e-6);
    REQUIRE_NEAR(histEst->duration_seconds, 6.0, 1e-6);

    // 4. Cold-start parallel scheduling: two fallback-estimated jobs launch simultaneously on an 8-core host,
    //    whereas a job lacking both history and fallback waits to run exclusively.
    const auto now = Clock::now();
    auto runners = makeManualRunners("local", 100.0f, makeResources(8.0f, 8, 16'000 * mib, 16'000 * mib, 50'000 * mib),
                                     now);
    Scheduler sched;
    sched.init(TempDir("fb-sched-hist").path, {}, std::move(runners));
    TestCase j1{{}, "fb-a", "tests", "true", ""};
    j1.estimatedRam = 400 * mib;
    j1.estimatedDisk = 10 * mib;
    TestCase j2{{}, "fb-b", "tests", "true", ""};
    j2.estimatedRam = 400 * mib;
    j2.estimatedDisk = 10 * mib;
    TestCase j3{{}, "no-fb", "vm", "true", ""};
    sched.addTestCases({{"fb-a", j1}, {"fb-b", j2}, {"no-fb", j3}});
    std::deque<QueueItem> queue{
        QueueItem{"fb-a", makeKey(1), false, false, {}},
        QueueItem{"fb-b", makeKey(2), false, false, {}},
        QueueItem{"no-fb", makeKey(3), false, false, {}},
    };
    const auto targets = sched.determineLaunchTargets(
        queue, {}, {}, "ext4:1", "local", nullptr, nullptr, 0, nullptr, std::nullopt, now);
    REQUIRE_EQ(targets.size(), std::size_t{2});
    REQUIRE_EQ(targets[0].run.jobId, "fb-a");
    REQUIRE_EQ(targets[1].run.jobId, "fb-b");

    // 4b. Static definition fallbacks measured on a larger host must neither permanently block nor
    //     deadlock an idle smaller machine (e.g. an 8 GiB development VM with ~5.5 GiB free RAM),
    //     while still preventing parallel over-packing and respecting real local history once recorded.
    {
        auto smallRaw = makeResources(4.0f, 4, 5'500 * mib, 7'700 * mib, 50'000 * mib);
        auto smallRunners = makeManualRunners("local", 80.0f, smallRaw, now);
        Scheduler smallSched;
        smallSched.init(TempDir("fb-small-host").path, {}, std::move(smallRunners));
        TestCase hugeFb{{}, "huge-fb", "build", "true", ""};
        hugeFb.estimatedRam = 15'793 * mib;
        TestCase midFb{{}, "mid-fb", "check", "true", ""};
        midFb.estimatedRam = 4'907 * mib;
        smallSched.addTestCases({{"huge-fb", hugeFb}, {"mid-fb", midFb}});
        LocalExecutionDisk smallDisk{"/disk", "ext4:1", 3.2, 7'700 * mib, 7'700 * mib, 50'000ULL * mib};
        REQUIRE(smallSched.runnerCapacityBlocker("local", "huge-fb").empty());
        REQUIRE(smallSched.runnerCapacityBlocker("local", "mid-fb").empty());
        REQUIRE(smallSched.localPlacementBlocker(QueueItem{"huge-fb", makeKey(11), false, false, {}}, smallDisk).empty());
        REQUIRE(smallSched.localPlacementBlocker(QueueItem{"mid-fb", makeKey(12), false, false, {}}, smallDisk).empty());

        std::deque<QueueItem> smallQueue{
            QueueItem{"huge-fb", makeKey(11), false, false, {}},
            QueueItem{"mid-fb", makeKey(12), false, false, {}},
        };
        const auto smallTargets = smallSched.determineLaunchTargets(
            smallQueue, {}, {}, "ext4:1", "local", nullptr, nullptr, 0, nullptr, std::nullopt, now);
        REQUIRE_EQ(smallTargets.size(), std::size_t{1});
        REQUIRE_EQ(smallTargets[0].run.jobId, "huge-fb");
        REQUIRE_EQ(smallQueue.size(), std::size_t{1});

        // Once actual local history exceeding ramTotal is recorded, capacity refusal applies again.
        smallSched.recordRun("huge-fb", "local", TestRun{1, 2.0, 12'000 * mib, 10'000 * mib, 100 * mib, 30.0, 0});
        REQUIRE(!smallSched.runnerCapacityBlocker("local", "huge-fb").empty());
        REQUIRE(!smallSched.localPlacementBlocker(QueueItem{"huge-fb", makeKey(11), false, false, {}}, smallDisk).empty());
    }

    // 5. Key invariance in selection.cpp: changing estimated_ram_mib / estimated_disk_mib preserves exact JobKeys.
    TempDir repoDir("fb-key-invariance");
    const auto repo = repoDir.path / "repo";
    initGitRepo(repo, true);
    writeSimpleJobDefs(repo, {{{"id", "test-a"}, {"kind", "tests"}, {"command", "echo test-a"}}});
    writeFile(repo / "tjm.json", R"({"a.txt": {"jobs": ["test-a"]}})");
    writeFile(repo / "a.txt", "v1\n");
    const auto baseCommit = commitAll(repo, "base");
    TestCases baseCases;
    const auto baseItems = getTestsToRun(baseCommit, repo.string(), {}, {}, &baseCases, nullptr, false, true);
    REQUIRE_EQ(baseItems.size(), std::size_t{1});
    REQUIRE(!baseCases.at("test-a").estimatedRam.has_value());

    writeSimpleJobDefs(repo, {{{"id", "test-a"}, {"kind", "tests"}, {"command", "echo test-a"},
                               {"estimated_ram_mib", 512}, {"estimated_disk_mib", 16}}});
    commitAll(repo, "add estimates");
    TestCases estCases;
    const auto estItems = getTestsToRun(baseCommit, repo.string(), {}, {}, &estCases, nullptr, false, true);
    REQUIRE_EQ(estItems.size(), std::size_t{1});
    REQUIRE(estItems[0].jobKey == baseItems[0].jobKey);
    REQUIRE(estCases.at("test-a").estimatedRam == std::optional<std::int64_t>(512 * mib));
    REQUIRE(estCases.at("test-a").estimatedDisk == std::optional<std::int64_t>(16 * mib));

    // 6. A tree without host requirements is still planned, with no keyed packages.
    std::filesystem::remove(repo / "config" / "host-requirements.json");
    commitAll(repo, "drop host requirements");
    REQUIRE_EQ(getTestsToRun(baseCommit, repo.string(), {}, {}, nullptr, nullptr, false, true).size(),
               baseItems.size());
}

void testDirtyHistoryRecordingLegacyCompatAndEstimation()
{
    TempDir dir("dirty-history");

    // 1. Fresh CSV file writes the 8-column header and tags dirty runs with ",dirty".
    TestRun cleanRun{1000, 2.0, 500 * mib, 300 * mib, 100 * mib, 12.0, 0, false};
    TestRun dirtyRun{2000, 9.0, 4000 * mib, 2000 * mib, 900 * mib, 99.0, 0, true};
    appendJobHistory(dir.path, "local", "job-new", cleanRun);
    appendJobHistory(dir.path, "local", "job-new", dirtyRun);
    const auto rawNew = readFile(dir.path / "local" / "job-new.csv");
    REQUIRE(rawNew.find(std::string(historyHeader) + "\n") == 0);
    REQUIRE(rawNew.find(",0,\n") != std::string::npos);
    REQUIRE(rawNew.find(",0,dirty\n") != std::string::npos);

    std::vector<TestRun> parsedNew;
    loadHistoryFile(dir.path / "local" / "job-new.csv", parsedNew);
    REQUIRE_EQ(parsedNew.size(), std::size_t{2});
    REQUIRE(!parsedNew[0].dirty);
    REQUIRE(parsedNew[1].dirty);

    // 2. Existing legacy 7-column CSVs (both header-only and with rows) accept appended dirty/clean rows seamlessly.
    const auto legacyHeaderOnly = dir.path / "local" / "job-legacy-empty.csv";
    writeFile(legacyHeaderOnly, std::string(legacyHistoryHeader) + "\n");
    appendJobHistory(dir.path, "local", "job-legacy-empty", dirtyRun);
    std::vector<TestRun> parsedLegacyEmpty;
    loadHistoryFile(legacyHeaderOnly, parsedLegacyEmpty);
    REQUIRE_EQ(parsedLegacyEmpty.size(), std::size_t{1});
    REQUIRE(parsedLegacyEmpty[0].dirty);
    REQUIRE_NEAR(*parsedLegacyEmpty[0].duration_seconds, 99.0, 1e-6);

    const auto legacyWithRows = dir.path / "local" / "job-legacy-rows.csv";
    writeFile(legacyWithRows, std::string(legacyHistoryHeader) + "\n1000,2.0,524288000,314572800,104857600,12.0,0\n");
    appendJobHistory(dir.path, "local", "job-legacy-rows", dirtyRun);
    std::vector<TestRun> parsedLegacyRows;
    loadHistoryFile(legacyWithRows, parsedLegacyRows);
    REQUIRE_EQ(parsedLegacyRows.size(), std::size_t{2});
    REQUIRE(!parsedLegacyRows[0].dirty);
    REQUIRE(parsedLegacyRows[1].dirty);

    REQUIRE_THROWS(parseHistoryRow("1000,1.0,1024,512,256,5.0,0,bogus"), std::invalid_argument);

    // 4. Demand estimation: dirty-only jobs use dirty runs; once any clean run exists, all dirty runs are ignored.
    TestCase job{{}, "t-dirty", "tests", "true", ""};
    job.pastRuns["local"].push_back(dirtyRun);
    const auto dirtyOnlyEst = estimateDemand(job, "local");
    REQUIRE(dirtyOnlyEst.has_value());
    REQUIRE_NEAR(dirtyOnlyEst->cpu_avg, 9.0, 1e-6);
    REQUIRE_EQ(dirtyOnlyEst->ram_peak, 4000 * mib);
    REQUIRE_NEAR(dirtyOnlyEst->duration_seconds, 99.0, 1e-6);

    // Adding a clean run (even on another runner) must ignore all dirty runs, including local dirty peaks.
    job.pastRuns["other-host"].push_back(cleanRun);
    const auto cleanWinsEst = estimateDemand(job, "local");
    REQUIRE(cleanWinsEst.has_value());
    REQUIRE_NEAR(cleanWinsEst->cpu_avg, 2.0, 1e-6);
    REQUIRE_EQ(cleanWinsEst->ram_peak, 500 * mib);
    REQUIRE_EQ(*cleanWinsEst->disk_peak, 100 * mib);
    REQUIRE_NEAR(cleanWinsEst->duration_seconds, 12.0, 1e-6);
}


// A run measures RAM and swap together, so a run that swapped far past its job's ceiling records a peak the job's
// RAM cannot hold. Rows already in a history file like that size no estimate, from estimateDemand or job-stats.
void testHistoryEstimatesIgnoreMemoryPeaksAboveTheJobCeiling()
{
    constexpr std::int64_t impossible = 25'670'000'000; // Two zero-filled rows of a 0xff000010-pixel-wide picture.
    TestCase ui{{}, "ui", "tests", "true", ""};
    ui.pastRuns["local"].push_back(TestRun{1, 1.5, 1'079 * mib, 700 * mib, 10 * mib, 30.0, 0});
    ui.pastRuns["local"].push_back(TestRun{2, 1.5, 2'221 * mib, 900 * mib, 12 * mib, 31.0, 0});
    ui.pastRuns["local"].push_back(TestRun{3, 1.5, impossible, 20'000 * mib, 300 * mib, 400.0, 0});

    const auto est = estimateDemand(ui, "local");
    REQUIRE(est.has_value() && !est->isFallback());
    REQUIRE_EQ(est->ram_peak, 2'221 * mib);
    REQUIRE_EQ(est->ram_avg, 900 * mib);
    // Only its memory is passed over: the disk the run wrote still counts.
    REQUIRE_EQ(*est->disk_peak, 300 * mib);

    // A declared memory_mib lowers the ceiling the runs are judged against.
    TestCase declared = ui;
    declared.memoryLimit = 2'048 * mib;
    REQUIRE_EQ(estimateDemand(declared, "local")->ram_peak, 1'079 * mib);
    // A machine whose configured ceiling holds the run lets it count.
    REQUIRE_EQ(estimateDemand(ui, "local", 32'768 * mib)->ram_peak, impossible);

    // A job whose every run lies above its ceiling has no memory history: its definition's estimate applies.
    TestCase onlyImpossible{{}, "only", "tests", "true", ""};
    onlyImpossible.estimatedRam = 1'000 * mib;
    onlyImpossible.pastRuns["local"].push_back(TestRun{1, 1.5, impossible, 20'000 * mib, 300 * mib, 400.0, 0});
    const auto fallback = estimateDemand(onlyImpossible, "local");
    REQUIRE(fallback.has_value() && fallback->definitionFallback);
    REQUIRE_EQ(fallback->ram_peak, 1'500 * mib);

    // job-stats, which `make update-job-estimates` reads, leaves the same rows out of its estimate.
    TempDir dir("impossible-peaks");
    for (const auto& run : ui.pastRuns["local"]) {
        appendJobHistory(dir.path, "local", "ui", run);
    }
    HistoryStore store;
    store.loadAll(dir.path);
    const auto stats = [&] { return store.jobStatsJson().at("jobs").at("ui"); };
    REQUIRE_EQ(stats().at("estimate_ram_peak_bytes").get<std::int64_t>(), 2'221 * mib);
    REQUIRE_EQ(stats().at("estimate_disk_peak_bytes").get<std::int64_t>(), 300 * mib);
    store.noteDeclaredJobMemoryLimit("ui", 2'048 * mib);
    REQUIRE_EQ(stats().at("estimate_ram_peak_bytes").get<std::int64_t>(), 1'079 * mib);
    store.noteDeclaredJobMemoryLimit("ui", 0);
    store.setDefaultJobMemoryLimit(32'768 * mib);
    REQUIRE_EQ(store.defaultJobMemoryLimit(), 32'768 * mib);
    REQUIRE_EQ(stats().at("estimate_ram_peak_bytes").get<std::int64_t>(), impossible);
}

void testResourceProbeParser()
{
    std::istringstream valid(
        "6.500000 8 2\n"
        "run-1 1.250000\n"
        "run-2 0.500000\n"
        "10737418240 17179869184 2147483648\n"
        "1\n"
        "run-1 536870912 65536\n"
        "50000000000 ext4:101 200000000000\n"
        "-1\n");
    const auto parsed = Runner::parseResourceProbeOutput(valid, {"/disk-a", "/disk-missing"});
    REQUIRE_NEAR(parsed.cpu, 6.5, 1e-5);
    REQUIRE_EQ(parsed.cpuCount, 8);
    REQUIRE_EQ(parsed.ram, std::int64_t{10737418240});
    REQUIRE_EQ(parsed.ramTotal, std::int64_t{17179869184});
    REQUIRE_EQ(parsed.swap, std::int64_t{2147483648});
    REQUIRE_NEAR(*parsed.countedUsage.at("run-1").cpu, 1.25, 1e-5);
    REQUIRE_EQ(parsed.countedUsage.at("run-1").ram, std::int64_t{536870912});
    REQUIRE_EQ(parsed.countedUsage.at("run-1").swap, std::int64_t{65536});
    REQUIRE_EQ(parsed.disk.size(), std::size_t{1});
    REQUIRE_EQ(parsed.disk.at("/disk-a").freeBytes, std::int64_t{50000000000});
    REQUIRE_EQ(parsed.disk.at("/disk-a").filesystem, "ext4:101");
    REQUIRE_EQ(parsed.disk.at("/disk-a").totalBytes, std::int64_t{200000000000});

    std::istringstream badCpu("9.5 8 0\n");
    REQUIRE_THROWS(Runner::parseResourceProbeOutput(badCpu, {}), std::runtime_error);
    std::istringstream missingFs("4.0 8 0\n1000 2000 0\n0\n1000\n");
    REQUIRE_THROWS(Runner::parseResourceProbeOutput(missingFs, {"/disk-a"}), std::runtime_error);
}

void testRunnerBudgetReservationsAndExitedRuns()
{
    const auto t0 = Clock::time_point{std::chrono::seconds(1000)};
    // 8 cores, 80% target => cpuLimit = 6.4 cores.
    // Raw says 4.0 free (4.0 busy), including exited run "old" using 2.0 and active VM run "vm1" using 0.5.
    auto raw = makeResources(4.0f, 8, 8'000 * mib, 16'000 * mib, 10'000 * mib);
    raw.countedUsage["old"].cpu = 2.0;
    raw.countedUsage["vm1"].cpu = 0.5;
    raw.countedUsage["vm1"].ram = 1'000 * mib;

    Runner runner;
    runner.init("local", {"/disk"}, 80.0f);

    Run vmRun{"vm1", "vm-job", "sds-run-vm1.service", "/disk", "ext4:1",
              RunEstimate{2.0, 3'000 * mib, 2'000 * mib, 500 * mib, 60.0, 2.0},
              t0 + std::chrono::seconds(50), makeKey(1), false};
    Run unmeasured{"new1", "rust-job", "sds-run-new1.service", "/disk", "ext4:1",
                   RunEstimate{1.5, 2'000 * mib, 1'000 * mib, 200 * mib, 30.0, 0.0},
                   t0 - std::chrono::seconds(5), makeKey(2), false};

    const auto budget = runner.getAvailableResources(raw, t0, {vmRun, unmeasured});
    // busyCores = (8 - 4) - 2.0 (exited "old") = 2.0 -> initial cpu = 6.4 - 2.0 = 4.4.
    // vm1: measured 0.5 < floor 2.0 -> subtracts 1.5; new1: unmeasured -> subtracts 1.5.
    // Final cpu = 4.4 - 1.5 - 1.5 = 1.4.
    REQUIRE_NEAR(budget.cpu, 1.4, 1e-6);
    // RAM: 8000 - (2000 - 1000) - 1000 = 6000 MiB. Peak: 8000 - (3000 - 1000) - 2000 = 4000 MiB.
    REQUIRE_EQ(budget.ram, 6'000 * mib);
    REQUIRE_EQ(budget.peak, 4'000 * mib);
    // Past-due expectedEnd is clamped to plannedAt.
    REQUIRE_EQ(budget.releases.size(), std::size_t{2});
    REQUIRE(budget.releases[1].at == t0);
}

void testPrioritizeQueueCriticalPathAndCycle()
{
    TempDir dir("prioritize");
    const auto t0 = Clock::time_point{std::chrono::seconds(100)};
    auto runners = makeManualRunners("local", 100.0f, makeResources(8.0f, 8, 16'000 * mib, 16'000 * mib, 50'000 * mib), t0);
    Scheduler scheduler;
    scheduler.init(dir.path, {}, std::move(runners));

    TestCases jobs;
    jobs["short-build"] = TestCase{{}, "short-build", "build", "true", ""};
    jobs["long-test"] = TestCase{{}, "long-test", "tests", "true", ""};
    jobs["medium-standalone"] = TestCase{{}, "medium-standalone", "tests", "true", ""};
    scheduler.addTestCases(jobs);
    scheduler.recordRun("short-build", "local", TestRun{1, 1.0, 100 * mib, 100 * mib, 10 * mib, 10.0, 0});
    scheduler.recordRun("long-test", "local", TestRun{1, 1.0, 100 * mib, 100 * mib, 10 * mib, 100.0, 0});
    scheduler.recordRun("medium-standalone", "local", TestRun{1, 1.0, 100 * mib, 100 * mib, 10 * mib, 50.0, 0});

    // short-build (10s) + long-test (100s) => rank 110s, beats medium-standalone (50s).
    std::deque<QueueItem> queue{
        QueueItem{"medium-standalone", makeKey(3), true, true, {}},
        QueueItem{"long-test", makeKey(2), true, true, {{makeKey(1), DependencyRequirement::LocalBuildOutput}}},
        QueueItem{"short-build", makeKey(1), true, true, {}},
    };
    scheduler.prioritizeQueue(queue);
    REQUIRE_EQ(queue[0].testCaseId, "short-build");
    REQUIRE_EQ(queue[1].testCaseId, "long-test");
    REQUIRE_EQ(queue[2].testCaseId, "medium-standalone");

    std::deque<QueueItem> cyclic{
        QueueItem{"short-build", makeKey(1), true, true, {{makeKey(2), DependencyRequirement::Success}}},
        QueueItem{"long-test", makeKey(2), true, true, {{makeKey(1), DependencyRequirement::Success}}},
    };
    REQUIRE_THROWS(scheduler.prioritizeQueue(cyclic), std::invalid_argument);
}

void testDetermineLaunchTargetsCpuCapRamAndBlocker()
{
    TempDir dir("planner-cap");
    const auto t0 = Clock::time_point{std::chrono::seconds(500)};
    // 8 cores @ 100% -> cpuLimit = 8.0, 0.3 cores busy -> 7.7 free. 95% cap = 7.6 cores.
    auto raw = makeResources(7.7f, 8, 4'000 * mib, 8'000 * mib, 10'000 * mib);
    raw.swap = 32'000 * mib; // Swap must never allow a job whose RAM peak exceeds physical RAM.
    Scheduler scheduler;
    scheduler.init(dir.path, {makeKey(99)}, makeManualRunners("local", 100.0f, raw, t0));

    TestCases jobs;
    jobs["heavy-cpu"] = TestCase{{}, "heavy-cpu", "build", "true", ""};
    jobs["too-much-ram"] = TestCase{{}, "too-much-ram", "tests", "true", ""};
    jobs["proven-huge"] = TestCase{{}, "proven-huge", "tests", "true", ""};
    scheduler.addTestCases(jobs);
    scheduler.recordRun("heavy-cpu", "local", TestRun{1, 8.0, 2'000 * mib, 1'000 * mib, 100 * mib, 30.0, 0});
    scheduler.recordRun("too-much-ram", "local", TestRun{1, 1.0, 5'000 * mib, 1'000 * mib, 100 * mib, 30.0, 0});
    scheduler.recordRun("proven-huge", "local", TestRun{1, 1.0, 12'000 * mib, 12'000 * mib, 100 * mib, 30.0, 0});

    LocalExecutionDisk localDisk{"/disk", "ext4:1", 8.0, 8'000 * mib, 8'000 * mib, 10'000ULL * mib};
    REQUIRE(scheduler.localPlacementBlocker(QueueItem{"proven-huge", makeKey(99), true, true, {}}, localDisk).empty());
    REQUIRE(!scheduler.localPlacementBlocker(QueueItem{"proven-huge", makeKey(100), true, true, {}}, localDisk).empty());

    std::deque<QueueItem> queue{
        QueueItem{"too-much-ram", makeKey(2), true, true, {}},
        QueueItem{"heavy-cpu", makeKey(1), true, true, {}},
    };
    const auto decisions = scheduler.determineLaunchTargets(
        queue, {}, {}, "ext4:1", "local", nullptr, nullptr, 0, nullptr, std::nullopt, t0);
    // too-much-ram has peak 5000 MiB > 4000 MiB free RAM -> skipped (even with 32 GiB swap);
    // heavy-cpu's 8.0 CPU demand is capped at 0.95 * 8.0 = 7.6 <= 7.7 free -> starts.
    REQUIRE_EQ(decisions.size(), std::size_t{1});
    REQUIRE_EQ(decisions[0].run.jobId, "heavy-cpu");
    REQUIRE_EQ(queue.size(), std::size_t{1});
    REQUIRE_EQ(queue[0].testCaseId, "too-much-ram");
    REQUIRE(queue[0].waitReasons.at("local").reason.find("not enough memory") != std::string::npos);
}

void testBackfillReservationPreventsStarvation()
{
    TempDir dir("planner-backfill");
    const auto t0 = Clock::time_point{std::chrono::seconds(1000)};
    // 8 cores @ 100% -> 8.0 limit. Active run A uses 4.0 cores and finishes at t0 + 100s (4.0 free now).
    auto raw = makeResources(4.0f, 8, 16'000 * mib, 16'000 * mib, 10'000 * mib);
    raw.countedUsage["run-a"].cpu = 4.0;
    raw.countedUsage["run-a"].ram = 1'000 * mib;
    Scheduler scheduler;
    scheduler.init(dir.path, {}, makeManualRunners("local", 100.0f, raw, t0));

    TestCases jobs;
    jobs["big-head"] = TestCase{{}, "big-head", "tests", "true", ""};
    jobs["short-fill"] = TestCase{{}, "short-fill", "tests", "true", ""};
    jobs["long-starver"] = TestCase{{}, "long-starver", "tests", "true", ""};
    jobs["disk-hog"] = TestCase{{}, "disk-hog", "tests", "true", ""};
    scheduler.addTestCases(jobs);
    // big-head needs 6 cores and 7000 MiB disk -> cannot start now, reserves t0 + 100s (spareCpu = 8 - 6 = 2.0).
    scheduler.recordRun("big-head", "local", TestRun{1, 6.0, 2'000 * mib, 2'000 * mib, 7'000 * mib, 50.0, 0});
    // short-fill needs 3 cores, 20s -> finishes at t0 + 20s <= t0 + 100s -> allowed to backfill.
    scheduler.recordRun("short-fill", "local", TestRun{1, 3.0, 500 * mib, 500 * mib, 500 * mib, 20.0, 0});
    // long-starver needs 3 cores, 200s -> overlaps t0 + 100s and exceeds spareCpu (2.0) -> held back.
    scheduler.recordRun("long-starver", "local", TestRun{1, 3.0, 500 * mib, 500 * mib, 500 * mib, 200.0, 0});
    // disk-hog needs 1 core, 10s, but 4000 MiB disk -> would violate big-head's 7000 MiB disk reservation (10000 - 500 - 4000 < 7000).
    scheduler.recordRun("disk-hog", "local", TestRun{1, 1.0, 500 * mib, 500 * mib, 4'000 * mib, 10.0, 0});

    ActiveRunsByRunner active;
    active["local"].push_back(Run{"run-a", "job-a", "sds-run-a.service", "/disk", "ext4:1",
                                  RunEstimate{4.0, 1'000 * mib, 1'000 * mib, 0, 100.0, 0.0},
                                  t0 + std::chrono::seconds(100), makeKey(10), false});

    std::deque<QueueItem> queue{
        QueueItem{"big-head", makeKey(1), true, true, {}},
        QueueItem{"long-starver", makeKey(2), true, true, {}},
        QueueItem{"short-fill", makeKey(3), true, true, {}},
        QueueItem{"disk-hog", makeKey(4), true, true, {}},
    };
    std::optional<BackfillReservation> reservation;
    bool waitingForRes = false;
    const auto decisions = scheduler.determineLaunchTargets(
        queue, {}, active, "ext4:1", "local", nullptr, &reservation, 0, &waitingForRes, std::nullopt, t0);

    REQUIRE(waitingForRes);
    REQUIRE(reservation.has_value());
    REQUIRE(reservation->start == t0 + std::chrono::seconds(100));
    REQUIRE_EQ(decisions.size(), std::size_t{1});
    REQUIRE_EQ(decisions[0].run.jobId, "short-fill");
    REQUIRE_EQ(queue.size(), std::size_t{3});
    REQUIRE(queue[1].waitReasons.at("local").reason.find("held for an earlier job") != std::string::npos);
    REQUIRE(queue[2].waitReasons.at("local").reason.find("no filesystem has") != std::string::npos);
}

void testExclusiveDependenciesAndAffinity()
{
    TempDir dir("planner-deps");
    const auto t0 = Clock::time_point{std::chrono::seconds(200)};
    auto raw = makeResources(8.0f, 8, 16'000 * mib, 16'000 * mib, 50'000 * mib);
    Scheduler scheduler;
    scheduler.init(dir.path, {makeKey(50)}, makeManualRunners("local", 100.0f, raw, t0));

    TestCases jobs;
    jobs["unknown-job"] = TestCase{{}, "unknown-job", "vm", "true", ""};
    jobs["needs-build"] = TestCase{{}, "needs-build", "tests", "true", ""};
    jobs["remote-only"] = TestCase{{}, "remote-only", "build", "true", ""};
    jobs["grouped-remote"] = TestCase{{}, "grouped-remote", "build", "true", ""};
    jobs["already-proven"] = TestCase{{}, "already-proven", "tests", "true", ""};
    scheduler.addTestCases(jobs);
    for (const auto* id : {"needs-build", "remote-only", "grouped-remote", "already-proven"}) {
        scheduler.recordRun(id, "local", TestRun{1, 1.0, 200 * mib, 100 * mib, 10 * mib, 5.0, 0});
    }

    QueueItem remoteOnly{"remote-only", makeKey(3), true, true, {}};
    remoteOnly.onlyOn = "remote-1";
    QueueItem groupedRemote{"grouped-remote", makeKey(4), true, true, {}};
    groupedRemote.buildGroup = 1;
    groupedRemote.groupOn = "remote-1";

    CompletedJobsByRunner completed;
    completed["remote-1"].insert(makeKey(77)); // build output exists on remote-1, not on local

    std::deque<QueueItem> queue{
        QueueItem{"already-proven", makeKey(50), true, true, {}},
        std::move(remoteOnly),
        std::move(groupedRemote),
        QueueItem{"needs-build", makeKey(2), true, true, {{makeKey(77), DependencyRequirement::LocalBuildOutput}}},
        QueueItem{"unknown-job", makeKey(1), true, true, {}},
    };

    const auto decisions = scheduler.determineLaunchTargets(
        queue, completed, {}, "ext4:1", "local", nullptr, nullptr, 0, nullptr, std::nullopt, t0);
    // already-proven is silently removed; remote-only & grouped-remote & needs-build wait; unknown-job starts exclusively.
    REQUIRE_EQ(decisions.size(), std::size_t{1});
    REQUIRE_EQ(decisions[0].run.jobId, "unknown-job");
    REQUIRE(decisions[0].run.exclusive);
    REQUIRE_EQ(queue.size(), std::size_t{3});
    REQUIRE(queue[0].waitReasons.at("local").reason.find("only on remote-1") != std::string::npos);
    REQUIRE(queue[1].waitReasons.at("local").reason.find("builds on remote-1") != std::string::npos);
    REQUIRE(queue[2].waitReasons.at("local").reason.find("ran on remote-1, not on local") != std::string::npos);
}

void testSampleOverlappedExitAndCpuWait()
{
    TempDir dir("planner-cpuwait");
    const auto t0 = Clock::time_point{std::chrono::seconds(2000)};
    RunnerSampler* sampler = nullptr;
    // Sample started at t0 - 250ms, ended at t0; lastFinished at t0 - 100ms => sample overlapped exit.
    auto raw = makeResources(2.0f, 8, 16'000 * mib, 16'000 * mib, 50'000 * mib);
    Scheduler scheduler;
    scheduler.init(dir.path, {}, makeManualRunners("local", 100.0f, raw, t0, std::chrono::milliseconds(250), &sampler));

    TestCases jobs;
    jobs["big-cpu"] = TestCase{{}, "big-cpu", "tests", "true", ""};
    scheduler.addTestCases(jobs);
    scheduler.recordRun("big-cpu", "local", TestRun{1, 5.0, 200 * mib, 100 * mib, 10 * mib, 10.0, 0});

    std::deque<QueueItem> queue{QueueItem{"big-cpu", makeKey(1), true, true, {}}};
    CpuWait cpuWait;
    std::optional<BackfillReservation> reservation;
    const auto decisions = scheduler.determineLaunchTargets(
        queue, {}, {}, "ext4:1", "local", &cpuWait, &reservation, 0, nullptr,
        t0 - std::chrono::milliseconds(100), t0);
    REQUIRE(decisions.empty());
    REQUIRE(cpuWait.sampler.get() == sampler);
    REQUIRE(reservation.has_value());
    // Same sample timestamp cannot wake.
    REQUIRE(!cpuWait.canStart({}, t0));
    // Newer sample still lacking CPU cannot wake.
    sampler->setSample(ResourceSample{makeResources(3.0f, 8, 16'000 * mib, 16'000 * mib, 50'000 * mib),
                                      t0 + std::chrono::seconds(1), std::chrono::milliseconds(250), nullptr});
    REQUIRE(!cpuWait.canStart({}, t0 + std::chrono::seconds(1)));
    sampler->setSample(ResourceSample{makeResources(6.0f, 8, 16'000 * mib, 16'000 * mib, 50'000 * mib),
                                      t0 + std::chrono::seconds(2), std::chrono::milliseconds(250), nullptr});
    REQUIRE(cpuWait.canStart({}, t0 + std::chrono::seconds(2)));
}


void testConfigValidatorsAndCliParsing()
{
    REQUIRE(validServerAlias("builder-1"));
    REQUIRE(validServerAlias("user@10.0.0.5"));
    REQUIRE(!validServerAlias("local"));
    REQUIRE(!validServerAlias("-bad"));
    REQUIRE(!validServerAlias("a..b"));
    REQUIRE(!validServerAlias("bad/host"));

    REQUIRE_EQ(validatePlainAbsolutePath("/var/tmp/dir/", "p", false), "/var/tmp/dir");
    REQUIRE_THROWS(validatePlainAbsolutePath("/var/tmp/dir/", "p", true), std::runtime_error);
    REQUIRE_THROWS(validatePlainAbsolutePath("relative/path", "p"), std::runtime_error);
    REQUIRE_THROWS(validatePlainAbsolutePath("/a/../b", "p"), std::runtime_error);
    REQUIRE_THROWS(validatePlainAbsolutePath("/a:b", "p"), std::runtime_error);
    REQUIRE_THROWS(validatePlainAbsolutePath("/", "p"), std::runtime_error);

    REQUIRE_EQ(*parsePositiveSize("12"), std::size_t{12});
    REQUIRE(!parsePositiveSize("0").has_value());
    REQUIRE(!parsePositiveSize("-3").has_value());
    REQUIRE_NEAR(*parseCpuPercent("75.5"), 75.5, 1e-4);
    REQUIRE(!parseCpuPercent("9.9").has_value());
    REQUIRE(!parseCpuPercent("101").has_value());

    const auto [opts, rest] = extractGlobalOptions({
        "status", "--socket=/tmp/s.sock", "--local-cpu-percent", "65", "--max-active-requests", "5",
        "--run-time-limit=900", "--no-config", "--", "--socket", "literal"});
    REQUIRE(opts.noConfig);
    REQUIRE_EQ(opts.socketPath->string(), "/tmp/s.sock");
    REQUIRE_NEAR(*opts.localCpuPercent, 65.0, 1e-4);
    REQUIRE_EQ(*opts.maxActiveRequests, std::size_t{5});
    REQUIRE_EQ(opts.runTimeLimit->count(), 900);
    REQUIRE_EQ(rest.size(), std::size_t{3});
    REQUIRE_EQ(rest[0], "status");
    REQUIRE_EQ(rest[1], "--socket");
    REQUIRE_EQ(rest[2], "literal");

    REQUIRE_THROWS(extractGlobalOptions({"--local-cpu-percent", "5"}), UsageError);
    REQUIRE_THROWS(extractGlobalOptions({"--max-active-requests", "0"}), UsageError);
    REQUIRE_THROWS(extractGlobalOptions({"--socket"}), UsageError);
}

void testConfigXdgStandaloneAndPrecedence()
{
    TempDir dir("config-xdg");
    const auto xdgCfg = dir.path / "xdg-cfg";
    const auto xdgState = dir.path / "xdg-state";
    ScopedEnv e1("XDG_CONFIG_HOME", xdgCfg.string());
    ScopedEnv e2("XDG_STATE_HOME", xdgState.string());
    ScopedEnv e3("SDSCHEDULER_CONFIG", std::nullopt);
    ScopedEnv e4("SDSCHEDULER_SOCKET", std::nullopt);
    ScopedEnv e5("SDSCHEDULER_STATE_DIR", std::nullopt);
    ScopedEnv e6("SDSCHEDULER_PROOF_STORE", std::nullopt);

    const auto def = loadConfig({});
    REQUIRE(!def.configFile.has_value());
    REQUIRE_EQ(def.stateDir, xdgState / "sdscheduler");
    REQUIRE_EQ(def.proofPath, xdgState / "sdscheduler" / "proofs.txt");
    REQUIRE_EQ(def.maxActiveRequests, std::size_t{3});
    REQUIRE_NEAR(def.local.targetCpuPercentage, 80.0, 1e-4);

    const auto badCfg = dir.path / "bad.json";
    writeFile(badCfg, R"({"schema": 1, "unknown_option": true})");
    CliOptions badOpts;
    badOpts.configPath = badCfg;
    REQUIRE_THROWS(loadConfig(badOpts), std::runtime_error);

    // Standalone config in XDG_CONFIG_HOME is loaded implicitly, ignored with --no-config, overridden by env/CLI.
    const auto defaultFile = xdgCfg / "sdscheduler" / "config.json";
    writeFile(defaultFile, R"({
        "schema": 1,
        "max_active_requests": 4,
        "run_time_limit_seconds": 1200,
        "local": {"cpu_target_percent": 55}
    })");
    const auto implicit = loadConfig({});
    REQUIRE(implicit.configFile.has_value());
    REQUIRE_EQ(implicit.maxActiveRequests, std::size_t{4});
    REQUIRE_EQ(implicit.runTimeLimit.count(), 1200);
    REQUIRE_NEAR(implicit.local.targetCpuPercentage, 55.0, 1e-4);

    CliOptions noCfgOpts;
    noCfgOpts.noConfig = true;
    const auto ignored = loadConfig(noCfgOpts);
    REQUIRE(!ignored.configFile.has_value());
    REQUIRE_EQ(ignored.maxActiveRequests, std::size_t{3});

    ScopedEnv envSock("SDSCHEDULER_SOCKET", (dir.path / "env.sock").string());
    CliOptions cliOpts;
    cliOpts.socketPath = dir.path / "cli.sock";
    cliOpts.localCpuPercent = 70.0f;
    const auto overrideCfg = loadConfig(cliOpts);
    REQUIRE_EQ(overrideCfg.socketPath, dir.path / "cli.sock");
    REQUIRE_NEAR(overrideCfg.local.targetCpuPercentage, 70.0, 1e-4);
}

void testConfigSeedDeskRepoMutatorAndServers()
{
    TempDir dir("config-seeddesk");
    const auto xdgCfg = dir.path / "xdg-cfg";
    ScopedEnv e1("XDG_CONFIG_HOME", xdgCfg.string());
    ScopedEnv e2("SDSCHEDULER_CONFIG", std::nullopt);
    ScopedEnv e3("SDSCHEDULER_SOCKET", std::nullopt);
    ScopedEnv e4("SDSCHEDULER_STATE_DIR", std::nullopt);
    ScopedEnv e5("SDSCHEDULER_PROOF_STORE", std::nullopt);

    const auto repo = dir.path / "MySeedDesk";
    initGitRepo(repo);
    writeFile(repo / "README", "hello\n");
    commitAll(repo, "init");

    const auto worktree = dir.path / "wt-branch";
    runCheckedGit(repo, {"worktree", "add", "-q", "-b", "feat", worktree.string()});
    const auto commonDir = resolveCommonGitDir(repo);
    REQUIRE_EQ(resolveCommonGitDir(worktree), commonDir);

    struct stat gitStat{};
    REQUIRE_EQ(lstat(commonDir.c_str(), &gitStat), 0);

    const auto validBase = std::filesystem::weakly_canonical(dir.path) / "disk-ok";
    const auto validStorage = validBase / ".seeddesk-mutator-worktrees" / "MySeedDesk";
    std::filesystem::create_directories(validStorage);
    writeFile(validStorage / ".seeddesk-storage-v1",
              nlohmann::json{{"schema", 1},
                             {"git_device", static_cast<std::uint64_t>(gitStat.st_dev)},
                             {"git_inode", static_cast<std::uint64_t>(gitStat.st_ino)}}
                  .dump());

    const auto wrongBase = std::filesystem::weakly_canonical(dir.path) / "disk-wrong";
    const auto wrongStorage = wrongBase / ".seeddesk-mutator-worktrees" / "MySeedDesk";
    std::filesystem::create_directories(wrongStorage);
    writeFile(wrongStorage / ".seeddesk-storage-v1",
              nlohmann::json{{"schema", 1},
                             {"git_device", static_cast<std::uint64_t>(gitStat.st_dev)},
                             {"git_inode", static_cast<std::uint64_t>(gitStat.st_ino) + 1}}
                  .dump());

    const auto unmountedBase = std::filesystem::weakly_canonical(dir.path) / "disk-unmounted";
    std::filesystem::create_directories(unmountedBase);

    // A sticky group-writable base is used; a base everyone can write to is skipped, sticky or not.
    const auto markBase = [&](const std::filesystem::path& base, std::filesystem::perms perms) {
        const auto storage = base / ".seeddesk-mutator-worktrees" / "MySeedDesk";
        std::filesystem::create_directories(storage);
        writeFile(storage / ".seeddesk-storage-v1",
                  nlohmann::json{{"schema", 1},
                                 {"git_device", static_cast<std::uint64_t>(gitStat.st_dev)},
                                 {"git_inode", static_cast<std::uint64_t>(gitStat.st_ino)}}
                      .dump());
        std::filesystem::permissions(base, perms);
        return storage;
    };
    using std::filesystem::perms;
    std::filesystem::permissions(validBase, perms::owner_all | perms::group_read | perms::group_exec |
                                     perms::others_read | perms::others_exec);
    const auto stickyBase = std::filesystem::weakly_canonical(dir.path) / "disk-sticky";
    const auto stickyStorage = markBase(stickyBase, perms::owner_all | perms::group_all | perms::others_read |
                                                        perms::others_exec | perms::sticky_bit);
    const auto openBase = std::filesystem::weakly_canonical(dir.path) / "disk-open";
    markBase(openBase, perms::all | perms::sticky_bit);

    writeFile(commonDir / "seeddesk" / "mutator-settings.json",
              nlohmann::json{{"schema", 1},
                             {"cpu_target_percent", 62.5},
                             {"worktree_storage_bases",
                              {validBase.string(), wrongBase.string(), unmountedBase.string(),
                               stickyBase.string(), openBase.string()}}}
                  .dump());

    // SeedDesk gate-runner-servers.json with forward-compatible unknown fields.
    writeFile(xdgCfg / "seeddesk" / "gate-runner-servers.json", R"({
        "schema": 1,
        "servers": [
            {"alias": "builder-a", "directory": null, "enabled": true, "build_transfers": "auto"},
            {"alias": "builder-b", "directory": "/srv/sds", "enabled": false}
        ]
    })");

    CliOptions opts;
    opts.repoPath = worktree;
    const auto cfg = loadConfig(opts);
    REQUIRE_EQ(cfg.commonGitDir.value(), commonDir);
    REQUIRE_EQ(cfg.stateDir, commonDir / "seeddesk" / "sdscheduler");
    // Labs boot the guest images the pool's VM jobs provision.
    REQUIRE_EQ(cfg.local.vmCache, (commonDir.parent_path() / "tests" / "vm" / "cache").string());
    REQUIRE_EQ(cfg.socketPath, cfg.stateDir / "socket");
    REQUIRE_NEAR(cfg.local.targetCpuPercentage, 62.5, 1e-4);
    REQUIRE_EQ(cfg.verifiedStorageBases.size(), std::size_t{2});
    REQUIRE_EQ(cfg.verifiedStorageBases[0].storageDir, validStorage);
    REQUIRE_EQ(cfg.verifiedStorageBases[1].storageDir, stickyStorage);
    REQUIRE(!std::filesystem::exists(unmountedBase / ".seeddesk-mutator-worktrees"));
    REQUIRE_EQ(cfg.warnings.size(), std::size_t{3});
    REQUIRE(cfg.warnings[2].find(openBase.string() + ": everyone can write to it") != std::string::npos);
    REQUIRE(cfg.warnings[2].find("Settings, Worktree storage") != std::string::npos);
    REQUIRE_EQ(cfg.servers.size(), std::size_t{2});
    REQUIRE_EQ(cfg.servers[0].address, "builder-a");
    REQUIRE(!cfg.servers[0].remoteDirectory.has_value());
    REQUIRE(cfg.servers[0].enabled);
    REQUIRE_EQ(cfg.servers[1].address, "builder-b");
    REQUIRE_EQ(*cfg.servers[1].remoteDirectory, "/srv/sds");
    REQUIRE(!cfg.servers[1].enabled);
}

void testStorageBasePermissionsAllowOnlyTheAccountToWrite()
{
    constexpr uid_t me = 1000;
    bool asked = false;
    const auto privateGroup = [&] {
        asked = true;
        return true;
    };
    const auto sharedGroup = [&] {
        asked = true;
        return false;
    };
    REQUIRE(!storageBasePermissionProblem(me, S_IFDIR | 0755, me, sharedGroup));
    REQUIRE(!asked);
    // Ubuntu's and Mint's umask 002 makes a folder its owner's private group can write to.
    REQUIRE(!storageBasePermissionProblem(me, S_IFDIR | 0775, me, privateGroup));
    REQUIRE(asked);
    const auto shared = storageBasePermissionProblem(me, S_IFDIR | 0775, me, sharedGroup);
    REQUIRE(shared);
    REQUIRE(shared->find("chmod g-w") != std::string::npos);
    REQUIRE(shared->find("chmod +t") != std::string::npos);
    REQUIRE(shared->find("Settings, Worktree storage") != std::string::npos);
    REQUIRE(!storageBasePermissionProblem(me, S_IFDIR | S_ISVTX | 0775, me, sharedGroup));
    REQUIRE(storageBasePermissionProblem(me, S_IFDIR | 0777, me, privateGroup));
    REQUIRE(storageBasePermissionProblem(me, S_IFDIR | S_ISVTX | 0777, me, privateGroup));
    REQUIRE(!storageBasePermissionProblem(0, S_IFDIR | 0755, me, sharedGroup));
    REQUIRE(storageBasePermissionProblem(0, S_IFDIR | 0775, me, privateGroup));
    REQUIRE(storageBasePermissionProblem(1001, S_IFDIR | 0755, me, privateGroup));
    // A group that is not the account's primary group is never its private group.
    REQUIRE(!groupIsPrivateToAccount(getegid() + 1, geteuid()));
}

void testAnAccessControlListNamingAnotherWriterSharesAStorageBase()
{
    constexpr uid_t me = 1000;
    constexpr gid_t group = 2000;
    struct Entry
    {
        std::uint16_t tag;
        std::uint16_t permissions;
        std::uint32_t id;
    };
    constexpr std::uint32_t unnamed = 0xffffffffu;
    const auto append = [](std::string& bytes, std::uint32_t value, int count) {
        for (int index = 0; index < count; ++index) {
            bytes.push_back(static_cast<char>((value >> (8 * index)) & 0xffu));
        }
    };
    // The kernel's encoding of rwxrwxr-x with these named entries.
    const auto naming = [&](const std::vector<Entry>& named) {
        std::vector<Entry> entries{{0x01, 7, unnamed}, {0x04, 7, unnamed}};
        entries.insert(entries.end(), named.begin(), named.end());
        entries.push_back({0x10, 7, unnamed});
        entries.push_back({0x20, 5, unnamed});
        std::string bytes;
        append(bytes, 2, 4);
        for (const auto& entry : entries) {
            append(bytes, entry.tag, 2);
            append(bytes, entry.permissions, 2);
            append(bytes, entry.id, 4);
        }
        return bytes;
    };
    REQUIRE(!aclGrantsNamedWrite(naming({}), group, me));
    REQUIRE(aclGrantsNamedWrite(naming({{0x02, 7, 1001}}), group, me));
    REQUIRE(aclGrantsNamedWrite(naming({{0x08, 7, 1001}}), group, me));
    REQUIRE(!aclGrantsNamedWrite(naming({{0x02, 5, 1001}, {0x08, 5, 1001}}), group, me));
    // The account and the folder's own group are not somebody else.
    REQUIRE(!aclGrantsNamedWrite(naming({{0x02, 7, me}, {0x08, 7, group}}), group, me));
    // The same entries written out byte by byte, so the encoding itself is fixed.
    REQUIRE(aclGrantsNamedWrite(std::string_view("\x02\0\0\0\x02\0\x02\0\xe9\x03\0\0", 12), group, me));
    REQUIRE(aclGrantsNamedWrite(std::string_view("\x02\0\0\0\x08\0\x02\0\xe9\x03\0\0", 12), group, me));
    // A list that cannot be understood or read counts as shared.
    REQUIRE(aclGrantsNamedWrite(std::string_view(), group, me));
    REQUIRE(aclGrantsNamedWrite(std::string_view("\x03\0\0\0", 4), group, me));
    REQUIRE(aclGrantsNamedWrite(std::string_view("\x02\0\0\0\x02\0\x05\0", 8), group, me));
    REQUIRE(accessAclGrantsNamedWrite("/nonexistent/storage-base", group, me));
}

void testExtractedTreeFromAServerHoldsOnlyFilesAndDirectories()
{
    TempDir dir("extracted-tree");
    const auto plain = dir.path / "plain";
    std::filesystem::create_directories(plain / "sub");
    writeFile(plain / "sub" / "file.txt", "evidence\n");
    validateExtractedTreeNoEscape(plain);
    validateExtractedTreeNoEscape(plain, ExtractedTreeCheck::FilesAndDirectoriesOnly);

    const auto linked = dir.path / "linked";
    std::filesystem::create_directories(linked);
    writeFile(linked / "file.txt", "evidence\n");
    std::filesystem::create_symlink("file.txt", linked / "alias");
    validateExtractedTreeNoEscape(linked);
    REQUIRE_THROWS(validateExtractedTreeNoEscape(linked, ExtractedTreeCheck::FilesAndDirectoriesOnly),
                   std::runtime_error);

    const auto hard = dir.path / "hard";
    std::filesystem::create_directories(hard);
    writeFile(hard / "file.txt", "evidence\n");
    std::filesystem::create_hard_link(hard / "file.txt", hard / "second");
    REQUIRE_THROWS(validateExtractedTreeNoEscape(hard, ExtractedTreeCheck::FilesAndDirectoriesOnly),
                   std::runtime_error);

    REQUIRE(extractedTreeCheckFor(Host("local")) == ExtractedTreeCheck::LinksWithinTree);
    REQUIRE(extractedTreeCheckFor(Host("builder-a")) == ExtractedTreeCheck::FilesAndDirectoriesOnly);
}


void testSelectionDiffProofsDepsAndBuildGroups()
{
    PlanFixture fixture("selection");
    const auto& repo = fixture.repo;
    writeFile(repo / "TestJobDefinitions.json", R"({
        "groups": {},
        "hub_files": [],
        "app_job_slots": {},
        "jobs": [
            {
                "id": "build-a",
                "kind": "build",
                "command": "echo build-a",
                "skip_hashing": true,
                "built_when_needed": true
            },
            {
                "id": "test-a",
                "kind": "tests",
                "command": "echo test-a",
                "depends_on": ["build-a"],
                "private_scratch_mib": 64,
                "private_scratch_size_mib": 1024
            },
            {
                "id": "lint-a",
                "kind": "lint",
                "command": "echo lint-a",
                "checks_inputs_of": "test-a"
            },
            {
                "id": "test-b",
                "kind": "tests",
                "command": "echo test-b"
            }
        ]
    })");
    writeFile(repo / "tjm.json", R"({
        "a.txt": {"jobs": ["test-a"]},
        "b.txt": {"jobs": ["test-b"]}
    })");
    writeFile(repo / "a.txt", "v1\n");
    writeFile(repo / "b.txt", "v1\n");
    const auto baseCommit = fixture.commit("base");

    REQUIRE(getTestsToRun(baseCommit, repo.string(), {}).empty());

    // Modify a.txt and commit: selects test-a, lint-a (checks_inputs_of test-a), and build-a (dependency).
    writeFile(repo / "a.txt", "v2\n");
    fixture.commit("change a");

    TestCases cases;
    std::vector<ExecutionCheckout> checkouts;
    const auto items = getTestsToRun(baseCommit, repo.string(), {}, {}, &cases, &checkouts);
    REQUIRE_EQ(items.size(), std::size_t{3});
    REQUIRE_EQ(checkouts.size(), std::size_t{1});
    REQUIRE_EQ(cases.at("test-a").privateScratch, 64 * mib);
    REQUIRE_EQ(cases.at("test-a").privateScratchSize, 1024 * mib);

    const QueueItem* buildItem = nullptr;
    const QueueItem* testItem = nullptr;
    const QueueItem* lintItem = nullptr;
    for (const auto& item : items) {
        if (item.testCaseId == "build-a") buildItem = &item;
        if (item.testCaseId == "test-a") testItem = &item;
        if (item.testCaseId == "lint-a") lintItem = &item;
    }
    REQUIRE(buildItem != nullptr && testItem != nullptr && lintItem != nullptr);
    REQUIRE(buildItem->buildGroup != 0);
    REQUIRE_EQ(testItem->buildGroup, std::size_t{0});
    REQUIRE_EQ(testItem->dependencies.size(), std::size_t{1});
    REQUIRE(testItem->dependencies[0].requirement == DependencyRequirement::LocalBuildOutput);
    REQUIRE(!buildItem->allowProofReuse);

    // Providing proofs for test-a and lint-a skips all three (build-a is built_when_needed).
    Proofs proofs{testItem->jobKey, lintItem->jobKey};
    REQUIRE(getTestsToRun(baseCommit, repo.string(), {}, proofs).empty());

    // --ignore-proofs still selects all three.
    REQUIRE_EQ(getTestsToRun(baseCommit, repo.string(), {}, proofs, nullptr, nullptr, true, false).size(),
               std::size_t{3});
    // --all selects all four (including test-b) even without a base commit.
    REQUIRE_EQ(getTestsToRun("", repo.string(), {}, proofs, nullptr, nullptr, false, true).size(),
               std::size_t{4});

    writeFile(repo / "a.txt", "dirty\n");
    REQUIRE_THROWS(getTestsToRun(baseCommit, repo.string(), {}), std::runtime_error);
}

namespace {

const PlannedJobInfo& plannedJob(const PlanSummary& plan, std::string_view id)
{
    for (const auto& item : plan.pending) {
        if (item.id == id) {
            return item;
        }
    }
    throw std::runtime_error("job " + std::string(id) + " is not pending");
}

std::vector<std::string> plannedIds(const PlanSummary& plan)
{
    std::vector<std::string> ids;
    for (const auto& item : plan.pending) {
        ids.push_back(item.id);
    }
    return ids;
}

bool hasReason(const PlannedJobInfo& item, const std::string& kind, const std::string& subject = {},
               const std::string& group = {}, const std::string& change = {})
{
    return std::any_of(item.reasons.begin(), item.reasons.end(), [&](const PendingReason& reason) {
        return reason.kind == kind && reason.subject == subject && reason.group == group && reason.change == change;
    });
}

}

void testPlanReasonsWaysPulledOrderAndCanonical()
{
    PlanFixture fixture;
    const auto& repo = fixture.repo;
    writeFile(repo / "TestJobDefinitions.json", R"({
        "groups": {"core": ["tests-a", "tests-b"]},
        "hub_files": ["shared/"],
        "app_job_slots": {},
        "jobs": [
            {"id": "build-a", "kind": "build", "command": "echo build"},
            {"id": "tests-a", "kind": "tests", "command": "echo a", "depends_on": ["build-a"]},
            {"id": "tests-b", "kind": "tests", "command": "echo b"},
            {"id": "advisories", "kind": "check", "command": "echo live", "skip_hashing": true}
        ]
    })");
    writeFile(repo / "tjm.json", R"({"TestJobDefinitions.json": {"jobs": []}, "tjm.json": {"jobs": []},
        "a.txt": {"jobs": ["tests-a"]}, "b.txt": {"jobs": ["tests-b", "advisories"]}})");
    writeFile(repo / "shared" / "tjm.json", R"({"tjm.json": {"jobs": []}, "lib.txt": {"jobs": ["@core", "tests-b"]}})");
    writeFile(repo / "a.txt", "v1\n");
    writeFile(repo / "b.txt", "v1\n");
    writeFile(repo / "shared" / "lib.txt", "v1\n");
    const auto base = fixture.commit("base");

    // A change through a group names every way the file names each job; a dependency without a proof is
    // pulled in; a job's mode-only change says so.
    writeFile(repo / "shared" / "lib.txt", "v2\n");
    REQUIRE_EQ(chmod((repo / "b.txt").c_str(), 0755), 0);
    fixture.commit("change shared and b");
    SelectionOptions options;
    auto plan = planPendingJobs(base, repo.string(), {}, {}, options);
    REQUIRE_EQ(plan.base, base);
    REQUIRE((plannedIds(plan) == std::vector<std::string>{"build-a", "tests-a", "tests-b", "advisories"}));
    REQUIRE(hasReason(plannedJob(plan, "tests-a"), "file", "shared/lib.txt", "core", "changed"));
    REQUIRE(hasReason(plannedJob(plan, "build-a"), "pulled", "tests-a"));
    const auto& testsB = plannedJob(plan, "tests-b");
    // The direct name comes before the group it also came through.
    REQUIRE_EQ(testsB.reasons.size(), std::size_t{3});
    REQUIRE(testsB.reasons[0].kind == "file" && testsB.reasons[0].subject == "b.txt" &&
            testsB.reasons[0].change == "executable permission changed");
    REQUIRE(testsB.reasons[1].subject == "shared/lib.txt" && testsB.reasons[1].group.empty());
    REQUIRE(testsB.reasons[2].subject == "shared/lib.txt" && testsB.reasons[2].group == "core");
    REQUIRE(!plannedJob(plan, "advisories").unkeyed);

    // A previous failure runs first, with the pending jobs it depends on; nothing is added or removed.
    options.failed = {"tests-a"};
    plan = planPendingJobs(base, repo.string(), {}, {}, options);
    REQUIRE((plannedIds(plan) == std::vector<std::string>{"build-a", "tests-a", "tests-b", "advisories"}));
    options.failed = {"tests-b"};
    plan = planPendingJobs(base, repo.string(), {}, {}, options);
    REQUIRE((plannedIds(plan) == std::vector<std::string>{"tests-b", "build-a", "tests-a", "advisories"}));
    REQUIRE(plannedJob(plan, "tests-b").failedBefore);
    options.failed.clear();

    // A proven key leaves a job out and names it proven; the build it would have pulled is no longer pending.
    Proofs proofs{*parseJobKey(plan.keys.at("tests-a"))};
    plan = planPendingJobs(base, repo.string(), {}, proofs, options);
    REQUIRE((plannedIds(plan) == std::vector<std::string>{"tests-b", "advisories"}));
    REQUIRE((plan.proven == std::vector<std::string>{"tests-a"}));

    writeFile(repo / "TestJobDefinitions.json", R"({
        "groups": {"core": ["tests-a", "tests-b"]},
        "hub_files": ["shared/"],
        "app_job_slots": {},
        "jobs": [
            {"id": "build-a", "kind": "build", "command": "echo build"},
            {"id": "tests-a", "kind": "tests", "command": "echo a2", "depends_on": ["build-a"]},
            {"id": "tests-b", "kind": "tests", "command": "echo b"},
            {"id": "advisories", "kind": "check", "command": "echo live", "skip_hashing": true},
            {"id": "tests-c", "kind": "tests", "command": "echo c"}
        ]
    })");
    writeFile(repo / "c.txt", "v1\n");
    writeFile(repo / "tjm.json", R"({"TestJobDefinitions.json": {"jobs": []}, "tjm.json": {"jobs": []},
        "a.txt": {"jobs": ["tests-a"]}, "b.txt": {"jobs": ["tests-b", "advisories"]},
        "c.txt": {"jobs": ["tests-c", "tests-a"]}})");
    fixture.commit("definitions");
    plan = planPendingJobs(base, repo.string(), {}, {}, options);
    REQUIRE(hasReason(plannedJob(plan, "tests-c"), "new"));
    REQUIRE(hasReason(plannedJob(plan, "tests-a"), "definition"));
    REQUIRE(hasReason(plannedJob(plan, "tests-a"), "file", "c.txt", "", "was added"));

    // With no base (a canonical checkout) every unproven job is pending, and a live check always.
    plan = planPendingJobs("", repo.string(), {}, {}, options);
    REQUIRE(plan.base.empty());
    REQUIRE(hasReason(plannedJob(plan, "tests-c"), "canonical", "", "", "no proof for this key"));
    REQUIRE(hasReason(plannedJob(plan, "advisories"), "canonical", "", "",
                      "it checks what changes outside the repository (advisories, this host), so it runs every time"));
    REQUIRE(plan.proven.empty());
}

void testPlanDirtyAssetUnkeyedAndSubmitPlan()
{
    PlanFixture fixture;
    const auto& repo = fixture.repo;
    writeFile(repo / "TestJobDefinitions.json", R"({
        "groups": {}, "hub_files": [], "app_job_slots": {},
        "jobs": [
            {"id": "tests-a", "kind": "tests", "command": "echo a"},
            {"id": "tests-b", "kind": "tests", "command": "echo b"}
        ]
    })");
    writeFile(repo / "tjm.json", R"({"a.txt": {"jobs": ["tests-a"]}, "b.txt": {"jobs": ["tests-b"]}})");
    writeFile(repo / "a.txt", "v1\n");
    writeFile(repo / "b.txt", "v1\n");
    const auto base = fixture.commit("base");
    const auto asset = fixture.dir.path / "asset";
    initGitRepo(asset);
    writeFile(asset / "tjm.json", R"({"x.txt": {"jobs": ["tests-a"]}})");
    writeFile(asset / "x.txt", "v1\n");
    const auto assetHead = commitAll(asset, "asset");
    const std::vector<AssetRepository> assets{{"things", asset.string(), assetHead}};

    SelectionOptions options;
    REQUIRE(planPendingJobs(base, repo.string(), assets, {}, options).pending.empty());

    writeFile(asset / "x.txt", "dirty\n");
    auto plan = planPendingJobs(base, repo.string(), assets, {}, options);
    REQUIRE((plannedIds(plan) == std::vector<std::string>{"tests-a"}));
    const auto& unkeyed = plannedJob(plan, "tests-a");
    REQUIRE(unkeyed.unkeyed && unkeyed.key.empty());
    REQUIRE(hasReason(unkeyed, "file", "app-repositories/things", "",
                      "has uncommitted changes, which no commit's keys describe"));
    REQUIRE((plan.unkeyed == std::vector<std::string>{"tests-a"}));
    REQUIRE(plan.keys.count("tests-a") == 0);
    REQUIRE((plan.dirtyRepositories == std::vector<std::string>{"app-repositories/things"}));
    // Its run carries the asset's working tree, and records no proof.
    auto request = makeRequest(1, repo.string(), base, assets, {}, options);
    REQUIRE(request.dirtyOverlays->count("things") == 1);
    REQUIRE(request.dirtyOverlays->count("") == 0);
    REQUIRE_EQ(request.queue.size(), std::size_t{1});
    REQUIRE(!request.queue.front().recordProof && !request.queue.front().allowProofReuse);
    REQUIRE(request.queue.front().dirtyRun);
    runCheckedGit(asset, {"checkout", "-q", "--", "x.txt"});

    writeFile(repo / "b.txt", "v2\n");
    fixture.commit("change b");

    // A submit that asks for its plan gets the plan of exactly what it queued.
    PlanSummary queued;
    request = makeRequest(2, repo.string(), base, {}, {}, options, &queued);
    REQUIRE((plannedIds(queued) == std::vector<std::string>{"tests-b"}));
    REQUIRE_EQ(request.queue.size(), std::size_t{1});
    REQUIRE_EQ(formatJobKey(request.queue.front().jobKey), queued.pending.front().key);
    REQUIRE_EQ(request.testCases.at("tests-b").jobKeyHex, queued.pending.front().key);
}

void testPlanKeysNamedJobsOfATreeInPlaceOfHead()
{
    PlanFixture fixture;
    const auto& repo = fixture.repo;
    writeFile(repo / "TestJobDefinitions.json", R"({
        "groups": {}, "hub_files": [], "app_job_slots": {},
        "jobs": [{"id": "tests-a", "kind": "tests", "command": "echo a"}]
    })");
    writeFile(repo / "tjm.json", R"({"a.txt": {"jobs": ["tests-a"]}})");
    writeFile(repo / "a.txt", "v1\n");
    const auto first = fixture.commit("first");
    writeFile(repo / "a.txt", "v2\n");
    const auto second = fixture.commit("second");
    SelectionOptions options;
    options.ignoreProofs = true;
    options.keyJobs = {"tests-a"};
    const auto atSecond = planPendingJobs("", repo.string(), {}, {}, options).namedKeys.at("tests-a");
    const auto treeOfFirst = withoutNewline(runLocal({"git", "-C", repo.string(), "rev-parse", first + "^{tree}"}).text);
    options.headTree = treeOfFirst;
    const auto overridden = planPendingJobs("", repo.string(), {}, {}, options).namedKeys.at("tests-a");
    runCheckedGit(repo, {"checkout", "-q", first});
    options.headTree.clear();
    const auto atFirst = planPendingJobs("", repo.string(), {}, {}, options).namedKeys.at("tests-a");
    REQUIRE(atFirst != atSecond);
    REQUIRE_EQ(overridden, atFirst);
    // A tree in place of HEAD keys named jobs only.
    SelectionOptions selecting;
    selecting.headTree = treeOfFirst;
    REQUIRE_THROWS(planPendingJobs("", repo.string(), {}, {}, selecting), std::runtime_error);
    static_cast<void>(second);
}

void testPlanSkipsAnUnreadableAssetAppOnlyWhenAsked()
{
    PlanFixture fixture;
    const auto& repo = fixture.repo;
    writeFile(repo / "TestJobDefinitions.json", R"({
        "groups": {}, "hub_files": [], "app_job_slots": {"check-app-": "tests-a"},
        "jobs": [{"id": "tests-a", "kind": "tests", "command": "echo a"}]
    })");
    writeFile(repo / "tjm.json", R"({"a.txt": {"jobs": ["tests-a"]}})");
    writeFile(repo / "a.txt", "v1\n");
    const auto base = fixture.commit("base");
    const auto asset = fixture.dir.path / "asset";
    initGitRepo(asset);
    writeFile(asset / "good" / "TestJobDefinitions.json",
              R"({"jobs": [{"id": "check-app-good", "kind": "check", "command": "true"}]})");
    writeFile(asset / "good" / "tjm.json", R"({"main.rs": {"jobs": ["check-app-good"]}})");
    writeFile(asset / "good" / "main.rs", "fn main() {}\n");
    writeFile(asset / "bad" / "TestJobDefinitions.json", "{");
    writeFile(asset / "bad" / "tjm.json", R"({"main.rs": {"jobs": ["check-app-bad"]}})");
    writeFile(asset / "bad" / "main.rs", "fn main() {}\n");
    const std::vector<AssetRepository> assets{{"things", asset.string(), commitAll(asset, "asset")}};

    // Every gate's plan refuses the tree.
    SelectionOptions options;
    options.keyJobs = {"check-app-good"};
    REQUIRE_THROWS(planPendingJobs(base, repo.string(), assets, {}, options), std::runtime_error);

    // The app builder's leaves the unreadable app out, names it, and keys the others as ever.
    options.skipUnreadableAssetApps = true;
    const auto plan = planPendingJobs(base, repo.string(), assets, {}, options);
    REQUIRE_EQ(plan.unreadableApps.size(), std::size_t{1});
    REQUIRE(plan.unreadableApps.front().rfind("app-repositories/things/bad/TestJobDefinitions.json: ", 0) == 0);
    REQUIRE(plan.namedKeys.count("check-app-good") == 1);
    REQUIRE(plan.namedKeys.count("check-app-bad") == 0);

    // A built-in app is SeedDesk's own: it is never left out.
    writeFile(repo / "apps" / "own" / "TestJobDefinitions.json", "{");
    writeFile(repo / "apps" / "own" / "tjm.json", R"({"TestJobDefinitions.json": {"jobs": []}})");
    fixture.commit("an unreadable built-in app");
    REQUIRE_THROWS(planPendingJobs(base, repo.string(), assets, {}, options), std::runtime_error);
}

void testEnvProbePassesVmCacheAndDoesNotCacheGuestUnavailable()
{
    PlanFixture fixture;
    const auto& repo = fixture.repo;
    writeFile(repo / "TestJobDefinitions.json", R"({
        "groups": {}, "hub_files": [],
        "jobs": [{"id": "vm-a", "kind": "vm", "command": "echo vm"}]
    })");
    writeFile(repo / "tjm.json", R"({"a.txt": {"jobs": ["vm-a"]}})");
    writeFile(repo / "a.txt", "v1\n");
    writeFile(repo / "scripts" / "tjm.json", R"({"sdscheduler_env_probe.py": {"jobs": []}})");
    writeFile(repo / "scripts" / "sdscheduler_env_probe.py", R"(import json, os, sys
from pathlib import Path
req = json.loads(sys.stdin.read())
vm_cache = req.get("vm_cache") or ""
pin = Path(vm_cache) / "fedora-inputs" / "recorded-updates-index.json" if vm_cache else None
if pin is None or not pin.is_file():
    vm_image = {"guest_unavailable": f"missing inputs in {vm_cache}"}
    host_conditions = {"vm-a": "guest unavailable: missing inputs"}
else:
    vm_image = "prepared-" + pin.read_text(encoding="utf-8").strip()
    host_conditions = {}
print(json.dumps({
    "guest_recipe": "fedora",
    "vm_image": vm_image,
    "job_contexts": {},
    "host_conditions": host_conditions,
}))
)");
    fixture.commit("vm probe fixture");

    const auto vmCache = fixture.dir.path / "scheduler-vm-cache";
    std::filesystem::create_directories(vmCache);
    SelectionOptions options;
    options.ignoreProofs = true;
    options.keyJobs = {"vm-a"};
    options.vmCache = vmCache.string();

    const auto missing = planPendingJobs("", repo.string(), {}, {}, options);
    REQUIRE_EQ(missing.hostConditions.at("vm-a"), std::string("guest unavailable: missing inputs"));
    const auto missingEnv = nlohmann::json::parse(missing.namedEnvironments.at("vm-a"));
    REQUIRE_EQ(missingEnv.at("vm_image").at("guest_unavailable").get<std::string>(),
               "missing inputs in " + vmCache.string());

    // Preparing planning inputs in vmCache must not hit a stale cached guest_unavailable entry.
    writeFile(vmCache / "fedora-inputs" / "recorded-updates-index.json", "pin-v1\n");
    const auto prepared = planPendingJobs("", repo.string(), {}, {}, options);
    REQUIRE(prepared.hostConditions.count("vm-a") == 0);
    const auto preparedEnv = nlohmann::json::parse(prepared.namedEnvironments.at("vm-a"));
    REQUIRE_EQ(preparedEnv.at("vm_image").get<std::string>(), std::string("prepared-pin-v1"));

    // Updating the recorded updates pin in vmCache busts the local env probe cache.
    writeFile(vmCache / "fedora-inputs" / "recorded-updates-index.json", "pin-v2-longer\n");
    const auto refreshed = planPendingJobs("", repo.string(), {}, {}, options);
    const auto refreshedEnv = nlohmann::json::parse(refreshed.namedEnvironments.at("vm-a"));
    REQUIRE_EQ(refreshedEnv.at("vm_image").get<std::string>(), std::string("prepared-pin-v2-longer"));
    REQUIRE(prepared.namedKeys.at("vm-a") != refreshed.namedKeys.at("vm-a"));
}

void testEnvProbeSandboxCommandContract()
{
    const auto findPair = [](const std::vector<std::string>& args, std::string_view flag,
                             std::string_view value) -> std::optional<std::size_t> {
        for (std::size_t i = 0; i + 1 < args.size(); ++i) {
            if (args[i] == flag && args[i + 1] == value) {
                return i;
            }
        }
        return std::nullopt;
    };
    const auto findTriple = [](const std::vector<std::string>& args, std::string_view flag, std::string_view first,
                               std::string_view second) -> std::optional<std::size_t> {
        for (std::size_t i = 0; i + 2 < args.size(); ++i) {
            if (args[i] == flag && args[i + 1] == first && args[i + 2] == second) {
                return i;
            }
        }
        return std::nullopt;
    };

    EnvProbeSandboxSpec spec;
    spec.worktree = HeldPlace{"/home/tester/worktrees/chat-1/SeedDesk", 41, 1001};
    spec.commonGitDir = "/home/tester/projects/SeedDesk/.git";
    spec.assetCheckouts = {HeldPlace{"/home/tester/.local/share/seeddesk/app-repositories/demo", 42, 2002}};
    spec.assetCommonGitDirs = {"/home/tester/.local/share/seeddesk/app-repositories/demo/.git"};
    spec.maskedSeeddeskDirs = {"/home/tester/projects/SeedDesk/.git/seeddesk"};
    spec.vmCache = "/home/tester/projects/SeedDesk/.git/seeddesk/vm-cache";
    spec.devices = jobSandboxDevices();
    spec.cgroupBinds = {"/sys/fs/cgroup/system.slice/seeddesk-background-work.service"};
    spec.workerCgroupEnv = "/sys/fs/cgroup/system.slice/seeddesk-background-work.service";

    const auto cmd = envProbeSandboxCommand(spec);
    REQUIRE(!cmd.empty());
    REQUIRE_EQ(afterUserNamespacePrefix(cmd).front(), std::string("/usr/bin/bwrap"));
    for (const char* flag : {"--unshare-user", "--unshare-ipc", "--unshare-pid", "--unshare-uts", "--unshare-net",
                             "--die-with-parent", "--new-session", "--clearenv"}) {
        REQUIRE(std::find(cmd.begin(), cmd.end(), std::string(flag)) != cmd.end());
    }
    const auto clearenv = std::find(cmd.begin(), cmd.end(), std::string("--clearenv"));
    REQUIRE(clearenv != cmd.end());
    const auto keptRoot = keptHostFoldersRoot();
    REQUIRE(std::distance(clearenv + 1, cmd.end()) >= static_cast<std::ptrdiff_t>(keptRoot.size()));
    REQUIRE(std::equal(keptRoot.begin(), keptRoot.end(), clearenv + 1));
    for (const char* kept : {"/sys", "/var/lib/dpkg/status", "/var/lib/pacman/local", "/var/lib/pacman/sync",
                             "/var/lib/rpm"}) {
        REQUIRE(findTriple(keptRoot, "--ro-bind-try", kept, kept).has_value());
    }
    REQUIRE(!findTriple(cmd, "--ro-bind", "/", "/").has_value());
    REQUIRE(findPair(cmd, "--dev", "/dev").has_value());
    REQUIRE(findPair(cmd, "--proc", "/proc").has_value());
    for (const auto& device : jobSandboxDevices()) {
        REQUIRE(findTriple(cmd, "--dev-bind-try", device, device).has_value());
    }
    REQUIRE(!findPair(cmd, "--tmpfs", "/home").has_value());
    REQUIRE(!findPair(cmd, "--tmpfs", "/root").has_value());
    REQUIRE(!findPair(cmd, "--tmpfs", "/run/user").has_value());
    const auto runMask = findPair(cmd, "--tmpfs", "/run");
    REQUIRE(runMask.has_value());
    REQUIRE(findPair(cmd, "--tmpfs", "/tmp").has_value());
    REQUIRE(findPair(cmd, "--tmpfs", "/var/tmp").has_value());

    const auto wtBind = findTriple(cmd, "--ro-bind", spec.worktree.path, spec.worktree.path);
    const auto gitBind = findTriple(cmd, "--ro-bind", spec.commonGitDir, spec.commonGitDir);
    const auto assetBind = findTriple(cmd, "--ro-bind", spec.assetCheckouts[0].path, spec.assetCheckouts[0].path);
    const auto assetGitBind = findTriple(cmd, "--ro-bind", spec.assetCommonGitDirs[0], spec.assetCommonGitDirs[0]);
    const auto seeddeskMask = findPair(cmd, "--tmpfs", spec.maskedSeeddeskDirs[0]);
    const auto vmCacheBind = findTriple(cmd, "--ro-bind-try", spec.vmCache, spec.vmCache);
    REQUIRE(wtBind.has_value() && *wtBind > *runMask);
    REQUIRE(gitBind.has_value() && *gitBind > *runMask);
    REQUIRE(assetBind.has_value() && *assetBind > *runMask);
    REQUIRE(assetGitBind.has_value() && *assetGitBind > *runMask);
    REQUIRE(seeddeskMask.has_value() && *seeddeskMask > *gitBind);
    REQUIRE(vmCacheBind.has_value() && *vmCacheBind > *seeddeskMask);

    // Nothing else under .git/seeddesk is bound into the sandbox besides the VM cache.
    const std::string seeddeskPrefix = spec.maskedSeeddeskDirs[0] + "/";
    for (std::size_t i = 0; i + 2 < cmd.size(); ++i) {
        if ((cmd[i] == "--ro-bind" || cmd[i] == "--ro-bind-try" || cmd[i] == "--bind" || cmd[i] == "--bind-try") &&
            cmd[i + 1].rfind(seeddeskPrefix, 0) == 0) {
            REQUIRE_EQ(cmd[i + 1], spec.vmCache);
        }
    }

    const auto cgroupBind = findTriple(cmd, "--bind", spec.cgroupBinds[0], spec.cgroupBinds[0]);
    const auto remountRo = findPair(cmd, "--remount-ro", "/");
    const auto firstSetenv = std::find(cmd.begin(), cmd.end(), std::string("--setenv"));
    REQUIRE(cgroupBind.has_value() && remountRo.has_value() && firstSetenv != cmd.end());
    const auto firstSetenvIdx = static_cast<std::size_t>(std::distance(cmd.begin(), firstSetenv));
    REQUIRE(*cgroupBind < *remountRo && *remountRo < firstSetenvIdx);
    REQUIRE(findTriple(cmd, "--setenv", "PATH", "/usr/local/bin:/usr/bin:/bin").has_value());
    REQUIRE(findTriple(cmd, "--setenv", "LC_ALL", "C.UTF-8").has_value());
    REQUIRE(findTriple(cmd, "--setenv", "SEEDDESK_JOB_SANDBOX_DEVICES", jobSandboxDevicesText()).has_value());
    REQUIRE(findTriple(cmd, "--setenv", "SEEDDESK_TEST_WORKER_CGROUP", *spec.workerCgroupEnv).has_value());

    const auto chdirPos = findPair(cmd, "--chdir", spec.worktree.path);
    REQUIRE(chdirPos.has_value());
    std::vector<std::string> expectedTail{"--"};
    const auto checked = heldPlacesCheckCommand(
        {spec.worktree, spec.assetCheckouts[0]},
        {"/usr/bin/python3", "-I", "-B", "scripts/sdscheduler_env_probe.py"});
    expectedTail.insert(expectedTail.end(), checked.begin(), checked.end());
    REQUIRE(cmd.size() >= expectedTail.size());
    REQUIRE((std::vector<std::string>(cmd.end() - static_cast<std::ptrdiff_t>(expectedTail.size()), cmd.end()) ==
             expectedTail));

    // A custom probe command is still preceded by the held-places check.
    {
        EnvProbeSandboxSpec custom = spec;
        custom.probeCommand = {"/usr/bin/true"};
        const auto customCmd = envProbeSandboxCommand(custom);
        std::vector<std::string> customTail{"--"};
        const auto customChecked = heldPlacesCheckCommand({custom.worktree, custom.assetCheckouts[0]},
                                                          custom.probeCommand);
        customTail.insert(customTail.end(), customChecked.begin(), customChecked.end());
        REQUIRE(customCmd.size() >= customTail.size());
        REQUIRE((std::vector<std::string>(customCmd.end() - static_cast<std::ptrdiff_t>(customTail.size()),
                                          customCmd.end()) == customTail));
    }

    // Canonical layout with checkout outside /home keeps /run < worktree < .git < .git/seeddesk < vm-cache.
    EnvProbeSandboxSpec canonical;
    canonical.worktree = HeldPlace{"/var/home/tester/SeedDesk", 43, 3003};
    canonical.commonGitDir = "/var/home/tester/SeedDesk/.git";
    canonical.maskedSeeddeskDirs = {"/var/home/tester/SeedDesk/.git/seeddesk"};
    canonical.vmCache = "/var/home/tester/SeedDesk/.git/seeddesk/vm-cache";
    canonical.devices = jobSandboxDevices();
    const auto canonicalCmd = envProbeSandboxCommand(canonical);
    const auto cRun = findPair(canonicalCmd, "--tmpfs", "/run");
    const auto cWt = findTriple(canonicalCmd, "--ro-bind", canonical.worktree.path, canonical.worktree.path);
    const auto cGit = findTriple(canonicalCmd, "--ro-bind", canonical.commonGitDir, canonical.commonGitDir);
    const auto cSd = findPair(canonicalCmd, "--tmpfs", canonical.maskedSeeddeskDirs[0]);
    const auto cVm = findTriple(canonicalCmd, "--ro-bind-try", canonical.vmCache, canonical.vmCache);
    REQUIRE(cRun.has_value() && cWt.has_value() && cGit.has_value() && cSd.has_value() && cVm.has_value());
    REQUIRE(*cRun < *cWt && *cWt < *cGit && *cGit < *cSd && *cSd < *cVm);
    REQUIRE(!findPair(canonicalCmd, "--setenv", "SEEDDESK_TEST_WORKER_CGROUP").has_value());

    // Explicit read-only overrides (such as staged Git object directories) mount after their ancestor
    // gitdir bind, and unsafe override destinations are refused.
    EnvProbeSandboxSpec withOverride = spec;
    const std::string stagedObjs = "/tmp/sds-probe-objects-demo/repo-0/objects";
    const std::string assetObjs = spec.assetCommonGitDirs[0] + "/objects";
    withOverride.roBindOverrides.emplace_back(stagedObjs, assetObjs);
    const auto overrideCmd = envProbeSandboxCommand(withOverride);
    const auto oAssetGit = findTriple(overrideCmd, "--ro-bind", spec.assetCommonGitDirs[0], spec.assetCommonGitDirs[0]);
    const auto oStagedObjs = findTriple(overrideCmd, "--ro-bind", stagedObjs, assetObjs);
    REQUIRE(oAssetGit.has_value() && oStagedObjs.has_value());
    REQUIRE(*oStagedObjs > *oAssetGit);

    for (const std::string& badDest : {
             std::string("/"),
             std::string("/etc"),
             std::string("/etc/passwd"),
             std::string("/usr/bin"),
             std::string("/home"),
             std::string("/tmp"),
             std::string("/home/tester"),
             spec.worktree.path,
             spec.commonGitDir,
             spec.maskedSeeddeskDirs[0],
             spec.maskedSeeddeskDirs[0] + "/secrets",
             spec.vmCache,
             spec.vmCache + "/nested",
         }) {
        EnvProbeSandboxSpec bad = spec;
        bad.roBindOverrides.emplace_back(stagedObjs, badDest);
        REQUIRE_THROWS(static_cast<void>(envProbeSandboxCommand(bad)), std::runtime_error);
    }
    {
        EnvProbeSandboxSpec conflict = spec;
        conflict.roBindOverrides.emplace_back("/tmp/sds-probe-objects-a/objects", assetObjs);
        conflict.roBindOverrides.emplace_back("/tmp/sds-probe-objects-b/objects", assetObjs);
        REQUIRE_THROWS(static_cast<void>(envProbeSandboxCommand(conflict)), std::runtime_error);
    }
}

void testEnvProbeSandboxFailureFailsPlanningWithoutPlainFallback()
{
    PlanFixture fixture;
    const auto& repo = fixture.repo;
    const auto sentinel = fixture.dir.path / "probe-ran-unsandboxed";
    writeFile(repo / "TestJobDefinitions.json", R"({
        "groups": {}, "hub_files": [],
        "jobs": [{"id": "vm-a", "kind": "vm", "command": "echo vm"}]
    })");
    writeFile(repo / "tjm.json", R"({"a.txt": {"jobs": ["vm-a"]}})");
    writeFile(repo / "a.txt", "v1\n");
    writeFile(repo / "scripts" / "tjm.json", R"({"sdscheduler_env_probe.py": {"jobs": []}})");
    writeFile(repo / "scripts" / "sdscheduler_env_probe.py",
              "import json, pathlib, sys\n"
              "sys.stdin.read()\n"
              "pathlib.Path(" + nlohmann::json(sentinel.string()).dump() + ").write_text('RAN', encoding='utf-8')\n"
              "print(json.dumps({'vm_image': 'plain', 'job_contexts': {}, 'host_conditions': {}}))\n");
    fixture.commit("probe sandbox failure fixture");

    SelectionOptions options;
    options.ignoreProofs = true;
    options.keyJobs = {"vm-a"};

    // 1. Missing sandbox binary fails planning with the cause and never executes the probe plain.
    {
        const auto missingBwrap = fixture.dir.path / "no-such-bwrap";
        ScopedEnvProbeSandboxBinaryForTest override(missingBwrap.string());
        std::string message;
        try {
            static_cast<void>(planPendingJobs("", repo.string(), {}, {}, options));
        } catch (const std::runtime_error& error) {
            message = error.what();
        }
        REQUIRE(!message.empty());
        REQUIRE(message.find("planning probe sandbox") != std::string::npos);
        REQUIRE(message.find(missingBwrap.string()) != std::string::npos);
        REQUIRE(!std::filesystem::exists(sentinel));
    }

    // 2. A sandbox binary that fails to start fails planning with its diagnostic and never runs the probe plain.
    {
        const auto failingBwrap = fixture.dir.path / "failing-bwrap.sh";
        writeFile(failingBwrap, "#!/bin/sh\necho 'bwrap: user namespaces disabled by policy' >&2\nexit 1\n");
        REQUIRE_EQ(chmod(failingBwrap.c_str(), 0755), 0);
        ScopedEnvProbeSandboxBinaryForTest override(failingBwrap.string());
        std::string message;
        try {
            static_cast<void>(planPendingJobs("", repo.string(), {}, {}, options));
        } catch (const std::runtime_error& error) {
            message = error.what();
        }
        REQUIRE(!message.empty());
        REQUIRE(message.find("user namespaces disabled by policy") != std::string::npos);
        REQUIRE(!std::filesystem::exists(sentinel));
    }
}

void testEnvProbeRunsConfinedInBubblewrap()
{
    if (!nestedSandboxAllowed()) {
        std::cout << "planning probe bubblewrap confinement: nested sandboxes are not allowed here; not run\n";
        return;
    }
    PlanFixture fixture;
    const auto& mainRepo = fixture.repo;
    const auto seeddeskDir = mainRepo / ".git" / "seeddesk";
    const auto secretFile = seeddeskDir / "mutator-secret.txt";
    const auto vmCacheDir = seeddeskDir / "vm-cache";
    const auto vmCacheMarker = vmCacheDir / "marker.txt";
    writeFile(secretFile, "HIDDEN-SECRET\n");
    writeFile(vmCacheMarker, "CACHE-VISIBLE\n");

    const auto assetRepo = fixture.dir.path / "asset-repo";
    initGitRepo(assetRepo);
    writeFile(assetRepo / "demo" / "TestJobDefinitions.json",
              R"({"jobs": [{"id": "check-app-demo", "kind": "check", "command": "true"}]})");
    writeFile(assetRepo / "demo" / "tjm.json", R"({"main.txt": {"jobs": ["check-app-demo"]}})");
    writeFile(assetRepo / "demo" / "main.txt", "ASSET-VISIBLE\n");
    commitAll(assetRepo, "asset");

    const auto fakeCgroup = fixture.dir.path / "fake-cgroup";
    writeFile(fakeCgroup / "cgroup.procs", "");
    writeFile(fakeCgroup / "cgroup.subtree_control", "memory\n");
    writeFile(fakeCgroup / "cgroup.kill", "");

    const auto linkedWt = fixture.dir.path / "linked-wt";
    writeFile(mainRepo / "TestJobDefinitions.json", R"({
        "groups": {}, "hub_files": [], "app_job_slots": {"check-app-": "vm-a"},
        "jobs": [{"id": "vm-a", "kind": "vm", "command": "echo vm"}]
    })");
    writeFile(mainRepo / "tjm.json", R"({"a.txt": {"jobs": ["vm-a"]}})");
    writeFile(mainRepo / "a.txt", "v1\n");
    writeFile(mainRepo / "scripts" / "tjm.json", R"({"sdscheduler_env_probe.py": {"jobs": []}})");
    writeFile(mainRepo / "scripts" / "sdscheduler_env_probe.py",
              "import json, os, sys\n"
              "from pathlib import Path\n"
              "req = json.loads(sys.stdin.read())\n"
              "root = Path(req['root'])\n"
              "write_blocked = False\n"
              "try:\n"
              "    (root / 'should-fail.txt').write_text('x', encoding='utf-8')\n"
              "except OSError:\n"
              "    write_blocked = True\n"
              "cg = Path(os.environ.get('SEEDDESK_TEST_WORKER_CGROUP', ''))\n"
              "report = {\n"
              "    'cwd': os.getcwd(),\n"
              "    'path': os.environ.get('PATH'),\n"
              "    'lc_all': os.environ.get('LC_ALL'),\n"
              "    'devices': os.environ.get('SEEDDESK_JOB_SANDBOX_DEVICES'),\n"
              "    'cgroup_env': os.environ.get('SEEDDESK_TEST_WORKER_CGROUP'),\n"
              "    'home_cleared': 'HOME' not in os.environ,\n"
              "    'root_entries': sorted(os.listdir('/')),\n"
              "    'var_entries': sorted(os.listdir('/var')),\n"
              "    'run_entries': sorted(os.listdir('/run')),\n"
              "    'worktree_ro': write_blocked,\n"
              "    'common_git_readable': Path(" + nlohmann::json((mainRepo / ".git" / "HEAD").string()).dump() + ").is_file(),\n"
              "    'asset_readable': Path(" + nlohmann::json((assetRepo / "demo" / "main.txt").string()).dump() + ").read_text(encoding='utf-8').strip(),\n"
              "    'vm_cache_readable': Path(" + nlohmann::json(vmCacheMarker.string()).dump() + ").read_text(encoding='utf-8').strip(),\n"
              "    'seeddesk_secret_hidden': not Path(" + nlohmann::json(secretFile.string()).dump() + ").exists(),\n"
              "    'cgroup_writable': os.access(cg, os.W_OK | os.X_OK) and os.access(cg / 'cgroup.procs', os.W_OK),\n"
              "}\n"
              "print(json.dumps({'vm_image': json.dumps(report, sort_keys=True), 'job_contexts': {}, 'host_conditions': {}}))\n");
    fixture.commit("live sandbox confinement fixture");
    runCheckedGit(mainRepo, {"worktree", "add", "--detach", linkedWt.string(), "HEAD"});

    ScopedEnv cgroupEnv("SEEDDESK_TEST_WORKER_CGROUP", fakeCgroup.string());
    SelectionOptions options;
    options.ignoreProofs = true;
    options.keyJobs = {"vm-a"};
    options.vmCache = vmCacheDir.string();
    const std::vector<AssetRepository> assets{{"demo", assetRepo.string(), gitHead(assetRepo)}};

    const auto plan = planPendingJobs("", linkedWt.string(), assets, {}, options);
    const auto envDoc = nlohmann::json::parse(plan.namedEnvironments.at("vm-a"));
    const auto report = nlohmann::json::parse(envDoc.at("vm_image").get<std::string>());
    REQUIRE_EQ(report.at("cwd").get<std::string>(), std::filesystem::canonical(linkedWt).string());
    REQUIRE_EQ(report.at("path").get<std::string>(), std::string("/usr/local/bin:/usr/bin:/bin"));
    REQUIRE_EQ(report.at("lc_all").get<std::string>(), std::string("C.UTF-8"));
    REQUIRE_EQ(report.at("devices").get<std::string>(), jobSandboxDevicesText());
    REQUIRE_EQ(report.at("cgroup_env").get<std::string>(), fakeCgroup.string());
    REQUIRE(report.at("home_cleared").get<bool>());
    REQUIRE(report.at("run_entries").get<std::vector<std::string>>().empty());
    std::set<std::string> allowedRoot{
        "bin", "dev", "etc", "lib", "lib32", "lib64", "libx32", "proc", "run", "sbin", "sys", "tmp", "usr", "var",
    };
    std::set<std::string> allowedVar{"cache", "lib", "tmp"};
    const auto fixtureCanonical = std::filesystem::canonical(fixture.dir.path);
    {
        auto it = fixtureCanonical.begin();
        if (it != fixtureCanonical.end() && *it == "/") {
            ++it;
        }
        if (it != fixtureCanonical.end()) {
            const auto first = it->string();
            allowedRoot.insert(first);
            ++it;
            if (first == "var" && it != fixtureCanonical.end()) {
                allowedVar.insert(it->string());
            }
        }
    }
    const auto rootEntries = report.at("root_entries").get<std::vector<std::string>>();
    for (const auto& entry : rootEntries) {
        if (allowedRoot.count(entry) == 0) {
            throw TestFailure("planning probe saw unexpected entry in /: " + entry);
        }
    }
    const auto varEntries = report.at("var_entries").get<std::vector<std::string>>();
    for (const auto& entry : varEntries) {
        if (allowedVar.count(entry) == 0) {
            throw TestFailure("planning probe saw unexpected entry in /var: " + entry);
        }
    }
    REQUIRE(report.at("worktree_ro").get<bool>());
    REQUIRE(report.at("common_git_readable").get<bool>());
    REQUIRE_EQ(report.at("asset_readable").get<std::string>(), std::string("ASSET-VISIBLE"));
    REQUIRE_EQ(report.at("vm_cache_readable").get<std::string>(), std::string("CACHE-VISIBLE"));
    REQUIRE(report.at("seeddesk_secret_hidden").get<bool>());
    REQUIRE(report.at("cgroup_writable").get<bool>());
}

void testEnvProbeRefusesAFolderChangedAfterItWasChecked()
{
    if (!nestedSandboxAllowed()) {
        std::cout << "planning probe folder swap refusal: nested sandboxes are not allowed here; not run\n";
        return;
    }
    const auto quoteSh = [](const std::string& raw) {
        std::string quoted = "'";
        for (char c : raw) {
            if (c == '\'') {
                quoted += "'\\''";
            } else {
                quoted.push_back(c);
            }
        }
        quoted.push_back('\'');
        return quoted;
    };
    const auto writeSwapWrapper = [&](const std::filesystem::path& wrapper, const std::filesystem::path& target,
                                      const std::filesystem::path& backup, const std::filesystem::path& replacement) {
        writeFile(wrapper,
                  "#!/bin/sh\nset -eu\n"
                  "mv -- " + quoteSh(target.string()) + " " + quoteSh(backup.string()) + "\n"
                  "mv -- " + quoteSh(replacement.string()) + " " + quoteSh(target.string()) + "\n"
                  "exec /usr/bin/bwrap \"$@\"\n");
        REQUIRE_EQ(chmod(wrapper.c_str(), 0755), 0);
    };

    // 1. Swapping an asset checkout after PlannedTree checked it and before bubblewrap starts.
    {
        PlanFixture fixture("probe-swap-asset");
        const auto& mainRepo = fixture.repo;
        writeFile(mainRepo / "TestJobDefinitions.json", R"({
            "groups": {}, "hub_files": [], "app_job_slots": {"check-app-": "vm-a"},
            "jobs": [{"id": "vm-a", "kind": "vm", "command": "echo vm"}]
        })");
        writeFile(mainRepo / "tjm.json", R"({"a.txt": {"jobs": ["vm-a"]}})");
        writeFile(mainRepo / "a.txt", "v1\n");
        writeFile(mainRepo / "scripts" / "tjm.json", R"({"sdscheduler_env_probe.py": {"jobs": []}})");
        writeFile(mainRepo / "scripts" / "sdscheduler_env_probe.py",
                  "import json, sys\n"
                  "sys.stdin.read()\n"
                  "print(json.dumps({'vm_image': 'orig', 'job_contexts': {}, 'host_conditions': {}}))\n");
        fixture.commit("swap asset main");

        const auto assetRepo = fixture.dir.path / "asset-repo";
        initGitRepo(assetRepo);
        writeFile(assetRepo / "demo" / "TestJobDefinitions.json",
                  R"({"jobs": [{"id": "check-app-demo", "kind": "check", "command": "true"}]})");
        writeFile(assetRepo / "demo" / "tjm.json", R"({"main.txt": {"jobs": ["check-app-demo"]}})");
        writeFile(assetRepo / "demo" / "main.txt", "v1\n");
        const auto assetHead = commitAll(assetRepo, "asset");

        const auto otherAsset = fixture.dir.path / "other-asset";
        std::filesystem::create_directories(otherAsset / ".git");
        const auto swapWrapper = fixture.dir.path / "swap-asset-bwrap.sh";
        writeSwapWrapper(swapWrapper, std::filesystem::canonical(assetRepo), fixture.dir.path / "asset-backup",
                         otherAsset);

        ScopedEnvProbeSandboxBinaryForTest override(swapWrapper.string());
        SelectionOptions options;
        options.ignoreProofs = true;
        options.keyJobs = {"vm-a"};
        const std::vector<AssetRepository> assets{{"demo", assetRepo.string(), assetHead}};
        std::string message;
        try {
            static_cast<void>(planPendingJobs("", mainRepo.string(), assets, {}, options));
        } catch (const std::runtime_error& error) {
            message = error.what();
        }
        if (message.find("was changed before it could start") == std::string::npos) {
            throw TestFailure("asset checkout swap did not trigger held-places refusal: " + message);
        }
    }

    // 2. Swapping the worktree itself for another folder that holds .git and a valid probe script.
    {
        PlanFixture fixture("probe-swap-worktree");
        const auto& mainRepo = fixture.repo;
        writeFile(mainRepo / "TestJobDefinitions.json", R"({
            "groups": {}, "hub_files": [],
            "jobs": [{"id": "vm-a", "kind": "vm", "command": "echo vm"}]
        })");
        writeFile(mainRepo / "tjm.json", R"({"a.txt": {"jobs": ["vm-a"]}})");
        writeFile(mainRepo / "a.txt", "v1\n");
        writeFile(mainRepo / "scripts" / "tjm.json", R"({"sdscheduler_env_probe.py": {"jobs": []}})");
        writeFile(mainRepo / "scripts" / "sdscheduler_env_probe.py",
                  "import json, sys\n"
                  "sys.stdin.read()\n"
                  "print(json.dumps({'vm_image': 'orig', 'job_contexts': {}, 'host_conditions': {}}))\n");
        fixture.commit("swap worktree main");

        const auto otherMain = fixture.dir.path / "other-main";
        std::filesystem::create_directories(otherMain / ".git");
        writeFile(otherMain / "scripts" / "sdscheduler_env_probe.py",
                  "import json, sys\n"
                  "sys.stdin.read()\n"
                  "print(json.dumps({'vm_image': 'swapped', 'job_contexts': {}, 'host_conditions': {}}))\n");
        const auto swapWrapper = fixture.dir.path / "swap-worktree-bwrap.sh";
        writeSwapWrapper(swapWrapper, std::filesystem::canonical(mainRepo), fixture.dir.path / "main-backup",
                         otherMain);

        ScopedEnvProbeSandboxBinaryForTest override(swapWrapper.string());
        SelectionOptions options;
        options.ignoreProofs = true;
        options.keyJobs = {"vm-a"};
        std::string message;
        try {
            static_cast<void>(planPendingJobs("", mainRepo.string(), {}, {}, options));
        } catch (const std::runtime_error& error) {
            message = error.what();
        }
        if (message.find("was changed before it could start") == std::string::npos) {
            throw TestFailure("worktree swap did not trigger held-places refusal: " + message);
        }
    }
}

void testEnvProbeStagesImmutableObjectsForAlternatesAndConfinesHostPaths()
{
    PlanFixture fixture;
    const auto& mainRepo = fixture.repo;

    // Multi-hop asset repository chain: a clone (midAsset, --shared) of upstreamAsset, read at a pinned commit.
    const auto upstreamAsset = fixture.dir.path / "upstream-asset";
    initGitRepo(upstreamAsset);
    writeFile(upstreamAsset / "demo" / "TestJobDefinitions.json",
              R"({"jobs": [{"id": "check-app-demo", "kind": "check", "command": "true"}]})");
    writeFile(upstreamAsset / "demo" / "tjm.json", R"({"main.txt": {"jobs": ["check-app-demo"]}})");
    writeFile(upstreamAsset / "demo" / "main.txt", "ASSET-V1\n");
    const auto assetBase = commitAll(upstreamAsset, "asset v1");

    writeFile(upstreamAsset / "demo" / "main.txt", "ASSET-V2\n");
    const auto assetHead = commitAll(upstreamAsset, "asset v2");
    const auto assetHeadTreeOut = runLocal({"git", "-C", upstreamAsset.string(), "rev-parse", "HEAD^{tree}"});
    REQUIRE_EQ(assetHeadTreeOut.status, 0);
    const auto assetHeadTree = withoutNewline(assetHeadTreeOut.text);

    const auto midAsset = fixture.dir.path / "mid-asset";
    runCheckedGit(fixture.dir.path, {"clone", "-q", "--shared", upstreamAsset.string(), midAsset.string()});
    trustGitDirectoryForTests(midAsset / ".git");

    const auto hostileSecretDir = fixture.dir.path / "hostile-secret-dir";
    const auto hostileSecretFile = hostileSecretDir / "secret.txt";
    writeFile(hostileSecretFile, "TOP-SECRET\n");
    const auto externalParent = fixture.dir.path / "external-objects-holder";
    const auto externalSiblingSecret = externalParent / "sibling-secret.txt";
    writeFile(externalSiblingSecret, "SIBLING-SECRET\n");

    writeFile(mainRepo / ".gitignore", "target/\n");
    writeFile(mainRepo / "TestJobDefinitions.json", R"({
        "groups": {}, "hub_files": [], "app_job_slots": {"check-app-": "vm-a"},
        "jobs": [
            {"id": "vm-a", "kind": "vm", "command": "echo vm"},
            {"id": "test-flag", "kind": "tests", "command": "true"}
        ]
    })");
    writeFile(mainRepo / "tjm.json", R"({
        ".gitignore": {"jobs": []},
        "a.txt": {"jobs": ["vm-a"]},
        "flagged.py": {"jobs": ["test-flag"], "flake": true}
    })");
    writeFile(mainRepo / "a.txt", "main-v1\n");
    writeFile(mainRepo / "flagged.py", "x = 1\n");
    writeFile(mainRepo / "scripts" / "tjm.json", R"({"sdscheduler_env_probe.py": {"jobs": []}})");
    writeFile(mainRepo / "scripts" / "sdscheduler_env_probe.py",
              "import json, os, subprocess, sys\n"
              "from pathlib import Path\n"
              "req = json.loads(sys.stdin.read())\n"
              "def read_commit_file(checkout, rev, rel):\n"
              "    ls = subprocess.run(['git', '-C', checkout, 'ls-tree', '-r', '-z', '--full-tree', rev],\n"
              "                        capture_output=True, check=False)\n"
              "    if ls.returncode != 0:\n"
              "        sys.stderr.write(ls.stderr.decode('utf-8', 'replace'))\n"
              "        raise SystemExit(1)\n"
              "    oid = None\n"
              "    for rec in ls.stdout.split(b'\\0'):\n"
              "        if not rec:\n"
              "            continue\n"
              "        meta, _, path = rec.partition(b'\\t')\n"
              "        if path.decode('utf-8') == rel:\n"
              "            oid = meta.split()[2].decode('ascii')\n"
              "            break\n"
              "    if oid is None:\n"
              "        sys.stderr.write(f'missing {rel}\\n')\n"
              "        raise SystemExit(1)\n"
              "    cat = subprocess.run(['git', '-C', checkout, 'cat-file', '--batch'],\n"
              "                         input=(oid + '\\n').encode('ascii'), capture_output=True, check=False)\n"
              "    if cat.returncode != 0:\n"
              "        sys.stderr.write(cat.stderr.decode('utf-8', 'replace'))\n"
              "        raise SystemExit(1)\n"
              "    _, body = cat.stdout.split(b'\\n', 1)\n"
              "    return body.decode('utf-8').strip()\n"
              "main_val = read_commit_file(req['root'], req['commit'], 'a.txt')\n"
              "assets_out = {}\n"
              "for entry in req['assets']:\n"
              "    co = entry['checkout']\n"
              "    val = read_commit_file(co, entry['commit'], 'demo/main.txt')\n"
              "    alt_path = Path(co) / '.git' / 'objects' / 'info' / 'alternates'\n"
              "    ro_blocked = False\n"
              "    try:\n"
              "        (Path(co) / '.git' / 'objects' / 'probe-write').write_text('x', encoding='utf-8')\n"
              "    except OSError:\n"
              "        ro_blocked = True\n"
              "    assets_out[entry['name']] = {\n"
              "        'value': val,\n"
              "        'alternates_absent': not os.path.lexists(alt_path),\n"
              "        'objects_ro': ro_blocked,\n"
              "    }\n"
              "main_alt = Path(req['root']) / '.git' / 'objects' / 'info' / 'alternates'\n"
              "report = {\n"
              "    'main_val': main_val,\n"
              "    'main_alternates_absent': not os.path.lexists(main_alt),\n"
              "    'assets': assets_out,\n"
              "    'upstream_hidden': not Path(" + nlohmann::json(upstreamAsset.string()).dump() + ").exists(),\n"
              "    'hostile_hidden': not Path(" + nlohmann::json(hostileSecretFile.string()).dump() + ").exists(),\n"
              "    'sibling_secret_hidden': not Path(" + nlohmann::json(externalSiblingSecret.string()).dump() + ").exists(),\n"
              "}\n"
              "print(json.dumps({'vm_image': json.dumps(report, sort_keys=True), 'job_contexts': {}, 'host_conditions': {}}))\n");
    const auto mainBase = fixture.commit("main base");
    writeFile(mainRepo / "a.txt", "main-v2\n");
    writeFile(mainRepo / "flagged.py", "x = 2\n");
    const auto mainHead = fixture.commit("main head");
    const auto mainHeadTreeOut = runLocal({"git", "-C", mainRepo.string(), "rev-parse", "HEAD^{tree}"});
    REQUIRE_EQ(mainHeadTreeOut.status, 0);
    const auto mainHeadTree = withoutNewline(mainHeadTreeOut.text);

    const auto sharedMain = fixture.dir.path / "shared-main";
    runCheckedGit(fixture.dir.path, {"clone", "-q", "--shared", mainRepo.string(), sharedMain.string()});
    trustGitDirectoryForTests(sharedMain / ".git");
    REQUIRE(std::filesystem::exists(sharedMain / ".git" / "objects" / "info" / "alternates"));

    // A gate's pinned repository reaches SDScheduler as its clone and the pinned commit. The clone's
    // `info/alternates` also names a hostile extra path, to prove host alternates are never bind-mounted.
    writeFile(midAsset / ".git" / "objects" / "info" / "alternates",
              (upstreamAsset / ".git" / "objects").string() + "\n" + hostileSecretDir.string() + "\n");
    const std::vector<AssetRepository> pinnedAssets{{"demo", midAsset.string(), assetBase, assetHead}};

    // 1. Always-run check (even without nested bwrap): inspect the exact sandbox command and staged
    //    object stores built by `runCachedEnvProbe`, and verify staging cleanup after planning returns.
    {
        const auto inspectBwrap = fixture.dir.path / "inspect-bwrap.sh";
        const auto recordedArgs = fixture.dir.path / "recorded-args.txt";
        const auto recordedStaged = fixture.dir.path / "recorded-staged.txt";
        writeFile(inspectBwrap,
                  "#!/usr/bin/python3\n"
                  "import json, os, pathlib, sys\n"
                  "sys.stdin.read()\n"
                  "args = sys.argv[1:]\n"
                  "pathlib.Path(" + nlohmann::json(recordedArgs.string()).dump() + ").write_text(json.dumps(args), encoding='utf-8')\n"
                  "staged = []\n"
                  "for i in range(len(args) - 2):\n"
                  "    if args[i] == '--ro-bind' and args[i + 1] != args[i + 2]:\n"
                  "        src, dst = args[i + 1], args[i + 2]\n"
                  "        if dst.endswith('/.git/objects'):\n"
                  "            packs = list((pathlib.Path(src) / 'pack').glob('*.pack'))\n"
                  "            staged.append({\n"
                  "                'src': src, 'dst': dst,\n"
                  "                'alternates_exists': os.path.lexists(pathlib.Path(src) / 'info' / 'alternates'),\n"
                  "                'has_pack': bool(packs),\n"
                  "            })\n"
                  "pathlib.Path(" + nlohmann::json(recordedStaged.string()).dump() + ").write_text(json.dumps(staged), encoding='utf-8')\n"
                  "print(json.dumps({'vm_image': 'inspected', 'job_contexts': {}, 'host_conditions': {}}))\n");
        REQUIRE_EQ(chmod(inspectBwrap.c_str(), 0755), 0);
        ScopedEnvProbeSandboxBinaryForTest override(inspectBwrap.string());

        SelectionOptions options;
        options.ignoreProofs = true;
        options.keyJobs = {"vm-a"};
        static_cast<void>(planPendingJobs(mainBase, sharedMain.string(), pinnedAssets, {}, options));

        const auto args = nlohmann::json::parse(readFile(recordedArgs)).get<std::vector<std::string>>();
        const auto staged = nlohmann::json::parse(readFile(recordedStaged));
        REQUIRE_EQ(staged.size(), std::size_t{2});
        const std::string canonicalSharedObjs =
            (std::filesystem::canonical(sharedMain) / ".git" / "objects").string();
        const std::string canonicalPinnedObjs =
            (std::filesystem::canonical(midAsset) / ".git" / "objects").string();
        bool sawMainOverride = false;
        bool sawAssetOverride = false;
        for (const auto& entry : staged) {
            const auto src = entry.at("src").get<std::string>();
            const auto dst = entry.at("dst").get<std::string>();
            REQUIRE(!entry.at("alternates_exists").get<bool>());
            REQUIRE(entry.at("has_pack").get<bool>());
            REQUIRE(!std::filesystem::exists(src));
            if (dst == canonicalSharedObjs) {
                sawMainOverride = true;
            } else if (dst == canonicalPinnedObjs) {
                sawAssetOverride = true;
            }
        }
        REQUIRE(sawMainOverride);
        REQUIRE(sawAssetOverride);

        for (const auto& token : args) {
            REQUIRE(token.find(upstreamAsset.string()) == std::string::npos);
            REQUIRE(token.find(hostileSecretDir.string()) == std::string::npos);
        }
    }

    if (!nestedSandboxAllowed()) {
        std::cout << "planning probe staged objects confinement: nested sandboxes are not allowed here; live bwrap skipped\n";
        return;
    }

    // 2. Real bubblewrap: ordinary planning on `--shared` main + multi-hop alternates asset clone.
    {
        SelectionOptions options;
        options.ignoreProofs = true;
        options.keyJobs = {"vm-a"};
        const auto plan = planPendingJobs(mainBase, sharedMain.string(), pinnedAssets, {}, options);
        const auto envDoc = nlohmann::json::parse(plan.namedEnvironments.at("vm-a"));
        const auto report = nlohmann::json::parse(envDoc.at("vm_image").get<std::string>());
        REQUIRE_EQ(report.at("main_val").get<std::string>(), std::string("main-v2"));
        REQUIRE(report.at("main_alternates_absent").get<bool>());
        REQUIRE_EQ(report.at("assets").at("demo").at("value").get<std::string>(), std::string("ASSET-V2"));
        REQUIRE(report.at("assets").at("demo").at("alternates_absent").get<bool>());
        REQUIRE(report.at("assets").at("demo").at("objects_ro").get<bool>());
        REQUIRE(report.at("upstream_hidden").get<bool>());
        REQUIRE(report.at("hostile_hidden").get<bool>());
    }

    // 3. Real bubblewrap: trial-merge tree OIDs (`headTree` + `assetTrees`), which always miss the probe cache.
    {
        SelectionOptions options;
        options.ignoreProofs = true;
        options.keyJobs = {"vm-a"};
        options.headTree = mainHeadTree;
        options.assetTrees["demo"] = assetHeadTree;
        const auto plan = planPendingJobs(mainBase, sharedMain.string(), pinnedAssets, {}, options);
        const auto envDoc = nlohmann::json::parse(plan.namedEnvironments.at("vm-a"));
        const auto report = nlohmann::json::parse(envDoc.at("vm_image").get<std::string>());
        REQUIRE_EQ(report.at("main_val").get<std::string>(), std::string("main-v2"));
        REQUIRE_EQ(report.at("assets").at("demo").at("value").get<std::string>(), std::string("ASSET-V2"));
        REQUIRE(report.at("assets").at("demo").at("alternates_absent").get<bool>());
        REQUIRE(report.at("hostile_hidden").get<bool>());
    }

    {
        FlakePlanOptions flakeOpts;
        const auto flakePlan = planFlakeGate(mainBase, sharedMain.string(), pinnedAssets, flakeOpts);
        REQUIRE_EQ(flakePlan.head, mainHead);
        REQUIRE_EQ(flakePlan.base, mainBase);
        REQUIRE((flakePlan.changedFlaggedFiles == std::vector<std::string>{"flagged.py"}));
        REQUIRE_EQ(flakePlan.entries.size(), std::size_t{1});
    }

    // 5. Real bubblewrap: symlinked `.git/objects` pointing to an external directory under `--tmpfs /tmp`.
    {
        const auto symlinkAsset = fixture.dir.path / "symlink-asset";
        runCheckedGit(fixture.dir.path, {"clone", "-q", upstreamAsset.string(), symlinkAsset.string()});
        trustGitDirectoryForTests(symlinkAsset / ".git");
        writeFile(symlinkAsset / "demo" / "TestJobDefinitions.json",
                  R"({"jobs": [{"id": "check-app-demo", "kind": "check", "command": "true # symlink"}]})");
        writeFile(symlinkAsset / "demo" / "main.txt", "ASSET-SYMLINK\n");
        runCheckedGit(symlinkAsset, {"config", "user.email", "test@example.com"});
        runCheckedGit(symlinkAsset, {"config", "user.name", "Test"});
        const auto symlinkHead = commitAll(symlinkAsset, "asset symlink");
        const auto externalObjects = externalParent / "objects";
        std::filesystem::rename(symlinkAsset / ".git" / "objects", externalObjects);
        std::filesystem::create_directory_symlink(externalObjects, symlinkAsset / ".git" / "objects");

        SelectionOptions options;
        options.ignoreProofs = true;
        options.keyJobs = {"vm-a"};
        const std::vector<AssetRepository> symlinkAssets{{"demo", symlinkAsset.string(), assetBase}};
        const auto plan = planPendingJobs(mainBase, sharedMain.string(), symlinkAssets, {}, options);
        const auto envDoc = nlohmann::json::parse(plan.namedEnvironments.at("vm-a"));
        const auto report = nlohmann::json::parse(envDoc.at("vm_image").get<std::string>());
        REQUIRE_EQ(report.at("assets").at("demo").at("value").get<std::string>(), std::string("ASSET-SYMLINK"));
        REQUIRE(report.at("assets").at("demo").at("alternates_absent").get<bool>());
        REQUIRE(report.at("assets").at("demo").at("objects_ro").get<bool>());
        REQUIRE(report.at("hostile_hidden").get<bool>());
        REQUIRE(report.at("sibling_secret_hidden").get<bool>());
        REQUIRE(symlinkHead != assetHead);
    }

    // 6. `GIT_ALTERNATE_OBJECT_DIRECTORIES` in SDScheduler's environment is not used: its Git reads only the
    //    objects a repository itself reaches, so an asset whose commit only that variable holds is refused.
    {
        const auto envAltAsset = fixture.dir.path / "env-alt-asset";
        std::filesystem::create_directories(envAltAsset);
        runCheckedGit(envAltAsset, {"init", "-q", "--template="});
        trustGitDirectoryForTests(envAltAsset / ".git");
        ScopedEnv altEnv("GIT_ALTERNATE_OBJECT_DIRECTORIES", (upstreamAsset / ".git" / "objects").string());
        runCheckedGit(envAltAsset, {"checkout", "-q", "--detach", assetBase});
        REQUIRE(!std::filesystem::exists(envAltAsset / ".git" / "objects" / "info" / "alternates"));

        SelectionOptions options;
        options.ignoreProofs = true;
        options.keyJobs = {"vm-a"};
        options.assetTrees["demo"] = assetBase;
        const std::vector<AssetRepository> envAltAssets{{"demo", envAltAsset.string(), assetBase}};
        REQUIRE_THROWS(planPendingJobs(mainBase, sharedMain.string(), envAltAssets, {}, options), std::runtime_error);
    }
}

std::string numberedKey(std::size_t n)
{
    std::ostringstream out;
    out << std::hex << std::setw(64) << std::setfill('0') << n;
    return out.str();
}

void testProofLinesCountAppendBoundAndRemove()
{
    TempDir dir("proof-lines");
    const auto path = dir.path / "state" / "proofs_flake.txt";
    REQUIRE_EQ(flakeProofPath(dir.path / "state" / "proofs.txt"), path);
    const ProofLines lines(path);
    const auto key = numberedKey(1);
    const auto other = numberedKey(2);
    REQUIRE_EQ(lines.count(key), std::size_t{0});
    REQUIRE(lines.keys().empty());
    REQUIRE_THROWS(lines.append("not-a-key"), std::invalid_argument);
    REQUIRE_EQ(lines.append(key).added, std::size_t{1});
    REQUIRE_EQ(readFile(path), key + "\n");

    // A bounded append counts what the file holds first and never writes past the bound.
    constexpr auto required = static_cast<std::size_t>(ProofStore::flakeRequiredRuns);
    auto appended = lines.append(key, 3, required);
    REQUIRE_EQ(appended.added, std::size_t{3});
    REQUIRE_EQ(appended.held, std::size_t{4});
    REQUIRE_EQ(lines.append(other, 1, required).held, std::size_t{1});
    appended = lines.append(key, required, required);
    REQUIRE_EQ(appended.added, std::size_t{1});
    REQUIRE_EQ(appended.held, required);
    REQUIRE_EQ(lines.append(key, 1, required).added, std::size_t{0});
    REQUIRE_EQ(lines.count(key), required);
    REQUIRE_EQ(lines.count(other), std::size_t{1});

    REQUIRE_EQ(lines.removeAll(key), required);
    REQUIRE_EQ(lines.count(key), std::size_t{0});
    REQUIRE_EQ(lines.count(other), std::size_t{1});
    REQUIRE((lines.keys() == std::vector<std::string>{other}));
    REQUIRE_EQ(lines.removeAll(key), std::size_t{0});

    // A line an interrupted append left unfinished is no key, and the next append ends it first.
    {
        std::ofstream torn(path, std::ios::app);
        torn << key.substr(0, 20);
    }
    REQUIRE_EQ(lines.count(key), std::size_t{0});
    lines.append(key);
    REQUIRE_EQ(lines.count(key), std::size_t{1});
    REQUIRE((lines.keys() == std::vector<std::string>{other, key}));
}

void testProofLinesDropTheOldestHalfAtTheirLimit()
{
    TempDir dir("proof-lines-limit");
    const auto path = dir.path / "proofs.txt";
    {
        std::ofstream out(path);
        for (std::size_t n = 0; n + 1 < ProofLines::trimAtLines; ++n) {
            out << numberedKey(n) << '\n';
        }
    }
    const ProofLines lines(path);
    REQUIRE_EQ(lines.count(numberedKey(0)), std::size_t{1});
    // The line that reaches the limit drops the oldest lines, leaving the newest `keptAfterTrim`.
    const auto last = numberedKey(ProofLines::trimAtLines);
    const auto appended = lines.append(last);
    REQUIRE(appended.trimmed);
    REQUIRE_EQ(appended.held, std::size_t{1});
    const auto kept = lines.keys();
    REQUIRE_EQ(kept.size(), ProofLines::keptAfterTrim);
    REQUIRE_EQ(kept.front(), numberedKey(ProofLines::trimAtLines - ProofLines::keptAfterTrim));
    REQUIRE_EQ(kept.back(), last);
    REQUIRE_EQ(lines.count(numberedKey(0)), std::size_t{0});
    REQUIRE_EQ(lines.count(last), std::size_t{1});
    // Nothing is left beside the file, and the next line only appends.
    REQUIRE_EQ(static_cast<std::size_t>(std::distance(std::filesystem::directory_iterator(dir.path),
                                                      std::filesystem::directory_iterator())),
               std::size_t{1});
    REQUIRE(!lines.append(numberedKey(ProofLines::trimAtLines + 1)).trimmed);
    REQUIRE_EQ(lines.keys().size(), ProofLines::keptAfterTrim + 1);

    // The job proofs held in memory follow the file when it drops its oldest lines.
    std::filesystem::remove(path);
    {
        std::ofstream out(path);
        for (std::size_t n = 0; n + 1 < ProofLines::trimAtLines; ++n) {
            out << numberedKey(n) << '\n';
        }
    }
    Scheduler scheduler;
    scheduler.init(dir.path / "history", loadProofs(path.string()), {});
    REQUIRE_EQ(scheduler.getProofCount(), ProofLines::trimAtLines - 1);
    scheduler.recordProof(path.string(), parseJobKey(last).value());
    REQUIRE_EQ(scheduler.getProofCount(), ProofLines::keptAfterTrim);
    REQUIRE(scheduler.getProofs().count(parseJobKey(last).value()) == 1);
    REQUIRE(scheduler.getProofs().count(parseJobKey(numberedKey(0)).value()) == 0);
}

void testAcceptanceKeysNameEachApp()
{
    const std::string seeddesk(40, 'a');
    const std::string commit(40, 'b');
    const auto first = ProofStore::acceptanceKey(seeddesk, "our-apps", commit, "first");
    REQUIRE(ProofStore::isHexKey(first));
    REQUIRE(first != ProofStore::acceptanceKey(seeddesk, "our-apps", commit, "second"));
    REQUIRE(first != ProofStore::acceptanceKey(seeddesk, "other-apps", commit, "first"));
    REQUIRE(first != ProofStore::acceptanceKey(std::string(40, 'c'), "our-apps", commit, "first"));
    REQUIRE(first != ProofStore::acceptanceKey(seeddesk, "our-apps", std::string(40, 'c'), "first"));
    REQUIRE(!ProofStore::acceptanceRefusal(seeddesk, "our-apps", commit));
    REQUIRE(ProofStore::acceptanceRefusal("main", "our-apps", commit).has_value());
    REQUIRE(ProofStore::acceptanceRefusal(seeddesk, "", commit).has_value());
}

void testFlakePlanStandingRepairsAndNoBase()
{
    PlanFixture fixture;
    const auto& repo = fixture.repo;
    writeFile(repo / "TestJobDefinitions.json", R"({
        "groups": {}, "hub_files": [], "app_job_slots": {},
        "jobs": [
            {"id": "tests-a", "kind": "tests", "command": "echo a"},
            {"id": "clippy-a", "kind": "check", "command": "echo lint", "skip_hashing": true}
        ]
    })");
    writeFile(repo / "tjm.json", R"({"test_a.rs": {"jobs": ["tests-a", "clippy-a"], "flake": true},
        "a.rs": {"jobs": ["tests-a"]}})");
    writeFile(repo / "test_a.rs", "v1\n");
    writeFile(repo / "a.rs", "v1\n");
    const auto base = fixture.commit("base");
    writeFile(repo / "test_a.rs", "v2\n");
    const auto head = fixture.commit("change test");

    const ProofLines flakes(fixture.dir.path / "proofs_flake.txt");
    FlakePlanOptions options;

    auto plan = planFlakeGate("", repo.string(), {}, options);
    REQUIRE(plan.base.empty() && plan.entries.empty() && plan.changedFlaggedFiles.empty());

    plan = planFlakeGate(base, repo.string(), {}, options);
    REQUIRE((plan.changedFlaggedFiles == std::vector<std::string>{"test_a.rs"}));
    REQUIRE_EQ(plan.entries.size(), std::size_t{1});
    REQUIRE_EQ(plan.entries[0].job, std::string("tests-a"));
    // A live lint check is never proven: it runs before the repetitions with why it is pending.
    REQUIRE((plan.lintJobs == std::vector<std::string>{"clippy-a"}));
    REQUIRE(!plan.lintPlan.pending.front().reasons.empty());
    const auto key = plan.entries[0].key;

    // Any passing runs count; the runs still owed take the numbers after them, and five prove the key.
    const auto entry = [&]() { return flakePlanToJson(plan, &flakes).at("entries").at(0); };
    REQUIRE_EQ(entry().at("standing").at("standing").get<std::string>(), std::string("outstanding"));
    REQUIRE((entry().at("unsettled_runs").get<std::vector<int>>() == std::vector<int>{1, 2, 3, 4, 5}));
    for (int run = 1; run < ProofStore::flakeRequiredRuns; ++run) {
        flakes.append(key, 1, ProofStore::flakeRequiredRuns);
    }
    REQUIRE(!entry().at("established").get<bool>());
    REQUIRE_EQ(entry().at("passed").get<int>(), ProofStore::flakeRequiredRuns - 1);
    REQUIRE((entry().at("needed_runs").get<std::vector<int>>() == std::vector<int>{5}));
    flakes.append(key, 1, ProofStore::flakeRequiredRuns);
    REQUIRE(entry().at("established").get<bool>());
    REQUIRE_EQ(entry().at("standing").at("standing").get<std::string>(), std::string("repeated"));
    REQUIRE(entry().at("needed_runs").empty());
    REQUIRE(!entry().contains("record") && !entry().contains("earlier") && !entry().contains("signed_off"));
    // A failed run takes the key back to no passing runs at all.
    flakes.removeAll(key);
    REQUIRE(!entry().at("established").get<bool>());
    REQUIRE_EQ(entry().at("passed").get<int>(), 0);

    // A repair declaration naming another range is refused; one naming a repair commit narrows the files.
    options.repairs = nlohmann::json{{"schema", 1}, {"base", base}, {"head", base}, {"repairs", nlohmann::json::array()}};
    options.gateBase = base;
    REQUIRE_THROWS(planFlakeGate(base, repo.string(), {}, options), std::runtime_error);
    options.repairs = nlohmann::json{{"schema", 1}, {"base", base}, {"head", head},
                                     {"repairs", {{{"before", {base}}, {"after", head}}}}};
    plan = planFlakeGate(base, repo.string(), {}, options);
    REQUIRE(plan.repairs);
    REQUIRE((plan.changedFlaggedFiles == std::vector<std::string>{"test_a.rs"}));
    options.repairs = nlohmann::json{{"schema", 1}, {"base", base}, {"head", head}, {"repairs", nlohmann::json::array()}};
    plan = planFlakeGate(base, repo.string(), {}, options);
    REQUIRE(plan.changedFlaggedFiles.empty() && plan.entries.empty());
}


void testIpcSendReceiveLineAndLimit()
{
    int fds[2]{-1, -1};
    REQUIRE_EQ(socketpair(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0, fds), 0);
    FileDescriptor writer(fds[0]);
    FileDescriptor reader(fds[1]);

    // Verify normal messages and payloads well above the old 1 MiB ceiling (>2 MiB) round-trip cleanly.
    const nlohmann::json m1{{"command", "status"}, {"id", 7}};
    const nlohmann::json m2{{"done", true}, {"payload", std::string(2 * 1024 * 1024 + 4096, 'x')}};
    std::thread writerThread([&] {
        REQUIRE(sendLine(writer.get(), m1));
        REQUIRE(sendLine(writer.get(), m2));
    });

    std::string buf;
    const auto r1 = receiveLine(reader.get(), buf);
    REQUIRE(r1.has_value());
    REQUIRE(nlohmann::json::parse(*r1) == m1);
    const auto r2 = receiveLine(reader.get(), buf);
    REQUIRE(r2.has_value());
    REQUIRE(nlohmann::json::parse(*r2) == m2);
    writerThread.join();

    // Oversized line exceeding maxIpcLineBytes (64 MiB) is rejected.
    int fds2[2]{-1, -1};
    REQUIRE_EQ(socketpair(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0, fds2), 0);
    std::thread sender([fd = fds2[0]] {
        const std::string chunk(65536, 'a');
        std::size_t sentTotal = 0;
        const std::size_t target = maxIpcLineBytes + 131072;
        while (sentTotal < target) {
            const auto n = send(fd, chunk.data(), chunk.size(), MSG_NOSIGNAL);
            if (n <= 0) break;
            sentTotal += static_cast<std::size_t>(n);
        }
        close(fd);
    });
    std::string bigBuf;
    REQUIRE(!receiveLine(fds2[1], bigBuf).has_value());
    close(fds2[1]);
    sender.join();
}

void testHygieneSweepOrphanedDataAndLogRetention()
{
    TempDir dir("hygiene-ws");
    const auto disk = dir.path / "workspaces";
    std::filesystem::create_directories(disk);
    const auto now = std::filesystem::file_time_type::clock::now();

    const auto activeWs = disk / "sds-execution-active01";
    writeFile(activeWs / "data" / "target.bin", std::string(4096, 'a'));
    writeFile(activeWs / "logs" / "run.log", "active\n");

    // 2. Orphaned workspace with leaked data/ (e.g. crashed service): data/ removed on startup sweep, logs kept if within budget.
    const auto orphanWs = disk / "sds-execution-orphan01";
    writeFile(orphanWs / "data" / "leaked.bin", std::string(8192, 'o'));
    writeFile(orphanWs / "logs" / "run.log", std::string(100, 'l'));
    std::filesystem::last_write_time(orphanWs, now - std::chrono::minutes(10));

    // 3. Three ended workspaces (no data/): newest kept, one over maxAge pruned, one over maxEntries/maxBytes pruned.
    const auto recentWs = disk / "sds-execution-recent01";
    writeFile(recentWs / "logs" / "run.log", std::string(100, 'r'));
    std::filesystem::last_write_time(recentWs, now - std::chrono::minutes(5));

    const auto midWs = disk / "sds-execution-mid00001";
    writeFile(midWs / "logs" / "run.log", std::string(500, 'm'));
    std::filesystem::last_write_time(midWs, now - std::chrono::minutes(20));

    const auto oldWs = disk / "sds-execution-old00001";
    writeFile(oldWs / "logs" / "run.log", std::string(50, 'x'));
    std::filesystem::last_write_time(oldWs, now - std::chrono::hours(24 * 10));

    // 4. Unrelated directory and symlink matching prefix: must never be touched.
    const auto unrelated = disk / "keep-me";
    writeFile(unrelated / "file.txt", "safe\n");
    const auto symlinkTarget = dir.path / "external-target";
    writeFile(symlinkTarget / "secret.txt", "safe\n");
    std::filesystem::create_directory_symlink(symlinkTarget, disk / "sds-execution-symlink1");

    RetentionPolicy policy{2, std::chrono::hours(24 * 7), 300};
    const auto summary = sweepLocalWorkspaces(disk, {activeWs}, policy, true, now);
    REQUIRE_EQ(summary.orphanedDataRemoved, std::size_t{1});
    REQUIRE_EQ(summary.dirsPruned, std::size_t{2}); // midWs (over 300B / count) + oldWs (over maxAge)
    REQUIRE(std::filesystem::exists(activeWs / "data" / "target.bin"));
    REQUIRE(!std::filesystem::exists(orphanWs / "data"));
    REQUIRE(std::filesystem::exists(orphanWs / "logs" / "run.log"));
    REQUIRE(std::filesystem::exists(recentWs / "logs" / "run.log"));
    REQUIRE(!std::filesystem::exists(midWs));
    REQUIRE(!std::filesystem::exists(oldWs));
    REQUIRE(std::filesystem::exists(unrelated / "file.txt"));
    REQUIRE(std::filesystem::exists(symlinkTarget / "secret.txt"));
}

void testMultiInstanceIsolationSshControlAndWorkspaceOwnerSweep()
{
    TempDir dir("multi-instance");

    // 1. Non-default --socket scopes sshControlDir per instance instead of sharing defaultRuntimeDir().
    CliOptions customOpts;
    customOpts.noConfig = true;
    customOpts.socketPath = dir.path / "custom-a" / "socket";
    const auto cfgA = loadConfig(customOpts);
    CliOptions customOptsB;
    customOptsB.noConfig = true;
    customOptsB.socketPath = dir.path / "custom-b" / "socket";
    const auto cfgB = loadConfig(customOptsB);
    REQUIRE(cfgA.sshControlDir != defaultRuntimeDir());
    REQUIRE(cfgB.sshControlDir != defaultRuntimeDir());
    REQUIRE(cfgA.sshControlDir != cfgB.sshControlDir);

    // 2. SshConnections::closeLeftovers cleans dead-PID sockets while preserving another live PID's socket.
    const auto sshDir = dir.path / "ssh-ctrl";
    std::filesystem::create_directories(sshDir);
    const std::string addr = "builder@10.0.0.99";
    const std::string prefix = "s-" + shortHash(addr) + "-";

    // Spawn a short-lived helper child process so we have a guaranteed live other PID (pid != getpid()).
    const pid_t childPid = fork();
    REQUIRE(childPid >= 0);
    if (childPid == 0) {
        pause();
        _exit(0);
    }
    const auto liveSock = sshDir / (prefix + std::to_string(childPid) + "-1");
    const auto liveErr = sshDir / (prefix + std::to_string(childPid) + "-1.errors");
    const auto deadSock = sshDir / (prefix + "99999999-1");
    const auto deadErr = sshDir / (prefix + "99999999-1.errors");
    writeFile(liveSock, "live");
    writeFile(liveErr, "live-err");
    writeFile(deadSock, "dead");
    writeFile(deadErr, "dead-err");

    auto& ssh = SshConnections::instance();
    ssh.setControlDirectory(sshDir);
    try {
        ssh.closeLeftovers(addr);
    } catch (...) {
        kill(childPid, SIGKILL);
        waitpid(childPid, nullptr, 0);
        throw;
    }
    kill(childPid, SIGKILL);
    waitpid(childPid, nullptr, 0);
    REQUIRE(std::filesystem::exists(liveSock));
    REQUIRE(std::filesystem::exists(liveErr));
    REQUIRE(!std::filesystem::exists(deadSock));
    REQUIRE(!std::filesystem::exists(deadErr));

    // 3. Owner-aware workspace sweep: immediately sweeps own crashed orphan data/, leaves recent foreign
    //    or untagged active data/ untouched, and reclaims stale (>24h) foreign data/.
    const auto disk = dir.path / "workspaces";
    std::filesystem::create_directories(disk);
    const auto now = std::filesystem::file_time_type::clock::now();
    const auto myTag = workspaceOwnerTag(cfgA.socketPath);
    const auto otherTag = workspaceOwnerTag(cfgB.socketPath);
    REQUIRE(myTag != otherTag);

    const auto ownOrphan = disk / "sds-execution-own00001";
    writeFile(ownOrphan / "data" / ".sds-owner", myTag + "\n");
    writeFile(ownOrphan / "data" / "tmp.bin", "own");
    writeFile(ownOrphan / "logs" / "r.log", "log");

    const auto foreignActive = disk / "sds-execution-for00001";
    writeFile(foreignActive / "data" / ".sds-owner", otherTag + "\n");
    writeFile(foreignActive / "data" / "active.bin", "busy");
    writeFile(foreignActive / "logs" / "r.log", "log");

    const auto untaggedRecent = disk / "sds-execution-oldbin01";
    writeFile(untaggedRecent / "data" / "active.bin", "busy");
    writeFile(untaggedRecent / "logs" / "r.log", "log");

    const auto foreignAncient = disk / "sds-execution-stale001";
    writeFile(foreignAncient / "data" / ".sds-owner", otherTag + "\n");
    writeFile(foreignAncient / "data" / "abandoned.bin", "old");
    writeFile(foreignAncient / "logs" / "r.log", "log");
    std::filesystem::last_write_time(foreignAncient / "data", now - std::chrono::hours(30));
    std::filesystem::last_write_time(foreignAncient / "logs", now - std::chrono::hours(30));
    std::filesystem::last_write_time(foreignAncient, now - std::chrono::hours(30));

    const RetentionPolicy keepAll{64, std::chrono::hours(24 * 14), 0};
    const auto swept = sweepLocalWorkspaces(disk, {}, keepAll, true, now, myTag);
    REQUIRE_EQ(swept.orphanedDataRemoved, std::size_t{2}); // ownOrphan + foreignAncient
    REQUIRE(!std::filesystem::exists(ownOrphan / "data"));
    REQUIRE(std::filesystem::exists(ownOrphan / "logs" / "r.log"));
    REQUIRE(std::filesystem::exists(foreignActive / "data" / "active.bin"));
    REQUIRE(std::filesystem::exists(untaggedRecent / "data" / "active.bin"));
    REQUIRE(!std::filesystem::exists(foreignAncient / "data"));
    REQUIRE(std::filesystem::exists(foreignAncient / "logs" / "r.log"));
}

void testHygienePruneFailedVmArtifacts()
{
    TempDir dir("hygiene-vm");
    const auto artDir = dir.path / "failed-vm-artifacts";
    std::filesystem::create_directories(artDir);
    const auto now = std::filesystem::file_time_type::clock::now();

    const auto a1 = artDir / "vm-job-newest";
    const auto a2 = artDir / "vm-job-second";
    const auto a3 = artDir / "vm-job-third";
    const auto a4 = artDir / "vm-job-expired";
    writeFile(a1 / "shot.png", "1");
    writeFile(a2 / "shot.png", "2");
    writeFile(a3 / "shot.png", "3");
    writeFile(a4 / "shot.png", "4");
    std::filesystem::last_write_time(a1, now - std::chrono::hours(1));
    std::filesystem::last_write_time(a2, now - std::chrono::hours(2));
    std::filesystem::last_write_time(a3, now - std::chrono::hours(3));
    std::filesystem::last_write_time(a4, now - std::chrono::hours(24 * 20));

    const auto summary = pruneLocalArtifactDirs(artDir, {2, std::chrono::hours(24 * 14), 0}, now);
    REQUIRE_EQ(summary.dirsPruned, std::size_t{2});
    REQUIRE(std::filesystem::exists(a1));
    REQUIRE(std::filesystem::exists(a2));
    REQUIRE(!std::filesystem::exists(a3));
    REQUIRE(!std::filesystem::exists(a4));
}

void testHygieneSweepVmOverlaysReclaimsStaleAndPreservesLive()
{
    TempDir dir("hygiene-vm-overlays");
    const auto overlayRoot = dir.path / "vm-overlays";
    std::filesystem::create_directories(overlayRoot);

    const auto staleA = overlayRoot / "desktop-stale-a";
    writeFile(staleA / "guest.qcow2", std::string(16384, 's'));
    writeFile(staleA / "capacity.json", "{\"expected_bytes\": 4194304}\n");
    writeFile(staleA / "capacity.lock", "");

    // 2. Previously leaked overlay directory whose capacity.json was already unlinked (only guest.qcow2 + capacity.lock).
    const auto staleB = overlayRoot / "desktop-stale-b";
    writeFile(staleB / "guest.qcow2", std::string(16384, 'o'));
    writeFile(staleB / "capacity.lock", "");

    // 3. Live overlay directory whose capacity.lock is held by an active process (different open file description).
    const auto liveDir = overlayRoot / "desktop-live";
    writeFile(liveDir / "guest.qcow2", std::string(16384, 'l'));
    writeFile(liveDir / "capacity.json", "{\"expected_bytes\": 4194304}\n");
    const auto liveLockPath = liveDir / "capacity.lock";
    writeFile(liveLockPath, "");
    const int liveFd = open(liveLockPath.c_str(), O_RDWR | O_CLOEXEC);
    REQUIRE(liveFd >= 0);
    REQUIRE_EQ(flock(liveFd, LOCK_EX | LOCK_NB), 0);

    // 4. Symlink directory inside overlayRoot: must never be followed or removed.
    const auto extTarget = dir.path / "external-overlay-target";
    writeFile(extTarget / "precious.bin", "keep");
    std::filesystem::create_directory_symlink(extTarget, overlayRoot / "desktop-symlink");

    SweepSummary summary;
    try {
        summary = sweepHostVmOverlays(Host("local"), overlayRoot.string(), false);
    } catch (...) {
        close(liveFd);
        throw;
    }
    close(liveFd);

    REQUIRE_EQ(summary.dirsPruned, std::size_t{2});
    REQUIRE(summary.bytesReclaimed > 0);
    REQUIRE(!std::filesystem::exists(staleA));
    REQUIRE(!std::filesystem::exists(staleB));
    REQUIRE(std::filesystem::exists(liveDir / "guest.qcow2"));
    REQUIRE(std::filesystem::exists(liveDir / "capacity.json"));
    REQUIRE(std::filesystem::exists(extTarget / "precious.bin"));

    // After the live lock is released, a subsequent sweep reclaims it cleanly.
    const auto second = sweepHostVmOverlays(Host("local"), overlayRoot.string(), false);
    REQUIRE_EQ(second.dirsPruned, std::size_t{1});
    REQUIRE(!std::filesystem::exists(liveDir));
}

void testVmOverlaysUnpredictableNameAndStrictOwnerCheck()
{
    TempDir dir("vm-overlays-security");
    const std::string uidStr = std::to_string(geteuid());
    const std::string expectedPrefix = "/dev/shm/sds-vm-overlays-" + uidStr + "-";
    const std::string legacyFixed = "/dev/shm/sds-vm-overlays-" + uidStr;

    std::vector<std::filesystem::path> shmCleanup;
    struct ShmGuard
    {
        std::vector<std::filesystem::path>& paths;
        ~ShmGuard()
        {
            clearRunnerHostFactsCache("local");
            for (const auto& p : paths) {
                std::error_code ec;
                if (std::filesystem::is_symlink(p, ec)) {
                    std::filesystem::remove(p, ec);
                } else {
                    std::filesystem::remove_all(p, ec);
                }
            }
        }
    } shmGuard{shmCleanup};

    // 1. Default config leaves vmOverlaysDir empty (auto unpredictable name); explicit CLI and config overrides work.
    {
        ScopedEnv e1("SDSCHEDULER_CONFIG", std::nullopt);
        ScopedEnv e2("SDSCHEDULER_SOCKET", std::nullopt);
        ScopedEnv e3("SDSCHEDULER_STATE_DIR", std::nullopt);
        ScopedEnv e4("SDSCHEDULER_PROOF_STORE", std::nullopt);

        CliOptions defaultOpts;
        defaultOpts.noConfig = true;
        const auto defaultCfg = loadConfig(defaultOpts);
        REQUIRE(defaultCfg.vmOverlaysDir.empty());

        CliOptions customSockOpts;
        customSockOpts.noConfig = true;
        customSockOpts.socketPath = dir.path / "custom" / "socket";
        const auto customSockCfg = loadConfig(customSockOpts);
        REQUIRE(customSockCfg.vmOverlaysDir.empty());

        {
            std::ostringstream captured;
            auto* oldBuf = std::cout.rdbuf(captured.rdbuf());
            const int rc = configCommand(defaultCfg, {"config", "--json"});
            std::cout.rdbuf(oldBuf);
            REQUIRE_EQ(rc, 0);
            const auto doc = nlohmann::json::parse(captured.str());
            REQUIRE(doc.at("vm_overlays_dir").is_null());
        }

        const auto cfgFile = dir.path / "standalone.json";
        const auto fromFile = dir.path / "overlays-from-file";
        writeFile(cfgFile, nlohmann::json{{"schema", 1}, {"vm_overlays_dir", fromFile.string()}}.dump());
        CliOptions fileOpts;
        fileOpts.configPath = cfgFile;
        const auto fileCfg = loadConfig(fileOpts);
        REQUIRE_EQ(fileCfg.vmOverlaysDir, fromFile);

        CliOptions cliOverrideOpts = fileOpts;
        const auto fromCli = dir.path / "overlays-from-cli";
        cliOverrideOpts.vmOverlaysDir = fromCli;
        const auto cliCfg = loadConfig(cliOverrideOpts);
        REQUIRE_EQ(cliCfg.vmOverlaysDir, fromCli);
    }

    // 2. ensureAutoVmOverlaysDir creates an unpredictable 0700 directory under /dev/shm/sds-vm-overlays-<uid>-,
    //    reuses it while intact, and rotates to a fresh unpredictable name if removed or squatted.
    {
        clearRunnerHostFactsCache("local");
        const auto dirA = ensureAutoVmOverlaysDir(Host("local"), uidStr);
        shmCleanup.push_back(dirA);
        REQUIRE(dirA != legacyFixed);
        REQUIRE(dirA.rfind(expectedPrefix, 0) == 0);
        REQUIRE(dirA.size() > expectedPrefix.size());
        struct stat stA{};
        REQUIRE_EQ(lstat(dirA.c_str(), &stA), 0);
        REQUIRE(S_ISDIR(stA.st_mode));
        REQUIRE_EQ(stA.st_uid, geteuid());
        REQUIRE_EQ(static_cast<int>(stA.st_mode & 0777), 0700);

        // Concurrent/subsequent workspaces on the same runner reuse the same unpredictable directory.
        REQUIRE_EQ(ensureAutoVmOverlaysDir(Host("local"), uidStr), dirA);

        // Simulate RemoveIPC removing dirA and an attacker planting a symlink at dirA.
        const auto decoy = dir.path / "decoy-target";
        std::filesystem::create_directories(decoy);
        std::filesystem::permissions(decoy, std::filesystem::perms::owner_all);
        std::filesystem::remove_all(dirA);
        std::filesystem::create_directory_symlink(decoy, dirA);

        const auto dirB = ensureAutoVmOverlaysDir(Host("local"), uidStr);
        shmCleanup.push_back(dirB);
        REQUIRE(dirB != dirA);
        REQUIRE(dirB.rfind(expectedPrefix, 0) == 0);
        struct stat stB{};
        REQUIRE_EQ(lstat(dirB.c_str(), &stB), 0);
        REQUIRE(S_ISDIR(stB.st_mode));
        REQUIRE_EQ(stB.st_uid, geteuid());
        REQUIRE_EQ(static_cast<int>(stB.st_mode & 0777), 0700);
        REQUIRE(std::filesystem::is_symlink(dirA));

        clearRunnerHostFactsCache("local");
        const auto dirC = ensureAutoVmOverlaysDir(Host("local"), uidStr);
        shmCleanup.push_back(dirC);
        REQUIRE(dirC != dirB);
        REQUIRE(dirC.rfind(expectedPrefix, 0) == 0);
    }

    // 3. Exact workspacePrepareScript() owner/link checks must exit 1 (never silently succeed past trailing if).
    {
        const auto wsParent = dir.path / "ws-parent";
        const auto vmCache = dir.path / "vm-cache";
        const auto pcacheDir = dir.path / "pcache";
        std::filesystem::create_directories(wsParent);
        const std::string script = workspacePrepareScript();

        struct PrepRun
        {
            int status = -1;
            std::string root;
            std::string hostTarget;
            std::string vmOverlays;
            std::string errors;
        };
        const auto runPrep = [&](const std::string& vmOverlaysArg, bool autoMode,
                                 const std::string& expectedUidArg, const std::string& pcacheArg,
                                 const std::filesystem::path& parent = {}) -> PrepRun {
            const auto out = runLocal(
                {"sh", "-c", script, "sds-ws-prepare",
                 parent.empty() ? wsParent.string() : parent.string(),
                 "test-owner",
                 expectedUidArg,
                 "1",
                 vmCache.string(),
                 vmOverlaysArg,
                 autoMode ? "1" : "0",
                 pcacheArg,
                 "",
                 "0"},
                "#!/bin/sh\n");
            PrepRun res;
            res.status = out.status;
            res.errors = out.errors;
            std::istringstream lines(out.text);
            for (std::string line; std::getline(lines, line);) {
                if (line.rfind("ROOT\t", 0) == 0) {
                    res.root = line.substr(5);
                } else if (line.rfind("HOST_TARGET\t", 0) == 0) {
                    res.hostTarget = line.substr(12);
                } else if (line.rfind("VM_OVERLAYS\t", 0) == 0) {
                    res.vmOverlays = line.substr(12);
                }
            }
            return res;
        };

        const auto validExplicit = dir.path / "explicit-ok";
        const auto okNew = runPrep(validExplicit.string(), false, uidStr, "");
        REQUIRE_EQ(okNew.status, 0);
        REQUIRE_EQ(okNew.vmOverlays, validExplicit.string());
        struct stat okSt{};
        REQUIRE_EQ(lstat(validExplicit.c_str(), &okSt), 0);
        REQUIRE(S_ISDIR(okSt.st_mode));
        REQUIRE_EQ(static_cast<int>(okSt.st_mode & 0777), 0700);

        REQUIRE_EQ(chmod(validExplicit.c_str(), 0755), 0);
        const auto okTighten = runPrep(validExplicit.string(), false, uidStr, pcacheDir.string());
        REQUIRE_EQ(okTighten.status, 0);
        REQUIRE_EQ(lstat(validExplicit.c_str(), &okSt), 0);
        REQUIRE_EQ(static_cast<int>(okSt.st_mode & 0777), 0700);

        // 3b'. A disk reached through a symlink: the workspace's root keeps the configured name, which the sweep of
        // orphaned workspaces compares, and its target is also named with every symlink resolved, the name its jobs
        // record their compiler-store links by and a collector's sandbox can bind.
        {
            const auto linkedParent = dir.path / "ws-parent-link";
            std::filesystem::create_directory_symlink(wsParent, linkedParent);
            const auto throughLink = runPrep(validExplicit.string(), false, uidStr, "", linkedParent);
            REQUIRE_EQ(throughLink.status, 0);
            REQUIRE(throughLink.root.rfind(linkedParent.string() + "/sds-execution-", 0) == 0);
            REQUIRE_EQ(throughLink.hostTarget,
                       std::filesystem::canonical(throughLink.root + "/data/target").string());
            REQUIRE(throughLink.hostTarget.rfind(std::filesystem::canonical(wsParent).string() + "/", 0) == 0);
            std::filesystem::remove_all(throughLink.root);
        }

        // 3c. Symlink to own 0700 directory must refuse (exit 1) even with empty or non-empty pcache.
        const auto symToOwn = dir.path / "sym-to-own";
        std::filesystem::create_directory_symlink(validExplicit, symToOwn);
        for (const std::string& pcacheArg : {std::string{}, pcacheDir.string()}) {
            const auto badSym = runPrep(symToOwn.string(), false, uidStr, pcacheArg);
            REQUIRE(badSym.status != 0);
            REQUIRE(badSym.vmOverlays.empty());
            REQUIRE(!badSym.root.empty());
            REQUIRE(!std::filesystem::exists(std::filesystem::path(badSym.root) / "data"));
        }

        // 3d. Symlink with trailing slash must also refuse (never dereference via trailing '/').
        const auto badTrailingSlash = runPrep(symToOwn.string() + "/", false, uidStr, "");
        REQUIRE(badTrailingSlash.status != 0);
        REQUIRE(badTrailingSlash.vmOverlays.empty());

        const auto danglingSym = dir.path / "dangling-sym";
        std::filesystem::create_symlink(dir.path / "does-not-exist", danglingSym);
        const auto badDangling = runPrep(danglingSym.string(), false, uidStr, "");
        REQUIRE(badDangling.status != 0);
        REQUIRE(badDangling.vmOverlays.empty());

        const auto regFile = dir.path / "regular-file";
        writeFile(regFile, "not a directory\n");
        const auto badFile = runPrep(regFile.string(), false, uidStr, "");
        REQUIRE(badFile.status != 0);
        REQUIRE(badFile.vmOverlays.empty());

        // 3g. Foreign-owned directory must refuse (never silently fall back to disk).
        const auto badOwner = runPrep(validExplicit.string(), false, std::to_string(geteuid() + 1), "");
        REQUIRE(badOwner.status != 0);
        REQUIRE(badOwner.vmOverlays.empty());
        if (geteuid() != 0) {
            const auto badRootDir = runPrep("/usr", false, uidStr, "");
            REQUIRE(badRootDir.status != 0);
            REQUIRE(badRootDir.vmOverlays.empty());
        }

        // 3h. Auto mode creates unpredictable /dev/shm/sds-vm-overlays-<uid>-* dirs, reuses valid ones,
        //     and replaces a squatted symlink with a fresh unpredictable directory.
        const auto auto1 = runPrep("", true, uidStr, "");
        REQUIRE_EQ(auto1.status, 0);
        shmCleanup.push_back(auto1.vmOverlays);
        REQUIRE(auto1.vmOverlays != legacyFixed);
        REQUIRE(auto1.vmOverlays.rfind(expectedPrefix, 0) == 0);
        REQUIRE(auto1.vmOverlays.size() > expectedPrefix.size());

        const auto auto2 = runPrep("", true, uidStr, "");
        REQUIRE_EQ(auto2.status, 0);
        shmCleanup.push_back(auto2.vmOverlays);
        REQUIRE(auto2.vmOverlays != auto1.vmOverlays);
        REQUIRE(auto2.vmOverlays.rfind(expectedPrefix, 0) == 0);

        const auto autoReuse = runPrep(auto1.vmOverlays, true, uidStr, "");
        REQUIRE_EQ(autoReuse.status, 0);
        REQUIRE_EQ(autoReuse.vmOverlays, auto1.vmOverlays);

        const auto autoReplaced = runPrep(symToOwn.string(), true, uidStr, "");
        REQUIRE_EQ(autoReplaced.status, 0);
        shmCleanup.push_back(autoReplaced.vmOverlays);
        REQUIRE(autoReplaced.vmOverlays != symToOwn.string());
        REQUIRE(autoReplaced.vmOverlays.rfind(expectedPrefix, 0) == 0);
    }

    // 4. Sweeps reclaim stale overlays inside unpredictable /dev/shm/sds-vm-overlays-<uid>-* dirs
    //    and remove expired empty unpredictable sibling dirs while preserving the active dir.
    {
        const auto activeDir = std::filesystem::path(expectedPrefix + "active" + randomHexBytes(6));
        const auto oldEmptySibling = std::filesystem::path(expectedPrefix + "oldempty" + randomHexBytes(6));
        const auto staleSibling = std::filesystem::path(expectedPrefix + "stale" + randomHexBytes(6));
        shmCleanup.push_back(activeDir);
        shmCleanup.push_back(oldEmptySibling);
        shmCleanup.push_back(staleSibling);

        std::filesystem::create_directories(activeDir);
        std::filesystem::permissions(activeDir, std::filesystem::perms::owner_all);
        std::filesystem::create_directories(oldEmptySibling);
        std::filesystem::permissions(oldEmptySibling, std::filesystem::perms::owner_all);
        writeFile(oldEmptySibling / "placement.lock", "");
        const auto oldTime = std::filesystem::file_time_type::clock::now() - std::chrono::hours(2);
        std::filesystem::last_write_time(oldEmptySibling, oldTime);

        const auto staleRun = staleSibling / "desktop-stale";
        writeFile(staleRun / "guest.qcow2", std::string(16384, 'x'));
        writeFile(staleRun / "capacity.lock", "");
        std::filesystem::permissions(staleSibling, std::filesystem::perms::owner_all);

        const auto swept = sweepHostVmOverlays(Host("local"), activeDir.string(), true);
        REQUIRE(swept.dirsPruned >= 1);
        REQUIRE(std::filesystem::exists(activeDir));
        REQUIRE(!std::filesystem::exists(oldEmptySibling));
        REQUIRE(!std::filesystem::exists(staleRun));
    }
}

void testPersistentRequestIdAndEndedRecords()
{
    TempDir dir("persist-req");
    REQUIRE_EQ(loadNextRequestId(dir.path), std::uint64_t{1});
    saveNextRequestId(dir.path, 42);
    REQUIRE_EQ(loadNextRequestId(dir.path), std::uint64_t{42});

    for (std::uint64_t id : {std::uint64_t{100}, std::uint64_t{101}, std::uint64_t{102}}) {
        nlohmann::json rec{
            {"done", true},
            {"id", id},
            {"state", id == 101 ? "replaced" : "passed"},
            {"priority", 0},
            {"queue", "main"},
            {"worktree", "/tmp/wt"},
            {"base", "abc"},
            {"commit", "def"},
            {"jobs", nlohmann::json::array()},
        };
        if (id == 101) {
            rec["replacedBy"] = 102;
        }
        saveEndedRequestRecord(dir.path, id, rec, 2);
    }

    REQUIRE(!loadEndedRequestRecord(dir.path, 100).has_value());
    const auto r101 = loadEndedRequestRecord(dir.path, 101);
    const auto r102 = loadEndedRequestRecord(dir.path, 102);
    REQUIRE(r101.has_value());
    REQUIRE(r102.has_value());
    const auto v101 = verdictFromStatusRecord(*r101);
    REQUIRE_EQ(v101.at("state").get<std::string>(), "replaced");
    REQUIRE_EQ(v101.at("replacedBy").get<std::uint64_t>(), std::uint64_t{102});

    // Even if next-request-id is removed, loadNextRequestId recovers above highest persisted record (103).
    std::filesystem::remove(dir.path / "next-request-id");
    REQUIRE_EQ(loadNextRequestId(dir.path), std::uint64_t{103});
}

void testConfigRetentionSection()
{
    TempDir dir("config-retention");
    const auto cfgPath = dir.path / "config.json";
    writeFile(cfgPath, R"({
        "schema": 1,
        "retention": {
            "max_log_dirs": 32,
            "log_max_age_days": 3,
            "log_max_mib": 128,
            "max_failed_vm_artifacts": 16,
            "failed_vm_artifacts_max_age_days": 5,
            "max_retained_requests": 200
        }
    })");
    CliOptions opts;
    opts.configPath = cfgPath;
    const auto cfg = loadConfig(opts);
    REQUIRE_EQ(cfg.maxRetainedLogDirs, std::size_t{32});
    REQUIRE_EQ(cfg.retainedLogMaxAge.count(), 3 * 24);
    REQUIRE_EQ(cfg.retainedLogMaxBytes, 128ULL * 1024 * 1024);
    REQUIRE_EQ(cfg.maxRetainedVmArtifacts, std::size_t{16});
    REQUIRE_EQ(cfg.retainedVmArtifactMaxAge.count(), 5 * 24);
    REQUIRE_EQ(cfg.maxRetainedRequests, std::size_t{200});

    const auto badPath = dir.path / "bad-ret.json";
    writeFile(badPath, R"({"schema": 1, "retention": {"max_log_dirs": 0}})");
    CliOptions badOpts;
    badOpts.configPath = badPath;
    REQUIRE_THROWS(loadConfig(badOpts), std::runtime_error);
}

void testServicePersistentIdsEvictionAndDiskFallback()
{
    TempDir dir("service-persist");
    // Tiny clean Git repo where base == HEAD => 0 selected jobs => requests complete instantaneously.
    const auto repo = dir.path / "repo";
    initGitRepo(repo, true);
    writeSimpleJobDefs(repo, {{{"id", "j1"}, {"kind", "tests"}, {"command", "true"}}});
    writeFile(repo / "tjm.json", R"({"f.txt": {"jobs": ["j1"]}})");
    writeFile(repo / "f.txt", "ok\n");
    const auto head = commitAll(repo, "init");

    const auto runSession = [&](const std::function<void(Service&)>& body) {
        SimulatedServiceFixture f(dir.path, "state", Clock::time_point{std::chrono::seconds(10)});
        f.config.maxRetainedRequests = 2;
        f.addRunner("local", RunnerOpts{}.cpu(8.0f, 8, 80.0f).disk(50'000 * mib, "ext4:1", dir.path / "ws").slice(8.0).sampleAt({}, std::chrono::milliseconds(250)));
        f.start({}, false);
        ScopedServiceLoop loop(*f.service);
        body(*f.service);
        REQUIRE(loop.drain().value("done", false));
    };

    runSession([&](Service& svc) {
        for (std::uint64_t expectedId = 1; expectedId <= 4; ++expectedId) {
            const auto reply = svc.answer({{"command", "submit"}, {"worktree", repo.string()}, {"base", head}}, nullptr);
            REQUIRE(!reply.contains("error"));
            REQUIRE_EQ(reply.at("id").get<std::uint64_t>(), expectedId);
            REQUIRE_EQ(reply.at("state").get<std::string>(), "passed");
        }
        // Request 1 was evicted from both RAM and disk (maxRetained = 2).
        REQUIRE(svc.answer({{"command", "status"}, {"id", 1}}, nullptr).contains("error"));
        const auto s4 = svc.answer({{"command", "status"}, {"id", 4}}, nullptr);
        REQUIRE_EQ(s4.at("state").get<std::string>(), "passed");
    });

    // Session 2 (simulating service restart with same stateDir):
    // - Request 3 & 4 remain queryable via disk fallback on status/wait/cancel/prioritize.
    // - Next submitted request gets ID 5 (never resets to 1).
    runSession([&](Service& svc) {
        const auto s4 = svc.answer({{"command", "status"}, {"id", 4}}, nullptr);
        REQUIRE(!s4.contains("error"));
        REQUIRE_EQ(s4.at("state").get<std::string>(), "passed");

        const auto w4 = svc.answer({{"command", "wait"}, {"id", 4}}, nullptr);
        REQUIRE(!w4.contains("error"));
        REQUIRE_EQ(w4.at("state").get<std::string>(), "passed");

        const auto c4 = svc.answer({{"command", "cancel"}, {"id", 4}}, nullptr);
        REQUIRE(c4.at("error").get<std::string>().find("already ended: passed") != std::string::npos);

        const auto p4 = svc.answer({{"command", "prioritize"}, {"top", 4}}, nullptr);
        REQUIRE(!p4.contains("error"));
        REQUIRE_EQ(p4.at("skipped").size(), std::size_t{1});
        REQUIRE_EQ(p4.at("skipped")[0].at("id").get<std::uint64_t>(), std::uint64_t{4});

        const auto sub5 = svc.answer({{"command", "submit"}, {"worktree", repo.string()}, {"base", head}}, nullptr);
        REQUIRE(!sub5.contains("error"));
        REQUIRE_EQ(sub5.at("id").get<std::uint64_t>(), std::uint64_t{5});
        // Rapid burst: disk fallback after RAM eviction must observe every prior persistence prune immediately
        // without racing the background persistence worker.
        for (std::uint64_t expectedId = 6; expectedId <= 24; ++expectedId) {
            const auto sub = svc.answer({{"command", "submit"}, {"worktree", repo.string()}, {"base", head}}, nullptr);
            REQUIRE(!sub.contains("error"));
            REQUIRE_EQ(sub.at("id").get<std::uint64_t>(), expectedId);
            REQUIRE_EQ(sub.at("state").get<std::string>(), "passed");
            const auto evicted = svc.answer({{"command", "status"}, {"id", expectedId - 2}}, nullptr);
            REQUIRE(evicted.contains("error"));
            const auto retained = svc.answer({{"command", "status"}, {"id", expectedId}}, nullptr);
            REQUIRE(!retained.contains("error"));
            REQUIRE_EQ(retained.at("state").get<std::string>(), "passed");
        }
    });
}

void testMultiDistroPackagesAndProfiles()
{
    const auto ubuntuOs = parseOsRelease("ID=ubuntu\nVERSION_ID=\"24.04\"\n");
    const auto mintOs = parseOsRelease("ID=linuxmint\nID_LIKE=\"ubuntu debian\"\nVERSION_ID=\"22.1\"\nUBUNTU_CODENAME=noble\n");
    const auto fedoraOs = parseOsRelease("ID=fedora\nVERSION_ID=44\n");
    const auto archOs = parseOsRelease("ID=arch\n");
    const auto unknownOs = parseOsRelease("ID=gentoo\nVERSION_ID=2.15\n");

    const std::string reqJson = R"({
        "schema": 3,
        "profiles": [
            {
                "id": "ubuntu",
                "backend": "dpkg",
                "releases": [
                    {"id": "ubuntu-24.04", "matches": [
                        {"id": "ubuntu", "version_id": "24.04"},
                        {"id": "linuxmint", "version_id_prefix": "22", "id_like": "ubuntu", "ubuntu_codename": "noble"}
                    ]}
                ],
                "test_environment": ["gcc"],
                "packages": {
                    "c-compiler": {"name": "gcc"},
                    "audio": {"name": "pipewire-bin", "alternatives": ["pulseaudio"]},
                    "na": {"not_applicable": "not needed"},
                    "missing": {"gap": "unavailable"}
                }
            },
            {
                "id": "fedora",
                "backend": "dnf",
                "releases": [{"id": "fedora-44", "matches": [{"id": "fedora", "version_id": "44"}]}],
                "test_environment": ["gcc"],
                "packages": {"c-compiler": {"name": "gcc"}}
            },
            {
                "id": "arch",
                "backend": "pacman",
                "releases": [{"id": "arch", "matches": [{"id": "arch"}]}],
                "test_environment": ["gcc"],
                "packages": {"c-compiler": {"name": "gcc"}}
            }
        ]
    })";

    const auto uMatch = matchHostProfile(reqJson, ubuntuOs);
    REQUIRE(uMatch.supported);
    REQUIRE_EQ(uMatch.profileId, "ubuntu-24.04");
    REQUIRE_EQ(uMatch.backend, "dpkg");
    REQUIRE_EQ(uMatch.needPackages.at("audio")->size(), std::size_t{2});
    REQUIRE(uMatch.needPackages.at("na").has_value() && uMatch.needPackages.at("na")->empty());
    REQUIRE(!uMatch.needPackages.at("missing").has_value());

    const auto mMatch = matchHostProfile(reqJson, mintOs);
    REQUIRE(mMatch.supported);
    REQUIRE_EQ(mMatch.profileId, "ubuntu-24.04");

    const auto fMatch = matchHostProfile(reqJson, fedoraOs);
    REQUIRE(fMatch.supported);
    REQUIRE_EQ(fMatch.profileId, "fedora-44");
    REQUIRE_EQ(fMatch.backend, "dnf");

    const auto aMatch = matchHostProfile(reqJson, archOs);
    REQUIRE(aMatch.supported);
    REQUIRE_EQ(aMatch.profileId, "arch");
    REQUIRE_EQ(aMatch.backend, "pacman");

    const auto unkMatch = matchHostProfile(reqJson, unknownOs);
    REQUIRE(!unkMatch.supported);
    // Only schema 3 is read.
    REQUIRE_THROWS(matchHostProfile(R"({"schema": 1, "test_environment": []})", ubuntuOs), std::runtime_error);
    REQUIRE_THROWS(matchHostProfile(R"({"schema": 2, "profiles": []})", ubuntuOs), std::runtime_error);

    REQUIRE(validPackageName("libglib2.0-0t64", "dpkg"));
    REQUIRE(!validPackageName("BadUpper", "dpkg"));
    REQUIRE(validPackageName("ImageMagick-libs", "dnf"));
    REQUIRE(validPackageName("gcc-libs", "pacman"));
    REQUIRE(!validPackageName("bad;cmd", "dnf"));

    REQUIRE_EQ(upstreamPackageVersion("1:2.3.4-5ubuntu1", "dpkg"), "1:2.3.4");
    REQUIRE_EQ(upstreamPackageVersion("1.0", "dpkg"), "1.0");
    REQUIRE_EQ(upstreamPackageVersion("2:1.8.0-3.fc44", "dnf"), "2:1.8.0");
    REQUIRE_EQ(upstreamPackageVersion("1:14.2.1+r134-1", "pacman"), "1:14.2.1+r134");

    const std::unordered_set<std::string> wanted{"gcc", "libssl3", "missing-pkg"};
    const auto dpkgParsed = parsePackageVersionsOutput(
        "gcc\t4:13.2.0-7ubuntu1\tii \n"
        "libssl3:amd64\t3.0.13-0ubuntu3\thi \n"
        "missing-pkg\t1.0-1\trc \n",
        "dpkg", wanted);
    REQUIRE_EQ(dpkgParsed.size(), std::size_t{2});
    REQUIRE_EQ(dpkgParsed.at("gcc"), "4:13.2.0-7ubuntu1");
    REQUIRE_EQ(dpkgParsed.at("libssl3"), "3.0.13-0ubuntu3");

    const auto rpmParsed = parsePackageVersionsOutput(
        "gcc\t15.0.1-1.fc44\n"
        "libssl3\t1:3.2.2-2.fc44\n"
        "package missing-pkg is not installed\n",
        "dnf", wanted);
    REQUIRE_EQ(rpmParsed.size(), std::size_t{2});
    REQUIRE_EQ(rpmParsed.at("gcc"), "15.0.1-1.fc44");
    REQUIRE_EQ(rpmParsed.at("libssl3"), "1:3.2.2-2.fc44");

    const auto pacParsed = parsePackageVersionsOutput(
        "gcc 14.2.1+r134-1\n"
        "libssl3 3.4.0-1\n",
        "pacman", wanted);
    REQUIRE_EQ(pacParsed.size(), std::size_t{2});
    REQUIRE_EQ(pacParsed.at("gcc"), "14.2.1+r134-1");
    REQUIRE_EQ(pacParsed.at("libssl3"), "3.4.0-1");

    const auto dnfCmd = packageQueryCommand("dnf", {"gcc"});
    const auto pacCmd = packageQueryCommand("pacman", {"gcc"});
    const auto dpkgCmd = packageQueryCommand("dpkg", {"gcc"});
    REQUIRE_EQ(dnfCmd[2], "rpm");
    REQUIRE_EQ(pacCmd[2], "pacman");
    REQUIRE_EQ(dpkgCmd[2], "dpkg-query");

    REQUIRE(isLocalOnlyDependencyJob("osv-root", "check", "python3 scripts/dependency_security.py"));
    REQUIRE(isLocalOnlyDependencyJob("custom-dep", "check", "env SEEDDESK_CRATE_STANDING_SUPPLIED=x true"));
    REQUIRE(!isLocalOnlyDependencyJob("py-dependency-security", "tests", "checkpoint_unittest.py test_dependency_security"));
}

void testBuiltinAppShadowingInSelection()
{
    PlanFixture fixture("shadowing");
    const auto& dir = fixture.dir;
    const auto& repo = fixture.repo;
    writeFile(repo / "TestJobDefinitions.json", R"({
        "groups": {"all-app-tests": []},
        "hub_files": [],
        "app_job_slots": {"test-app-": "root-anchor"},
        "jobs": [
            {"id": "root-anchor", "kind": "check", "command": "true"}
        ]
    })");
    writeFile(repo / "apps" / "notes" / "seeddesk-app.toml", "id = \"notes\"\n");
    writeFile(repo / "apps" / "notes" / "TestJobDefinitions.json", R"({
        "jobs": [{"id": "test-app-notes", "kind": "tests", "command": "echo builtin-notes"}]
    })");
    writeFile(repo / "apps" / "notes" / "tjm.json", R"({"src.txt": {"jobs": ["test-app-notes"]}})");
    writeFile(repo / "apps" / "notes" / "src.txt", "builtin v1\n");
    const auto sdBase = fixture.commit("base");

    writeFile(repo / "apps" / "notes" / "src.txt", "builtin v2\n");
    fixture.commit("change builtin notes");

    TestCases builtinCases;
    const auto builtinItems = getTestsToRun(sdBase, repo.string(), {}, {}, &builtinCases);
    REQUIRE_EQ(builtinItems.size(), std::size_t{1});
    REQUIRE_EQ(builtinCases.at("test-app-notes").command, "echo builtin-notes");

    const auto assets = dir.path / "asset-repo";
    initGitRepo(assets);
    writeFile(assets / "notes" / "seeddesk-app.toml", "id = \"notes\"\n");
    writeFile(assets / "notes" / "TestJobDefinitions.json", R"({
        "jobs": [{"id": "test-app-notes", "kind": "tests", "command": "echo asset-notes"}]
    })");
    writeFile(assets / "notes" / "tjm.json", R"({"src.txt": {"jobs": ["test-app-notes"]}})");
    writeFile(assets / "notes" / "src.txt", "asset v1\n");
    const auto assetBase = commitAll(assets, "asset base");

    // With asset repo at unchanged assetBase: built-in apps/notes is shadowed, so SeedDesk's change to
    // apps/notes/src.txt selects no jobs (and does not throw a duplicate job id).
    const auto shadowedUnchanged = getTestsToRun(sdBase, repo.string(), {{"myassets", assets.string(), assetBase}});
    REQUIRE(shadowedUnchanged.empty());

    writeFile(assets / "notes" / "src.txt", "asset v2\n");
    commitAll(assets, "asset change");
    TestCases assetCases;
    const auto shadowedChanged = getTestsToRun(sdBase, repo.string(), {{"myassets", assets.string(), assetBase}},
                                               {}, &assetCases);
    REQUIRE_EQ(shadowedChanged.size(), std::size_t{1});
    REQUIRE_EQ(assetCases.at("test-app-notes").command, "echo asset-notes");

    // Duplicate app across two asset repositories is refused.
    const auto assets2 = dir.path / "asset-repo-2";
    initGitRepo(assets2);
    writeFile(assets2 / "notes" / "seeddesk-app.toml", "id = \"notes\"\n");
    commitAll(assets2, "dup");
    REQUIRE_THROWS(
        getTestsToRun(sdBase, repo.string(),
                      {{"myassets", assets.string(), assetBase}, {"otherassets", assets2.string(), std::nullopt}}),
        std::runtime_error);
}

void testThemePackageDeclaresNoJobsOrGroupsOfItsOwn()
{
    PlanFixture fixture("theme-own-jobs");
    const auto& dir = fixture.dir;
    const auto& repo = fixture.repo;
    writeFile(repo / "TestJobDefinitions.json", R"({
        "groups": {"asset-theme-checks": [], "app-checks": []},
        "hub_files": [],
        "app_job_slots": {"check-theme-": "theme-checker", "check-app-": "theme-checker"},
        "asset_job_template": [{"id": "check-theme-{asset_key}", "kind": "check",
                                "command": "echo seeddesk-checker '{directory}'",
                                "groups": ["asset-theme-checks"]}],
        "jobs": [
            {"id": "theme-checker", "kind": "check", "command": "true"}
        ]
    })");
    const auto sdBase = fixture.commit("base");

    const auto key = "warm-paper-" + sha256Hex(std::string("themes") + '\0' + "warm-paper").substr(0, 16);
    const auto themeJob = "check-theme-" + key;
    const auto ownJob = "check-app-" + key;
    const auto assets = dir.path / "theme-repo";
    initGitRepo(assets);
    writeFile(assets / "warm-paper" / "TestJobDefinitions.json", R"({"standard_jobs": {"kind": "theme"}})");
    writeFile(assets / "warm-paper" / "tjm.json", R"({"theme.json": {"jobs": [")" + themeJob + R"("]}})");
    writeFile(assets / "warm-paper" / "theme.json", "{}\n");
    const auto assetBase = commitAll(assets, "theme base");

    // A theme change selects exactly the template's job, whose command is SeedDesk's checker.
    writeFile(assets / "warm-paper" / "theme.json", "{\"label\": \"Warm paper\"}\n");
    commitAll(assets, "theme change");
    TestCases cases;
    const auto selected = getTestsToRun(sdBase, repo.string(), {{"themes", assets.string(), assetBase}}, {}, &cases);
    REQUIRE_EQ(selected.size(), std::size_t{1});
    REQUIRE_EQ(cases.at(themeJob).command, "echo seeddesk-checker 'app-repositories/themes/warm-paper'");
    REQUIRE(!cases.count(ownJob));

    // A fetched commit adding the package's own job, or a membership in one of SeedDesk's groups, is refused.
    const std::vector<std::pair<std::string, std::string>> refused{
        {R"({"standard_jobs": {"kind": "theme"},
             "jobs": [{"id": ")" + ownJob + R"(", "kind": "check", "command": "echo own-command"}]})",
         R"({"theme.json": {"jobs": [")" + themeJob + R"(", ")" + ownJob + R"("]}})"},
        {R"({"standard_jobs": {"kind": "theme"}, "groups": {"app-checks": [")" + themeJob + R"("]}})",
         R"({"theme.json": {"jobs": [")" + themeJob + R"("]}})"},
    };
    for (const auto& [definitions, mapping] : refused) {
        writeFile(assets / "warm-paper" / "TestJobDefinitions.json", definitions);
        writeFile(assets / "warm-paper" / "tjm.json", mapping);
        commitAll(assets, "own jobs or groups");
        REQUIRE_THROWS(getTestsToRun(sdBase, repo.string(), {{"themes", assets.string(), assetBase}}),
                       std::runtime_error);
    }
}

void testRunnerCapabilitiesAndMultiRunnerPlacement()
{
    const auto parsed = parseRunnerCapabilitiesOutput(
        "ARCH x86_64\n"
        "BACKEND dpkg\n"
        "OS_RELEASE_BEGIN\n"
        "ID=ubuntu\n"
        "VERSION_ID=\"24.04\"\n"
        "OS_RELEASE_END\n"
        "KVM ok \n"
        "QEMU ok \n"
        "CAP fixture-user-xattrs available \n"
        "CAP compiler-trace absent strace is not installed\n"
        "CAP apparmor-policy-parser broken parser exited 1\n");
    REQUIRE(parsed.probed);
    REQUIRE_EQ(parsed.architecture, "x86_64");
    REQUIRE_EQ(parsed.packageBackend, "dpkg");
    REQUIRE(parsed.kvmAvailable);
    REQUIRE(parsed.qemuAvailable);
    REQUIRE(parsed.vmJobsAllowed);
    REQUIRE(parsed.capabilities.at("fixture-user-xattrs").available);
    REQUIRE(!parsed.capabilities.at("compiler-trace").available);
    REQUIRE(!parsed.capabilities.at("compiler-trace").broken);
    REQUIRE(parsed.capabilities.at("apparmor-policy-parser").broken);

    const auto noKvm = parseRunnerCapabilitiesOutput(
        "ARCH x86_64\nBACKEND dnf\nOS_RELEASE_BEGIN\nID=fedora\nVERSION_ID=44\nOS_RELEASE_END\n"
        "KVM absent no /dev/kvm\nQEMU ok \n");
    REQUIRE(!noKvm.vmJobsAllowed);
    REQUIRE(noKvm.vmReason.find("/dev/kvm") != std::string::npos);

    // Multi-runner scheduler: local has 8 GiB RAM and no KVM; builder has 32 GiB RAM and has KVM (same profile).
    TempDir dir("multi-runner-cap");
    const auto t0 = Clock::time_point{std::chrono::seconds(300)};

    auto localRes = makeResources(4.0f, 4, 6'000 * mib, 8'000 * mib, 40'000 * mib, "/local-disk", "ext4:1");
    localRes.disk["/local-disk"].totalBytes = 100'000 * mib;
    RunnerCapabilities localCaps = parsed;
    localCaps.kvmAvailable = false;
    localCaps.vmJobsAllowed = false;
    localCaps.vmReason = "no /dev/kvm on local";
    localCaps.hostProfile = "ubuntu-24.04";
    localCaps.installedPackages = {{"libvulkan1", "1.3.275-1"}};

    auto remoteRes = makeResources(16.0f, 16, 28'000 * mib, 32'000 * mib, 200'000 * mib, "/remote-disk", "ext4:2");
    remoteRes.disk["/remote-disk"].totalBytes = 500'000 * mib;
    RunnerCapabilities remoteCaps = parsed;
    remoteCaps.hostProfile = "ubuntu-24.04";
    remoteCaps.installedPackages = {{"libvulkan1", "1.3.275-2"}}; // same upstream version 1.3.275

    SampledRunners runners;
    runners.push_back(makeManualSampler("local", 100.0f, localRes, t0, std::chrono::milliseconds(100), localCaps));
    runners.push_back(makeManualSampler("builder", 100.0f, remoteRes, t0, std::chrono::milliseconds(100), remoteCaps));

    Scheduler scheduler;
    scheduler.init(dir.path, {}, std::move(runners));
    scheduler.applyHostRequirements(R"({
        "schema": 3,
        "profiles": [{
            "id": "ubuntu",
            "backend": "dpkg",
            "releases": [{"id": "ubuntu-24.04", "matches": [{"id": "ubuntu", "version_id": "24.04"}]}],
            "test_environment": [],
            "packages": {
                "vulkan": {"name": "libvulkan1"},
                "missing-need": {"name": "nonexistent-pkg"}
            }
        }]
    })");

    TestCases jobs;
    TestCase bigJob;
    bigJob.id = "big-ram";
    bigJob.kind = "tests";
    bigJob.command = "true";
    bigJob.hostNeeds = {"vulkan"};
    jobs[bigJob.id] = bigJob;

    TestCase vmJob;
    vmJob.id = "vm-smoke";
    vmJob.kind = "vm";
    vmJob.command = "true";
    jobs[vmJob.id] = vmJob;

    TestCase osvJob;
    osvJob.id = "osv-root";
    osvJob.kind = "check";
    osvJob.command = "python3 scripts/dependency_security.py";
    osvJob.localOnly = true;
    jobs[osvJob.id] = osvJob;

    TestCase brokenCapJob;
    brokenCapJob.id = "cap-broken";
    brokenCapJob.kind = "tests";
    brokenCapJob.command = "true";
    brokenCapJob.capabilityRequirements = {"apparmor-policy-parser"};
    jobs[brokenCapJob.id] = brokenCapJob;

    scheduler.addTestCases(jobs);
    scheduler.recordRun("big-ram", "local", TestRun{1, 2.0, 16'000 * mib, 12'000 * mib, 100 * mib, 20.0, 0});
    scheduler.recordRun("big-ram", "builder", TestRun{1, 2.0, 16'000 * mib, 12'000 * mib, 100 * mib, 20.0, 0});
    scheduler.recordRun("vm-smoke", "builder", TestRun{1, 2.0, 2'000 * mib, 1'500 * mib, 500 * mib, 40.0, 0});
    scheduler.recordRun("osv-root", "local", TestRun{1, 1.0, 500 * mib, 300 * mib, 10 * mib, 5.0, 0});
    scheduler.recordRun("cap-broken", "local", TestRun{1, 1.0, 500 * mib, 300 * mib, 10 * mib, 5.0, 0});

    const std::set<std::string> both{"local", "builder"};
    REQUIRE(scheduler.placementBlocker(QueueItem{"big-ram", makeKey(1), true, true, {}}, both).empty());
    REQUIRE(!scheduler.placementBlocker(QueueItem{"big-ram", makeKey(1), true, true, {}}, {"local"}).empty());
    REQUIRE(scheduler.placementBlocker(QueueItem{"vm-smoke", makeKey(2), true, true, {}}, both).empty());
    REQUIRE(scheduler.placementBlocker(QueueItem{"vm-smoke", makeKey(2), true, true, {}}, {"local"}).find("cannot run VM jobs") != std::string::npos);
    REQUIRE(scheduler.placementBlocker(QueueItem{"osv-root", makeKey(3), true, true, {}}, both).empty());
    REQUIRE(scheduler.placementBlocker(QueueItem{"osv-root", makeKey(3), true, true, {}}, {"builder"}).find("must run on local") != std::string::npos);
    REQUIRE(scheduler.placementBlocker(QueueItem{"cap-broken", makeKey(4), true, true, {}}, both).find("broken") != std::string::npos);

    std::deque<QueueItem> queue{
        QueueItem{"osv-root", makeKey(3), true, true, {}},
        QueueItem{"vm-smoke", makeKey(2), true, true, {}},
        QueueItem{"big-ram", makeKey(1), true, true, {}},
    };
    const auto builderDecisions = scheduler.determineLaunchTargets(
        queue, {}, {}, "ext4:2", "builder", nullptr, nullptr, 0, nullptr, std::nullopt, t0);
    REQUIRE_EQ(builderDecisions.size(), std::size_t{2});
    REQUIRE_EQ(queue.size(), std::size_t{1});
    REQUIRE_EQ(queue[0].testCaseId, "osv-root");
    REQUIRE(queue[0].waitReasons.at("builder").reason.find("must run on local") != std::string::npos);

    remoteCaps.hostProfile = "fedora-44";
    scheduler.updateRunnerCapabilities("builder", remoteCaps);
    REQUIRE(scheduler.placementBlocker(QueueItem{"big-ram", makeKey(1), true, true, {}}, both).find("host profile mismatch") != std::string::npos);
}

void testCpuListOomCeilingAndMemoryLimits()
{
    REQUIRE_EQ(*parseCpuListCount("0-15\n"), 16);
    REQUIRE_EQ(*parseCpuListCount("0-3,8-11"), 8);
    REQUIRE_EQ(*parseCpuListCount("4"), 1);
    REQUIRE_EQ(*parseCpuListCount("0-3,2-5"), 6);
    REQUIRE(!parseCpuListCount("").has_value());
    REQUIRE(!parseCpuListCount("5-2").has_value());
    REQUIRE(!parseCpuListCount("0,,1").has_value());
    REQUIRE(!parseCpuListCount("abc").has_value());

    TestCase defaultJob;
    defaultJob.id = "default";
    REQUIRE_EQ(effectiveJobMemoryLimit(defaultJob, 16'384 * mib), 16'384 * mib);

    TestCase lowerJob;
    lowerJob.id = "small";
    lowerJob.memoryLimit = 4'096 * mib;
    REQUIRE_EQ(effectiveJobMemoryLimit(lowerJob, 16'384 * mib), 4'096 * mib);

    // A job declaration may lower the standing whole-job limit, never raise it.
    TestCase higherJob;
    higherJob.id = "huge";
    higherJob.memoryLimit = 32'768 * mib;
    REQUIRE_EQ(effectiveJobMemoryLimit(higherJob, 16'384 * mib), 16'384 * mib);
    REQUIRE_EQ(effectiveJobMemoryLimit(higherJob, 65'536 * mib), 32'768 * mib);

    // Whole-job OOM ceiling hit (oom_local > 0 and oom_kill > 0).
    const auto wholeOom = parseFinalUsageReport(
        "started\n"
        "exit-status 137\n"
        "cpu_usec 1200000\n"
        "ram_peak 17179869184\n"
        "ram_current 0\n"
        "oom_local 1\n"
        "oom_kill 2\n"
        "memory_max 17179869184\n"
        "disk 4096\n");
    REQUIRE(wholeOom.started);
    REQUIRE_EQ(*wholeOom.commandStatus, 137);
    REQUIRE(wholeOom.oomCeilingReached());
    REQUIRE_EQ(*wholeOom.memoryMax, std::int64_t{17179869184});

    // Single-test child cgroup OOM (oom_local == 0, oom_kill > 0) must not be reported as whole-job ceiling.
    const auto childOom = parseFinalUsageReport(
        "started\n"
        "exit-status 1\n"
        "oom_local 0\n"
        "oom_kill 1\n"
        "memory_max 17179869184\n");
    REQUIRE(!childOom.oomCeilingReached());

    TempDir dir("cfg-mem-prio");
    const auto cfgPath = dir.path / "config.json";
    writeFile(cfgPath, R"({
        "schema": 1,
        "job_memory_limit_mib": 8192,
        "idle_slice_priority": false
    })");
    CliOptions opts;
    opts.configPath = cfgPath;
    const auto cfg = loadConfig(opts);
    REQUIRE_EQ(cfg.jobMemoryLimitBytes, 8'192 * mib);
    REQUIRE(!cfg.idleSlicePriority);

    // Live resource probe on local host (verifies cpuset.cpus.effective & 3-field disk capacity end-to-end).
    Runner liveLocal;
    liveLocal.init("local", {dir.path.string()}, 80.0f);
    const auto liveRaw = liveLocal.getAvailableRawResources("");
    REQUIRE(liveRaw.cpuCount >= 1);
    REQUIRE(liveRaw.cpu >= 0.0f && liveRaw.cpu <= static_cast<float>(liveRaw.cpuCount));
    REQUIRE(liveRaw.ramTotal > 0);
    REQUIRE(liveRaw.disk.count(dir.path.string()) == 1);
    REQUIRE(liveRaw.disk.at(dir.path.string()).totalBytes > 0);
}

void testZeroTestGuardCertificatesAndOnlyNoProof()
{
    REQUIRE(isExecutingKind("tests"));
    REQUIRE(isExecutingKind("vm"));
    REQUIRE(!isExecutingKind("build"));
    REQUIRE(!isExecutingKind("check"));
    REQUIRE(!isExecutingKind("format"));

    // Empty and non-check/incomplete/skipped-only traces -> 0 executed checks.
    REQUIRE_EQ(countExecutedChecks("").executedChecks, std::size_t{0});
    REQUIRE_EQ(countExecutedChecks(
                   "{\"event\":\"start\",\"key\":\"k1\"}\n"
                   "{\"event\":\"finish\",\"key\":\"k1\",\"outcome\":\"passed\"}\n"
                   "{\"event\":\"start\",\"key\":\"k2\",\"check\":\"test_skip\"}\n"
                   "{\"event\":\"finish\",\"key\":\"k2\",\"outcome\":\"skipped\"}\n"
                   "{\"event\":\"start\",\"key\":\"k3\",\"check\":\"test_interrupted\"}\n"
                   "not-valid-json\n")
                   .executedChecks,
               std::size_t{0});

    const auto mixed = countExecutedChecks(
        "{\"event\":\"start\",\"key\":\"k1\",\"check\":\"crate::t1\"}\n"
        "{\"event\":\"finish\",\"key\":\"k1\",\"outcome\":\"passed\"}\n"
        "{\"event\":\"start\",\"key\":\"k2\",\"check\":\"crate::t2\"}\n"
        "{\"event\":\"finish\",\"key\":\"k2\",\"outcome\":\"failed\"}\n"
        "{\"event\":\"start\",\"key\":\"k3\",\"check\":\"crate::t3\"}\n"
        "{\"event\":\"finish\",\"key\":\"k3\",\"outcome\":\"skipped\"}\n"
        "corrupt\n");
    REQUIRE_EQ(mixed.startedChecks, std::size_t{3});
    REQUIRE_EQ(mixed.executedChecks, std::size_t{2});
    REQUIRE_EQ(mixed.skippedChecks, std::size_t{1});
    REQUIRE_EQ(mixed.invalidLines, std::size_t{1});

    // Certificate forwarding: deduplicates --ro-bind-try, keeps valid env vars, drops unsafe paths.
    const auto certArgs = buildCertificateBwrapArgs({
        {"SSL_CERT_FILE", "/etc/ssl/custom-ca.pem"},
        {"REQUESTS_CA_BUNDLE", "/etc/ssl/custom-ca.pem"},
        {"CURL_CA_BUNDLE", "/etc/ssl/other.pem"},
        {"NODE_EXTRA_CA_CERTS", "../relative/bad.pem"},
        {"UNRELATED_VAR", "/etc/passwd"},
    });
    std::size_t bindCount = 0;
    std::size_t setenvCount = 0;
    for (const auto& arg : certArgs) {
        if (arg == "--ro-bind-try") ++bindCount;
        if (arg == "--setenv") ++setenvCount;
    }
    REQUIRE_EQ(bindCount, std::size_t{2});   // custom-ca.pem once + other.pem once
    REQUIRE_EQ(setenvCount, std::size_t{3}); // SSL_CERT_FILE + REQUESTS_CA_BUNDLE + CURL_CA_BUNDLE

    // A QueueItem narrowed to single tests (onlyTests) must never reuse an existing proof and never record a proof.
    TempDir dir("only-noproof");
    const auto t0 = Clock::time_point{std::chrono::seconds(400)};
    auto raw = makeResources(8.0f, 8, 16'000 * mib, 16'000 * mib, 50'000 * mib);
    Scheduler scheduler;
    scheduler.init(dir.path, {makeKey(42)}, makeManualRunners("local", 100.0f, raw, t0));
    TestCases jobs;
    jobs["unit-suite"] = TestCase{{}, "unit-suite", "tests", "true", ""};
    scheduler.addTestCases(jobs);
    scheduler.recordRun("unit-suite", "local", TestRun{1, 1.0, 200 * mib, 100 * mib, 10 * mib, 5.0, 0});

    QueueItem narrowed{"unit-suite", makeKey(42), true, true, {}};
    narrowed.onlyTests = {"mod::single_test"};
    std::deque<QueueItem> queue{narrowed};
    const auto decisions = scheduler.determineLaunchTargets(
        queue, {}, {}, "ext4:1", "local", nullptr, nullptr, 0, nullptr, std::nullopt, t0);
    REQUIRE_EQ(decisions.size(), std::size_t{1});
    REQUIRE(!decisions[0].allowProofReuse);
    REQUIRE(!decisions[0].recordProof);
    REQUIRE_EQ(decisions[0].onlyTests.size(), std::size_t{1});
    REQUIRE_EQ(decisions[0].onlyTests[0], "mod::single_test");
}

void testSshErrorClassificationAndTailscaleLogin()
{
    const auto tsCheck = classifySshError(
        "# Tailscale SSH requires an additional check.\n"
        "# To authenticate, visit: https://login.tailscale.com/a/abc123def456\n",
        "builder-1");
    REQUIRE(tsCheck.kind == SshFailureKind::TailscaleNeedsLogin);
    REQUIRE_EQ(tsCheck.loginUrl, "https://login.tailscale.com/a/abc123def456");
    REQUIRE(tsCheck.message.find("Tailscale") != std::string::npos);

    const auto tsReauth = classifySshError(
        "Tailscale SSH authentication required at https://login.tailscale.com/c/xyz789.",
        "builder-2");
    REQUIRE(tsReauth.kind == SshFailureKind::TailscaleNeedsLogin);
    REQUIRE_EQ(tsReauth.loginUrl, "https://login.tailscale.com/c/xyz789");

    const auto hostKey = classifySshError("Host key verification failed.\n", "builder-3");
    REQUIRE(hostKey.kind == SshFailureKind::HostKeyFailed);
    REQUIRE(hostKey.loginUrl.empty());

    const auto authFail = classifySshError("Permission denied (publickey).\n", "builder-4");
    REQUIRE(authFail.kind == SshFailureKind::AuthenticationFailed);

    const auto unreachable = classifySshError("ssh: connect to host 10.0.0.5 port 22: Connection timed out\n", "b5");
    REQUIRE(unreachable.kind == SshFailureKind::Unreachable);

    const auto generic = classifySshError("something unexpected happened\n", "b6");
    REQUIRE(generic.kind == SshFailureKind::Other);
}

void testConfigWatcherInotifyAtomicRename()
{
    TempDir dir("cfg-watcher");
    const auto target = dir.path / "gate-runner-servers.json";
    const auto staging = dir.path / ".gate-runner-servers.json.tmp";

    std::mutex mutex;
    std::condition_variable cv;
    int events = 0;

    ConfigWatcher watcher({target}, [&] {
        {
            const std::lock_guard lock(mutex);
            ++events;
        }
        cv.notify_all();
    });
    REQUIRE(watcher.active());

    // Atomic write-temp + rename into watched directory must trigger callback cleanly.
    writeFile(staging, R"({"schema": 1, "servers": []})");
    std::filesystem::rename(staging, target);

    {
        std::unique_lock lock(mutex);
        const bool notified = cv.wait_for(lock, std::chrono::seconds(5), [&] { return events >= 1; });
        REQUIRE(notified);
    }

    // Unrelated file in the same directory must not crash and a second real edit triggers again.
    const int before = events;
    writeFile(target, R"({"schema": 1, "servers": [{"alias": "b1", "enabled": false}]})");
    {
        std::unique_lock lock(mutex);
        const bool notified = cv.wait_for(lock, std::chrono::seconds(5), [&] { return events > before; });
        REQUIRE(notified);
    }
}

void testServiceHotReloadAndPerRunnerDrainResume()
{
    TempDir dir("service-hot-reload");
    const auto cfgPath = dir.path / "config.json";
    const auto serversPath = dir.path / "gate-runner-servers.json";
    const auto mutatorPath = dir.path / "mutator-settings.json";
    const auto wsDir = dir.path / "ws";
    const auto stateDir = dir.path / "state";
    std::filesystem::create_directories(wsDir);
    std::filesystem::create_directories(stateDir);

    writeFile(cfgPath, R"({
        "schema": 1,
        "rediscovery_interval_seconds": 15,
        "local": {"cpu_target_percent": 80}
    })");
    writeFile(serversPath, R"({
        "schema": 1,
        "servers": [
            {"alias": "builder-1", "enabled": true, "cpu_target_percent": 90}
        ]
    })");
    writeFile(mutatorPath, R"({
        "schema": 1,
        "cpu_target_percent": 80
    })");

    CliOptions opts;
    opts.configPath = cfgPath;
    opts.serversConfig = serversPath;
    opts.mutatorSettings = mutatorPath;
    opts.stateDir = stateDir;
    opts.localDisks = {wsDir};
    const Config config = loadConfig(opts);
    REQUIRE_EQ(config.rediscoveryInterval.count(), std::int64_t{15});
    REQUIRE_EQ(config.servers.size(), std::size_t{1});

    const auto t0 = Clock::time_point{std::chrono::seconds(500)};
    auto localRaw = makeResources(8.0f, 8, 16'000 * mib, 16'000 * mib, 50'000 * mib, wsDir.string(), "ext4:1");
    auto remoteRaw = makeResources(16.0f, 16, 32'000 * mib, 32'000 * mib, 100'000 * mib, "/remote-ws", "ext4:2");

    SampledRunners runners;
    runners.push_back(makeManualSampler("local", 80.0f, localRaw, t0, std::chrono::milliseconds(50)));
    runners.push_back(makeManualSampler("builder-1", 90.0f, remoteRaw, t0, std::chrono::milliseconds(50)));

    Scheduler scheduler;
    scheduler.init(config.historyPath, {}, std::move(runners));
    std::map<std::string, RunnerSettings> runnerConfigs{
        {"local", config.local},
        {"builder-1", config.servers[0]},
    };
    std::map<std::string, std::unique_ptr<CpuSlice>> slices;
    auto wakeup = std::make_shared<ExecutionWakeup>();
    Service service(config, runnerConfigs, scheduler, slices, wakeup, opts, "sdsjobs", {}, false);
    ScopedServiceLoop loop(service);

    const auto findMachine = [](const nlohmann::json& status, const std::string& name) -> nlohmann::json {
        for (const auto& m : status.at("machines")) {
            if (m.at("runner").get<std::string>() == name) {
                return m;
            }
        }
        return nullptr;
    };

    const auto s0 = service.answer({{"command", "status"}}, nullptr);
    REQUIRE_EQ(findMachine(s0, "local").at("state").get<std::string>(), "online");
    REQUIRE_EQ(findMachine(s0, "builder-1").at("state").get<std::string>(), "online");

    const auto drainLocal = service.answer({{"command", "drain"}, {"runner", "local"}}, nullptr);
    REQUIRE(drainLocal.contains("error"));

    const auto drainB1 = service.answer({{"command", "drain"}, {"runner", "builder-1"}}, nullptr);
    REQUIRE(!drainB1.contains("error"));
    REQUIRE_EQ(drainB1.at("state").get<std::string>(), "disabled");
    REQUIRE(!scheduler.hasRunner("builder-1"));
    const auto s1 = service.answer({{"command", "status"}}, nullptr);
    REQUIRE_EQ(findMachine(s1, "builder-1").at("state").get<std::string>(), "disabled");

    // Resume transitions builder-1 to offline (ready for re-discovery).
    const auto resumeB1 = service.answer({{"command", "resume"}, {"runner", "builder-1"}}, nullptr);
    REQUIRE(!resumeB1.contains("error"));
    REQUIRE_EQ(resumeB1.at("state").get<std::string>(), "offline");

    writeFile(mutatorPath, R"({"schema": 1, "cpu_target_percent": 65})");
    writeFile(serversPath, R"({
        "schema": 1,
        "servers": [
            {"alias": "builder-1", "enabled": false, "cpu_target_percent": 90},
            {"alias": "builder-2", "enabled": false, "cpu_target_percent": 75}
        ]
    })");
    const auto reloadOk = service.answer({{"command", "reload"}}, nullptr);
    REQUIRE(!reloadOk.contains("error"));
    REQUIRE_EQ(reloadOk.at("local_cpu_percent").get<double>(), 65.0);
    REQUIRE_EQ(reloadOk.at("servers").get<std::size_t>(), std::size_t{2});
    REQUIRE_NEAR(scheduler.cpuLimit("local"), 8.0 * 0.65, 1e-3);

    const auto s2 = service.answer({{"command", "status"}}, nullptr);
    REQUIRE_EQ(findMachine(s2, "builder-1").at("state").get<std::string>(), "disabled");
    REQUIRE_EQ(findMachine(s2, "builder-2").at("state").get<std::string>(), "disabled");

    const auto resumeDisabled = service.answer({{"command", "resume"}, {"runner", "builder-2"}}, nullptr);
    REQUIRE(resumeDisabled.contains("error"));

    writeFile(serversPath, "{ this is invalid json");
    const auto reloadBad = service.answer({{"command", "reload"}}, nullptr);
    REQUIRE(reloadBad.contains("error"));
    REQUIRE_NEAR(scheduler.cpuLimit("local"), 8.0 * 0.65, 1e-3);
    const auto s3 = service.answer({{"command", "status"}}, nullptr);
    REQUIRE(!findMachine(s3, "builder-2").is_null());

    REQUIRE(loop.drain().value("done", false));
}

void testPriorityCategoryAndPeerUidCheck()
{
    // Variable-length PriorityKey comparisons with 0-padding:
    // shorter prefix wins for negative row paths, while positive boosts beat [0].
    const PriorityKey zero{};
    const PriorityKey zeroLong(std::vector<std::int64_t>{0, 0, 0});
    REQUIRE(zero == zeroLong);
    const PriorityKey highBoost(std::vector<std::int64_t>{0, 100, -1});
    const PriorityKey mergeMgr(std::vector<std::int64_t>{0, 50});
    const PriorityKey parent(std::vector<std::int64_t>{0, 0, -19});
    const PriorityKey childA(std::vector<std::int64_t>{0, 0, -19, -20});
    const PriorityKey subCoordB(std::vector<std::int64_t>{0, 0, -19, -21});
    const PriorityKey grandChildB1(std::vector<std::int64_t>{0, 0, -19, -21, -22});
    const PriorityKey lowerRow(std::vector<std::int64_t>{0, 0, -39});
    const PriorityKey appRebuild(std::vector<std::int64_t>{0, -50});
    const PriorityKey hunt(std::vector<std::int64_t>{0, -200});

    REQUIRE(highBoost > mergeMgr);
    REQUIRE(mergeMgr > zero);
    REQUIRE(zero > parent);
    REQUIRE(parent > childA);
    REQUIRE(childA > subCoordB);
    REQUIRE(subCoordB > grandChildB1);
    REQUIRE(grandChildB1 > lowerRow);
    REQUIRE(lowerRow > appRebuild);
    REQUIRE(appRebuild > hunt);

    REQUIRE_EQ(*parsePriorityKey("0,100,-1"), highBoost);
    REQUIRE_EQ(*parsePriorityKey("[0, 100, -1]"), highBoost);
    REQUIRE_EQ(*parsePriorityKey("[]"), zero);
    REQUIRE_EQ(formatPriorityKey(highBoost), "0,100,-1");
    REQUIRE(!parsePriorityKey("").has_value());
    REQUIRE(!parsePriorityKey("1,,2").has_value());
    REQUIRE(!parsePriorityKey("unknown").has_value());
    REQUIRE(!parsePriorityKeyJson(nlohmann::json("bad")).has_value());
    REQUIRE(!parsePriorityKeyJson(nlohmann::json(true)).has_value());
    REQUIRE(!parsePriorityKeyJson(nlohmann::json(std::vector<int>(33, 1))).has_value());
    REQUIRE_EQ(*parsePriorityKeyJson(nlohmann::json(42)), PriorityKey(42));
    REQUIRE_EQ(*parsePriorityKeyJson(nlohmann::json::array({0, 100, -1})), highBoost);
    REQUIRE_EQ(*parsePriorityKeyJson(nlohmann::json::array()), zero);

    int fds[2]{-1, -1};
    REQUIRE_EQ(socketpair(AF_UNIX, SOCK_STREAM, 0, fds), 0);
    const FileDescriptor a(fds[0]);
    const FileDescriptor b(fds[1]);
    const uid_t myUid = geteuid();
    REQUIRE(verifyPeerUid(a.get(), myUid));
    REQUIRE(!verifyPeerUid(a.get(), myUid + 1));
}

void testServiceCategoriesBatchPrioritizeAndReplacementScoping()
{
    SimulatedServiceFixture f("service-cat-replace", Clock::time_point{std::chrono::seconds(600)}, 1);
    const auto repo1 = f.root / "repo1";
    const auto repo2 = f.root / "repo2";

    const auto makeTwoCommitRepo = [&](const std::filesystem::path& repo) {
        initGitRepo(repo, true);
        writeSimpleJobDefs(repo, {{{"id", "j1"}, {"kind", "tests"}, {"command", "true"}}});
        writeFile(repo / "tjm.json", R"({"f.txt": {"jobs": ["j1"]}})");
        writeFile(repo / "f.txt", "base\n");
        const auto base = commitAll(repo, "base");
        writeFile(repo / "f.txt", "changed\n");
        commitAll(repo, "change");
        return base;
    };
    const auto base1 = makeTwoCommitRepo(repo1);
    const auto base2 = makeTwoCommitRepo(repo2);

    // Provide a manual CpuSlice with 0 free CPU so active requests stay queued deterministically without spawning units.
    f.addRunner("local", RunnerOpts{}.cpu(0.0f, 8, 80.0f).disk(50'000 * mib, "ext4:1").slice(8.0).sampleAt({}, std::chrono::milliseconds(50)));
    f.addJob("j1");
    f.start({}, false);
    f.recordRun("j1", "local", 2.0, 30.0, 200 * mib, 100 * mib, 10 * mib);
    ScopedServiceLoop loop(*f.service);
    auto& service = *f.service;

    const auto huntPrio = nlohmann::json::array({0, -200});
    const auto normalPrio = nlohmann::json::array({0, 0, -1});
    const auto priorityChat = nlohmann::json::array({0, 100, -1});

    const auto r1 = service.answer({{"command", "submit"}, {"worktree", repo1.string()}, {"base", base1},
                                    {"priority", huntPrio}, {"queue", "main"}}, nullptr);
    REQUIRE(!r1.contains("error"));
    REQUIRE_EQ(r1.at("id").get<std::uint64_t>(), std::uint64_t{1});
    REQUIRE_EQ(r1.at("state").get<std::string>(), "active");
    REQUIRE_EQ(r1.at("priority"), huntPrio);
    REQUIRE(!r1.contains("category"));

    const auto r2 = service.answer({{"command", "submit"}, {"worktree", repo1.string()}, {"base", base1},
                                    {"priority", huntPrio}, {"queue", "main"}}, nullptr);
    REQUIRE_EQ(r2.at("id").get<std::uint64_t>(), std::uint64_t{2});
    REQUIRE_EQ(r2.at("state").get<std::string>(), "waiting");

    const auto r3 = service.answer({{"command", "submit"}, {"worktree", repo1.string()}, {"base", base1},
                                    {"priority", huntPrio}, {"queue", "main"}, {"replaceable", false}}, nullptr);
    REQUIRE_EQ(r3.at("id").get<std::uint64_t>(), std::uint64_t{3});
    REQUIRE_EQ(r3.at("state").get<std::string>(), "waiting");
    REQUIRE(!r3.contains("replaced"));
    REQUIRE_EQ(service.answer({{"command", "status"}, {"id", 2}}, nullptr).at("state").get<std::string>(), "waiting");

    const auto r4 = service.answer({{"command", "submit"}, {"worktree", repo1.string()}, {"base", base1},
                                    {"priority", huntPrio}, {"queue", "main"}}, nullptr);
    REQUIRE_EQ(r4.at("id").get<std::uint64_t>(), std::uint64_t{4});
    REQUIRE_EQ(r4.at("replaced").get<std::uint64_t>(), std::uint64_t{2});
    REQUIRE_EQ(service.answer({{"command", "status"}, {"id", 2}}, nullptr).at("state").get<std::string>(), "replaced");
    REQUIRE_EQ(service.answer({{"command", "status"}, {"id", 3}}, nullptr).at("state").get<std::string>(), "waiting");

    const auto r5 = service.answer({{"command", "submit"}, {"worktree", repo2.string()}, {"base", base2},
                                    {"priority", huntPrio}, {"queue", "main"}, {"replace_key", "custom:a"}}, nullptr);
    const auto r6 = service.answer({{"command", "submit"}, {"worktree", repo2.string()}, {"base", base2},
                                    {"priority", huntPrio}, {"queue", "main"}, {"replace_key", "custom:a"}}, nullptr);
    REQUIRE_EQ(r6.at("replaced").get<std::uint64_t>(), r5.at("id").get<std::uint64_t>());

    const auto r7 = service.answer({{"command", "submit"}, {"worktree", repo2.string()}, {"base", base2},
                                    {"priority", normalPrio}, {"queue", "main"}, {"replaceable", false}}, nullptr);
    REQUIRE_EQ(r7.at("state").get<std::string>(), "active");
    REQUIRE_EQ(r7.at("priority"), normalPrio);

    const auto prio = service.answer({{"command", "prioritize"},
                                      {"updates", nlohmann::json::array({
                                          {{"id", 3}, {"queue", "main"}, {"priority", priorityChat}},
                                          {{"id", 4}, {"priority", -5}}
                                      })}}, nullptr);
    REQUIRE(!prio.contains("error"));
    REQUIRE_EQ(prio.at("changed").size(), std::size_t{2});
    const auto s3 = service.answer({{"command", "status"}, {"id", 3}}, nullptr);
    REQUIRE(!s3.contains("category"));
    REQUIRE_EQ(s3.at("queue").get<std::string>(), "main");
    REQUIRE_EQ(s3.at("priority"), priorityChat);
    REQUIRE_EQ(s3.at("state").get<std::string>(), "active");
    const auto s4 = service.answer({{"command", "status"}, {"id", 4}}, nullptr);
    REQUIRE_EQ(s4.at("priority"), nlohmann::json::array({-5}));

    // 8. `prioritize --top` keeps an already-strictly-highest request as-is, and bumps a lower
    //    request's slot 0 above the highest slot 0 in the same queue (max slot 0 is 0 -> [1]).
    const auto topAlready = service.answer({{"command", "prioritize"}, {"top", 3}}, nullptr);
    REQUIRE(!topAlready.contains("error"));
    REQUIRE_EQ(service.answer({{"command", "status"}, {"id", 3}}, nullptr).at("priority"), priorityChat);
    const auto topRes = service.answer({{"command", "prioritize"}, {"top", 4}}, nullptr);
    REQUIRE(!topRes.contains("error"));
    const auto s4Top = service.answer({{"command", "status"}, {"id", 4}}, nullptr);
    REQUIRE_EQ(s4Top.at("priority"), nlohmann::json::array({1}));

    const auto overall = service.answer({{"command", "status"}}, nullptr);
    const auto& feats = overall.at("features");
    REQUIRE(std::find(feats.begin(), feats.end(), "priority_tuples") != feats.end());

    // 10. A client from before the queues were renamed names a request's queue in `kLegacyQueueField`: its
    //     submit runs in that queue, its prioritize moves the request, and a message naming both takes "queue".
    const auto legacy = service.answer({{"command", "submit"}, {"worktree", repo2.string()}, {"base", base2},
                                        {"priority", normalPrio}, {kLegacyQueueField, "side"},
                                        {"replaceable", false}}, nullptr);
    REQUIRE(!legacy.contains("error"));
    const auto legacyId = legacy.at("id").get<std::uint64_t>();
    const auto legacyStatus = service.answer({{"command", "status"}, {"id", legacyId}}, nullptr);
    REQUIRE_EQ(legacyStatus.at("queue").get<std::string>(), "side");
    REQUIRE(!legacyStatus.contains(kLegacyQueueField));
    const auto moved = service.answer({{"command", "prioritize"},
                                       {"updates", nlohmann::json::array({
                                           {{"id", legacyId}, {kLegacyQueueField, "main"}}
                                       })}}, nullptr);
    REQUIRE(!moved.contains("error"));
    REQUIRE_EQ(service.answer({{"command", "status"}, {"id", legacyId}}, nullptr).at("queue").get<std::string>(),
               "main");
    const auto both = service.answer({{"command", "prioritize"},
                                      {"updates", nlohmann::json::array({
                                          {{"id", legacyId}, {"queue", "side"}, {kLegacyQueueField, "main"}}
                                      })}}, nullptr);
    REQUIRE(!both.contains("error"));
    REQUIRE_EQ(service.answer({{"command", "status"}, {"id", legacyId}}, nullptr).at("queue").get<std::string>(),
               "side");
    const auto refused = service.answer({{"command", "submit"}, {"worktree", repo2.string()}, {"base", base2},
                                         {"priority", normalPrio}, {kLegacyQueueField, "../bad queue!"},
                                         {"replaceable", false}}, nullptr);
    REQUIRE(refused.contains("error"));

    REQUIRE(loop.drain().value("done", false));
}

void testExplicitJobsProofRulesFocusRepeatAndContentionSeed()
{
    TempDir dir("explicit-jobs");
    const auto repo = dir.path / "repo";
    initGitRepo(repo, true);
    writeSimpleJobDefs(repo, {
        {{"id", "build-app"}, {"kind", "build"}, {"command", "true"}, {"skip_hashing", true}},
        {{"id", "tests-app"}, {"kind", "tests"}, {"command", "true"}, {"depends_on", {"build-app"}}},
        {{"id", "tests-other"}, {"kind", "tests"}, {"command", "true"}},
    });
    writeFile(repo / "tjm.json", R"({
        "a.txt": {"jobs": ["build-app", "tests-app"]},
        "b.txt": {"jobs": ["tests-other"]}
    })");
    writeFile(repo / "a.txt", "v1\n");
    writeFile(repo / "b.txt", "v1\n");
    const auto head = commitAll(repo, "init");

    // 1. Explicit --jobs tests-app on clean commit (even with no diff and an existing proof for tests-app):
    //    - pulls in build-app dependency + tests-app (not tests-other)
    //    - tests-app has allowProofReuse=false (always runs) and recordProof=true (clean full job writes proof)
    SelectionOptions probeOpts;
    probeOpts.explicitJobs = {"tests-app"};
    TestCases casesA;
    const auto itemsA = getTestsToRun("", repo.string(), {}, {}, &casesA, nullptr, probeOpts);
    REQUIRE_EQ(itemsA.size(), std::size_t{2});
    REQUIRE_EQ(itemsA[0].testCaseId, "build-app");
    REQUIRE_EQ(itemsA[1].testCaseId, "tests-app");
    REQUIRE(!itemsA[1].allowProofReuse);
    REQUIRE(itemsA[1].recordProof);
    REQUIRE(itemsA[1].recordHistory);

    const Proofs existingProofs{itemsA[1].jobKey};
    const auto itemsWithProof = getTestsToRun("", repo.string(), {}, existingProofs, nullptr, nullptr, probeOpts);
    REQUIRE_EQ(itemsWithProof.size(), std::size_t{2});
    REQUIRE_EQ(itemsWithProof[1].testCaseId, "tests-app");
    REQUIRE(!itemsWithProof[1].allowProofReuse);
    REQUIRE(itemsWithProof[1].recordProof);

    SelectionOptions noProofOpts = probeOpts;
    noProofOpts.recordProofs = false;
    const auto itemsNoProof = getTestsToRun("", repo.string(), {}, {}, nullptr, nullptr, noProofOpts);
    REQUIRE(!itemsNoProof[1].recordProof);
    REQUIRE(itemsNoProof[1].recordHistory);

    // 3. --focus or --only disables proof reuse, proof recording, and history recording on target job,
    //    while leaving the build-app prerequisite un-narrowed with history recording intact.
    SelectionOptions focusOpts = probeOpts;
    focusOpts.focusTests = {"crate::mod::test_one"};
    const auto itemsFocus = getTestsToRun("", repo.string(), {}, {}, nullptr, nullptr, focusOpts);
    REQUIRE_EQ(itemsFocus.size(), std::size_t{2});
    REQUIRE(itemsFocus[0].focusTests.empty());
    REQUIRE(itemsFocus[0].recordHistory);
    REQUIRE_EQ(itemsFocus[1].focusTests.size(), std::size_t{1});
    REQUIRE(!itemsFocus[1].allowProofReuse);
    REQUIRE(!itemsFocus[1].recordProof);
    REQUIRE(!itemsFocus[1].recordHistory);

    // 4. --repeat 3 --contention-seed 42: build-app runs once, tests-app expands to tests-app#1..#3 with distinct
    //    keys and distinct deterministic contention seeds, and schedules cleanly through Scheduler.
    SelectionOptions repOpts = probeOpts;
    repOpts.repeat = 3;
    repOpts.contentionSeed = 42;
    repOpts.extraEnv = {{"RUST_BACKTRACE", "1"}};
    const auto req = makeRequest(1, repo.string(), head, {}, {}, repOpts);
    REQUIRE_EQ(req.queue.size(), std::size_t{4}); // 1 build + 3 repeats
    REQUIRE_EQ(req.testCases.size(), std::size_t{2}); // shared TestCase for all 3 repeats
    REQUIRE_EQ(req.jobs.size(), std::size_t{4});
    REQUIRE_EQ(req.queue[0].effectiveId(), "build-app");
    REQUIRE(!req.queue[0].contentionSeed.has_value());
    REQUIRE_EQ(req.queue[1].effectiveId(), "tests-app#1");
    REQUIRE_EQ(req.queue[2].effectiveId(), "tests-app#2");
    REQUIRE_EQ(req.queue[3].effectiveId(), "tests-app#3");
    REQUIRE_EQ(req.queue[1].testCaseId, "tests-app");
    REQUIRE_EQ(*req.queue[1].contentionSeed, std::uint64_t{42});
    REQUIRE(*req.queue[2].contentionSeed != *req.queue[1].contentionSeed);
    REQUIRE(*req.queue[3].contentionSeed != *req.queue[2].contentionSeed);
    REQUIRE(req.queue[1].jobKey != req.queue[2].jobKey);
    REQUIRE(req.queue[2].jobKey != req.queue[3].jobKey);
    REQUIRE(!req.queue[1].recordProof);
    REQUIRE_EQ(req.queue[1].extraEnv.at("RUST_BACKTRACE"), "1");

    const auto t0 = Clock::time_point{std::chrono::seconds(700)};
    auto raw = makeResources(8.0f, 8, 16'000 * mib, 16'000 * mib, 50'000 * mib);
    Scheduler scheduler;
    scheduler.init(dir.path / "hist", {}, makeManualRunners("local", 100.0f, raw, t0));
    scheduler.addTestCases(req.testCases);
    scheduler.recordRun("tests-app", "local", TestRun{1, 1.0, 200 * mib, 100 * mib, 10 * mib, 5.0, 0});
    auto q = req.queue;
    scheduler.prioritizeQueue(q);
    q.pop_front();
    CompletedJobsByRunner completed{{"local", {req.queue[0].jobKey}}};
    const auto decisions = scheduler.determineLaunchTargets(
        q, completed, {}, "ext4:1", "local", nullptr, nullptr, 0, nullptr, std::nullopt, t0);
    REQUIRE_EQ(decisions.size(), std::size_t{3});
    REQUIRE_EQ(decisions[0].effectiveId(), "tests-app#1");
    REQUIRE_EQ(decisions[1].effectiveId(), "tests-app#2");
    REQUIRE_EQ(decisions[2].effectiveId(), "tests-app#3");
    REQUIRE_EQ(*decisions[0].contentionSeed, std::uint64_t{42});

    SelectionOptions badJob;
    badJob.explicitJobs = {"does-not-exist"};
    REQUIRE_THROWS(getTestsToRun("", repo.string(), {}, {}, nullptr, nullptr, badJob), std::runtime_error);
    REQUIRE(validExtraEnvName("RUST_BACKTRACE"));
    REQUIRE(!validExtraEnvName("SEEDDESK_COMPONENT_STORE"));
    REQUIRE(!validExtraEnvName("SEEDDESK_COMPONENT_STORE_READ_ONLY"));
    REQUIRE(!validExtraEnvName("SEEDDESK_HOST_TARGET_DIRECTORY"));
    REQUIRE(!validExtraEnvName("SEEDDESK_HOST_APP_TARGETS_DIRECTORY"));
    REQUIRE(!validExtraEnvName("SEEDDESK_TEST_FAILURE_EVIDENCE"));
    REQUIRE_EQ(std::string(hostTargetEnvironment), std::string("SEEDDESK_HOST_TARGET_DIRECTORY"));
    // Every job is told, as its machine names it, the very folder its checkout's target is bound from, every
    // symlink on its way resolved: the name its links into a compiler store are recorded by, which the store's
    // collector binds.
    {
        const auto mounts = checkoutTargetMounts("/srv/disk-link/sds-execution-x1/data",
                                                 "/data/disk-b/sds-execution-x1/data/target");
        const auto bind = std::find(mounts.begin(), mounts.end(), std::string("--bind"));
        REQUIRE(bind != mounts.end() && std::distance(bind, mounts.end()) >= 3);
        REQUIRE_EQ(*(bind + 1), std::string("/srv/disk-link/sds-execution-x1/data/target"));
        REQUIRE_EQ(*(bind + 2), std::string("/mnt/sds/worktree/target"));
        const auto setenv = std::find(mounts.begin(), mounts.end(), std::string("--setenv"));
        REQUIRE(setenv != mounts.end() && std::distance(setenv, mounts.end()) >= 3);
        REQUIRE_EQ(*(setenv + 1), std::string(hostTargetEnvironment));
        REQUIRE_EQ(*(setenv + 2), std::string("/data/disk-b/sds-execution-x1/data/target"));
    }
    // The run's app targets likewise: each app's fresh target is bound from the folder the variable names, as the
    // machine names it with every symlink resolved, followed by the app's name.
    {
        const std::string job = "/srv/disk-link/sds-execution-x1/data/runs/r7";
        const std::string hostJob = "/data/disk-b/sds-execution-x1/data/runs/r7";
        const auto mounts = runAppTargetMounts(job, hostJob, {"calculator", "notes"});
        REQUIRE((mounts == std::vector<std::string>{
                               "--setenv", "SEEDDESK_HOST_APP_TARGETS_DIRECTORY", hostJob + "/app-targets",
                               "--bind", job + "/app-targets/calculator", "/mnt/sds/worktree/apps/calculator/target",
                               "--bind", job + "/app-targets/notes", "/mnt/sds/worktree/apps/notes/target"}));
        REQUIRE_EQ(std::string(hostAppTargetsEnvironment), std::string("SEEDDESK_HOST_APP_TARGETS_DIRECTORY"));
    }
    // The folder executeRun makes a run in, and the one its variable names: the same folder, the second by its
    // resolved name, for a workspace on a disk reached through a symlink.
    {
        TempDir disks("run-folder");
        std::filesystem::create_directories(disks.path / "real/sds-execution-r1/data/target");
        std::filesystem::create_directory_symlink(disks.path / "real", disks.path / "link");
        auto workspace = Workspace::makeSimulatedForTest("local", disks.path / "link/sds-execution-r1");
        workspace->hostTarget =
            std::filesystem::canonical(disks.path / "link/sds-execution-r1/data/target").string();
        const auto run = runFolderOf(*workspace, "r7");
        REQUIRE_EQ(run.path, (workspace->data() / "runs" / "r7").string());
        std::filesystem::create_directories(run.path + "/app-targets/calculator");
        REQUIRE_EQ(std::filesystem::canonical(run.path).string(), run.host);
        REQUIRE(run.host.find("/link/") == std::string::npos);
        const auto mounts = runAppTargetMounts(run.path, run.host, {"calculator"});
        REQUIRE_EQ(mounts.at(2), run.host + "/app-targets");
        REQUIRE_EQ(mounts.at(4), run.path + "/app-targets/calculator");
        REQUIRE_EQ(std::filesystem::canonical(mounts.at(4)).string(), mounts.at(2) + "/calculator");
        // A workspace that named no resolved target is named as it is made.
        workspace->hostTarget.clear();
        REQUIRE_EQ(runFolderOf(*workspace, "r7").host, run.path);
    }
    REQUIRE(!validExtraEnvName("PATH"));
    REQUIRE(!validExtraEnvName("1BAD"));
}

void testDirtyOverlayCaptureAndDirtySubmitSelection()
{
    TempDir dir("dirty-overlay");
    const auto repo = dir.path / "repo";
    const auto target = dir.path / "target";
    std::filesystem::create_directories(target);
    initGitRepo(repo, true);
    writeSimpleJobDefs(repo, {
        {{"id", "tests-a"}, {"kind", "tests"}, {"command", "true"}},
        {{"id", "tests-b"}, {"kind", "tests"}, {"command", "true"}},
    });
    writeFile(repo / "tjm.json", R"({
        "a.txt": {"jobs": ["tests-a"]},
        "b.txt": {"jobs": ["tests-b"]},
        "c.txt": {"jobs": ["tests-a"]}
    })");
    writeFile(repo / "a.txt", "orig-a\n");
    writeFile(repo / "b.txt", "orig-b\n");
    writeFile(repo / "c.txt", "orig-c\n");
    const auto base = commitAll(repo, "init");

    writeFile(repo / "a.txt", "modified-a\n");
    std::filesystem::remove(repo / "c.txt");
    writeFile(repo / "u.txt", "untracked-u\n");

    REQUIRE_THROWS(getTestsToRun(base, repo.string(), {}), std::runtime_error);

    SelectionOptions dirtyOpts;
    dirtyOpts.dirty = true;
    const auto items = getTestsToRun(base, repo.string(), {}, {}, nullptr, nullptr, dirtyOpts);
    REQUIRE_EQ(items.size(), std::size_t{1});
    REQUIRE_EQ(items[0].testCaseId, "tests-a");
    REQUIRE(!items[0].allowProofReuse);
    REQUIRE(!items[0].recordProof);
    REQUIRE(items[0].recordHistory);
    REQUIRE(items[0].dirtyRun);

    SelectionOptions dirtyOnlyOpts = dirtyOpts;
    dirtyOnlyOpts.explicitJobs = {"tests-a"};
    dirtyOnlyOpts.onlyTests = {"subset"};
    const auto narrowedDirty = getTestsToRun(base, repo.string(), {}, {}, nullptr, nullptr, dirtyOnlyOpts);
    REQUIRE_EQ(narrowedDirty.size(), std::size_t{1});
    REQUIRE(!narrowedDirty[0].recordHistory);

    // 3. Keep each preparation's input alive across a lost runner, reassignment and cancellation.
    auto req = std::make_shared<Request>(makeRequest(1, repo.string(), base, {}, {}, dirtyOpts));
    REQUIRE(req->dirty);
    REQUIRE(req->dirtyOverlays->count("") == 1);
    const std::weak_ptr<const DirtyOverlays> captured = req->dirtyOverlays;
    std::vector<std::shared_ptr<const DirtyOverlays>> preparations;
    SimulatedServiceFixture f("dirty-runners");
    f.addRunner("local");
    f.addRunner("remote-1", RunnerOpts{}.configOnly());
    f.start();
    f.recordRunOnAll("tests-a", 1.0, 5.0);
    f.installSimulatedHooks([&](const Request& request, const std::string& runner, const LocalExecutionDisk&) {
        preparations.push_back(request.dirtyOverlays);
        return Workspace::makeSimulatedForTest(runner, f.root / ("prep-" + runner));
    });
    f.service->submitPreparedForTest(req);
    f.service->stepForTest();
    REQUIRE_EQ(f.started.size(), std::size_t{1});
    REQUIRE_EQ(preparations.size(), std::size_t{1});
    REQUIRE(preparations.front() == captured.lock());

    writeFile(repo / "a.txt", "changed after capture\n");
    RunResult lost;
    lost.runId = f.started.front().run.id;
    lost.lost = true;
    lost.error = "simulated SSH drop";
    f.service->completeRunForTest(lost);
    f.service->stepForTest();
    REQUIRE_EQ(f.started.size(), std::size_t{2});
    REQUIRE(f.started.front().runnerId != f.started.back().runnerId);
    REQUIRE_EQ(preparations.size(), std::size_t{2});
    REQUIRE(preparations.back() == preparations.front());

    f.service->commandForTest({{"command", "cancel"}, {"id", req->id}});
    f.completeFail(f.started.back().run.id, 143);
    f.service->stepForTest();
    REQUIRE(req->state == RequestState::Cancelled);
    REQUIRE(req->dirtyOverlays->empty());

    // The replacement still unpacks the original bytes and deletions after the request released its share.
    runCheckedGit(dir.path, {"clone", "-q", repo.string(), target.string()});
    applyDirtyOverlay(Host("local"), target.string(), preparations.back()->at(""), nestedSandboxAllowed());
    REQUIRE_EQ(readFile(target / "a.txt"), "modified-a\n");
    REQUIRE_EQ(readFile(target / "b.txt"), "orig-b\n");
    REQUIRE(!std::filesystem::exists(target / "c.txt"));
    REQUIRE_EQ(readFile(target / "u.txt"), "untracked-u\n");
    preparations.clear();
    REQUIRE(captured.expired());
}

void testAdHocRunRequestAndServiceIntegration()
{
    TempDir dir("adhoc-run");
    const auto repo = dir.path / "repo";
    const auto sub = repo / "sub" / "nested";
    const auto plainDir = dir.path / "plain";
    std::filesystem::create_directories(sub);
    std::filesystem::create_directories(plainDir);

    initGitRepo(repo, true);
    writeSimpleJobDefs(repo, {{{"id", "j1"}, {"kind", "tests"}, {"command", "true"}}});
    writeFile(repo / "tjm.json", R"({"f.txt": {"jobs": ["j1"]}})");
    writeFile(repo / "f.txt", "v1\n");
    writeFile(sub / "tool.sh", "#!/bin/sh\necho hi\n");
    const auto base = commitAll(repo, "init");
    writeFile(repo / "f.txt", "v2\n");
    commitAll(repo, "v2");
    writeFile(sub / "extra.txt", "dirty-sub\n");

    AdHocRunOptions gitOpts;
    gitOpts.workdir = sub.string();
    gitOpts.command = "sh tool.sh";
    gitOpts.kind = "vm";
    gitOpts.label = "vm-focused";
    gitOpts.dirty = true;
    gitOpts.localOnly = true;
    gitOpts.memoryLimitBytes = 4096 * mib;
    gitOpts.cacheName = "cargo-check";
    gitOpts.extraEnv = {{"MY_VAR", "ok"}};
    const auto gitReq = makeAdHocRequest(7, gitOpts);
    REQUIRE(gitReq.adHoc);
    REQUIRE(gitReq.dirty);
    REQUIRE_EQ(gitReq.cacheName, "cargo-check");
    REQUIRE_EQ(gitReq.checkouts.size(), std::size_t{1});
    REQUIRE_EQ(gitReq.queue.size(), std::size_t{1});
    REQUIRE(!gitReq.queue[0].allowProofReuse);
    REQUIRE(!gitReq.queue[0].recordProof);
    REQUIRE(!gitReq.queue[0].recordHistory);
    REQUIRE_EQ(gitReq.queue[0].extraEnv.at("MY_VAR"), "ok");
    const auto& tc = gitReq.testCases.at("vm-focused");
    REQUIRE(tc.adHoc);
    REQUIRE(tc.localOnly);
    REQUIRE_EQ(tc.kind, "vm");
    REQUIRE_EQ(tc.subdir, "sub/nested");
    REQUIRE_EQ(tc.cacheName, "cargo-check");
    REQUIRE_EQ(tc.memoryLimit, 4096 * mib);
    REQUIRE(gitReq.dirtyOverlays->count("") == 1);

    writeFile(plainDir / "hello.txt", "world\n");
    AdHocRunOptions plainOpts;
    plainOpts.workdir = plainDir.string();
    plainOpts.command = "cat hello.txt";
    plainOpts.label = "plain-check";
    const auto plainReq = makeAdHocRequest(8, plainOpts);
    REQUIRE(plainReq.adHoc);
    REQUIRE(plainReq.dirty);
    REQUIRE(plainReq.checkouts.empty());
    REQUIRE(plainReq.dirtyOverlays->count("") == 1);
    const auto unpacked = dir.path / "unpacked";
    std::filesystem::create_directories(unpacked);
    applyDirtyOverlay(Host("local"), unpacked.string(), plainReq.dirtyOverlays->at(""), nestedSandboxAllowed());
    REQUIRE_EQ(readFile(unpacked / "hello.txt"), "world\n");

    REQUIRE(validCacheName("cargo-clippy_1.0"));
    REQUIRE(!validCacheName("../escape"));
    REQUIRE(!validCacheName("-bad"));
    REQUIRE(validRelativeSubpath("a/b/c.txt"));
    REQUIRE(!validRelativeSubpath("/abs"));
    REQUIRE(!validRelativeSubpath("a/../b"));
    for (const char* ok : {"target", "target/release", ".artifacts", ".artifacts/a"}) {
        REQUIRE(validExportPath(ok));
    }
    for (const char* bad : {"", ".git", "commondir", "source/x", "targets", "target2/x", ".artifacts2",
                            "target/../.git", "/target", "apps/x/target"}) {
        REQUIRE(!validExportPath(bad));
    }
    AdHocRunOptions badKind = plainOpts;
    badKind.kind = "bogus";
    REQUIRE_THROWS(makeAdHocRequest(9, badKind), std::runtime_error);
    AdHocRunOptions badCache = plainOpts;
    badCache.cacheName = "../bad";
    REQUIRE_THROWS(makeAdHocRequest(10, badCache), std::runtime_error);

    // 3b. A run of a commit stands for that commit of the folder's repository, never for what is checked out or
    // changed there; a commit the repository lacks, or a folder in no planned tree, is refused.
    AdHocRunOptions commitOpts = gitOpts;
    commitOpts.dirty = false;
    commitOpts.commit = base;
    const auto commitReq = makeAdHocRequest(11, commitOpts);
    REQUIRE(!commitReq.dirty);
    REQUIRE(commitReq.dirtyOverlays->empty());
    REQUIRE_EQ(commitReq.base, base);
    REQUIRE_EQ(commitReq.checkouts.size(), std::size_t{1});
    REQUIRE_EQ(commitReq.checkouts[0].head, base);
    REQUIRE(commitReq.checkouts[0].pinnedCommit);
    REQUIRE_EQ(commitReq.testCases.at("vm-focused").subdir, "sub/nested");
    AdHocRunOptions unknownCommit = commitOpts;
    unknownCommit.commit = std::string(40, 'e');
    REQUIRE_THROWS(makeAdHocRequest(12, unknownCommit), std::runtime_error);
    AdHocRunOptions plainCommit = plainOpts;
    plainCommit.commit = base;
    REQUIRE_THROWS(makeAdHocRequest(13, plainCommit), std::runtime_error);

    // 4. Service `"run"` command queues cleanly without replacing a waiting gate for the same repo.
    SimulatedServiceFixture f(dir.path, "state", Clock::time_point{std::chrono::seconds(800)}, 1);
    f.addRunner("local", RunnerOpts{}.cpu(0.0f, 8, 80.0f).disk(50'000 * mib, "ext4:1", dir.path / "ws").slice(8.0).sampleAt({}, std::chrono::milliseconds(50)));
    f.start({}, false);
    ScopedServiceLoop loop(*f.service);
    auto& service = *f.service;
    std::filesystem::remove(sub / "extra.txt");
    const auto g1 = service.answer({{"command", "submit"}, {"worktree", repo.string()}, {"base", base},
                                    {"priority", nlohmann::json::array({0, -200})}}, nullptr);
    REQUIRE_EQ(g1.at("state").get<std::string>(), "active");
    const auto g2 = service.answer({{"command", "submit"}, {"worktree", repo.string()}, {"base", base},
                                    {"priority", nlohmann::json::array({0, -200})}}, nullptr);
    REQUIRE_EQ(g2.at("state").get<std::string>(), "waiting");

    const auto r = service.answer({{"command", "run"}, {"workdir", repo.string()}, {"exec", "echo ok"},
                                   {"kind", "check"}, {"label", "quick"},
                                   {"priority", nlohmann::json::array({0, -200})}}, nullptr);
    REQUIRE(!r.contains("error"));
    REQUIRE(!r.contains("replaced"));
    REQUIRE_EQ(service.answer({{"command", "status"}, {"id", g2.at("id")}}, nullptr).at("state").get<std::string>(),
               "waiting");
    const auto rs = service.answer({{"command", "status"}, {"id", r.at("id")}}, nullptr);
    REQUIRE(rs.value("ad_hoc", false));
    REQUIRE(rs.value("dirty", false));

    // A `run` of a commit is clean and stands for that commit; asking for it dirty, or by a short name, is refused.
    REQUIRE(service.answer({{"command", "run"}, {"workdir", repo.string()}, {"exec", "true"}, {"commit", base},
                            {"dirty", true}, {"label", "at-commit"}},
                           nullptr)
                .contains("error"));
    REQUIRE(service.answer({{"command", "run"}, {"workdir", repo.string()}, {"exec", "true"},
                            {"commit", base.substr(0, 12)}, {"dirty", false}, {"label", "at-commit"}},
                           nullptr)
                .contains("error"));
    const auto atCommit = service.answer({{"command", "run"}, {"workdir", repo.string()}, {"exec", "true"},
                                          {"commit", base}, {"dirty", false}, {"label", "at-commit"},
                                          {"priority", nlohmann::json::array({0, -200})}},
                                         nullptr);
    REQUIRE(!atCommit.contains("error"));
    const auto atCommitStatus = service.answer({{"command", "status"}, {"id", atCommit.at("id")}}, nullptr);
    REQUIRE(!atCommitStatus.value("dirty", false));
    REQUIRE_EQ(atCommitStatus.at("commit").get<std::string>(), base);
    loop.drain();
}

void testWaitReasonCodesAndProtocolVersion()
{
    TempDir dir("wait-codes");
    const auto t0 = Clock::time_point{std::chrono::seconds(900)};

    {
        auto raw = makeResources(2.0f, 8, 2'000 * mib, 16'000 * mib, 500 * mib);
        auto caps = makeTestCaps(false);
        caps.vmReason = "no /dev/kvm";
        SampledRunners runners;
        runners.push_back(makeManualSampler("local", 100.0f, raw, t0, std::chrono::milliseconds(50), caps));

        Scheduler scheduler;
        scheduler.init(dir.path / "hist", {}, std::move(runners));
        TestCases cases;
        cases["vm-job"] = TestCase{{}, "vm-job", "vm", "true", ""};
        cases["cpu-job"] = TestCase{{}, "cpu-job", "tests", "true", ""};
        cases["mem-job"] = TestCase{{}, "mem-job", "tests", "true", ""};
        cases["both-job"] = TestCase{{}, "both-job", "tests", "true", ""};
        cases["disk-job"] = TestCase{{}, "disk-job", "tests", "true", ""};
        cases["dep-job"] = TestCase{{}, "dep-job", "tests", "true", ""};
        cases["excl-job"] = TestCase{{}, "excl-job", "", "true", ""};
        scheduler.addTestCases(cases);
        scheduler.recordRun("cpu-job", "local", TestRun{1, 4.0, 200 * mib, 100 * mib, 10 * mib, 10.0, 0});
        scheduler.recordRun("mem-job", "local", TestRun{1, 0.5, 4'000 * mib, 3'000 * mib, 10 * mib, 10.0, 0});
        scheduler.recordRun("both-job", "local", TestRun{1, 4.0, 4'000 * mib, 3'000 * mib, 10 * mib, 10.0, 0});
        scheduler.recordRun("disk-job", "local", TestRun{1, 0.5, 200 * mib, 100 * mib, 2'000 * mib, 10.0, 0});
        scheduler.recordRun("dep-job", "local", TestRun{1, 0.5, 200 * mib, 100 * mib, 10 * mib, 10.0, 0});

        std::deque<QueueItem> queue{
            QueueItem{"vm-job", makeKey(1), false, false, {}},
            QueueItem{"dep-job", makeKey(2), false, false, {{makeKey(99), DependencyRequirement::Success}}},
            QueueItem{"disk-job", makeKey(3), false, false, {}},
            QueueItem{"cpu-job", makeKey(4), false, false, {}},
            QueueItem{"mem-job", makeKey(5), false, false, {}},
            QueueItem{"both-job", makeKey(7), false, false, {}},
            QueueItem{"excl-job", makeKey(6), false, false, {}},
        };
        ActiveRunsByRunner active{{"local", {Run{"r1", "running", "u", "/tmp/disk", "ext4:1",
                                                 RunEstimate{1.0, 200 * mib, 100 * mib, 10 * mib, 20.0},
                                                 t0 + std::chrono::seconds(20), makeKey(77), false}}}};
        const auto decisions = scheduler.determineLaunchTargets(
            queue, {}, active, "ext4:1", "local", nullptr, nullptr, 0, nullptr, std::nullopt, t0);
        REQUIRE(decisions.empty());
        REQUIRE_EQ(queue[0].waitReasons.at("local").code, "capability");
        REQUIRE_EQ(queue[1].waitReasons.at("local").code, "dependency");
        REQUIRE_EQ(queue[2].waitReasons.at("local").code, "disk");
        REQUIRE_EQ(queue[3].waitReasons.at("local").code, "cpu");
        REQUIRE_EQ(queue[4].waitReasons.at("local").code, "memory");
        REQUIRE_EQ(queue[5].waitReasons.at("local").code, "cpu_and_memory");
        REQUIRE_EQ(queue[6].waitReasons.at("local").code, "exclusive");
    }

    {
        const auto repo = dir.path / "repo";
        initGitRepo(repo, true);
        writeSimpleJobDefs(repo, {{{"id", "j1"}, {"kind", "tests"}, {"command", "true"}}});
        writeFile(repo / "tjm.json", R"({"f.txt": {"jobs": ["j1"]}})");
        writeFile(repo / "f.txt", "v1\n");
        const auto base = commitAll(repo, "init");
        writeFile(repo / "f.txt", "v2\n");
        commitAll(repo, "v2");

        SimulatedServiceFixture f(dir.path, "state", t0, 1);
        f.addRunner("local", RunnerOpts{}.cpu(0.0f, 8, 80.0f).disk(50'000 * mib, "ext4:1", dir.path / "ws").slice(8.0).sampleAt({}, std::chrono::milliseconds(50)));
        f.addJob("j1");
        f.start({}, false);
        f.recordRun("j1", "local", 2.0, 30.0, 200 * mib, 100 * mib, 10 * mib);
        ScopedServiceLoop loop(*f.service);
        auto& service = *f.service;

        const auto overall = service.answer({{"command", "status"}}, nullptr);
        REQUIRE_EQ(overall.at("protocol_version").get<int>(), 1);

        const auto r1 = service.answer({{"command", "submit"}, {"worktree", repo.string()}, {"base", base},
                                        {"replaceable", false}}, nullptr);
        const auto r2 = service.answer({{"command", "submit"}, {"worktree", repo.string()}, {"base", base},
                                        {"replaceable", false}}, nullptr);
        REQUIRE_EQ(r1.at("state").get<std::string>(), "active");
        REQUIRE_EQ(r2.at("state").get<std::string>(), "waiting");

        const auto ww = service.answer({{"command", "why-waiting"}, {"job", "j1"}}, nullptr);
        REQUIRE(!ww.contains("error"));
        REQUIRE_EQ(ww.at("reasons").size(), std::size_t{2});
        REQUIRE_EQ(ww.at("reasons")[0].at("code").get<std::string>(), "cpu");
        REQUIRE_EQ(ww.at("reasons")[1].at("code").get<std::string>(), "slot");
        loop.drain();
    }
}

void testWorkspaceExportAndFetchArtifacts()
{
    TempDir dir("artifacts-handover");

    const auto wsData = dir.path / "ws-data";
    const auto exportDest = dir.path / "exported";
    writeFile(wsData / "target" / "release" / "seeddesk", "BINARY-V1");
    writeFile(wsData / "artifacts" / "bundle" / "manifest.json", "{\"ok\":true}\n");
    const auto exported = exportWorkspacePaths(
        Host("local"), wsData, {"target/release/seeddesk", ".artifacts/bundle/manifest.json"}, exportDest);
    REQUIRE_EQ(exported.size(), std::size_t{2});
    REQUIRE_EQ(readFile(exportDest / "target" / "release" / "seeddesk"), "BINARY-V1");
    REQUIRE_EQ(readFile(exportDest / ".artifacts" / "bundle" / "manifest.json"), "{\"ok\":true}\n");
    REQUIRE_THROWS(exportWorkspacePaths(Host("local"), wsData, {"../escape"}, exportDest), std::runtime_error);
    writeFile(wsData / "source" / "commondir", "REPLACED\n");
    writeFile(exportDest / "commondir", "KEPT\n");
    for (const char* bad : {"commondir", ".git"}) {
        REQUIRE_THROWS(exportWorkspacePaths(Host("local"), wsData, {bad}, exportDest), std::runtime_error);
        REQUIRE_THROWS(listEvidenceFiles(Host("local"), wsData, bad), std::runtime_error);
        REQUIRE_THROWS(copyEvidenceFiles(Host("local"), wsData, {{bad, 9}}, exportDest, bad), std::runtime_error);
    }
    REQUIRE_EQ(readFile(exportDest / "commondir"), "KEPT\n");

    SimulatedServiceFixture f(dir.path, "state", Clock::time_point{std::chrono::seconds(950)});
    const auto vmArtSrc = dir.path / "failed-vm" / "vm-test-1";
    const auto fetchDest = dir.path / "fetched";
    writeFile(vmArtSrc / "failure.txt", "guest boot timed out\n");
    writeFile(vmArtSrc / "screen.png", "PNGDATA");
    saveEndedRequestRecord(f.config.stateDir, 42,
                           {{"done", true}, {"id", 42}, {"state", "failed"},
                            {"jobs", nlohmann::json::array({
                                {{"id", "vm-boot"}, {"state", "failed"}, {"runner", "local"},
                                 {"vm_artifacts", vmArtSrc.string()}}
                            })}},
                           64);
    f.addRunner("local", RunnerOpts{}.cpu(4.0f, 8, 80.0f).disk(50'000 * mib, "ext4:1", dir.path / "ws").slice(8.0).sampleAt({}, std::chrono::milliseconds(50)));
    f.start({}, false);
    ScopedServiceLoop loop(*f.service);
    const auto fetched = f.service->answer(
        {{"command", "fetch-artifacts"}, {"id", 42}, {"job", "vm-boot"}, {"dest", fetchDest.string()}}, nullptr);
    REQUIRE(!fetched.contains("error"));
    REQUIRE_EQ(fetched.at("path").get<std::string>(), fetchDest.string());
    REQUIRE_EQ(readFile(fetchDest / "failure.txt"), "guest boot timed out\n");
    REQUIRE_EQ(readFile(fetchDest / "screen.png"), "PNGDATA");
    loop.drain();
}

void testBuildGroupSkipsIneligibleRunnerAndTransitiveDeps()
{
    TempDir dir("planner-build-group-eligibility");
    const auto t0 = Clock::time_point{std::chrono::seconds(970)};
    auto localRes = makeResources(8.0f, 8, 16'000 * mib, 16'000 * mib, 50'000 * mib, "/local-disk", "ext4:1");
    auto remoteRes = makeResources(16.0f, 16, 32'000 * mib, 32'000 * mib, 50'000 * mib, "/remote-disk", "ext4:2");

    RunnerCapabilities localCaps;
    localCaps.probed = true;
    localCaps.architecture = "x86_64";
    localCaps.hostProfile = "ubuntu-24.04";
    localCaps.osRelease = {{"ID", "ubuntu"}, {"VERSION_ID", "24.04"}};
    localCaps.installedPackages = {{"libudev-dev", "255.4-1ubuntu8.19"}};

    RunnerCapabilities remoteCaps = localCaps;
    remoteCaps.installedPackages = {{"libudev-dev", "255.4-1ubuntu8.18"}}; // distro revision diff only: allowed

    SampledRunners runners;
    runners.push_back(makeManualSampler("local", 100.0f, localRes, t0, std::chrono::milliseconds(100), localCaps));
    runners.push_back(makeManualSampler("builder", 100.0f, remoteRes, t0, std::chrono::milliseconds(100), remoteCaps));

    Scheduler scheduler;
    scheduler.init(dir.path, {}, std::move(runners));
    scheduler.applyHostRequirements(R"({
        "schema": 3,
        "profiles": [{
            "id": "ubuntu",
            "backend": "dpkg",
            "releases": [{"id": "ubuntu-24.04", "matches": [{"id": "ubuntu", "version_id": "24.04"}]}],
            "test_environment": [],
            "packages": {
                "device-library": {"name": "libudev-dev"}
            }
        }]
    })");

    TestCases jobs;
    TestCase buildRoot;
    buildRoot.id = "build-root";
    buildRoot.kind = "build";
    buildRoot.command = "true";
    buildRoot.hostNeeds = {"device-library"};
    jobs[buildRoot.id] = buildRoot;

    // A distro revision difference (255.4-1ubuntu8.18 vs 255.4-1ubuntu8.19) keeps the same upstream version (255.4),
    // so even a build job stays eligible on builder.
    REQUIRE(scheduler.runnerEligibilityBlocker("builder", buildRoot).empty());

    remoteCaps.installedPackages = {{"libudev-dev", "255.3-1ubuntu1"}};
    scheduler.updateRunnerCapabilities("builder", remoteCaps);
    REQUIRE(scheduler.runnerEligibilityBlocker("builder", buildRoot).find("upstream version mismatch") !=
            std::string::npos);

    TestCase buildDesktop;
    buildDesktop.id = "build-desktop";
    buildDesktop.kind = "build";
    buildDesktop.command = "true";
    jobs[buildDesktop.id] = buildDesktop;

    TestCase buildRuntime;
    buildRuntime.id = "build-runtime";
    buildRuntime.kind = "build";
    buildRuntime.command = "true";
    jobs[buildRuntime.id] = buildRuntime;

    scheduler.addTestCases(jobs);
    for (const auto* id : {"build-root", "build-desktop", "build-runtime"}) {
        scheduler.recordRun(id, "local", TestRun{1, 1.0, 200 * mib, 100 * mib, 10 * mib, 5.0, 0});
        scheduler.recordRun(id, "builder", TestRun{1, 1.0, 200 * mib, 100 * mib, 10 * mib, 5.0, 0});
    }

    // Three jobs share buildGroup 1 on builder: eligible build-desktop waits on build_group on
    // local; ineligible build-root ignores it and starts on local.
    // build-runtime needs build-root's LocalBuildOutput, so local waits only on that dependency
    // rather than build_group.
    QueueItem qDesktop{"build-desktop", makeKey(10), false, false, {}};
    qDesktop.buildGroup = 1;
    qDesktop.groupOn = "builder";

    QueueItem qRoot{"build-root", makeKey(11), false, false, {}};
    qRoot.buildGroup = 1;
    qRoot.groupOn = "builder";

    QueueItem qRuntime{"build-runtime", makeKey(12), false, false, {{makeKey(11), DependencyRequirement::LocalBuildOutput}}};
    qRuntime.buildGroup = 1;
    qRuntime.groupOn = "builder";

    std::deque<QueueItem> queue{qDesktop, qRoot, qRuntime};
    const auto decisions = scheduler.determineLaunchTargets(
        queue, {}, {}, "ext4:1", "local", nullptr, nullptr, 0, nullptr, std::nullopt, t0);
    REQUIRE_EQ(decisions.size(), std::size_t{1});
    REQUIRE_EQ(decisions[0].run.jobId, "build-root");
    REQUIRE_EQ(queue.size(), std::size_t{2});
    REQUIRE_EQ(queue[0].testCaseId, "build-desktop");
    REQUIRE_EQ(queue[0].waitReasons.at("local").code, "build_group");
    REQUIRE_EQ(queue[1].testCaseId, "build-runtime");
    REQUIRE_EQ(queue[1].waitReasons.at("local").code, "dependency");
}

void testJobSpecsPassOrderAfterOccurrences()
{
    TempDir dir("sdscheduler-test-job-specs-");
    const auto repo = dir.path / "repo";
    initGitRepo(repo, true);
    writeFile(repo / "TestJobDefinitions.json", R"({
        "jobs": [
            {"id": "build-shared", "kind": "build", "command": "true", "skip_hashing": true},
            {"id": "tests-a", "kind": "tests", "command": "true", "depends_on": ["build-shared"]},
            {"id": "tests-b", "kind": "tests", "command": "true", "depends_on": ["build-shared"]}
        ]
    })");
    writeFile(repo / "tjm.json", R"({
        "src.txt": {"jobs": ["build-shared", "tests-a", "tests-b"]}
    })");
    writeFile(repo / "src.txt", "v1\n");
    writeFile(repo / "tests" / "vm" / "README", "vm\n");
    commitAll(repo, "init");

    SelectionOptions opts;
    opts.ignoreProofs = true;
    opts.recordProofs = false;
    opts.jobSpecs = {
        {"tests-a", "tests-a#run-1", {}, {"mod_a"}, 101, {}, 1, {}},
        {"tests-b", "tests-b#run-1", {}, {"mod_b"}, 101, {}, 1, {}},
        {"tests-a", "tests-a#run-2", {}, {"mod_a"}, 102, {}, 2, {"tests-a#run-1"}},
        {"tests-b", "tests-b#run-2", {}, {"mod_b"}, 102, {}, 2, {"tests-b#run-1"}},
        {"tests-a", "tests-a#run-3", {}, {"mod_a"}, 103, {}, 3, {"tests-a#run-1"}},
        {"tests-b", "tests-b#run-3", {}, {"mod_b"}, 103, {}, 3, {"tests-b#run-1"}},
    };
    const auto items = getTestsToRun("", repo.string(), {}, {}, nullptr, nullptr, opts);
    // 1 shared build + 6 occurrences = 7 items.
    REQUIRE_EQ(items.size(), std::size_t{7});
    std::size_t buildCount = 0;
    JobKey buildKey{};
    std::map<std::string, QueueItem> byOcc;
    for (const auto& item : items) {
        if (item.testCaseId == "build-shared") {
            ++buildCount;
            buildKey = item.jobKey;
        }
        byOcc.emplace(item.effectiveId(), item);
    }
    REQUIRE_EQ(buildCount, std::size_t{1});
    REQUIRE_EQ(byOcc.at("tests-a#run-1").focusTests.size(), std::size_t{1});
    REQUIRE_EQ(byOcc.at("tests-a#run-1").focusTests[0], "mod_a");
    REQUIRE_EQ(*byOcc.at("tests-a#run-1").contentionSeed, std::uint64_t{101});
    REQUIRE_EQ(*byOcc.at("tests-a#run-2").contentionSeed, std::uint64_t{102});
    bool hasBuildDep = false;
    bool hasRun1Dep = false;
    for (const auto& dep : byOcc.at("tests-a#run-2").dependencies) {
        if (dep.jobKey == buildKey && dep.requirement == DependencyRequirement::LocalBuildOutput) {
            hasBuildDep = true;
            REQUIRE(!dep.ordersOccurrences);
        }
        if (dep.jobKey == byOcc.at("tests-a#run-1").jobKey && dep.requirement == DependencyRequirement::Success) {
            hasRun1Dep = true;
            REQUIRE(dep.ordersOccurrences);
        }
    }
    REQUIRE(hasBuildDep);
    REQUIRE(hasRun1Dep);

    SimulatedServiceFixture f(dir.path, "service-state", Clock::time_point{std::chrono::seconds(980)});
    f.config.maxRetainedRequests = 64;
    f.addRunnerWithResources("local", {dir.path.string()}, 100.0f, makeResources(32.0f, 32, 64'000 * mib, 64'000 * mib, 100'000 * mib, "/local-disk", "ext4:1"), RunnerOpts{}.slice(8.0).sampleAt({}, std::chrono::milliseconds(100)));
    f.addJob("build-shared", "build");
    f.addJob("tests-a", "tests");
    f.addJob("tests-b", "tests");

    const auto stateDir = f.config.stateDir;
    std::filesystem::create_directories(stateDir / "requests");
    const auto failedLog = stateDir / "failed-build.log";
    {
        std::ofstream out(failedLog, std::ios::binary);
        out << "Compiling seeddesk-app-ui\n"
            << "raw-invalid-\xFF\xFE-bytes\n"
            << "error[E0433]: cannot find module or crate `seeddesk_app_ui`\n";
    }
    saveEndedRequestRecord(stateDir, 98, nlohmann::json{
        {"id", 98},
        {"state", "failed"},
        {"jobs", nlohmann::json::array({
            {{"id", "build-rust-shared-seeddesk-app-media"},
             {"state", "failed"},
             {"runner", "buildhost"},
             {"local_log", failedLog.string()},
             {"log", "/remote/nonexistent.log"}}
        })}
    }, 64);

    f.start({}, false);
    f.recordRun("build-shared", "local", 1.0, 5.0, 100 * mib, 50 * mib, 10 * mib);
    f.recordRun("tests-a", "local", 1.0, 10.0, 100 * mib, 50 * mib, 10 * mib);
    f.recordRun("tests-b", "local", 1.0, 20.0, 100 * mib, 50 * mib, 10 * mib);
    std::deque<QueueItem> queue(items.begin(), items.end());
    f.scheduler.prioritizeQueue(queue);
    REQUIRE_EQ(queue[0].effectiveId(), "build-shared");
    REQUIRE_EQ(queue[1].passOrder, std::size_t{1});
    REQUIRE_EQ(queue[2].passOrder, std::size_t{1});
    REQUIRE_EQ(queue[3].passOrder, std::size_t{2});
    REQUIRE_EQ(queue[4].passOrder, std::size_t{2});
    REQUIRE_EQ(queue[5].passOrder, std::size_t{3});
    REQUIRE_EQ(queue[6].passOrder, std::size_t{3});

    ScopedServiceLoop loop(*f.service);
    const auto overall = f.service->answer({{"command", "status"}}, nullptr);
    const auto& features = overall.at("features");
    REQUIRE(std::find(features.begin(), features.end(), "job_specs") != features.end());
    REQUIRE(std::find(features.begin(), features.end(), "read_log") != features.end());
    REQUIRE(std::find(features.begin(), features.end(), "read_log_range") != features.end());
    const auto logReply = f.service->answer(
        {{"command", "read-log"}, {"id", 98}, {"job", "build-rust-shared-seeddesk-app-media"}}, nullptr);
    REQUIRE(!logReply.contains("error"));
    const auto text = logReply.at("text").get<std::string>();
    REQUIRE(text.find("error[E0433]") != std::string::npos);
    REQUIRE(text.find("raw-invalid-?" "?-bytes") != std::string::npos);
    loop.drain();
}

void testProofPruningRespectsLocalBuildOutputAndSuccessDeps()
{
    TempDir dir("proof-prune-deps");
    const auto wsLocal = dir.path / "ws-local";
    std::filesystem::create_directories(wsLocal);

    const auto kBld0 = makeKey(9101);
    const auto kBld1 = makeKey(9102);
    const auto kTest = makeKey(9103);
    const auto kCheck = makeKey(9104);

    {
        Proofs proofs{kBld0, kBld1, kCheck};
        std::deque<QueueItem> q;
        q.push_back(QueueItem{"bld0", kBld0, true, true, {}});
        q.push_back(QueueItem{"bld1", kBld1, true, true, {{kBld0, DependencyRequirement::LocalBuildOutput}}});
        q.push_back(QueueItem{"check", kCheck, true, true, {}});
        q.push_back(QueueItem{"unit", kTest, false, false,
                              {{kBld1, DependencyRequirement::LocalBuildOutput},
                               {kCheck, DependencyRequirement::ProofOrSuccess}}});
        const auto required = requiredKeysForUnprovenDependents(q, proofs);
        REQUIRE(required.count(kBld1) == 1);
        REQUIRE(required.count(kBld0) == 1);
        REQUIRE(required.count(kCheck) == 0);

        proofs.insert(kTest);
        q.back().allowProofReuse = true;
        const auto requiredAfter = requiredKeysForUnprovenDependents(q, proofs);
        REQUIRE(requiredAfter.empty());
    }

    // 2. End-to-end Service test: already-proven build needed for LocalBuildOutput by a non-reusable test
    //    must execute (never pruned into a deadlock) while unrelated proven job is pruned cleanly.
    {
        SimulatedServiceFixture f(dir.path, "state", Clock::time_point{std::chrono::seconds(3600)});
        f.addRunner("local");
        f.addJob("bld0", "build");
        f.addJob("check", "check");
        f.addJob("unit", "tests");
        f.start(Proofs{kBld0, kCheck});
        for (const char* id : {"bld0", "check", "unit"}) {
            f.recordRun(id, "local", 1.0, 2.0);
        }

        QueueItem qBld{"bld0", kBld0, true, true, {}};
        qBld.buildGroup = 1;
        auto req = f.makeReq("wt", {qBld, QueueItem{"check", kCheck, true, true, {}},
                                    QueueItem{"unit", kTest, false, false,
                                              {{kBld0, DependencyRequirement::LocalBuildOutput}}}});
        const auto reqId = f.service->submitPreparedForTest(req).at("id").get<std::uint64_t>();
        f.service->stepForTest();
        REQUIRE_EQ(f.started.size(), std::size_t{1});
        REQUIRE_EQ(f.started[0].run.jobId, "bld0");

        f.completeOk(f.started[0].run.id);
        f.service->stepForTest();
        REQUIRE_EQ(f.started.size(), std::size_t{2});
        REQUIRE_EQ(f.started[1].run.jobId, "unit");

        f.completeOk(f.started[1].run.id);
        f.service->stepForTest();
        const auto st = f.service->commandForTest({{"command", "status"}, {"id", reqId}});
        REQUIRE_EQ(st.at("state").get<std::string>(), "passed");
        bool sawCheckProven = false;
        for (const auto& je : st.at("jobs")) {
            if (je.at("id") == "check") {
                REQUIRE_EQ(je.at("state").get<std::string>(), "proven");
                sawCheckProven = true;
            }
        }
        REQUIRE(sawCheckProven);
    }
}

// SDScheduler records a run whose memory peak lies above its job's ceiling without its memory measurements, so the
// peak sets no estimate, while keeping what else the run measured.
void testRecorderRefusesMemoryPeaksAboveTheJobCeiling()
{
    SimulatedServiceFixture f("record-impossible-peak", Clock::time_point{std::chrono::seconds(3600)});
    f.addRunner("local", RunnerOpts{}.cpu(16.0f, 16).ram(64'000 * mib));
    f.addJob("ui", "tests");
    f.addJob("small", "tests").memoryLimit = 4'096 * mib;
    f.addJob("fine", "tests");
    f.start();
    for (const char* id : {"ui", "small", "fine"}) {
        f.recordRun(id, "local", 1.0, 2.0);
    }

    auto req = f.makeReq("wt", {QueueItem{"ui", makeKey(9201), false, false, {}},
                                QueueItem{"small", makeKey(9202), false, false, {}},
                                QueueItem{"fine", makeKey(9203), false, false, {}}});
    f.service->submitPreparedForTest(req);
    f.service->stepForTest();
    REQUIRE_EQ(f.started.size(), std::size_t{3});

    // Above the standing 16 GiB ceiling; above a declared 4 GiB one; within the ceiling.
    const std::map<std::string, std::int64_t> peaks{
        {"ui", 25'670'000'000}, {"small", 5'000 * mib}, {"fine", 15'000 * mib}};
    for (const auto& decision : f.started) {
        f.completeOk(decision.run.id, 40.0,
                     TestRun{5, 1.5, peaks.at(decision.run.jobId), 1'000 * mib, 77 * mib, 40.0, 0});
    }
    f.service->stepForTest();

    for (const auto& [id, peak] : peaks) {
        std::vector<TestRun> recorded;
        loadHistoryFile(f.config.historyPath / "local" / (id + ".csv"), recorded);
        REQUIRE_EQ(recorded.size(), std::size_t{1});
        const auto& kept = f.scheduler.getTestCases().at(id).pastRuns.at("local").back();
        for (const TestRun* run : std::array<const TestRun*, 2>{&recorded.front(), &kept}) {
            REQUIRE_NEAR(*run->duration_seconds, 40.0, 1e-6);
            REQUIRE_EQ(*run->disk_peak, 77 * mib);
            if (id == "fine") {
                REQUIRE_EQ(*run->ram_peak, peak);
                REQUIRE_EQ(*run->ram_avg, 1'000 * mib);
            } else {
                REQUIRE(!run->ram_peak.has_value());
                REQUIRE(!run->ram_avg.has_value());
            }
        }
    }
    const auto stats = f.scheduler.history()->jobStatsJson().at("jobs");
    REQUIRE_EQ(stats.at("ui").at("estimate_ram_peak_bytes").get<std::int64_t>(), 256 * mib);
    REQUIRE_EQ(stats.at("small").at("estimate_ram_peak_bytes").get<std::int64_t>(), 256 * mib);
    REQUIRE_EQ(stats.at("fine").at("estimate_ram_peak_bytes").get<std::int64_t>(), 15'000 * mib);
}

void testRequiredExtraBuildNotStarvedByLowerCategoryOrStream()
{
    const std::string hostReq = R"({
        "schema": 3,
        "profiles": [{
            "id": "simos",
            "backend": "dpkg",
            "releases": [{"id": "sim-linux", "matches": [{"id": "simos", "version_id": "1"}]}],
            "test_environment": [],
            "packages": {"need_alpha": {"name": "pkg-alpha"}}
        }]
    })";
    auto makeCaps = [](bool hasAlpha) {
        auto caps = makeTestCaps(false);
        caps.osRelease = {{"ID", "simos"}, {"VERSION_ID", "1"}};
        caps.hostProfile = "sim-linux";
        caps.packageBackend = "dpkg";
        caps.installedPackages["pkg-base"] = "1.0-1";
        if (hasAlpha) {
            caps.installedPackages["pkg-alpha"] = "1.0-1";
        }
        return caps;
    };

    std::map<std::string, std::string> liveLocal;
    SimulatedServiceFixture f("req-extra-no-starve", Clock::time_point{std::chrono::seconds(4000)}, 3);
    // 4 * 0.8 = 3.2 cores -> only one 2.0-core job fits at a time
    f.addRunner("local", RunnerOpts{}.cpu(4.0f, 4, 80.0f).withCaps(makeCaps(true)));
    // Cannot run bld-b (needs need_alpha)
    f.addRunner("remote-1", RunnerOpts{}.cpu(4.0f, 4).withCaps(makeCaps(false)));
    const auto baseLocalRes = f.resources.at("local");

    f.addJob("bld-a", "build");
    f.addJob("bld-b", "build").hostNeeds = {"need_alpha"};
    f.addJob("bld-rt", "build");
    auto& huntJob = f.addJob("hunt-job", "tests");
    huntJob.hostNeeds = {"need_alpha"};
    huntJob.localOnly = true;
    f.start({}, false);
    f.scheduler.applyHostRequirements(hostReq);
    for (const char* runner : {"local", "remote-1"}) {
        f.recordRun("bld-a", runner, 2.0, 5.0);
        f.recordRun("bld-b", runner, 2.0, 5.0);
        f.recordRun("bld-rt", runner, 2.0, 6.0);
        f.recordRun("hunt-job", runner, 2.0, 6.0);
    }

    f.installSimulatedHooks(nullptr, [&, baseLocalRes](const Request&, const Decision& dec, const TestCase&) {
        f.started.push_back(dec);
        if (dec.runnerId == "local") {
            liveLocal[dec.run.id] = dec.run.jobId;
            AvailableResources busy = baseLocalRes;
            busy.cpu = static_cast<float>(std::max(0.0, 4.0 - 2.0 * liveLocal.size()));
            for (const auto& [rid, _] : liveLocal) {
                busy.countedUsage[rid] = {2.0, 128 * mib, 0, 16 * mib};
            }
            f.setSample("local", busy);
        }
    });

    auto huntReq = f.makeReq("wt-hunt", {}, "main", PriorityKey(std::vector<std::int64_t>{0, -200}));
    huntReq->home = "local";
    for (int i = 1; i <= 2; ++i) {
        QueueItem q{"hunt-job", makeKey(9200 + i), false, false, {}};
        q.occurrenceId = "hunt-job#" + std::to_string(i);
        enqueueRequestItem(*huntReq, std::move(q));
    }
    f.service->submitPreparedForTest(
        huntReq, {{"command", "submit"}, {"priority", nlohmann::json::array({0, -200})}, {"queue", "main"}});
    f.service->stepForTest();
    REQUIRE_EQ(f.started.size(), std::size_t{1});
    REQUIRE_EQ(f.started[0].runnerId, "local");
    const std::string huntRun1 = f.started[0].run.id;

    // 2. Submit a MergeManager request ([0, 50] in main) whose bld-a already passed on remote-1 and bld-b already passed
    //    on local, leaving bld-rt stranded until required extra build bld-a runs on local.
    const auto kA = makeKey(9210);
    const auto kB = makeKey(9211);
    const auto kRt = makeKey(9212);
    auto mmReq = f.makeReq("wt-mm", {}, "main", PriorityKey(std::vector<std::int64_t>{0, 50}));
    mmReq->hostRequirementsJson = hostReq;
    mmReq->home = "remote-1";
    mmReq->completed["remote-1"].insert(kA);
    mmReq->completed["local"].insert(kB);
    QueueItem qA{"bld-a", kA, false, false, {}};
    QueueItem qB{"bld-b", kB, false, false, {}};
    QueueItem qRt{"bld-rt", kRt, false, false,
                  {{kA, DependencyRequirement::LocalBuildOutput}, {kB, DependencyRequirement::LocalBuildOutput}}};
    mmReq->selected.emplace("bld-a", qA);
    mmReq->selected.emplace("bld-b", qB);
    mmReq->jobs["bld-a"].state = JobState::Passed;
    mmReq->jobs["bld-b"].state = JobState::Passed;
    enqueueRequestItem(*mmReq, qRt);
    const auto mmId = f.service
                          ->submitPreparedForTest(
                              mmReq, {{"command", "submit"}, {"priority", nlohmann::json::array({0, 50})}, {"queue", "main"}})
                          .at("id")
                          .get<std::uint64_t>();
    f.service->stepForTest();

    // 3. Finish hunt-job#1 on local -> MergeManager's required extra build bld-a must claim local before hunt-job#2.
    liveLocal.erase(huntRun1);
    f.setSample("local", baseLocalRes);
    f.completeOk(huntRun1, 6.0);
    f.service->stepForTest();

    REQUIRE_EQ(f.started.size(), std::size_t{2});
    REQUIRE_EQ(f.started[1].runnerId, "local");
    REQUIRE_EQ(f.started[1].run.jobId, "bld-a");
    REQUIRE(f.started[1].extra);

    liveLocal.erase(f.started[1].run.id);
    f.setSample("local", baseLocalRes);
    f.completeOk(f.started[1].run.id, 5.0);
    f.service->stepForTest();
    REQUIRE_EQ(f.started.size(), std::size_t{3});
    REQUIRE_EQ(f.started[2].run.jobId, "bld-rt");
    REQUIRE_EQ(f.started[2].runnerId, "local");

    f.completeOk(f.started[2].run.id, 6.0);
    f.service->stepForTest();
    REQUIRE_EQ(f.service->commandForTest({{"command", "status"}, {"id", mmId}}).at("state").get<std::string>(), "passed");
}

void testHostHelpers()
{
    REQUIRE(isWithin("/usr/bin/bash", "/usr"));
    REQUIRE(isWithin("/usr", "/usr"));
    REQUIRE(!isWithin("/usr2/bin", "/usr"));
    REQUIRE_EQ(lastLine("first\nsecond\n\n"), "second");
    REQUIRE_EQ(lastLine("\n\n"), "no output");
    REQUIRE_EQ(withoutNewline("abc\n\n"), "abc");

    const auto wrapped = Host::userSystemd({"systemctl", "--user", "status"});
    REQUIRE(wrapped.size() >= 6);
    REQUIRE_EQ(wrapped.back(), "status");
}

void testStragglerTailSlotActivation()
{
    // Pure activation-slot invariant: draining active requests (queue empty, only running tail stragglers left)
    // free a queue slot up to 2 * maxActiveRequests total active requests so idle cores are never starved.
    REQUIRE(!hasActivationSlot(0, 0, 0));
    REQUIRE(hasActivationSlot(0, 0, 3));
    REQUIRE(hasActivationSlot(2, 2, 3));
    REQUIRE(!hasActivationSlot(3, 3, 3));
    REQUIRE(hasActivationSlot(3, 2, 3));
    REQUIRE(hasActivationSlot(3, 0, 3));
    REQUIRE(hasActivationSlot(5, 2, 3));
    REQUIRE(!hasActivationSlot(6, 0, 3));
    REQUIRE(!hasActivationSlot(4, 3, 3));
    REQUIRE(!hasActivationSlot(1, 1, 1));
    REQUIRE(hasActivationSlot(1, 0, 1));
    REQUIRE(!hasActivationSlot(2, 0, 1));
}

// Occurrences start before the ones they only follow while no other request at or above the floor has an unstarted
// job, and no longer once one has; builds, requests without a floor and lower requests follow their own rules.
void testOccurrencesStartEarlyOnlyWhileNothingElseIsQueued()
{
    SimulatedServiceFixture f("early-occurrences", Clock::time_point{std::chrono::seconds(2500)});
    f.addRunner("local", RunnerOpts{}.cpu(64.0f, 64).ram(64'000 * mib).disk(100'000 * mib));
    f.addJob("b", "build");
    f.addJob("t", "tests");
    f.start();
    for (const auto* id : {"b", "t"}) {
        f.recordRun(id, "local", 1.0, 5.0, 128 * mib, 64 * mib, 8 * mib);
    }

    const auto runStarted = [&](const std::string& occurrence) -> const Decision* {
        for (const auto& dec : f.started) {
            if (dec.effectiveId() == occurrence) {
                return &dec;
            }
        }
        return nullptr;
    };
    const auto pass = [&](const std::string& occurrence) {
        const auto* dec = runStarted(occurrence);
        REQUIRE(dec != nullptr);
        f.completeOk(dec->run.id);
        f.service->stepForTest();
    };
    std::uint64_t nextKey = 930;
    const auto submit = [&](std::vector<QueueItem> items, nlohmann::json priority, bool mayStartEarly) {
        auto request = f.makeReq("worktree", std::move(items));
        if (mayStartEarly) {
            request->earlyStartFloor = PriorityKey(std::vector<std::int64_t>{0, -49});
        }
        const auto reply = f.service->submitPreparedForTest(request, {{"priority", std::move(priority)}});
        f.service->stepForTest();
        return reply.at("id").get<std::uint64_t>();
    };
    const auto occurrence = [&](const std::string& job, const std::string& name, std::size_t order,
                                std::vector<QueueDependency> dependencies) {
        QueueItem item{job, makeKey(nextKey++), false, false, std::move(dependencies)};
        item.occurrenceId = name;
        item.passOrder = order;
        return item;
    };
    const auto after = [](const QueueItem& item) {
        return QueueDependency{item.jobKey, DependencyRequirement::Success, /*ordersOccurrences=*/true};
    };
    const nlohmann::json normal = {0, 0, -5};

    // Nothing else queued: the second run starts beside the first. The third also needs a build, which no early
    // start passes over, whether it hands over outputs or only has to succeed.
    const auto build = occurrence("b", "build", 0, {});
    const auto first = occurrence("t", "first", 1, {});
    const auto second = occurrence("t", "second", 2, {after(first)});
    const auto third = occurrence("t", "third", 3, {after(first), {build.jobKey, DependencyRequirement::Success}});
    submit({build, first, second, third}, normal, true);
    REQUIRE(runStarted("build") != nullptr);
    REQUIRE(runStarted("first") != nullptr);
    REQUIRE(!runStarted("first")->early);
    REQUIRE(runStarted("second") != nullptr);
    REQUIRE(runStarted("second")->early);
    REQUIRE(runStarted("third") == nullptr);

    // A request with an unstarted job holds further early starts back; what started early runs on.
    const auto ahead = occurrence("t", "ahead", 0, {});
    const auto behind = occurrence("t", "behind", 0, {{ahead.jobKey, DependencyRequirement::Success}});
    const auto other = submit({ahead, behind}, normal, false);
    REQUIRE(runStarted("ahead") != nullptr);
    pass("build");
    REQUIRE(runStarted("third") == nullptr);
    REQUIRE_EQ(f.service->commandForTest({{"command", "status"}, {"id", other}}).at("state").get<std::string>(), "active");

    // Its last job starting frees them in that same pass, though that job still runs.
    pass("ahead");
    REQUIRE(runStarted("behind") != nullptr);
    REQUIRE(runStarted("third") != nullptr);
    REQUIRE(runStarted("third")->early);
    for (const auto* name : {"behind", "first", "second", "third"}) {
        pass(name);
    }

    // Background work below the floor holds nothing back, and a request that allows no early start keeps the order.
    const auto huntAhead = occurrence("t", "hunt-ahead", 0, {});
    const auto huntBehind = occurrence("t", "hunt-behind", 0, {{huntAhead.jobKey, DependencyRequirement::Success}});
    submit({huntAhead, huntBehind}, {0, -50, 0}, false);
    const auto one = occurrence("t", "one", 1, {});
    const auto two = occurrence("t", "two", 2, {after(one)});
    submit({one, two}, normal, true);
    REQUIRE(runStarted("hunt-behind") == nullptr);
    REQUIRE(runStarted("two") != nullptr);
    REQUIRE(runStarted("two")->early);
    pass("one");
    pass("two");
    const auto strictOne = occurrence("t", "strict-one", 1, {});
    const auto strictTwo = occurrence("t", "strict-two", 2, {after(strictOne)});
    submit({strictOne, strictTwo}, normal, false);
    REQUIRE(runStarted("strict-two") == nullptr);
    pass("strict-one");
    REQUIRE(runStarted("strict-two") != nullptr);
    REQUIRE(!runStarted("strict-two")->early);
}

void testCargoWorkspaceLockAndParallelExtraBuilds()
{
    // 1. cargoTargetLock extracts normalized --target-dir only for locking Cargo subcommands.
    REQUIRE_EQ(
        cargoTargetLock("./scripts/cargo.sh --target-dir \"$PWD/target/seeddesk-checked-tests/root-clippy\" "
                        "clippy --release -p seeddesk-mutator --all-targets -- -D warnings"),
        "target/seeddesk-checked-tests/root-clippy");
    REQUIRE_EQ(
        cargoTargetLock("python3 -B scripts/runtime_components.py reuse build-app-foo || "
                        "./scripts/cargo.sh --app-directory \"$PWD/apps/foo\" "
                        "--target-dir \"$PWD/target/seeddesk-app-targets/foo\" build && true"),
        "target/seeddesk-app-targets/foo");
    REQUIRE_EQ(
        cargoTargetLock("./scripts/cargo.sh --target-dir \"$PWD/target\" fmt -p seeddesk -- --check"),
        "");
    REQUIRE_EQ(
        cargoTargetLock("python3 -B scripts/dependency_security.py && "
                        "./scripts/cargo.sh --manifest-path \"$PWD/root/Cargo.toml\" "
                        "--target-dir \"$PWD/target/native/maintenance\" lock --check"),
        "");

    // 2. Planner serializes jobs sharing the same workspaceLock on the same runner+request without blocking
    //    other non-conflicting jobs behind them, while allowing different requests or different runners to overlap.
    TempDir dir("workspace-lock");
    const auto t0 = Clock::time_point{std::chrono::seconds(1100)};
    auto raw = makeResources(16.0f, 16, 32'000 * mib, 32'000 * mib, 100'000 * mib, "/disk", "ext4:1");
    Runner runner;
    runner.init("local", {"/disk"}, 100.0f);
    SampledRunners runners;
    runners.push_back(std::make_unique<RunnerSampler>(
        std::move(runner), ResourceSample{raw, t0, std::chrono::milliseconds(50), nullptr}));
    Scheduler scheduler;
    scheduler.init(dir.path / "hist", {}, std::move(runners));
    TestCases cases;
    cases["clippy-a"] = TestCase{{}, "clippy-a", "check", "true", ""};
    cases["clippy-a"].workspaceLock = "target/seeddesk-checked-tests/root-clippy";
    cases["clippy-b"] = TestCase{{}, "clippy-b", "check", "true", ""};
    cases["clippy-b"].workspaceLock = "target/seeddesk-checked-tests/root-clippy";
    cases["tests-other"] = TestCase{{}, "tests-other", "tests", "true", ""};
    scheduler.addTestCases(cases);
    for (const auto* id : {"clippy-a", "clippy-b", "tests-other"}) {
        scheduler.recordRun(id, "local", TestRun{1, 2.0, 200 * mib, 100 * mib, 10 * mib, 20.0, 0});
    }
    std::deque<QueueItem> queue{
        QueueItem{"clippy-a", makeKey(1), false, false, {}},
        QueueItem{"clippy-b", makeKey(2), false, false, {}},
        QueueItem{"tests-other", makeKey(3), false, false, {}},
    };
    const auto planned = scheduler.determineLaunchTargets(
        queue, {}, {}, "ext4:1", "local", nullptr, nullptr, 0, nullptr, std::nullopt, t0, 42);
    REQUIRE_EQ(planned.size(), std::size_t{2});
    REQUIRE_EQ(planned[0].run.jobId, "clippy-a");
    REQUIRE_EQ(planned[0].run.requestId, std::uint64_t{42});
    REQUIRE_EQ(planned[0].run.workspaceLock, "target/seeddesk-checked-tests/root-clippy");
    REQUIRE_EQ(planned[1].run.jobId, "tests-other");
    REQUIRE_EQ(queue.size(), std::size_t{1});
    REQUIRE_EQ(queue[0].testCaseId, "clippy-b");
    REQUIRE_EQ(queue[0].waitReasons.at("local").code, "workspace_lock");

    // Different request (id=99) has its own execution workspace, so clippy-b can start concurrently with request 42.
    ActiveRunsByRunner activeRuns{{"local", {planned[0].run}}};
    std::deque<QueueItem> otherReqQueue{QueueItem{"clippy-b", makeKey(2), false, false, {}}};
    const auto otherPlanned = scheduler.determineLaunchTargets(
        otherReqQueue, {}, activeRuns, "ext4:1", "local", nullptr, nullptr, 0, nullptr, std::nullopt, t0, 99);
    REQUIRE_EQ(otherPlanned.size(), std::size_t{1});
    REQUIRE_EQ(otherPlanned[0].run.jobId, "clippy-b");

    // 3. findReadyExtraBuild searches all missing LocalBuildOutput branches so independent leaf prerequisites
    //    of build-runtime run in parallel on an idle helper machine instead of serially one-by-one.
    Request req;
    const auto kA = makeKey(101);
    const auto kB = makeKey(102);
    const auto kC = makeKey(103);
    const auto kRuntime = makeKey(104);
    req.selected["build-a"] = QueueItem{"build-a", kA, false, false, {}};
    req.selected["build-b"] = QueueItem{"build-b", kB, false, false, {}};
    req.selected["build-c"] = QueueItem{"build-c", kC, false, false, {}};
    req.selected["build-runtime"] = QueueItem{
        "build-runtime", kRuntime, false, false,
        {{kA, DependencyRequirement::LocalBuildOutput},
         {kB, DependencyRequirement::LocalBuildOutput},
         {kC, DependencyRequirement::LocalBuildOutput}}};
    req.completed["local"] = {kA, kB, kC, kRuntime};
    const auto next1 = findReadyExtraBuild(req, "buildhost", kRuntime, {kA}, {});
    REQUIRE(next1.has_value());
    REQUIRE_EQ(next1->testCaseId, "build-b");
    const auto next2 = findReadyExtraBuild(req, "buildhost", kRuntime, {kA, kB}, {});
    REQUIRE(next2.has_value());
    REQUIRE_EQ(next2->testCaseId, "build-c");
    REQUIRE(!findReadyExtraBuild(req, "buildhost", kRuntime, {kA, kB, kC}, {}).has_value());
    req.completed["buildhost"] = {kA, kB, kC};
    const auto next3 = findReadyExtraBuild(req, "buildhost", kRuntime, {}, {});
    REQUIRE(next3.has_value());
    REQUIRE_EQ(next3->testCaseId, "build-runtime");
}

class NullStreamBuf final : public std::streambuf
{
protected:
    int_type overflow(int_type ch) override { return traits_type::not_eof(ch); }
    std::streamsize xsputn(const char*, std::streamsize count) override { return count; }
};

class ScopedSilenceStreams
{
public:
    ScopedSilenceStreams()
        : savedCout_(std::cout.rdbuf(&nullBuf_))
        , savedCerr_(std::cerr.rdbuf(&nullBuf_))
    {}

    ~ScopedSilenceStreams()
    {
        std::cout.rdbuf(savedCout_);
        std::cerr.rdbuf(savedCerr_);
    }

    ScopedSilenceStreams(const ScopedSilenceStreams&) = delete;
    ScopedSilenceStreams& operator=(const ScopedSilenceStreams&) = delete;

private:
    NullStreamBuf nullBuf_;
    std::streambuf* savedCout_;
    std::streambuf* savedCerr_;
};

void runSimulationSeedRange(std::uint64_t firstSeed, std::uint64_t lastSeed)
{
    ScopedSilenceStreams silence;
    for (std::uint64_t seed = firstSeed; seed <= lastSeed; ++seed) {
        const auto stats = runSimulationSeed(seed, false);
        REQUIRE(stats.requestsSubmitted >= 3);
    }
}

void testDeterministicSimulationFuzzerInvariants1() { runSimulationSeedRange(1, 12); }
void testDeterministicSimulationFuzzerInvariants2() { runSimulationSeedRange(13, 24); }
void testDeterministicSimulationFuzzerInvariants3() { runSimulationSeedRange(25, 36); }
void testDeterministicSimulationFuzzerInvariants4() { runSimulationSeedRange(37, 48); }

void testStarvationFreedomContinuousArrivalsFullMachineAndMisprediction()
{
    // Explicitly covers all 4 duration-misprediction regimes (3x overrun, 0.2x speedup, bimodal, alternating)
    // x all 3 queue regimes (same queue, 3 queues, fresh queue per arriving request) with full-machine CPU,
    // full-machine RAM, and exclusive no-history jobs in the first 3 requests under continuous arrivals.
    ScopedSilenceStreams silence;
    for (std::uint64_t seed = 0; seed < 12; ++seed) {
        const auto stats = runContinuousArrivalStarvationSeed(seed, false);
        REQUIRE(stats.requestsSubmitted >= 3);
    }
    // Regression seed 688: stalled older request in chat-2 drained remote-1 for full-cpu, then had freshly-drained
    // remote-1 snatched by chat-1 (queueCpu=0) because another chat-2 request was using local (queueCpu=4.5).
    REQUIRE(runContinuousArrivalStarvationSeed(688, false).requestsSubmitted >= 3);
}

void runPureScenarioBatch(ScenarioMode mode, std::uint64_t firstSeed, std::uint64_t lastSeed)
{
    ScopedSilenceStreams silence;
    for (std::uint64_t seed = firstSeed; seed <= lastSeed; ++seed) {
        const auto stats = runScenarioSeed(mode, seed, false);
        REQUIRE(stats.requestsSubmitted >= 3);
    }
}

void testPureScenarioLocalForeignLoad()
{
    ScopedSilenceStreams silence;
    for (std::uint64_t seed = 1; seed <= 8; ++seed) {
        REQUIRE(runScenarioSeed(ScenarioMode::PureLocalForeignLoad, seed, false).requestsSubmitted >= 3);
    }
    // Regression seed 172: dynamic foreign load under speedup-0.2x.
    REQUIRE(runScenarioSeed(ScenarioMode::PureLocalForeignLoad, 172, false).remoteRunsUnderLocalForeignLoad > 0);
}

void testPureScenarioFlapping() { runPureScenarioBatch(ScenarioMode::PureFlapping, 1, 8); }
void testPureScenarioPriorityInversion() { runPureScenarioBatch(ScenarioMode::PurePriorityInversion, 1, 8); }
void testPureScenarioResourceChaos() { runPureScenarioBatch(ScenarioMode::PureResourceChaos, 1, 8); }
void testPureScenarioReplaceStorm() { runPureScenarioBatch(ScenarioMode::PureReplaceStorm, 1, 8); }
void testPureScenarioProofReuse() { runPureScenarioBatch(ScenarioMode::PureProofReuse, 1, 8); }
void testPureScenarioHeteroFleet() { runPureScenarioBatch(ScenarioMode::PureHeteroFleet, 1, 8); }
void testPureScenarioAsyncProbes() { runPureScenarioBatch(ScenarioMode::PureAsyncProbes, 1, 8); }
void testPureScenarioLifecycle() { runPureScenarioBatch(ScenarioMode::PureLifecycle, 1, 8); }

void testMixedScenarioBatch1()
{
    ScopedSilenceStreams silence;
    for (std::uint64_t seed = 1; seed <= 8; ++seed) {
        REQUIRE(runScenarioSeed(ScenarioMode::RandomMix, seed, false).requestsSubmitted >= 3);
    }
    // Regression seed 45: teardownRunner must not permanently exclude recovered remote servers.
    REQUIRE(runScenarioSeed(ScenarioMode::RandomMix, 45, false).requestsSubmitted >= 3);
}

void testMixedScenarioBatch2()
{
    ScopedSilenceStreams silence;
    for (std::uint64_t seed = 9; seed <= 16; ++seed) {
        REQUIRE(runScenarioSeed(ScenarioMode::RandomMix, seed, false).requestsSubmitted >= 3);
    }
    // Regression seed 557: homeless active request after home drop with split LocalBuildOutput prerequisites.
    REQUIRE(runScenarioSeed(ScenarioMode::RandomMix, 557, false).requestsSubmitted >= 3);
}

void testMixedScenarioBatch3()
{
    ScopedSilenceStreams silence;
    for (std::uint64_t seed = 17; seed <= 24; ++seed) {
        REQUIRE(runScenarioSeed(ScenarioMode::RandomMix, seed, false).requestsSubmitted >= 3);
    }
    // Regression seed 503896635: parallel lost runs in one SSH drop & bounded new-queue activation.
    REQUIRE(runScenarioSeed(ScenarioMode::RandomMix, 503896635, false).requestsSubmitted >= 3);
}

void testParserAndProtocolPropertyFuzzing()
{
    runParserPropertyFuzz(0x5eedd35cULL, 400);
}

void testRealBoundarySocketIpcAndBwrapLogContract()
{
    // Exercises the real Unix domain socket Acceptor + serveConnection + peer-UID check + read-log IPC,
    // plus real bwrap mount-namespace isolation when nested bwrap is permitted on this host.
    SimulatedServiceFixture f("real-boundary-ipc", Clock::now());
    const auto wsDir = f.addRunner("local", RunnerOpts{}.cpu(8.0f, 8, 80.0f).disk(50'000 * mib, "ext4:1", f.root / "ws").slice(8.0).sampleAt(std::chrono::hours(1), std::chrono::milliseconds(10)));
    writeFile(wsDir / "hidden-logs" / "run-1.log", "BOUNDARY_FAILURE_SENTINEL_LINE\nsecond line\n");
    f.addJob("tests-fail", "tests", "false");
    f.start({}, false);
    f.recordRun("tests-fail", "local", 1.0, 2.0, 128 * mib, 64 * mib, 8 * mib);

    ServiceHooks hooks;
    hooks.simulated = true;
    hooks.prepareWorkspace = [wsDir](const Request&, const std::string& runner, const LocalExecutionDisk&) {
        return Workspace::makeSimulatedForTest(runner, wsDir);
    };
    hooks.startRun = [&, wsDir](const Request&, const Decision& dec, const TestCase&) {
        const auto runLog = wsDir / "logs" / (dec.run.id + ".log");
        std::filesystem::create_directories(runLog.parent_path());
        writeFile(runLog, "BOUNDARY_FAILURE_SENTINEL_LINE\nfrom real unix ipc\n");
        f.service->completeRunForTest({dec.run.id, 1, true, 0.2, "", {}, {}, false});
        f.wakeup->changed.notify_one();
    };
    f.setHooks(std::move(hooks));

    const auto& sockPath = f.config.socketPath;
    const SocketAddress address(sockPath);
    const FileDescriptor listening(socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0));
    REQUIRE(listening.get() >= 0);
    REQUIRE_EQ(bind(listening.get(), address.get(), address.size()), 0);
    REQUIRE_EQ(listen(listening.get(), 16), 0);

    Connections connections;
    std::thread loop([&] { f.service->run(); });
    {
        Acceptor acceptor(listening.get(), *f.service, connections);

        auto rpcOverRealSocket = [&](const nlohmann::json& payload) -> nlohmann::json {
            const FileDescriptor fd(socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0));
            REQUIRE(fd.get() >= 0);
            REQUIRE_EQ(connect(fd.get(), address.get(), address.size()), 0);
            REQUIRE(sendLine(fd.get(), payload));
            std::string buf;
            const auto line = receiveLine(fd.get(), buf);
            REQUIRE(line.has_value());
            return nlohmann::json::parse(*line);
        };

        // Submit through the real Unix socket (zero concurrency hazard with Service::run).
        const auto sub = rpcOverRealSocket({{"command", "run"},
                                            {"workdir", f.root.string()},
                                            {"exec", "echo BOUNDARY_FAILURE_SENTINEL_LINE; exit 1"},
                                            {"kind", "check"},
                                            {"label", "boundary-fail"}});
        REQUIRE(!sub.contains("error"));
        const auto reqId = sub.at("id").get<std::uint64_t>();

        nlohmann::json st;
        const auto waitDeadline = Clock::now() + std::chrono::seconds(10);
        while (Clock::now() < waitDeadline) {
            st = rpcOverRealSocket({{"command", "status"}, {"id", reqId}});
            if (st.value("state", std::string{}) == "failed") {
                break;
            }
            std::this_thread::sleep_for(std::chrono::milliseconds(10));
        }
        REQUIRE_EQ(st.at("state").get<std::string>(), "failed");
        REQUIRE_EQ(st.at("jobs").size(), std::size_t{1});
        const auto jobId = st.at("jobs")[0].at("id").get<std::string>();
        REQUIRE_EQ(st.at("jobs")[0].at("exit").get<int>(), 1);
        REQUIRE(st.at("jobs")[0].at("log_tail").get<std::string>().find("BOUNDARY_FAILURE_SENTINEL_LINE") !=
                std::string::npos);

        const auto readRep = rpcOverRealSocket({{"command", "read-log"}, {"id", reqId}, {"job", jobId}});
        REQUIRE(!readRep.contains("error"));
        REQUIRE(readRep.at("text").get<std::string>().find("BOUNDARY_FAILURE_SENTINEL_LINE") != std::string::npos);

        // If real nested bwrap is allowed on this host (not already inside an outer unprivileged sandbox),
        // prove a client whose mount namespace hides wsDir/logs behind tmpfs still gets log_tail + read-log.
        const auto probe = runLocal({"/usr/bin/bwrap", "--ro-bind", "/", "/", "/bin/true"});
        if (probe.status == 0) {
            const std::string pyCheck =
                "import json, os, socket, sys\n"
                "sock, rid, job_id, hidden = sys.argv[1], int(sys.argv[2]), sys.argv[3], sys.argv[4]\n"
                "assert not any(os.scandir(hidden))\n"
                "def rpc(obj):\n"
                "    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as s:\n"
                "        s.connect(sock)\n"
                "        s.sendall((json.dumps(obj)+'\\n').encode())\n"
                "        b = b''\n"
                "        while b'\\n' not in b: b += s.recv(65536)\n"
                "    return json.loads(b.decode().splitlines()[0])\n"
                "st = rpc({'command': 'status', 'id': rid})\n"
                "assert not os.path.exists(st['jobs'][0]['log'])\n"
                "assert 'BOUNDARY_FAILURE_SENTINEL_LINE' in st['jobs'][0]['log_tail']\n"
                "rl = rpc({'command': 'read-log', 'id': rid, 'job': job_id})\n"
                "assert 'BOUNDARY_FAILURE_SENTINEL_LINE' in rl['text']\n";
            const auto bwrapRes = runLocal(
                {"/usr/bin/bwrap", "--ro-bind", "/", "/", "--dev", "/dev", "--proc", "/proc",
                 "--bind", f.root.string(), f.root.string(), "--tmpfs", (wsDir / "logs").string(),
                 "/usr/bin/python3", "-I", "-B", "-c", pyCheck, sockPath.string(), std::to_string(reqId),
                 jobId, (wsDir / "logs").string()});
            REQUIRE_EQ(bwrapRes.status, 0);
        }

        const auto drainRep = rpcOverRealSocket({{"command", "drain"}});
        REQUIRE(drainRep.value("done", false));
        shutdown(listening.get(), SHUT_RDWR);
    }
    connections.closeAll();
    loop.join();
}

void testDistinctLossEpisodesAndBoundedMultiQueueActivation()
{
    TempDir dir("loss-episodes-and-queue-cap");
    const auto t0 = Clock::time_point{std::chrono::seconds(900)};

    // Part A: One SSH drop killing 4 parallel runs counts as 1 loss episode (not 4), so once remote-1
    // reconnects the request resumes using remote-1; 3 distinct loss episodes permanently exclude remote-1.
    {
        SimulatedServiceFixture f(dir.path, "state-a", t0, 2);
        // Keep local busy (0 free CPU) while testing remote-1 recovery so runs must pick remote-1 when eligible.
        f.addRunner("local", RunnerOpts{}.cpu(0.0f, 8));
        f.addRunner("remote-1", RunnerOpts{}.onlineControl());
        for (const char* id : {"j1", "j2", "j3", "j4"}) {
            f.addJob(id, "tests");
        }
        f.start();
        for (const char* id : {"j1", "j2", "j3", "j4"}) {
            f.recordRunOnAll(id, 1.0, 5.0, 128 * mib, 64 * mib, 8 * mib);
        }

        auto req = f.makeReq("wt-a", {QueueItem{"j1", makeKey(1), false, false, {}},
                                      QueueItem{"j2", makeKey(2), false, false, {}},
                                      QueueItem{"j3", makeKey(3), false, false, {}},
                                      QueueItem{"j4", makeKey(4), false, false, {}}});
        REQUIRE(!f.service->submitPreparedForTest(req).contains("error"));
        f.service->stepForTest();
        REQUIRE_EQ(f.started.size(), std::size_t{4});
        for (const auto& dec : f.started) {
            REQUIRE_EQ(dec.runnerId, "remote-1");
        }

        auto dropAndReconnect = [&](const std::string& reason) {
            const auto dropped = f.started;
            f.started.clear();
            for (const auto& dec : dropped) {
                RunResult lost;
                lost.runId = dec.run.id;
                lost.lost = true;
                lost.error = reason;
                f.service->completeRunForTest(lost);
            }
            f.service->stepForTest();
            f.addDynamicRunner("remote-1");
            f.service->stepForTest();
        };

        dropAndReconnect("simulated SSH drop #1");
        REQUIRE_EQ(f.started.size(), std::size_t{4});
        for (const auto& dec : f.started) {
            REQUIRE_EQ(dec.runnerId, "remote-1");
        }

        dropAndReconnect("simulated SSH drop #2");
        REQUIRE_EQ(f.started.size(), std::size_t{4});

        dropAndReconnect("simulated SSH drop #3");
        REQUIRE_EQ(f.started.size(), std::size_t{0});
    }

    // Part B: New equal-priority queues may enter up to maxActiveRequests distinct queues (so a spamming
    // queue never locks out another), but cannot bypass maxActiveRequests unboundedly; higher priority/category still can.
    {
        SimulatedServiceFixture f(dir.path, "state-b", t0, 2);
        f.addRunner("local", RunnerOpts{}.cpu(0.0f, 8, 80.0f).slice(8.0));
        f.addJob("j1", "tests");
        f.start();
        f.recordRun("j1", "local", 2.0, 10.0, 128 * mib, 64 * mib, 8 * mib);

        std::uint64_t seq = 1;
        auto submitQueue = [&](const std::string& queueName, PriorityKey prio) {
            const auto k = seq++;
            auto req = f.makeReq("wt-b-" + std::to_string(k), {QueueItem{"j1", makeKey(k), false, false, {}}},
                                 queueName, std::move(prio));
            req->submittedAt = std::chrono::system_clock::now() + std::chrono::milliseconds(k);
            const auto rep = f.service->submitPreparedForTest(req);
            f.service->stepForTest();
            return f.service->commandForTest({{"command", "status"}, {"id", rep.at("id")}});
        };

        REQUIRE_EQ(submitQueue("c1", PriorityKey{0}).at("state").get<std::string>(), "active");
        REQUIRE_EQ(submitQueue("c1", PriorityKey{0}).at("state").get<std::string>(), "active");
        // 3: distinct queue c2 enters because activeQueuedQueues (1) < maxActiveRequests (2).
        REQUIRE_EQ(submitQueue("c2", PriorityKey{0}).at("state").get<std::string>(), "active");
        // 4: distinct queue c3 must wait (activeQueuedQueues == 2 == maxActiveRequests).
        REQUIRE_EQ(submitQueue("c3", PriorityKey{0}).at("state").get<std::string>(), "waiting");
        // 5: higher priority inside an already-active queue c1 activates immediately (outranksOwnQueue).
        REQUIRE_EQ(submitQueue("c1", PriorityKey(std::vector<std::int64_t>{0, 100})).at("state").get<std::string>(), "active");
        // 6: a 4th queue c4 even with higher priority waits because queues do not preempt other queues.
        REQUIRE_EQ(submitQueue("c4", PriorityKey(std::vector<std::int64_t>{0, 100})).at("state").get<std::string>(), "waiting");
    }
}

void testSshConnectionsSafetyAndRefusedRace()
{
    TempDir dir("ssh");
    const auto binDir = dir.path / "bin";
    const auto ctlDir = dir.path / "ctl";
    std::filesystem::create_directories(binDir);
    std::filesystem::create_directories(ctlDir);

    // Fake `ssh` executable: succeeds cleanly for ControlMaster open (`-f`), `-O exit`, `-O check`,
    // and simulates a brief delay on `-f` so concurrent closeMachine() reliably races against in-flight users.
    const auto fakeSsh = binDir / "ssh";
    writeFile(fakeSsh,
              "#!/bin/sh\n"
              "for arg in \"$@\"; do\n"
              "  if [ \"$arg\" = \"-f\" ]; then\n"
              "    sleep 0.05\n"
              "    exit 0\n"
              "  fi\n"
              "done\n"
              "exit 0\n");
    chmod(fakeSsh.c_str(), 0755);

    const char* oldPath = std::getenv("PATH");
    const ScopedEnv pathEnv("PATH", binDir.string() + (oldPath ? std::string(":") + oldPath : std::string{}));

    // Fork a child so pre-fix `std::terminate()` (from noexcept release() calling machines.at()) fails cleanly
    // as a test assertion rather than aborting the whole test process.
    const pid_t pid = fork();
    REQUIRE(pid >= 0);
    if (pid == 0) {
        auto& ssh = SshConnections::instance();
        ssh.setControlDirectory(ctlDir);

        // 1. closeMachine() while a user holds a connection must not crash release() or failed() or refused().
        const auto id1 = ssh.acquire("ssh-host");
        ssh.closeMachine("ssh-host");
        ssh.failed("ssh-host", id1);
        static_cast<void>(ssh.refused("ssh-host", id1));
        ssh.release("ssh-host", id1);

        std::atomic<bool> stop{false};
        std::vector<std::thread> workers;
        for (int t = 0; t < 4; ++t) {
            workers.emplace_back([&] {
                for (int i = 0; i < 20 && !stop.load(); ++i) {
                    const auto id = ssh.acquire("ssh-host-race");
                    std::this_thread::sleep_for(std::chrono::milliseconds(1));
                    ssh.release("ssh-host-race", id);
                }
            });
        }
        std::thread closer([&] {
            for (int i = 0; i < 25; ++i) {
                ssh.closeMachine("ssh-host-race");
                std::this_thread::sleep_for(std::chrono::milliseconds(2));
            }
            stop.store(true);
        });
        for (auto& w : workers) {
            w.join();
        }
        closer.join();

        // 3. refused() race: two users share a connection, the first releases just before the second
        //    reports MaxSessions refusal (`users` dropped back to 1). refused() must still allow retrying once
        //    rather than falsely treating MaxSessions as ConnectionLost, while a lone user never loops forever.
        const auto r1 = ssh.acquire("ssh-host-refused");
        const auto r2 = ssh.acquire("ssh-host-refused");
        if (r1 != r2) {
            _exit(11);
        }
        ssh.release("ssh-host-refused", r1);
        if (!ssh.refused("ssh-host-refused", r2)) {
            _exit(12);
        }
        const auto lone = ssh.acquire("ssh-host-lone");
        const bool loneRetry = ssh.refused("ssh-host-lone", lone);
        ssh.release("ssh-host-lone", lone);
        if (loneRetry) {
            _exit(13);
        }
        ssh.closeAll();
        _exit(0);
    }
    int status = 0;
    while (waitpid(pid, &status, 0) < 0 && errno == EINTR) {
    }
    REQUIRE(WIFEXITED(status));
    REQUIRE_EQ(WEXITSTATUS(status), 0);
}

void testSchedulerRunnersConcurrency()
{
    TempDir dir("runners-race");
    const auto t0 = Clock::now();
    auto makeSampler = [&](const std::string& addr) {
        Runner r;
        r.init(addr.c_str(), {dir.path.string()}, 80.0f);
        auto res = makeResources(4.0f, 8, 8'000 * mib, 16'000 * mib, 50'000 * mib, dir.path.string(), "ext4:1");
        return std::make_unique<RunnerSampler>(std::move(r), ResourceSample{res, t0, std::chrono::milliseconds(1), nullptr});
    };
    SampledRunners initial;
    initial.push_back(makeSampler("local"));
    Scheduler scheduler;
    scheduler.init(dir.path / "history", {}, std::move(initial));

    // Concurrent RunSampler-style reader calling scheduler.resources("local") while main thread mutates runners.
    // Wait until the reader thread has actually entered its loop so heavy CPU load cannot finish the
    // mutator loop and set `done = true` before the reader ever gets scheduled.
    std::mutex readyMu;
    std::condition_variable readyCv;
    bool readerStarted = false;
    std::atomic<bool> done{false};
    std::atomic<std::size_t> observed{0};
    std::thread reader([&] {
        bool signaled = false;
        do {
            if (scheduler.resources("local").has_value()) {
                observed.fetch_add(1, std::memory_order_relaxed);
            }
            static_cast<void>(scheduler.resources("remote-0"));
            if (!signaled) {
                {
                    std::lock_guard lock(readyMu);
                    readerStarted = true;
                }
                readyCv.notify_one();
                signaled = true;
            }
        } while (!done.load(std::memory_order_relaxed));
    });
    {
        std::unique_lock lock(readyMu);
        readyCv.wait(lock, [&] { return readerStarted; });
    }
    for (int i = 0; i < 150; ++i) {
        for (int k = 0; k < 8; ++k) {
            scheduler.addOrUpdateRunner(makeSampler("remote-" + std::to_string(k)));
        }
        for (int k = 0; k < 8; ++k) {
            scheduler.removeRunner("remote-" + std::to_string(k));
        }
    }
    done.store(true, std::memory_order_relaxed);
    reader.join();
    REQUIRE(observed.load() > 0);
}

void testRunnerLifecycleReloadResumeAndLostDrain()
{
    SimulatedServiceFixture f("lifecycle", Clock::time_point{std::chrono::seconds(1000)});
    const auto cfgPath = f.root / "config.json";
    const auto wsLocal = f.addRunner("local", RunnerOpts{}.cpu(8.0f, 8, 80.0f).slice(8.0));
    const auto wsRemote = f.addRunner("remote-1", RunnerOpts{}.cpu(8.0f, 8, 80.0f).slice(8.0));

    auto writeCfg = [&](bool includeRemote, bool remoteEnabled) {
        nlohmann::json servers = nlohmann::json::array();
        if (includeRemote) {
            servers.push_back({{"alias", "remote-1"}, {"enabled", remoteEnabled}, {"cpu_target_percent", 80},
                               {"disks", nlohmann::json::array({wsRemote.string()})}});
        }
        nlohmann::json cfg{
            {"schema", 1},
            {"local", {{"cpu_target_percent", 80}, {"disks", nlohmann::json::array({wsLocal.string()})}}},
            {"servers", servers},
        };
        writeFile(cfgPath, cfg.dump(2));
    };
    writeCfg(true, true);

    CliOptions opts;
    opts.noConfig = true;
    opts.configPath = cfgPath;
    opts.stateDir = f.config.stateDir;
    opts.runtimeDir = f.root / "runtime";
    opts.socketPath = f.root / "runtime" / "socket";
    f.config = loadConfig(opts);
    f.addJob("j1", "tests");
    f.addJob("j2", "tests");
    f.start({}, true, opts);
    for (const char* id : {"j1", "j2"}) {
        f.recordRunOnAll(id, 2.0, 10.0, 128 * mib, 64 * mib, 8 * mib);
    }

    auto req = f.makeReq("wt", {QueueItem{"j1", makeKey(1), false, false, {}},
                                QueueItem{"j2", makeKey(2), false, false, {}}});
    f.service->submitPreparedForTest(req);
    f.service->stepForTest();
    REQUIRE_EQ(f.started.size(), std::size_t{2});
    REQUIRE_EQ(f.started[0].runnerId, "remote-1");
    REQUIRE_EQ(f.started[1].runnerId, "remote-1");

    auto runnerState = [&]() -> std::string {
        const auto st = f.service->commandForTest({{"command", "status"}});
        for (const auto& m : st.at("machines")) {
            if (m.at("runner").get<std::string>() == "remote-1") {
                return m.at("state").get<std::string>();
            }
        }
        return {};
    };

    writeCfg(true, false);
    REQUIRE(!f.service->commandForTest({{"command", "reload"}}).contains("error"));
    REQUIRE_EQ(runnerState(), "draining");
    writeCfg(true, true);
    REQUIRE(!f.service->commandForTest({{"command", "reload"}}).contains("error"));
    REQUIRE_EQ(runnerState(), "online");

    // Case 2: remove from config -> Draining (unconfigured); resume must be rejected (no ghost Online runner).
    writeCfg(false, false);
    REQUIRE(!f.service->commandForTest({{"command", "reload"}}).contains("error"));
    REQUIRE_EQ(runnerState(), "draining");
    const auto badResume = f.service->commandForTest({{"command", "resume"}, {"runner", "remote-1"}});
    REQUIRE(badResume.contains("error"));
    REQUIRE_EQ(runnerState(), "draining");

    // Case 3: re-add to config enabled while still Draining with live jobs -> must return Online (not Offline).
    writeCfg(true, true);
    REQUIRE(!f.service->commandForTest({{"command", "reload"}}).contains("error"));
    REQUIRE_EQ(runnerState(), "online");

    // Case 4: manual drain -> Draining; one of the 2 running jobs reports lost -> must stay Draining (not Offline).
    REQUIRE(!f.service->commandForTest({{"command", "drain"}, {"runner", "remote-1"}}).contains("error"));
    REQUIRE_EQ(runnerState(), "draining");
    RunResult lostOne;
    lostOne.runId = f.started[0].run.id;
    lostOne.lost = true;
    lostOne.error = "simulated SSH drop while draining";
    f.service->completeRunForTest(lostOne);
    f.service->stepForTest();
    REQUIRE_EQ(runnerState(), "draining");
}

void testIpcValidationUtf8StorageAndDrainShutdown()
{
    TempDir dir("ipc");

    const auto maxId = parseId("18446744073709551615");
    REQUIRE(maxId.has_value());
    REQUIRE_EQ(*maxId, std::numeric_limits<std::uint64_t>::max());
    REQUIRE(!parseId("18446744073709551616").has_value());

    // 2. sendLine with invalid UTF-8 bytes does not throw / terminate.
    int sp[2]{-1, -1};
    REQUIRE_EQ(socketpair(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0, sp), 0);
    const FileDescriptor sockA(sp[0]);
    const FileDescriptor sockB(sp[1]);
    nlohmann::json badUtf8 = errorReply(std::string("binary\xff\xfe\x80tail"));
    REQUIRE(sendLine(sockA.get(), badUtf8));
    std::string recvBuf;
    const auto received = receiveLine(sockB.get(), recvBuf);
    REQUIRE(received.has_value());
    const auto parsed = nlohmann::json::parse(*received);
    REQUIRE(parsed.contains("error"));

    // 3. saveEndedRequestRecord out-of-order completion must not delete the freshly finished lower ID.
    const auto endedDir = dir.path / "ended-store";
    saveEndedRequestRecord(endedDir, 2, {{"id", 2}, {"state", "passed"}}, 2);
    std::this_thread::sleep_for(std::chrono::milliseconds(15));
    saveEndedRequestRecord(endedDir, 3, {{"id", 3}, {"state", "passed"}}, 2);
    std::this_thread::sleep_for(std::chrono::milliseconds(15));
    saveEndedRequestRecord(endedDir, 1, {{"id", 1}, {"state", "passed"}}, 2);
    REQUIRE(loadEndedRequestRecord(endedDir, 1).has_value());
    REQUIRE(loadEndedRequestRecord(endedDir, 3).has_value());
    REQUIRE(!loadEndedRequestRecord(endedDir, 2).has_value());

    SimulatedServiceFixture f(dir.path, "state", Clock::now());
    f.addRunner("local", RunnerOpts{}.cpu(4.0f, 8, 80.0f).ram(8'000 * mib, 16'000 * mib).slice(8.0));
    f.start();
    auto& service = *f.service;

    // Malformed optional fields must be rejected by Service::answer() and never crash Service::handle().
    const auto badReadLogAnswer = service.answer({{"command", "read-log"}, {"id", 1}, {"job", "j1"}, {"max_bytes", "oops"}}, nullptr);
    REQUIRE(badReadLogAnswer.contains("error"));
    const auto badStopJobsAnswer = service.answer({{"command", "stop-jobs"}, {"id", 1}, {"stop_admission", "nope"}}, nullptr);
    REQUIRE(badStopJobsAnswer.contains("error"));
    const auto badReadLogHandle = service.commandForTest({{"command", "read-log"}, {"id", 1}, {"job", "j1"}, {"max_bytes", "oops"}});
    REQUIRE(badReadLogHandle.contains("error"));
    for (const auto& badOffset : {nlohmann::json(-1), nlohmann::json("0"), nlohmann::json(1.5)}) {
        REQUIRE(service.answer({{"command", "read-log"}, {"id", 1}, {"job", "j1"}, {"offset", badOffset}}, nullptr)
                    .contains("error"));
        REQUIRE(service.commandForTest({{"command", "read-log"}, {"id", 1}, {"job", "j1"}, {"offset", badOffset}})
                    .contains("error"));
    }
    const auto nullPrioSubmit = service.submitPreparedForTest(
        std::make_shared<Request>(), {{"command", "submit"}, {"priority", nullptr}});
    REQUIRE(!nullPrioSubmit.contains("error"));
    service.stepForTest();

    // events.jsonl larger than 64 KiB still reports progress_unfinished for the trailing started check.
    const auto reqEv = makePreparedRequest(
        dir.path / "wt-ev", {{"j1", TestCase{{}, "j1", "tests", "true", ""}}}, {QueueItem{"j1", makeKey(901), false, false, {}}});
    const auto evSub = service.submitPreparedForTest(reqEv);
    service.stepForTest();
    const auto snap = service.snapshotForTest();
    REQUIRE_EQ(snap.running.size(), std::size_t{1});
    const auto runId = snap.running.front().runId;
    const auto wsRoot = dir.path / ("sim-ws-local-" + std::to_string(evSub.at("id").get<std::uint64_t>()));
    const auto eventsPath = wsRoot / "data" / "runs" / runId / "control" / "progress" / "events.jsonl";
    {
        std::ostringstream oss;
        for (int i = 0; i < 900; ++i) {
            oss << "{\"event\":\"start\",\"kind\":\"test\",\"key\":\"k" << i << "\",\"name\":\"done_test_" << i
                << "_padding_padding_padding\"}\n";
            oss << "{\"event\":\"finish\",\"kind\":\"test\",\"key\":\"k" << i << "\",\"outcome\":\"passed\"}\n";
        }
        oss << "{\"event\":\"start\",\"kind\":\"test\",\"key\":\"tail_active\",\"name\":\"trailing_live_check\"}\n";
        writeFile(eventsPath, oss.str());
    }
    const auto evStatus = service.commandForTest({{"command", "status"}, {"id", evSub.at("id")}});
    REQUIRE_EQ(evStatus.at("jobs").size(), std::size_t{1});
    REQUIRE(evStatus.at("jobs")[0].contains("progress_unfinished"));
    REQUIRE_EQ(evStatus.at("jobs")[0].at("progress_unfinished").at(0).get<std::string>(), "trailing_live_check");

    service.commandForTest({{"command", "cancel"}, {"id", evSub.at("id")}});
    RunResult lostAfterCancel;
    lostAfterCancel.runId = runId;
    lostAfterCancel.lost = true;
    lostAfterCancel.error = "lost after cancel";
    service.completeRunForTest(lostAfterCancel);
    service.stepForTest();
    const auto postCancelStatus = service.commandForTest({{"command", "status"}, {"id", evSub.at("id")}});
    REQUIRE_EQ(postCancelStatus.at("state").get<std::string>(), "cancelled");
    REQUIRE(postCancelStatus.at("jobs")[0].at("state").get<std::string>() != "running");

    // Service::run() exiting via `drain` must set `closed = true`, so a post-exit answer() never deadlocks.
    {
        ScopedServiceLoop loop(service);
        REQUIRE(!loop.drain().contains("error"));
    }
    // Calling answer() after drain finished must return immediately with an error (before the fix it hung forever).
    std::promise<nlohmann::json> afterDrain;
    auto afterDrainFut = afterDrain.get_future();
    std::thread postDrainCaller([&] {
        afterDrain.set_value(service.answer({{"command", "status"}}, nullptr));
    });
    REQUIRE(afterDrainFut.wait_for(std::chrono::seconds(2)) == std::future_status::ready);
    const auto afterDrainReply = afterDrainFut.get();
    REQUIRE(afterDrainReply.contains("error"));
    postDrainCaller.join();
}

void testProofReuseDeadlockAndPerRequestTestCases()
{
    TempDir dir("proofs-tc");

    // Part 1: Concurrent request proves all jobs of a newly-activated request before workspace creation.
    {
        std::size_t workspacesCreated = 0;
        SimulatedServiceFixture f(dir.path, "s1", Clock::time_point{std::chrono::seconds(2000)}, 1);
        f.addRunner("local", RunnerOpts{}.cpu(8.0f, 8, 80.0f).slice(8.0));
        f.addJob("j1", "tests");
        f.start({}, false);
        f.recordRun("j1", "local", 1.0, 5.0, 128 * mib, 64 * mib, 8 * mib);
        f.installSimulatedHooks([&](const Request&, const std::string& runner, const LocalExecutionDisk&) {
            ++workspacesCreated;
            return Workspace::makeSimulatedForTest(runner, dir.path / ("ws-run-" + std::to_string(workspacesCreated)));
        });

        auto makeReq = [&](const std::string& tag, bool withTail) {
            std::vector<QueueItem> items{QueueItem{"j1", makeKey(500), true, true, {}}};
            if (withTail) {
                // Keep a dependent queued job in req1 so req1 still holds its active slot while j1 runs,
                // ensuring req2 stays waiting until j1 finishes and records the proof.
                QueueItem tail{"j1", makeKey(501), false, false, {{makeKey(500), DependencyRequirement::Success}}};
                tail.occurrenceId = "j1#tail";
                items.push_back(std::move(tail));
            }
            return f.makeReq(tag, std::move(items));
        };

        const auto sub1 = f.service->submitPreparedForTest(makeReq("wt1", true));
        const auto sub2 = f.service->submitPreparedForTest(makeReq("wt2", false));
        f.service->stepForTest();
        REQUIRE_EQ(f.started.size(), std::size_t{1});

        f.completeOk(f.started[0].run.id);
        f.service->stepForTest();
        REQUIRE_EQ(f.started.size(), std::size_t{2});
        f.completeOk(f.started[1].run.id);
        f.service->stepForTest();

        // Request 1 passed and recorded proof for key(500). Request 2 must immediately prune j1 as Proven and pass
        // without deadlocking or even creating a workspace.
        const auto st1 = f.service->commandForTest({{"command", "status"}, {"id", sub1.at("id")}});
        const auto st2 = f.service->commandForTest({{"command", "status"}, {"id", sub2.at("id")}});
        REQUIRE_EQ(st1.at("state").get<std::string>(), "passed");
        REQUIRE_EQ(st2.at("state").get<std::string>(), "passed");
        REQUIRE_EQ(st2.at("jobs")[0].at("state").get<std::string>(), "proven");
        REQUIRE_EQ(workspacesCreated, std::size_t{1});
    }

    // Part 2: Two ad-hoc requests sharing the default "adhoc" label with different localOnly/kind flags
    // must each obey their own TestCase definition instead of using the first-seen frozen global cache.
    {
        SimulatedServiceFixture f(dir.path, "s2", Clock::time_point{std::chrono::seconds(2100)}, 2);
        auto remoteCaps = makeTestCaps(false);
        remoteCaps.vmReason = "no KVM";
        f.addRunner("local", RunnerOpts{}.cpu(8.0f, 8, 80.0f).withCaps(makeTestCaps(true)).slice(8.0));
        f.addRunner("remote-1", RunnerOpts{}.cpu(8.0f, 8, 80.0f).withCaps(remoteCaps).slice(8.0).configOnly());
        f.start();

        auto makeAdHoc = [&](const std::string& tag, const std::string& kind, bool localOnly, std::uint64_t keyId) {
            TestCase tc{{}, "adhoc", kind, "true", ""};
            tc.localOnly = localOnly;
            tc.adHoc = true;
            QueueItem item{"adhoc", makeKey(keyId), false, false, {}};
            item.recordHistory = false;
            auto req = makePreparedRequest(dir.path / tag, {{"adhoc", tc}}, {item});
            req->adHoc = true;
            req->base = "adhoc";
            return req;
        };

        f.service->submitPreparedForTest(makeAdHoc("adhoc-a", "check", false, 701));
        f.service->stepForTest();
        REQUIRE_EQ(f.started.size(), std::size_t{1});
        REQUIRE_EQ(f.started[0].runnerId, "remote-1");

        f.completeOk(f.started[0].run.id);
        f.service->stepForTest();

        f.service->submitPreparedForTest(makeAdHoc("adhoc-b", "vm", true, 702));
        f.service->stepForTest();
        REQUIRE_EQ(f.started.size(), std::size_t{2});
        REQUIRE_EQ(f.started[1].runnerId, "local");
    }
}

// Gate runner servers verify and decide whether jobs pass, but nothing built on one is installed or run here:
// a request that exports build outputs, or asks to stay local, runs every job on this machine and hands over
// only this machine's workspace.
void testExportingRequestsBuildOnlyOnThisMachine()
{
    TempDir dir("export-local-only");

    {
        Request onlyRemote;
        onlyRemote.workspaces["remote-1"] = Workspace::makeSimulatedForTest("remote-1", dir.path / "sources-r");
        REQUIRE(exportSourceRunners(onlyRemote).empty());
        Request both;
        both.workspaces["remote-1"] = onlyRemote.workspaces.at("remote-1");
        both.workspaces["local"] = Workspace::makeSimulatedForTest("local", dir.path / "sources-l");
        both.home = "remote-1";
        both.completed["remote-1"].insert(makeKey(1));
        REQUIRE(exportSourceRunners(both) == std::vector<std::string>{"local"});
        // Evidence that is read here, never run, may come from the server whose jobs produced it.
        both.exportEvidenceOnly = true;
        REQUIRE(exportSourceRunners(both) == (std::vector<std::string>{"remote-1", "local"}));
        // A result is brought back whole from this machine alone, even beside an evidence export.
        both.exportResults = {".artifacts/footage/take"};
        REQUIRE(exportSourceRunners(both) == std::vector<std::string>{"local"});

        Request plain;
        REQUIRE(!requestMustStayLocal(plain, false));
        REQUIRE(requestMustStayLocal(plain, true));
        plain.exportPaths = {"target/release"};
        REQUIRE(requestMustStayLocal(plain, false));
        plain.exportEvidenceOnly = true;
        REQUIRE(!requestMustStayLocal(plain, false));
        plain.exportResults = {".artifacts/footage/take"};
        REQUIRE(requestMustStayLocal(plain, false));
        plain.exportResults.clear();
        plain.exportEvidenceOnly = false;
        plain.testCases["build-runtime"] = TestCase{{}, "build-runtime", "build", "true", ""};
        pinRequestToLocal(plain);
        REQUIRE(plain.testCases.at("build-runtime").localOnly);
    }

    std::size_t prepared = 0;
    SimulatedServiceFixture f(dir.path, "state", Clock::time_point{std::chrono::seconds(2300)}, 4);
    const auto caps = makeTestCaps(false);
    f.addRunner("local", RunnerOpts{}.cpu(8.0f, 8, 80.0f).withCaps(caps).slice(8.0));
    f.addRunner("remote-1", RunnerOpts{}.cpu(8.0f, 8, 80.0f).withCaps(caps).slice(8.0).configOnly());
    f.addJob("build-runtime", "build");
    f.start({}, false);
    f.installSimulatedHooks([&](const Request&, const std::string& runner, const LocalExecutionDisk&) {
        ++prepared;
        const auto root = dir.path / ("ws-" + runner + "-" + std::to_string(prepared));
        writeFile(root / "data" / "target" / "release" / "seeddesk", "BUILT-ON-" + runner);
        return Workspace::makeSimulatedForTest(runner, root);
    });

    std::uint32_t nextKey = 900;
    const auto makeReq = [&](const std::string& tag) {
        QueueItem item{"build-runtime", makeKey(nextKey++), false, false, {}};
        item.recordHistory = false;
        return f.makeReq(tag, {std::move(item)});
    };
    const auto finish = [&](const Decision& decision) {
        f.completeOk(decision.run.id);
        f.service->stepForTest();
    };

    f.service->submitPreparedForTest(makeReq("verify"));
    f.service->stepForTest();
    REQUIRE_EQ(f.started.size(), std::size_t{1});
    REQUIRE_EQ(f.started[0].runnerId, "remote-1");
    finish(f.started[0]);

    const auto exportDir = dir.path / "checkout";
    std::filesystem::create_directories(exportDir);
    auto exporting = makeReq("export");
    exporting->worktree = exportDir.string();
    exporting->exportPaths = {"target/release/seeddesk"};
    exporting->exportDir = exportDir.string();
    f.service->submitPreparedForTest(exporting);
    f.service->stepForTest();
    REQUIRE_EQ(f.started.size(), std::size_t{2});
    REQUIRE_EQ(f.started[1].runnerId, "local");
    REQUIRE(exporting->testCases.at("build-runtime").localOnly);
    finish(f.started[1]);
    REQUIRE(exporting->state == RequestState::Passed);
    REQUIRE_EQ(readFile(exportDir / "target" / "release" / "seeddesk"), "BUILT-ON-local");

    f.service->submitPreparedForTest(makeReq("pinned"), {{"local_only", true}});
    f.service->stepForTest();
    REQUIRE_EQ(f.started.size(), std::size_t{3});
    REQUIRE_EQ(f.started[2].runnerId, "local");
    finish(f.started[2]);

    auto evidence = makeReq("evidence");
    evidence->exportPaths = {".artifacts"};
    evidence->exportEvidenceOnly = true;
    f.service->submitPreparedForTest(evidence);
    f.service->stepForTest();
    REQUIRE_EQ(f.started.size(), std::size_t{4});
    REQUIRE_EQ(f.started[3].runnerId, "remote-1");
    REQUIRE(!evidence->testCases.at("build-runtime").localOnly);
    finish(f.started[3]);
}

// Evidence a request brings back is bounded: excluded build outputs never count, the smallest files come first, and
// what does not fit is named largest first.
void testEvidenceSelectionIsBoundedSmallestFirst()
{
    const std::vector<EvidenceFile> files{
        {".artifacts/footage/run/footage.mkv", 700},
        {".artifacts/footage/run/marks/1.png", 40},
        {".artifacts/footage/run/footage.json", 10},
        {".artifacts/fault-target/release/seeddesk", 5},
        {".artifacts/fault-target-notes.txt", 20},
        {".artifacts/footage/run/raw.bin", 500},
        {".artifacts/a.png", 40},
    };
    const auto selection = selectEvidenceFiles(files, {".artifacts/fault-target"}, 600);
    std::vector<std::string> selected;
    for (const auto& file : selection.selected) {
        selected.push_back(file.path);
    }
    // A sibling whose name merely starts like an exclusion stays; equal sizes keep path order.
    REQUIRE(selected == (std::vector<std::string>{".artifacts/footage/run/footage.json",
                                                   ".artifacts/fault-target-notes.txt", ".artifacts/a.png",
                                                   ".artifacts/footage/run/marks/1.png"}));
    REQUIRE_EQ(selection.selectedBytes, std::uint64_t{110});
    REQUIRE_EQ(selection.omitted.size(), std::size_t{2});
    REQUIRE_EQ(selection.omitted[0].path, std::string(".artifacts/footage/run/footage.mkv"));
    REQUIRE_EQ(selection.omitted[1].path, std::string(".artifacts/footage/run/raw.bin"));
    REQUIRE_EQ(selection.omittedBytes, std::uint64_t{1200});

    const auto everything = selectEvidenceFiles(files, {}, evidenceExportMaxBytes);
    REQUIRE_EQ(everything.selected.size(), files.size());
    REQUIRE(everything.omitted.empty());
}

// A bounded fetch of a failed job's kept VM artifacts brings back the smallest files within the bound and names the
// rest, so a chat gets journals and screenshots without a disk image.
void testBoundedArtifactFetchKeepsSmallestFiles()
{
    TempDir dir("bounded-fetch");
    const auto kept = dir.path / "failed-vm-artifacts" / "job-1";
    writeFile(kept / "journal.txt", std::string(10, 'j'));
    writeFile(kept / "screens" / "1.png", std::string(30, 'p'));
    writeFile(kept / "guest.qcow2", std::string(200, 'q'));
    std::filesystem::create_directory_symlink(dir.path, kept / "loop");
    const auto dest = dir.path / "checkout" / ".artifacts" / "vm-failures" / "req-1-job";
    const auto selection = fetchEvidenceDirectoryFromHost(Host("local"), kept.string(), dest, 100);
    REQUIRE_EQ(readFile(dest / "journal.txt"), std::string(10, 'j'));
    REQUIRE_EQ(readFile(dest / "screens" / "1.png"), std::string(30, 'p'));
    REQUIRE(!std::filesystem::exists(dest / "guest.qcow2"));
    REQUIRE(!std::filesystem::exists(dest / "loop"));
    REQUIRE_EQ(selection.selectedBytes, std::uint64_t{40});
    REQUIRE_EQ(selection.omitted.size(), std::size_t{1});
    REQUIRE_EQ(selection.omitted[0].path, std::string("guest.qcow2"));
    // Like the unbounded fetch, it never writes over evidence already fetched there.
    REQUIRE_THROWS(fetchEvidenceDirectoryFromHost(Host("local"), kept.string(), dest, 100), std::runtime_error);
}

// A request exporting evidence brings it back into the checkout however it ends: added beside what the checkout
// already holds, without excluded build outputs, without following a symbolic link, and never changing the
// request's verdict. A build output export still happens only when the request passed.
void testEvidenceExportsHoweverTheRequestEnds()
{
    std::size_t prepared = 0;
    SimulatedServiceFixture f("evidence-every-end", Clock::time_point{std::chrono::seconds(2400)}, 4);
    f.addRunner("local", RunnerOpts{}.cpu(8.0f, 8, 80.0f).withCaps(makeTestCaps(false)).slice(8.0));
    f.addJob("adhoc", "check");
    f.start({}, false);

    const auto outside = f.root / "outside";
    writeFile(outside / "secret.txt", "NOT EVIDENCE");
    f.installSimulatedHooks([&, outside](const Request&, const std::string& runner, const LocalExecutionDisk&) {
        ++prepared;
        const auto root = f.root / ("ws-" + runner + "-" + std::to_string(prepared));
        const auto artifacts = root / "data" / "artifacts";
        writeFile(artifacts / "footage" / "run" / "footage.json", "{\"run\":" + std::to_string(prepared) + "}");
        writeFile(artifacts / "footage" / "run" / "marks" / "1.png", "PNG");
        writeFile(artifacts / "fault-target" / "release" / "seeddesk", "BUILD OUTPUT");
        writeFile(root / "data" / "target" / "release" / "seeddesk", "BUILT");
        std::filesystem::create_directory_symlink(outside, artifacts / "linked");
        return Workspace::makeSimulatedForTest(runner, root);
    });

    std::uint32_t nextKey = 950;
    const auto makeReq = [&](const std::string& tag) {
        QueueItem item{"adhoc", makeKey(nextKey++), false, false, {}};
        item.recordHistory = false;
        return f.makeReq(tag, {std::move(item)});
    };
    const auto finish = [&](const Decision& decision, int exitStatus) {
        f.service->completeRunForTest(makeRunResult(decision.run.id, exitStatus));
        f.service->stepForTest();
    };

    const auto checkout = f.root / "checkout";
    writeFile(checkout / ".artifacts" / "diagnostic-output" / "attempt.log", "KEPT");
    writeFile(checkout / ".artifacts" / "footage" / "run" / "footage.json", "OLD");
    auto failed = makeReq("failed");
    failed->worktree = checkout.string();
    failed->exportPaths = {".artifacts"};
    failed->exportDir = checkout.string();
    failed->exportEvidenceOnly = true;
    failed->exportExcludes = {".artifacts/fault-target"};
    f.service->submitPreparedForTest(failed);
    f.service->stepForTest();
    REQUIRE_EQ(f.started.size(), std::size_t{1});
    finish(f.started[0], 1);
    REQUIRE(failed->state == RequestState::Failed);
    REQUIRE_EQ(readFile(checkout / ".artifacts" / "diagnostic-output" / "attempt.log"), "KEPT");
    REQUIRE_EQ(readFile(checkout / ".artifacts" / "footage" / "run" / "footage.json"), "{\"run\":1}");
    REQUIRE_EQ(readFile(checkout / ".artifacts" / "footage" / "run" / "marks" / "1.png"), "PNG");
    REQUIRE(!std::filesystem::exists(checkout / ".artifacts" / "fault-target"));
    REQUIRE(!std::filesystem::exists(checkout / ".artifacts" / "linked"));
    REQUIRE(failed->exportedPaths == std::vector<std::string>{".artifacts"});
    // The staging folder sits in the destination's parent folder, anywhere below the checkout.
    for (const auto& entry : std::filesystem::recursive_directory_iterator(checkout)) {
        REQUIRE(entry.path().filename().string().rfind(".sds-export-", 0) != 0);
    }

    // A path below a symbolic link is refused rather than followed; the request stays failed, nothing is copied.
    const auto refusedCheckout = f.root / "refused";
    std::filesystem::create_directories(refusedCheckout);
    auto refused = makeReq("refused");
    refused->worktree = refusedCheckout.string();
    refused->exportPaths = {".artifacts/linked"};
    refused->exportDir = refusedCheckout.string();
    refused->exportEvidenceOnly = true;
    f.service->submitPreparedForTest(refused);
    f.service->stepForTest();
    REQUIRE_EQ(f.started.size(), std::size_t{2});
    finish(f.started[1], 1);
    REQUIRE(refused->state == RequestState::Failed);
    REQUIRE(!std::filesystem::exists(refusedCheckout / ".artifacts" / "linked" / "secret.txt"));
    REQUIRE(refused->exportedPaths.empty());

    // A passed request whose commands never wrote the evidence path passes with nothing exported.
    const auto emptyCheckout = f.root / "empty";
    std::filesystem::create_directories(emptyCheckout);
    auto nothing = makeReq("nothing");
    nothing->worktree = emptyCheckout.string();
    nothing->exportPaths = {".artifacts/fresh-install/never-written"};
    nothing->exportDir = emptyCheckout.string();
    nothing->exportEvidenceOnly = true;
    f.service->submitPreparedForTest(nothing);
    f.service->stepForTest();
    REQUIRE_EQ(f.started.size(), std::size_t{3});
    finish(f.started[2], 0);
    REQUIRE(nothing->state == RequestState::Passed);
    REQUIRE(nothing->exportedPaths.empty());

    const auto buildCheckout = f.root / "build";
    std::filesystem::create_directories(buildCheckout);
    auto build = makeReq("build");
    build->worktree = buildCheckout.string();
    build->exportPaths = {"target/release/seeddesk"};
    build->exportDir = buildCheckout.string();
    f.service->submitPreparedForTest(build);
    f.service->stepForTest();
    REQUIRE_EQ(f.started.size(), std::size_t{4});
    finish(f.started[3], 1);
    REQUIRE(build->state == RequestState::Failed);
    REQUIRE(!std::filesystem::exists(buildCheckout / "target"));

    const auto cancelledCheckout = f.root / "cancelled";
    std::filesystem::create_directories(cancelledCheckout);
    auto cancelled = makeReq("cancelled");
    cancelled->worktree = cancelledCheckout.string();
    cancelled->exportPaths = {".artifacts/footage"};
    cancelled->exportDir = cancelledCheckout.string();
    cancelled->exportEvidenceOnly = true;
    const auto sub = f.service->submitPreparedForTest(cancelled);
    f.service->stepForTest();
    REQUIRE_EQ(f.started.size(), std::size_t{5});
    static_cast<void>(f.service->commandForTest({{"command", "cancel"}, {"id", sub.at("id")}, {"wait", false}}));
    finish(f.started[4], 143);
    REQUIRE(cancelled->state == RequestState::Cancelled);
    REQUIRE_EQ(readFile(cancelledCheckout / ".artifacts" / "footage" / "run" / "footage.json"), "{\"run\":5}");
}

void testResultExportsComeBackWholeHoweverTheRequestEnds()
{
    const std::string video(4096, 'V');
    std::size_t prepared = 0;
    std::optional<std::uint64_t> freeBytes;
    std::vector<std::filesystem::path> askedFree;
    SimulatedServiceFixture f("result-every-end", Clock::time_point{std::chrono::seconds(2500)}, 4);
    f.addRunner("local", RunnerOpts{}.cpu(8.0f, 8, 80.0f).withCaps(makeTestCaps(false)).slice(8.0));
    f.addJob("adhoc", "check");
    f.start({}, false);

    auto hooks = f.defaultHooks();
    hooks.prepareWorkspace = [&](const Request&, const std::string& runner, const LocalExecutionDisk&) {
        ++prepared;
        const auto root = f.root / ("ws-" + runner + "-" + std::to_string(prepared));
        const auto artifacts = root / "data" / "artifacts";
        writeFile(artifacts / "footage" / "take" / "footage.mkv", video);
        writeFile(artifacts / "footage" / "take" / "footage.json", "{\"take\":" + std::to_string(prepared) + "}");
        writeFile(artifacts / "footage" / "take" / "marks" / "failed.png", "PNG");
        writeFile(artifacts / "diagnostic-output" / "attempt.log", "LOG " + std::to_string(prepared));
        writeFile(artifacts / "fault-target" / "release" / "seeddesk", "BUILD OUTPUT");
        return Workspace::makeSimulatedForTest(runner, root);
    };
    hooks.freeBytesAt = [&](const std::filesystem::path& path) {
        askedFree.push_back(path);
        return freeBytes;
    };
    f.setHooks(std::move(hooks));

    std::uint32_t nextKey = 1950;
    const auto makeReq = [&](const std::string& tag, const std::filesystem::path& checkout) {
        static_cast<void>(tag);
        std::filesystem::create_directories(checkout);
        QueueItem item{"adhoc", makeKey(nextKey++), false, false, {}};
        item.recordHistory = false;
        auto req = makePreparedRequest(checkout, f.cases, {std::move(item)});
        // `make focused … EXPORT=.artifacts/footage/take`: the take whole, the rest of .artifacts as evidence.
        req->exportPaths = {".artifacts"};
        req->exportDir = checkout.string();
        req->exportEvidenceOnly = true;
        req->exportExcludes = {".artifacts/fault-target"};
        req->exportResults = {".artifacts/footage/take"};
        return req;
    };
    const auto finish = [&](const Decision& decision, int exitStatus) {
        f.service->completeRunForTest(makeRunResult(decision.run.id, exitStatus));
        f.service->stepForTest();
    };
    const auto take = std::filesystem::path(".artifacts") / "footage" / "take";

    // A failed recording comes back whole, replacing the take folder of the same name, beside its bounded evidence.
    const auto checkout = f.root / "checkout";
    writeFile(checkout / take / "stale-frame.png", "OLD TAKE");
    writeFile(checkout / ".artifacts" / "diagnostic-output" / "kept.log", "KEPT");
    auto failed = makeReq("failed", checkout);
    f.service->submitPreparedForTest(failed);
    f.service->stepForTest();
    REQUIRE_EQ(f.started.size(), std::size_t{1});
    finish(f.started[0], 1);
    REQUIRE(failed->state == RequestState::Failed);
    REQUIRE_EQ(readFile(checkout / take / "footage.mkv"), video);
    REQUIRE_EQ(readFile(checkout / take / "footage.json"), "{\"take\":1}");
    REQUIRE_EQ(readFile(checkout / take / "marks" / "failed.png"), "PNG");
    REQUIRE(!std::filesystem::exists(checkout / take / "stale-frame.png"));
    REQUIRE_EQ(readFile(checkout / ".artifacts" / "diagnostic-output" / "attempt.log"), "LOG 1");
    REQUIRE_EQ(readFile(checkout / ".artifacts" / "diagnostic-output" / "kept.log"), "KEPT");
    REQUIRE(!std::filesystem::exists(checkout / ".artifacts" / "fault-target"));
    REQUIRE(failed->exportedPaths == (std::vector<std::string>{".artifacts", ".artifacts/footage/take"}));
    REQUIRE(!askedFree.empty() && askedFree.back() == checkout / take);
    // The staging folder sits in the destination's parent folder, anywhere below the checkout.
    for (const auto& entry : std::filesystem::recursive_directory_iterator(checkout)) {
        REQUIRE(entry.path().filename().string().rfind(".sds-export-", 0) != 0);
    }

    // Without room for all of it, a passed recording fails and says what it needed; its evidence still comes back.
    const auto fullCheckout = f.root / "full";
    freeBytes = 1024;
    auto full = makeReq("full", fullCheckout);
    f.service->submitPreparedForTest(full);
    f.service->stepForTest();
    REQUIRE_EQ(f.started.size(), std::size_t{2});
    finish(f.started[1], 0);
    REQUIRE(full->state == RequestState::Failed);
    REQUIRE(full->error.rfind("'.artifacts/footage/take' needs 4.0 KiB; only 1.0 KiB is free on " +
                                  fullCheckout.string(),
                              0) == 0);
    // Neither whole nor as evidence: the evidence export leaves the result out.
    REQUIRE(!std::filesystem::exists(fullCheckout / take));
    REQUIRE_EQ(readFile(fullCheckout / ".artifacts" / "diagnostic-output" / "attempt.log"), "LOG 2");
    REQUIRE(full->exportedPaths == std::vector<std::string>{".artifacts"});

    const auto exactCheckout = f.root / "exact";
    freeBytes = video.size() + std::string("{\"take\":3}").size() + std::string("PNG").size();
    auto exact = makeReq("exact", exactCheckout);
    f.service->submitPreparedForTest(exact);
    f.service->stepForTest();
    REQUIRE_EQ(f.started.size(), std::size_t{3});
    finish(f.started[2], 0);
    REQUIRE(exact->state == RequestState::Passed);
    REQUIRE_EQ(readFile(exactCheckout / take / "footage.mkv"), video);
    freeBytes.reset();

    const auto cancelledCheckout = f.root / "cancelled";
    auto cancelled = makeReq("cancelled", cancelledCheckout);
    const auto sub = f.service->submitPreparedForTest(cancelled);
    f.service->stepForTest();
    REQUIRE_EQ(f.started.size(), std::size_t{4});
    static_cast<void>(f.service->commandForTest({{"command", "cancel"}, {"id", sub.at("id")}, {"wait", false}}));
    finish(f.started[3], 143);
    REQUIRE(cancelled->state == RequestState::Cancelled);
    REQUIRE_EQ(readFile(cancelledCheckout / take / "footage.json"), "{\"take\":4}");

    // A request that failed before writing its result has nothing to bring back, and says nothing about it; a pass
    // that wrote none is an error.
    for (const bool pass : {false, true}) {
        const auto noneCheckout = f.root / (pass ? "none-passed" : "none-failed");
        auto none = makeReq(pass ? "none-passed" : "none-failed", noneCheckout);
        none->exportResults = {".artifacts/footage/never-written"};
        const auto before = f.started.size();
        f.service->submitPreparedForTest(none);
        f.service->stepForTest();
        REQUIRE_EQ(f.started.size(), before + 1);
        finish(f.started.back(), pass ? 0 : 1);
        REQUIRE(none->state == RequestState::Failed);
        REQUIRE_EQ(none->error.find("never-written") != std::string::npos, pass);
        REQUIRE(!std::filesystem::exists(noneCheckout / ".artifacts" / "footage" / "never-written"));
    }
}

void testExportDirRestrictedToRequestWorktree()
{
    TempDir dir("export-dir-worktree");
    const auto wt = dir.path / "wt";
    const auto wtSibling = dir.path / "wt2";
    const auto outside = dir.path / "outside";
    std::filesystem::create_directories(wt / "existing" / "nested");
    std::filesystem::create_directories(wtSibling);
    std::filesystem::create_directories(outside);
    writeFile(wt / "regular-file", "not a directory\n");
    std::filesystem::create_directory_symlink(outside, wt / "link-out");
    std::filesystem::create_directory_symlink(wt / "existing", wt / "link-in");
    std::filesystem::create_directory_symlink(outside / "missing", wt / "link-dangling");
    std::filesystem::create_directory_symlink(wt, dir.path / "external-link-to-wt");

    const auto canonicalWt = std::filesystem::canonical(wt).string();
    REQUIRE_EQ(resolveExportDirWithinWorktree(wt.string(), wt.string()), canonicalWt);
    REQUIRE_EQ(resolveExportDirWithinWorktree(wt.string() + "/", wt.string()), canonicalWt);
    REQUIRE_EQ(resolveExportDirWithinWorktree((wt / "existing").string(), wt.string()),
               (std::filesystem::path(canonicalWt) / "existing").string());
    REQUIRE_EQ(resolveExportDirWithinWorktree((wt / "existing" / "future" / "deep").string(), wt.string()),
               (std::filesystem::path(canonicalWt) / "existing" / "future" / "deep").string());
    REQUIRE_EQ(resolveExportDirWithinWorktree((wt / ".artifacts" / "exp-1").string(), wt.string()),
               (std::filesystem::path(canonicalWt) / ".artifacts" / "exp-1").string());

    // Refused paths: outside, prefix sibling, relative, traversal, symlinks (out, in, dangling, external), file.
    const std::vector<std::string> refused{
        "",
        "relative/path",
        "/",
        outside.string(),
        dir.path.string(),
        wtSibling.string(),
        wt.string() + "/../outside",
        wt.string() + "/existing/../../outside",
        wt.string() + "/existing/../existing",
        wt.string() + "/./existing",
        wt.string() + "//existing",
        (wt / "link-out").string(),
        (wt / "link-out" / "child").string(),
        (wt / "link-in").string(),
        (wt / "link-in" / "child").string(),
        (wt / "link-dangling").string(),
        (wt / "link-dangling" / "child").string(),
        (dir.path / "external-link-to-wt").string(),
        (dir.path / "external-link-to-wt" / "existing").string(),
        (wt / "regular-file").string(),
        (wt / "regular-file" / "child").string(),
    };
    for (const auto& candidate : refused) {
        REQUIRE_THROWS(resolveExportDirWithinWorktree(candidate, wt.string()), std::runtime_error);
    }

    // End-to-end Service::answer check: both `submit` and `run` refuse bad export_dir before any work starts,
    // including before planning probes or dirty checks execute.
    PlanFixture fixture;
    const auto& repo = fixture.repo;
    const auto probeSentinel = fixture.dir.path / "probe-should-not-run";
    writeFile(repo / "TestJobDefinitions.json", R"({
        "groups": {}, "hub_files": [],
        "jobs": [{"id": "vm-a", "kind": "vm", "command": "echo vm"}]
    })");
    writeFile(repo / "tjm.json", R"({"a.txt": {"jobs": ["vm-a"]}})");
    writeFile(repo / "a.txt", "v1\n");
    writeFile(repo / "scripts" / "tjm.json", R"({"sdscheduler_env_probe.py": {"jobs": []}})");
    writeFile(repo / "scripts" / "sdscheduler_env_probe.py",
              "import json, pathlib, sys\n"
              "sys.stdin.read()\n"
              "pathlib.Path(" + nlohmann::json(probeSentinel.string()).dump() + ").write_text('RAN', encoding='utf-8')\n"
              "print(json.dumps({'vm_image': 'ok', 'job_contexts': {}, 'host_conditions': {}}))\n");
    const auto base = fixture.commit("export refusal fixture");
    const auto repoOutside = fixture.dir.path / "repo-outside";
    std::filesystem::create_directories(repoOutside);
    std::filesystem::create_directory_symlink(repoOutside, repo / "escape-link");
    // Leave an uncommitted change too: export_dir refusal must fire before clean-tree or selection work.
    writeFile(repo / "uncommitted.txt", "dirty\n");

    SimulatedServiceFixture f(dir.path, "state", Clock::time_point{std::chrono::seconds(2600)}, 4);
    f.addRunner("local", RunnerOpts{}.cpu(8.0f, 8, 80.0f).withCaps(makeTestCaps(false)).slice(8.0));
    f.addJob("build", "build");
    f.start({}, false);
    f.installSimulatedHooks([&](const Request&, const std::string& runner, const LocalExecutionDisk&) {
        const auto root = dir.path / "ws-toctou";
        writeFile(root / "data" / "target" / "release" / "out.bin", "BINARY");
        return Workspace::makeSimulatedForTest(runner, root);
    });

    const auto sendNoop = [](const nlohmann::json&) { return true; };
    const std::vector<std::string> badServicePaths{
        repoOutside.string(),
        repo.string() + "/../repo-outside",
        (repo / "escape-link").string(),
        (repo / "escape-link" / "nested").string(),
    };
    for (const auto& bad : badServicePaths) {
        const auto submitRep = f.service->answer(
            {{"command", "submit"}, {"worktree", repo.string()}, {"base", base}, {"jobs", {"vm-a"}},
             {"export_paths", {"target/release/out.bin"}}, {"export_dir", bad}},
            sendNoop);
        REQUIRE(submitRep.contains("error"));
        REQUIRE(submitRep.at("error").get<std::string>().find("export_dir") != std::string::npos);

        const auto runRep = f.service->answer(
            {{"command", "run"}, {"workdir", repo.string()}, {"exec", "true"},
             {"export_paths", {"target/release/out.bin"}}, {"export_dir", bad}},
            sendNoop);
        REQUIRE(runRep.contains("error"));
        REQUIRE(runRep.at("error").get<std::string>().find("export_dir") != std::string::npos);
    }
    for (const char* badPath : {".git", "commondir", "Cargo.lock"}) {
        const auto submitRep = f.service->answer(
            {{"command", "submit"}, {"worktree", repo.string()}, {"base", base}, {"jobs", {"vm-a"}},
             {"export_paths", {badPath}}, {"export_dir", repo.string()}},
            sendNoop);
        REQUIRE(submitRep.contains("error"));
        REQUIRE(submitRep.at("error").get<std::string>().find("An export path is target, ") != std::string::npos);

        const auto runRep = f.service->answer(
            {{"command", "run"}, {"workdir", repo.string()}, {"exec", "true"},
             {"export_paths", {badPath}}, {"export_dir", repo.string()}},
            sendNoop);
        REQUIRE(runRep.contains("error"));
        REQUIRE(runRep.at("error").get<std::string>().find("An export path is target, ") != std::string::npos);
    }
    REQUIRE(!std::filesystem::exists(probeSentinel));
    const auto snap = f.service->snapshotForTest();
    REQUIRE(snap.active.empty() && snap.waiting.empty() && snap.running.empty());

    // Defense-in-depth at export time: if a symlink pointing outside is planted at export_dir while a request is
    // running, the export fails without writing outside the worktree.
    const auto toctouWt = dir.path / "toctou-wt";
    const auto toctouOutside = dir.path / "toctou-outside";
    std::filesystem::create_directories(toctouWt);
    std::filesystem::create_directories(toctouOutside);
    QueueItem item{"build", makeKey(2999), false, false, {}};
    item.recordHistory = false;
    auto req = makePreparedRequest(toctouWt, f.cases, {std::move(item)});
    req->exportPaths = {"target/release/out.bin"};
    req->exportDir = resolveExportDirWithinWorktree((toctouWt / "late-export").string(), toctouWt.string());
    f.service->submitPreparedForTest(req);
    f.service->stepForTest();
    REQUIRE_EQ(f.started.size(), std::size_t{1});
    std::filesystem::create_directory_symlink(toctouOutside, toctouWt / "late-export");
    f.completeOk(f.started[0].run.id);
    f.service->stepForTest();
    REQUIRE(req->state == RequestState::Failed);
    REQUIRE(req->error.find("symbolic link") != std::string::npos);
    REQUIRE(!std::filesystem::exists(toctouOutside / "target"));
}

void testHeterogeneousCapacityMultiDiskAndBuildGroup()
{
    TempDir dir("hetero");

    // Part 1: Heterogeneous RAM build group — small remote (8 GiB) starts build-small (1 GiB),
    // pinning buildGroup=1. Downstream build-huge (16 GiB RAM, needs LocalBuildOutput of build-small) must not
    // deadlock on buildGroup pin to `small` and must run on `local` (32 GiB) after rebuilding build-small there.
    {
        SimulatedServiceFixture f(dir.path, "s1", Clock::time_point{std::chrono::seconds(2200)});
        f.addRunner("local", RunnerOpts{}.ram(32'000 * mib).disk(100'000 * mib));
        f.addRunner("small", RunnerOpts{}.ram(8'000 * mib).disk(100'000 * mib).configOnly());
        f.addJob("build-small", "build");
        f.addJob("build-huge", "build");
        f.start();
        f.recordRunOnAll("build-small", 2.0, 5.0, 1'000 * mib, 500 * mib, 50 * mib);
        f.recordRun("build-huge", "local", 4.0, 20.0, 16'000 * mib, 12'000 * mib, 100 * mib);

        QueueItem qSmall{"build-small", makeKey(801), false, false, {}};
        qSmall.buildGroup = 1;
        QueueItem qHuge{"build-huge", makeKey(802), false, false, {{makeKey(801), DependencyRequirement::LocalBuildOutput}}};
        qHuge.buildGroup = 1;
        const auto sub = f.service->submitPreparedForTest(f.makeReq("wt-hetero", {qSmall, qHuge}));
        for (int step = 0; step < 10; ++step) {
            f.service->stepForTest();
            const auto st = f.service->commandForTest({{"command", "status"}, {"id", sub.at("id")}});
            if (st.at("state").get<std::string>() != "active") {
                break;
            }
            const auto snap = f.service->snapshotForTest();
            if (snap.running.empty()) {
                break;
            }
            for (const auto& r : snap.running) {
                f.completeOk(r.runId);
            }
        }
        const auto finalSt = f.service->commandForTest({{"command", "status"}, {"id", sub.at("id")}});
        REQUIRE_EQ(finalSt.at("state").get<std::string>(), "passed");
    }

    // Part 2: Multi-disk runner — Disk A (50 GiB total, 45 GiB free) vs Disk B (500 GiB total, 40 GiB free).
    // Request has Job 1 (1 GiB disk) and Job 2 (60 GiB disk). Workspace must be placed on Disk B (capacity >= 60 GiB)
    // instead of pinning to Disk A and deadlocking Job 2 forever.
    {
        const auto wsDiskSmall = dir.path / "disk-small";
        const auto wsDiskBig = dir.path / "disk-big";
        std::string chosenFs;
        SimulatedServiceFixture f(dir.path, "s2", Clock::time_point{std::chrono::seconds(2300)});
        // Disk Small (48 GiB free / 50 GiB total) has more free space than Disk Big (45 GiB free / 500 GiB total),
        // so choosing by free bytes alone would pick Disk Small. Only Disk Big's capacity can ever hold Job 2's
        // 60 GiB, so the workspace must go there; Job 2 then waits until enough space frees up on Disk Big.
        AvailableResources raw{};
        raw.cpu = 8.0f;
        raw.cpuCount = 8;
        raw.ram = 32'000 * mib;
        raw.ramTotal = 32'000 * mib;
        raw.disk.emplace(wsDiskSmall.string(), DiskSpace{48'000 * mib, "ext4:small", 50'000 * mib});
        raw.disk.emplace(wsDiskBig.string(), DiskSpace{45'000 * mib, "ext4:big", 500'000 * mib});
        f.addRunnerWithResources("local", {wsDiskSmall.string(), wsDiskBig.string()}, 100.0f, raw);
        f.addJob("j-small", "tests");
        f.addJob("j-bigdisk", "tests");
        f.start({}, false);
        f.recordRun("j-small", "local", 1.0, 5.0, 256 * mib, 128 * mib, 1'000 * mib);
        f.recordRun("j-bigdisk", "local", 1.0, 5.0, 256 * mib, 128 * mib, 60'000 * mib);
        f.installSimulatedHooks([&](const Request&, const std::string& runner, const LocalExecutionDisk& disk) {
            chosenFs = disk.filesystem;
            return Workspace::makeSimulatedForTest(runner, dir.path / "ws-multidisk");
        });

        auto req = f.makeReq("wt-md", {QueueItem{"j-small", makeKey(811), false, false, {}},
                                       QueueItem{"j-bigdisk", makeKey(812), false, false, {}}});
        const auto sub = f.service->submitPreparedForTest(req);
        f.service->stepForTest();
        REQUIRE_EQ(f.started.size(), std::size_t{1});
        REQUIRE_EQ(chosenFs, "ext4:big");

        raw.disk[wsDiskBig.string()].freeBytes = 100'000 * mib;
        f.setSample("local", raw, std::chrono::hours(2));
        f.completeOk(f.started[0].run.id);
        f.service->stepForTest();
        REQUIRE_EQ(f.started.size(), std::size_t{2});
        REQUIRE_EQ(f.started[1].run.jobId, "j-bigdisk");
        f.completeOk(f.started[1].run.id);
        f.service->stepForTest();
        REQUIRE_EQ(f.service->commandForTest({{"command", "status"}, {"id", sub.at("id")}}).at("state").get<std::string>(),
                   "passed");
    }
}

void testStopJobsDagSettledStaleRunAndStrandedExtra()
{
    TempDir dir("dag");

    // Part 1: stop-jobs(jobs=["t#run-1"], stop_admission=false, kill_running=true) on an after_occurrences DAG
    // must settle t#run-1 cleanly (not fail the request, not deadlock t#run-2).
    {
        SimulatedServiceFixture f(dir.path, "s1", Clock::time_point{std::chrono::seconds(2400)});
        f.addRunner("local");
        f.addJob("t", "tests");
        f.start();
        f.recordRun("t", "local", 1.0, 5.0, 128 * mib, 64 * mib, 8 * mib);

        QueueItem r1{"t", makeKey(911), false, false, {}};
        r1.occurrenceId = "t#run-1";
        r1.passOrder = 1;
        QueueItem r2{"t", makeKey(912), false, false, {{makeKey(911), DependencyRequirement::Success}}};
        r2.occurrenceId = "t#run-2";
        r2.passOrder = 2;
        auto req = f.makeReq("wt-stop", {r1, r2});
        req->stopOnFailure = true;

        const auto sub = f.service->submitPreparedForTest(req);
        f.service->stepForTest();
        REQUIRE_EQ(f.started.size(), std::size_t{1});
        REQUIRE_EQ(f.started[0].effectiveId(), "t#run-1");

        const auto stopRep = f.service->commandForTest({{"command", "stop-jobs"},
                                                        {"id", sub.at("id")},
                                                        {"jobs", nlohmann::json::array({"t#run-1"})},
                                                        {"stop_admission", false},
                                                        {"kill_running", true}});
        REQUIRE(!stopRep.contains("error"));

        // Running t#run-1 exits 143 (SIGTERM) -> must settle as Proven (not Failed) and immediately start t#run-2.
        TestRun killedHist;
        killedHist.exit_status = 143;
        killedHist.ram_peak = 20 * mib;
        f.completeFail(f.started[0].run.id, 143, {}, 0.2, true, killedHist);
        f.service->stepForTest();
        REQUIRE_EQ(f.started.size(), std::size_t{2});
        REQUIRE_EQ(f.started[1].effectiveId(), "t#run-2");

        f.completeOk(f.started[1].run.id);
        f.service->stepForTest();
        const auto finalSt = f.service->commandForTest({{"command", "status"}, {"id", sub.at("id")}});
        REQUIRE_EQ(finalSt.at("state").get<std::string>(), "passed");
    }

    // Part 2 guards: stale duplicate run from left runner must not overwrite Passed to Failed;
    // stopped extra build must not permanently exclude local; local workspace prep failure marks
    // queued jobs Blocked (not Waiting).
    {
        bool failLocalWs = false;
        SimulatedServiceFixture f(dir.path, "s2", Clock::time_point{std::chrono::seconds(2500)});
        f.addRunner("local");
        f.addRunner("remote-1", RunnerOpts{}.configOnly());
        f.addJob("b1", "build");
        f.addJob("j1", "tests");
        f.addJob("j2", "tests");
        f.start({}, false);
        for (const auto* id : {"b1", "j1", "j2"}) {
            f.recordRunOnAll(id, 1.0, 5.0, 128 * mib, 64 * mib, 8 * mib);
        }
        f.installSimulatedHooks([&](const Request&, const std::string& runner, const LocalExecutionDisk&) {
            if (failLocalWs && runner == "local") {
                throw std::runtime_error("simulated local disk full");
            }
            return Workspace::makeSimulatedForTest(runner, dir.path / ("ws-stale-" + runner));
        });

        // 2a: b1 + j1 start on remote-1; j2 depends on b1 (LocalBuildOutput).
        // j1 returns lost -> remote-1 excluded, requeueMissingBuilds requeues b1 even though old b1 is still running on remote-1.
        // b1 & j1 & j2 all pass on local. Then stale old b1 from remote-1 arrives with exit 1 -> must be ignored.
        auto req = f.makeReq("wt-stale", {QueueItem{"b1", makeKey(921), false, false, {}},
                                          QueueItem{"j1", makeKey(922), false, false, {}},
                                          QueueItem{"j2", makeKey(923), false, false,
                                                    {{makeKey(921), DependencyRequirement::LocalBuildOutput}}}});
        const auto sub = f.service->submitPreparedForTest(req);
        f.service->stepForTest();
        REQUIRE_EQ(f.started.size(), std::size_t{2});
        const auto staleB1Id = f.started[0].run.id;
        const auto lostJ1Id = f.started[1].run.id;

        RunResult lostJ1;
        lostJ1.runId = lostJ1Id;
        lostJ1.lost = true;
        lostJ1.error = "ssh drop";
        f.service->completeRunForTest(lostJ1);
        f.service->stepForTest();
        REQUIRE_EQ(f.started.size(), std::size_t{4});

        f.completeOk(f.started[2].run.id);
        f.completeOk(f.started[3].run.id);
        f.service->stepForTest();
        REQUIRE_EQ(f.started.size(), std::size_t{5});
        f.completeOk(f.started[4].run.id);
        f.completeFail(staleB1Id, 1, {}, 2.0);
        f.service->stepForTest();

        const auto st = f.service->commandForTest({{"command", "status"}, {"id", sub.at("id")}});
        REQUIRE_EQ(st.at("state").get<std::string>(), "passed");

        failLocalWs = true;
        TestCase tcLocalOnly{{}, "j1-local", "tests", "true", ""};
        tcLocalOnly.localOnly = true;
        auto reqWs = makePreparedRequest(dir.path / "wt-wsfail", {{"j1-local", tcLocalOnly}},
                                         {QueueItem{"j1-local", makeKey(929), false, false, {}}});
        const auto subWs = f.service->submitPreparedForTest(reqWs);
        f.service->stepForTest();
        const auto stWs = f.service->commandForTest({{"command", "status"}, {"id", subWs.at("id")}});
        REQUIRE_EQ(stWs.at("state").get<std::string>(), "failed");
        REQUIRE_EQ(stWs.at("jobs")[0].at("state").get<std::string>(), "blocked");
    }
}

void testPriorityStarvationDrainBoundedActivationAndReplay()
{
    TempDir dir("fairness");

    // Part 1: Bounded category preemption — 1 active Hunt + 5 waiting Normal with maxActiveRequests=2
    // must activate only 2 Normal requests (not all 5).
    {
        SimulatedServiceFixture f(dir.path, "s1", Clock::time_point{std::chrono::seconds(2600)}, 2);
        f.addRunner("local", RunnerOpts{}.cpu(0.0f, 8));
        f.addJob("j1", "tests");
        f.start();
        f.recordRun("j1", "local", 2.0, 10.0, 128 * mib, 64 * mib, 8 * mib);

        std::uint64_t seq = 1;
        auto submitReq = [&](PriorityKey prio, const std::string& queueName) {
            const auto k = seq++;
            auto req = f.makeReq("wt-" + std::to_string(k), {QueueItem{"j1", makeKey(940 + k), false, false, {}}},
                                 queueName, std::move(prio));
            req->submittedAt = std::chrono::system_clock::now() + std::chrono::milliseconds(k);
            const auto rep = f.service->submitPreparedForTest(req);
            f.service->stepForTest();
            return f.service->commandForTest({{"command", "status"}, {"id", rep.at("id")}})
                .at("state")
                .get<std::string>();
        };

        REQUIRE_EQ(submitReq(PriorityKey(std::vector<std::int64_t>{0, -200}), "main"), "active");
        REQUIRE_EQ(submitReq(PriorityKey(std::vector<std::int64_t>{0, 0, -1}), "main"), "active");
        REQUIRE_EQ(submitReq(PriorityKey(std::vector<std::int64_t>{0, 0, -2}), "main"), "active");
        REQUIRE_EQ(submitReq(PriorityKey(std::vector<std::int64_t>{0, 0, -3}), "main"), "waiting");
        REQUIRE_EQ(submitReq(PriorityKey(std::vector<std::int64_t>{0, 0, -4}), "main"), "waiting");
    }

    // Part 2 guards: High (home=remote-1) with localOnly 6-core job must block Normal from stealing
    // local cores; homeless exclusive job reserves only one runner; late-attaching follower
    // receives replayed job_started.
    {
        SimulatedServiceFixture f(dir.path, "s2", Clock::time_point{std::chrono::seconds(2700)}, 4);
        f.addRunner("local");
        f.addRunner("remote-1", RunnerOpts{}.configOnly());
        f.addRunner("remote-2", RunnerOpts{}.configOnly());
        f.addJob("j-rem", "tests");
        f.addJob("j-local6", "tests").localOnly = true;
        f.addJob("j-norm4", "tests");
        f.addJob("j-vm", "vm");
        f.start();
        f.recordRunOnAll("j-rem", 2.0, 20.0, 128 * mib, 64 * mib, 8 * mib);
        f.recordRun("j-local6", "local", 6.0, 10.0, 128 * mib, 64 * mib, 8 * mib);
        f.recordRun("j-norm4", "local", 4.0, 10.0, 128 * mib, 64 * mib, 8 * mib);
        f.recordRun("j-norm4", "remote-1", 4.0, 10.0, 128 * mib, 64 * mib, 8 * mib);
        f.recordRun("j-vm", "local", 0.5, 10.0, 128 * mib, 64 * mib, 8 * mib);

        QueueItem n1{"j-norm4", makeKey(961), false, false, {}};
        QueueItem n2{"j-norm4", makeKey(962), false, false, {}};
        n2.occurrenceId = "j-norm4#2";
        auto reqNorm = f.makeReq("wt-norm", {n1, n2}, "main", PriorityKey(std::vector<std::int64_t>{0, 0, -2}));
        reqNorm->home = "local";
        f.service->submitPreparedForTest(reqNorm);
        reqNorm->queue.pop_back();
        f.service->stepForTest();
        REQUIRE_EQ(f.started.size(), std::size_t{1});
        REQUIRE_EQ(f.started[0].runnerId, "local");
        // Advance clock by 1s so n2 (10s) would finish at t0+11s > n1's end (t0+10s) and delay j-local6.
        f.simNow += std::chrono::seconds(1);
        reqNorm->queue.push_back(n2);

        auto reqHigh = f.makeReq("wt-high",
                                 {QueueItem{"j-rem", makeKey(963), false, false, {}},
                                  QueueItem{"j-local6", makeKey(964), false, false, {}}},
                                 "main", PriorityKey(std::vector<std::int64_t>{0, 100, -1}));
        const auto highSub = f.service->submitPreparedForTest(reqHigh);
        f.service->stepForTest();
        // High's j-rem started on remote-1; High's j-local6 could not fit on local (4 < 6), so it must hold local
        // against Normal's n2 (4 cores). Normal's n2 must not start on local (spilling to idle remote-1 is fine).
        REQUIRE(f.started.size() >= std::size_t{2});
        REQUIRE_EQ(f.started[1].run.jobId, "j-rem");
        REQUIRE_EQ(f.started[1].runnerId, "remote-1");
        for (std::size_t idx = 1; idx < f.started.size(); ++idx) {
            REQUIRE(f.started[idx].runnerId != "local");
        }

        std::vector<nlohmann::json> replayedEvents;
        std::thread waiterThread([&] {
            static_cast<void>(f.service->answer({{"command", "wait"}, {"id", highSub.at("id")}, {"follow", true}},
                                                [&](const nlohmann::json& ev) {
                                                    replayedEvents.push_back(ev);
                                                    return true;
                                                }));
        });
        for (int i = 0; i < 50; ++i) {
            std::this_thread::sleep_for(std::chrono::milliseconds(5));
            f.service->stepForTest();
            if (!replayedEvents.empty()) {
                break;
            }
        }
        f.service->commandForTest({{"command", "cancel"}, {"id", highSub.at("id")}});
        f.completeFail(f.started[1].run.id, 143, {}, 0.5);
        f.service->stepForTest();
        waiterThread.join();
        const bool sawReplayStart =
            std::any_of(replayedEvents.begin(), replayedEvents.end(), [](const nlohmann::json& ev) {
                return ev.value("event", std::string{}) == "job_started" && ev.value("job", std::string{}) == "j-rem";
            });
        REQUIRE(sawReplayStart);
    }
}

void testPipeDeadlockDirtyOverlayAndPermissions()
{
    TempDir dir("overlay");

    // 1. applyDirtyOverlay handles file<->directory type replacements and staged renames cleanly.
    const auto repo = dir.path / "repo";
    initGitRepo(repo);
    writeFile(repo / "entry", "was-a-file\n");
    writeFile(repo / "swap" / "inside.txt", "was-a-dir\n");
    writeFile(repo / "oldname.txt", "renamed-content\n");
    commitAll(repo);

    const auto snapshot = dir.path / "snapshot";
    runCheckedGit(dir.path, {"clone", "-q", repo.string(), snapshot.string()});

    std::filesystem::remove(repo / "entry");
    std::filesystem::create_directories(repo / "entry");
    writeFile(repo / "entry" / "child.txt", "now-a-dir\n");
    std::filesystem::remove_all(repo / "swap");
    writeFile(repo / "swap", "now-a-file\n");
    runCheckedGit(repo, {"mv", "oldname.txt", "newname.txt"});

    const auto overlay = captureDirtyOverlay(repo.string());
    applyDirtyOverlay(Host("local"), snapshot.string(), overlay, nestedSandboxAllowed());
    REQUIRE(std::filesystem::is_directory(snapshot / "entry"));
    REQUIRE_EQ(readFile(snapshot / "entry" / "child.txt"), "now-a-dir\n");
    REQUIRE(std::filesystem::is_regular_file(snapshot / "swap"));
    REQUIRE_EQ(readFile(snapshot / "swap"), "now-a-file\n");
    REQUIRE(!std::filesystem::exists(snapshot / "oldname.txt"));
    REQUIRE_EQ(readFile(snapshot / "newname.txt"), "renamed-content\n");

    // 2. sweepLocalWorkspaces removes orphaned data/ even when it contains 0555/0000 directories.
    const auto diskDir = dir.path / "disk";
    const auto roDir = diskDir / "sds-execution-ro1" / "data" / "readonly-dir";
    std::filesystem::create_directories(roDir);
    writeFile(roDir / "locked.txt", "data\n");
    std::filesystem::permissions(roDir, std::filesystem::perms::owner_read | std::filesystem::perms::owner_exec,
                                 std::filesystem::perm_options::replace);
    const auto swept = sweepLocalWorkspaces(diskDir, {}, RetentionPolicy{}, true);
    REQUIRE_EQ(swept.orphanedDataRemoved, std::size_t{1});
    REQUIRE(!std::filesystem::exists(diskDir / "sds-execution-ro1" / "data"));

    // 3. runLocal handles >256 KiB concurrent stdin + stdout without mutual pipe deadlock.
    const std::string bigPayload(256 * 1024, 'Z');
    const auto echoed = runLocal({"/bin/cat"}, bigPayload);
    REQUIRE_EQ(echoed.status, 0);
    REQUIRE_EQ(echoed.text.size(), bigPayload.size());
    REQUIRE_EQ(echoed.text, bigPayload);
}

void testOverlaySandboxCommandWritesOnlyTheCheckout()
{
    const std::string snap = "/w/sds-execution-x/data/source";
    const std::vector<std::string> inner{"rm", "-rf", "--", snap + "/gone.txt"};
    const auto command = overlaySandboxCommand(snap, inner);
    REQUIRE_EQ(afterUserNamespacePrefix(command).front(), std::string("/usr/bin/bwrap"));
    const auto has = [&](std::initializer_list<std::string_view> run) {
        const std::vector<std::string> wanted(run.begin(), run.end());
        return std::search(command.begin(), command.end(), wanted.begin(), wanted.end()) != command.end();
    };
    const auto clearenv = std::find(command.begin(), command.end(), std::string("--clearenv"));
    REQUIRE(clearenv != command.end());
    const auto systemRoot = systemFoldersRoot();
    REQUIRE(std::distance(clearenv + 1, command.end()) >= static_cast<std::ptrdiff_t>(systemRoot.size()));
    REQUIRE(std::equal(systemRoot.begin(), systemRoot.end(), clearenv + 1));
    REQUIRE(!has({"--ro-bind", "/", "/"}));
    REQUIRE(has({"--proc", "/proc"}));
    REQUIRE(has({"--unshare-net"}));
    REQUIRE(has({"--clearenv"}));
    // The checkout is the one writable place, and nothing else gets a scratch filesystem a write could land on.
    REQUIRE_EQ(std::count(command.begin(), command.end(), std::string("--bind")), 1);
    REQUIRE(has({"--bind", snap, snap}));
    const auto bindPos = std::find(command.begin(), command.end(), std::string("--bind"));
    const std::vector<std::string> remount{"--remount-ro", "/"};
    const auto remountPos = std::search(command.begin(), command.end(), remount.begin(), remount.end());
    const auto firstSetenv = std::find(command.begin(), command.end(), std::string("--setenv"));
    REQUIRE(bindPos != command.end() && remountPos != command.end() && firstSetenv != command.end());
    REQUIRE(bindPos < remountPos && remountPos < firstSetenv);
    REQUIRE_EQ(std::count(command.begin(), command.end(), std::string("--tmpfs")), 0);
    REQUIRE(command.size() > inner.size());
    REQUIRE_EQ(command[command.size() - inner.size() - 1], std::string("--"));
    REQUIRE((std::vector<std::string>(command.end() - static_cast<std::ptrdiff_t>(inner.size()), command.end()) ==
             inner));
}

void testOverlaySandboxHidesHostFoldersAndRun()
{
    if (!nestedSandboxAllowed()) {
        std::cout << "overlay sandbox hides host folders: nested sandboxes are not allowed here; not run\n";
        return;
    }
    TempDir dir("overlay-hides");
    const auto source = dir.path / "source";
    std::filesystem::create_directories(source);
    const auto sibling = dir.path / "sibling.txt";
    writeFile(sibling, "host\n");

    const auto siblingCheck = runLocal(overlaySandboxCommand(source.string(), {"/usr/bin/test", "!", "-e", sibling.string()}));
    if (siblingCheck.status != 0) {
        throw TestFailure("overlay sandbox exposed sibling file: " + siblingCheck.said());
    }
    const auto runCheck = runLocal(overlaySandboxCommand(source.string(), {"/usr/bin/test", "!", "-e", "/run"}));
    if (runCheck.status != 0) {
        throw TestFailure("overlay sandbox exposed /run: " + runCheck.said());
    }
}

void testDirtyOverlayCannotWriteThroughACommittedLink()
{
    if (!nestedSandboxAllowed()) {
        std::cout << "dirty overlay through a committed link: nested sandboxes are not allowed here; not run\n";
        return;
    }
    TempDir dir("overlay-link");
    const auto check = [&](const std::string& label, const std::string& target) {
        const auto repo = dir.path / ("repo-" + label);
        initGitRepo(repo);
        writeFile(repo / "kept.txt", "kept\n");
        std::filesystem::create_directory_symlink(target, repo / "d");
        commitAll(repo);
        // The index looks away from the link, and a folder of the same name takes its place in the worktree.
        runCheckedGit(repo, {"update-index", "--skip-worktree", "d"});
        std::filesystem::remove(repo / "d");
        writeFile(repo / "d" / "final-usage.sh", "replaced\n");

        const auto overlay = captureDirtyOverlay(repo.string());
        REQUIRE((overlay.deletedPaths == std::vector<std::string>{"d/final-usage.sh"}));
        const auto members = runLocal({"tar", "-tf", "-"}, overlay.tarBytes);
        REQUIRE_EQ(members.status, 0);
        REQUIRE_EQ(members.text, std::string("d/final-usage.sh\n"));

        // The checkout's link leads to its workspace's own data folder, beside the checkout.
        const auto data = dir.path / ("ws-" + label) / "data";
        writeFile(data / "final-usage.sh", "sibling\n");
        const auto source = data / "source";
        runCheckedGit(dir.path, {"clone", "-q", repo.string(), source.string()});
        REQUIRE(std::filesystem::is_symlink(source / "d"));
        REQUIRE_THROWS(applyDirtyOverlay(Host("local"), source.string(), overlay), std::runtime_error);
        REQUIRE_EQ(readFile(data / "final-usage.sh"), "sibling\n");
    };
    check("relative", "..");
    check("absolute", (dir.path / "ws-absolute" / "data").string());
}

// The workspace preparation script run as `Workspace::prepare` runs it, over a root commit and one asset repository.
struct WorkspacePrepareScript
{
    TempDir dir;
    std::string uid = std::to_string(geteuid());
    std::filesystem::path asset;
    std::string assetHead;

    explicit WorkspacePrepareScript(std::string_view label) : dir(label), asset(dir.path / "asset")
    {
        assetHead = commit(asset, [] {});
    }

    static std::string commit(const std::filesystem::path& repo, const std::function<void()>& fill)
    {
        initGitRepo(repo);
        writeFile(repo / "README", "repo\n");
        fill();
        return commitAll(repo);
    }

    CommandOutput prepare(const std::string& label, const std::filesystem::path& root, const std::string& rootHead,
                          const std::vector<std::string>& environment = {},
                          std::optional<std::chrono::milliseconds> limit = {}) const
    {
        const auto parent = dir.path / ("ws-" + label);
        std::filesystem::create_directories(parent);
        std::vector<std::string> command{"env"};
        command.insert(command.end(), environment.begin(), environment.end());
        command.insert(command.end(),
                       {"sh", "-c", workspacePrepareScript(), "sds-ws-prepare", parent.string(), "test-owner", uid, "0",
                        (dir.path / "vm-cache").string(), (dir.path / "vm-overlays").string(), "0", "", "", "2",
                        (root / ".git").string(), "source", rootHead, "", (asset / ".git").string(), "assets/victim",
                        assetHead, "victim"});
        return runLocal(command, "#!/bin/sh\n", -1, nullptr, limit);
    }

    std::filesystem::path workspaceSource(const std::string& label) const
    {
        for (const auto& entry : std::filesystem::directory_iterator(dir.path / ("ws-" + label))) {
            return entry.path() / "data" / "source";
        }
        throw std::runtime_error("no workspace was made for " + label);
    }
};

void testWorkspacePrepareRefusesReservedFoldersRecordedAsLinks()
{
    const WorkspacePrepareScript script("prep-reserved");
    const auto& dir = script.dir;
    const auto commit = &WorkspacePrepareScript::commit;
    const auto prepare = [&](const std::string& label, const std::filesystem::path& root, const std::string& rootHead) {
        return script.prepare(label, root, rootHead);
    };
    const auto workspaceSource = [&](const std::string& label) { return script.workspaceSource(label); };

    // The root commit makes app-repositories a link to a folder holding a folder named like the asset.
    const auto outside = dir.path / "outside";
    writeFile(outside / "victim" / "file", "untouched\n");
    const auto linkedRepositories = dir.path / "root-linked-repositories";
    const auto linkedRepositoriesHead = commit(linkedRepositories, [&] {
        std::filesystem::create_directory_symlink(outside, linkedRepositories / "app-repositories");
    });
    const auto refusedRepositories = prepare("repositories", linkedRepositories, linkedRepositoriesHead);
    REQUIRE(refusedRepositories.status != 0);
    REQUIRE(refusedRepositories.errors.find("app-repositories") != std::string::npos);
    REQUIRE_EQ(readFile(outside / "victim" / "file"), "untouched\n");

    // The root commit makes tests/vm a link: nothing is made inside its target.
    const auto outside2 = dir.path / "outside2";
    std::filesystem::create_directories(outside2);
    const auto linkedVm = dir.path / "root-linked-vm";
    const auto linkedVmHead = commit(linkedVm, [&] {
        std::filesystem::create_directories(linkedVm / "tests");
        std::filesystem::create_directory_symlink(outside2, linkedVm / "tests" / "vm");
    });
    const auto refusedVm = prepare("vm", linkedVm, linkedVmHead);
    REQUIRE(refusedVm.status != 0);
    REQUIRE(refusedVm.errors.find("tests/vm") != std::string::npos);
    REQUIRE(std::filesystem::is_empty(outside2));

    // An ordinary commit: the asset is reached through a link to its mount in the job's sandbox.
    const auto plain = dir.path / "root-plain";
    const auto plainHead = commit(plain, [&] { writeFile(plain / "tests" / "vm" / "README", "vm\n"); });
    const auto prepared = prepare("plain", plain, plainHead);
    REQUIRE_EQ(prepared.status, 0);
    const auto link = workspaceSource("plain") / "app-repositories" / "victim";
    REQUIRE(std::filesystem::is_symlink(link));
    REQUIRE_EQ(std::filesystem::read_symlink(link).string(), std::string("/mnt/sds/assets/victim"));
}

// GNU stat translates its `%F` file type into the language of the account's session, and SDScheduler inherits that
// language from whoever starts it: under a German one a real directory reads `Verzeichnis`. Here every stat the
// preparation runs answers in German, and the shared folders of the account's own checkout must still pass.
void testWorkspacePrepareAcceptsOwnFoldersWhenStatSpeaksAnotherLanguage()
{
    const WorkspacePrepareScript script("prep-translated-stat");
    const auto& dir = script.dir;
    const auto translatedBin = dir.path / "translated-bin";
    const auto translatedStat = translatedBin / "stat";
    writeFile(translatedStat, "#!/bin/sh\n"
                              "out=$(/usr/bin/stat \"$@\") || exit $?\n"
                              "printf '%s\\n' \"$out\" | sed 's/directory/Verzeichnis/g'\n");
    REQUIRE_EQ(chmod(translatedStat.c_str(), 0755), 0);
    const std::string path = "PATH=" + translatedBin.string() + ":/usr/bin:/bin";
    const auto probe = runLocal({"env", path, "stat", "-c", "%F", dir.path.string()});
    REQUIRE_EQ(probe.status, 0);
    REQUIRE_EQ(probe.text, std::string("Verzeichnis\n"));

    const auto root = dir.path / "root";
    const auto rootHead =
        WorkspacePrepareScript::commit(root, [&] { writeFile(root / "tests" / "vm" / "README", "vm\n"); });
    const auto prepared = script.prepare("translated", root, rootHead, {path});
    if (prepared.status != 0) {
        throw TestFailure("workspace preparation refused under a translated stat: " + prepared.errors);
    }
    const auto cache = root / ".git" / "seeddesk" / "compiler-cache";
    REQUIRE(std::filesystem::is_directory(std::filesystem::symlink_status(cache)));
    REQUIRE(prepared.text.find("SHARED\t") != std::string::npos);
    REQUIRE(prepared.text.find("VM_OVERLAYS\t" + (dir.path / "vm-overlays").string() + "\n") != std::string::npos);
}

void testValidAppFolderName()
{
    for (const auto* name : {"calculator", "4d-sketch", "text-from-picture"}) {
        REQUIRE(validAppFolderName(name));
    }
    for (const auto* name : {"", ".", "..", "a b", "*", "x[", "Up", "a_b", "a.b", "-a", "a-", "a--b", "a/b",
                             "\xc3\xa9", "a\nb"}) {
        if (validAppFolderName(name)) {
            throw TestFailure(std::string("validAppFolderName accepted '") + name + "'");
        }
    }
}

void testWorkspacePrepareRefusesAppFoldersThatAreNoAppIdentifier()
{
    const WorkspacePrepareScript script("prep-app-names");
    const auto& dir = script.dir;
    const auto appLines = [](const std::string& output) {
        std::vector<std::string> apps;
        std::istringstream lines(output);
        for (std::string line; std::getline(lines, line);) {
            if (line.rfind("APP\t", 0) == 0) {
                apps.push_back(line);
            }
        }
        return apps;
    };
    const auto refused = [&](const std::string& label, const std::function<void(const std::filesystem::path&)>& fill) {
        const auto repo = dir.path / ("root-" + label);
        const auto head = WorkspacePrepareScript::commit(repo, [&] {
            writeFile(repo / "tests" / "vm" / "README", "vm\n");
            fill(repo);
        });
        const auto prepared = script.prepare(label, repo, head);
        if (prepared.status == 0 || prepared.errors.find("no app identifier") == std::string::npos) {
            throw TestFailure(label + ": the preparation did not refuse the app folder name: " + prepared.said());
        }
        REQUIRE(appLines(prepared.text).empty());
    };

    // A name with a blank beside a link named like its first word: nothing is made through the link.
    const auto outside = dir.path / "outside";
    std::filesystem::create_directories(outside);
    refused("blank", [&](const std::filesystem::path& repo) {
        writeFile(repo / "apps" / "ok-app" / "f", "app\n");
        writeFile(repo / "apps" / "a b" / "f", "app\n");
        std::filesystem::create_directory_symlink(outside, repo / "apps" / "a");
    });
    REQUIRE(std::filesystem::is_empty(outside));
    refused("pattern", [](const std::filesystem::path& repo) { writeFile(repo / "apps" / "*" / "f", "app\n"); });
    refused("dots", [](const std::filesystem::path& repo) { writeFile(repo / "apps" / "x .." / "f", "app\n"); });
    refused("upper", [](const std::filesystem::path& repo) { writeFile(repo / "apps" / "Up" / "f", "app\n"); });

    const auto plain = dir.path / "root-plain";
    const auto plainHead = WorkspacePrepareScript::commit(plain, [&] {
        writeFile(plain / "tests" / "vm" / "README", "vm\n");
        writeFile(plain / "apps" / "ok-app" / "f", "app\n");
        writeFile(plain / "apps" / "4d-sketch" / "f", "app\n");
        writeFile(plain / "apps" / "tjm.json", "{}\n");
    });
    const auto prepared = script.prepare("plain", plain, plainHead);
    if (prepared.status != 0) {
        throw TestFailure("the preparation refused app identifiers: " + prepared.said());
    }
    REQUIRE((appLines(prepared.text) == std::vector<std::string>{"APP\t4d-sketch", "APP\tok-app"}));
}

void testWorkspacePrepareBindsOnlyEachRepositorysOwnObjects()
{
    const WorkspacePrepareScript script("prep-own-objects");
    const auto elsewhere = script.dir.path / "elsewhere";
    writeFile(elsewhere / "file", "outside\n");

    const auto root = script.dir.path / "root";
    const auto rootHead =
        WorkspacePrepareScript::commit(root, [&] { writeFile(root / "tests" / "vm" / "README", "vm\n"); });
    writeFile(root / ".git" / "objects" / "info" / "alternates", elsewhere.string() + "\n");
    writeFile(script.asset / ".git" / "objects" / "info" / "alternates",
              "../../../elsewhere\n" + elsewhere.string() + "\n");

    const auto prepared = script.prepare("own-objects", root, rootHead);
    if (prepared.status != 0) {
        throw TestFailure("workspace preparation refused alternates: " + prepared.said());
    }

    std::set<std::string> objectDirs;
    std::istringstream lines(prepared.text);
    for (std::string line; std::getline(lines, line);) {
        if (line.rfind("OBJECTS\t", 0) == 0) {
            objectDirs.insert(line.substr(8));
        }
    }
    const std::set<std::string> expected{
        (root / ".git" / "objects").string(),
        (script.asset / ".git" / "objects").string(),
    };
    REQUIRE(objectDirs == expected);
    REQUIRE(std::filesystem::exists(script.workspaceSource("own-objects") / "README"));
}

void testCheckoutMountFoldersNameParentsFirst()
{
    REQUIRE((checkoutMountFolders({"a", "b"}) ==
             std::vector<std::string>{"target", ".artifacts", ".artifacts/failure-evidence", "tests", "tests/vm",
                                      "tests/vm/cache", "tests/vm/artifacts", "apps", "apps/a", "apps/a/target",
                                      "apps/b", "apps/b/target"}));
    const auto none = checkoutMountFolders({});
    REQUIRE(std::none_of(none.begin(), none.end(), [](const std::string& folder) {
        return folder == "apps" || folder.rfind("apps/", 0) == 0;
    }));
}

std::string runtimeErrorOf(const std::function<void()>& run)
{
    try {
        run();
    } catch (const std::runtime_error& error) {
        return error.what();
    }
    throw TestFailure("expected a std::runtime_error");
}

void layOutPreparedSnapshot(const std::filesystem::path& snapshot)
{
    for (const auto* folder :
         {"target", ".artifacts", ".artifacts/failure-evidence", "tests/vm/cache", "tests/vm/artifacts",
          "apps/paint/target"}) {
        std::filesystem::create_directories(snapshot / folder);
    }
}

void testRequireRealMountFoldersRefusesLinksOnTheWay()
{
    TempDir dir("real-mount-folders");
    const auto passing = dir.path / "passing" / "snapshot";
    layOutPreparedSnapshot(passing);
    requireRealMountFolders(Host("local"), passing.string(), {"paint"});

    const auto refused = [&](const std::string& label, const std::string& path,
                             const std::function<void(const std::filesystem::path&, const std::filesystem::path&)>&
                                 change) {
        const auto snapshot = dir.path / label / "snapshot";
        const auto escape = dir.path / label / "escape";
        layOutPreparedSnapshot(snapshot);
        std::filesystem::create_directories(escape);
        change(snapshot, escape);
        const auto said = runtimeErrorOf([&] { requireRealMountFolders(Host("local"), snapshot.string(), {"paint"}); });
        if (said.find("make " + path + " something other than a folder") == std::string::npos) {
            throw TestFailure(label + ": the refusal does not name " + path + ": " + said);
        }
        REQUIRE(std::filesystem::is_empty(escape));
    };
    const auto linked = [](const std::string& relative) {
        return [relative](const std::filesystem::path& snapshot, const std::filesystem::path& escape) {
            std::filesystem::remove_all(snapshot / relative);
            std::filesystem::create_directory_symlink(escape, snapshot / relative);
        };
    };
    refused("tests", "tests", linked("tests"));
    refused("tests-vm", "tests/vm", linked("tests/vm"));
    refused("failure-evidence", ".artifacts/failure-evidence", linked(".artifacts/failure-evidence"));
    refused("apps", "apps", linked("apps"));
    refused("app-relative", "apps/paint", [](const std::filesystem::path& snapshot, const std::filesystem::path&) {
        std::filesystem::remove_all(snapshot / "apps/paint");
        std::filesystem::create_directory_symlink("../../escape", snapshot / "apps/paint");
    });
    refused("app-target", "apps/paint/target", linked("apps/paint/target"));
    refused("app-deleted", "apps/paint", [](const std::filesystem::path& snapshot, const std::filesystem::path&) {
        std::filesystem::remove_all(snapshot / "apps/paint");
    });
}

void testUncommittedLinksOnTheWayToMountFoldersAreRefused()
{
    TempDir dir("mount-folder-overlay");
    const auto check = [&](const std::string& label, const std::string& linkedPath) {
        const auto repo = dir.path / ("repo-" + label);
        const auto escape = dir.path / ("escape-" + label);
        std::filesystem::create_directories(escape);
        initGitRepo(repo);
        writeFile(repo / "apps" / "paint" / "f", "app\n");
        writeFile(repo / "tests" / "vm" / "README", "vm\n");
        commitAll(repo);
        std::filesystem::remove_all(repo / linkedPath);
        std::filesystem::create_directory_symlink(escape, repo / linkedPath);

        const auto overlay = captureDirtyOverlay(repo.string());
        const auto source = dir.path / ("ws-" + label) / "data" / "source";
        runCheckedGit(dir.path, {"clone", "-q", repo.string(), source.string()});
        layOutPreparedSnapshot(source);
        applyDirtyOverlay(Host("local"), source.string(), overlay, nestedSandboxAllowed());
        const auto said = runtimeErrorOf([&] { requireRealMountFolders(Host("local"), source.string(), {"paint"}); });
        if (said.find("make " + linkedPath + " something other than a folder") == std::string::npos) {
            throw TestFailure(label + ": the refusal does not name " + linkedPath + ": " + said);
        }
        REQUIRE(std::filesystem::is_empty(escape));
    };
    check("apps", "apps");
    check("tests-vm", "tests/vm");
}

void testSandboxEscapingSymlinkSafetyAndIsolation()
{
    TempDir dir("safety");

    // 1. exportWorkspacePaths refuses escaping symlinks inside archive and symlink parents in destDir.
    const auto wsData = dir.path / "ws-data";
    const auto exportDest = dir.path / "exported";
    const auto outsideDir = dir.path / "outside";
    std::filesystem::create_directories(wsData / "target");
    std::filesystem::create_directories(outsideDir);
    writeFile(outsideDir / "secret.txt", "keep-me\n");
    std::filesystem::create_symlink("/etc/passwd", wsData / "target" / "escape-link");
    REQUIRE_THROWS(exportWorkspacePaths(Host("local"), wsData, {"target"}, exportDest), std::runtime_error);
    REQUIRE(!std::filesystem::exists(exportDest / "target"));

    std::filesystem::remove(wsData / "target" / "escape-link");
    writeFile(wsData / "target" / "ok.txt", "ok\n");
    std::filesystem::create_directories(exportDest);
    std::filesystem::create_symlink(outsideDir, exportDest / "target");
    REQUIRE_THROWS(exportWorkspacePaths(Host("local"), wsData, {"target/ok.txt"}, exportDest), std::runtime_error);
    REQUIRE(!std::filesystem::exists(outsideDir / "ok.txt"));
    REQUIRE_EQ(readFile(outsideDir / "secret.txt"), "keep-me\n");

    // 2. fetchEvidenceDirectoryFromHost refuses overwriting an existing non-empty destination directory.
    const auto srcArt = dir.path / "src-art";
    const auto nonEmptyDest = dir.path / "existing-user-dir";
    writeFile(srcArt / "failure.txt", "boom\n");
    writeFile(nonEmptyDest / "precious.txt", "do-not-delete\n");
    REQUIRE_THROWS(fetchEvidenceDirectoryFromHost(Host("local"), srcArt.string(), nonEmptyDest, 1024),
                   std::runtime_error);
    REQUIRE_EQ(readFile(nonEmptyDest / "precious.txt"), "do-not-delete\n");

    // 4. validExtraEnvName blocks shell/loader/cert/sandbox injection variables,
    //    and submit --env disables proof reuse, proof recording, and history recording.
    for (const auto* blocked : {"BASH_ENV", "ENV", "LD_AUDIT", "LD_DEBUG", "PYTHONSTARTUP", "PYTHONPATH",
                                "SSL_CERT_FILE", "REQUESTS_CA_BUNDLE", "CURL_CA_BUNDLE", "NODE_EXTRA_CA_CERTS",
                                "SEEDDESK_APP_REPOSITORIES", "SEEDDESK_COMPILER_CACHE",
                                "SEEDDESK_VALIDATION_VM_LOCK", "SDSCHEDULER_CACHE_DIR",
                                "SDSCHEDULER_CACHE_DISK_DIR", "SDSCHEDULER_CACHE_PARTS_DIR"}) {
        REQUIRE(!validExtraEnvName(blocked));
    }
    const auto repo = dir.path / "repo-env";
    initGitRepo(repo, true);
    writeSimpleJobDefs(repo, {{{"id", "tests-a"}, {"kind", "tests"}, {"command", "true"}}});
    writeFile(repo / "tjm.json", R"({"a.txt": {"jobs": ["tests-a"]}})");
    writeFile(repo / "a.txt", "v1\n");
    const auto base = commitAll(repo);
    writeFile(repo / "a.txt", "v2\n");
    commitAll(repo, "v2");
    SelectionOptions envOpts;
    envOpts.extraEnv = {{"CUSTOM_FLAG", "1"}};
    const auto envItems = getTestsToRun(base, repo.string(), {}, {}, nullptr, nullptr, envOpts);
    REQUIRE_EQ(envItems.size(), std::size_t{1});
    REQUIRE(!envItems[0].allowProofReuse);
    REQUIRE(!envItems[0].recordProof);
    REQUIRE(!envItems[0].recordHistory);

    // 5. escapeSystemdExecArg doubles every '$' so systemd-run ExecStart passes shell syntax literally.
    REQUIRE_EQ(escapeSystemdExecArg("${HOME} $PWD $$ plain"), "$${HOME} $$PWD $$$$ plain");

    // 6. remoteSlicePrefix and remoteGitRef isolate distinct hosts/instances sharing a build server.
    const auto sliceA = remoteSlicePrefix("sdsjobs", "hostA:1111");
    const auto sliceB = remoteSlicePrefix("sdsjobs", "hostB:1111");
    REQUIRE(sliceA != sliceB);
    REQUIRE(sliceA.rfind("sdsjobsh", 0) == 0);
    const auto refA = remoteGitRef("hostA:1111", 7, "seeddesk");
    const auto refB = remoteGitRef("hostB:1111", 7, "seeddesk");
    REQUIRE(refA != refB);
    REQUIRE(refA.rfind("refs/sds/", 0) == 0);

    // 7. shouldExposeComponentStore allows only clean, non-ad-hoc build jobs.
    TestCase buildTc{{}, "build-core", "build", "true", ""};
    Decision cleanDec;
    cleanDec.dirtyRun = false;
    REQUIRE(shouldExposeComponentStore(buildTc, cleanDec));
    Decision dirtyDec;
    dirtyDec.dirtyRun = true;
    REQUIRE(!shouldExposeComponentStore(buildTc, dirtyDec));
    TestCase adHocBuild = buildTc;
    adHocBuild.adHoc = true;
    REQUIRE(!shouldExposeComponentStore(adHocBuild, cleanDec));
    TestCase testsTc{{}, "tests-core", "tests", "true", ""};
    REQUIRE(!shouldExposeComponentStore(testsTc, cleanDec));

    // 8. Ad-hoc runs and builds denied the writable store see it read-only, to restore; nothing sees both.
    REQUIRE(!shouldExposeComponentStoreReadOnly(buildTc, cleanDec));
    REQUIRE(shouldExposeComponentStoreReadOnly(buildTc, dirtyDec));
    REQUIRE(shouldExposeComponentStoreReadOnly(adHocBuild, cleanDec));
    TestCase adHocCheck{{}, "focused", "check", "true", ""};
    adHocCheck.adHoc = true;
    REQUIRE(shouldExposeComponentStoreReadOnly(adHocCheck, dirtyDec));
    REQUIRE(!shouldExposeComponentStoreReadOnly(testsTc, cleanDec));
    REQUIRE(!shouldExposeComponentStoreReadOnly(testsTc, dirtyDec));
}

// ACCEPT_KNOWN_ADVISORIES=1 on make run-fast: only a person's runtime build may continue past a known security
// advisory. No gate, Flake Gate, focused run or merge-manager validation can ask, no caller's extra env can set the
// variable its jobs read, and what such a build does is never a proof or a component-store entry for a gate.
void testAcceptKnownAdvisoriesOnlyForAPersonsRuntimeBuild()
{
    TempDir dir("accept-known-advisories");

    REQUIRE(!validExtraEnvName("SEEDDESK_ACCEPT_KNOWN_ADVISORIES"));
    REQUIRE(!validExtraEnvName("ACCEPT_KNOWN_ADVISORIES"));

    SelectionOptions parsed;
    REQUIRE(!parseSubmitSelection({{"accept_known_advisories", true}}, parsed).has_value());
    REQUIRE(parsed.acceptKnownAdvisories);
    SelectionOptions malformed;
    REQUIRE(parseSubmitSelection({{"accept_known_advisories", "1"}}, malformed).has_value());
    REQUIRE(!malformed.acceptKnownAdvisories);
    SelectionOptions absent;
    REQUIRE(!parseSubmitSelection(nlohmann::json::object(), absent).has_value());
    REQUIRE(!absent.acceptKnownAdvisories);

    // The runtime build scripts/sdscheduler_client.py requests is admitted.
    SelectionOptions runtime;
    runtime.acceptKnownAdvisories = true;
    runtime.explicitJobs = {"build-runtime"};
    runtime.ignoreProofs = true;
    runtime.recordProofs = false;
    const std::vector<std::string> exported{"target/release"};
    REQUIRE(!acceptKnownAdvisoriesRefusal(runtime, "", "", "", exported, false).has_value());
    SelectionOptions gate;
    REQUIRE(!acceptKnownAdvisoriesRefusal(gate, "attempt-1", "gate", std::string(32, 'a'), {}, false).has_value());

    // Every request shaped like a gate, a Flake Gate, a focused or narrowed run, or a build kept elsewhere is refused.
    REQUIRE(acceptKnownAdvisoriesRefusal(runtime, "attempt-1", "", "", exported, false).has_value());
    REQUIRE(acceptKnownAdvisoriesRefusal(runtime, "", "gate", "", exported, false).has_value());
    REQUIRE(acceptKnownAdvisoriesRefusal(runtime, "", "", std::string(32, 'a'), exported, false).has_value());
    REQUIRE(acceptKnownAdvisoriesRefusal(runtime, "", "", "", {}, false).has_value());
    REQUIRE(acceptKnownAdvisoriesRefusal(runtime, "", "", "", exported, true).has_value());
    const auto refusedWith = [&](const std::function<void(SelectionOptions&)>& change) {
        auto options = runtime;
        change(options);
        return acceptKnownAdvisoriesRefusal(options, "", "", "", exported, false).has_value();
    };
    REQUIRE(refusedWith([](SelectionOptions& o) { o.explicitJobs.clear(); }));
    REQUIRE(refusedWith([](SelectionOptions& o) { o.selectAll = true; }));
    REQUIRE(refusedWith([](SelectionOptions& o) { o.recordProofs = true; }));
    REQUIRE(refusedWith([](SelectionOptions& o) { o.jobSpecs.push_back(JobSpec{}); }));
    REQUIRE(refusedWith([](SelectionOptions& o) { o.onlyTests = {"a"}; }));
    REQUIRE(refusedWith([](SelectionOptions& o) { o.focusTests = {"a"}; }));
    REQUIRE(refusedWith([](SelectionOptions& o) { o.repeat = 2; }));
    REQUIRE(refusedWith([](SelectionOptions& o) { o.contentionSeed = 7; }));
    REQUIRE(refusedWith([](SelectionOptions& o) { o.extraEnv = {{"CUSTOM_FLAG", "1"}}; }));
    REQUIRE(refusedWith([](SelectionOptions& o) { o.failed = {"build-runtime"}; }));

    const auto repo = dir.path / "repo";
    initGitRepo(repo);
    writeSimpleJobDefs(repo,
                       {{{"id", "build-core"}, {"kind", "build"}, {"command", "true"}},
                        {{"id", "build-runtime"}, {"kind", "build"}, {"command", "true"}, {"depends_on", {"build-core"}}}});
    writeFile(repo / "tjm.json", R"({"a.txt": {"jobs": ["build-runtime"]}})");
    writeFile(repo / "a.txt", "v1\n");
    const auto head = commitAll(repo);
    const auto marked = getTestsToRun(head, repo.string(), {}, {}, nullptr, nullptr, runtime);
    REQUIRE_EQ(marked.size(), std::size_t{2});
    for (const auto& item : marked) {
        REQUIRE(item.acceptKnownAdvisories);
        REQUIRE(!item.recordProof);
    }
    SelectionOptions ordinary;
    ordinary.explicitJobs = {"build-runtime"};
    const auto unmarked = getTestsToRun(head, repo.string(), {}, {}, nullptr, nullptr, ordinary);
    REQUIRE_EQ(unmarked.size(), std::size_t{2});
    for (const auto& item : unmarked) {
        REQUIRE(!item.acceptKnownAdvisories);
    }

    TestCase buildTc{{}, "build-core", "build", "true", ""};
    Decision clean;
    REQUIRE(shouldExposeComponentStore(buildTc, clean));
    Decision accepting;
    accepting.acceptKnownAdvisories = true;
    REQUIRE(!shouldExposeComponentStore(buildTc, accepting));
    REQUIRE(!shouldExposeComponentStoreReadOnly(buildTc, accepting));
}

// ACCEPT_UNREADABLE_AUDITS=1 on make run-fast travels the same way: only a person's runtime build may accept a crate
// only an unreadable audit set might vouch for, under the same admission, with the same consequences.
void testAcceptUnreadableAuditsOnlyForAPersonsRuntimeBuild()
{
    TempDir dir("accept-unreadable-audits");

    REQUIRE(!validExtraEnvName("SEEDDESK_ACCEPT_UNREADABLE_AUDITS"));
    REQUIRE(!validExtraEnvName("ACCEPT_UNREADABLE_AUDITS"));

    SelectionOptions parsed;
    REQUIRE(!parseSubmitSelection({{"accept_unreadable_audits", true}}, parsed).has_value());
    REQUIRE(parsed.acceptUnreadableAudits);
    REQUIRE(!parsed.acceptKnownAdvisories);
    SelectionOptions malformed;
    REQUIRE(parseSubmitSelection({{"accept_unreadable_audits", "1"}}, malformed).has_value());
    REQUIRE(!malformed.acceptUnreadableAudits);

    SelectionOptions runtime;
    runtime.acceptUnreadableAudits = true;
    runtime.explicitJobs = {"build-runtime"};
    runtime.ignoreProofs = true;
    runtime.recordProofs = false;
    const std::vector<std::string> exported{"target/release"};
    REQUIRE(!acceptKnownAdvisoriesRefusal(runtime, "", "", "", exported, false).has_value());
    const auto gateRefusal = acceptKnownAdvisoriesRefusal(runtime, "attempt-1", "gate", "", exported, false);
    REQUIRE(gateRefusal.has_value());
    REQUIRE(gateRefusal->find("unreadable audit set") != std::string::npos);
    REQUIRE(acceptKnownAdvisoriesRefusal(runtime, "", "", std::string(32, 'a'), exported, false).has_value());
    REQUIRE(acceptKnownAdvisoriesRefusal(runtime, "", "", "", {}, false).has_value());
    auto recording = runtime;
    recording.recordProofs = true;
    REQUIRE(acceptKnownAdvisoriesRefusal(recording, "", "", "", exported, false).has_value());
    auto narrowed = runtime;
    narrowed.extraEnv = {{"CUSTOM_FLAG", "1"}};
    REQUIRE(acceptKnownAdvisoriesRefusal(narrowed, "", "", "", exported, false).has_value());

    const auto repo = dir.path / "repo";
    initGitRepo(repo);
    writeSimpleJobDefs(repo, {{{"id", "build-runtime"}, {"kind", "build"}, {"command", "true"}}});
    writeFile(repo / "tjm.json", R"({"a.txt": {"jobs": ["build-runtime"]}})");
    writeFile(repo / "a.txt", "v1\n");
    const auto head = commitAll(repo);
    const auto marked = getTestsToRun(head, repo.string(), {}, {}, nullptr, nullptr, runtime);
    REQUIRE_EQ(marked.size(), std::size_t{1});
    REQUIRE(marked.front().acceptUnreadableAudits);
    REQUIRE(!marked.front().acceptKnownAdvisories);
    REQUIRE(!marked.front().recordProof);

    TestCase buildTc{{}, "build-runtime", "build", "true", ""};
    Decision accepting;
    accepting.acceptUnreadableAudits = true;
    REQUIRE(accepting.personOverride());
    REQUIRE(!shouldExposeComponentStore(buildTc, accepting));
    REQUIRE(!shouldExposeComponentStoreReadOnly(buildTc, accepting));
}

void testResourcesProbesHistoryAndSampling()
{
    TempDir dir("resources");

    // 1. Failed run on local with tiny peak must not shadow cross-runner successful peaks.
    TestCase job{{}, "heavy-test", "tests", "true", ""};
    job.pastRuns["remote-1"].push_back(TestRun{1, 4.0, 4096 * mib, 2048 * mib, 512 * mib, 30.0, 0});
    job.pastRuns["local"].push_back(TestRun{2, 0.1, 20 * mib, 10 * mib, 4 * 1024, 0.2, 1});
    const auto est = estimateDemand(job, "local");
    REQUIRE(est.has_value());
    REQUIRE(est->ram_peak >= 4096 * mib);
    REQUIRE(est->disk_peak.has_value());
    REQUIRE(*est->disk_peak >= 512 * mib);

    // 2. Exclusive (no-history) job must respect minimum free RAM and disk safety floors on saturated host.
    const auto t0 = Clock::time_point{std::chrono::seconds(3000)};
    auto lowMemRes = makeResources(4.0f, 8, 32 * mib, 16'000 * mib, 50'000 * mib, "/tmp/disk", "ext4:1");
    Scheduler schedLowMem;
    schedLowMem.init(dir.path / "h1", {}, makeManualRunners("local", 100.0f, lowMemRes, t0));
    TestCases cases;
    cases["no-hist"] = TestCase{{}, "no-hist", "vm", "true", ""};
    schedLowMem.addTestCases(cases);
    std::deque<QueueItem> qLowMem{QueueItem{"no-hist", makeKey(1), false, false, {}}};
    const auto decLowMem = schedLowMem.determineLaunchTargets(
        qLowMem, {}, {}, "ext4:1", "local", nullptr, nullptr, 1, nullptr, std::nullopt, t0);
    REQUIRE(decLowMem.empty());
    REQUIRE_EQ(qLowMem[0].waitReasons.at("local").code, "memory");

    auto zeroDiskRes = makeResources(4.0f, 8, 8'000 * mib, 16'000 * mib, 0, "/tmp/disk", "ext4:1");
    Scheduler schedZeroDisk;
    schedZeroDisk.init(dir.path / "h2", {}, makeManualRunners("local", 100.0f, zeroDiskRes, t0));
    schedZeroDisk.addTestCases(cases);
    std::deque<QueueItem> qZeroDisk{QueueItem{"no-hist", makeKey(2), false, false, {}}};
    const auto decZeroDisk = schedZeroDisk.determineLaunchTargets(
        qZeroDisk, {}, {}, "ext4:1", "local", nullptr, nullptr, 1, nullptr, std::nullopt, t0);
    REQUIRE(decZeroDisk.empty());
    REQUIRE_EQ(qZeroDisk[0].waitReasons.at("local").code, "disk");

    // 3. nextSampleTime avoids 1.0s sleep cliff on slow probes, and isSampleFresh scales with probe latency.
    const auto interval = std::chrono::seconds(1);
    const auto slowEnd = t0 + std::chrono::milliseconds(1150);
    const auto nextAt = nextSampleTime(t0, slowEnd, interval);
    REQUIRE(nextAt == slowEnd + std::chrono::milliseconds(50));
    // Sample with 1.15s probe duration remains fresh for 2.2s (> 2*interval, <= elapsed + interval + 1s).
    REQUIRE(isSampleFresh(slowEnd + std::chrono::milliseconds(2200), slowEnd,
                          std::chrono::milliseconds(1150), interval));
    REQUIRE(!isSampleFresh(slowEnd + std::chrono::milliseconds(3500), slowEnd,
                           std::chrono::milliseconds(1150), interval));

    REQUIRE(schedLowMem.updateRunnerDisks("local", {"/tmp/disk-a", "/tmp/disk-b"}));
    REQUIRE(!schedLowMem.updateRunnerDisks("nonexistent", {"/tmp/x"}));
}

// The slice every job runs under gives way to the desktop by weight alone: CPUWeight=idle (cpu.idle=1) made tasks that
// woke on CPUs running jobs wait tens of milliseconds.
void testCpuSliceUsesMinimumCpuWeightInsteadOfIdle()
{
    TempDir dir("cpu-slice-weight");
    const auto binDir = dir.path / "bin";
    std::filesystem::create_directories(binDir);
    const auto log = (dir.path / "calls").string();
    const auto writeFake = [&](const char* name, const std::string& body) {
        writeFile(binDir / name, "#!/bin/sh\n" + body);
        chmod((binDir / name).c_str(), 0755);
    };
    const std::string record = "printf '%s\\n' \"${0##*/} $*\" >> '" + log + "'\n";
    writeFake("busctl", record);
    writeFake("systemctl", record + "case \"$2\" in show) echo /sds-unit-slice ;; esac\n");
    writeFake("cat", "case \"$1\" in /sys/fs/cgroup/sds-unit-slice/cpu.max) echo '200000 100000' ;; *) exit 1 ;; esac\n");

    const char* oldPath = std::getenv("PATH");
    const ScopedEnv pathEnv("PATH", binDir.string() + (oldPath ? std::string(":") + oldPath : std::string{}));
    const auto propertyCalls = [&](bool idlePriority, const std::string& expectedReadback) {
        std::filesystem::remove(log);
        std::string sliceName;
        {
            const CpuSlice slice(Host("local"), 2.0, "sdsunit", idlePriority);
            sliceName = slice.name();
            REQUIRE_EQ(slice.cgroup(), std::string("/sys/fs/cgroup/sds-unit-slice"));
            REQUIRE_EQ(slice.ioWeightStatus(), expectedReadback);
        }
        // An earlier service's slice, whatever its CPU policy, is stopped before this one is created.
        const auto calls = readFile(log);
        const auto stopped = calls.find("systemctl --user stop sdsunit[0-9]*.slice\n");
        const auto created = calls.find("StartTransientUnit");
        REQUIRE(stopped != std::string::npos);
        REQUIRE(created != std::string::npos);
        REQUIRE(stopped < created);
        REQUIRE(calls.find("CPUWeight=idle") == std::string::npos);
        REQUIRE(calls.find("AllowedCPUs") == std::string::npos);

        std::vector<std::string> properties;
        std::istringstream lines(calls);
        const std::string prefix = "systemctl --user set-property --runtime " + sliceName + " ";
        for (std::string line; std::getline(lines, line);) {
            if (line.rfind(prefix, 0) == 0) {
                properties.push_back(line.substr(prefix.size()));
            } else {
                REQUIRE(line.find("set-property") == std::string::npos);
            }
        }
        return properties;
    };
    const std::vector<std::string> wanted{"CPUWeight=1", "IOAccounting=yes IOWeight=10"};
    REQUIRE(propertyCalls(true, "controller_unavailable") == wanted);
    REQUIRE(propertyCalls(false, "not_requested").empty());
    const auto kernel = [&](const std::string& weights) {
        writeFake("cat", "case \"$1\" in\n"
                         "/sys/fs/cgroup/sds-unit-slice/cpu.max) echo '200000 100000' ;;\n"
                         "/sys/fs/cgroup/sds-unit-slice/io.stat) exit 0 ;;\n"
                         "/sys/fs/cgroup/sds-unit-slice/io.weight) echo '" + weights + "' ;;\n"
                         "*) exit 1 ;; esac\n");
    };
    kernel("default 10\n259:0 10");
    REQUIRE(propertyCalls(true, "verified_10") == wanted);
    for (const auto* weight : {"default 100", "default 10\n259:0 100", "259:0 10", "default 10\nunknown 10", ""}) {
        kernel(weight);
        REQUIRE(propertyCalls(true, "weight_mismatch") == wanted);
    }
    writeFake("systemctl", record + "case \"$2\" in show) echo /sds-unit-slice ;; set-property) exit 1 ;; esac\n");
    REQUIRE(propertyCalls(true, "request_failed") == wanted);
}

void testSystemdUnitStopTimeoutAndCancelRetryPacing()
{
    TempDir dir("unit-stop-timeout-cancel");
    const auto wsLocal = dir.path / "ws-local";
    std::filesystem::create_directories(wsLocal);

    // 1. Every systemd-run transient unit must declare TimeoutStopSec=5s and SendSIGKILL=yes alongside
    //    KillMode=control-group and ExitType=cgroup so a bwrap pid-namespace init race or SIGTERM-ignoring
    //    job child cannot hang cancel/stop/shutdown for systemd's 90 s default timeout.
    const auto slice = CpuSlice::makeManualForTest(4.0);
    const auto simWs = Workspace::makeSimulatedForTest("local", wsLocal / "ws-1");
    Decision dec;
    dec.runnerId = "local";
    dec.run.id = "run-1";
    dec.run.jobId = "tests-a";
    dec.run.systemdName = "sds-run-test-1.service";

    const auto contains = [](const std::vector<std::string>& args, std::string_view needle) {
        return std::find(args.begin(), args.end(), needle) != args.end();
    };
    for (const std::string kind : {"build", "tests", "vm"}) {
        TestCase tc{{}, "job-" + kind, kind, "true", ""};
        const auto props = systemdRunUnitProperties(*slice, dec, tc, *simWs, "/tmp/final", std::chrono::seconds(300));
        REQUIRE(contains(props, "--property=IOAccounting=yes"));
        REQUIRE(contains(props, "--property=IOWeight=1000") == (kind == "vm"));
        REQUIRE(contains(props, "--property=IOWeight=100") == (kind != "vm"));
        REQUIRE(contains(props, "--property=ExitType=cgroup"));
        REQUIRE(contains(props, "--property=KillMode=control-group"));
        REQUIRE(contains(props, "--property=TimeoutStopSec=5s"));
        REQUIRE(contains(props, "--property=SendSIGKILL=yes"));
        if (kind == "tests") {
            REQUIRE(contains(props, "--property=Delegate=memory"));
            REQUIRE(contains(props, "--property=DelegateSubgroup=main"));
        }
        if (kind == "vm") {
            REQUIRE(contains(props, "--property=MemorySwapMax=0"));
        }
    }

    // 2. executeRun with an already-set cancelFlag aborts immediately before spawning any subprocess or
    //    creating any run directory.
    auto preCancelled = std::make_shared<std::atomic<bool>>(true);
    TestCase quickTc{{}, "quick", "check", "sleep 60", ""};
    const auto preRes = executeRun(dec, quickTc, *simWs, *slice, std::chrono::seconds(60),
                                   []() -> std::optional<RunUsage> { return std::nullopt; },
                                   {64, std::chrono::hours{24}, 0}, defaultJobMemoryLimitBytes, preCancelled);
    REQUIRE(!preRes.started);
    REQUIRE_EQ(preRes.exitStatus, 143);
    REQUIRE(preRes.error.find("cancelled") != std::string::npos);
    REQUIRE(!std::filesystem::exists(simWs->data() / "runs" / dec.run.id));

    // 3. Service::cancel retries stopRun at 1 s cadence (catching a unit-registration race without hammering
    //    on every unrelated wakeup or sleeping 10 s), and settles cleanly once the stopped run completes.
    SimulatedServiceFixture f(dir.path, "state", Clock::time_point{std::chrono::seconds(5000)}, 2);
    f.addRunner("local", RunnerOpts{}.cpu(4.0f, 4, 80.0f).ram(8'000 * mib).slice(4.0));
    f.addJob("slow-test", "tests");
    f.start();
    f.recordRun("slow-test", "local", 1.0, 60.0, 128 * mib, 64 * mib, 8 * mib);

    const auto sub = f.service->submitPreparedForTest(
        f.makeReq("wt", {QueueItem{"slow-test", makeKey(888), false, false, {}}}));
    f.service->stepForTest();
    REQUIRE_EQ(f.started.size(), std::size_t{1});

    const auto cancelAsync = f.service->commandForTest({{"command", "cancel"}, {"id", sub.at("id")}});
    REQUIRE(cancelAsync.value("async_waiting", false));
    REQUIRE_EQ(f.stopped.size(), std::size_t{1});

    f.simNow += std::chrono::milliseconds(300);
    f.service->stepForTest();
    REQUIRE_EQ(f.stopped.size(), std::size_t{1});

    f.simNow += std::chrono::milliseconds(800);
    f.service->stepForTest();
    REQUIRE_EQ(f.stopped.size(), std::size_t{2});

    f.completeFail(f.started[0].run.id, 137, {}, 1.1);
    f.service->stepForTest();
    const auto st = f.service->commandForTest({{"command", "status"}, {"id", sub.at("id")}});
    REQUIRE_EQ(st.at("state").get<std::string>(), "cancelled");
}

void testIdleRemoteRunnerActivatesWaitingRequestPastLocalOnlyTail()
{
    SimulatedServiceFixture f("idle-remote-past-local-tail", Clock::time_point{std::chrono::seconds(6000)}, 1);
    f.addRunner("local", RunnerOpts{}.cpu(0.1f, 8, 80.0f));
    f.addRunner("remote-1");
    f.addJob("local-osv", "tests").localOnly = true;
    f.addJob("unit-fast", "tests");
    f.start();
    f.recordRunOnAll("local-osv", 2.0, 5.0, 256 * mib, 128 * mib, 32 * mib);
    f.recordRunOnAll("unit-fast", 2.0, 5.0, 256 * mib, 128 * mib, 32 * mib);

    auto req1 = f.makeReq("wt1", {QueueItem{"local-osv", makeKey(910), false, false, {}}});
    auto req2 = f.makeReq("wt2", {QueueItem{"unit-fast", makeKey(911), false, false, {}}});
    req2->submittedAt = req1->submittedAt + std::chrono::milliseconds(10);
    // Request 3 also wants remote-1, but must remain Waiting once req2 is feeding remote-1 (bounded by 2*slots).
    auto req3 = f.makeReq("wt3", {QueueItem{"unit-fast", makeKey(912), false, false, {}}});
    req3->submittedAt = req1->submittedAt + std::chrono::milliseconds(20);

    const auto sub1 = f.service->submitPreparedForTest(req1);
    const auto sub2 = f.service->submitPreparedForTest(req2);
    const auto sub3 = f.service->submitPreparedForTest(req3);
    f.service->stepForTest();

    // Even with maxActiveRequests=1 and req1 blocked on local-osv, req2 must activate and offload onto idle remote-1,
    // while req3 stays waiting.
    REQUIRE_EQ(f.started.size(), std::size_t{1});
    REQUIRE_EQ(f.started[0].runnerId, "remote-1");
    REQUIRE_EQ(f.started[0].run.jobId, "unit-fast");
    const auto st1 = f.service->commandForTest({{"command", "status"}, {"id", sub1.at("id")}});
    const auto st2 = f.service->commandForTest({{"command", "status"}, {"id", sub2.at("id")}});
    const auto st3 = f.service->commandForTest({{"command", "status"}, {"id", sub3.at("id")}});
    REQUIRE_EQ(st1.at("state").get<std::string>(), "active");
    REQUIRE_EQ(st2.at("state").get<std::string>(), "active");
    REQUIRE_EQ(st3.at("state").get<std::string>(), "waiting");
}

// When maxActiveRequests=3 slots are held by requests unable to run on idle remote-1 (group-pinned
// builds or tests needing local outputs), waiting requests (even past a blocked local-only waiter)
// must activate to feed remote-1.
void runIdleRunnerUnusableByActiveRequestsScenario(bool pinnedBuilds)
{
    SimulatedServiceFixture f(pinnedBuilds ? "idle-runner-group-pinned" : "idle-runner-deeper-waiting",
                              Clock::time_point{std::chrono::seconds(6000)}, 3);
    f.addRunner("local", RunnerOpts{}.cpu(0.1f, 8, 80.0f));
    f.addRunner("remote-1");
    f.addJob("build-a", "build");
    f.addJob("tests-a", "tests");
    f.addJob("local-osv", "tests").localOnly = true;
    f.start();
    for (const auto* id : {"build-a", "tests-a", "local-osv"}) {
        f.recordRunOnAll(id, 2.0, 5.0, 256 * mib, 128 * mib, 32 * mib);
    }

    const auto submittedAt = std::chrono::system_clock::now();
    std::uint64_t nextKey = 960;
    const auto makeRequest = [&](int index, std::vector<QueueItem> items) {
        auto request = f.makeReq("wt" + std::to_string(index), std::move(items));
        request->submittedAt = submittedAt + std::chrono::milliseconds(10 * index);
        return request;
    };

    std::vector<nlohmann::json> activeSubs;
    for (int index = 1; index <= 3; ++index) {
        const auto builtOnLocal = makeKey(nextKey++);
        auto request = makeRequest(index, {QueueItem{"tests-a", makeKey(nextKey++), false, false,
                                                     {{builtOnLocal, DependencyRequirement::LocalBuildOutput}}}});
        request->completed["local"].insert(builtOnLocal);
        if (pinnedBuilds) {
            QueueItem build{"build-a", makeKey(nextKey++), false, false, {}};
            build.buildGroup = 1;
            build.groupOn = "local";
            request->groupMachines[1] = "local";
            enqueueRequestItem(*request, std::move(build));
        }
        activeSubs.push_back(f.service->submitPreparedForTest(request));
    }
    std::optional<nlohmann::json> unfeedableSub;
    if (!pinnedBuilds) {
        unfeedableSub = f.service->submitPreparedForTest(
            makeRequest(4, {QueueItem{"local-osv", makeKey(nextKey++), false, false, {}}}));
    }
    const auto feederBuild = makeKey(nextKey++);
    const auto feederSub =
        f.service->submitPreparedForTest(makeRequest(5, {QueueItem{"build-a", feederBuild, false, false, {}}}));
    const auto lastBuild = makeKey(nextKey++);
    const auto lastSub =
        f.service->submitPreparedForTest(makeRequest(6, {QueueItem{"build-a", lastBuild, false, false, {}}}));

    f.service->stepForTest();

    const auto stateOf = [&](const nlohmann::json& sub) {
        return f.service->commandForTest({{"command", "status"}, {"id", sub.at("id")}}).at("state").get<std::string>();
    };
    for (const auto& sub : activeSubs) {
        REQUIRE_EQ(stateOf(sub), "active");
    }
    REQUIRE_EQ(stateOf(feederSub), "active");
    if (unfeedableSub) {
        REQUIRE_EQ(stateOf(*unfeedableSub), "waiting");
    }
    // The highest-ranked request that can use remote-1 starts there first. The active requests start nothing:
    // local has no room and the planner keeps them off remote-1. With 6 of remote-1's 8 cores still free and no
    // active request able to use them, the next waiting request may follow within 2 * maxActiveRequests.
    REQUIRE(!f.started.empty());
    REQUIRE(f.started[0].run.jobKey == feederBuild);
    for (const auto& decision : f.started) {
        REQUIRE_EQ(decision.runnerId, "remote-1");
        REQUIRE(decision.run.jobKey == feederBuild || decision.run.jobKey == lastBuild);
    }
    REQUIRE_EQ(stateOf(lastSub), f.started.size() == 2 ? "active" : "waiting");
}

void testIdleRunnerActivatesWaitingRequestPastGroupPinnedBuilds()
{
    runIdleRunnerUnusableByActiveRequestsScenario(true);
}

void testIdleRunnerActivatesFirstWaitingRequestThatCanUseIt()
{
    runIdleRunnerUnusableByActiveRequestsScenario(false);
}

void testHomelessSoleRunnerEstablishesReservationAndHomeWait()
{
    SimulatedServiceFixture f("homeless-sole-runner-res", Clock::time_point{std::chrono::seconds(7000)}, 3);
    f.addRunner("local", RunnerOpts{}.cpu(4.0f, 4, 80.0f));
    f.addJob("blocker", "tests");
    f.addJob("med-2c", "tests");
    f.addJob("small-1c", "tests");
    f.start();
    f.recordRun("blocker", "local", 2.0, 5.0, 256 * mib, 128 * mib, 32 * mib);
    f.recordRun("med-2c", "local", 2.5, 10.0, 256 * mib, 128 * mib, 32 * mib);
    // small-1c: 1.0 core, 20s -> fits 1.2 free cores now, except that 2.5 + 1.0 = 3.5 > 3.2 would delay med-2c.
    f.recordRun("small-1c", "local", 1.0, 20.0, 256 * mib, 128 * mib, 32 * mib);

    auto req1 = f.makeReq("wt1", {QueueItem{"blocker", makeKey(920), false, false, {}}});
    f.service->submitPreparedForTest(req1);
    f.service->stepForTest();
    REQUIRE_EQ(f.started.size(), std::size_t{1});

    auto localRes = f.resources.at("local");
    localRes.cpu = 2.0f;
    localRes.countedUsage[f.started[0].run.id] = {2.0, 128 * mib, 0, 32 * mib};
    f.setSample("local", localRes);

    auto req2 = f.makeReq("wt2", {QueueItem{"med-2c", makeKey(921), false, false, {}}});
    req2->submittedAt = req1->submittedAt + std::chrono::milliseconds(10);
    // Request 3 (newer in main) has long small-1c (1.0 core, 20s) that would delay req2 if req2's dry-probe
    // reservation were discarded.
    auto req3 = f.makeReq("wt3", {QueueItem{"small-1c", makeKey(922), false, false, {}}});
    req3->submittedAt = req1->submittedAt + std::chrono::milliseconds(20);

    f.service->submitPreparedForTest(req2);
    f.service->submitPreparedForTest(req3);
    f.service->stepForTest();

    REQUIRE_EQ(f.started.size(), std::size_t{1});

    // Part 2: under foreign load (1.5 free cores, no activeRuns/BackfillReservation), homeless req2
    // (sole runner local) must set homeWaitingForResources["local"] so remote-1-homed helping
    // cannot steal local once remote-1's 2.0 free cores fill.
    f.addDynamicRunner("remote-1", RunnerOpts{}.cpu(2.0f, 2));
    // Give blocker longer duration than small-1c so prioritizeQueue places blocker first on remote-1 (2.0 cores),
    // leaving small-1c (1.0 core) to attempt helping on local (1.5 free cores under foreign load).
    f.recordRun("blocker", "remote-1", 2.0, 30.0, 256 * mib, 128 * mib, 32 * mib);
    f.recordRun("small-1c", "remote-1", 1.0, 10.0, 256 * mib, 128 * mib, 32 * mib);

    // Apply foreign load on local (1.5 free cores) and exclude remote-1 on req2 before stepping so req2 stays
    // homeless and waiting on local once req1's blocker finishes.
    localRes.cpu = 1.5f;
    localRes.countedUsage.clear();
    f.setSample("local", localRes);
    req2->excludedRunners.insert("remote-1");

    // Finish req1's blocker and cancel req3 so only homeless req2 + new remote-homed req4 remain.
    f.completeOk(f.started[0].run.id, 5.0);
    f.service->commandForTest({{"command", "cancel"}, {"id", 3}});
    REQUIRE_EQ(f.started.size(), std::size_t{1});

    // Request 4 starts blocker (2.0 cores) on remote-1 (so remote-1 becomes its home and is now full),
    // and also has small-1c (1.0 core) which would fit local's 1.5 free cores via helping if homeless req2
    // did not set homeWaitingForResources["local"].
    auto req4 = f.makeReq("wt4",
                          {QueueItem{"blocker", makeKey(923), false, false, {}},
                           QueueItem{"small-1c", makeKey(924), false, false, {}}},
                          "c4");
    req4->submittedAt = req1->submittedAt + std::chrono::milliseconds(30);
    f.service->submitPreparedForTest(req4);
    f.service->stepForTest();

    // Only req4's blocker on remote-1 should have started (total started == 2); req4's small-1c must not
    // jump onto local ahead of homeless req2.
    REQUIRE_EQ(f.started.size(), std::size_t{2});
    REQUIRE_EQ(f.started[1].runnerId, "remote-1");
    REQUIRE_EQ(f.started[1].run.jobId, "blocker");
}

void testSettledIntermediateBuildWithFailedLeafBlocksWithoutDeadlockOrChurn()
{
    TempDir dir("settled-mid-failed-leaf");

    auto initSuite = [&](SimulatedServiceFixture& f, bool localBusyInitially) {
        auto remoteCaps = makeTestCaps(false);
        remoteCaps.vmReason = "no KVM";
        f.addRunner("local", RunnerOpts{}.cpu(localBusyInitially ? 0.2f : 8.0f, 8, 80.0f).withCaps(makeTestCaps(true)));
        f.addRunner("remote-1", RunnerOpts{}.cpu(8.0f, 8, 80.0f).withCaps(remoteCaps).configOnly());
        f.addJob("bld-leaf-a", "build");
        f.addJob("bld-leaf-b", "build");
        f.addJob("bld-runtime", "build");
        f.addJob("vm-smoke", "vm").localOnly = true;
        f.start();
        for (const char* id : {"bld-leaf-a", "bld-leaf-b", "bld-runtime", "vm-smoke"}) {
            f.recordRunOnAll(id, 1.0, 5.0, 256 * mib, 128 * mib, 32 * mib);
        }
    };

    auto buildDagReq = [&](const SimulatedServiceFixture& f, const std::string& wt, std::uint64_t keyBase) {
        const auto kA = makeKey(keyBase + 1);
        const auto kB = makeKey(keyBase + 2);
        const auto kMid = makeKey(keyBase + 3);
        return f.makeReq(wt,
                         {QueueItem{"bld-leaf-a", kA, false, false, {}},
                          QueueItem{"bld-leaf-b", kB, false, false, {}},
                          QueueItem{"bld-runtime", kMid, false, false,
                                    {{kA, DependencyRequirement::LocalBuildOutput},
                                     {kB, DependencyRequirement::LocalBuildOutput}}},
                          QueueItem{"vm-smoke", makeKey(keyBase + 4), false, false,
                                    {{kMid, DependencyRequirement::LocalBuildOutput}}}},
                         "c1");
    };

    // Part 1: stop-jobs settles `bld-runtime` (puts it in completed[""], built on no runner),
    // `bld-leaf-a` passes on remote-1, `bld-leaf-b` fails -> `vm-smoke` must immediately be marked
    // Blocked (not deadlock forever) and `bld-leaf-a` must not be rebuilt as a wasted extra build on local.
    {
        SimulatedServiceFixture f(dir.path, "part1", Clock::time_point{std::chrono::seconds(8000)}, 2);
        initSuite(f, false);
        const auto sub = f.service->submitPreparedForTest(buildDagReq(f, "wt-p1", 930));
        f.service->stepForTest();
        REQUIRE_EQ(f.started.size(), std::size_t{2});

        const auto stopRep = f.service->commandForTest(
            {{"command", "stop-jobs"}, {"id", sub.at("id")}, {"jobs", nlohmann::json::array({"bld-runtime"})}});
        REQUIRE(!stopRep.contains("error"));

        for (const auto& dec : f.started) {
            f.service->completeRunForTest(
                makeRunResult(dec.run.id, (dec.run.jobId == "bld-leaf-a") ? 0 : 1, 2.0));
        }
        f.service->stepForTest();

        REQUIRE_EQ(f.started.size(), std::size_t{2});
        const auto status = f.service->commandForTest({{"command", "status"}, {"id", sub.at("id")}});
        REQUIRE_EQ(status.at("state").get<std::string>(), "failed");
        std::string vmState;
        for (const auto& j : status.at("jobs")) {
            if (j.at("id").get<std::string>() == "vm-smoke") {
                vmState = j.at("state").get<std::string>();
            }
        }
        REQUIRE_EQ(vmState, "blocked");
    }

    // Part 2: Leaves and bld-runtime pass on remote-1 while local is busy; queueRequiredExtraBuilds
    // queues bld-leaf-a once without drop-and-requeue across plan() ticks, then freeing local
    // completes bld-leaf-a -> bld-leaf-b -> bld-runtime -> vm-smoke.
    {
        SimulatedServiceFixture f(dir.path, "part2", Clock::time_point{std::chrono::seconds(9000)}, 2);
        initSuite(f, true);
        const auto sub = f.service->submitPreparedForTest(buildDagReq(f, "wt-p2", 940));
        f.service->stepForTest();
        REQUIRE_EQ(f.started.size(), std::size_t{2});
        f.completeOk(f.started[0].run.id, 2.0);
        f.completeOk(f.started[1].run.id, 2.0);
        f.service->stepForTest();
        REQUIRE_EQ(f.started.size(), std::size_t{3});
        REQUIRE_EQ(f.started[2].run.jobId, "bld-runtime");
        REQUIRE_EQ(f.started[2].runnerId, "remote-1");
        f.completeOk(f.started[2].run.id, 2.0);

        // Now only `vm-smoke` (localOnly) remains, while local has only 0.2 free cores (cannot start yet).
        // Step 5 times: `bld-leaf-a` should be queued once (1 queued row in extra-builds.csv), not dropped & requeued 5 times.
        for (int tick = 0; tick < 5; ++tick) {
            f.service->stepForTest();
        }
        std::size_t queuedRows = 0;
        {
            std::ifstream csv(f.config.extraBuildsPath);
            std::string line;
            while (std::getline(csv, line)) {
                if (line.find(",queued,") != std::string::npos) {
                    ++queuedRows;
                }
            }
        }
        REQUIRE_EQ(queuedRows, std::size_t{1});

        auto freeLocal = f.resources.at("local");
        freeLocal.cpu = 8.0f;
        f.setSample("local", freeLocal);
        std::size_t cursor = f.started.size();
        for (int step = 0; step < 10; ++step) {
            f.service->stepForTest();
            while (cursor < f.started.size()) {
                f.completeOk(f.started[cursor].run.id, 2.0);
                ++cursor;
            }
        }
        const auto status = f.service->commandForTest({{"command", "status"}, {"id", sub.at("id")}});
        REQUIRE_EQ(status.at("state").get<std::string>(), "passed");
    }
}

void testStopSiblingsOnFailureSuppressesLostSiblingRequeue()
{
    SimulatedServiceFixture f("stop-siblings-lost-requeue", Clock::time_point{std::chrono::seconds(9500)}, 2);
    // 2 cores on local, 2 cores on remote-1 -> forces 2-core siblings across both runners.
    f.addRunner("local", RunnerOpts{}.cpu(2.0f, 2));
    f.addRunner("remote-1", RunnerOpts{}.cpu(2.0f, 2).configOnly());
    f.addJob("bld-a", "build");
    f.addJob("unit-med", "tests");
    f.addJob("unit-fast", "tests");
    f.start();
    f.recordRunOnAll("bld-a", 1.5, 4.0, 256 * mib, 128 * mib, 32 * mib);
    f.recordRunOnAll("unit-med", 1.5, 6.0, 256 * mib, 128 * mib, 32 * mib);
    f.recordRunOnAll("unit-fast", 1.5, 2.0, 256 * mib, 128 * mib, 32 * mib);

    QueueItem bld{"bld-a", makeKey(951), false, false, {}};
    QueueItem sib1{"unit-med", makeKey(952), false, false, {}};
    sib1.occurrenceId = "unit-med#1";
    QueueItem sib2{"unit-med", makeKey(953), false, false, {}};
    sib2.occurrenceId = "unit-med#2";
    QueueItem sib3{"unit-med", makeKey(954), false, false, {}};
    sib3.occurrenceId = "unit-med#3";
    QueueItem other{"unit-fast", makeKey(955), false, false, {{bld.jobKey, DependencyRequirement::LocalBuildOutput}}};
    auto req = f.makeReq("wt", {bld, sib1, sib2, sib3, other}, "c1");
    req->stopSiblingsOnFailure = true;

    const auto sub = f.service->submitPreparedForTest(req);
    f.service->stepForTest();
    REQUIRE_EQ(f.started.size(), std::size_t{2});
    const auto bldDec = f.started[0];
    REQUIRE_EQ(bldDec.run.jobId, "bld-a");
    REQUIRE_EQ(bldDec.runnerId, "remote-1");

    f.completeOk(bldDec.run.id, 4.0);
    f.service->stepForTest();
    REQUIRE_EQ(f.started.size(), std::size_t{3});
    const auto sib1Dec = f.started[1];
    const auto sib2Dec = f.started[2];
    REQUIRE_EQ(sib1Dec.effectiveId(), "unit-med#1");
    REQUIRE_EQ(sib2Dec.effectiveId(), "unit-med#2");
    REQUIRE_EQ(sib2Dec.runnerId, "remote-1");

    // Fail unit-med#1 on local -> queued unit-med#3 is immediately dropped as Blocked,
    // and unit-med is recorded in stoppedSiblingBaseJobs. (Note: local is now free and may speculatively
    // start an extra build of bld-a on local before remote-1 drops, so track `cursor` from before this step.)
    std::size_t cursor = f.started.size();
    f.completeFail(sib1Dec.run.id, 1, {}, 2.0);
    f.service->stepForTest();

    // Now drop remote-1 (SSH loss) while unit-med#2 is running there.
    // unit-med#2 must not be requeued or restarted (must become Blocked), while bld-a completes on local
    // so unrelated `unit-fast` still runs and passes cleanly.
    RunResult lost;
    lost.runId = sib2Dec.run.id;
    lost.lost = true;
    lost.started = false;
    lost.exitStatus = 255;
    lost.error = "simulated SSH drop";
    f.service->completeRunForTest(lost);
    for (int step = 0; step < 8; ++step) {
        f.service->stepForTest();
        while (cursor < f.started.size()) {
            REQUIRE(f.started[cursor].effectiveId() != "unit-med#2");
            REQUIRE(f.started[cursor].effectiveId() != "unit-med#3");
            f.completeOk(f.started[cursor].run.id, 2.0);
            ++cursor;
        }
    }

    const auto status = f.service->commandForTest({{"command", "status"}, {"id", sub.at("id")}});
    REQUIRE_EQ(status.at("state").get<std::string>(), "failed");
    std::map<std::string, std::string> states;
    for (const auto& j : status.at("jobs")) {
        states[j.at("id").get<std::string>()] = j.at("state").get<std::string>();
    }
    REQUIRE_EQ(states["unit-med#1"], "failed");
    REQUIRE_EQ(states["unit-med#2"], "blocked");
    REQUIRE_EQ(states["unit-med#3"], "blocked");
    REQUIRE_EQ(states["bld-a"], "passed");
    REQUIRE_EQ(states["unit-fast"], "passed");
}

void testBuildCpuFloorAndSendLineBackpressureShutdown()
{
    // 1. Build jobs keep a modest CPU floor (min(cpu_avg, 2.0)) in both history and fallback paths
    //    so brief idle precheck/lock samples never collapse reservations to near-zero and pack
    //    dozens of builds onto one host simultaneously.
    TestCase heavyBuild{{}, "build-heavy", "build", "true", ""};
    heavyBuild.pastRuns["local"].push_back(TestRun{1, 5.0, 1024 * mib, 512 * mib, 64 * mib, 20.0, 0});
    const auto heavyEst = estimateDemand(heavyBuild, "local");
    REQUIRE(heavyEst.has_value());
    REQUIRE_NEAR(heavyEst->cpu_avg, 5.0, 1e-6);
    REQUIRE_NEAR(heavyEst->cpu_floor, 2.0, 1e-6);

    TestCase lightBuild{{}, "build-light", "build", "true", ""};
    lightBuild.pastRuns["local"].push_back(TestRun{1, 0.75, 256 * mib, 128 * mib, 16 * mib, 4.0, 0});
    const auto lightEst = estimateDemand(lightBuild, "local");
    REQUIRE(lightEst.has_value());
    REQUIRE_NEAR(lightEst->cpu_avg, 0.75, 1e-6);
    REQUIRE_NEAR(lightEst->cpu_floor, 0.75, 1e-6);

    TestCase fallbackBuild{{}, "build-fb", "build", "true", ""};
    fallbackBuild.estimatedRam = 512 * mib;
    const auto fbBuildEst = estimateDemand(fallbackBuild, "local");
    REQUIRE(fbBuildEst.has_value());
    REQUIRE_NEAR(fbBuildEst->cpu_avg, 4.0, 1e-6);
    REQUIRE_NEAR(fbBuildEst->cpu_floor, 2.0, 1e-6);

    // RunnerBudget::reserve must hold the build's CPU floor when a live probe catches it idle.
    RunnerBudget budget;
    budget.plannedAt = Clock::now();
    budget.cpu = 8.0;
    budget.cpuLimit = 8.0;
    budget.ram = 16'000 * mib;
    budget.ramTotal = 16'000 * mib;
    budget.peak = 16'000 * mib;
    budget.peakTotal = 16'000 * mib;
    Run runningBuild;
    runningBuild.id = "r-build";
    runningBuild.jobId = "build-heavy";
    runningBuild.estimate = *heavyEst;
    RunUsage idleSample;
    idleSample.cpu = 0.2;
    idleSample.ram = 64 * mib;
    budget.reserve(runningBuild, idleSample);
    REQUIRE_NEAR(budget.cpu, 8.0 - (2.0 - 0.2), 1e-6);

    // 2. sendLine tolerates full-buffer backpressure on a live slow reader without killing the stream.
    const nlohmann::json largeMsg{{"event", "job_finished"},
                                  {"job", "build-heavy"},
                                  {"log_tail", std::string(2 * 1024 * 1024, 'b')}};
    {
        int fds[2]{-1, -1};
        REQUIRE_EQ(socketpair(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0, fds), 0);
        FileDescriptor writer(fds[0]);
        FileDescriptor reader(fds[1]);
        std::atomic<bool> sendResult{false};
        std::thread writerThread([&] {
            sendResult.store(sendLine(writer.get(), largeMsg, [] { return false; }, std::chrono::seconds(15)));
        });
        pollfd pfd{reader.get(), POLLIN, 0};
        REQUIRE(poll(&pfd, 1, 5000) > 0);
        std::string buf;
        const auto received = receiveLine(reader.get(), buf);
        writerThread.join();
        REQUIRE(sendResult.load());
        REQUIRE(received.has_value());
        REQUIRE(nlohmann::json::parse(*received) == largeMsg);
    }

    // 3. sendLine aborts promptly when shouldAbort signals forced shutdown on an unread (stalled) peer.
    {
        int fds[2]{-1, -1};
        REQUIRE_EQ(socketpair(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0, fds), 0);
        FileDescriptor writer(fds[0]);
        FileDescriptor reader(fds[1]);
        std::atomic<bool> abortFlag{false};
        std::atomic<bool> sendResult{true};
        std::thread writerThread([&] {
            sendResult.store(
                sendLine(writer.get(), largeMsg, [&] { return abortFlag.load(); }, std::chrono::seconds(30)));
        });
        pollfd pfd{reader.get(), POLLIN, 0};
        REQUIRE(poll(&pfd, 1, 5000) > 0);
        const auto abortStart = Clock::now();
        abortFlag.store(true);
        writerThread.join();
        const auto abortElapsed = Clock::now() - abortStart;
        REQUIRE(!sendResult.load());
        REQUIRE(abortElapsed < std::chrono::seconds(5));
    }

    // 4. sendLine stops after stallLimit on an unresponsive unread socket even without shutdown.
    {
        int fds[2]{-1, -1};
        REQUIRE_EQ(socketpair(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0, fds), 0);
        FileDescriptor writer(fds[0]);
        FileDescriptor reader(fds[1]);
        const bool ok = sendLine(writer.get(), largeMsg, [] { return false; }, std::chrono::milliseconds(60));
        REQUIRE(!ok);
    }
}

void testOverallStatusTelemetryAndServerUpdates()
{
    SimulatedServiceFixture f("telemetry-and-server-updates", Clock::time_point{std::chrono::seconds(8000)}, 1);
    const auto wsLocal = f.root / "ws-local";
    auto res = makeResources(4.0f, 8, 6'000 * mib, 16'000 * mib, 50'000 * mib, wsLocal.string(), "ext4:local");
    res.disk[wsLocal.string()].totalBytes = 100'000 * mib;
    f.addRunnerWithResources("local", {wsLocal.string()}, 80.0f, res);
    f.addJob("job-a", "tests");
    f.addJob("job-b", "tests");
    f.start();
    f.recordRun("job-a", "local", 2.0, 40.0, 256 * mib, 128 * mib, 8 * mib);
    f.recordRun("job-b", "local", 2.0, 25.0, 256 * mib, 128 * mib, 8 * mib);

    const auto makeReq = [&](const std::string& wt, const std::vector<std::string>& jobIds) {
        std::vector<QueueItem> items;
        TestCases reqCases;
        std::size_t idx = 1;
        for (const auto& jid : jobIds) {
            QueueItem item{jid, makeKey(idx++), false, false, {}};
            if (idx == 3) {
                item.dependencies.push_back({makeKey(1), DependencyRequirement::Success});
            }
            items.push_back(std::move(item));
            reqCases.emplace(jid, f.cases.at(jid));
        }
        auto req = makePreparedRequest(wt, reqCases, std::move(items));
        req->base = std::string(40, '1');
        return req;
    };

    f.service->submitPreparedForTest(makeReq("/tmp/wt-1", {"job-a", "job-b"}));
    f.service->submitPreparedForTest(makeReq("/tmp/wt-2", {"job-b"}));
    f.service->stepForTest();

    const auto status = f.service->commandForTest({{"command", "status"}});
    REQUIRE(status.value("done", false));
    REQUIRE_EQ(status.at("machines").size(), std::size_t{1});
    const auto& freeObj = status.at("machines")[0].at("free");
    REQUIRE_EQ(freeObj.at("ramTotal").get<std::int64_t>(), 16'000 * mib);
    REQUIRE(std::abs(freeObj.at("cpuLimit").get<double>() - 6.4) < 0.01);
    REQUIRE_EQ(freeObj.at("diskTotal").at(wsLocal.string()).get<std::int64_t>(), 100'000 * mib);

    REQUIRE_EQ(status.at("active").size(), std::size_t{1});
    const auto& act = status.at("active")[0];
    REQUIRE_EQ(act.at("phase").get<std::string>(), "running");
    REQUIRE(act.at("preparing_runners").is_array());
    REQUIRE(act.at("preparing_runners").empty());
    REQUIRE_EQ(act.at("queued_jobs").size(), std::size_t{1});
    REQUIRE_EQ(act.at("queued_jobs")[0].get<std::string>(), "job-b");
    REQUIRE(act.contains("remaining_seconds"));
    REQUIRE(act.at("remaining_seconds").get<double>() >= 60.0);
    REQUIRE(act.contains("eta_unix_ms"));

    REQUIRE_EQ(status.at("waiting").size(), std::size_t{1});
    REQUIRE_EQ(status.at("waiting")[0].at("queued_jobs").size(), std::size_t{1});
    REQUIRE_EQ(status.at("waiting")[0].at("queued_jobs")[0].get<std::string>(), "job-b");

    {
        const auto dpkg = parseServerUpdateProbeOutput(
            "builder",
            "BACKEND dpkg\n"
            "Listing...\n"
            "openssl/noble-updates 3.0.13-0ubuntu3.5 amd64 [upgradable from: 3.0.13-0ubuntu3.4]\n"
            "curl/noble-updates 8.5.0-2ubuntu10.6 amd64 [upgradable from: 8.5.0-2ubuntu10.5]\n");
        REQUIRE(dpkg.has_value());
        REQUIRE_EQ(dpkg->alias, "builder");
        REQUIRE_EQ(dpkg->backend, "dpkg");
        REQUIRE_EQ(dpkg->updates, std::size_t{2});
        REQUIRE_EQ(dpkg->packageNames, std::size_t{2});
        REQUIRE_EQ(dpkg->packages.size(), std::size_t{2});
        REQUIRE_EQ(dpkg->packages[0], "curl");
        REQUIRE_EQ(dpkg->packages[1], "openssl");
        REQUIRE_EQ(dpkg->identity.size(), std::size_t{64});

        const auto dpkgSame = parseServerUpdateProbeOutput(
            "builder",
            "BACKEND dpkg\n"
            "curl/noble-updates 8.5.0-2ubuntu10.6 amd64 [upgradable from: 8.5.0-2ubuntu10.5]\n"
            "openssl/noble-updates 3.0.13-0ubuntu3.5 amd64 [upgradable from: 3.0.13-0ubuntu3.4]\n");
        REQUIRE(dpkgSame.has_value());
        REQUIRE_EQ(dpkg->identity, dpkgSame->identity);
    }
    {
        const auto dnf = parseServerUpdateProbeOutput(
            "runner@fedora.example",
            "BACKEND dnf\n"
            "Upgrades\n"
            "kernel-core.x86_64 6.12.4-200.fc41 updates\n"
            "bash.x86_64 5.2.32-1.fc41 updates\n"
            "Obsoleting packages\n"
            "ignored-pkg.x86_64 1.0-1 updates\n");
        REQUIRE(dnf.has_value());
        REQUIRE_EQ(dnf->backend, "dnf");
        REQUIRE_EQ(dnf->updates, std::size_t{2});
        REQUIRE_EQ(dnf->packages.size(), std::size_t{2});
        REQUIRE_EQ(dnf->packages[0], "bash");
        REQUIRE_EQ(dnf->packages[1], "kernel-core");
    }
    {
        const auto pacman = parseServerUpdateProbeOutput(
            "arch-box",
            "BACKEND pacman\n"
            "linux 6.12.1.arch1-1 -> 6.12.2.arch1-1\n"
            "mesa 24.2.0-1 -> 24.3.0-1 [ignored]\n");
        REQUIRE(pacman.has_value());
        REQUIRE_EQ(pacman->backend, "pacman");
        REQUIRE_EQ(pacman->updates, std::size_t{2});
        REQUIRE_EQ(pacman->packages[0], "linux");
        REQUIRE_EQ(pacman->packages[1], "mesa");
    }
    {
        std::string many = "BACKEND pacman\n";
        for (int i = 0; i < 40; ++i) {
            many += "pkg-" + std::to_string(i) + " 1.0-1 -> 2.0-1\n";
        }
        const auto capped = parseServerUpdateProbeOutput("arch-box", many);
        REQUIRE(capped.has_value());
        REQUIRE_EQ(capped->updates, std::size_t{40});
        REQUIRE_EQ(capped->packageNames, std::size_t{40});
        REQUIRE_EQ(capped->packages.size(), std::size_t{32});
    }
    REQUIRE(!parseServerUpdateProbeOutput("builder", "BACKEND unsupported\n").has_value());
    REQUIRE(!parseServerUpdateProbeOutput("bad;alias", "BACKEND dpkg\n").has_value());

    const auto noticeDir = f.root / "notice";
    const auto noticePath = noticeDir / "server-package-updates.json";
    ServerUpdateRecord rec1{"builder", "dpkg", 2, 2, {"curl", "openssl"}, std::string(64, 'a')};
    ServerUpdateRecord rec2{"arch-box", "pacman", 0, 0, {}, std::string(64, 'b')};
    writeServerUpdatesNoticeAtomically(noticePath, {rec1, rec2});
    const auto loaded = loadServerUpdatesNotice(noticePath);
    REQUIRE_EQ(loaded.size(), std::size_t{2});
    REQUIRE_EQ(loaded.at("builder").updates, std::size_t{2});
    REQUIRE_EQ(loaded.at("arch-box").backend, "pacman");

    writeFile(noticeDir / "server-package-updates.rescan.builder", "");
    writeFile(noticeDir / "server-package-updates.rescan.bad;alias", "");
    const auto triggered = consumeServerUpdateRescanTriggers(noticeDir);
    REQUIRE_EQ(triggered.size(), std::size_t{1});
    REQUIRE_EQ(triggered.count("builder"), std::size_t{1});
    REQUIRE(!std::filesystem::exists(noticeDir / "server-package-updates.rescan.builder"));
    REQUIRE(std::filesystem::exists(noticeDir / "server-package-updates.rescan.bad;alias"));
}

void testAttemptIdMetadataAndNonBlockingCancel()
{
    std::atomic<bool> stopObserved{false};
    std::vector<std::string> startedRunIds;
    std::mutex startMutex;
    std::condition_variable startCv;

    SimulatedServiceFixture f("attempt-id-nowait-cancel", Clock::time_point{std::chrono::seconds(9000)}, 1);
    const auto repo = f.root / "repo";
    initGitRepo(repo, true);
    writeSimpleJobDefs(repo,
                       {{{"id", "slow-job"}, {"kind", "tests"}, {"command", "true"}},
                        {{"id", "slow-job-2"}, {"kind", "tests"}, {"depends_on", {"slow-job"}}, {"command", "true"}}});
    writeFile(repo / "tjm.json", R"({"a.txt": {"jobs": ["slow-job", "slow-job-2"]}})");
    writeFile(repo / "a.txt", "v1\n");
    const auto base = commitAll(repo);
    writeFile(repo / "a.txt", "v2\n");
    commitAll(repo, "change");

    f.config.runtimeDir = f.root / "runtime";
    f.addRunner("local", RunnerOpts{}.cpu(4.0f, 8, 80.0f).ram(8'000 * mib, 16'000 * mib));
    f.start({}, false);
    f.installSimulatedHooks(
        nullptr,
        [&](const Request&, const Decision& decision, const TestCase&) {
            const std::lock_guard lock(startMutex);
            startedRunIds.push_back(decision.run.id);
            startCv.notify_all();
        },
        [&](const std::string&, const std::string& runId) {
            const std::lock_guard lock(startMutex);
            if (!startedRunIds.empty() && runId == startedRunIds.front()) {
                stopObserved.store(true, std::memory_order_relaxed);
            }
        });

    auto& service = *f.service;
    const auto completeAllStarted = [&] {
        std::vector<std::string> ids;
        {
            const std::lock_guard lock(startMutex);
            ids = startedRunIds;
        }
        for (const auto& rid : ids) {
            f.completeFail(rid, 137, {}, 0.5);
        }
    };
    std::thread loop([&] { service.run(); });
    try {
        const auto bad = service.answer({{"command", "submit"}, {"worktree", repo.string()}, {"base", base},
                                         {"attempt_id", "bad\nid"}}, nullptr);
        REQUIRE(bad.contains("error"));

        const auto r1 = service.answer({{"command", "submit"}, {"worktree", repo.string()}, {"base", base},
                                        {"replaceable", false}, {"attempt_id", "broker-attempt-1"}}, nullptr);
        REQUIRE(!r1.contains("error"));
        const auto id1 = r1.at("id").get<std::uint64_t>();

        const auto r2 = service.answer({{"command", "submit"}, {"worktree", repo.string()}, {"base", base},
                                        {"replaceable", false}, {"attempt_id", "broker-attempt-2"}}, nullptr);
        REQUIRE(!r2.contains("error"));
        const auto id2 = r2.at("id").get<std::uint64_t>();

        std::string r1RunId;
        {
            std::unique_lock lock(startMutex);
            REQUIRE(startCv.wait_for(lock, std::chrono::seconds(5), [&] { return !startedRunIds.empty(); }));
            r1RunId = startedRunIds.front();
        }

        const auto overall = service.answer({{"command", "status"}}, nullptr);
        REQUIRE_EQ(overall.at("active").size(), std::size_t{1});
        REQUIRE_EQ(overall.at("active")[0].at("attempt_id").get<std::string>(), "broker-attempt-1");
        REQUIRE_EQ(overall.at("waiting").size(), std::size_t{1});
        REQUIRE_EQ(overall.at("waiting")[0].at("attempt_id").get<std::string>(), "broker-attempt-2");

        const auto detail = service.answer({{"command", "status"}, {"id", id1}}, nullptr);
        REQUIRE_EQ(detail.at("attempt_id").get<std::string>(), "broker-attempt-1");

        const auto cancelR2 = service.answer({{"command", "cancel"}, {"id", id2}, {"wait", false}}, nullptr);
        REQUIRE(!cancelR2.contains("error"));
        REQUIRE_EQ(cancelR2.at("state").get<std::string>(), "cancelled");

        const auto cancelReply = service.answer({{"command", "cancel"}, {"id", id1}, {"wait", false}}, nullptr);
        REQUIRE(!cancelReply.contains("error"));
        REQUIRE(cancelReply.value("done", false));
        REQUIRE(cancelReply.value("cancelling", false));
        REQUIRE_EQ(cancelReply.at("state").get<std::string>(), "cancelling");
        REQUIRE(stopObserved.load(std::memory_order_relaxed));

        f.completeFail(r1RunId, 137, {}, 0.5);
        const auto finalR1 = service.answer({{"command", "wait"}, {"id", id1}}, nullptr);
        REQUIRE_EQ(finalR1.at("state").get<std::string>(), "cancelled");
    } catch (...) {
        completeAllStarted();
        service.answer({{"command", "drain"}}, nullptr);
        completeAllStarted();
        loop.join();
        throw;
    }

    const auto drainAll = service.answer({{"command", "drain"}}, nullptr);
    REQUIRE(drainAll.value("done", false));
    loop.join();
}

void testMultiChatHostRequirementsAndPackageParsing()
{
    TempDir dir("host-req");

    {
        const auto dpkg = parseAllPackageVersionsOutput(
            "libwayland-dev:amd64\t1.22.0-2.1build1\tii \n"
            "pkgconf\t1.8.1-2build1\thi \n"
            "removed-pkg\t1.0-1\trc \n",
            "dpkg");
        REQUIRE_EQ(dpkg.at("libwayland-dev:amd64"), "1.22.0-2.1build1");
        REQUIRE_EQ(dpkg.at("libwayland-dev"), "1.22.0-2.1build1");
        REQUIRE_EQ(dpkg.at("pkgconf"), "1.8.1-2build1");
        REQUIRE_EQ(dpkg.count("removed-pkg"), std::size_t{0});

        const auto pacman = parseAllPackageVersionsOutput("wayland 1.23.0-1\nmesa 1:24.2.0-1\n", "pacman");
        REQUIRE_EQ(pacman.at("wayland"), "1.23.0-1");
        REQUIRE_EQ(pacman.at("mesa"), "1:24.2.0-1");

        const auto dnf = parseAllPackageVersionsOutput("wayland-devel\t1.23.0-2.fc41\n", "dnf");
        REQUIRE_EQ(dnf.at("wayland-devel"), "1.23.0-2.fc41");
    }

    {
        const std::string probeText =
            "ARCH x86_64\n"
            "BACKEND dpkg\n"
            "PKG_DB_STAMP 1700000000:4096\n"
            "KVM ok \n"
            "QEMU ok \n"
            "OS_RELEASE_BEGIN\n"
            "ID=ubuntu\n"
            "VERSION_ID=\"24.04\"\n"
            "OS_RELEASE_END\n"
            "PACKAGES_BEGIN\n"
            "foo-dev:amd64\t2.0-1ubuntu1\tii \n"
            "bar-dev\t3.1-4\tii \n"
            "PACKAGES_END\n";
        const auto caps = parseRunnerCapabilitiesOutput(probeText);
        REQUIRE(caps.probed);
        REQUIRE_EQ(caps.architecture, "x86_64");
        REQUIRE_EQ(caps.packageBackend, "dpkg");
        REQUIRE_EQ(caps.packageDbStamp, "1700000000:4096");
        REQUIRE_EQ(caps.installedPackages.at("foo-dev"), "2.0-1ubuntu1");
        REQUIRE_EQ(caps.installedPackages.at("bar-dev"), "3.1-4");
    }

    // 2b. capabilityProbeScript selects the host's native package backend from os-release even when
    //     incidental dpkg-query is installed (Fedora/Arch development hosts), and checks Fedora's
    //     /usr/lib/sysimage/rpm/rpmdb.sqlite stamp before legacy /var/lib/rpm paths.
    {
        const auto replaceAll = [](std::string text, std::string_view from, std::string_view to) {
            std::size_t pos = 0;
            while ((pos = text.find(from, pos)) != std::string::npos) {
                text.replace(pos, from.size(), to);
                pos += to.size();
            }
            return text;
        };
        const auto fakeBin = dir.path / "probe-bin";
        std::filesystem::create_directories(fakeBin);
        const auto writeExec = [&](const std::string& name, const std::string& body) {
            const auto p = fakeBin / name;
            writeFile(p, body);
            REQUIRE_EQ(chmod(p.c_str(), 0755), 0);
        };
        writeExec("dpkg-query", "#!/bin/sh\nprintf 'dpkg-fake\\t1.0-1\\tii \\n'\n");
        writeExec("rpm", "#!/bin/sh\nprintf 'gcc\\t16.0.1-1.fc44\\n'\n");
        writeExec("dnf", "#!/bin/sh\nexit 0\n");
        writeExec("pacman", "#!/bin/sh\nprintf 'mesa 1:25.0-1\\n'\n");

        const auto fakeSysimageRpm = dir.path / "sysimage-rpmdb.sqlite";
        const auto fakeDpkgStatus = dir.path / "dpkg-status";
        const auto fakePacmanLocal = dir.path / "pacman-local";
        const auto fakeMissing = dir.path / "absent-path";
        writeFile(fakeSysimageRpm, "sqlite-rpmdb");
        writeFile(fakeDpkgStatus, "");
        std::filesystem::create_directories(fakePacmanLocal);

        const auto runProbeWithOsRelease = [&](const std::filesystem::path& osRelPath) {
            std::string script = capabilityProbeScript();
            script = replaceAll(script, "/etc/os-release", osRelPath.string());
            script = replaceAll(script, "/usr/lib/os-release", fakeMissing.string());
            script = replaceAll(script, "/var/lib/dpkg/status", fakeDpkgStatus.string());
            script = replaceAll(script, "/usr/lib/sysimage/rpm/rpmdb.sqlite", fakeSysimageRpm.string());
            script = replaceAll(script, "/var/lib/rpm/rpmdb.sqlite", fakeMissing.string());
            script = replaceAll(script, "/var/lib/rpm/Packages", fakeMissing.string());
            script = replaceAll(script, "/var/lib/pacman/local", fakePacmanLocal.string());
            const auto out = runLocal({"env", "LC_ALL=C", "PATH=" + fakeBin.string() + ":/usr/bin:/bin", "sh", "-c",
                                       script, "sds-cap-probe"});
            REQUIRE_EQ(out.status, 0);
            return parseRunnerCapabilitiesOutput(out.text);
        };

        const auto fedoraOs = dir.path / "os-fedora";
        writeFile(fedoraOs, "ID=fedora\nVERSION_ID=44\n");
        const auto fedoraCaps = runProbeWithOsRelease(fedoraOs);
        REQUIRE_EQ(fedoraCaps.packageBackend, "dnf");
        REQUIRE(!fedoraCaps.packageDbStamp.empty());
        REQUIRE_EQ(fedoraCaps.installedPackages.at("gcc"), "16.0.1-1.fc44");
        REQUIRE_EQ(fedoraCaps.installedPackages.count("dpkg-fake"), std::size_t{0});

        const auto archOs = dir.path / "os-arch";
        writeFile(archOs, "ID=arch\n");
        const auto archCaps = runProbeWithOsRelease(archOs);
        REQUIRE_EQ(archCaps.packageBackend, "pacman");
        REQUIRE(!archCaps.packageDbStamp.empty());
        REQUIRE_EQ(archCaps.installedPackages.at("mesa"), "1:25.0-1");
        REQUIRE_EQ(archCaps.installedPackages.count("dpkg-fake"), std::size_t{0});

        writeFile(fakeDpkgStatus, "Package: dpkg-fake\n");
        const auto ubuntuOs = dir.path / "os-ubuntu";
        writeFile(ubuntuOs, "ID=ubuntu\nVERSION_ID=\"24.04\"\n");
        const auto ubuntuCaps = runProbeWithOsRelease(ubuntuOs);
        REQUIRE_EQ(ubuntuCaps.packageBackend, "dpkg");
        REQUIRE(!ubuntuCaps.packageDbStamp.empty());
        REQUIRE_EQ(ubuntuCaps.installedPackages.at("dpkg-fake"), "1.0-1");

        // Without os-release and with an empty dpkg status file, dnf is still preferred over incidental dpkg-query.
        writeFile(fakeDpkgStatus, "");
        const auto fallbackCaps = runProbeWithOsRelease(fakeMissing);
        REQUIRE_EQ(fallbackCaps.packageBackend, "dnf");
        REQUIRE_EQ(fallbackCaps.installedPackages.at("gcc"), "16.0.1-1.fc44");

        // 2c. remoteServerUpdateProbeScript invokes dnf without the dnf5-rejected --color=never flag.
        const auto fakeDnf = fakeBin / "remote-dnf";
        writeExec("remote-dnf",
                  "#!/bin/sh\n"
                  "for arg in \"$@\"; do\n"
                  "    if [ \"$arg\" = \"--color=never\" ]; then exit 2; fi\n"
                  "done\n"
                  "printf 'Upgrades\\nbash.x86_64 5.3-1.fc44 updates\\n'\n"
                  "exit 100\n");
        std::string updateScript = remoteServerUpdateProbeScript();
        updateScript = replaceAll(updateScript, "/usr/bin/apt", fakeMissing.string());
        updateScript = replaceAll(updateScript, "/var/lib/dpkg/status", fakeDpkgStatus.string());
        updateScript = replaceAll(updateScript, "/usr/bin/dnf", fakeDnf.string());
        updateScript = replaceAll(updateScript, "/usr/bin/pacman", fakeMissing.string());
        const auto updateOut = runLocal({"sh", "-c", updateScript});
        REQUIRE_EQ(updateOut.status, 0);
        const auto parsed = parseServerUpdateProbeOutput("fedora-box", updateOut.text);
        REQUIRE(parsed.has_value());
        REQUIRE_EQ(parsed->backend, "dnf");
        REQUIRE_EQ(parsed->updates, std::size_t{1});
        REQUIRE_EQ(parsed->packages.at(0), "bash");

        // 2d. The apt ask leaves out upgrades deferred by phasing; an apt too old for the pattern lists them all.
        writeFile(fakeDpkgStatus, "Package: openssl\n");
        const auto probeApt = [&](const std::string& onPattern) {
            const auto fakeApt = fakeBin / "remote-apt";
            writeExec("remote-apt",
                      "#!/bin/sh\n"
                      "printf 'Listing...\\n'\n"
                      "for arg in \"$@\"; do\n"
                      "    if [ \"$arg\" = '?not(?phasing)' ]; then " + onPattern + "; fi\n"
                      "done\n"
                      "printf 'openssl/noble-updates 2.0 amd64 [upgradable from: 1.0]\\n'\n");
            auto script = replaceAll(remoteServerUpdateProbeScript(), "/usr/bin/apt", fakeApt.string());
            script = replaceAll(script, "/var/lib/dpkg/status", fakeDpkgStatus.string());
            const auto out = runLocal({"sh", "-c", script});
            REQUIRE_EQ(out.status, 0);
            const auto record = parseServerUpdateProbeOutput("mint-box", out.text);
            REQUIRE(record.has_value());
            REQUIRE_EQ(record->backend, "dpkg");
            return record->updates;
        };
        REQUIRE_EQ(probeApt("exit 0"), std::size_t{0});
        REQUIRE_EQ(probeApt("exit 100"), std::size_t{1});
        writeFile(fakeDpkgStatus, "");
    }

    // 3. Multi-chat isolation: two concurrent requests with different host-requirements.json never clobber
    //    each other's profile/need mappings or wipe installedPackages.
    {
        const auto t0 = Clock::time_point{std::chrono::seconds(9000)};
        Runner localRunner;
        localRunner.init("local", {(dir.path / "l").string()}, 100.0f);
        RunnerCapabilities localCaps;
        localCaps.probed = true;
        localCaps.architecture = "x86_64";
        localCaps.packageBackend = "dpkg";
        localCaps.osRelease = {{"ID", "ubuntu"}, {"VERSION_ID", "24.04"}};
        localCaps.installedPackages = {{"pkg-a", "1.0-1"}, {"pkg-b", "2.0-1"}};
        localRunner.setCapabilities(localCaps);

        Runner remoteRunner;
        remoteRunner.init("remote-1", {(dir.path / "r").string()}, 100.0f);
        RunnerCapabilities remoteCaps = localCaps;
        remoteCaps.installedPackages = {{"pkg-a", "1.0-1"}};
        remoteRunner.setCapabilities(remoteCaps);

        SampledRunners samplers;
        samplers.push_back(std::make_unique<RunnerSampler>(
            std::move(localRunner),
            ResourceSample{makeResources(4.0f, 4, 8'000 * mib, 8'000 * mib, 20'000 * mib, (dir.path / "l").string(), "ext4:l"),
                           t0 + std::chrono::hours(1), std::chrono::milliseconds(5), nullptr}));
        samplers.push_back(std::make_unique<RunnerSampler>(
            std::move(remoteRunner),
            ResourceSample{makeResources(4.0f, 4, 8'000 * mib, 8'000 * mib, 20'000 * mib, (dir.path / "r").string(), "ext4:r"),
                           t0 + std::chrono::hours(1), std::chrono::milliseconds(5), nullptr}));

        Scheduler scheduler;
        scheduler.init(dir.path / "hist", {}, std::move(samplers));

        const std::string reqJsonA = R"({
            "schema": 3,
            "profiles": [{
                "id": "ubuntu",
                "backend": "dpkg",
                "releases": [{"id": "ubuntu-24.04", "matches": [{"id": "ubuntu", "version_id": "24.04"}]}],
                "packages": {"need-x": {"name": "pkg-a"}}
            }]
        })";
        const std::string reqJsonB = R"({
            "schema": 3,
            "profiles": [{
                "id": "ubuntu",
                "backend": "dpkg",
                "releases": [{"id": "ubuntu-24.04", "matches": [{"id": "ubuntu", "version_id": "24.04"}]}],
                "packages": {"need-x": {"name": "pkg-b"}}
            }]
        })";

        const auto hashA = scheduler.applyHostRequirements(reqJsonA);
        const auto hashB = scheduler.applyHostRequirements(reqJsonB);
        REQUIRE(hashA != hashB);

        TestCase tcNeedX{{}, "tests-x", "tests", "true", ""};
        tcNeedX.hostNeeds = {"need-x"};
        REQUIRE_EQ(scheduler.runnerEligibilityBlocker("remote-1", tcNeedX, hashA), "");
        REQUIRE(!scheduler.runnerEligibilityBlocker("remote-1", tcNeedX, hashB).empty());
        REQUIRE_EQ(scheduler.runnerEligibilityBlocker("local", tcNeedX, hashB), "");
        const auto afterLocal = scheduler.capabilities("local");
        REQUIRE(afterLocal.has_value());
        REQUIRE_EQ(afterLocal->installedPackages.count("pkg-a"), std::size_t{1});
        REQUIRE_EQ(afterLocal->installedPackages.count("pkg-b"), std::size_t{1});
    }
}

void testConcurrencyStreamingEventsAndAdHoc()
{
    TempDir dir("concurrency");

    REQUIRE_EQ(remoteBareRepoPath("/srv/repos", ""), "/srv/repos/seeddesk.git");
    REQUIRE_EQ(remoteBareRepoPath("/srv/repos", "seeddesk"), "/srv/repos/assets/seeddesk.git");
    REQUIRE_EQ(remoteBareRepoPath("/srv/repos", "my-app"), "/srv/repos/assets/my-app.git");

    {
        AdHocRunOptions opts;
        opts.workdir = dir.path.string();
        opts.command = "true";
        opts.kind = "vm";
        opts.label = "fresh-install-develop";
        opts.timeLimitSeconds = 6 * 3600;
        const auto req = makeAdHocRequest(1, opts);
        REQUIRE_EQ(req.testCases.at("fresh-install-develop").timeLimitSeconds, std::int64_t{6 * 3600});
        opts.timeLimitSeconds = 24 * 3600 + 1;
        bool threw = false;
        try {
            static_cast<void>(makeAdHocRequest(2, opts));
        } catch (const std::runtime_error&) {
            threw = true;
        }
        REQUIRE(threw);
    }

    {
        auto& ssh = SshConnections::instance();
        const std::string dummyHost = "persistent-test-host.invalid";
        REQUIRE(ssh.isPersistentAllowedForTest(dummyHost));
        ssh.setPersistentAllowed(dummyHost, false);
        REQUIRE(!ssh.isPersistentAllowedForTest(dummyHost));
        ssh.setPersistentAllowed(dummyHost, true);
        REQUIRE(ssh.isPersistentAllowedForTest(dummyHost));
    }

    // 3. Streaming exportWorkspacePaths handles >512 KiB payloads and concurrent exports to the same destDir.
    {
        const auto wsA = dir.path / "ws-a";
        const auto wsB = dir.path / "ws-b";
        const auto dest = dir.path / "export-dest";
        const std::string bigA(600 * 1024, 'A');
        const std::string bigB(600 * 1024, 'B');
        writeFile(wsA / "target" / "a.bin", bigA);
        writeFile(wsB / "target" / "b.bin", bigB);
        std::thread tA([&] {
            const auto out = exportWorkspacePaths(Host("local"), wsA, {"target/a.bin"}, dest);
            REQUIRE_EQ(out.size(), std::size_t{1});
        });
        std::thread tB([&] {
            const auto out = exportWorkspacePaths(Host("local"), wsB, {"target/b.bin"}, dest);
            REQUIRE_EQ(out.size(), std::size_t{1});
        });
        tA.join();
        tB.join();
        REQUIRE_EQ(readFile(dest / "target" / "a.bin"), bigA);
        REQUIRE_EQ(readFile(dest / "target" / "b.bin"), bigB);
    }

    // 4. Incremental updateLiveEventsTelemetry retains early unfinished checks across large appends,
    //    handles partial trailing lines, and recovers cleanly on truncation.
    {
        const auto eventsFile = dir.path / "events.jsonl";
        RunLiveTelemetry live;
        {
            std::ofstream out(eventsFile, std::ios::binary);
            out << R"({"event":"start","key":"slow","kind":"tests","name":"long_running_test"})" << '\n';
            for (int i = 0; i < 400; ++i) {
                const std::string key = "fast-" + std::to_string(i);
                out << R"({"event":"start","key":")" << key << R"(","kind":"tests","name":")" << key << R"("})"
                    << '\n';
                out << R"({"event":"finish","key":")" << key << R"(","outcome":"passed"})" << '\n';
            }
            out << R"({"event":"start","key":"split","kind":"vm","name":"split_)";
        }
        auto snap1 = updateLiveEventsTelemetry(live, eventsFile);
        REQUIRE_EQ(snap1.unfinished.size(), std::size_t{1});
        REQUIRE_EQ(snap1.unfinished[0], "long_running_test");
        REQUIRE_EQ(snap1.kinds.size(), std::size_t{1});
        REQUIRE_EQ(snap1.kinds[0], "tests");

        {
            std::ofstream out(eventsFile, std::ios::binary | std::ios::app);
            out << R"(check"})" << '\n';
        }
        auto snap2 = updateLiveEventsTelemetry(live, eventsFile);
        REQUIRE_EQ(snap2.unfinished.size(), std::size_t{2});
        REQUIRE_EQ(snap2.unfinished[0], "long_running_test");
        REQUIRE_EQ(snap2.unfinished[1], "split_check");

        {
            std::ofstream out(eventsFile, std::ios::binary | std::ios::trunc);
            out << R"({"event":"start","key":"fresh","kind":"check","name":"after_trunc"})" << '\n';
        }
        auto snap3 = updateLiveEventsTelemetry(live, eventsFile);
        REQUIRE_EQ(snap3.unfinished.size(), std::size_t{1});
        REQUIRE_EQ(snap3.unfinished[0], "after_trunc");
    }

    // 5. Ad-hoc addTestCases skips loadHistory() scan and Scheduler::detachRunner returns sampler off-loop.
    {
        const auto histDir = dir.path / "hist";
        std::filesystem::create_directories(histDir);
        appendJobHistory(histDir, "local", "adhoc-job", TestRun{1, 2.0, 256 * mib, 128 * mib, 16 * mib, 5.0, 0});

        const auto t0 = Clock::time_point{std::chrono::seconds(9100)};
        Runner localRunner;
        localRunner.init("local", {(dir.path / "d").string()}, 100.0f);
        Runner remoteRunner;
        remoteRunner.init("remote-detach", {(dir.path / "dr").string()}, 100.0f);
        SampledRunners samplers;
        samplers.push_back(std::make_unique<RunnerSampler>(
            std::move(localRunner),
            ResourceSample{makeResources(4.0f, 4, 8'000 * mib, 8'000 * mib, 20'000 * mib, (dir.path / "d").string(), "ext4:d"),
                           t0 + std::chrono::hours(1), std::chrono::milliseconds(5), nullptr}));
        samplers.push_back(std::make_unique<RunnerSampler>(
            std::move(remoteRunner),
            ResourceSample{makeResources(4.0f, 4, 8'000 * mib, 8'000 * mib, 20'000 * mib, (dir.path / "dr").string(), "ext4:dr"),
                           t0 + std::chrono::hours(1), std::chrono::milliseconds(5), nullptr}));

        Scheduler scheduler;
        scheduler.init(histDir, {}, std::move(samplers));
        TestCases adHocCases;
        TestCase tc{{}, "adhoc-job", "check", "true", ""};
        tc.adHoc = true;
        adHocCases["adhoc-job"] = tc;
        scheduler.addTestCases(adHocCases);
        REQUIRE(scheduler.getTestCases().at("adhoc-job").pastRuns.empty());

        auto detached = scheduler.detachRunner("remote-detach");
        REQUIRE(detached != nullptr);
        REQUIRE(!scheduler.hasRunner("remote-detach"));
        REQUIRE(scheduler.detachRunner("remote-detach") == nullptr);
        detached.reset();
    }
}

void testHistoryStoreJobStatsAndHistoryRpc()
{
    SimulatedServiceFixture f("history-store", Clock::time_point{std::chrono::seconds(9200)});
    const auto histDir = f.config.historyPath;

    // Seed clean and dirty runs before Scheduler::init(); dirty outlier (9000 MiB RAM) must not
    // override clean peak estimates.
    appendJobHistory(histDir, "local", "tests-a",
                     TestRun{1700000001000, 2.0, 400 * mib, 200 * mib, 40 * mib, 10.0, 0, false});
    appendJobHistory(histDir, "remote-1", "tests-a",
                     TestRun{1700000002000, 4.0, 600 * mib, 300 * mib, 80 * mib, 20.0, 0, false});
    appendJobHistory(histDir, "local", "tests-a",
                     TestRun{1700000003000, 1.0, 9000 * mib, 500 * mib, 5000 * mib, 99.0, 1, true});
    // Dirty-only job falls back to dirty runs for estimates.
    appendJobHistory(histDir, "local", "tests-dirty-only",
                     TestRun{1700000004000, 1.5, 300 * mib, 150 * mib, 25 * mib, 8.0, 0, true});

    f.addRunner("local");
    f.start({}, false);
    const auto initialRev = f.scheduler.historyRevision();
    REQUIRE(initialRev > 0);

    // Delete history CSVs from disk to prove addTestCases + RPCs read solely from in-memory HistoryStore.
    std::filesystem::remove_all(histDir);
    f.scheduler.addTestCases({{"tests-a", TestCase{{}, "tests-a", "tests", "true", ""}}});
    REQUIRE_EQ(f.scheduler.getTestCases().at("tests-a").pastRuns.at("local").size(), std::size_t{2});
    REQUIRE_EQ(f.scheduler.getTestCases().at("tests-a").pastRuns.at("remote-1").size(), std::size_t{1});

    const auto stats = f.service->commandForTest({{"command", "job-stats"}});
    REQUIRE(stats.value("done", false));
    REQUIRE(!stats.value("unchanged", true));
    REQUIRE_EQ(stats.at("history_revision").get<std::uint64_t>(), initialRev);
    const auto& entryA = stats.at("jobs").at("tests-a");
    REQUIRE_EQ(entryA.at("overall").at("runs").get<std::uint64_t>(), std::uint64_t{2});
    REQUIRE_EQ(entryA.at("by_runner").at("local").at("runs").get<std::uint64_t>(), std::uint64_t{1});
    REQUIRE_EQ(entryA.at("by_runner").at("remote-1").at("runs").get<std::uint64_t>(), std::uint64_t{1});
    REQUIRE_EQ(entryA.at("estimate_ram_peak_bytes").get<std::int64_t>(), 600 * mib);
    REQUIRE_EQ(entryA.at("estimate_disk_peak_bytes").get<std::int64_t>(), 80 * mib);
    const auto& entryDirty = stats.at("jobs").at("tests-dirty-only");
    REQUIRE_EQ(entryDirty.at("estimate_ram_peak_bytes").get<std::int64_t>(), 300 * mib);
    REQUIRE_EQ(entryDirty.at("estimate_disk_peak_bytes").get<std::int64_t>(), 25 * mib);

    const auto unchanged = f.service->commandForTest({{"command", "job-stats"}, {"since_history_revision", initialRev}});
    REQUIRE(unchanged.value("done", false));
    REQUIRE(unchanged.value("unchanged", false));
    REQUIRE_EQ(unchanged.at("history_revision").get<std::uint64_t>(), initialRev);
    REQUIRE(!unchanged.contains("jobs"));

    const auto hist = f.service->commandForTest({{"command", "history"}, {"job", "tests-a"}});
    REQUIRE(hist.value("done", false));
    REQUIRE_EQ(hist.at("job").get<std::string>(), "tests-a");
    REQUIRE_EQ(hist.at("rows").size(), std::size_t{3});
    REQUIRE_EQ(hist.at("rows")[0].at("runner").get<std::string>(), "local");
    REQUIRE_EQ(hist.at("rows")[1].at("runner").get<std::string>(), "remote-1");
    REQUIRE_EQ(hist.at("rows")[2].at("dirty").get<bool>(), true);

    f.scheduler.recordRun("tests-a", "local",
                          TestRun{1700000005000, 3.0, 700 * mib, 350 * mib, 90 * mib, 14.0, 0, false});
    const auto bumpedRev = f.scheduler.historyRevision();
    REQUIRE(bumpedRev > initialRev);
    const auto stats2 = f.service->commandForTest({{"command", "job-stats"}, {"since_history_revision", initialRev}});
    REQUIRE(!stats2.value("unchanged", true));
    REQUIRE_EQ(stats2.at("history_revision").get<std::uint64_t>(), bumpedRev);
    REQUIRE_EQ(stats2.at("jobs").at("tests-a").at("overall").at("runs").get<std::uint64_t>(), std::uint64_t{3});
    REQUIRE_EQ(stats2.at("jobs").at("tests-a").at("estimate_ram_peak_bytes").get<std::int64_t>(), 700 * mib);
    const auto hist2 = f.service->commandForTest({{"command", "history"}, {"job", "tests-a"}});
    REQUIRE_EQ(hist2.at("rows").size(), std::size_t{4});
}

void testSubscribePushStreamAndCleanShutdown()
{
    std::mutex runMu;
    std::vector<std::string> startedRuns;
    SimulatedServiceFixture f("subscribe", Clock::now());
    const auto wsDir = f.addRunner("local", RunnerOpts{}.cpu(8.0f, 8, 80.0f).slice(8.0));
    f.start({}, false);
    f.installSimulatedHooks(
        [wsDir](const Request&, const std::string& runner, const LocalExecutionDisk&) {
            return Workspace::makeSimulatedForTest(runner, wsDir);
        },
        [&](const Request&, const Decision& dec, const TestCase&) {
            std::lock_guard<std::mutex> lock(runMu);
            startedRuns.push_back(dec.run.id);
        });

    const auto& sockPath = f.config.socketPath;
    const FileDescriptor listening = bindUnixListener(sockPath);
    const SocketAddress address(sockPath);

    Connections connections;
    std::thread loop([&] { f.service->run(); });
    {
        Acceptor acceptor(listening.get(), *f.service, connections);

        auto connectSock = [&]() -> int {
            const int fd = socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0);
            REQUIRE(fd >= 0);
            REQUIRE_EQ(connect(fd, address.get(), address.size()), 0);
            return fd;
        };

        // Open two live subscribe streams; sub1 disconnects early to verify peer-close cleanup.
        FileDescriptor sub2(connectSock());
        std::string buf2;
        std::uint64_t initialRev = 0;
        {
            FileDescriptor sub1(connectSock());
            REQUIRE(sendLine(sub1.get(), {{"command", "subscribe"}}));
            REQUIRE(sendLine(sub2.get(), {{"command", "subscribe"}}));

            std::string buf1;
            const auto initLine1 = receiveLine(sub1.get(), buf1);
            const auto initLine2 = receiveLine(sub2.get(), buf2);
            REQUIRE(initLine1.has_value());
            REQUIRE(initLine2.has_value());
            const auto init1 = nlohmann::json::parse(*initLine1);
            const auto init2 = nlohmann::json::parse(*initLine2);
            initialRev = init2.at("revision").get<std::uint64_t>();
            REQUIRE(initialRev >= 1);
            REQUIRE(init1.contains("history_revision"));
            const auto& features = init1.at("features");
            REQUIRE(std::find(features.begin(), features.end(), "job_stats") != features.end());
            REQUIRE(std::find(features.begin(), features.end(), "history") != features.end());
            REQUIRE(std::find(features.begin(), features.end(), "subscribe") != features.end());
            REQUIRE(std::find(features.begin(), features.end(), "wait_reasons") != features.end());
            REQUIRE(std::find(features.begin(), features.end(), "attempt_status") != features.end());
        }

        REQUIRE(!rpcUnixSocket(sockPath, {{"command", "run"},
                                          {"workdir", f.root.string()},
                                          {"exec", "true"},
                                          {"kind", "check"},
                                          {"label", "sub-ping"},
                                          {"request_kind", "diagnostic"}})
                     .contains("error"));

        nlohmann::json pushed;
        bool sawActive = false;
        for (int tries = 0; tries < 10; ++tries) {
            const auto nextLine = receiveLine(sub2.get(), buf2);
            REQUIRE(nextLine.has_value());
            pushed = nlohmann::json::parse(*nextLine);
            if (pushed.at("revision").get<std::uint64_t>() > initialRev && !pushed.at("active").empty()) {
                sawActive = true;
                break;
            }
        }
        REQUIRE(sawActive);
        REQUIRE_EQ(pushed.at("active")[0].at("request_kind").get<std::string>(), "diagnostic");

        // Complete the started run, then drain while sub2 stays connected to prove clean non-deadlocking shutdown.
        {
            const auto deadline = Clock::now() + std::chrono::seconds(5);
            std::string runId;
            while (Clock::now() < deadline) {
                {
                    std::lock_guard<std::mutex> lock(runMu);
                    if (!startedRuns.empty()) {
                        runId = startedRuns.front();
                        break;
                    }
                }
                std::this_thread::sleep_for(std::chrono::milliseconds(10));
            }
            REQUIRE(!runId.empty());
            f.completeOk(runId, 0.1);
            f.wakeup->changed.notify_one();
        }
        REQUIRE(rpcUnixSocket(sockPath, {{"command", "drain"}}).value("done", false));
        shutdown(listening.get(), SHUT_RDWR);
        // Intentionally leave sub2 open until after loop.join() & connections.closeAll().
        loop.join();
        connections.closeAll();
    }
}

// The attempt one gate holds: what it reports itself joined with what its followed request shows.
void testGateAttemptProgressComesFromItsRequests()
{
    TempDir dir("gate-attempt-progress");
    SimulatedServiceFixture f(dir.path, "state", Clock::now(), 1);
    f.addRunner("local");
    f.addJob("build-a", "build");
    f.addJob("tests-a", "tests");
    f.addJob("tests-b", "tests");
    f.start();
    f.recordRun("build-a", "local", 1.0, 5.0, 200 * mib, 100 * mib, 10 * mib);
    f.recordRun("tests-a", "local", 1.0, 5.0, 200 * mib, 100 * mib, 10 * mib);
    f.recordRun("tests-b", "local", 1.0, 5.0, 200 * mib, 100 * mib, 10 * mib);
    const std::string chatHex = "0123456789abcdef0123456789abcdef";

    const auto attemptOf = [&](const std::string& attemptId) {
        const auto overall = f.service->commandForTest({{"command", "status"}});
        for (const auto& entry : overall.at("attempts")) {
            if (entry.at("attempt_id").get<std::string>() == attemptId) {
                return entry;
            }
        }
        return nlohmann::json();
    };
    const auto event = [&](AttemptEvent::Kind kind, std::uint64_t holder, const nlohmann::json& message) {
        AttemptEvent ev;
        ev.kind = kind;
        ev.holder = holder;
        if (kind == AttemptEvent::Kind::Open) {
            REQUIRE(!parseAttemptOpening(message, ev.identity, ev.report).has_value());
        } else {
            ev.identity.attemptId = message.at("attempt_id").get<std::string>();
            if (kind == AttemptEvent::Kind::Report) {
                REQUIRE(!parseAttemptReport(message, ev.report).has_value());
            }
        }
        return f.service->attemptEventForTest(std::move(ev));
    };

    // 1. Opened while planning: its own phase, and no count while it follows no request.
    const auto opened = event(AttemptEvent::Kind::Open, 1,
                              {{"attempt_id", "gate-1"}, {"request_kind", "authoritative_gate"},
                               {"chat_id", chatHex}, {"worktree", dir.path.string()},
                               {"started_unix_ms", 1000}, {"phase", "planning"}, {"proven_earlier", 4}});
    REQUIRE_EQ(opened.at("started_unix_ms").get<std::int64_t>(), std::int64_t{1000});
    auto attempt = attemptOf("gate-1");
    REQUIRE(!attempt.is_null());
    REQUIRE_EQ(attempt.at("link").get<std::string>(), "live");
    REQUIRE_EQ(attempt.at("phase").get<std::string>(), "planning");
    REQUIRE_EQ(attempt.at("chat_id").get<std::string>(), chatHex);
    REQUIRE_EQ(attempt.at("request_kind").get<std::string>(), "authoritative_gate");
    REQUIRE_EQ(attempt.at("started_unix_ms").get<std::int64_t>(), std::int64_t{1000});
    REQUIRE(!attempt.contains("jobs"));
    REQUIRE(!attempt.contains("request_id"));
    REQUIRE(!attempt.at("queued").get<bool>());

    // 2. Its request is followed: the request's own counts, phase and finish estimate, with the earlier proofs.
    QueueItem qBuild{"build-a", makeKey(301), false, false, {}};
    QueueItem qTestA{"tests-a", makeKey(302), false, false, {{makeKey(301), DependencyRequirement::Success}}};
    QueueItem qTestB{"tests-b", makeKey(303), false, false, {{makeKey(301), DependencyRequirement::Success}}};
    auto request = makePreparedRequest(dir.path, f.cases, {qBuild, qTestA, qTestB});
    request->base = std::string(40, '1');
    request->attemptId = "gate-1";
    request->requestKind = "authoritative_gate";
    request->chatId = chatHex;
    REQUIRE_EQ(f.service->submitPreparedForTest(request, {{"replaceable", false}}).at("state").get<std::string>(),
               "waiting");
    event(AttemptEvent::Kind::Report, 1,
          {{"attempt_id", "gate-1"}, {"phase", "running"}, {"request_id", request->id}, {"proven_earlier", 4}});
    f.service->stepForTest();
    REQUIRE_EQ(f.started.size(), std::size_t{1});
    attempt = attemptOf("gate-1");
    REQUIRE_EQ(attempt.at("request_id").get<std::uint64_t>(), request->id);
    REQUIRE(!attempt.at("queued").get<bool>());
    REQUIRE_EQ(attempt.at("phase").get<std::string>(), "running");
    REQUIRE_EQ(attempt.at("jobs").at("running").get<std::uint64_t>(), std::uint64_t{1});
    REQUIRE_EQ(attempt.at("jobs").at("pending").get<std::uint64_t>(), std::uint64_t{2});
    REQUIRE_EQ(attempt.at("jobs").at("proven").get<std::uint64_t>(), std::uint64_t{4});
    REQUIRE(attempt.contains("eta_unix_ms"));

    // 3. Its request ends: the counts stand as the request left them, and the holder's judgement moves a pass to
    //    the failures.
    std::set<std::string> completed;
    for (int round = 0; round < 8 && completed.size() < 3; ++round) {
        for (const auto& decision : f.started) {
            if (completed.insert(decision.run.id).second) {
                f.completeOk(decision.run.id);
            }
        }
        f.service->stepForTest();
    }
    REQUIRE_EQ(completed.size(), std::size_t{3});
    attempt = attemptOf("gate-1");
    REQUIRE_EQ(attempt.at("jobs").at("passed").get<std::uint64_t>(), std::uint64_t{3});
    REQUIRE_EQ(attempt.at("jobs").at("running").get<std::uint64_t>(), std::uint64_t{0});
    event(AttemptEvent::Kind::Report, 1,
          {{"attempt_id", "gate-1"}, {"phase", "hand_over"}, {"request_id", request->id},
           {"proven_earlier", 4}, {"judged_failed", 1}});
    attempt = attemptOf("gate-1");
    REQUIRE_EQ(attempt.at("phase").get<std::string>(), "hand_over");
    REQUIRE_EQ(attempt.at("jobs").at("passed").get<std::uint64_t>(), std::uint64_t{2});
    REQUIRE_EQ(attempt.at("jobs").at("failed").get<std::uint64_t>(), std::uint64_t{1});
    REQUIRE_EQ(attempt.at("jobs").at("proven").get<std::uint64_t>(), std::uint64_t{4});

    // A request of another attempt is never shown as this one's, even when the report names it.
    auto stranger = makePreparedRequest(dir.path, f.cases, {QueueItem{"tests-a", makeKey(399), false, false, {}}});
    stranger->attemptId = "gate-other";
    f.service->submitPreparedForTest(stranger, {{"replaceable", false}});
    event(AttemptEvent::Kind::Report, 1,
          {{"attempt_id", "gate-1"}, {"phase", "hand_over"}, {"request_id", stranger->id}, {"proven_earlier", 4}});
    REQUIRE(!attemptOf("gate-1").contains("request_id"));
    for (int round = 0; round < 4; ++round) {
        f.service->stepForTest();
        for (const auto& decision : f.started) {
            if (completed.insert(decision.run.id).second) {
                f.completeOk(decision.run.id);
            }
        }
    }
    f.service->stepForTest();

    // 4. Opened again (the holder re-executed itself): the first start stands and the earlier holder is ignored.
    event(AttemptEvent::Kind::Open, 2,
          {{"attempt_id", "gate-1"}, {"chat_id", chatHex}, {"started_unix_ms", 5000}, {"phase", "planning"}});
    REQUIRE_EQ(event(AttemptEvent::Kind::Report, 1, {{"attempt_id", "gate-1"}, {"phase", "hand_over"}})
                   .value("ignored", false),
               true);
    attempt = attemptOf("gate-1");
    REQUIRE_EQ(attempt.at("started_unix_ms").get<std::int64_t>(), std::int64_t{1000});
    REQUIRE_EQ(attempt.at("phase").get<std::string>(), "planning");
    event(AttemptEvent::Kind::Release, 1, {{"attempt_id", "gate-1"}});
    REQUIRE_EQ(attemptOf("gate-1").at("link").get<std::string>(), "live");

    // 5. Its holder's connection closes without an outcome: nobody holds it any more.
    event(AttemptEvent::Kind::Release, 2, {{"attempt_id", "gate-1"}});
    REQUIRE_EQ(attemptOf("gate-1").at("link").get<std::string>(), "detached");

    // 6. Ended: `attempt-status` keeps answering, with how it ended.
    event(AttemptEvent::Kind::Open, 3,
          {{"attempt_id", "gate-1"}, {"chat_id", chatHex}, {"request_id", request->id}, {"outcome", "passed"}});
    const auto ended = f.service->commandForTest({{"command", "attempt-status"}, {"attempt_id", "gate-1"}});
    REQUIRE_EQ(ended.at("attempt").at("link").get<std::string>(), "ended");
    REQUIRE_EQ(ended.at("attempt").at("outcome").get<std::string>(), "passed");
    REQUIRE_EQ(ended.at("attempt").at("phase").get<std::string>(), "finished");
    REQUIRE_EQ(ended.at("attempt").at("jobs").at("passed").get<std::uint64_t>(), std::uint64_t{3});
    REQUIRE(!ended.at("attempt").contains("eta_unix_ms"));
    // A gate that ended without following any request counts what it planned: nothing to run beside its earlier
    // proofs, or the jobs it never submitted.
    event(AttemptEvent::Kind::Open, 5,
          {{"attempt_id", "gate-empty"}, {"phase", "finished"}, {"proven_earlier", 6}, {"outcome", "passed"}});
    const auto empty = f.service->commandForTest({{"command", "attempt-status"}, {"attempt_id", "gate-empty"}});
    REQUIRE_EQ(empty.at("attempt").at("jobs").at("proven").get<std::uint64_t>(), std::uint64_t{6});
    REQUIRE_EQ(empty.at("attempt").at("jobs").at("pending").get<std::uint64_t>(), std::uint64_t{0});
    event(AttemptEvent::Kind::Open, 6,
          {{"attempt_id", "gate-early"}, {"phase", "finished"}, {"not_submitted", 3}, {"outcome", "failed"}});
    const auto early = f.service->commandForTest({{"command", "attempt-status"}, {"attempt_id", "gate-early"}});
    REQUIRE_EQ(early.at("attempt").at("jobs").at("pending").get<std::uint64_t>(), std::uint64_t{3});
    const auto unknown = f.service->commandForTest({{"command", "attempt-status"}, {"attempt_id", "no-such"}});
    REQUIRE(unknown.contains("error"));
    REQUIRE(unknown.value("unknown", false));

    // 7. Taking newer code: the forecast stands for the counts, with the holder's own estimate.
    event(AttemptEvent::Kind::Open, 4,
          {{"attempt_id", "gate-2"}, {"phase", "updating_canonical"},
           {"forecast", {{"pending", 5}, {"proven", 2}}}, {"eta_unix_ms", 4102444800000}});
    attempt = attemptOf("gate-2");
    REQUIRE(attempt.at("updating").get<bool>());
    REQUIRE_EQ(attempt.at("phase").get<std::string>(), "updating_canonical");
    REQUIRE_EQ(attempt.at("jobs").at("pending").get<std::uint64_t>(), std::uint64_t{5});
    REQUIRE_EQ(attempt.at("jobs").at("proven").get<std::uint64_t>(), std::uint64_t{2});

    // 8. A request whose attempt nobody opened (a focused diagnostic) stands for an attempt of its own.
    auto diagnostic = makePreparedRequest(dir.path, f.cases, {QueueItem{"tests-b", makeKey(398), false, false, {}}});
    diagnostic->attemptId = "diag-1";
    diagnostic->requestKind = "diagnostic";
    diagnostic->chatId = chatHex;
    f.service->submitPreparedForTest(diagnostic, {{"replaceable", false}});
    attempt = attemptOf("diag-1");
    REQUIRE(!attempt.is_null());
    REQUIRE_EQ(attempt.at("link").get<std::string>(), "live");
    REQUIRE_EQ(attempt.at("request_kind").get<std::string>(), "diagnostic");
    REQUIRE_EQ(attempt.at("request_id").get<std::uint64_t>(), diagnostic->id);
    REQUIRE_EQ(attempt.at("jobs").at("pending").get<std::uint64_t>() +
                   attempt.at("jobs").at("running").get<std::uint64_t>(),
               std::uint64_t{1});
    for (int round = 0; round < 4; ++round) {
        f.service->stepForTest();
        for (const auto& decision : f.started) {
            if (completed.insert(decision.run.id).second) {
                f.completeOk(decision.run.id);
            }
        }
    }
    f.service->stepForTest();
    REQUIRE(attemptOf("diag-1").is_null());
    const auto diagnosed = f.service->commandForTest({{"command", "attempt-status"}, {"attempt_id", "diag-1"}});
    REQUIRE_EQ(diagnosed.at("attempt").at("link").get<std::string>(), "ended");
    REQUIRE_EQ(diagnosed.at("attempt").at("outcome").get<std::string>(), "passed");
    REQUIRE_EQ(diagnosed.at("attempt").at("jobs").at("passed").get<std::uint64_t>(), std::uint64_t{1});

    // 9. Only so many attempts nobody holds are remembered; the oldest go first.
    for (int index = 0; index < 260; ++index) {
        event(AttemptEvent::Kind::Open, 100 + static_cast<std::uint64_t>(index),
              {{"attempt_id", "old-" + std::to_string(index)}, {"outcome", "passed"}});
    }
    // The forgotten attempt's request, still known, stands for it now: an attempt of its own, begun when it was
    // submitted.
    const auto forgotten = f.service->commandForTest({{"command", "attempt-status"}, {"attempt_id", "gate-1"}});
    REQUIRE_EQ(forgotten.at("attempt").at("request_id").get<std::uint64_t>(), request->id);
    REQUIRE(forgotten.at("attempt").at("started_unix_ms").get<std::int64_t>() != std::int64_t{1000});
    REQUIRE(f.service->commandForTest({{"command", "attempt-status"}, {"attempt_id", "old-0"}}).contains("error"));
    REQUIRE(!f.service->commandForTest({{"command", "attempt-status"}, {"attempt_id", "old-259"}})
                 .contains("error"));
    REQUIRE(!f.service->commandForTest({{"command", "attempt-status"}, {"attempt_id", "gate-2"}})
                 .contains("error"));
}

void testStopJobsCancellationDoesNotInflateAttemptFailures()
{
    TempDir dir("stop-cancel-attempt");
    SimulatedServiceFixture f(dir.path, "stop-cancel", Clock::time_point{std::chrono::seconds(4000)});
    f.addRunner("local");
    f.addJob("job-stop-1", "tests");
    f.addJob("job-stop-2", "tests");
    f.addJob("job-keep", "tests");
    f.addJob("job-real-fail", "tests");
    f.addJob("job-stop-after-check-fail", "tests");
    f.start();
    for (const auto* id : {"job-stop-1", "job-stop-2", "job-keep", "job-real-fail", "job-stop-after-check-fail"}) {
        f.recordRun(id, "local", 1.0, 5.0, 200 * mib, 100 * mib, 10 * mib);
    }

    const std::string chatHex = "0123456789abcdef0123456789abcdef";
    const auto attemptOf = [&](const std::string& attemptId) {
        const auto overall = f.service->commandForTest({{"command", "status"}});
        for (const auto& entry : overall.at("attempts")) {
            if (entry.at("attempt_id").get<std::string>() == attemptId) {
                return entry;
            }
        }
        return nlohmann::json();
    };
    const auto openAttempt = [&](std::uint64_t holder, const std::string& attemptId, std::uint64_t reqId) {
        AttemptEvent ev;
        ev.kind = AttemptEvent::Kind::Open;
        ev.holder = holder;
        const nlohmann::json msg{{"attempt_id", attemptId},
                                 {"request_kind", "authoritative_gate"},
                                 {"chat_id", chatHex},
                                 {"worktree", dir.path.string()},
                                 {"started_unix_ms", 1000},
                                 {"phase", "running"},
                                 {"request_id", reqId}};
        REQUIRE(!parseAttemptOpening(msg, ev.identity, ev.report).has_value());
        f.service->attemptEventForTest(std::move(ev));
    };

    // Part 1: stop-jobs(..., stop_admission=true, kill_running=true) stops affected running jobs
    // while keeping unaffected jobs draining. Cancellation-stopped jobs with zero failed checks must
    // not inflate attempt.jobs.failed, must carry stopped_on_cancellation=true in requestStatus, and
    // must still leave the request finalState non-passed.
    {
        auto req = makePreparedRequest(dir.path, f.cases,
                                       {QueueItem{"job-stop-1", makeKey(701), false, false, {}},
                                        QueueItem{"job-stop-2", makeKey(702), false, false, {}},
                                        QueueItem{"job-keep", makeKey(703), false, false, {}}});
        req->base = std::string(40, '1');
        req->attemptId = "gate-stop-only";
        req->requestKind = "authoritative_gate";
        req->chatId = chatHex;
        const auto sub = f.service->submitPreparedForTest(req, {{"replaceable", false}});
        openAttempt(1, "gate-stop-only", req->id);
        f.service->stepForTest();
        REQUIRE_EQ(f.started.size(), std::size_t{3});
        std::map<std::string, std::string> runByJob;
        for (const auto& d : f.started) {
            runByJob[d.effectiveId()] = d.run.id;
        }

        const auto stopRep = f.service->commandForTest({{"command", "stop-jobs"},
                                                        {"id", sub.at("id")},
                                                        {"jobs", nlohmann::json::array({"job-stop-1", "job-stop-2"})},
                                                        {"stop_admission", true},
                                                        {"kill_running", true}});
        REQUIRE(!stopRep.contains("error"));

        f.completeFail(runByJob["job-stop-1"], 1, "Unit stopped on cancellation", 0.3);
        f.completeFail(runByJob["job-stop-2"], 1, "Unit stopped on cancellation", 0.3);
        f.service->stepForTest();

        // While job-keep drains, attempt progress reports 0 failed jobs (stopped jobs stay pending).
        const auto liveAttempt = attemptOf("gate-stop-only");
        REQUIRE(!liveAttempt.is_null());
        REQUIRE_EQ(liveAttempt.at("jobs").at("failed").get<std::uint64_t>(), std::uint64_t{0});
        REQUIRE_EQ(liveAttempt.at("jobs").at("running").get<std::uint64_t>(), std::uint64_t{1});
        REQUIRE_EQ(liveAttempt.at("jobs").at("pending").get<std::uint64_t>(), std::uint64_t{2});

        const auto liveReq = f.service->commandForTest({{"command", "status"}, {"id", req->id}});
        std::map<std::string, nlohmann::json> entries;
        for (const auto& je : liveReq.at("jobs")) {
            entries[je.at("id").get<std::string>()] = je;
        }
        REQUIRE_EQ(entries["job-stop-1"].at("state").get<std::string>(), "failed");
        REQUIRE_EQ(entries["job-stop-1"].value("stopped_on_cancellation", false), true);
        REQUIRE_EQ(entries["job-stop-2"].value("stopped_on_cancellation", false), true);

        // Once the draining keeping job passes, the request must still end failed (never passed),
        // while attempt-status keeps jobs.failed == 0.
        f.completeOk(runByJob["job-keep"], 1.0);
        f.service->stepForTest();
        const auto finalReq = f.service->commandForTest({{"command", "status"}, {"id", req->id}});
        REQUIRE_EQ(finalReq.at("state").get<std::string>(), "failed");
        const auto endedAttempt =
            f.service->commandForTest({{"command", "attempt-status"}, {"attempt_id", "gate-stop-only"}});
        REQUIRE_EQ(endedAttempt.at("attempt").at("jobs").at("failed").get<std::uint64_t>(), std::uint64_t{0});
        REQUIRE_EQ(endedAttempt.at("attempt").at("jobs").at("passed").get<std::uint64_t>(), std::uint64_t{1});
        REQUIRE_EQ(endedAttempt.at("attempt").at("jobs").at("pending").get<std::uint64_t>(), std::uint64_t{2});
    }

    // Part 2: Mixed request with a clean cancellation stop, a real failure in a draining job, and
    // a stopped job that already recorded failed checks: only the two real failures count in
    // attempt.jobs.failed and lack stopped_on_cancellation.
    {
        const std::size_t startedBefore = f.started.size();
        auto req = makePreparedRequest(
            dir.path, f.cases,
            {QueueItem{"job-stop-1", makeKey(711), false, false, {}},
             QueueItem{"job-real-fail", makeKey(712), false, false, {}},
             QueueItem{"job-stop-after-check-fail", makeKey(713), false, false, {}}});
        req->base = std::string(40, '2');
        req->attemptId = "gate-stop-mixed";
        req->requestKind = "authoritative_gate";
        req->chatId = chatHex;
        const auto sub = f.service->submitPreparedForTest(req, {{"replaceable", false}});
        openAttempt(2, "gate-stop-mixed", req->id);
        f.service->stepForTest();
        REQUIRE_EQ(f.started.size() - startedBefore, std::size_t{3});
        std::map<std::string, std::string> runByJob;
        for (std::size_t i = startedBefore; i < f.started.size(); ++i) {
            runByJob[f.started[i].effectiveId()] = f.started[i].run.id;
        }

        const auto stopRep = f.service->commandForTest(
            {{"command", "stop-jobs"},
             {"id", sub.at("id")},
             {"jobs", nlohmann::json::array({"job-stop-1", "job-stop-after-check-fail"})},
             {"stop_admission", true},
             {"kill_running", true}});
        REQUIRE(!stopRep.contains("error"));

        // 1. Clean cancellation stop (0 failed checks) -> not counted in attempt.jobs.failed.
        f.completeFail(runByJob["job-stop-1"], 1, "Unit stopped on cancellation", 0.2);
        f.service->stepForTest();
        REQUIRE_EQ(attemptOf("gate-stop-mixed").at("jobs").at("failed").get<std::uint64_t>(), std::uint64_t{0});

        // 2. Real failure in draining job -> counts as 1 failed job.
        f.completeFail(runByJob["job-real-fail"], 1, {}, 0.5);
        f.service->stepForTest();
        REQUIRE_EQ(attemptOf("gate-stop-mixed").at("jobs").at("failed").get<std::uint64_t>(), std::uint64_t{1});

        // 3. Stopped job that already had failedChecks > 0 -> still counts as a real failure.
        auto stoppedWithChecks = makeRunResult(runByJob["job-stop-after-check-fail"], 1, 0.4);
        stoppedWithChecks.error = "Unit stopped on cancellation";
        stoppedWithChecks.failedChecks = 2;
        f.service->completeRunForTest(stoppedWithChecks);
        f.service->stepForTest();

        const auto finalReq = f.service->commandForTest({{"command", "status"}, {"id", req->id}});
        REQUIRE_EQ(finalReq.at("state").get<std::string>(), "failed");
        std::map<std::string, nlohmann::json> entries;
        for (const auto& je : finalReq.at("jobs")) {
            entries[je.at("id").get<std::string>()] = je;
        }
        REQUIRE_EQ(entries["job-stop-1"].value("stopped_on_cancellation", false), true);
        REQUIRE(!entries["job-real-fail"].contains("stopped_on_cancellation"));
        REQUIRE(!entries["job-stop-after-check-fail"].contains("stopped_on_cancellation"));

        const auto endedAttempt =
            f.service->commandForTest({{"command", "attempt-status"}, {"attempt_id", "gate-stop-mixed"}});
        REQUIRE_EQ(endedAttempt.at("attempt").at("jobs").at("failed").get<std::uint64_t>(), std::uint64_t{2});
        REQUIRE_EQ(endedAttempt.at("attempt").at("jobs").at("pending").get<std::uint64_t>(), std::uint64_t{1});
    }
}

void testAttemptReportsAreValidated()
{
    AttemptReport report;
    REQUIRE(!parseAttemptReport({{"phase", "lint_prepass"}, {"request_id", 7}, {"repetitions", 5}}, report));
    REQUIRE_EQ(report.phase, "lint_prepass");
    REQUIRE_EQ(*report.requestId, std::uint64_t{7});
    REQUIRE_EQ(*report.repetitions, std::uint32_t{5});
    REQUIRE(parseAttemptReport({{"phase", "Not An Identifier"}}, report).has_value());
    REQUIRE(parseAttemptReport({{"proven_earlier", -1}}, report).has_value());
    REQUIRE(parseAttemptReport({{"judged_failed", 2000000}}, report).has_value());
    REQUIRE(parseAttemptReport({{"request_id", 0}}, report).has_value());
    REQUIRE(parseAttemptReport({{"repetitions", 0}}, report).has_value());
    REQUIRE(parseAttemptReport({{"forecast", 3}}, report).has_value());
    REQUIRE(parseAttemptReport({{"eta_unix_ms", "soon"}}, report).has_value());
    REQUIRE(parseAttemptReport(nlohmann::json::array(), report).has_value());
    AttemptIdentity identity;
    REQUIRE(parseAttemptOpening({{"phase", "planning"}}, identity, report).has_value());
    REQUIRE(parseAttemptOpening({{"attempt_id", "bad\nid"}}, identity, report).has_value());
    REQUIRE(parseAttemptOpening({{"attempt_id", "a"}, {"chat_id", "short"}}, identity, report).has_value());
    REQUIRE(!parseAttemptOpening({{"attempt_id", "a"}, {"started_unix_ms", 42}}, identity, report).has_value());
    REQUIRE_EQ(identity.startedUnixMs, std::int64_t{42});
    // A checkout's path may name it in any language, but holds no control character.
    REQUIRE(!parseAttemptOpening({{"attempt_id", "a"}, {"worktree", "/home/j\xc3\xb6rg/SeedDesk"}}, identity, report)
                 .has_value());
    REQUIRE_EQ(identity.worktree, "/home/j\xc3\xb6rg/SeedDesk");
    REQUIRE(parseAttemptOpening({{"attempt_id", "a"}, {"worktree", "/home/a\nb"}}, identity, report).has_value());

    // A waiting request has planned nothing: all of its jobs are pending, whatever they show.
    Attempt attempt;
    attempt.identity.attemptId = "a";
    AttemptRequestView waiting;
    waiting.id = 9;
    waiting.waiting = true;
    waiting.counts.pending = 2;
    waiting.counts.proven = 1;
    const auto shown = attemptToJson(attempt, waiting);
    REQUIRE(shown.at("queued").get<bool>());
    REQUIRE_EQ(shown.at("jobs").at("pending").get<std::uint64_t>(), std::uint64_t{2});
    REQUIRE_EQ(shown.at("jobs").at("proven").get<std::uint64_t>(), std::uint64_t{1});
}

// The `attempt` connection is the attempt's lease: its reports reach every subscriber, and its closing releases it.
void testAttemptConnectionHoldsAndReleasesItsAttempt()
{
    SimulatedServiceFixture f("attempt-connection", Clock::now());
    f.addRunner("local", RunnerOpts{}.cpu(8.0f, 8, 80.0f).slice(8.0));
    f.start({}, false);
    const auto& sockPath = f.config.socketPath;
    const FileDescriptor listening = bindUnixListener(sockPath);
    const SocketAddress address(sockPath);
    Connections connections;
    std::thread loop([&] { f.service->run(); });
    {
        Acceptor acceptor(listening.get(), *f.service, connections);
        const auto connectSock = [&]() -> int {
            const int fd = socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0);
            REQUIRE(fd >= 0);
            REQUIRE_EQ(connect(fd, address.get(), address.size()), 0);
            return fd;
        };
        FileDescriptor subscriber(connectSock());
        std::string subscriberBuffer;
        REQUIRE(sendLine(subscriber.get(), {{"command", "subscribe"}}));
        const auto first = receiveLine(subscriber.get(), subscriberBuffer);
        REQUIRE(first.has_value());
        const auto features = nlohmann::json::parse(*first).at("features");
        REQUIRE(std::find(features.begin(), features.end(), "attempt_progress_v1") != features.end());
        // Every attempt change is a status change: the push that shows the wanted state arrives without anyone
        // asking, and nothing else runs here to push in between. The receive timeout only keeps a broken service
        // from holding the test for ever.
        const timeval failsafe{60, 0};
        REQUIRE_EQ(setsockopt(subscriber.get(), SOL_SOCKET, SO_RCVTIMEO, &failsafe, sizeof(failsafe)), 0);
        const auto awaitPush = [&](const std::function<bool(const nlohmann::json&)>& wanted) {
            while (true) {
                const auto line = receiveLine(subscriber.get(), subscriberBuffer);
                REQUIRE(line.has_value());
                const auto status = nlohmann::json::parse(*line);
                for (const auto& entry : status.at("attempts")) {
                    if (entry.at("attempt_id") == "held-1" && wanted(entry)) {
                        return entry;
                    }
                }
            }
        };

        {
            FileDescriptor holder(connectSock());
            std::string holderBuffer;
            REQUIRE(sendLine(holder.get(), {{"command", "attempt"}, {"attempt_id", "held-1"},
                                            {"request_kind", "flake_gate"}, {"phase", "planning"}}));
            const auto reply = receiveLine(holder.get(), holderBuffer);
            REQUIRE(reply.has_value());
            REQUIRE(nlohmann::json::parse(*reply).value("done", false));
            awaitPush([](const nlohmann::json& entry) { return entry.at("phase") == "planning"; });
            REQUIRE(sendLine(holder.get(), {{"phase", "lint_prepass"}, {"repetitions", 5}}));
            const auto reported = awaitPush([](const nlohmann::json& entry) {
                return entry.at("phase") == "lint_prepass";
            });
            REQUIRE_EQ(reported.at("link").get<std::string>(), "live");
            REQUIRE_EQ(reported.at("repetitions").get<std::uint32_t>(), std::uint32_t{5});
        }
        // The holder went away without an outcome.
        awaitPush([](const nlohmann::json& entry) { return entry.at("link") == "detached"; });

        {
            // A malformed report ends the connection with its refusal; what was reported before stands.
            FileDescriptor holder(connectSock());
            std::string holderBuffer;
            REQUIRE(sendLine(holder.get(), {{"command", "attempt"}, {"attempt_id", "held-1"}, {"phase", "running"}}));
            REQUIRE(receiveLine(holder.get(), holderBuffer).has_value());
            REQUIRE(sendLine(holder.get(), {{"phase", "NOT VALID"}}));
            const auto refusal = receiveLine(holder.get(), holderBuffer);
            REQUIRE(refusal.has_value());
            REQUIRE(nlohmann::json::parse(*refusal).contains("error"));
            awaitPush([](const nlohmann::json& entry) {
                return entry.at("link") == "detached" && entry.at("phase") == "running";
            });
        }
        {
            // The holder's last word: once it closed its side and the service closed the connection, the
            // outcome is recorded, so whoever asks next reads how the attempt ended.
            FileDescriptor holder(connectSock());
            std::string holderBuffer;
            REQUIRE(sendLine(holder.get(), {{"command", "attempt"}, {"attempt_id", "held-2"}, {"phase", "running"}}));
            REQUIRE(receiveLine(holder.get(), holderBuffer).has_value());
            REQUIRE(sendLine(holder.get(), {{"phase", "finished"}, {"proven_earlier", 2}, {"outcome", "passed"}}));
            REQUIRE_EQ(shutdown(holder.get(), SHUT_WR), 0);
            REQUIRE(!receiveLine(holder.get(), holderBuffer).has_value());
            const auto ended = rpcUnixSocket(sockPath, {{"command", "attempt-status"}, {"attempt_id", "held-2"}});
            REQUIRE_EQ(ended.at("attempt").at("link").get<std::string>(), "ended");
            REQUIRE_EQ(ended.at("attempt").at("outcome").get<std::string>(), "passed");
            REQUIRE_EQ(ended.at("attempt").at("jobs").at("proven").get<std::uint64_t>(), std::uint64_t{2});
        }
        // An opening that is not one is refused before anything is held.
        REQUIRE(rpcUnixSocket(sockPath, {{"command", "attempt"}}).contains("error"));

        REQUIRE(rpcUnixSocket(sockPath, {{"command", "drain"}}).value("done", false));
        shutdown(listening.get(), SHUT_RDWR);
        loop.join();
        connections.closeAll();
    }
}

void testWaitReasonsMetadataPassFailedChecksAndAttemptLookup()
{
    TempDir dir("wait-meta-attempt");
    const auto t0 = Clock::time_point{std::chrono::seconds(9300)};

    {
        const std::string events =
            R"({"event":"start","key":"k1","kind":"tests","check":"ok_test","name":"ok_test"})" "\n"
            R"({"event":"finish","key":"k1","outcome":"passed"})" "\n"
            R"({"event":"start","key":"k2","kind":"tests","check":"bad_test_1","name":"bad_test_1"})" "\n"
            R"({"event":"finish","key":"k2","outcome":"failed"})" "\n"
            R"({"event":"start","key":"k3","kind":"tests","check":"bad_test_2","name":"bad_test_2"})" "\n"
            R"({"event":"finish","key":"k3","outcome":"failed"})" "\n";
        const auto summary = countExecutedChecks(events);
        REQUIRE_EQ(summary.executedChecks, std::size_t{3});
        REQUIRE_EQ(summary.failedChecks, std::size_t{2});

        const auto eventsFile = dir.path / "events.jsonl";
        writeFile(eventsFile, events);
        RunLiveTelemetry live;
        const auto snap1 = updateLiveEventsTelemetry(live, eventsFile);
        REQUIRE_EQ(snap1.failedChecks, std::size_t{2});
        REQUIRE_EQ(live.failedChecksCount.load(), std::size_t{2});

        writeFile(eventsFile, R"({"event":"start","key":"k4","kind":"tests","name":"fresh"})" "\n");
        const auto snap2 = updateLiveEventsTelemetry(live, eventsFile);
        REQUIRE_EQ(snap2.failedChecks, std::size_t{0});
        REQUIRE_EQ(live.failedChecksCount.load(), std::size_t{0});
    }

    {
        auto raw = makeResources(8.0f, 8, 8'000 * mib, 8'000 * mib, 50'000 * mib, "/tmp/d", "ext4:1");
        Runner runner;
        runner.init("local", {"/tmp/d"}, 100.0f);
        SampledRunners runners;
        runners.push_back(std::make_unique<RunnerSampler>(
            std::move(runner), ResourceSample{raw, t0, std::chrono::milliseconds(50), nullptr}));

        Scheduler scheduler;
        scheduler.init(dir.path / "hist-planner", {}, std::move(runners));
        TestCases cases;
        cases["build-core"] = TestCase{{}, "build-core", "build", "true", ""};
        cases["tests-dep"] = TestCase{{}, "tests-dep", "tests", "true", ""};
        TestCase lockHolder{{}, "cargo-a", "tests", "true", ""};
        lockHolder.workspaceLock = "cargo";
        cases["cargo-a"] = lockHolder;
        TestCase lockWaiter{{}, "cargo-b", "tests", "true", ""};
        lockWaiter.workspaceLock = "cargo";
        cases["cargo-b"] = lockWaiter;
        cases["tests-huge"] = TestCase{{}, "tests-huge", "tests", "true", ""};
        cases["tests-remote-only"] = TestCase{{}, "tests-remote-only", "tests", "true", ""};
        cases["tests-pass"] = TestCase{{}, "tests-pass", "tests", "true", ""};
        scheduler.addTestCases(cases);
        scheduler.recordRun("build-core", "local", TestRun{1, 1.0, 200 * mib, 100 * mib, 10 * mib, 5.0, 0});
        scheduler.recordRun("tests-dep", "local", TestRun{1, 1.0, 200 * mib, 100 * mib, 10 * mib, 5.0, 0});
        scheduler.recordRun("cargo-b", "local", TestRun{1, 1.0, 200 * mib, 100 * mib, 10 * mib, 5.0, 0});
        // Exceeds machine ramTotal (8000 MiB) -> capacity_memory.
        scheduler.recordRun("tests-huge", "local", TestRun{1, 1.0, 12'000 * mib, 10'000 * mib, 10 * mib, 5.0, 0});
        scheduler.recordRun("tests-remote-only", "local", TestRun{1, 1.0, 200 * mib, 100 * mib, 10 * mib, 5.0, 0});
        scheduler.recordRun("tests-pass", "local", TestRun{1, 1.0, 200 * mib, 100 * mib, 10 * mib, 5.0, 0});

        QueueItem depPrereq{"build-core", makeKey(10), false, false, {}};
        depPrereq.onlyOn = "remote-x"; // keeps build-core queued on local so tests-dep sees queued blocker
        QueueItem depWaiter{"tests-dep", makeKey(11), false, false, {{makeKey(10), DependencyRequirement::Success}}};
        QueueItem wsWaiter{"cargo-b", makeKey(12), false, false, {}};
        QueueItem hugeItem{"tests-huge", makeKey(13), false, false, {}};
        QueueItem remoteOnly{"tests-remote-only", makeKey(14), false, false, {}};
        remoteOnly.onlyOn = "remote-x";
        QueueItem passItem{"tests-pass", makeKey(15), false, false, {}};
        passItem.passOrder = 3;
        std::deque<QueueItem> queue{depPrereq, depWaiter, wsWaiter, hugeItem, remoteOnly, passItem};

        Run activeLockRun{"run-lock", "cargo-a", "u", "/tmp/d", "ext4:1",
                          RunEstimate{1.0, 200 * mib, 100 * mib, 10 * mib, 20.0},
                          t0 + std::chrono::seconds(20), makeKey(90), false};
        activeLockRun.requestId = 42;
        activeLockRun.workspaceLock = "cargo";
        ActiveRunsByRunner active{{"local", {activeLockRun}}};

        const auto decisions = scheduler.determineLaunchTargets(
            queue, {}, active, "ext4:1", "local", nullptr, nullptr, 0, nullptr, std::nullopt, t0, 42);
        REQUIRE_EQ(decisions.size(), std::size_t{1});
        REQUIRE_EQ(decisions[0].effectiveId(), "tests-pass");
        REQUIRE_EQ(decisions[0].passOrder, std::size_t{3});

        REQUIRE_EQ(queue[1].waitReasons.at("local").code, "dependency");
        REQUIRE_EQ(queue[1].waitReasons.at("local").blockerJob, "build-core");
        REQUIRE_EQ(queue[2].waitReasons.at("local").code, "workspace_lock");
        REQUIRE_EQ(queue[2].waitReasons.at("local").blockerJob, "cargo-a");
        REQUIRE_EQ(queue[3].waitReasons.at("local").code, "capacity_memory");
        REQUIRE_EQ(queue[4].waitReasons.at("local").code, "only_on");
        REQUIRE_EQ(queue[4].waitReasons.at("local").targetRunner, "remote-x");
    }

    {
        SimulatedServiceFixture f(dir.path, "state", Clock::now(), 1);
        f.addRunner("local");
        f.addJob("build-a", "build");
        f.addJob("tests-a", "tests");
        f.start();
        f.recordRun("build-a", "local", 1.0, 5.0, 200 * mib, 100 * mib, 10 * mib);
        f.recordRun("tests-a", "local", 1.0, 5.0, 200 * mib, 100 * mib, 10 * mib);

        const std::string chatHex = "abcdef0123456789abcdef0123456789";
        QueueItem qBuild{"build-a", makeKey(201), false, false, {}};
        qBuild.passOrder = 2;
        QueueItem qTest{"tests-a", makeKey(202), false, false, {{makeKey(201), DependencyRequirement::Success}}};
        auto req1 = makePreparedRequest(dir.path, f.cases, {qBuild, qTest});
        req1->base = std::string(40, '1');
        req1->attemptId = "attempt-live-1";
        req1->requestKind = "flake_gate";
        req1->chatId = chatHex;

        const auto sub1 = f.service->submitPreparedForTest(req1, {{"replaceable", false}});
        REQUIRE_EQ(sub1.at("state").get<std::string>(), "waiting");
        f.service->stepForTest();
        REQUIRE_EQ(f.started.size(), std::size_t{1});
        REQUIRE_EQ(f.started[0].effectiveId(), "build-a");

        const auto overall = f.service->commandForTest({{"command", "status"}});
        REQUIRE_EQ(overall.at("active").size(), std::size_t{1});
        const auto& act = overall.at("active")[0];
        REQUIRE_EQ(act.at("request_kind").get<std::string>(), "flake_gate");
        REQUIRE_EQ(act.at("chat_id").get<std::string>(), chatHex);
        REQUIRE_EQ(act.at("wait_reasons").at("tests-a").at("code").get<std::string>(), "dependency");
        REQUIRE_EQ(act.at("wait_reasons").at("tests-a").at("blocker_job").get<std::string>(), "build-a");
        REQUIRE_EQ(overall.at("runs").size(), std::size_t{1});
        REQUIRE_EQ(overall.at("runs")[0].at("pass").get<std::size_t>(), std::size_t{2});

        const auto liveByAttempt = f.service->commandForTest({{"command", "status"}, {"attempt_id", "attempt-live-1"}});
        REQUIRE_EQ(liveByAttempt.at("id").get<std::uint64_t>(), req1->id);
        REQUIRE_EQ(liveByAttempt.at("request_kind").get<std::string>(), "flake_gate");
        REQUIRE_EQ(liveByAttempt.at("chat_id").get<std::string>(), chatHex);

        f.completeOk(f.started[0].run.id);
        f.service->stepForTest();
        REQUIRE_EQ(f.started.size(), std::size_t{2});

        auto rTest = makeRunResult(f.started[1].run.id, 1);
        rTest.failedChecks = 3;
        f.service->completeRunForTest(rTest);
        f.service->stepForTest();

        const auto endedStatus = f.service->commandForTest({{"command", "status"}, {"id", req1->id}});
        REQUIRE_EQ(endedStatus.at("state").get<std::string>(), "failed");
        REQUIRE_EQ(endedStatus.at("failed_checks").get<std::size_t>(), std::size_t{3});
        bool foundFailedJob = false;
        for (const auto& j : endedStatus.at("jobs")) {
            if (j.at("id") == "tests-a") {
                REQUIRE_EQ(j.at("failed_checks").get<std::size_t>(), std::size_t{3});
                foundFailedJob = true;
            }
        }
        REQUIRE(foundFailedJob);

        saveEndedRequestRecord(f.config.stateDir, 999,
                               {{"done", true}, {"id", 999}, {"state", "passed"},
                                {"attempt_id", "attempt-evicted-999"},
                                {"request_kind", "authoritative_gate"},
                                {"jobs", nlohmann::json::array()}},
                               64);
        const auto diskHit = loadEndedRequestRecordByAttemptId(f.config.stateDir, "attempt-evicted-999");
        REQUIRE(diskHit.has_value());
        REQUIRE_EQ(diskHit->at("id").get<std::uint64_t>(), std::uint64_t{999});

        ScopedServiceLoop loop(*f.service);
        const auto badKind = f.service->answer({{"command", "run"},
                                                {"workdir", dir.path.string()},
                                                {"exec", "true"},
                                                {"request_kind", "BAD KIND!"}},
                                               nullptr);
        REQUIRE(badKind.contains("error"));
        REQUIRE(badKind.at("error").get<std::string>().find("request_kind") != std::string::npos);
        const auto badChat = f.service->answer({{"command", "run"},
                                                {"workdir", dir.path.string()},
                                                {"exec", "true"},
                                                {"chat_id", "not-32-hex"}},
                                               nullptr);
        REQUIRE(badChat.contains("error"));
        REQUIRE(badChat.at("error").get<std::string>().find("chat_id") != std::string::npos);

        const auto evictedByAttempt =
            f.service->answer({{"command", "status"}, {"attempt_id", "attempt-evicted-999"}}, nullptr);
        REQUIRE(!evictedByAttempt.contains("error"));
        REQUIRE_EQ(evictedByAttempt.at("id").get<std::uint64_t>(), std::uint64_t{999});
        REQUIRE_EQ(evictedByAttempt.at("request_kind").get<std::string>(), "authoritative_gate");
        static_cast<void>(loop.drain());
    }
}

void testFirstBuildAndHmacCapabilityReceipts()
{
    TempDir dir("proof-store");
    const auto storeDir = dir.path / "proofs";
    const ProofStore store(storeDir);
    const std::string commit(40, 'a');
    const std::string appCommit(40, 'd');
    REQUIRE(store.recordFirstBuild(commit, "my-apps", appCommit));
    REQUIRE(!store.recordFirstBuild(std::string(40, 'e'), "my-apps", appCommit));
    const auto fb = store.readFirstBuild("my-apps", appCommit);
    REQUIRE(fb.has_value());
    REQUIRE_EQ(fb->at("seeddesk").get<std::string>(), commit);

    const std::string reportKey = randomHexBytes(32);
    const std::string capCtx = R"({"host_absent":{"vulkan-icd":"missing ICD"},"declaration":[]})";
    const auto decodeHex = [](const std::string& hex) {
        std::string out;
        out.reserve(hex.size() / 2);
        auto nibble = [](char ch) -> int {
            if (ch >= '0' && ch <= '9') return ch - '0';
            if (ch >= 'a' && ch <= 'f') return ch - 'a' + 10;
            return -1;
        };
        for (std::size_t i = 0; i + 1 < hex.size(); i += 2) {
            out.push_back(static_cast<char>((nibble(hex[i]) << 4) | nibble(hex[i + 1])));
        }
        return out;
    };
    const auto signRecord = [&](const nlohmann::json& rec, const std::string& hmacHexKey) {
        const std::string payload = rec.dump(-1, ' ', true);
        const std::string sig = hmacSha256Hex(decodeHex(hmacHexKey), payload);
        return "Capability receipt: " + sig + " " + payload + "\n";
    };
    const nlohmann::json validRec{
        {"test", "crate::test_vk"},
        {"capability", "vulkan-icd"},
        {"reason", "no ICD"},
        {"requires", "vulkan"},
    };
    const nlohmann::json undeclaredRec{
        {"test", "crate::test_gpu"},
        {"capability", "drm-render"},
        {"reason", "claimed absent"},
        {"requires", "drm"},
    };
    const std::string okLines =
        signRecord(validRec, reportKey) +
        signRecord(validRec, reportKey) +
        signRecord(undeclaredRec, randomHexBytes(32));
    const auto okRes = verifyCapabilityReceipts(okLines, reportKey, capCtx);
    REQUIRE(okRes.inconsistentError.empty());
    REQUIRE_EQ(okRes.skips.size(), std::size_t{1});
    REQUIRE_EQ(okRes.skips[0].capability, "vulkan-icd");

    const std::string badLines = signRecord(undeclaredRec, reportKey);
    const auto badRes = verifyCapabilityReceipts(badLines, reportKey, capCtx);
    REQUIRE(!badRes.inconsistentError.empty());
    REQUIRE(badRes.inconsistentError.find("drm-render") != std::string::npos);
}

void testDualSocketAdminSecurityAndImmediateAbort()
{
    TempDir dir("dual-socket");
    const auto proofsDir = dir.path / "proofs";
    const auto sockPath = dir.path / "sds.sock";
    const auto adminDir = dir.path / "admin";
    const auto adminSockPath = adminDir / "sdscheduler-admin.sock";
    std::filesystem::create_directories(adminDir);
    REQUIRE_EQ(chmod(adminDir.c_str(), 0700), 0);

    const auto liveNow = Clock::now();
    const std::string envDoc = R"({"host_packages":{},"host_profile":"ubuntu-24.04","rustc":"rustc 1.85.0"})";
    auto initDualFixture = [&](SimulatedServiceFixture& f) {
        f.config.socketPath = sockPath;
        f.config.adminSocketPath = adminSockPath;
        f.config.sharedProofDir = proofsDir;
        f.addRunner("local");
        f.addJob("tests-a", "tests").environmentDocJson = envDoc;
        f.addJob("tests-b", "tests").environmentDocJson = envDoc;
        f.start();
        f.recordRun("tests-a", "local", 1.0, 5.0, 200 * mib, 100 * mib, 10 * mib);
        f.recordRun("tests-b", "local", 1.0, 5.0, 200 * mib, 100 * mib, 10 * mib);
    };

    const std::string commit(40, 'a');
    const std::string appCommit(40, 'b');
    const std::string keyA(64, 'a');

    {
        SimulatedServiceFixture f(dir.path, "state", liveNow);
        initDualFixture(f);
        const FileDescriptor regListen = bindUnixListener(sockPath, 0600);
        const FileDescriptor admListen = bindUnixListener(adminSockPath, 0600);

        Connections connections;
        std::thread loop([&] { f.service->run(); });
        {
            Acceptor regAcceptor(regListen.get(), *f.service, connections, false);
            Acceptor admAcceptor(admListen.get(), *f.service, connections, true);

            const auto st = rpcUnixSocket(sockPath, {{"command", "status"}});
            const auto& feats = st.at("features");
            REQUIRE(std::find(feats.begin(), feats.end(), "proof_store_owner") != feats.end());
            REQUIRE(std::find(feats.begin(), feats.end(), "admin_socket") != feats.end());

            for (const auto& forbidden : std::vector<nlohmann::json>{
                     {{"command", "sign-off-flake"}, {"key", keyA}, {"job", "tests-a"}, {"path", "a.rs"}, {"commit", commit}},
                     {{"command", "sign-off-flake-run"}, {"key", keyA}, {"job", "tests-a"}, {"path", "a.rs"}, {"commit", commit}},
                     {{"command", "accept-repository"}, {"seeddesk", commit}, {"repository", "r"}, {"commit", appCommit}, {"apps", {"a"}}},
                     {{"command", "record-first-build"}, {"seeddesk", commit}, {"repository", "r"}, {"commit", appCommit}},
                 }) {
                const auto rep = rpcUnixSocket(sockPath, forbidden);
                REQUIRE(rep.contains("error"));
                REQUIRE(rep.at("error").get<std::string>().find("admin socket") != std::string::npos);
            }

            const auto accRep = rpcUnixSocket(adminSockPath, {{"command", "accept-repository"}, {"seeddesk", commit},
                                                              {"repository", "apps-repo"}, {"commit", appCommit}, {"apps", {"app1"}}});
            REQUIRE(!accRep.contains("error"));
            REQUIRE_EQ(accRep.at("recorded").get<std::size_t>(), std::size_t{1});
            // One line per accepted app: an app the gate did not accept is not accepted.
            const auto accRead = rpcUnixSocket(sockPath, {{"command", "repository-acceptance"}, {"seeddesk", commit},
                                                          {"repository", "apps-repo"}, {"commit", appCommit},
                                                          {"apps", {"app1", "app2"}}});
            REQUIRE((accRead.at("accepted_apps") == nlohmann::json{"app1"}));
            REQUIRE_EQ(readFile(f.config.proofPath),
                       ProofStore::acceptanceKey(commit, "apps-repo", appCommit, "app1") + "\n");
            const auto accAgain = rpcUnixSocket(adminSockPath, {{"command", "accept-repository"}, {"seeddesk", commit},
                                                                {"repository", "apps-repo"}, {"commit", appCommit},
                                                                {"apps", {"app1"}}});
            REQUIRE_EQ(accAgain.at("recorded").get<std::size_t>(), std::size_t{0});
            const auto accRefused = rpcUnixSocket(adminSockPath, {{"command", "accept-repository"}, {"seeddesk", "main"},
                                                                  {"repository", "apps-repo"}, {"commit", appCommit},
                                                                  {"apps", {"app1"}}});
            REQUIRE(accRefused.contains("error"));

            const auto fbRep = rpcUnixSocket(adminSockPath, {{"command", "record-first-build"}, {"seeddesk", commit},
                                                             {"repository", "apps-repo"}, {"commit", appCommit}});
            REQUIRE(!fbRep.contains("error"));
            REQUIRE(fbRep.value("recorded", false));
            const auto fbRead = rpcUnixSocket(sockPath, {{"command", "first-build"}, {"repository", "apps-repo"}, {"commit", appCommit}});
            REQUIRE(fbRead.value("recorded", false));

            REQUIRE(rpcUnixSocket(sockPath, {{"command", "drain"}}).value("done", false));
            shutdown(regListen.get(), SHUT_RDWR);
            shutdown(admListen.get(), SHUT_RDWR);
            loop.join();
            connections.closeAll();
        }
    }

    {
        SimulatedServiceFixture f2(dir.path, "state", liveNow);
        initDualFixture(f2);
        auto& svc2 = *f2.service;

        QueueItem qA1{"tests-a", makeKey(301), false, false, {}};
        qA1.occurrenceId = "tests-a#1";
        qA1.flakeTargets.push_back({keyA, "a.rs", std::string(40, '1'), 1, "", "", envDoc});
        QueueItem qA2{"tests-a", makeKey(302), false, false, {{makeKey(301), DependencyRequirement::Success}}};
        qA2.occurrenceId = "tests-a#2";
        qA2.flakeTargets.push_back({keyA, "a.rs", std::string(40, '1'), 2, "", "", envDoc});
        QueueItem qB{"tests-b", makeKey(303), false, true, {}};
        auto req = makePreparedRequest(dir.path, f2.cases, {qA1, qA2, qB});
        req->base = commit;
        req->checkouts.push_back({dir.path.string(), commit, "", commit});

        svc2.submitPreparedForTest(req, {{"replaceable", false}});
        svc2.stepForTest();
        REQUIRE_EQ(f2.started.size(), std::size_t{2});

        const auto refused = svc2.commandForTest({{"command", "sign-off-flake-run"}, {"key", keyA}, {"job", "tests-a"},
                                                  {"path", "a.rs"}, {"commit", commit}}, false);
        REQUIRE(refused.contains("error"));

        const auto runSign = svc2.commandForTest({{"command", "sign-off-flake-run"}, {"key", keyA}}, true);
        REQUIRE(!runSign.contains("error"));
        REQUIRE_EQ(runSign.at("passes").get<std::size_t>(), std::size_t{1});
        REQUIRE_EQ(runSign.at("stopped_running").get<std::size_t>(), std::size_t{1});
        REQUIRE_EQ(runSign.at("stopped_queued").get<std::size_t>(), std::size_t{0});
        REQUIRE_EQ(f2.stopped.size(), std::size_t{1});

        const auto wholeSign = svc2.commandForTest({{"command", "sign-off-flake"}, {"key", keyA}}, true);
        REQUIRE(!wholeSign.contains("error"));
        REQUIRE(wholeSign.value("signed_off", false));
        REQUIRE_EQ(wholeSign.at("passes").get<std::size_t>(), static_cast<std::size_t>(ProofStore::flakeRequiredRuns));
        REQUIRE_EQ(wholeSign.at("stopped_queued").get<std::size_t>(), std::size_t{1});
        // The lines are all the proof holds: five of the key, nothing saying a person wrote them.
        REQUIRE((ProofLines(flakeProofPath(f2.config.proofPath)).keys() ==
                 std::vector<std::string>(ProofStore::flakeRequiredRuns, keyA)));
        const auto again = svc2.commandForTest({{"command", "sign-off-flake"}, {"key", keyA}}, true);
        REQUIRE(!again.value("signed_off", true));

        // Complete stopped tests-a#1 (exit 137 -> settled as Proven) and passing tests-b (writes shared job proof).
        for (const auto& dec : f2.started) {
            svc2.completeRunForTest(makeRunResult(dec.run.id, dec.effectiveId() == "tests-a#1" ? 137 : 0, 0.2));
        }
        svc2.stepForTest();
        const auto finalStatus = svc2.commandForTest({{"command", "status"}, {"id", req->id}}, false);
        REQUIRE_EQ(finalStatus.at("state").get<std::string>(), "passed");

        // proofs.txt now holds tests-b's job key; the answer is its presence alone.
        const auto proofQuery = svc2.commandForTest({{"command", "proof-status"}, {"key", formatJobKey(makeKey(303))}}, false);
        REQUIRE(proofQuery.value("proven", false));
        REQUIRE(!proofQuery.contains("proof"));
        const auto unproven = svc2.commandForTest({{"command", "proof-status"}, {"keys", {formatJobKey(makeKey(399))}}},
                                                  false);
        REQUIRE(!unproven.at("proven").at(formatJobKey(makeKey(399))).get<bool>());

        // A failed run takes its flake key back to no passing runs, and a run that started before that failure
        // counts for nothing when it passes after it.
        const std::string keyF(64, 'f');
        const auto flakePasses = [&] {
            return svc2.commandForTest({{"command", "flake-status"}, {"keys", {keyF}}}, false).at("passes").at(keyF)
                .get<std::size_t>();
        };
        std::vector<QueueItem> failItems;
        for (int run = 1; run <= 3; ++run) {
            QueueItem item{"tests-a", makeKey(400 + static_cast<std::uint64_t>(run)), false, false, {}};
            item.occurrenceId = "tests-a#f" + std::to_string(run);
            item.flakeTargets.push_back({keyF, "a.rs", std::string(40, '1'), run, "", "", envDoc});
            failItems.push_back(std::move(item));
        }
        auto failing = makePreparedRequest(dir.path, f2.cases, std::move(failItems));
        failing->base = commit;
        failing->checkouts.push_back({dir.path.string(), commit, "", commit});
        f2.started.clear();
        svc2.submitPreparedForTest(failing, {{"replaceable", false}});
        svc2.stepForTest();
        REQUIRE_EQ(f2.started.size(), std::size_t{3});
        const auto finish = [&](const std::string& occurrence, int exitStatus) {
            for (const auto& dec : f2.started) {
                if (dec.effectiveId() == occurrence) {
                    svc2.completeRunForTest(makeRunResult(dec.run.id, exitStatus, 0.2));
                    svc2.stepForTest();
                    return;
                }
            }
            throw TestFailure("no started run of " + occurrence);
        };
        finish("tests-a#f1", 0);
        REQUIRE_EQ(flakePasses(), std::size_t{1});
        finish("tests-a#f2", 1);
        REQUIRE_EQ(flakePasses(), std::size_t{0});
        finish("tests-a#f3", 0);
        REQUIRE_EQ(flakePasses(), std::size_t{0});
    }
}

void testMechanicalSelectionParityHelpers()
{
    // 1. Schema-3 family fallback synthesizes release profile ID for unknown derived versions.
    const std::string schema3 = R"({
        "schema": 3,
        "profiles": [{
            "id": "fedora",
            "backend": "dnf",
            "family": [{"id": "fedora", "release_from": "version_id"}],
            "releases": [{"id": "fedora-41", "matches": [{"id": "fedora", "version_id": "41"}]}],
            "test_environment": ["gcc"],
            "packages": {"need-a": {"name": "pkg-a"}}
        }]
    })";
    const auto known = matchHostProfile(schema3, {{"ID", "fedora"}, {"VERSION_ID", "41"}});
    REQUIRE(known.supported);
    REQUIRE_EQ(known.profileId, "fedora-41");
    const auto synth = matchHostProfile(schema3, {{"ID", "fedora"}, {"VERSION_ID", "42"}});
    REQUIRE(synth.supported);
    REQUIRE_EQ(synth.profileId, "fedora-42");
    REQUIRE_EQ(synth.backend, "dnf");

    // 2. dpkg-query uses ${Package} (matches DpkgBackend.query) and parses multiarch cleanly.
    const auto cmd = packageQueryCommand("dpkg", {"libwayland-dev"});
    REQUIRE(std::any_of(cmd.begin(), cmd.end(), [](const std::string& s) {
        return s.find("${Package}\t${Version}\t${db:Status-Abbrev}") != std::string::npos;
    }));

    // 3. The compiler probe's rustup: only a root-owned one from the compiled list, unless a stand-in is named.
    TempDir dir("rustup");
    const auto accountOwned = dir.path / "rustup";
    writeFile(accountOwned, "#!/bin/sh\nexit 0\n");
    REQUIRE_EQ(chmod(accountOwned.c_str(), 0755), 0);
    const std::vector<std::string> args{"run", "stable", "rustc", "-vV"};
    const auto withArgs = [&](std::vector<std::string> command) {
        command.insert(command.end(), args.begin(), args.end());
        return command;
    };
    // A stand-in runs under its own name, unwalked: this account's own file would be refused by the walk.
    REQUIRE((resolveRustupCommand(args, accountOwned.string()) == withArgs({accountOwned.string()})));
    // Only absence moves on to the next candidate.
    const auto absent = "/sds-absent-" + std::to_string(getpid()) + "/rustup";
    REQUIRE((resolveRustupCommandFrom({{absent, ""}, {"/usr/bin/env", ""}}, args) == withArgs({"/usr/bin/env"})));
    REQUIRE(!resolveRustupCommandFrom({{absent, ""}}, args).has_value());
    // A present candidate the walk refuses stops the selection, named, without falling through.
    const auto refusedOwn = runtimeErrorOf([&] {
        resolveRustupCommandFrom({{accountOwned.string(), ""}, {"/usr/bin/env", ""}}, args);
    });
    REQUIRE(refusedOwn.find(accountOwned.string()) != std::string::npos);
    REQUIRE((resolveRustupCommandFrom({{"/usr/bin/env", ""}}, args) == withArgs({"/usr/bin/env"})));
    // A link on the way is refused as a link: every supported family makes /bin a root-owned link to usr/bin, and
    // a link reports mode 0777, so only the message tells the link rule from the mode rule.
    const auto refusedLink = runtimeErrorOf([&] { resolveRustupCommandFrom({{"/bin/env", ""}}, args); });
    REQUIRE(refusedLink.find("/bin/env") != std::string::npos);
    REQUIRE(refusedLink.find("/bin is a symbolic link") != std::string::npos);
    // A multi-call program runs under the name rustup.
    REQUIRE((resolveRustupCommandFrom({{"/usr/bin/env", "rustup"}}, args) ==
             withArgs({"/usr/bin/bash", "-p", "-c", "exec -a \"$0\" \"$@\"", "rustup", "/usr/bin/env"})));

    const auto xres = xserverResourcePaths();
    REQUIRE(xres.count("fonts") == 1);
    REQUIRE(xres.count("encodings") == 1);

    // 5. computeFlakeKey matches canonical schema-2 flake key JSON.
    const std::string fkey = computeFlakeKey(
        R"({"command":"true","id":"tests-x","kind":"tests"})",
        R"({"host_packages":{},"host_profile":"ubuntu-24.04","rustc":"r"})",
        "tests/x.rs", std::string(40, 'f'));
    REQUIRE_EQ(fkey.size(), std::size_t{64});
}

void testTelemetryIoChecksVmRunsAndServicePropagation()
{
    {
        const auto partial = parseFinalUsageReport("started\nexit-status 0\ncpu_usec 500000\nram_peak 1048576\n");
        REQUIRE(partial.started);
        REQUIRE(partial.io.empty());

        const auto full = parseFinalUsageReport(
            "started\n"
            "exit-status 0\n"
            "cpu_usec 1200000\n"
            "ram_peak 8388608\n"
            "disk 4096\n"
            "io_read_bytes 1111\n"
            "io_written_bytes 2222\n"
            "io_read_ops 11\n"
            "io_write_ops 22\n"
            "io_some_ms 7\n"
            "io_full_ms 3\n");
        REQUIRE(!full.io.empty());
        REQUIRE_EQ(*full.io.readBytes, std::int64_t{1111});
        REQUIRE_EQ(*full.io.writtenBytes, std::int64_t{2222});
        REQUIRE_EQ(*full.io.readOperations, std::int64_t{11});
        REQUIRE_EQ(*full.io.writeOperations, std::int64_t{22});
        REQUIRE_EQ(*full.io.ioSomeMs, std::int64_t{7});
        REQUIRE_EQ(*full.io.ioFullMs, std::int64_t{3});
    }

    {
        const std::string events =
            R"({"event":"start","at":10.0,"key":"cargo","parent":"gate","name":"Cargo test 0123456789abcdef","kind":"tests"})" "\n"
            R"({"event":"start","at":10.1,"key":"rs","parent":"cargo","name":"Rust tests pkg","kind":"tests"})" "\n"
            R"({"event":"start","at":10.2,"key":"c1","parent":"rs","name":"ok","kind":"tests","check":"root:pkg::ok"})" "\n"
            R"({"event":"finish","at":10.7,"key":"c1","outcome":"passed"})" "\n"
            R"({"event":"start","at":10.8,"key":"c2","parent":"rs","name":"bad","kind":"tests","check":"root:pkg::bad","repetition":2})" "\n"
            R"({"event":"finish","at":11.3,"key":"c2","outcome":"failed"})" "\n"
            R"({"event":"start","at":11.4,"key":"c3","parent":"rs","name":"sk","kind":"tests","check":"root:pkg::sk"})" "\n"
            R"({"event":"finish","at":11.5,"key":"c3","outcome":"skipped"})" "\n"
            R"({"event":"start","at":11.6,"key":"unid","parent":"rs","name":"mystery","kind":"tests"})" "\n"
            R"({"event":"start","at":11.7,"key":"hung","parent":"rs","name":"hung","kind":"tests","check":"root:pkg::hung"})" "\n"
            R"({"event":"start","at":11.8,"key":"step","parent":"cargo","name":"bad/step","kind":"build"})" "\n"
            R"({"event":"finish","at":12.0,"key":"step","success":false})" "\n"
            R"({"event":"finish","at":12.1,"key":"cargo","success":false})" "\n";
        const auto summary = countExecutedChecks(events);
        REQUIRE_EQ(summary.executedChecks, std::size_t{2});
        REQUIRE_EQ(summary.failedChecks, std::size_t{1});
        REQUIRE_EQ(summary.skippedChecks, std::size_t{1});
        REQUIRE_EQ(summary.telemetry.skipped, std::size_t{1});
        REQUIRE_EQ(summary.telemetry.unidentified, std::size_t{1});
        REQUIRE_EQ(summary.telemetry.executed.size(), std::size_t{3});
        REQUIRE_EQ(summary.telemetry.failures.size(), std::size_t{2});
        REQUIRE_EQ(summary.telemetry.failures[0].check, "root:pkg::bad");
        REQUIRE_EQ(summary.telemetry.failures[0].lane, "Cargo test > Rust tests pkg");
        REQUIRE(summary.telemetry.failures[0].repetition.has_value());
        REQUIRE_EQ(*summary.telemetry.failures[0].repetition, 2);
        REQUIRE_EQ(summary.telemetry.failures[1].check, "root:pkg::hung");
        REQUIRE_EQ(summary.telemetry.failures[1].outcome, "interrupted");
        REQUIRE_EQ(summary.telemetry.failedSteps.size(), std::size_t{1});
        REQUIRE_EQ(summary.telemetry.failedSteps[0], "Cargo test > bad_step");
        REQUIRE(summary.telemetry.durations.count("root:pkg::ok") == 1);
        REQUIRE_EQ(summary.telemetry.durations.at("root:pkg::ok").second, std::size_t{1});
    }

    // 3. parseVmRunsJsonl validates drive records, unobserved reasons, malformed drops, and MAX_VM_RUNS = 8.
    {
        std::ostringstream oss;
        oss << R"({"mode":"full","cases":["idle-lock"],"incarnation":1,"drives":[{"drive":"root","written_bytes":8192,"flush_operations":4}]})" << '\n';
        oss << R"({"mode":"full","cases":[],"incarnation":2,"drives":null,"unobserved":"exited"})" << '\n';
        oss << R"({"mode":"../escape","cases":[],"incarnation":3,"drives":[]})" << '\n';
        oss << "not-json\n";
        for (int i = 0; i < 8; ++i) {
            oss << R"({"mode":"boot","cases":["c1"],"incarnation":)" << (10 + i)
                << R"(,"drives":[{"drive":"d0","read_bytes":512}]})" << '\n';
        }
        const auto parsed = parseVmRunsJsonl(oss.str(), false);
        REQUIRE_EQ(parsed.runsJson.size(), std::size_t{8});
        REQUIRE_EQ(parsed.dropped, std::size_t{4});
    }

    {
        SimulatedServiceFixture f("telemetry-svc", Clock::now());
        f.addRunner("local", RunnerOpts{}.cpu(4.0f, 8, 80.0f).ram(8'000 * mib, 16'000 * mib).slice(8.0));
        f.addJob("vm-smoke", "vm");
        f.start();

        auto req = f.makeReq(".", {QueueItem{"vm-smoke", makeKey(701), false, false, {}}});
        req->worktree = f.root.string();
        req->base = std::string(40, 'a');
        req->checkouts.push_back({f.root.string(), std::string(40, 'b'), "", std::string(40, 'a')});

        const auto sub = f.service->submitPreparedForTest(req, {{"replaceable", false}});
        f.service->stepForTest();
        REQUIRE_EQ(f.started.size(), std::size_t{1});

        RunResult rr = makeRunResult(f.started[0].run.id, 0, 2.5);
        rr.history.ram_peak = 64 * mib;
        rr.history.cpu_avg = 1.5;
        rr.history.disk_peak = 12 * mib;
        rr.io.readBytes = 4096;
        rr.io.writtenBytes = 8192;
        rr.io.ioSomeMs = 9;
        rr.vmRunsJson.push_back(R"({"mode":"full","cases":["boot"],"incarnation":1,"drives":[{"drive":"root","written_bytes":8192}]})");
        rr.vmRunsDropped = 1;
        rr.checkTelemetry.executed = {"vm:full/boot"};
        rr.checkTelemetry.durations["vm:full/boot"] = {2.1, 1};
        f.service->completeRunForTest(rr);
        f.service->stepForTest();

        const auto st = f.service->commandForTest({{"command", "status"}, {"id", sub.at("id")}});
        REQUIRE_EQ(st.at("state").get<std::string>(), "passed");
        const auto& j = st.at("jobs").at(0);
        REQUIRE_EQ(j.at("ram_peak_bytes").get<std::int64_t>(), 64 * mib);
        REQUIRE_EQ(j.at("disk_peak_bytes").get<std::int64_t>(), 12 * mib);
        REQUIRE_EQ(j.at("io").at("written_bytes").get<std::int64_t>(), std::int64_t{8192});
        REQUIRE_EQ(j.at("io").at("io_some_ms").get<std::int64_t>(), std::int64_t{9});
        REQUIRE_EQ(j.at("vm_runs").size(), std::size_t{1});
        REQUIRE_EQ(j.at("vm_runs_dropped").get<std::size_t>(), std::size_t{1});
        REQUIRE_EQ(j.at("checks").at("executed").at(0).get<std::string>(), "vm:full/boot");
    }
}

// The repository the service's plan tests plan: a flagged test changed between its base and head commits. It pins
// no Rust release, so the compiler probe asks for `stable`.
std::pair<std::string, std::string> writePlanIpcRepository(const std::filesystem::path& repo)
{
    initGitRepo(repo, true);

    const nlohmann::json defs{
        {"host_packages", nlohmann::json::array()},
        {"groups", nlohmann::json::object()},
        {"hub_files", nlohmann::json::array()},
        {"app_job_slots", nlohmann::json::object()},
        {"jobs", {
            {{"id", "build-core"}, {"kind", "build"}, {"command", "true"}, {"description", "build"}},
            {{"id", "clippy-core"}, {"kind", "check"}, {"command", "true"}, {"description", "clippy"}},
            {{"id", "tests-core"}, {"kind", "tests"}, {"command", "true"}, {"description", "tests"},
             {"depends_on", {"build-core"}}},
            {{"id", "tests-untouched"}, {"kind", "tests"}, {"command", "true"}, {"description", "other"}},
        }},
    };
    const nlohmann::json tjm{
        {"TestJobDefinitions.json", {{"jobs", nlohmann::json::array()}}},
        {"tjm.json", {{"jobs", nlohmann::json::array()}}},
        {"core.rs", {{"jobs", {"build-core", "clippy-core", "tests-core"}}}},
        {"test_core.rs", {{"jobs", {"tests-core", "clippy-core"}}, {"flake", true}}},
        {"other.rs", {{"jobs", {"tests-untouched"}}}},
    };
    writeFile(repo / "TestJobDefinitions.json", defs.dump(2) + "\n");
    writeFile(repo / "tjm.json", tjm.dump(2) + "\n");
    writeFile(repo / "core.rs", "pub fn f() -> i32 { 1 }\n");
    writeFile(repo / "test_core.rs", "#[test] fn t() { assert_eq!(1, 1); }\n");
    writeFile(repo / "other.rs", "pub fn g() {}\n");
    const std::string baseCommit = commitAll(repo, "base");

    writeFile(repo / "test_core.rs", "#[test] fn t() { assert_eq!(2, 2); }\n");
    const std::string headCommit = commitAll(repo, "change flagged test");
    return {baseCommit, headCommit};
}

void testServerPlanFlakePlanAndPendingSubmitIpc()
{
    SimulatedServiceFixture f("server-plan", Clock::now());
    const auto repo = f.root / "repo";
    const auto proofDir = f.root / "proofs";
    std::filesystem::create_directories(proofDir);
    const auto [baseCommit, headCommit] = writePlanIpcRepository(repo);

    f.config.sharedProofDir = proofDir;
    f.addRunner("local", RunnerOpts{}.cpu(4.0f, 8, 80.0f).ram(8'000 * mib, 16'000 * mib).slice(8.0));
    f.start();

    const auto planReply = f.service->commandForTest({
        {"command", "plan"},
        {"worktree", repo.string()},
        {"base", baseCommit},
    });
    REQUIRE(!planReply.contains("error"));
    REQUIRE_EQ(planReply.at("head").get<std::string>(), headCommit);
    REQUIRE_EQ(planReply.at("base").get<std::string>(), baseCommit);
    std::set<std::string> pendingIds;
    for (const auto& entry : planReply.at("pending")) {
        pendingIds.insert(entry.at("id").get<std::string>());
    }
    REQUIRE(pendingIds.count("clippy-core") == 1);
    REQUIRE(pendingIds.count("tests-core") == 1);
    REQUIRE(pendingIds.count("build-core") == 1);
    REQUIRE(pendingIds.count("tests-untouched") == 0);

    const auto clippyKeyHex = planReply.at("keys").at("clippy-core").get<std::string>();
    const auto clippyKey = parseJobKey(clippyKeyHex);
    REQUIRE(clippyKey.has_value());
    f.scheduler.recordProof(f.config.proofPath.string(), *clippyKey);
    const auto planAfter = f.service->commandForTest({
        {"command", "plan"},
        {"worktree", repo.string()},
        {"base", baseCommit},
    });
    REQUIRE(!planAfter.contains("error"));
    std::set<std::string> provenIds;
    for (const auto& id : planAfter.at("proven")) {
        provenIds.insert(id.get<std::string>());
    }
    REQUIRE(provenIds.count("clippy-core") == 1);

    const auto fp1 = f.service->commandForTest({
        {"command", "flake-plan"},
        {"worktree", repo.string()},
        {"base", baseCommit},
    });
    REQUIRE(!fp1.contains("error"));
    REQUIRE_EQ(fp1.at("changed_flagged_files").size(), std::size_t{1});
    REQUIRE_EQ(fp1.at("changed_flagged_files").at(0).get<std::string>(), "test_core.rs");
    REQUIRE(fp1.at("lint_jobs").empty());
    REQUIRE_EQ(fp1.at("entries").size(), std::size_t{1});
    const auto& fe = fp1.at("entries").at(0);
    REQUIRE_EQ(fe.at("job").get<std::string>(), "tests-core");
    REQUIRE(!fe.at("established").get<bool>());
    REQUIRE_EQ(fe.at("needed_runs").size(), std::size_t{5});
    const auto flakeKey = fe.at("key").get<std::string>();

    // One passing run is one line of five: flake-plan counts the lines, and a caller's own `required` changes nothing.
    {
        ProofLines(flakeProofPath(f.config.proofPath)).append(flakeKey, 1, ProofStore::flakeRequiredRuns);
        const auto onePass = f.service->commandForTest({
            {"command", "flake-plan"},
            {"worktree", repo.string()},
            {"base", baseCommit},
            {"required", 1},
        });
        REQUIRE(!onePass.contains("error"));
        const auto& onePassEntry = onePass.at("entries").at(0);
        REQUIRE(!onePassEntry.at("established").get<bool>());
        REQUIRE_EQ(onePassEntry.at("passed").get<int>(), 1);
        REQUIRE((onePassEntry.at("needed_runs").get<std::vector<int>>() == std::vector<int>{2, 3, 4, 5}));
    }

    // A flake run outside the five-run schedule is refused before anything is selected.
    const auto outsideSchedule = f.service->answer({
        {"command", "submit"},
        {"worktree", repo.string()},
        {"base", baseCommit},
        {"job_specs",
         {{{"job", "tests-core"},
           {"occurrence", "tests-core#6"},
           {"flake_targets", {{{"path", "test_core.rs"}, {"run", 6}, {"required", 6}}}}}}},
    }, nullptr);
    REQUIRE(outsideSchedule.contains("error"));
    REQUIRE(outsideSchedule.at("error").get<std::string>().find("flake_targets") != std::string::npos);

    const auto signOff = f.service->commandForTest({
        {"command", "sign-off-flake"},
        {"key", flakeKey},
        {"job", "tests-core"},
        {"path", "test_core.rs"},
        {"commit", headCommit},
    }, true);
    REQUIRE(signOff.value("signed_off", false));
    const auto fp2 = f.service->commandForTest({
        {"command", "flake-plan"},
        {"worktree", repo.string()},
        {"base", baseCommit},
    });
    REQUIRE(fp2.at("entries").at(0).at("established").get<bool>());
    REQUIRE(fp2.at("entries").at(0).at("needed_runs").empty());

    const auto badMode = f.service->answer({
        {"command", "submit"},
        {"worktree", repo.string()},
        {"base", baseCommit},
        {"mode", "bogus"},
    }, nullptr);
    REQUIRE(badMode.contains("error"));
}

// SDScheduler's sockets lie below the checkout's .git, whose path alone can be longer than a socket address holds:
// they are bound at their full path there, its own client reaches them, and a name too long even below the folder's
// descriptor is refused rather than cut short.
void testSocketsBelowALongFolderAreBoundAndReachedAtTheirFullPath()
{
    const TempDir dir("long-socket-folder");
    const auto folder = dir.path / std::string(60, 'a') / std::string(60, 'b') / "admin";
    std::filesystem::create_directories(folder);
    const auto path = folder / "socket";
    REQUIRE(path.string().size() > 108);

    const FileDescriptor listening = bindUnixListener(path, 0600);
    struct stat info{};
    REQUIRE_EQ(lstat(path.c_str(), &info), 0);
    REQUIRE(S_ISSOCK(info.st_mode));
    REQUIRE_EQ(info.st_mode & 0777, 0600u);

    std::thread server([&] {
        const FileDescriptor connection(accept4(listening.get(), nullptr, nullptr, SOCK_CLOEXEC));
        REQUIRE(connection.get() >= 0);
        std::string buffer;
        const auto line = receiveLine(connection.get(), buffer);
        REQUIRE(line.has_value());
        REQUIRE_EQ(nlohmann::json::parse(*line).value("command", std::string{}), std::string("status"));
        REQUIRE(sendLine(connection.get(), nlohmann::json{{"done", true}}));
    });
    Config config;
    config.socketPath = path;
    const auto reply = ask(config, nlohmann::json{{"command", "status"}}, nullptr);
    server.join();
    REQUIRE(reply.has_value());
    REQUIRE(reply->value("done", false));

    config.socketPath = folder / "absent";
    REQUIRE(!ask(config, nlohmann::json{{"command", "status"}}, nullptr).has_value());

    bool refused = false;
    try {
        const SocketAddress tooLong(folder / std::string(100, 'n'));
    } catch (const std::runtime_error&) {
        refused = true;
    }
    REQUIRE(refused);
}

void testBindUnixListenSocketLinksSecondNameAndToleratesFailure()
{
    const TempDir dir("sandbox-socket-link");
    const auto stateDir = dir.path / "sdscheduler";
    std::filesystem::create_directories(stateDir);
    const auto mainPath = stateDir / "socket";
    const auto sandboxDir = stateDir / "sandbox";
    const auto secondPath = sandboxDir / "socket";

    const auto connectAndAccept = [](const std::filesystem::path& connectPath, int listenFd) {
        const FileDescriptor client(socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0));
        REQUIRE(client.get() >= 0);
        REQUIRE_EQ(connectUnixSocket(client.get(), connectPath), 0);
        const FileDescriptor accepted(accept4(listenFd, nullptr, nullptr, SOCK_CLOEXEC));
        REQUIRE(accepted.get() >= 0);
    };

    const FileDescriptor firstListening(
        bindUnixListenSocket(mainPath, "Cannot remove ", "Cannot listen ", secondPath));
    struct stat mainInfo{};
    struct stat secondInfo{};
    struct stat dirInfo{};
    REQUIRE_EQ(lstat(mainPath.c_str(), &mainInfo), 0);
    REQUIRE_EQ(lstat(secondPath.c_str(), &secondInfo), 0);
    REQUIRE_EQ(lstat(sandboxDir.c_str(), &dirInfo), 0);
    REQUIRE(S_ISSOCK(mainInfo.st_mode));
    REQUIRE(S_ISSOCK(secondInfo.st_mode));
    REQUIRE_EQ(mainInfo.st_dev, secondInfo.st_dev);
    REQUIRE_EQ(mainInfo.st_ino, secondInfo.st_ino);
    REQUIRE_EQ(mainInfo.st_mode & 0777, 0600u);
    REQUIRE_EQ(secondInfo.st_mode & 0777, 0600u);
    REQUIRE(S_ISDIR(dirInfo.st_mode));
    REQUIRE_EQ(dirInfo.st_mode & 0777, 0700u);
    connectAndAccept(secondPath, firstListening.get());

    // A later start binds a new socket at the same paths and refreshes the second name to point at it.
    const FileDescriptor secondListening(
        bindUnixListenSocket(mainPath, "Cannot remove ", "Cannot listen ", secondPath));
    struct stat nextMainInfo{};
    struct stat nextSecondInfo{};
    REQUIRE_EQ(lstat(mainPath.c_str(), &nextMainInfo), 0);
    REQUIRE_EQ(lstat(secondPath.c_str(), &nextSecondInfo), 0);
    REQUIRE_EQ(nextMainInfo.st_dev, nextSecondInfo.st_dev);
    REQUIRE_EQ(nextMainInfo.st_ino, nextSecondInfo.st_ino);
    REQUIRE(nextMainInfo.st_ino != mainInfo.st_ino);
    connectAndAccept(secondPath, secondListening.get());

    // When the second name's parent cannot be a folder, the main socket still listens and no second name is made.
    const auto fileAsFolder = dir.path / "not-a-folder";
    writeFile(fileAsFolder, "regular file\n");
    const auto thirdMain = dir.path / "third-socket";
    const auto blockedSecond = fileAsFolder / "socket";
    const FileDescriptor thirdListening(
        bindUnixListenSocket(thirdMain, "Cannot remove ", "Cannot listen ", blockedSecond));
    connectAndAccept(thirdMain, thirdListening.get());
    struct stat blockedInfo{};
    REQUIRE(lstat(blockedSecond.c_str(), &blockedInfo) != 0);
}

void testRealDualSocketNdjsonE2eContract()
{
    SimulatedServiceFixture f("dual-sock-e2e", Clock::now());
    const auto proofDir = f.root / "proofs";
    const auto runtimeDir = f.root / "rt";
    const auto adminDir = runtimeDir / "admin";
    std::filesystem::create_directories(proofDir);
    std::filesystem::create_directories(adminDir);
    REQUIRE_EQ(chmod(adminDir.c_str(), 0700), 0);

    const auto pubSock = runtimeDir / "socket";
    const auto admSock = adminDir / "sdscheduler-admin.sock";
    const FileDescriptor pubListen = bindUnixListener(pubSock, 0600);
    const FileDescriptor admListen = bindUnixListener(admSock, 0600);

    f.config.sharedProofDir = proofDir;
    f.config.socketPath = pubSock;
    f.config.adminSocketPath = admSock;
    f.addRunner("local", RunnerOpts{}.cpu(4.0f, 8, 80.0f).ram(8'000 * mib, 16'000 * mib).slice(8.0));
    f.start();

    std::atomic<bool> stopLoop{false};
    std::thread loopThread([&] {
        while (!stopLoop.load(std::memory_order_relaxed)) {
            if (!f.service->stepForTest()) {
                break;
            }
            std::unique_lock lk(f.wakeup->mutex);
            f.wakeup->changed.wait_for(lk, std::chrono::milliseconds(10));
        }
    });

    auto rpcOverUnix = [](const std::filesystem::path& path, const std::string& rawLine) -> nlohmann::json {
        const FileDescriptor fd(socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0));
        REQUIRE(fd.get() >= 0);
        REQUIRE_EQ(connectUnixSocket(fd.get(), path), 0);
        const std::string line = rawLine + "\n";
        REQUIRE_EQ(write(fd.get(), line.data(), line.size()), static_cast<ssize_t>(line.size()));
        std::string buf;
        const auto reply = receiveLine(fd.get(), buf);
        REQUIRE(reply.has_value());
        return nlohmann::json::parse(*reply);
    };

    Connections connections;
    {
        const Acceptor pubAcc(pubListen.get(), *f.service, connections, false);
        const Acceptor admAcc(admListen.get(), *f.service, connections, true);

        const auto st = rpcOverUnix(pubSock, R"({"command":"status"})");
        REQUIRE(st.value("done", false));
        const auto feats = st.at("features").get<std::vector<std::string>>();
        for (const char* expected : {"proof_store_owner", "admin_socket", "job_telemetry", "server_plan"}) {
            REQUIRE(std::find(feats.begin(), feats.end(), expected) != feats.end());
        }

        const auto badJson = rpcOverUnix(pubSock, "{broken");
        REQUIRE(badJson.contains("error"));

        const std::string fakeKey(64, 'a');
        const std::string fakeCommit(40, 'b');
        const std::string signPayload = nlohmann::json{
            {"command", "sign-off-flake"},
            {"key", fakeKey},
            {"job", "tests-x"},
            {"path", "x.rs"},
            {"commit", fakeCommit},
        }.dump();
        const auto denied = rpcOverUnix(pubSock, signPayload);
        REQUIRE(denied.contains("error"));
        const auto allowed = rpcOverUnix(admSock, signPayload);
        REQUIRE(allowed.value("done", false));
        REQUIRE(allowed.value("signed_off", false));

        const auto q = rpcOverUnix(pubSock, nlohmann::json{{"command", "flake-status"}, {"key", fakeKey}}.dump());
        REQUIRE(q.value("done", false));
        REQUIRE_EQ(q.at("passes").get<std::size_t>(), static_cast<std::size_t>(ProofStore::flakeRequiredRuns));

        struct stat stDir{}, stSock{};
        REQUIRE_EQ(stat(adminDir.c_str(), &stDir), 0);
        REQUIRE_EQ(stat(admSock.c_str(), &stSock), 0);
        REQUIRE_EQ(stDir.st_mode & 0777, mode_t{0700});
        REQUIRE_EQ(stSock.st_mode & 0777, mode_t{0600});
    }
    connections.closeAll();
    stopLoop.store(true, std::memory_order_relaxed);
    f.wakeup->changed.notify_all();
    loopThread.join();
}

void testZeroTestGuardAndCapabilityReceiptsE2e()
{
    REQUIRE(isExecutingKind("tests"));
    REQUIRE(isExecutingKind("vm"));
    REQUIRE(!isExecutingKind("check"));
    REQUIRE(!isExecutingKind("build"));
    REQUIRE(!isExecutingKind("format"));

    const auto emptySummary = countExecutedChecks("");
    REQUIRE_EQ(emptySummary.executedChecks, std::size_t{0});
    const auto skipOnlySummary = countExecutedChecks(
        R"({"event":"start","key":"k1","check":"root:pkg::sk"})" "\n"
        R"({"event":"finish","key":"k1","outcome":"skipped"})" "\n");
    REQUIRE_EQ(skipOnlySummary.executedChecks, std::size_t{0});
    REQUIRE_EQ(skipOnlySummary.skippedChecks, std::size_t{1});

    const std::string keyHex = randomHexBytes(32);
    std::string rawKey;
    rawKey.reserve(32);
    for (std::size_t i = 0; i < 64; i += 2) {
        const auto byte = static_cast<unsigned char>(std::stoul(keyHex.substr(i, 2), nullptr, 16));
        rawKey.push_back(static_cast<char>(byte));
    }
    const std::string ctxJson = R"({"host_absent":{"vulkan-icd":"no vulkan ICD"},"guest_absent":{}})";
    const std::string goodPayload =
        R"({"capability":"vulkan-icd","reason":"absent","requires":"vulkan","test":"root:gpu::vk_test"})";
    const std::string goodSig = hmacSha256Hex(rawKey, goodPayload);
    const std::string badPayload =
        R"({"capability":"kvm","reason":"absent","requires":"kvm","test":"root:gpu::kvm_test"})";
    const std::string badSig = hmacSha256Hex(rawKey, badPayload);

    const auto okRes = verifyCapabilityReceipts(
        "Capability receipt: " + goodSig + " " + goodPayload + "\n"
        "Capability receipt: " + std::string(64, '0') + " " + badPayload + "\n",
        keyHex, ctxJson);
    REQUIRE(okRes.inconsistentError.empty());
    REQUIRE_EQ(okRes.skips.size(), std::size_t{1});
    REQUIRE_EQ(okRes.skips[0].capability, "vulkan-icd");

    const auto mismatchRes = verifyCapabilityReceipts(
        "Capability receipt: " + badSig + " " + badPayload + "\n",
        keyHex, ctxJson);
    REQUIRE(!mismatchRes.inconsistentError.empty());
}

void testServiceNeverRunsTheRustupStandIn()
{
    // The stand-in marks that it ran before it answers, so a reply that follows a probe through it always finds the
    // mark: nothing here waits.
    TempDir marker("rustup-stand-in");
    const auto ran = marker.path / "ran";
    const auto standIn = marker.path / "rustup";
    writeFile(standIn, "#!/bin/sh\n: > \"$(dirname -- \"$0\")/ran\"\n"
                       "printf 'rustc 1.0.0 (stand-in)\\ncommit-hash: 0000000000000000000000000000000000000000\\n'\n");
    REQUIRE_EQ(chmod(standIn.c_str(), 0755), 0);
    // Set before the service starts and restored only after it is gone, so no thread reads it while it changes.
    const ScopedEnv variable("SDSCHEDULER_RUSTUP_FOR_TESTS", standIn.string());
    SimulatedServiceFixture f("rustup-stand-in", Clock::now());
    const auto repo = f.root / "repo";
    const auto proofDir = f.root / "proofs";
    std::filesystem::create_directories(proofDir);
    const auto commits = writePlanIpcRepository(repo);
    const auto& baseCommit = commits.first;
    f.config.sharedProofDir = proofDir;
    f.addRunner("local", RunnerOpts{}.cpu(4.0f, 8, 80.0f).ram(8'000 * mib, 16'000 * mib).slice(8.0));
    f.start();

    for (const auto* command : {"plan", "flake-plan"}) {
        const auto reply = f.service->commandForTest({
            {"command", command},
            {"worktree", repo.string()},
            {"base", baseCommit},
        });
        if (reply.contains("error")) {
            throw TestFailure(std::string(command) + " failed: " + reply.dump());
        }
        if (std::filesystem::exists(ran)) {
            throw TestFailure(std::string("the service's ") + command + " ran the rustup stand-in");
        }
    }
    SelectionOptions submitted;
    const nlohmann::json submit{{"command", "submit"}, {"worktree", repo.string()}, {"base", baseCommit},
                                {"mode", "pending"}};
    REQUIRE(!parseSubmitSelection(submit, submitted).has_value());
    REQUIRE(submitted.rustupForTests.empty());

    // The offline commands' way: the tree reaches the probe, and the variable is set.
    SelectionOptions offline;
    offline.rustupForTests = rustupForTestsFromEnvironment();
    planPendingJobs(baseCommit, repo.string(), {}, {}, offline);
    REQUIRE(std::filesystem::exists(ran));
}

void testCompiledRustupCandidatesMatchTheSelectorFile()
{
    const char* root = std::getenv("SDSCHEDULER_TESTS_REPOSITORY_ROOT");
    if (root == nullptr || root[0] == '\0') {
        throw TestFailure(
            "SDSCHEDULER_TESTS_REPOSITORY_ROOT is not set: run the tests through scripts/sdscheduler-tests.sh");
    }
    const auto document =
        nlohmann::json::parse(readFile(std::filesystem::path(root) / "config" / "rustup-selector.json"));
    REQUIRE_EQ(document.at("schema").get<int>(), 1);
    std::vector<std::pair<std::string, std::string>> listed;
    for (const auto& candidate : document.at("candidates")) {
        listed.emplace_back(candidate.at("path").get<std::string>(), candidate.value("argv0", std::string{}));
    }
    std::vector<std::pair<std::string, std::string>> compiled;
    for (const auto& candidate : systemRustupCandidates()) {
        compiled.emplace_back(candidate.path, candidate.argv0);
    }
    if (compiled != listed) {
        throw TestFailure("SDScheduler's compiled rustup list differs from config/rustup-selector.json: " +
                          document.at("candidates").dump());
    }
}

void testBinaryIdentityReadOnlyRevisionZeroCopyAndWaitReasons()
{
    SimulatedServiceFixture f("perf-wait", Clock::time_point{std::chrono::seconds(5000)});

    // 1. RunnerCapabilities with 3,000+ installed packages: zero-copy capabilitiesPtr
    // makes thousands of runnerEligibilityBlocker checks finish in milliseconds.
    auto localCaps = makeTestCaps(true);
    localCaps.hostProfile = "ubuntu-24.04";
    localCaps.packageBackend = "dpkg";
    for (int i = 0; i < 3000; ++i) {
        localCaps.installedPackages.emplace("pkg-" + std::to_string(i), "1.0-" + std::to_string(i));
    }

    auto localRaw = makeResources(1.0f, 8, 30'000 * mib, 32'000 * mib, 50'000 * mib);
    auto remoteRaw = makeResources(4.0f, 8, 28'000 * mib, 32'000 * mib, 50'000 * mib);
    remoteRaw.countedUsage["existing-run"].cpu = 4.0;
    remoteRaw.countedUsage["existing-run"].ram = 4'000 * mib;

    f.addRunnerWithResources("local", {"/disk"}, 100.0f, localRaw, RunnerOpts{}.withCaps(localCaps).slice(8.0).sampleAt({}, {}));
    f.addRunnerWithResources("remote-box", {"/rdisk"}, 100.0f, remoteRaw, RunnerOpts{}.withCaps(localCaps).slice(8.0).sampleAt({}, {}).configOnly());
    f.addJob("local-only-job").localOnly = true;
    f.addJob("heavy-mem-job");
    f.start();
    f.recordRun("local-only-job", "local", 4.0, 10.0, 2'000 * mib, 1'000 * mib, 100 * mib);
    f.recordRun("heavy-mem-job", "remote-box", 2.0, 10.0, 12'000 * mib, 4'000 * mib, 100 * mib);

    const auto p1 = f.scheduler.capabilitiesPtr("local");
    const auto p2 = f.scheduler.capabilitiesPtr("local");
    REQUIRE(p1 != nullptr);
    REQUIRE(p1.get() == p2.get());
    REQUIRE_EQ(p1->installedPackages.size(), std::size_t{3000});

    // 2. When live free RAM (28 GiB) >= peak need (12 GiB) but running job reserves 20 GiB additional peak,
    // wait code must be "memory_reserved" (not "memory").
    Run existingRun{"existing-run", "heavy-mem-job", "sds-run-existing.service", "/rdisk", "ext4:1",
                    RunEstimate{4.0, 24'000 * mib, 8'000 * mib, std::nullopt, 60.0},
                    f.simNow + std::chrono::seconds(60), makeKey(1), false, 1, {}};
    ActiveRunsByRunner activeRuns;
    activeRuns["remote-box"] = {existingRun};
    std::deque<QueueItem> memQueue{QueueItem{"heavy-mem-job", makeKey(2), true, true, {}}};
    const auto memDec = f.scheduler.determineLaunchTargets(
        memQueue, {}, activeRuns, "ext4:1", "remote-box", nullptr, nullptr, 0, nullptr, std::nullopt, f.simNow);
    REQUIRE(memDec.empty());
    REQUIRE_EQ(memQueue.size(), std::size_t{1});
    REQUIRE_EQ(memQueue[0].waitReasons.at("remote-box").code, "memory_reserved");
    REQUIRE(memQueue[0].waitReasons.at("remote-box").reason.find("reserved for running jobs") != std::string::npos);

    const auto st0 = f.service->commandForTest({{"command", "status"}});
    REQUIRE(st0.contains("binary_sha256"));
    const auto binSha = st0.at("binary_sha256").get<std::string>();
    REQUIRE_EQ(binSha.size(), std::size_t{64});
    const auto& feats = st0.at("features");
    REQUIRE(std::find(feats.begin(), feats.end(), "binary_identity") != feats.end());
    const auto rev0 = st0.at("revision").get<std::uint64_t>();

    auto req = f.makeReq(".", {QueueItem{"local-only-job", makeKey(3), true, true, {}}});
    req->worktree = f.root.string();
    req->base = std::string(40, '1');
    req->home = "remote-box";
    req->workspaces["remote-box"] = Workspace::makeSimulatedForTest("remote-box", f.root);
    req->workspaces["local"] = Workspace::makeSimulatedForTest("local", f.root);
    const auto subReply = f.service->submitPreparedForTest(req);
    REQUIRE(subReply.at("done").get<bool>());
    f.service->stepForTest();

    const auto st1 = f.service->commandForTest({{"command", "status"}});
    REQUIRE_EQ(st1.at("active").size(), std::size_t{1});
    const auto& wr = st1.at("active")[0].at("wait_reasons").at("local-only-job");
    // Primary wait code must come from eligible local ("cpu"), never remote-box's "capability".
    REQUIRE_EQ(wr.at("code").get<std::string>(), "cpu");

    // Repeated read-only `status` commands through the real Service::run() event loop must not bump revision.
    const auto revAfterPlan = st1.at("revision").get<std::uint64_t>();
    REQUIRE(revAfterPlan > rev0);
    {
        ScopedServiceLoop loop(*f.service);
        const auto stLoop1 = f.service->answer({{"command", "status"}}, nullptr);
        const auto stLoop2 = f.service->answer({{"command", "status"}}, nullptr);
        const auto stLoop3 = f.service->answer({{"command", "status"}}, nullptr);
        REQUIRE_EQ(stLoop2.at("revision").get<std::uint64_t>(), stLoop1.at("revision").get<std::uint64_t>());
        REQUIRE_EQ(stLoop3.at("revision").get<std::uint64_t>(), stLoop1.at("revision").get<std::uint64_t>());
        loop.drain();
    }

    // Multi-dependency fan-in job (e.g. build-runtime with 19 component builds): when helper
    // `local` would rebuild missing LocalBuildOutput prerequisites longer than the job takes on
    // `request.home`, queueExtraBuild must not launch wasted "worth" or "on luck" extra builds.
    TestCases fanInCases;
    for (const char* id : {"comp-a", "comp-b", "comp-c", "compose-runtime"}) {
        fanInCases[id] = TestCase{{}, id, "build", "true", ""};
    }
    f.scheduler.addTestCases(fanInCases);
    for (const char* id : {"comp-a", "comp-b", "comp-c"}) {
        f.recordRun(id, "local", 1.0, 10.0, 200 * mib, 100 * mib, 10 * mib);
    }
    f.recordRun("compose-runtime", "remote-box", 1.0, 12.0, 200 * mib, 100 * mib, 10 * mib);

    std::vector<std::pair<std::string, std::string>> fanLaunches;
    auto fanWakeup = std::make_shared<ExecutionWakeup>();
    Service fanService(f.config, f.runnerConfigs, f.scheduler, f.slices, fanWakeup);
    auto fanHooks = f.defaultHooks();
    fanHooks.startRun = [&](const Request&, const Decision& d, const TestCase& tc) {
        fanLaunches.emplace_back(d.runnerId, tc.id);
    };
    fanService.setHooksForTest(std::move(fanHooks));

    auto fanReq = makePreparedRequest(f.root, fanInCases);
    fanReq->base = std::string(40, '2');
    fanReq->home = "remote-box";
    fanReq->workspaces["remote-box"] = Workspace::makeSimulatedForTest("remote-box", f.root);
    fanReq->workspaces["local"] = Workspace::makeSimulatedForTest("local", f.root);
    QueueItem ca{"comp-a", makeKey(11), false, false, {}};
    QueueItem cb{"comp-b", makeKey(12), false, false, {}};
    QueueItem cc{"comp-c", makeKey(13), false, false, {}};
    cc.onlyOn = "remote-box";
    QueueItem cr{"compose-runtime", makeKey(14), false, false,
                 {{makeKey(11), DependencyRequirement::LocalBuildOutput},
                  {makeKey(12), DependencyRequirement::LocalBuildOutput},
                  {makeKey(13), DependencyRequirement::LocalBuildOutput}}};
    fanReq->selected["comp-a"] = ca;
    fanReq->selected["comp-b"] = cb;
    fanReq->jobs["comp-a"] = RequestJob{};
    fanReq->jobs["comp-b"] = RequestJob{};
    fanReq->completed["remote-box"].insert(makeKey(11));
    fanReq->completed["remote-box"].insert(makeKey(12));
    enqueueRequestItem(*fanReq, cc);
    enqueueRequestItem(*fanReq, cr);
    const auto fanSub = fanService.submitPreparedForTest(fanReq);
    REQUIRE(fanSub.at("done").get<bool>());
    fanService.stepForTest();
    REQUIRE(!fanLaunches.empty());
    for (const auto& [runner, job] : fanLaunches) {
        REQUIRE(runner != "local");
        (void)job;
    }
}

void testWarmBuildRunnerAffinity()
{
    SimulatedServiceFixture f("warm-build-affinity", Clock::time_point{std::chrono::seconds(7000)}, 4);
    auto caps = makeTestCaps(true);
    caps.hostProfile = "ubuntu-24.04";
    caps.packageBackend = "dpkg";

    f.addRunnerWithResources("local", {"/disk"}, 100.0f, makeResources(8.0f, 8, 30'000 * mib, 32'000 * mib, 50'000 * mib, "/disk", "ext4:1"), RunnerOpts{}.withCaps(caps).slice(8.0).sampleAt({}, {}));
    f.addRunnerWithResources("remote-box", {"/rdisk"}, 100.0f, makeResources(8.0f, 8, 30'000 * mib, 32'000 * mib, 50'000 * mib, "/rdisk", "ext4:2"), RunnerOpts{}.withCaps(caps).slice(8.0).sampleAt({}, {}).configOnly());
    f.addJob("build-rust-root-no-default-features", "build");
    f.addJob("build-cold-a", "build");
    f.addJob("build-cold-b", "build");
    f.addJob("host-preflight", "check");
    f.start();
    f.recordRunOnAll("build-rust-root-no-default-features", 2.0, 40.0, 1'000 * mib, 500 * mib, 50 * mib);
    f.recordRun("build-cold-a", "local", 2.0, 60.0, 1'000 * mib, 500 * mib, 50 * mib);
    f.recordRun("build-cold-b", "local", 2.0, 60.0, 1'000 * mib, 500 * mib, 50 * mib);
    f.recordRun("host-preflight", "local", 1.0, 1.0, 100 * mib, 50 * mib, 10 * mib);

    const auto warmKey = makeKey(401);
    const auto makeReq = [&](const std::string& baseFill, std::vector<QueueItem> items) {
        auto r = makePreparedRequest(f.root, f.cases, std::move(items));
        r->base = std::string(40, baseFill[0]);
        return r;
    };

    auto req1 = makeReq("1", {QueueItem{"build-rust-root-no-default-features", warmKey, false, false, {}}});
    req1->excludedRunners.insert("remote-box");
    REQUIRE(f.service->submitPreparedForTest(req1).at("done").get<bool>());
    f.service->stepForTest();
    REQUIRE_EQ(f.started.size(), std::size_t{1});
    REQUIRE_EQ(f.started[0].runnerId, "local");
    f.completeOk(f.started[0].run.id, 2.0);
    f.service->stepForTest();
    f.started.clear();

    // 2. Subsequent homeless request (e.g. Merge Manager) with the same warmKey build + host-preflight:
    // must choose `local` as home ahead of `remote-box` to reuse the warm checked-test cache.
    auto req2 = makeReq("2", {
        QueueItem{"build-rust-root-no-default-features", warmKey, false, false, {}},
        QueueItem{"host-preflight", makeKey(402), false, false, {{warmKey, DependencyRequirement::LocalBuildOutput}}},
    });
    REQUIRE(f.service->submitPreparedForTest(req2).at("done").get<bool>());
    f.service->stepForTest();
    REQUIRE(!f.started.empty());
    REQUIRE_EQ(f.started[0].runnerId, "local");
    REQUIRE(req2->home.has_value());
    REQUIRE_EQ(*req2->home, "local");
    f.completeOk(f.started[0].run.id, 2.0);
    f.service->stepForTest();
    REQUIRE_EQ(f.started.size(), std::size_t{2});
    REQUIRE_EQ(f.started[1].runnerId, "local");
    f.completeOk(f.started[1].run.id, 0.1);
    f.service->stepForTest();
    f.started.clear();

    // 3. A mostly-cold homeless request (120 s cold builds vs 40 s warm build on local) must stay remote-first.
    auto req3 = makeReq("3", {
        QueueItem{"build-cold-a", makeKey(403), false, false, {}},
        QueueItem{"build-cold-b", makeKey(404), false, false, {}},
        QueueItem{"build-rust-root-no-default-features", warmKey, false, false, {}},
    });
    REQUIRE(f.service->submitPreparedForTest(req3).at("done").get<bool>());
    f.service->stepForTest();
    REQUIRE(!f.started.empty());
    REQUIRE_EQ(f.started[0].runnerId, "remote-box");
    REQUIRE(req3->home.has_value());
    REQUIRE_EQ(*req3->home, "remote-box");
}

void testReadLogRemoteFallbackAtomicMirrorAndRetention()
{
    std::map<std::string, std::string> remoteLogBodies;
    SimulatedServiceFixture f("logging-and-read-log", Clock::time_point{std::chrono::seconds(8000)}, 4);
    auto caps = makeTestCaps(true);
    caps.hostProfile = "ubuntu-24.04";
    caps.packageBackend = "dpkg";

    f.addRunnerWithResources("local", {"/disk"}, 100.0f, makeResources(8.0f, 8, 30'000 * mib, 32'000 * mib, 50'000 * mib, "/disk", "ext4:1"), RunnerOpts{}.withCaps(caps).slice(8.0).sampleAt({}, {}));
    f.addRunnerWithResources("remote-box", {"/rdisk"}, 100.0f, makeResources(8.0f, 8, 30'000 * mib, 32'000 * mib, 50'000 * mib, "/rdisk", "ext4:2"), RunnerOpts{}.withCaps(caps).slice(8.0).sampleAt({}, {}).configOnly());
    f.addJob("remote-pass-job", "tests");
    f.addJob("remote-fail-empty", "check");
    f.addJob("remote-fail-clippy", "check");
    f.addJob("remote-fail-huge", "check");
    f.start({}, false);
    for (const auto& [id, tc] : f.cases) {
        static_cast<void>(tc);
        f.recordRun(id, "remote-box", 1.0, 5.0, 200 * mib, 100 * mib, 10 * mib);
    }

    auto hooks = f.defaultHooks();
    hooks.prepareWorkspace = [&](const Request&, const std::string& runner, const LocalExecutionDisk&) {
        return Workspace::makeSimulatedForTest(runner, f.root);
    };
    hooks.fetchRemoteLog = [&](const std::string& runner, const std::string& path) -> std::optional<std::string> {
        if (runner != "remote-box") {
            return std::nullopt;
        }
        if (const auto it = remoteLogBodies.find(path); it != remoteLogBodies.end()) {
            return it->second;
        }
        return std::nullopt;
    };
    f.setHooks(std::move(hooks));

    const auto chatWt = f.root / "chat-15-abcdef0123456789abcdef0123456789" / "SeedDesk";
    auto req = makePreparedRequest(chatWt, f.cases, {
        QueueItem{"remote-pass-job", makeKey(501), false, false, {}},
        QueueItem{"remote-fail-empty", makeKey(502), false, false, {}},
        QueueItem{"remote-fail-clippy", makeKey(503), false, false, {}},
    });
    req->base = std::string(40, 'a');
    req->chatId = "abcdef0123456789abcdef0123456789";
    REQUIRE(f.service->submitPreparedForTest(req).at("done").get<bool>());
    f.service->stepForTest();
    REQUIRE_EQ(f.started.size(), std::size_t{3});

    std::map<std::string, Decision> byJob;
    for (const auto& d : f.started) {
        REQUIRE_EQ(d.runnerId, "remote-box");
        byJob[d.run.jobId] = d;
    }

    const auto passLogPath = (f.root / "logs" / (byJob["remote-pass-job"].run.id + ".log")).string();
    remoteLogBodies[passLogPath] = "live remote stdout line 1\nlive remote stdout line 2\n";
    const auto liveReply = f.service->commandForTest(
        {{"command", "read-log"}, {"id", req->id}, {"job", "remote-pass-job"}});
    REQUIRE(liveReply.at("done").get<bool>());
    REQUIRE(liveReply.at("available").get<bool>());
    REQUIRE(liveReply.at("text").get<std::string>().find("live remote stdout line 2") != std::string::npos);

    f.completeOk(byJob["remote-pass-job"].run.id, 1.0);
    {
        const auto emptyLogPath = (f.root / "logs" / (byJob["remote-fail-empty"].run.id + ".log")).string();
        remoteLogBodies[emptyLogPath] = "";
        f.completeFail(byJob["remote-fail-empty"].run.id, 1, "Unit stopped on cancellation", 0.5);
    }
    {
        const auto clippyLogPath = (f.root / "logs" / (byJob["remote-fail-clippy"].run.id + ".log")).string();
        remoteLogBodies[clippyLogPath] = std::string(4096, 'x') + "\nerror[E0425]: cannot find PathBuf\n";
        auto r = makeRunResult(byJob["remote-fail-clippy"].run.id, 101, 2.0);
        r.keptVmArtifacts = "/remote/failed-vm-artifacts/clippy-evidence";
        r.keptVmArtifactFiles = {"evidence/manifest.json", "evidence/sample.wav"};
        f.service->completeRunForTest(r);
    }
    f.service->stepForTest();

    {
        const auto window = f.service->commandForTest(
            {{"command", "read-log"}, {"id", req->id}, {"job", "remote-pass-job"}, {"offset", 26}});
        REQUIRE(window.at("available").get<bool>());
        REQUIRE_EQ(window.at("text").get<std::string>(), std::string("live remote stdout line 2\n"));
        REQUIRE_EQ(window.at("size").get<std::uint64_t>(), std::uint64_t{52});
        REQUIRE_EQ(window.at("next_offset").get<std::uint64_t>(), std::uint64_t{52});
    }

    const auto passedReply = f.service->commandForTest(
        {{"command", "read-log"}, {"id", req->id}, {"job", "remote-pass-job"}});
    REQUIRE(passedReply.at("available").get<bool>());
    REQUIRE(passedReply.at("text").get<std::string>().find("live remote stdout line 1") != std::string::npos);

    // 4. Empty remote failure must not write a 0-byte mirror file into remote-logs/,
    // and read-log falls back to failureLogTail ("Unit stopped on cancellation").
    const auto reqStatus = f.service->commandForTest({{"command", "status"}, {"id", req->id}});
    REQUIRE(reqStatus.at("done").get<bool>());
    std::map<std::string, nlohmann::json> jobEntries;
    for (const auto& entry : reqStatus.at("jobs")) {
        jobEntries[entry.at("id").get<std::string>()] = entry;
    }
    REQUIRE(!jobEntries["remote-fail-empty"].contains("local_log"));
    REQUIRE_EQ(jobEntries["remote-fail-clippy"].at("run_id").get<std::string>(), byJob["remote-fail-clippy"].run.id);
    REQUIRE_EQ(jobEntries["remote-fail-clippy"].at("vm_artifact_files").size(), std::size_t{2});
    const auto mirrorPath = std::filesystem::path(jobEntries["remote-fail-clippy"].at("local_log").get<std::string>());
    REQUIRE(std::filesystem::is_regular_file(mirrorPath));
    REQUIRE(std::filesystem::file_size(mirrorPath) > 0);
    // Windowed reads return the complete local copy, however long, a whole line at a time: windows
    // never exceed max_bytes, end after a newline unless they reach the end, and join to the exact log.
    {
        std::string complete;
        for (int line = 0; line < 400; ++line) {
            complete += "---- test_" + std::to_string(line) + " stdout ---- panicked at fixture.rs\n";
        }
        complete += "test result: FAILED. 0 passed; 400 failed (no final newline)";
        {
            std::ofstream out(mirrorPath, std::ios::binary | std::ios::trunc);
            out << complete;
        }
        std::string joined;
        std::uint64_t offset = 0;
        std::size_t windows = 0;
        for (;;) {
            const auto window = f.service->commandForTest({{"command", "read-log"},
                                                             {"id", req->id},
                                                             {"job", "remote-fail-clippy"},
                                                             {"offset", offset},
                                                             {"max_bytes", 1024}});
            REQUIRE(window.at("available").get<bool>());
            REQUIRE_EQ(window.at("offset").get<std::uint64_t>(), offset);
            REQUIRE_EQ(window.at("size").get<std::uint64_t>(), static_cast<std::uint64_t>(complete.size()));
            const auto text = window.at("text").get<std::string>();
            const auto next = window.at("next_offset").get<std::uint64_t>();
            REQUIRE(text.size() <= 1024);
            REQUIRE_EQ(next, offset + text.size());
            joined += text;
            ++windows;
            if (next >= complete.size()) {
                break;
            }
            REQUIRE(!text.empty() && text.back() == '\n');
            offset = next;
        }
        REQUIRE_EQ(joined, complete);
        REQUIRE(windows > complete.size() / 1024);
        const auto past = f.service->commandForTest({{"command", "read-log"},
                                                     {"id", req->id},
                                                     {"job", "remote-fail-clippy"},
                                                     {"offset", complete.size() + 10}});
        REQUIRE(past.at("text").get<std::string>().empty());
        REQUIRE_EQ(past.at("next_offset").get<std::uint64_t>(), static_cast<std::uint64_t>(complete.size()));
    }
    // A window with no newline in it is returned whole rather than never advancing.
    {
        const auto whole = logRangeFromString(std::string(3000, 'y') + "\n", 0, 1024);
        REQUIRE_EQ(whole.text.size(), std::size_t{1024});
        REQUIRE_EQ(whole.nextOffset, std::uint64_t{1024});
        REQUIRE_EQ(whole.size, std::uint64_t{3001});
    }

    // Respect max_bytes + truncated when clamping fallbackTail (remove mirror file to force fallbackTail path).
    std::filesystem::remove(mirrorPath);
    remoteLogBodies.clear();
    // The stored failure tail never answers a windowed read: it is not the complete log.
    {
        const auto window = f.service->commandForTest(
            {{"command", "read-log"}, {"id", req->id}, {"job", "remote-fail-clippy"}, {"offset", 0}});
        REQUIRE(!window.at("available").get<bool>());
        REQUIRE(window.at("text").get<std::string>().empty());
        REQUIRE(!window.contains("next_offset"));
        REQUIRE(!window.value("unavailable_reason", std::string{}).empty());
    }
    const auto clampedReply = f.service->commandForTest(
        {{"command", "read-log"}, {"id", req->id}, {"job", "remote-fail-clippy"}, {"max_bytes", 1024}});
    REQUIRE(clampedReply.at("available").get<bool>());
    REQUIRE(clampedReply.at("truncated").get<bool>());
    REQUIRE(clampedReply.at("text").get<std::string>().size() <= 1024);
    REQUIRE(clampedReply.at("text").get<std::string>().find("PathBuf") != std::string::npos);

    const auto unavailableReply = f.service->commandForTest(
        {{"command", "read-log"}, {"id", req->id}, {"job", "remote-pass-job"}});
    REQUIRE(!unavailableReply.at("available").get<bool>());
    REQUIRE(!unavailableReply.value("unavailable_reason", std::string{}).empty());

    const auto recentReply = f.service->commandForTest(
        {{"command", "recent-requests"}, {"limit", 16}, {"chat_id", "abcdef0123456789abcdef0123456789"}});
    REQUIRE(recentReply.at("done").get<bool>());
    REQUIRE_EQ(recentReply.at("requests").size(), std::size_t{1});
    REQUIRE_EQ(recentReply.at("requests")[0].at("id").get<std::uint64_t>(), req->id);

    // 7. A truncated local remote-log mirror (>16 MiB remote log) never pretends to start at byte 0:
    // status marks it `local_log_truncated`, tail reads report `truncated: true`, and windowed reads
    // fetch the complete log from the runner (or refuse honestly once the runner file is gone).
    {
        auto hugeReq = makePreparedRequest(chatWt, f.cases, {
            QueueItem{"remote-fail-huge", makeKey(504), false, false, {}},
        });
        hugeReq->base = std::string(40, 'a');
        REQUIRE(f.service->submitPreparedForTest(hugeReq).at("done").get<bool>());
        f.service->stepForTest();
        REQUIRE_EQ(f.started.size(), std::size_t{4});
        const auto& hugeDecision = f.started.back();
        const auto hugeRemotePath = (f.root / "logs" / (hugeDecision.run.id + ".log")).string();
        const std::string fullHuge =
            "FIRST-LINE-BEFORE-MIRROR\n" + std::string(4096, 'm') + "\nCaused by:\n  final line\n";
        remoteLogBodies[hugeRemotePath] = fullHuge;
        const auto truncatedMirror = f.root / "truncated-mirror.log";
        writeFileAtomic(truncatedMirror, "TRUNCATED-MIRROR-TAIL\nCaused by:\n  final line\n");
        auto r = makeRunResult(hugeDecision.run.id, 101, 1.5);
        r.localLog = truncatedMirror;
        r.localLogTruncated = true;
        r.failureLogTail = "Caused by:\n  final line\n";
        f.service->completeRunForTest(r);
        f.service->stepForTest();

        const auto hugeStatus = f.service->commandForTest({{"command", "status"}, {"id", hugeReq->id}});
        REQUIRE_EQ(hugeStatus.at("jobs").size(), std::size_t{1});
        REQUIRE(hugeStatus.at("jobs")[0].value("local_log_truncated", false));

        const auto tailReply = f.service->commandForTest(
            {{"command", "read-log"}, {"id", hugeReq->id}, {"job", "remote-fail-huge"}, {"max_bytes", 65536}});
        REQUIRE(tailReply.at("available").get<bool>());
        REQUIRE(tailReply.at("truncated").get<bool>());
        REQUIRE(tailReply.at("text").get<std::string>().find("TRUNCATED-MIRROR-TAIL") != std::string::npos);

        const auto windowFromRunner = f.service->commandForTest(
            {{"command", "read-log"}, {"id", hugeReq->id}, {"job", "remote-fail-huge"}, {"offset", 0}});
        REQUIRE(windowFromRunner.at("available").get<bool>());
        REQUIRE_EQ(windowFromRunner.at("size").get<std::uint64_t>(), static_cast<std::uint64_t>(fullHuge.size()));
        REQUIRE(windowFromRunner.at("text").get<std::string>().rfind("FIRST-LINE-BEFORE-MIRROR\n", 0) == 0);

        remoteLogBodies.clear();
        const auto windowPruned = f.service->commandForTest(
            {{"command", "read-log"}, {"id", hugeReq->id}, {"job", "remote-fail-huge"}, {"offset", 0}});
        REQUIRE(!windowPruned.at("available").get<bool>());
        REQUIRE(windowPruned.value("unavailable_reason", std::string{}).find("trailing 16 MiB local copy") !=
                std::string::npos);
    }

    // 8. pruneLocalLogFiles keeps the newest file even if larger than maxBytes, and prunes older excess files.
    const auto pruneDir = f.root / "prune-logs";
    std::filesystem::create_directories(pruneDir);
    const auto oldLog = pruneDir / "old.log";
    const auto newLog = pruneDir / "new.log";
    writeFileAtomic(oldLog, std::string(2048, 'a'));
    writeFileAtomic(newLog, std::string(4096, 'b'));
    const auto nowFs = std::filesystem::file_time_type::clock::now();
    std::filesystem::last_write_time(oldLog, nowFs - std::chrono::minutes(10));
    std::filesystem::last_write_time(newLog, nowFs);
    const auto pruned = pruneLocalLogFiles(pruneDir, RetentionPolicy{10, std::chrono::hours{24}, 1024}, nowFs);
    REQUIRE_EQ(pruned.dirsPruned, std::size_t{1});
    REQUIRE(!std::filesystem::exists(oldLog));
    REQUIRE(std::filesystem::exists(newLog));
}

void testExclusiveEasyBackfillHelperDrainAndFallbacks()
{
    TempDir dir("easy-backfill");
    const auto t0 = Clock::time_point{std::chrono::seconds(10'000)};

    // 1. Exclusive EASY-backfilling: while a 1000 s VM runs on a 32-core runner, an exclusive VM job
    //    without history reserves `start = t0 + 1000 s` (not `t0`), so shorter jobs backfill immediately
    //    while jobs finishing past `t0 + 1000 s` wait on `backfill`.
    {
        auto raw = makeResources(31.5f, 32, 54'000 * mib, 60'000 * mib, 100'000 * mib);
        Scheduler sched;
        sched.init(dir.path / "h1", {}, makeManualRunners("local", 100.0f, raw, t0));
        TestCases cases;
        cases["vm-new"] = TestCase{{}, "vm-new", "vm", "true", ""};
        cases["short-a"] = TestCase{{}, "short-a", "tests", "true", ""};
        cases["short-b"] = TestCase{{}, "short-b", "check", "true", ""};
        cases["too-long"] = TestCase{{}, "too-long", "vm", "true", ""};
        sched.addTestCases(cases);
        sched.recordRun("short-a", "local", TestRun{1, 2.0, 512 * mib, 256 * mib, 16 * mib, 30.0, 0});
        sched.recordRun("short-b", "local", TestRun{1, 2.0, 512 * mib, 256 * mib, 16 * mib, 60.0, 0});
        sched.recordRun("too-long", "local", TestRun{1, 2.0, 4'096 * mib, 3'000 * mib, 128 * mib, 1200.0, 0});

        ActiveRunsByRunner active{
            {"local",
             {Run{"vm-active", "vm-chain", "u-vm", "/tmp/disk", "ext4:1",
                  RunEstimate{2.0, 4'700 * mib, 4'700 * mib, 128 * mib, 1000.0, 2.0},
                  t0 + std::chrono::seconds(1000), makeKey(900), false}}}};
        std::deque<QueueItem> queue{
            QueueItem{"vm-new", makeKey(1), false, false, {}},
            QueueItem{"short-a", makeKey(2), false, false, {}},
            QueueItem{"short-b", makeKey(3), false, false, {}},
            QueueItem{"too-long", makeKey(4), false, false, {}},
        };
        std::optional<BackfillReservation> res;
        const auto decs = sched.determineLaunchTargets(
            queue, {}, active, "ext4:1", "local", nullptr, &res, 0, nullptr, std::nullopt, t0);
        REQUIRE(res.has_value());
        REQUIRE(res->start == t0 + std::chrono::seconds(1000));
        REQUIRE_EQ(decs.size(), std::size_t{2});
        REQUIRE_EQ(decs[0].run.jobId, "short-a");
        REQUIRE_EQ(decs[1].run.jobId, "short-b");
        REQUIRE_EQ(queue.size(), std::size_t{2});
        REQUIRE_EQ(queue[0].waitReasons.at("local").code, "exclusive");
        REQUIRE_EQ(queue[1].waitReasons.at("local").code, "backfill");

        // Active exclusive run (unknown expectedEnd) must block non-exclusive packing completely.
        ActiveRunsByRunner activeExcl{
            {"local",
             {Run{"excl-active", "vm-new", "u-ex", "/tmp/disk", "ext4:1",
                  RunEstimate{2.0, 4'096 * mib, 4'096 * mib, std::nullopt, 0.0, 0.0},
                  std::nullopt, makeKey(901), true}}}};
        std::deque<QueueItem> q2{QueueItem{"short-a", makeKey(20), false, false, {}}};
        const auto decsExcl = sched.determineLaunchTargets(
            q2, {}, activeExcl, "ext4:1", "local", nullptr, nullptr, 0, nullptr, std::nullopt, t0);
        REQUIRE(decsExcl.empty());
        REQUIRE_EQ(q2[0].waitReasons.at("local").code, "exclusive");
    }

    // 2. Ad-hoc (`make focused`) runs non-exclusively alongside active runs and respects memoryLimit;
    //    brand-new non-VM jobs (check/tests/build) run in parallel via kind-based fallbacks.
    {
        auto raw = makeResources(16.0f, 16, 32'000 * mib, 32'000 * mib, 100'000 * mib);
        Scheduler sched;
        sched.init(dir.path / "h2", {}, makeManualRunners("local", 100.0f, raw, t0));
        TestCases cases;
        TestCase adHoc{{}, "focused", "check", "true", "", 0, 0, 2'048 * mib};
        adHoc.adHoc = true;
        cases["focused"] = adHoc;
        cases["new-clippy"] = TestCase{{}, "new-clippy", "check", "true", ""};
        cases["new-tests"] = TestCase{{}, "new-tests", "tests", "true", ""};
        sched.addTestCases(cases);

        ActiveRunsByRunner active{
            {"local",
             {Run{"busy-1", "other", "u-1", "/tmp/disk", "ext4:1",
                  RunEstimate{2.0, 1'024 * mib, 1'024 * mib, 16 * mib, 120.0, 0.0},
                  t0 + std::chrono::seconds(120), makeKey(910), false}}}};
        std::deque<QueueItem> queue{
            QueueItem{"focused", makeKey(11), false, false, {}},
            QueueItem{"new-clippy", makeKey(12), false, false, {}},
            QueueItem{"new-tests", makeKey(13), false, false, {}},
        };
        const auto decs = sched.determineLaunchTargets(
            queue, {}, active, "ext4:1", "local", nullptr, nullptr, 0, nullptr, std::nullopt, t0, 1, &cases);
        REQUIRE_EQ(decs.size(), std::size_t{3});
        REQUIRE(!decs[0].run.exclusive);
        REQUIRE_EQ(decs[0].run.estimate.ram_peak, 2'048 * mib);
        REQUIRE(!decs[1].run.exclusive);
        REQUIRE(!decs[2].run.exclusive);
    }

    // 3. Helper runner (`helping && !requiredOnRunner`) with an existing workspace must not plant a drain
    //    reservation on the helper runner, and `bestHomeless` picks the runner draining sooner (46 s vs 1000 s).
    {
        SimulatedServiceFixture f(dir.path, "s3", t0, 4);
        f.addRunner("local", RunnerOpts{}.cpu(16.0f, 16).ram(32'000 * mib).disk(100'000 * mib, "ext4:l", dir.path / "ws-local").slice(16.0));
        f.addRunner("remote-1", RunnerOpts{}.cpu(16.0f, 16).ram(32'000 * mib).disk(100'000 * mib, "ext4:r", dir.path / "ws-remote").slice(16.0).configOnly());
        f.addJob("j-long-rem");
        f.addJob("j-short-loc");
        f.addJob("j-med-loc");
        f.addJob("vm-excl", "vm");
        f.start();
        f.recordRunOnAll("j-long-rem", 2.0, 1000.0, 512 * mib, 256 * mib, 16 * mib);
        f.recordRunOnAll("j-short-loc", 2.0, 46.0, 512 * mib, 256 * mib, 16 * mib);
        f.recordRunOnAll("j-med-loc", 2.0, 200.0, 512 * mib, 256 * mib, 16 * mib);

        auto reqHomeRemote = f.makeReq("wt-1", {
            QueueItem{"j-long-rem", makeKey(301), false, false, {}},
            QueueItem{"vm-excl", makeKey(302), false, false, {}},
        }, "c1");
        reqHomeRemote->home = "remote-1";
        reqHomeRemote->workspaces.emplace("local", Workspace::makeSimulatedForTest("local", dir.path / "pre-local"));
        f.service->submitPreparedForTest(reqHomeRemote);

        auto reqHomeLocal = f.makeReq("wt-2", {
            QueueItem{"j-short-loc", makeKey(303), false, false, {}},
            QueueItem{"j-med-loc", makeKey(304), false, false, {}},
        }, "c2");
        reqHomeLocal->home = "local";
        f.service->submitPreparedForTest(reqHomeLocal);

        f.service->stepForTest();
        const bool medStartedOnLocal = std::any_of(f.started.begin(), f.started.end(), [](const Decision& d) {
            return d.run.jobId == "j-med-loc" && d.runnerId == "local";
        });
        REQUIRE(medStartedOnLocal);

        // Now submit a homeless exclusive VM request in queue c2 while remote-1 is busy for 1000 s and local for 200 s:
        // bestHomeless must choose local (draining at +200 s < +1000 s) as its drain target.
        auto reqHomeless = f.makeReq("wt-3", {QueueItem{"vm-excl", makeKey(305), false, false, {}}}, "c2",
                                     PriorityKey(std::vector<std::int64_t>{0, 100}));
        const auto hSub = f.service->submitPreparedForTest(reqHomeless);
        f.service->stepForTest();
        const auto st = f.service->commandForTest({{"command", "status"}, {"id", hSub.at("id")}});
        REQUIRE_EQ(st.at("jobs").at(0).at("state").get<std::string>(), "waiting");
        // Verify local (not remote-1) received the drain reservation: a 500 s job on local is blocked by
        // backfill (500 > 200), while a 500 s job on remote-1 can still backfill (500 < 1000).
        auto& tc500 = f.addJob("j-500");
        f.scheduler.addTestCases({{"j-500", tc500}});
        f.recordRunOnAll("j-500", 2.0, 500.0, 512 * mib, 256 * mib, 16 * mib);
        auto reqFill = f.makeReq("wt-4", {QueueItem{"j-500", makeKey(306), false, false, {}}}, "c4",
                                 PriorityKey(std::vector<std::int64_t>{0, 100}));
        reqFill->home = "remote-1";
        f.service->submitPreparedForTest(reqFill);
        f.service->stepForTest();
        const bool fillStartedOnRemote = std::any_of(f.started.begin(), f.started.end(), [](const Decision& d) {
            return d.run.jobId == "j-500" && d.runnerId == "remote-1";
        });
        REQUIRE(fillStartedOnRemote);
    }
}

void testWorkConservationFuzzRegression()
{
    ScopedSilenceStreams silence;
    for (const std::uint64_t seed : {9ULL, 56ULL, 545ULL, 604ULL, 730ULL, 1001ULL, 1002ULL, 1003ULL}) {
        const auto st = runScenarioSeed(ScenarioMode::PureWorkConservation, seed, false);
        REQUIRE(st.workConservationChecks > 0);
        REQUIRE(st.runsStarted > 0);
    }
}

void testLongVmMixFuzzRegression()
{
    ScopedSilenceStreams silence;
    for (const std::uint64_t seed : {1709ULL, 2001ULL, 2002ULL, 2003ULL, 2004ULL, 2005ULL}) {
        const auto st = runScenarioSeed(ScenarioMode::PureLongVmMix, seed, false);
        REQUIRE(st.workConservationChecks > 0);
        REQUIRE(st.shortJobsBackfilledDuringLongVm > 0);
    }
}

void testJobCommandReportsFullDiskAsHostCondition()
{
    // Wrapper exit-status write failing with ENOSPC (via /dev/full) after a passing command must
    // exit 78 with "SeedDesk host unusable: " for gate host detection, not status 1 (candidate
    // failure).
    TempDir dir("job-command-full-disk");
    const auto runJob = [&](const std::string& command, const std::filesystem::path& control) {
        // The sandbox runs jobs with LC_ALL=C.UTF-8 (runTest's bwrap arguments); the wrapper reads bash's
        // English error text.
        return runLocal({"/usr/bin/env", "LC_ALL=C.UTF-8", "/usr/bin/bash", "-c", std::string(jobCommandScriptSource()),
                         "sds-job", command, control.string()});
    };
    const auto hostLine = [](const std::string& text) {
        return text.rfind("SeedDesk host unusable: ", 0) == 0 ||
            text.find("\nSeedDesk host unusable: ") != std::string::npos;
    };
    {
        const auto control = dir.path / "recorded";
        std::filesystem::create_directories(control);
        const auto out = runJob("exit 3", control);
        REQUIRE_EQ(out.status, 3);
        REQUIRE(!hostLine(out.errors));
        REQUIRE(std::filesystem::exists(control / "started"));
        std::ifstream recorded(control / "exit-status");
        std::string status;
        std::getline(recorded, status);
        REQUIRE_EQ(status, std::string("3"));
    }
    {
        const auto control = dir.path / "full";
        std::filesystem::create_directories(control);
        std::filesystem::create_symlink("/dev/full", control / "exit-status");
        const auto out = runJob("true", control);
        REQUIRE_EQ(out.status, 78);
        REQUIRE(hostLine(out.errors));
        REQUIRE(out.errors.find("No space left on device") != std::string::npos);
    }
    {
        // Any other failure to record the status stays an ordinary failure: only a full disk is the host's.
        const auto control = dir.path / "unwritable";
        std::filesystem::create_directories(control / "exit-status");
        const auto out = runJob("true", control);
        REQUIRE_EQ(out.status, 1);
        REQUIRE(!hostLine(out.errors));
    }
}

void testJobsStartInsideTheAbstractSocketScope()
{
    // Whatever the kind, a job's unit is the user-namespace prefix, then the helper, and the sandbox is what it
    // becomes. The helper sets no_new_privs, so the prefix comes before it. A fake
    // python3 stands in for the lease holder, the only interpreter executeRun looks up on PATH, and records the
    // systemd-run command line it was given.
    REQUIRE(jobAbstractSocketScopeSource().find('$') == std::string_view::npos);
    TempDir dir("job-abstract-scope-unit");
    const auto binDir = dir.path / "bin";
    const auto recorded = dir.path / "argv";
    writeFile(binDir / "python3", "#!/bin/sh\nprintf '%s\\0' \"$@\" > \"$SDS_TEST_ARGV\"\n");
    chmod((binDir / "python3").c_str(), 0755);
    const char* oldPath = std::getenv("PATH");
    const ScopedEnv pathEnv("PATH", binDir.string() + ":" + (oldPath ? oldPath : "/usr/bin:/bin"));
    const ScopedEnv argvEnv("SDS_TEST_ARGV", recorded.string());
    const auto slice = CpuSlice::makeManualForTest(4.0);
    const auto workspace = Workspace::makeSimulatedForTest("local", dir.path / "ws");
    std::filesystem::create_directories(workspace->logs());
    std::filesystem::create_directories(workspace->leases());
    for (const auto& [kind, first] : {std::pair<std::string, std::string>{"tests", "/bin/sh"},
                                      std::pair<std::string, std::string>{"check", "/usr/bin/bwrap"}}) {
        std::filesystem::remove(recorded);
        Decision decision;
        decision.runnerId = "local";
        decision.run.id = "run-" + kind;
        decision.run.jobId = "job-" + kind;
        decision.run.systemdName = "sds-run-test-" + kind + ".service";
        TestCase testCase{{}, "job-" + kind, kind, "true", ""};
        executeRun(decision, testCase, *workspace, *slice, std::chrono::seconds(60),
                   []() -> std::optional<RunUsage> { return std::nullopt; });
        std::vector<std::string> arguments;
        std::istringstream lines(readFile(recorded));
        for (std::string argument; std::getline(lines, argument, '\0');) {
            arguments.push_back(argument);
        }
        const auto systemdRun = std::find(arguments.begin(), arguments.end(), "/usr/bin/systemd-run");
        REQUIRE(systemdRun != arguments.end());
        const auto unit = std::find(systemdRun, arguments.end(), "--");
        REQUIRE(unit != arguments.end());
        // systemd turns each `$$` back into `$`.
        std::vector<std::string> prefix;
        for (const auto& word : userNamespacePrefix()) {
            prefix.push_back(escapeSystemdExecArg(word));
        }
        const auto words = static_cast<std::ptrdiff_t>(prefix.size());
        REQUIRE(std::distance(unit, arguments.end()) > words + 5);
        REQUIRE(std::equal(prefix.begin(), prefix.end(), unit + 1));
        const auto helper = unit + words;
        REQUIRE_EQ(helper[1], std::string("/usr/bin/python3"));
        REQUIRE_EQ(helper[2], std::string("-I"));
        REQUIRE_EQ(helper[3], std::string("-c"));
        REQUIRE_EQ(helper[4], std::string(jobAbstractSocketScopeSource()));
        REQUIRE_EQ(helper[5], first);
    }
}

// `executeRun` with a fake python3, the lease holder and the only interpreter it looks up on PATH, which records the
// systemd-run command line it was given instead of starting anything. Each run's arguments are read back as the
// job's machine would get them, with systemd's `$$` turned back into `$`.
struct RecordedJobCommands
{
    TempDir dir;
    std::filesystem::path recorded;
    std::unique_ptr<ScopedEnv> pathEnv;
    std::unique_ptr<ScopedEnv> argvEnv;
    std::unique_ptr<CpuSlice> slice;
    std::shared_ptr<Workspace> workspace;

    explicit RecordedJobCommands(std::string_view label) : dir(label), recorded(dir.path / "argv")
    {
        const auto binDir = dir.path / "bin";
        writeFile(binDir / "python3", "#!/bin/sh\nprintf '%s\\0' \"$@\" > \"$SDS_TEST_ARGV\"\n");
        chmod((binDir / "python3").c_str(), 0755);
        const char* oldPath = std::getenv("PATH");
        pathEnv = std::make_unique<ScopedEnv>("PATH", binDir.string() + ":" + (oldPath ? oldPath : "/usr/bin:/bin"));
        argvEnv = std::make_unique<ScopedEnv>("SDS_TEST_ARGV", recorded.string());
        slice = CpuSlice::makeManualForTest(4.0);
        workspace = Workspace::makeSimulatedForTest("local", dir.path / "ws");
        std::filesystem::create_directories(workspace->logs());
        std::filesystem::create_directories(workspace->leases());
    }

    std::vector<std::string> run(const std::string& kind, const std::string& runId)
    {
        std::filesystem::remove(recorded);
        Decision decision;
        decision.runnerId = "local";
        decision.run.id = runId;
        decision.run.jobId = "job-" + kind;
        decision.run.systemdName = "sds-run-test-" + runId + ".service";
        TestCase testCase{{}, "job-" + kind, kind, "true", ""};
        const auto result = executeRun(decision, testCase, *workspace, *slice, std::chrono::seconds(60),
                                       []() -> std::optional<RunUsage> { return std::nullopt; });
        if (!std::filesystem::exists(recorded)) {
            throw TestFailure(runId + ": no job command was recorded: " + result.error);
        }
        std::vector<std::string> arguments;
        std::istringstream lines(readFile(recorded));
        for (std::string argument; std::getline(lines, argument, '\0');) {
            std::string unescaped;
            for (std::size_t i = 0; i < argument.size(); ++i) {
                unescaped.push_back(argument[i]);
                if (argument[i] == '$' && i + 1 < argument.size() && argument[i + 1] == '$') {
                    ++i;
                }
            }
            arguments.push_back(std::move(unescaped));
        }
        return arguments;
    }

    static std::vector<std::string> bubblewrapArguments(const std::vector<std::string>& arguments)
    {
        const auto first = std::find(arguments.begin(), arguments.end(), std::string("--unshare-user"));
        REQUIRE(first != arguments.end());
        return {first, std::find(first, arguments.end(), std::string("--"))};
    }

    static bool contains(const std::vector<std::string>& arguments, std::initializer_list<std::string_view> run)
    {
        const std::vector<std::string> wanted(run.begin(), run.end());
        return std::search(arguments.begin(), arguments.end(), wanted.begin(), wanted.end()) != arguments.end();
    }
};

void testUserNamespacePrefixKeepsTheCommandsProcess()
{
    const char* root = std::getenv("SDSCHEDULER_TESTS_REPOSITORY_ROOT");
    if (root == nullptr || root[0] == '\0') {
        throw TestFailure(
            "SDSCHEDULER_TESTS_REPOSITORY_ROOT is not set: run the tests through scripts/sdscheduler-tests.sh");
    }
    std::istringstream locations(readFile(std::filesystem::path(root) / "src" / "locations.conf"));
    std::string published;
    constexpr std::string_view name = "USER_NAMESPACE_EXEC=";
    for (std::string line; std::getline(locations, line);) {
        if (line.rfind(name, 0) == 0) {
            published = line.substr(name.size());
        }
    }
    REQUIRE_EQ(published, std::string(userNamespaceEntry));

    // The same process reaches the command through an entry and without one, with its arguments, input, descriptor 3
    // and exit status.
    TempDir dir("user-namespace-prefix");
    const auto entry = dir.path / "entry with space";
    const auto held = dir.path / "held";
    std::filesystem::create_directories(held);
    const int heldFd = ::open(held.c_str(), O_PATH | O_DIRECTORY | O_CLOEXEC);
    REQUIRE(heldFd >= 0);
    const HeldFolder folder(heldFd, held);
    for (const bool usable : {true, false}) {
        if (usable) {
            writeFile(entry, "#!/bin/sh\nexec \"$@\"\n");
            REQUIRE_EQ(chmod(entry.c_str(), 0700), 0);
        } else {
            std::filesystem::remove(entry);
        }
        auto prefix = userNamespacePrefix();
        REQUIRE_EQ(prefix.back(), std::string(userNamespaceEntry));
        prefix.back() = entry.string();
        std::vector<std::string> command{"/bin/sh", "-c", "echo \"$$\"; exec \"$@\"", "outer"};
        command.insert(command.end(), prefix.begin(), prefix.end());
        command.insert(command.end(), {"/bin/sh", "-c",
                                       "echo \"$$\"; printf '<%s>\\n' \"$@\"; cat; readlink /proc/self/fd/3; exit 23",
                                       "inner", "", "two words", "$HOME", "-x"});
        const auto out = runLocal(command, "the input\n", folder.fd());
        REQUIRE_EQ(out.status, 23);
        const auto pid = out.text.substr(0, out.text.find('\n'));
        REQUIRE_EQ(out.text, pid + "\n" + pid + "\n<>\n<two words>\n<$HOME>\n<-x>\nthe input\n" +
                                 std::filesystem::canonical(held).string() + "\n");
    }
}

void testEverySandboxStartsThroughTheUserNamespaceEntryWhereUsable()
{
    const ScopedExportSandboxBinaryForTest production("/usr/bin/bwrap");
    TempDir dir("user-namespace-starts");
    std::map<std::string, std::vector<std::string>> starts;

    starts["overlay"] = overlaySandboxCommand("/w/source", {"true"});

    const auto held = std::filesystem::canonical(dir.path) / "held";
    std::filesystem::create_directories(held);
    const int heldFd = ::open(held.c_str(), O_PATH | O_DIRECTORY | O_CLOEXEC);
    REQUIRE(heldFd >= 0);
    const HeldFolder folder(heldFd, held);
    starts["export"] = exportSandboxCommand(folder.fd(), folder.path(), {"true"});

    CompilerStoreSite site;
    site.store = "/srv/repos/seeddesk.git/seeddesk/compiler-cache";
    starts["compiler store"] = compilerStorePassCommand(site, "/srv/c", CompilerStoreInspection{}, true);

    EnvProbeSandboxSpec spec;
    spec.worktree = HeldPlace{"/home/tester/SeedDesk", 41, 1001};
    starts["planning probe"] = envProbeSandboxCommand(spec);

    {
        RecordedJobCommands jobs("user-namespace-jobs");
        // A `tests` job starts bubblewrap from the shell that delegates its memory group, every other kind directly.
        for (const std::string kind : {"tests", "check"}) {
            const auto arguments = jobs.run(kind, "run-" + kind);
            const auto systemdRun = std::find(arguments.begin(), arguments.end(), "/usr/bin/systemd-run");
            const auto unit = std::find(systemdRun, arguments.end(), "--");
            REQUIRE(unit != arguments.end());
            starts[kind + " job"] = {unit + 1, arguments.end()};
        }
    }

    const auto executable = [](const std::filesystem::path& path, const std::string& text, mode_t mode) {
        writeFile(path, text);
        REQUIRE_EQ(chmod(path.c_str(), mode), 0);
    };
    const auto bubblewrap = dir.path / "bubblewrap";
    executable(bubblewrap, "#!/bin/sh\nprintf 'bubblewrap %s\\n' \"$1\"\n", 0700);
    const std::string entryText = "#!/bin/sh\necho entry\nexec \"$@\"\n";
    executable(dir.path / "usable", entryText, 0700);
    executable(dir.path / "not-executable", entryText, 0600);
    std::filesystem::create_directories(dir.path / "folder");

    for (const auto& [name, command] : starts) {
        const auto prefix = userNamespacePrefix();
        static_cast<void>(afterUserNamespacePrefix(command));
        for (const char* entry : {"usable", "not-executable", "folder", "absent"}) {
            auto stood = command;
            stood[prefix.size() - 1] = (dir.path / entry).string();
            std::size_t replaced = 0;
            const std::string real = "/usr/bin/bwrap";
            for (auto& word : stood) {
                for (auto at = word.find(real); at != std::string::npos;
                     at = word.find(real, at + bubblewrap.string().size())) {
                    word.replace(at, real.size(), bubblewrap.string());
                    ++replaced;
                }
            }
            REQUIRE(replaced > 0);
            const auto out = runLocal(stood);
            const std::string expected = std::string(entry == std::string_view("usable") ? "entry\n" : "") +
                "bubblewrap --unshare-user\n";
            if (out.status != 0 || out.text != expected) {
                throw TestFailure(name + " with the entry " + entry + " started: " + out.text + out.errors);
            }
        }
    }
}

void testJobSandboxBindsBelowTheCheckoutOnlyOverCheckedFolders()
{
    // Every option of bubblewrap 0.9.0's manual page, by what its arguments are. An option missing here fails the
    // test with its name: classify it before the job command uses it.
    const std::set<std::string> noArgument{
        "--unshare-user", "--unshare-user-try", "--unshare-ipc", "--unshare-pid", "--unshare-net", "--unshare-uts",
        "--unshare-cgroup", "--unshare-cgroup-try", "--unshare-all", "--share-net", "--disable-userns",
        "--assert-userns-disabled", "--clearenv", "--new-session", "--die-with-parent", "--as-pid-1"};
    const std::set<std::string> oneValue{
        "--args", "--argv0", "--userns", "--userns2", "--pidns", "--uid", "--gid", "--hostname", "--chdir",
        "--unsetenv", "--sync-fd", "--perms", "--size", "--seccomp", "--add-seccomp-fd", "--exec-label",
        "--file-label", "--block-fd", "--userns-block-fd", "--info-fd", "--json-status-fd", "--cap-add",
        "--cap-drop"};
    const std::set<std::string> twoValues{"--setenv"};
    const std::set<std::string> onePlace{"--remount-ro", "--proc", "--dev", "--tmpfs", "--mqueue", "--dir",
                                         "--lock-file"};
    const std::set<std::string> secondPlace{"--bind", "--bind-try", "--dev-bind", "--dev-bind-try", "--ro-bind",
                                            "--ro-bind-try", "--file", "--bind-data", "--ro-bind-data", "--symlink",
                                            "--chmod", "--bind-fd", "--ro-bind-fd"};
    const std::string checkout = "/mnt/sds/worktree/";
    const auto expected = checkoutMountFolders({"notes", "paint"});
    const std::set<std::string> named(expected.begin(), expected.end());

    RecordedJobCommands jobs("job-checkout-binds");
    jobs.workspace->appTargets = {"notes", "paint"};
    jobs.workspace->hostTarget = (jobs.dir.path / "host-target").string();
    jobs.workspace->vmCacheDir = (jobs.dir.path / "vm-cache").string();
    for (const std::string kind : {"build", "check", "format", "tests", "vm"}) {
        const auto arguments = RecordedJobCommands::bubblewrapArguments(jobs.run(kind, "run-" + kind));
        std::set<std::string> kept;
        for (std::size_t at = 0; at < arguments.size();) {
            const auto& option = arguments[at];
            std::size_t width = 0;
            std::optional<std::size_t> place;
            if (noArgument.count(option) != 0) {
                width = 0;
            } else if (oneValue.count(option) != 0) {
                width = 1;
            } else if (twoValues.count(option) != 0) {
                width = 2;
            } else if (onePlace.count(option) != 0) {
                width = 1;
                place = 1;
            } else if (secondPlace.count(option) != 0) {
                width = 2;
                place = 2;
            } else {
                throw TestFailure(kind + ": the job's bubblewrap list uses '" + option +
                                  "', which this test's option table does not classify");
            }
            REQUIRE(at + width < arguments.size());
            if (place) {
                const auto& path = arguments[at + *place];
                if (path.size() > checkout.size() && path.compare(0, checkout.size(), checkout) == 0) {
                    kept.insert(path.substr(checkout.size()));
                }
            }
            at += width + 1;
        }
        std::set<std::string> covered;
        for (const auto& path : kept) {
            for (auto folder = std::filesystem::path(path); !folder.empty(); folder = folder.parent_path()) {
                covered.insert(folder.string());
            }
        }
        for (const auto& folder : covered) {
            if (named.count(folder) == 0) {
                throw TestFailure(kind + ": the job's sandbox binds over " + folder +
                                  " inside the checkout, which checkoutMountFolders does not name");
            }
        }
        for (const auto& folder : expected) {
            if (covered.count(folder) == 0) {
                throw TestFailure(kind + ": checkoutMountFolders names " + folder +
                                  ", which no bind of the job's sandbox lies in or below");
            }
        }
    }
}

void testJobRootMountsMirrorTheFoldersAboveKeptPaths()
{
    const auto entry = [](std::string path, char type, std::string target = {}) {
        return HostRootEntry{std::move(path), type, std::move(target)};
    };
    const std::vector<HostRootEntry> listing{
        entry("/var", 'd'), entry("/usr", 'd'), entry("/tmp", 'd'), entry("/bin", 'l', "usr/bin"),
        entry("/swapfile", 'f'), entry("/data", 'd'),
        entry("/var/tmp", 'd'), entry("/var/run", 'l', "/run"), entry("/var/opt", 'd'), entry("/var/lib", 'd'),
        entry("/var/cache", 'd'), entry("/var/.updated", 'f'),
        entry("/var/lib/dpkg", 'd'), entry("/var/lib/dbus", 'd'), entry("/var/lib/apt", 'd'),
        entry("/var/lib/pacman", 'd'), entry("/var/lib/pacman/local", 'd'), entry("/var/lib/pacman/sync", 'd'),
        entry("/var/lib/pacman/other", 'd'),
        entry("/var/lib/dpkg/status", 'f'), entry("/var/lib/dpkg/info", 'd'),
        entry("/var/lib/dbus/machine-id", 'l', "/etc/machine-id"),
        entry("/var/cache/fontconfig", 'd'), entry("/var/cache/apt", 'd'),
    };
    REQUIRE((jobRootMounts(listing, "machine") == std::vector<std::string>{
                 "--ro-bind", "/", "/",
                 "--tmpfs", "/data",
                 "--ro-bind", "/dev/null", "/swapfile",
                 "--tmpfs", "/var",
                 "--ro-bind", "/dev/null", "/var/.updated",
                 "--dir", "/var/cache",
                 "--dir", "/var/cache/apt",
                 "--ro-bind-try", "/var/cache/fontconfig", "/var/cache/fontconfig",
                 "--dir", "/var/lib",
                 "--dir", "/var/lib/apt",
                 "--dir", "/var/lib/dbus",
                 "--symlink", "/etc/machine-id", "/var/lib/dbus/machine-id",
                 "--dir", "/var/lib/dpkg",
                 "--ro-bind-try", "/var/lib/dpkg/info", "/var/lib/dpkg/info",
                 "--ro-bind-try", "/var/lib/dpkg/status", "/var/lib/dpkg/status",
                 "--dir", "/var/lib/pacman",
                 "--ro-bind-try", "/var/lib/pacman/local", "/var/lib/pacman/local",
                 "--dir", "/var/lib/pacman/other",
                 "--ro-bind-try", "/var/lib/pacman/sync", "/var/lib/pacman/sync",
                 "--dir", "/var/opt",
                 "--symlink", "/run", "/var/run"}));
    const std::vector<HostRootEntry> withoutRoot{entry("/var/lib", 'd')};
    REQUIRE(runtimeErrorOf([&] { jobRootMounts(withoutRoot, "machine"); }) ==
            std::string("Could not list host root '/' on machine"));
}

void testJobRootStartsWhateverVanishedBelowItsTopLevel()
{
    if (!nestedSandboxAllowed()) {
        std::cout << "job root with vanished entries: nested sandboxes are not allowed here; not run\n";
        return;
    }
    // Only names below /var that this machine does not have, beside the kept record; no real entry of `/` is masked.
    const auto pid = std::to_string(getpid());
    const std::vector<HostRootEntry> listing{
        {"/usr", 'd', ""}, {"/etc", 'd', ""}, {"/sys", 'd', ""}, {"/var", 'd', ""},
        {"/var/sds-gone-" + pid, 'd', ""}, {"/var/sds-gone-file-" + pid, 'f', ""}, {"/var/lib", 'd', ""},
        {"/var/lib/sds-gone-" + pid, 'd', ""}, {"/var/lib/dpkg", 'd', ""}, {"/var/lib/dpkg/status", 'f', ""},
    };
    std::vector<std::string> command{"/usr/bin/bwrap", "--unshare-user", "--unshare-pid", "--die-with-parent"};
    const auto root = jobRootMounts(listing, "local");
    command.insert(command.end(), root.begin(), root.end());
    command.insert(command.end(),
                   {"--dev", "/dev", "--proc", "/proc", "--", "/bin/sh", "-c",
                    "test -d /var/sds-gone-" + pid + " && test -c /var/sds-gone-file-" + pid +
                        " && test -d /var/lib/sds-gone-" + pid +
                        " && [ \"$(stat -c %u /)\" != \"$(id -u)\" ] && [ \"$(stat -c %u /usr)\" != \"$(id -u)\" ]"});
    const auto started = runLocal(command);
    if (started.status != 0) {
        throw TestFailure("the job root did not start: " + started.said());
    }
}

void testJobRootAndSharedCachesAreCheckedForEachRun()
{
    RecordedJobCommands jobs("job-root-per-run");
    const auto shared = (jobs.dir.path / "cache" / "shared-build-cache").string();
    const auto records = (jobs.dir.path / "cache" / "dependency-records").string();
    jobs.workspace->sharedCacheFolders = {shared, records};
    jobs.workspace->accountUid = std::to_string(geteuid());
    const auto privateFolder = [](const std::string& folder) {
        struct stat st{};
        return lstat(folder.c_str(), &st) == 0 && S_ISDIR(st.st_mode) && (st.st_mode & 07777) == 0700;
    };

    const auto first = RecordedJobCommands::bubblewrapArguments(jobs.run("tests", "run-1"));
    REQUIRE(privateFolder(shared));
    REQUIRE(privateFolder(records));
    REQUIRE(RecordedJobCommands::contains(first, {"--ro-bind", "/", "/"}));
    REQUIRE(RecordedJobCommands::contains(first, {"--tmpfs", "/var"}));
    REQUIRE(RecordedJobCommands::contains(first, {"--bind", shared, shared}));
    REQUIRE(RecordedJobCommands::contains(first, {"--bind", records, records}));

    std::filesystem::remove_all(shared);
    const auto second = RecordedJobCommands::bubblewrapArguments(jobs.run("tests", "run-2"));
    REQUIRE(privateFolder(shared));
    REQUIRE(RecordedJobCommands::contains(second, {"--bind", shared, shared}));

    // A folder others can reach is no longer bound.
    REQUIRE_EQ(chmod(records.c_str(), 0770), 0);
    const auto third = RecordedJobCommands::bubblewrapArguments(jobs.run("tests", "run-3"));
    REQUIRE(!RecordedJobCommands::contains(third, {"--bind", records, records}));
    REQUIRE(RecordedJobCommands::contains(third, {"--bind", shared, shared}));

    // A link in a folder's place, even to a private folder of the account, is not bound.
    const auto elsewhere = jobs.dir.path / "elsewhere";
    std::filesystem::create_directories(elsewhere);
    REQUIRE_EQ(chmod(elsewhere.c_str(), 0700), 0);
    std::filesystem::remove_all(shared);
    std::filesystem::create_directory_symlink(elsewhere, shared);
    const auto fourth = RecordedJobCommands::bubblewrapArguments(jobs.run("tests", "run-4"));
    REQUIRE(!RecordedJobCommands::contains(fourth, {"--bind", shared, shared}));
    REQUIRE(std::filesystem::is_symlink(shared));
}

void testJobsSeeTheCrateStandingTableOnlyReadOnly()
{
    RecordedJobCommands jobs("crate-standing-table");
    const auto folder = (jobs.dir.path / "cache" / "crate-standing").string();
    const auto table = folder + "/table";
    jobs.workspace->sharedCacheFolders = {(jobs.dir.path / "cache" / "dependency-records").string()};
    jobs.workspace->crateStandingTable = table;
    jobs.workspace->accountUid = std::to_string(geteuid());

    const auto arguments = RecordedJobCommands::bubblewrapArguments(jobs.run("tests", "run-1"));
    // Bound only where it exists, read-only, at its own path; nothing on SDScheduler's side makes or checks it.
    REQUIRE(RecordedJobCommands::contains(arguments, {"--ro-bind-try", table, table}));
    REQUIRE(!std::filesystem::exists(folder));
    // No writable bind shows the table, its folder (with the rebuild lock and the dump) or anything above it
    // within the account's home, which this fixture's scratch folder stands for. A job's own /tmp lies above
    // the fixture but never above a real home.
    const auto home = jobs.dir.path.string();
    const std::set<std::string> writable{"--bind", "--bind-try", "--dev-bind", "--dev-bind-try"};
    for (std::size_t i = 0; i + 2 < arguments.size(); ++i) {
        if (!writable.count(arguments[i])) {
            continue;
        }
        const auto& destination = arguments[i + 2];
        const auto withinHome = destination == home || destination.rfind(home + "/", 0) == 0;
        const auto above = destination == table || destination.rfind(table + "/", 0) == 0 ||
                           (withinHome && table.rfind(destination + "/", 0) == 0);
        if (above) {
            throw TestFailure("a writable bind reaches the crate standing table: " + arguments[i] + " " +
                              arguments[i + 1] + " " + destination);
        }
    }
    const auto records = std::find(arguments.begin(), arguments.end(), jobs.workspace->sharedCacheFolders[0]);
    const auto bound = std::find(arguments.begin(), arguments.end(), table);
    REQUIRE(records != arguments.end());
    REQUIRE(bound != arguments.end());
    REQUIRE(records < bound);
}

void testAbstractSocketScopeConnectsOnlyToItsOwnSockets()
{
    const auto name = "sds-scope-" + randomHexBytes(16);
    sockaddr_un address{};
    address.sun_family = AF_UNIX;
    REQUIRE(name.size() + 1 <= sizeof address.sun_path);
    std::memcpy(address.sun_path + 1, name.data(), name.size());
    const FileDescriptor listener(socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0));
    REQUIRE(listener.get() >= 0);
    REQUIRE_EQ(bind(listener.get(), reinterpret_cast<const sockaddr*>(&address),
                    static_cast<socklen_t>(offsetof(sockaddr_un, sun_path) + 1 + name.size())),
               0);
    REQUIRE_EQ(listen(listener.get(), 1), 0);

    const std::string probe =
        "import os,socket,sys\n"
        "def connect(name):\n"
        "    return socket.socket(socket.AF_UNIX).connect_ex(b'\\0'+name)\n"
        "print(connect(sys.argv[1].encode()))\n"
        "own=b'sds-scope-own-'+os.urandom(16).hex().encode()\n"
        "listener=socket.socket(socket.AF_UNIX); listener.bind(b'\\0'+own); listener.listen(1)\n"
        "print(connect(own))\n";
    const auto output = runLocal({"/usr/bin/python3", "-I", "-c", std::string(jobAbstractSocketScopeSource()),
                                  "/usr/bin/python3", "-I", "-c", probe, name});
    REQUIRE_EQ(output.errors, std::string{});
    REQUIRE_EQ(output.status, 0);
    // landlock_create_ruleset with LANDLOCK_CREATE_RULESET_VERSION answers the kernel's ABI, or fails without Landlock.
    const long abi = syscall(444, nullptr, std::size_t{0}, std::uint32_t{1});
    const std::string foreign = abi >= 6 ? std::to_string(EPERM) : "0";
    REQUIRE_EQ(output.text, foreign + "\n0\n");
}

// Puts an `ssh` on PATH that opens and closes connections without a machine and runs `body` for a command, its text in
// $1 and appended to `log`, and keeps the connections' sockets in the test's folder.
struct ScopedFakeSsh
{
    TempDir dir;
    std::filesystem::path log;
    std::optional<ScopedEnv> pathEnv;
    std::optional<ScopedEnv> logEnv;

    ScopedFakeSsh(const std::string& tag, const std::string& body) : dir(tag), log(dir.path / "commands.log")
    {
        const auto binDir = dir.path / "bin";
        const auto ctlDir = dir.path / "ctl";
        std::filesystem::create_directories(ctlDir);
        writeFile(log, "");
        writeFile(binDir / "ssh",
                  "#!/bin/sh\n"
                  "while [ $# -gt 0 ]; do\n"
                  "    case $1 in\n"
                  "        -f|-O) exit 0 ;;\n"
                  "        --) shift; shift; break ;;\n"
                  "    esac\n"
                  "    shift\n"
                  "done\n"
                  "printf '%s\\n' \"$1\" >> \"$SDS_TEST_REMOTE_LOG\"\n" +
                      body + "\n");
        chmod((binDir / "ssh").c_str(), 0755);
        const char* oldPath = std::getenv("PATH");
        pathEnv.emplace("PATH", binDir.string() + ":" + (oldPath ? oldPath : "/usr/bin:/bin"));
        logEnv.emplace("SDS_TEST_REMOTE_LOG", log.string());
        SshConnections::instance().setControlDirectory(ctlDir);
    }

    ~ScopedFakeSsh() { SshConnections::instance().closeAll(); }
};

// The sizes a bounded fetch chooses by are the machine's own words: a transfer longer than the chosen files can be is
// ended, and nothing of it stays.
void testBoundedArtifactFetchStopsAMachineThatSendsMore()
{
    TempDir dir("bounded-fetch-overrun");
    const auto kept = dir.path / "failed-vm-artifacts" / "job-1";
    const auto sent = dir.path / "sent";
    writeFile(kept / "journal.txt", std::string(10, 'j'));
    const auto parent = dir.path / "checkout" / ".artifacts" / "vm-failures";
    const auto fetchFrom = [&](const std::string& address, const std::filesystem::path& dest) -> std::string {
        try {
            fetchEvidenceDirectoryFromHost(Host(address), kept.string(), dest, 100);
        } catch (const std::exception& error) {
            return error.what();
        }
        return {};
    };
    {
        const ScopedFakeSsh ssh("bounded-fetch-honest", "exec /bin/sh -c \"$1\"");
        REQUIRE_EQ(fetchFrom("honest", parent / "honest"), std::string{});
        REQUIRE_EQ(readFile(parent / "honest" / "journal.txt"), std::string(10, 'j'));
    }
    writeFile(sent / "journal.txt", std::string(4 * 1024 * 1024, 'x'));
    const ScopedFakeSsh ssh("bounded-fetch-more",
                            "case $1 in\n"
                            "    *--ignore-failed-read*) exec tar -C '" + sent.string() + "' -cf - journal.txt ;;\n"
                            "esac\n"
                            "exec /bin/sh -c \"$1\"");
    const auto refusal = fetchFrom("more", parent / "more");
    REQUIRE(refusal.find("it sent more than the") != std::string::npos);
    REQUIRE(!std::filesystem::exists(parent / "more"));
    for (const auto& entry : std::filesystem::directory_iterator(parent)) {
        REQUIRE_EQ(entry.path().filename().string(), std::string("honest"));
    }
}

std::string thrownBy(const std::function<void()>& call)
{
    try {
        call();
    } catch (const std::exception& error) {
        return error.what();
    }
    return {};
}

constexpr const char* kExpectedHeldPlacesCheck =
#include "held_places_check.inc"
    ;

std::string identityText(const std::filesystem::path& path)
{
    struct stat info{};
    if (stat(path.c_str(), &info) != 0) {
        throw std::runtime_error("Cannot stat " + path.string());
    }
    return std::to_string(info.st_dev) + ":" + std::to_string(info.st_ino);
}

std::uint64_t mountIdForTest(const std::filesystem::path& path)
{
    struct statx info{};
    if (statx(AT_FDCWD, path.c_str(), 0, STATX_MNT_ID, &info) != 0 || (info.stx_mask & STATX_MNT_ID) == 0) {
        throw std::runtime_error("Cannot read the mount of " + path.string());
    }
    return info.stx_mnt_id;
}

// A restricted caller's record for `path`, as callerFolderFor makes it for a program in a sandbox.
CallerFolder restrictedCallerFolder(const std::filesystem::path& path)
{
    struct stat info{};
    if (stat(path.c_str(), &info) != 0) {
        throw std::runtime_error("Cannot stat " + path.string());
    }
    return {true, path, info.st_dev, info.st_ino, mountIdForTest(path)};
}

std::set<std::string> treeBelow(const std::filesystem::path& root)
{
    std::set<std::string> names;
    for (const auto& entry : std::filesystem::recursive_directory_iterator(root)) {
        names.insert(entry.path().lexically_relative(root).string());
    }
    return names;
}

bool anyStagingBelow(const std::filesystem::path& root)
{
    for (const auto& entry : std::filesystem::recursive_directory_iterator(root)) {
        const auto name = entry.path().filename().string();
        if (name.rfind(".sds-export-", 0) == 0 || name.rfind(".sds-fetch-", 0) == 0) {
            return true;
        }
    }
    return false;
}

// A bubblewrap that records its arguments, one JSON array per line in `record`, and then does what the pass-through
// stand-in does: it honours --chdir and runs what follows --, the folder check included.
std::filesystem::path writeRecordingBwrap(const std::filesystem::path& dir, const std::filesystem::path& record)
{
    const auto path = dir / "recording-bwrap";
    writeFile(path, "#!/usr/bin/python3\n"
                    "import json, os, sys\n"
                    "args = sys.argv[1:]\n"
                    "with open(" + nlohmann::json(record.string()).dump() + ", 'a', encoding='utf-8') as out:\n"
                    "    out.write(json.dumps(args) + '\\n')\n"
                    "os.chdir(args[args.index('--chdir') + 1])\n"
                    "command = args[args.index('--') + 1:]\n"
                    "os.execvp(command[0], command)\n");
    REQUIRE_EQ(chmod(path.c_str(), 0755), 0);
    return path;
}

std::vector<std::vector<std::string>> recordedSandboxes(const std::filesystem::path& record)
{
    std::vector<std::vector<std::string>> commands;
    std::istringstream lines(readFile(record));
    for (std::string line; std::getline(lines, line);) {
        commands.push_back(nlohmann::json::parse(line).get<std::vector<std::string>>());
    }
    return commands;
}

// One export sandbox command has the shape of exportSandboxCommand on `folder`: whole system folders read-only, private
// /tmp, /var/tmp and /run, the root unwritable, `folder` as the only writable mount by descriptor 3, and the folder
// check with that folder's identity right after --. Answers the command after the check.
std::vector<std::string> requireExportSandboxShape(const std::vector<std::string>& args,
                                                   const std::filesystem::path& folder)
{
    const auto separator = std::find(args.begin(), args.end(), std::string("--"));
    REQUIRE(separator != args.end());
    // The recording stand-in records its arguments without its own name.
    const std::vector<std::string> options(args.begin(), separator);
    const auto has = [&](std::initializer_list<std::string> sequence) {
        return std::search(options.begin(), options.end(), sequence.begin(), sequence.end()) != options.end();
    };
    for (const char* flag : {"--unshare-user", "--unshare-ipc", "--unshare-pid", "--unshare-uts", "--unshare-net",
                             "--die-with-parent", "--new-session", "--clearenv"}) {
        REQUIRE(has({flag}));
    }
    REQUIRE(has({"--ro-bind", "/usr", "/usr"}));
    REQUIRE(has({"--ro-bind", "/etc", "/etc"}));
    for (const char* system : {"/bin", "/sbin", "/lib", "/lib32", "/lib64", "/libx32"}) {
        REQUIRE(has({"--ro-bind-try", system, system}));
    }
    REQUIRE(!has({"--ro-bind", "/", "/"}));
    REQUIRE(has({"--tmpfs", "/tmp"}));
    REQUIRE(has({"--tmpfs", "/var/tmp"}));
    REQUIRE(has({"--tmpfs", "/run"}));
    REQUIRE(has({"--remount-ro", "/"}));
    REQUIRE(has({"--bind-fd", "3", folder.string()}));
    REQUIRE(has({"--chdir", folder.string()}));
    std::size_t writable = 0;
    for (const auto& option : options) {
        REQUIRE(option != "--bind" && option != "--bind-try" && option != "--dev-bind" && option != "--dev-bind-try");
        writable += option == "--bind-fd" ? 1 : 0;
    }
    REQUIRE_EQ(writable, std::size_t{1});
    const auto tmpfs = std::find(options.begin(), options.end(), std::string("--tmpfs"));
    const auto bind = std::find(options.begin(), options.end(), std::string("--bind-fd"));
    REQUIRE(tmpfs < bind);
    const std::vector<std::string> check(separator + 1, args.end());
    REQUIRE(check.size() > 7);
    REQUIRE_EQ(check[0], std::string("/usr/bin/sh"));
    REQUIRE_EQ(check[1], std::string("-c"));
    REQUIRE_EQ(check[2], std::string(kExpectedHeldPlacesCheck));
    REQUIRE_EQ(check[3], std::string("check"));
    REQUIRE_EQ(check[4], std::string("1"));
    REQUIRE_EQ(check[5], folder.string());
    REQUIRE_EQ(check[6], identityText(folder));
    return {check.begin() + 7, check.end()};
}

// openExportFolder walks from / without following a link, makes what is missing and holds the folder it reaches.
void testOpenExportFolderHoldsTheDestinationsFolder()
{
    TempDir dir("open-export-folder");
    const auto base = std::filesystem::canonical(dir.path);
    const auto exportDir = base / "checkout";
    std::filesystem::create_directories(exportDir);
    const auto held = openExportFolder(exportDir, "a/b", nullptr);
    REQUIRE_EQ(held.path(), exportDir / "a" / "b");
    REQUIRE(std::filesystem::is_directory(exportDir / "a" / "b"));
    struct stat info{};
    REQUIRE_EQ(fstat(held.fd(), &info), 0);
    REQUIRE_EQ(std::to_string(info.st_dev) + ":" + std::to_string(info.st_ino), identityText(exportDir / "a" / "b"));
    REQUIRE_EQ(openExportFolder(base / "fresh" / "checkout", "", nullptr).path(), base / "fresh" / "checkout");

    const auto outside = base / "outside";
    std::filesystem::create_directories(outside);
    const auto refusal = [&](const std::filesystem::path& folder, const std::filesystem::path& below) {
        return thrownBy([&] { static_cast<void>(openExportFolder(folder, below, nullptr)); });
    };
    std::filesystem::create_directory_symlink(outside, base / "linked-checkout");
    REQUIRE_EQ(refusal(base / "linked-checkout", "a"),
               "a symbolic link or file stands in the export destination: " + (base / "linked-checkout").string());
    std::filesystem::create_directory_symlink(outside, exportDir / "linked");
    REQUIRE_EQ(refusal(exportDir, "linked/b"),
               "a symbolic link or file stands in the export destination: " + (exportDir / "linked").string());
    std::filesystem::create_directory_symlink(outside, exportDir / "a" / "parent-link");
    REQUIRE_EQ(refusal(exportDir, "a/parent-link"),
               "a symbolic link or file stands in the export destination: " +
                   (exportDir / "a" / "parent-link").string());
    writeFile(exportDir / "file", "F");
    REQUIRE(refusal(exportDir, "file/x").find("stands in the export destination") != std::string::npos);
    REQUIRE(std::filesystem::is_empty(outside));
}

// Every sandbox an export starts, to unpack, place, stage and merge evidence, or clean up, has the export sandbox's
// shape on the destination's own folder, with the folder check of that folder before its command.
void testExportSandboxesCarryTheFolderCheck()
{
    TempDir dir("export-sandbox-shape");
    const auto base = std::filesystem::canonical(dir.path);
    const auto record = base / "sandboxes.jsonl";
    const ScopedExportSandboxBinaryForTest recording(writeRecordingBwrap(base, record).string());
    const auto ws = base / "ws";
    const auto dest = base / "checkout";
    writeFile(ws / "target" / "release" / "seeddesk", "BINARY");
    writeFile(ws / "artifacts" / "footage" / "run" / "take.json", "{}");
    std::filesystem::create_directories(dest);

    // An ordinary export: unpack, then place, in the destination's parent.
    REQUIRE_EQ(exportWorkspacePaths(Host("local"), ws, {"target/release/seeddesk"}, dest).size(), std::size_t{1});
    auto commands = recordedSandboxes(record);
    REQUIRE_EQ(commands.size(), std::size_t{2});
    const auto unpack = requireExportSandboxShape(commands[0], dest / "target" / "release");
    REQUIRE_EQ(unpack.front(), std::string("tar"));
    REQUIRE(std::find(unpack.begin(), unpack.end(), std::string("-xf")) != unpack.end());
    const auto place = requireExportSandboxShape(commands[1], dest / "target" / "release");
    REQUIRE_EQ(place.front(), std::string("sh"));
    REQUIRE_EQ(readFile(dest / "target" / "release" / "seeddesk"), "BINARY");

    // An evidence export: staging and merge in the export path's parent.
    std::filesystem::remove(record);
    const auto files = listEvidenceFiles(Host("local"), ws, ".artifacts/footage");
    copyEvidenceFiles(Host("local"), ws, files, dest, ".artifacts/footage");
    commands = recordedSandboxes(record);
    REQUIRE_EQ(commands.size(), std::size_t{2});
    for (const auto& command : commands) {
        static_cast<void>(requireExportSandboxShape(command, dest / ".artifacts"));
    }
    REQUIRE_EQ(readFile(dest / ".artifacts" / "footage" / "run" / "take.json"), "{}");

    // A failed export cleans up in the same sandbox.
    std::filesystem::remove(record);
    std::filesystem::create_symlink("/etc/passwd", ws / "target" / "escape");
    REQUIRE(!thrownBy([&] { exportWorkspacePaths(Host("local"), ws, {"target/escape"}, dest); }).empty());
    commands = recordedSandboxes(record);
    REQUIRE_EQ(commands.size(), std::size_t{2});
    for (const auto& command : commands) {
        static_cast<void>(requireExportSandboxShape(command, dest / "target"));
    }
    REQUIRE(!anyStagingBelow(dest));
}

// A sandbox whose folder check finds another folder mounted places nothing, and the export says the folder changed
// rather than what the producer met on the pipe the sandbox closed.
void testAnExportWhoseFolderChangedPlacesNothing()
{
    TempDir dir("export-folder-changed");
    const auto base = std::filesystem::canonical(dir.path);
    const auto changed = base / "changed-bwrap";
    writeFile(changed, "#!/bin/sh\n"
                       "printf '%s\\n' 'SeedDesk: a file or folder this program was given was changed before it could "
                       "start, so it was not started.' >&2\n"
                       "exit 77\n");
    REQUIRE_EQ(chmod(changed.c_str(), 0755), 0);
    const ScopedExportSandboxBinaryForTest stand(changed.string());
    const auto ws = base / "ws";
    const auto dest = base / "checkout";
    writeFile(ws / "target" / "big.bin", std::string(1024 * 1024, 'B'));
    std::filesystem::create_directories(dest);
    const auto error = thrownBy([&] { exportWorkspacePaths(Host("local"), ws, {"target/big.bin"}, dest); });
    REQUIRE_EQ(error, "Could not export 'target/big.bin': the folder " + (dest / "target").string() +
                          " was changed while the export ran, so nothing was placed in it");
    REQUIRE(!std::filesystem::exists(dest / "target" / "big.bin"));
}

void testExportsPlaceOnlyInsideTheExportFolderWhileItsFoldersChange()
{
    if (!nestedSandboxAllowed()) {
        std::cout << "export folder races: nested sandboxes are not allowed here; live bwrap skipped\n";
        return;
    }
    TempDir dir("export-folder-races");
    const auto base = std::filesystem::canonical(dir.path);
    const auto ws = base / "ws";
    writeFile(ws / "target" / "a.bin", "A");
    writeFile(ws / "target" / "b" / "x.txt", "X");
    writeFile(ws / "artifacts" / "b" / "x.txt", "X");
    writeFile(ws / "artifacts" / "footage" / "take.json", "TAKE");
    std::size_t layout = 0;
    struct Layout
    {
        std::filesystem::path dest;
        std::filesystem::path outside;
    };
    const auto fresh = [&] {
        const auto root = base / ("layout-" + std::to_string(++layout));
        Layout made{root / "checkout", root / "outside"};
        std::filesystem::create_directories(made.dest);
        writeFile(made.outside / "marker", "MARKER");
        return made;
    };
    const auto requireNoMarkerBelow = [](const std::filesystem::path& dest) {
        for (const auto& entry : std::filesystem::recursive_directory_iterator(dest)) {
            if (!entry.is_symlink() && entry.is_regular_file()) {
                REQUIRE(readFile(entry.path()) != "MARKER");
            }
        }
    };
    const auto exportOrdinary = [&](const Layout& at, const std::string& rel) {
        return thrownBy([&] { exportWorkspacePaths(Host("local"), ws, {rel}, at.dest); });
    };
    const auto exportEvidence = [&](const Layout& at, const std::string& rel) {
        return thrownBy([&] {
            copyEvidenceFiles(Host("local"), ws, listEvidenceFiles(Host("local"), ws, rel), at.dest, rel);
        });
    };
    using Export = std::function<std::string(const Layout&, const std::string&)>;
    for (const auto& [kind, run, oneLevel, twoLevels] :
         std::vector<std::tuple<std::string, Export, std::string, std::string>>{
             {"ordinary", exportOrdinary, "target/a.bin", "target/b"},
             {"evidence", exportEvidence, ".artifacts/footage", ".artifacts/b"}}) {
        {
            const auto at = fresh();
            const ScopedExportHookForTest hook([&](ExportStepForTest step, const std::filesystem::path& folder,
                                                   const std::string& staging) {
                if (step == ExportStepForTest::BeforePlacing) {
                    std::filesystem::rename(folder / staging, folder / "moved-staging");
                    std::filesystem::create_directory_symlink(at.outside, folder / staging);
                }
            });
            static_cast<void>(run(at, oneLevel));
            REQUIRE(treeBelow(at.outside) == std::set<std::string>{"marker"});
            requireNoMarkerBelow(at.dest);
        }
        {
            const auto at = fresh();
            const auto top = at.dest / std::filesystem::path(oneLevel).begin()->string();
            const ScopedExportHookForTest hook([&](ExportStepForTest step, const std::filesystem::path&,
                                                   const std::string&) {
                if (step == ExportStepForTest::BeforePlacing) {
                    std::filesystem::rename(top, at.dest / "moved");
                    std::filesystem::create_directory_symlink(at.outside, top);
                }
            });
            static_cast<void>(run(at, oneLevel));
            REQUIRE(treeBelow(at.outside) == std::set<std::string>{"marker"});
            requireNoMarkerBelow(at.dest);
        }
        // 3. The destination's parent is removed, and beside it a link named as the kernel names a removed folder
        //    leads outside, to a folder holding an entry of the exported name. Bubblewrap versions that mount by
        //    that name are caught by the folder check, the others refuse by themselves.
        {
            const auto at = fresh();
            writeFile(at.outside / "b", "KEEP");
            const auto parentDeleted = std::filesystem::path(twoLevels).parent_path().string() + " (deleted)";
            const ScopedExportHookForTest hook([&](ExportStepForTest step, const std::filesystem::path& folder,
                                                   const std::string&) {
                if (step == ExportStepForTest::BeforePlacing) {
                    std::filesystem::remove_all(folder);
                    std::filesystem::create_directory_symlink("../outside", at.dest / parentDeleted);
                }
            });
            REQUIRE(!run(at, twoLevels).empty());
            REQUIRE_EQ(readFile(at.outside / "b"), "KEEP");
            REQUIRE(treeBelow(at.outside) == (std::set<std::string>{"b", "marker"}));
        }
        std::cout << kind << " exports stayed inside their export folders\n";
    }
    // Before staging: an evidence export of .artifacts files makes its .artifacts folder in the staging folder it
    // holds, never where a link put in its place leads.
    {
        const auto at = fresh();
        const ScopedExportHookForTest hook([&](ExportStepForTest step, const std::filesystem::path& folder,
                                               const std::string& staging) {
            if (step == ExportStepForTest::StagingMade) {
                std::filesystem::rename(folder / staging, folder / "moved-staging");
                std::filesystem::create_directory_symlink(at.outside, folder / staging);
            }
        });
        REQUIRE(!exportEvidence(at, ".artifacts").empty());
        REQUIRE(treeBelow(at.outside) == std::set<std::string>{"marker"});
    }
}

// An evidence export adds to what the destination holds and replaces only what stands where its files and folders go;
// an ordinary export replaces whatever stood at its place, a folder its owner may not read or search included.
void testEvidenceMergesIntoTheDestinationAndExportsReplaceWhole()
{
    TempDir dir("evidence-merge");
    const auto base = std::filesystem::canonical(dir.path);
    const auto ws = base / "ws";
    writeFile(ws / "artifacts" / "footage" / "run" / "a.txt", "A");
    writeFile(ws / "artifacts" / "footage" / "run" / "sub" / "b.txt", "B");
    writeFile(ws / "artifacts" / "single.txt", "S");
    const auto evidence = [&](const std::filesystem::path& dest, const std::string& rel) {
        return thrownBy([&] {
            copyEvidenceFiles(Host("local"), ws, listEvidenceFiles(Host("local"), ws, rel), dest, rel);
        });
    };

    const auto dest = base / "checkout";
    writeFile(dest / ".artifacts" / "footage" / "old.txt", "OLD");
    writeFile(dest / ".artifacts" / "footage" / "run" / "a.txt" / "inner.txt", "FOLDER WHERE A FILE GOES");
    writeFile(dest / ".artifacts" / "footage" / "run" / "sub", "FILE WHERE A FOLDER GOES");
    REQUIRE_EQ(evidence(dest, ".artifacts/footage"), std::string{});
    REQUIRE_EQ(readFile(dest / ".artifacts" / "footage" / "old.txt"), "OLD");
    REQUIRE_EQ(readFile(dest / ".artifacts" / "footage" / "run" / "a.txt"), "A");
    REQUIRE_EQ(readFile(dest / ".artifacts" / "footage" / "run" / "sub" / "b.txt"), "B");
    REQUIRE(!anyStagingBelow(dest));

    const auto rootFile = base / "root-file";
    writeFile(rootFile / ".artifacts" / "footage", "FILE AT THE ROOT");
    REQUIRE_EQ(evidence(rootFile, ".artifacts/footage"), std::string{});
    REQUIRE_EQ(readFile(rootFile / ".artifacts" / "footage" / "run" / "a.txt"), "A");

    const auto single = base / "single";
    writeFile(single / ".artifacts" / "single.txt", "OLD");
    REQUIRE_EQ(evidence(single, ".artifacts/single.txt"), std::string{});
    REQUIRE_EQ(readFile(single / ".artifacts" / "single.txt"), "S");
    std::filesystem::remove(single / ".artifacts" / "single.txt");
    writeFile(single / ".artifacts" / "single.txt" / "inner", "FOLDER");
    REQUIRE_EQ(evidence(single, ".artifacts/single.txt"), std::string{});
    REQUIRE_EQ(readFile(single / ".artifacts" / "single.txt"), "S");

    const auto linked = base / "linked";
    const auto outside = base / "outside";
    std::filesystem::create_directories(outside);
    std::filesystem::create_directories(linked / ".artifacts");
    std::filesystem::create_directory_symlink(outside, linked / ".artifacts" / "footage");
    REQUIRE(evidence(linked, ".artifacts/footage").find("a symbolic link stands in the export destination") !=
            std::string::npos);
    REQUIRE(std::filesystem::is_empty(outside));

    const auto between = base / "between";
    writeFile(between / ".artifacts", "NOT A FOLDER");
    REQUIRE_EQ(evidence(between, ".artifacts/footage"),
               "a symbolic link or file stands in the export destination: " + (between / ".artifacts").string());
    REQUIRE_EQ(readFile(between / ".artifacts"), "NOT A FOLDER");

    writeFile(ws / "target" / "release" / "seeddesk", "NEW");
    const auto locked = base / "locked";
    writeFile(locked / "target" / "release" / "sealed" / "kept.txt", "OLD");
    REQUIRE_EQ(chmod((locked / "target" / "release" / "sealed").c_str(), 0), 0);
    REQUIRE_EQ(exportWorkspacePaths(Host("local"), ws, {"target/release"}, locked).size(), std::size_t{1});
    REQUIRE_EQ(readFile(locked / "target" / "release" / "seeddesk"), "NEW");
    REQUIRE(!std::filesystem::exists(locked / "target" / "release" / "sealed"));
}

// openCallerFolder resolves a path as the caller sees it, below the caller's root, never through a link.
void testOpenCallerFolderResolvesBelowTheCallersRoot()
{
    TempDir dir("caller-root");
    const auto root = std::filesystem::canonical(dir.path);
    std::filesystem::create_directories(root / "a" / "b");
    std::filesystem::create_directory_symlink(root / "a" / "b", root / "a" / "link");
    writeFile(root / "a" / "file", "F");
    const HeldFolder held(open(root.c_str(), O_PATH | O_DIRECTORY | O_CLOEXEC), root);
    REQUIRE(held.fd() >= 0);
    const auto opened = [&](const std::filesystem::path& path, CallerFolderNeed need,
                            std::filesystem::path& found) -> std::string {
        return thrownBy([&] { HeldFolder(openCallerFolder(held.fd(), path, need, found), path); });
    };
    std::filesystem::path found;
    REQUIRE_EQ(opened("/a/b", CallerFolderNeed::Folder, found), std::string{});
    REQUIRE_EQ(found, std::filesystem::path("/a/b"));
    REQUIRE(opened("/a/link", CallerFolderNeed::Folder, found).find("is reached through a symbolic link") !=
            std::string::npos);
    REQUIRE(opened("/a/missing", CallerFolderNeed::Folder, found).find("does not exist for the requesting program") !=
            std::string::npos);
    REQUIRE_EQ(opened("/a/missing/deeper/dest", CallerFolderNeed::NearestFolder, found), std::string{});
    REQUIRE_EQ(found, std::filesystem::path("/a"));
    REQUIRE(opened("/a/file", CallerFolderNeed::Folder, found).find("is not a folder") != std::string::npos);
}

// A program in SDScheduler's own view is not restricted, whatever it names; a program that ended is refused.
void testCallerFolderForThisProcessAndOneThatEnded()
{
    const int self = static_cast<int>(syscall(SYS_pidfd_open, getpid(), 0));
    REQUIRE(self >= 0);
    REQUIRE(!callerFolderFor(getpid(), self, "/nowhere/at/all", CallerFolderNeed::Folder).restricted);
    close(self);

    TempDir dir("caller-ended");
    const pid_t child = fork();
    REQUIRE(child >= 0);
    if (child == 0) {
        _exit(0);
    }
    const int pidfd = static_cast<int>(syscall(SYS_pidfd_open, child, 0));
    REQUIRE(pidfd >= 0);
    int status = 0;
    REQUIRE_EQ(waitpid(child, &status, 0), child);
    const auto refusal =
        thrownBy([&] { static_cast<void>(callerFolderFor(child, pidfd, dir.path, CallerFolderNeed::Folder)); });
    REQUIRE(refusal.find("ended") != std::string::npos);
    close(pidfd);
}

void testPeerPidfdOfASocketPair()
{
    int sockets[2];
    REQUIRE_EQ(socketpair(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0, sockets), 0);
    int pidfd = -1;
    socklen_t size = sizeof pidfd;
    REQUIRE_EQ(getsockopt(sockets[0], SOL_SOCKET, 77 /* SO_PEERPIDFD */, &pidfd, &size), 0);
    REQUIRE(pidfd >= 0);
    REQUIRE_EQ(syscall(SYS_pidfd_send_signal, pidfd, 0, nullptr, 0), 0L);
    close(pidfd);
    close(sockets[0]);
    close(sockets[1]);
}

// A program in a sandbox may name only a folder it sees writable, at the same path, as the same folder.
void testCallerFolderInARealSandbox()
{
    if (!nestedSandboxAllowed()) {
        std::cout << "caller's view: nested sandboxes are not allowed here; live bwrap skipped\n";
        return;
    }
    TempDir dir("caller-sandbox");
    const auto tmp = std::filesystem::canonical(dir.path);
    for (const auto* folder : {"wt", "ro", "home/x", "victim"}) {
        std::filesystem::create_directories(tmp / folder);
    }
    writeFile(tmp / "ro" / "kept.txt", "RO");
    std::filesystem::create_directory_symlink(tmp / "ro", tmp / "wt" / "link");
    const auto before = treeBelow(tmp);

    struct Sandbox
    {
        pid_t bwrap = -1;
        int input = -1;
        pid_t child = -1;
        int pidfd = -1;
    };
    const auto start = [&](const std::vector<std::string>& binds) {
        std::vector<std::string> args{"/usr/bin/bwrap", "--unshare-user", "--unshare-pid", "--die-with-parent",
                                      "--info-fd", "3", "--ro-bind", "/", "/", "--dev", "/dev", "--proc", "/proc",
                                      "--tmpfs", (tmp / "home").string(), "--dir", (tmp / "home" / "x").string()};
        args.insert(args.end(), binds.begin(), binds.end());
        args.insert(args.end(), {"--", "/bin/sh", "-c", "echo ready; read _"});
        std::vector<char*> argv;
        for (auto& arg : args) {
            argv.push_back(arg.data());
        }
        argv.push_back(nullptr);
        int input[2];
        int output[2];
        int info[2];
        REQUIRE_EQ(pipe2(input, O_CLOEXEC), 0);
        REQUIRE_EQ(pipe2(output, O_CLOEXEC), 0);
        REQUIRE_EQ(pipe2(info, O_CLOEXEC), 0);
        posix_spawn_file_actions_t actions;
        posix_spawn_file_actions_init(&actions);
        posix_spawn_file_actions_adddup2(&actions, input[0], STDIN_FILENO);
        posix_spawn_file_actions_adddup2(&actions, output[1], STDOUT_FILENO);
        posix_spawn_file_actions_adddup2(&actions, info[1], 3);
        Sandbox sandbox;
        REQUIRE_EQ(posix_spawn(&sandbox.bwrap, argv[0], &actions, nullptr, argv.data(), environ), 0);
        posix_spawn_file_actions_destroy(&actions);
        close(input[0]);
        close(output[1]);
        close(info[1]);
        sandbox.input = input[1];
        std::string said;
        char ch = 0;
        while (said.find('\n') == std::string::npos && read(output[0], &ch, 1) == 1) {
            said.push_back(ch);
        }
        REQUIRE_EQ(said, std::string("ready\n"));
        close(output[0]);
        // The sandbox's own processes may hold the info descriptor open, so its end is the closing brace.
        std::string infoText;
        while (infoText.find('}') == std::string::npos && read(info[0], &ch, 1) == 1) {
            infoText.push_back(ch);
        }
        close(info[0]);
        sandbox.child = nlohmann::json::parse(infoText).at("child-pid").get<pid_t>();
        sandbox.pidfd = static_cast<int>(syscall(SYS_pidfd_open, sandbox.child, 0));
        REQUIRE(sandbox.pidfd >= 0);
        return sandbox;
    };
    // Bubblewrap may end before its first process has: the pidfd turns readable once that one ended too.
    const auto stop = [](Sandbox& sandbox) {
        close(sandbox.input);
        int status = 0;
        REQUIRE_EQ(waitpid(sandbox.bwrap, &status, 0), sandbox.bwrap);
        pollfd ended{sandbox.pidfd, POLLIN, 0};
        REQUIRE_EQ(poll(&ended, 1, -1), 1);
    };
    const auto refusalFor = [](const Sandbox& sandbox, const std::filesystem::path& path) {
        return thrownBy(
            [&] { static_cast<void>(callerFolderFor(sandbox.child, sandbox.pidfd, path, CallerFolderNeed::Folder)); });
    };

    auto sandbox = start({"--bind", (tmp / "wt").string(), (tmp / "wt").string()});
    const auto judged = callerFolderFor(sandbox.child, sandbox.pidfd, tmp / "wt", CallerFolderNeed::Folder);
    REQUIRE(judged.restricted);
    REQUIRE_EQ(judged.path, tmp / "wt");
    struct stat wt{};
    REQUIRE_EQ(stat((tmp / "wt").c_str(), &wt), 0);
    REQUIRE_EQ(judged.device, wt.st_dev);
    REQUIRE_EQ(judged.inode, wt.st_ino);
    REQUIRE_EQ(judged.mountId, mountIdForTest(tmp / "wt"));
    REQUIRE(refusalFor(sandbox, tmp / "ro").find("is read-only for the requesting program") != std::string::npos);
    REQUIRE(refusalFor(sandbox, tmp / "home" / "x").find("is not the same folder") != std::string::npos);
    REQUIRE(refusalFor(sandbox, tmp / "wt" / "link").find("is reached through a symbolic link") != std::string::npos);

    auto victim = start({"--bind", (tmp / "wt").string(), (tmp / "victim").string()});
    REQUIRE(refusalFor(victim, tmp / "victim").find("is not the same folder") != std::string::npos);
    stop(victim);
    close(victim.pidfd);

    stop(sandbox);
    const auto ended = refusalFor(sandbox, tmp / "wt");
    if (ended.find("ended") == std::string::npos) {
        throw std::runtime_error("an ended sandbox's program was judged: '" + ended + "'");
    }
    close(sandbox.pidfd);
    REQUIRE(treeBelow(tmp) == before);
}

void testCallerIdentityScriptedProcessView()
{
    const std::string chatA = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const std::string chatB = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    const auto makeEnv = [](const std::vector<std::pair<std::string, std::string>>& vars) {
        std::string out;
        for (const auto& [k, v] : vars) {
            out += k + "=" + v;
            out.push_back('\0');
        }
        return out;
    };
    const auto expectUnconfirmed = [](const std::optional<RequestIdentityFields>& result) {
        REQUIRE(result.has_value());
        REQUIRE_EQ(result->requestKind, std::string("unconfirmed"));
        REQUIRE(result->chatId.empty());
        REQUIRE(result->attemptId.empty());
    };

    // 1. No pidfd -> unconfirmed.
    {
        ProcessView view;
        view.relation = [](pid_t) { return ProcessRelation{1, 1}; };
        view.hold = [](pid_t) { return 1; };
        view.stillRuns = [](int) { return true; };
        view.sameUserNamespace = [](pid_t) { return true; };
        view.environment = [](pid_t) { return std::string(); };
        expectUnconfirmed(callerIdentityFor(PeerProcess{100, -1}, view));
    }

    // 2. Host program (depth 1, same user namespace, still running) -> std::nullopt.
    // 3. Same PID namespace but another user namespace -> unconfirmed.
    // 4. Ended caller -> unconfirmed.
    {
        bool sameUserNs = true;
        bool callerAlive = true;
        ProcessView view;
        view.relation = [](pid_t) { return ProcessRelation{1, 1}; };
        view.hold = [](pid_t) { return -1; };
        view.stillRuns = [&](int) { return callerAlive; };
        view.sameUserNamespace = [&](pid_t) { return sameUserNs; };
        view.environment = [](pid_t) { return std::nullopt; };
        REQUIRE(!callerIdentityFor(PeerProcess{100, 10}, view).has_value());

        sameUserNs = false;
        expectUnconfirmed(callerIdentityFor(PeerProcess{100, 10}, view));

        sameUserNs = true;
        callerAlive = false;
        expectUnconfirmed(callerIdentityFor(PeerProcess{100, 10}, view));
    }

    // 5. Parent two levels up and five levels up.
    for (int depthSteps : {2, 5}) {
        int heldCount = 0;
        int releasedCount = 0;
        std::map<pid_t, ProcessRelation> tree;
        const pid_t outerPid = 1000;
        tree[outerPid] = ProcessRelation{1, 1};
        for (int i = 1; i <= depthSteps; ++i) {
            tree[outerPid + i] = ProcessRelation{outerPid + i - 1, 2};
        }
        const std::string outerEnv = makeEnv({
            {"PATH", "/usr/bin"},
            {"SEEDDESK_SDSCHEDULER_CHAT_ID", chatA},
            {"SEEDDESK_SDSCHEDULER_REQUEST_KIND", "authoritative_gate"},
            {"SEEDDESK_GATE_ATTEMPT_ID", "att-levels"},
        });
        ProcessView view;
        view.relation = [&](pid_t pid) -> std::optional<ProcessRelation> {
            const auto it = tree.find(pid);
            return it == tree.end() ? std::nullopt : std::optional<ProcessRelation>(it->second);
        };
        view.hold = [&](pid_t pid) {
            ++heldCount;
            return static_cast<int>(pid);
        };
        view.release = [&](int) { ++releasedCount; };
        view.stillRuns = [](int) { return true; };
        view.sameUserNamespace = [](pid_t) { return false; };
        view.environment = [&](pid_t pid) -> std::optional<std::string> {
            if (pid == outerPid) {
                return outerEnv;
            }
            return std::nullopt;
        };
        const auto id = callerIdentityFor(PeerProcess{outerPid + depthSteps, 50}, view);
        REQUIRE(id.has_value());
        REQUIRE_EQ(id->chatId, chatA);
        REQUIRE_EQ(id->requestKind, std::string("authoritative_gate"));
        REQUIRE_EQ(id->attemptId, std::string("att-levels"));
        REQUIRE_EQ(heldCount, releasedCount);
    }

    // 6. Parent changes once between the two reads: climb restarts from caller and reads the real sandbox,
    // never the recycled PID that took the old parent's number.
    {
        int callerReads = 0;
        int heldCount = 0;
        int releasedCount = 0;
        bool imposterEnvRead = false;
        ProcessView view;
        view.relation = [&](pid_t pid) -> std::optional<ProcessRelation> {
            if (pid == 302) {
                ++callerReads;
                // First read sees old parent 301; second read (after hold(301)) sees reparented 300.
                return ProcessRelation{callerReads == 1 ? 301 : 300, 2};
            }
            if (pid == 301 || pid == 300) {
                return ProcessRelation{1, 1};
            }
            return std::nullopt;
        };
        view.hold = [&](pid_t pid) {
            ++heldCount;
            return static_cast<int>(pid);
        };
        view.release = [&](int) { ++releasedCount; };
        view.stillRuns = [](int) { return true; };
        view.sameUserNamespace = [](pid_t) { return false; };
        view.environment = [&](pid_t pid) -> std::optional<std::string> {
            if (pid == 301) {
                imposterEnvRead = true;
                return makeEnv({{"SEEDDESK_SDSCHEDULER_CHAT_ID", chatB},
                                {"SEEDDESK_SDSCHEDULER_REQUEST_KIND", "authoritative_gate"}});
            }
            if (pid == 300) {
                return makeEnv({{"SEEDDESK_SDSCHEDULER_CHAT_ID", chatA},
                                {"SEEDDESK_SDSCHEDULER_REQUEST_KIND", "focused_command"},
                                {"SEEDDESK_GATE_ATTEMPT_ID", "att-real"}});
            }
            return std::nullopt;
        };
        const auto id = callerIdentityFor(PeerProcess{302, 50}, view);
        REQUIRE(id.has_value());
        REQUIRE(!imposterEnvRead);
        REQUIRE_EQ(id->chatId, chatA);
        REQUIRE_EQ(id->requestKind, std::string("focused_command"));
        REQUIRE_EQ(id->attemptId, std::string("att-real"));
        REQUIRE_EQ(heldCount, releasedCount);
    }

    // 7. Parent changes every time -> stops at step limit and returns unconfirmed.
    {
        int reads = 0;
        int heldCount = 0;
        int releasedCount = 0;
        ProcessView view;
        view.relation = [&](pid_t pid) -> std::optional<ProcessRelation> {
            if (pid == 402) {
                ++reads;
                return ProcessRelation{(reads % 2 == 1) ? 401 : 403, 2};
            }
            return ProcessRelation{1, 1};
        };
        view.hold = [&](pid_t pid) {
            ++heldCount;
            return static_cast<int>(pid);
        };
        view.release = [&](int) { ++releasedCount; };
        view.stillRuns = [](int) { return true; };
        view.sameUserNamespace = [](pid_t) { return false; };
        view.environment = [&](pid_t) {
            return makeEnv({{"SEEDDESK_SDSCHEDULER_CHAT_ID", chatA}});
        };
        expectUnconfirmed(callerIdentityFor(PeerProcess{402, 50}, view));
        REQUIRE_EQ(heldCount, releasedCount);
    }

    // 8. Outer process ends after its environment was read -> never trusted; restarts and yields unconfirmed.
    {
        bool outerAlive = true;
        int heldCount = 0;
        int releasedCount = 0;
        ProcessView view;
        view.relation = [&](pid_t pid) -> std::optional<ProcessRelation> {
            if (pid == 601) {
                return ProcessRelation{outerAlive ? 600 : 602, 2};
            }
            if (pid == 600 || pid == 602) {
                return ProcessRelation{1, 1};
            }
            return std::nullopt;
        };
        view.hold = [&](pid_t pid) {
            ++heldCount;
            return static_cast<int>(pid);
        };
        view.release = [&](int) { ++releasedCount; };
        view.stillRuns = [&](int handle) { return handle != 600 || outerAlive; };
        view.sameUserNamespace = [](pid_t) { return false; };
        view.environment = [&](pid_t pid) -> std::optional<std::string> {
            if (pid == 600) {
                outerAlive = false;
                return makeEnv({{"SEEDDESK_SDSCHEDULER_CHAT_ID", chatA},
                                {"SEEDDESK_SDSCHEDULER_REQUEST_KIND", "authoritative_gate"}});
            }
            return std::string();
        };
        expectUnconfirmed(callerIdentityFor(PeerProcess{601, 50}, view));
        REQUIRE_EQ(heldCount, releasedCount);
    }

    // 9. Missing, doubled, and malformed outer environment variables.
    const auto withOuterEnv = [&](const std::string& envBytes) {
        ProcessView view;
        view.relation = [](pid_t pid) -> std::optional<ProcessRelation> {
            return pid == 701 ? ProcessRelation{700, 2} : ProcessRelation{1, 1};
        };
        view.hold = [](pid_t pid) { return static_cast<int>(pid); };
        view.stillRuns = [](int) { return true; };
        view.sameUserNamespace = [](pid_t) { return false; };
        view.environment = [&](pid_t) { return envBytes; };
        return callerIdentityFor(PeerProcess{701, 50}, view);
    };

    // Neither chat nor kind (even with a valid attempt) -> unconfirmed and empty attempt.
    expectUnconfirmed(withOuterEnv(makeEnv({{"SEEDDESK_GATE_ATTEMPT_ID", "att-only"}})));
    // Chat alone (like flake soak).
    {
        const auto id = withOuterEnv(makeEnv({{"SEEDDESK_SDSCHEDULER_CHAT_ID", chatA}}));
        REQUIRE(id.has_value());
        REQUIRE_EQ(id->chatId, chatA);
        REQUIRE(id->requestKind.empty());
        REQUIRE(id->attemptId.empty());
    }
    // Kind + attempt without chat (like merge_manager).
    {
        const auto id = withOuterEnv(makeEnv({
            {"SEEDDESK_SDSCHEDULER_REQUEST_KIND", "merge_manager"},
            {"SEEDDESK_GATE_ATTEMPT_ID", "mm-1"},
        }));
        REQUIRE(id.has_value());
        REQUIRE(id->chatId.empty());
        REQUIRE_EQ(id->requestKind, std::string("merge_manager"));
        REQUIRE_EQ(id->attemptId, std::string("mm-1"));
    }
    // Doubled chat is dropped while single valid kind remains.
    {
        const auto id = withOuterEnv(makeEnv({
            {"SEEDDESK_SDSCHEDULER_CHAT_ID", chatA},
            {"SEEDDESK_SDSCHEDULER_CHAT_ID", chatB},
            {"SEEDDESK_SDSCHEDULER_REQUEST_KIND", "authoritative_gate"},
        }));
        REQUIRE(id.has_value());
        REQUIRE(id->chatId.empty());
        REQUIRE_EQ(id->requestKind, std::string("authoritative_gate"));
    }
    // Doubled kind and doubled attempt are each dropped while single valid chat remains.
    {
        const auto id = withOuterEnv(makeEnv({
            {"SEEDDESK_SDSCHEDULER_CHAT_ID", chatA},
            {"SEEDDESK_SDSCHEDULER_REQUEST_KIND", "authoritative_gate"},
            {"SEEDDESK_SDSCHEDULER_REQUEST_KIND", "focused_command"},
            {"SEEDDESK_GATE_ATTEMPT_ID", "att-1"},
            {"SEEDDESK_GATE_ATTEMPT_ID", "att-2"},
        }));
        REQUIRE(id.has_value());
        REQUIRE_EQ(id->chatId, chatA);
        REQUIRE(id->requestKind.empty());
        REQUIRE(id->attemptId.empty());
    }
    // Malformed variables are rejected individually; when neither chat nor kind passes -> unconfirmed.
    {
        const auto id = withOuterEnv(makeEnv({
            {"SEEDDESK_SDSCHEDULER_CHAT_ID", chatA},
            {"SEEDDESK_SDSCHEDULER_REQUEST_KIND", "BAD KIND"},
            {"SEEDDESK_GATE_ATTEMPT_ID", "bad\nattempt"},
        }));
        REQUIRE(id.has_value());
        REQUIRE_EQ(id->chatId, chatA);
        REQUIRE(id->requestKind.empty());
        REQUIRE(id->attemptId.empty());
    }
    expectUnconfirmed(withOuterEnv(makeEnv({
        {"SEEDDESK_SDSCHEDULER_CHAT_ID", "not-32-hex"},
        {"SEEDDESK_SDSCHEDULER_REQUEST_KIND", "UPPER"},
        {"SEEDDESK_GATE_ATTEMPT_ID", "valid-att"},
    })));
}

void checkCallerIdentityInARealSandbox(bool throughEntry)
{
    const std::string chatA = "11111111111111111111111111111111";
    const std::string chatB = "22222222222222222222222222222222";
    TempDir dir("caller-id-bwrap");
    const auto tmp = std::filesystem::canonical(dir.path);
    // A stand-in for the installed user-namespace entry, which records that it ran and becomes what it is given.
    const auto entry = tmp / "entry";
    const auto entered = tmp / "entered";
    std::vector<std::string> prefix;
    if (throughEntry) {
        writeFile(entry, "#!/bin/sh\n: > '" + entered.string() + "'\nexec \"$@\"\n");
        REQUIRE_EQ(chmod(entry.c_str(), 0700), 0);
        prefix = userNamespacePrefix();
        prefix.back() = entry.string();
    }
    const auto sockPath = tmp / "probe.sock";
    const FileDescriptor listening = bindUnixListener(sockPath, 0600);

    const auto acceptPeer = [&](std::optional<FileDescriptor>& connOut) -> PeerProcess {
        pollfd pfd{listening.get(), POLLIN, 0};
        REQUIRE_EQ(poll(&pfd, 1, 30000), 1);
        connOut.emplace(accept4(listening.get(), nullptr, nullptr, SOCK_CLOEXEC));
        REQUIRE(connOut->get() >= 0);
        PeerProcess peer;
        ucred cred{};
        socklen_t credSize = sizeof cred;
        REQUIRE_EQ(getsockopt(connOut->get(), SOL_SOCKET, SO_PEERCRED, &cred, &credSize), 0);
        peer.pid = cred.pid;
        int pidfd = -1;
        socklen_t pidfdSize = sizeof pidfd;
        REQUIRE_EQ(getsockopt(connOut->get(), SOL_SOCKET, SO_PEERPIDFD, &pidfd, &pidfdSize), 0);
        REQUIRE(pidfd >= 0);
        peer.pidfd = pidfd;
        return peer;
    };

    // Host program outside any sandbox returns std::nullopt.
    {
        FileDescriptor client(socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0));
        REQUIRE(client.get() >= 0);
        REQUIRE_EQ(connectUnixSocket(client.get(), sockPath), 0);
        std::optional<FileDescriptor> conn;
        const PeerProcess peer = acceptPeer(conn);
        const FileDescriptor peerPidfd(peer.pidfd);
        REQUIRE(!callerIdentityFor(peer).has_value());
    }

    const auto spawnBwrap = [&](const std::vector<std::pair<std::string, std::string>>& extraEnv,
                                const std::string& pythonScript) -> pid_t {
        auto args = prefix;
        args.insert(args.end(), {
            "/usr/bin/bwrap", "--unshare-user", "--unshare-pid", "--die-with-parent",
            "--ro-bind", "/", "/", "--dev", "/dev", "--proc", "/proc",
            "--ro-bind", tmp.string(), tmp.string(),
            "--", "/usr/bin/python3", "-B", "-c", pythonScript, sockPath.string(),
        });
        std::vector<char*> argv;
        for (auto& arg : args) {
            argv.push_back(arg.data());
        }
        argv.push_back(nullptr);

        std::vector<std::string> envStrings;
        for (char** entry = environ; entry && *entry; ++entry) {
            const std::string_view item(*entry);
            if (item.rfind("SEEDDESK_SDSCHEDULER_CHAT_ID=", 0) == 0 ||
                item.rfind("SEEDDESK_SDSCHEDULER_REQUEST_KIND=", 0) == 0 ||
                item.rfind("SEEDDESK_GATE_ATTEMPT_ID=", 0) == 0) {
                continue;
            }
            envStrings.emplace_back(item);
        }
        for (const auto& [k, v] : extraEnv) {
            envStrings.push_back(k + "=" + v);
        }
        std::vector<char*> envp;
        for (auto& s : envStrings) {
            envp.push_back(s.data());
        }
        envp.push_back(nullptr);

        pid_t child = -1;
        REQUIRE_EQ(posix_spawn(&child, argv[0], nullptr, nullptr, argv.data(), envp.data()), 0);
        return child;
    };

    const auto reapBwrap = [](pid_t bwrap) {
        int status = 0;
        REQUIRE_EQ(waitpid(bwrap, &status, 0), bwrap);
    };

    const std::vector<std::pair<std::string, std::string>> creatorEnv{
        {"SEEDDESK_SDSCHEDULER_CHAT_ID", chatA},
        {"SEEDDESK_SDSCHEDULER_REQUEST_KIND", "authoritative_gate"},
        {"SEEDDESK_GATE_ATTEMPT_ID", "real-att-1"},
    };

    // 1. Creator's values are returned even when the sandboxed caller overwrites/clears its own environment.
    {
        const std::string script =
            "import os, subprocess, sys\n"
            "os.environ['SEEDDESK_SDSCHEDULER_CHAT_ID'] = '" + chatB + "'\n"
            "os.environ['SEEDDESK_SDSCHEDULER_REQUEST_KIND'] = 'merge_manager'\n"
            "os.environ['SEEDDESK_GATE_ATTEMPT_ID'] = 'forged'\n"
            "inner = 'import os, socket, sys; os.chdir(os.path.dirname(sys.argv[1])); "
            "s = socket.socket(socket.AF_UNIX); s.connect(os.path.basename(sys.argv[1])); s.recv(1)'\n"
            "subprocess.run(['/usr/bin/python3', '-B', '-c', inner, sys.argv[1]], env={}, check=True)\n";
        const pid_t bwrap = spawnBwrap(creatorEnv, script);
        std::optional<FileDescriptor> conn;
        const PeerProcess peer = acceptPeer(conn);
        const FileDescriptor peerPidfd(peer.pidfd);
        const auto id = callerIdentityFor(peer);
        conn.reset();
        reapBwrap(bwrap);
        REQUIRE(id.has_value());
        REQUIRE_EQ(id->chatId, chatA);
        REQUIRE_EQ(id->requestKind, std::string("authoritative_gate"));
        REQUIRE_EQ(id->attemptId, std::string("real-att-1"));
    }

    // 2. Nested Bubblewrap with different environment variables still yields the outermost creator's values.
    {
        const std::string script =
            "import os, subprocess, sys\n"
            "env = dict(os.environ)\n"
            "env['SEEDDESK_SDSCHEDULER_CHAT_ID'] = '" + chatB + "'\n"
            "env['SEEDDESK_SDSCHEDULER_REQUEST_KIND'] = 'merge_manager'\n"
            "env['SEEDDESK_GATE_ATTEMPT_ID'] = 'nested-att'\n"
            "inner = 'import os, socket, sys; os.chdir(os.path.dirname(sys.argv[1])); "
            "s = socket.socket(socket.AF_UNIX); s.connect(os.path.basename(sys.argv[1])); s.recv(1)'\n"
            "subprocess.run([\n"
            "    '/usr/bin/bwrap', '--unshare-user', '--unshare-pid', '--die-with-parent',\n"
            "    '--ro-bind', '/', '/', '--dev', '/dev', '--proc', '/proc',\n"
            "    '--ro-bind', '" + tmp.string() + "', '" + tmp.string() + "',\n"
            "    '--', '/usr/bin/python3', '-B', '-c', inner, sys.argv[1],\n"
            "], env=env, check=True)\n";
        const pid_t bwrap = spawnBwrap(creatorEnv, script);
        std::optional<FileDescriptor> conn;
        const PeerProcess peer = acceptPeer(conn);
        const FileDescriptor peerPidfd(peer.pidfd);
        const auto id = callerIdentityFor(peer);
        conn.reset();
        reapBwrap(bwrap);
        REQUIRE(id.has_value());
        REQUIRE_EQ(id->chatId, chatA);
        REQUIRE_EQ(id->requestKind, std::string("authoritative_gate"));
        REQUIRE_EQ(id->attemptId, std::string("real-att-1"));
    }

    // 3. A grandchild whose parent exited and was reaped inside the sandbox (using the parent's pid captured
    // before forking) still walks to the outer sandbox creator.
    {
        const std::string script =
            "import os, socket, sys\n"
            "reaped_r, reaped_w = os.pipe()\n"
            "done_r, done_w = os.pipe()\n"
            "mid = os.fork()\n"
            "if mid == 0:\n"
            "    os.close(reaped_w)\n"
            "    os.close(done_r)\n"
            "    mid_pid = os.getpid()\n"
            "    gc = os.fork()\n"
            "    if gc == 0:\n"
            "        data = os.read(reaped_r, 8)\n"
            "        os.close(reaped_r)\n"
            "        assert data == b'reaped\\n' and os.getppid() != mid_pid\n"
            "        os.chdir(os.path.dirname(sys.argv[1]))\n"
            "        s = socket.socket(socket.AF_UNIX)\n"
            "        s.connect(os.path.basename(sys.argv[1]))\n"
            "        s.recv(1)\n"
            "        os.close(done_w)\n"
            "        os._exit(0)\n"
            "    os.close(reaped_r)\n"
            "    os.close(done_w)\n"
            "    os._exit(0)\n"
            "os.close(reaped_r)\n"
            "os.close(done_w)\n"
            "os.waitpid(mid, 0)\n"
            "os.write(reaped_w, b'reaped\\n')\n"
            "os.close(reaped_w)\n"
            "os.read(done_r, 1)\n"
            "os.close(done_r)\n";
        const pid_t bwrap = spawnBwrap(creatorEnv, script);
        std::optional<FileDescriptor> conn;
        const PeerProcess peer = acceptPeer(conn);
        const FileDescriptor peerPidfd(peer.pidfd);
        const auto id = callerIdentityFor(peer);
        conn.reset();
        reapBwrap(bwrap);
        REQUIRE(id.has_value());
        REQUIRE_EQ(id->chatId, chatA);
        REQUIRE_EQ(id->requestKind, std::string("authoritative_gate"));
        REQUIRE_EQ(id->attemptId, std::string("real-att-1"));
    }

    // 4. Sandbox with no identity variables -> unconfirmed.
    // 5. Ended sandbox -> unconfirmed once its process exits.
    {
        const std::string script =
            "import os, socket, sys; os.chdir(os.path.dirname(sys.argv[1])); "
            "s = socket.socket(socket.AF_UNIX); s.connect(os.path.basename(sys.argv[1])); s.recv(1)";
        const pid_t bwrap = spawnBwrap({}, script);
        std::optional<FileDescriptor> conn;
        const PeerProcess peer = acceptPeer(conn);
        const FileDescriptor peerPidfd(peer.pidfd);
        const auto unsetId = callerIdentityFor(peer);
        REQUIRE(unsetId.has_value());
        REQUIRE_EQ(unsetId->requestKind, std::string("unconfirmed"));
        REQUIRE(unsetId->chatId.empty());
        REQUIRE(unsetId->attemptId.empty());

        conn.reset();
        reapBwrap(bwrap);
        pollfd ended{peer.pidfd, POLLIN, 0};
        REQUIRE_EQ(poll(&ended, 1, 30000), 1);

        const auto endedId = callerIdentityFor(peer);
        REQUIRE(endedId.has_value());
        REQUIRE_EQ(endedId->requestKind, std::string("unconfirmed"));
        REQUIRE(endedId->chatId.empty());
        REQUIRE(endedId->attemptId.empty());
    }
    REQUIRE_EQ(std::filesystem::exists(entered), throughEntry);
}

// Who started a sandbox is read from its outermost process, so it stays the same when that process began as the
// user-namespace entry.
void testCallerIdentityInARealSandbox()
{
    if (!nestedSandboxAllowed()) {
        std::cout << "caller identity: nested sandboxes are not allowed here; live bwrap skipped\n";
        return;
    }
    checkCallerIdentityInARealSandbox(false);
    checkCallerIdentityInARealSandbox(true);
}

void testServiceEnforcesSandboxCallerIdentity()
{
    const std::string realChat = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const std::string forgedChat = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    const std::string otherChat = "cccccccccccccccccccccccccccccccc";
    const std::string ownAttempt = "sandbox-attempt-own";

    SimulatedServiceFixture f("sandbox-identity-svc", Clock::time_point{std::chrono::seconds(9000)}, 4);
    const auto repo = f.root / "repo";
    initGitRepo(repo, true);
    writeSimpleJobDefs(repo, {{{"id", "j1"}, {"kind", "tests"}, {"command", "true"}}});
    writeFile(repo / "tjm.json", R"({"a.txt": {"jobs": ["j1"]}})");
    writeFile(repo / "a.txt", "v1\n");
    const auto base = commitAll(repo);
    writeFile(repo / "a.txt", "v2\n");
    commitAll(repo, "change");

    const auto folderNamedForRealChat = f.root / ("chat-7-" + realChat) / "SeedDesk";
    std::filesystem::create_directories(folderNamedForRealChat);

    f.config.runtimeDir = f.root / "runtime";
    f.addRunner("local", RunnerOpts{}.cpu(8.0f, 8, 80.0f).ram(8'000 * mib, 16'000 * mib));
    f.start({}, false);

    f.installSimulatedHooks(
        nullptr,
        [&](const Request&, const Decision& decision, const TestCase&) {
            f.completeOk(decision.run.id, 0.5);
            f.wakeup->changed.notify_one();
        },
        [&](const std::string&, const std::string& runId) {
            f.completeFail(runId, 137, {}, 0.1);
            f.wakeup->changed.notify_one();
        });

    auto& service = *f.service;
    const auto waitPassed = [&](std::uint64_t requestId) {
        const auto waited = service.answer({{"command", "wait"}, {"id", requestId}}, nullptr);
        REQUIRE_EQ(waited.at("state").get<std::string>(), std::string("passed"));
    };

    const RequestIdentityFields sandboxId{ownAttempt, "authoritative_gate", realChat};
    const RequestIdentityFields unconfirmedId{"", "unconfirmed", ""};

    std::thread loop([&] { service.run(); });
    try {
        // 1. Sandboxed submit overwrites forged chat, kind and attempt; omitted attempt stays empty.
        const auto s1 = service.answer(
            {{"command", "submit"},
             {"worktree", repo.string()},
             {"base", base},
             {"replaceable", false},
             {"chat_id", forgedChat},
             {"request_kind", "merge_manager"},
             {"attempt_id", "forged-attempt"}},
            nullptr, false, std::nullopt, sandboxId);
        REQUIRE(!s1.contains("error"));
        const auto id1 = s1.at("id").get<std::uint64_t>();
        const auto st1 = service.answer({{"command", "status"}, {"id", id1}}, nullptr);
        REQUIRE_EQ(st1.at("chat_id").get<std::string>(), realChat);
        REQUIRE_EQ(st1.at("request_kind").get<std::string>(), std::string("authoritative_gate"));
        REQUIRE_EQ(st1.at("attempt_id").get<std::string>(), ownAttempt);

        const auto s2 = service.answer(
            {{"command", "submit"},
             {"worktree", repo.string()},
             {"base", base},
             {"replaceable", false},
             {"chat_id", forgedChat},
             {"request_kind", "merge_manager"}},
            nullptr, false, std::nullopt, sandboxId);
        REQUIRE(!s2.contains("error"));
        const auto id2 = s2.at("id").get<std::uint64_t>();
        const auto st2 = service.answer({{"command", "status"}, {"id", id2}}, nullptr);
        REQUIRE_EQ(st2.at("chat_id").get<std::string>(), realChat);
        REQUIRE_EQ(st2.at("request_kind").get<std::string>(), std::string("authoritative_gate"));
        REQUIRE(!st2.contains("attempt_id"));

        // 2. Sandboxed run follows the same identity rules.
        const auto r1 = service.answer(
            {{"command", "run"},
             {"workdir", repo.string()},
             {"exec", "true"},
             {"chat_id", forgedChat},
             {"request_kind", "release_gate"},
             {"attempt_id", "forged-attempt"}},
            nullptr, false, std::nullopt, sandboxId);
        REQUIRE(!r1.contains("error"));
        const auto rid1 = r1.at("id").get<std::uint64_t>();
        const auto rst1 = service.answer({{"command", "status"}, {"id", rid1}}, nullptr);
        REQUIRE_EQ(rst1.at("chat_id").get<std::string>(), realChat);
        REQUIRE_EQ(rst1.at("request_kind").get<std::string>(), std::string("authoritative_gate"));
        REQUIRE_EQ(rst1.at("attempt_id").get<std::string>(), ownAttempt);

        const auto r2 = service.answer(
            {{"command", "run"},
             {"workdir", repo.string()},
             {"exec", "true"},
             {"chat_id", forgedChat}},
            nullptr, false, std::nullopt, sandboxId);
        REQUIRE(!r2.contains("error"));
        const auto rid2 = r2.at("id").get<std::uint64_t>();
        const auto rst2 = service.answer({{"command", "status"}, {"id", rid2}}, nullptr);
        REQUIRE_EQ(rst2.at("chat_id").get<std::string>(), realChat);
        REQUIRE_EQ(rst2.at("request_kind").get<std::string>(), std::string("authoritative_gate"));
        REQUIRE(!rst2.contains("attempt_id"));

        // 3. accept_known_advisories refusal judges declared fields before sandbox identity replacement.
        const auto advRefused = service.answer(
            {{"command", "submit"},
             {"worktree", repo.string()},
             {"base", base},
             {"jobs", {"j1"}},
             {"record_proofs", false},
             {"export_dir", repo.string()},
             {"export_paths", {"target/out"}},
             {"accept_known_advisories", true},
             {"request_kind", "authoritative_gate"}},
            nullptr, false, std::nullopt, sandboxId);
        REQUIRE(advRefused.contains("error"));
        REQUIRE(advRefused.at("error").get<std::string>().find("advisory") != std::string::npos);

        const auto advAllowed = service.answer(
            {{"command", "submit"},
             {"worktree", repo.string()},
             {"base", base},
             {"replaceable", false},
             {"jobs", {"j1"}},
             {"record_proofs", false},
             {"export_dir", repo.string()},
             {"export_paths", {"target/out"}},
             {"accept_known_advisories", true}},
            nullptr, false, std::nullopt, sandboxId);
        REQUIRE(!advAllowed.contains("error"));
        const auto advId = advAllowed.at("id").get<std::uint64_t>();
        const auto advStatus = service.answer({{"command", "status"}, {"id", advId}}, nullptr);
        REQUIRE_EQ(advStatus.at("chat_id").get<std::string>(), realChat);
        REQUIRE_EQ(advStatus.at("request_kind").get<std::string>(), std::string("authoritative_gate"));
        REQUIRE(!advStatus.contains("attempt_id"));

        // 4. Complete id1 and confirm the ended request persisted on disk keeps the sandbox's chat and kind.
        waitPassed(id1);
        waitPassed(id2);
        waitPassed(rid1);
        waitPassed(rid2);
        static_cast<void>(service.answer({{"command", "wait"}, {"id", advId}}, nullptr));
        const auto onDisk = loadEndedRequestRecord(f.config.stateDir, id1);
        REQUIRE(onDisk.has_value());
        REQUIRE_EQ(onDisk->at("chat_id").get<std::string>(), realChat);
        REQUIRE_EQ(onDisk->at("request_kind").get<std::string>(), std::string("authoritative_gate"));
        REQUIRE_EQ(onDisk->at("attempt_id").get<std::string>(), ownAttempt);

        // 5. recent-requests by chat_id excludes a request whose folder alone names that chat.
        const RequestIdentityFields otherSandboxId{"", "focused_command", otherChat};
        const auto folderSpoof = service.answer(
            {{"command", "run"},
             {"workdir", folderNamedForRealChat.string()},
             {"exec", "true"},
             {"chat_id", realChat}},
            nullptr, false, std::nullopt, otherSandboxId);
        REQUIRE(!folderSpoof.contains("error"));
        const auto spoofId = folderSpoof.at("id").get<std::uint64_t>();
        waitPassed(spoofId);

        const auto recentForReal = service.answer(
            {{"command", "recent-requests"}, {"limit", 32}, {"chat_id", realChat}}, nullptr);
        REQUIRE(recentForReal.at("done").get<bool>());
        bool sawId1 = false;
        for (const auto& item : recentForReal.at("requests")) {
            const auto rid = item.at("id").get<std::uint64_t>();
            REQUIRE(rid != spoofId);
            REQUIRE_EQ(item.at("chat_id").get<std::string>(), realChat);
            if (rid == id1) {
                sawId1 = true;
            }
        }
        REQUIRE(sawId1);

        // 6. serveAttempt refuses a mismatched or missing sandbox attempt, accepts its own, sets sandbox
        // chat/kind, and allows reopening to take over from an earlier connection.
        const auto openAttempt = [&](const nlohmann::json& opening,
                                     const std::optional<RequestIdentityFields>& identity,
                                     std::optional<FileDescriptor>& clientOut, std::thread& threadOut) {
            int sv[2];
            REQUIRE_EQ(socketpair(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0, sv), 0);
            clientOut.emplace(sv[0]);
            const int serverFd = sv[1];
            threadOut = std::thread([&service, serverFd, opening, identity] {
                const FileDescriptor owned(serverFd);
                std::string buf;
                service.serveAttempt(owned.get(), opening, buf, [] { return false; }, identity);
            });
            std::string clientBuf;
            const auto line = receiveLine(clientOut->get(), clientBuf);
            REQUIRE(line.has_value());
            return nlohmann::json::parse(*line);
        };

        // Wrong attempt id -> refused with exact message.
        {
            std::optional<FileDescriptor> client;
            std::thread worker;
            const auto reply = openAttempt(
                {{"command", "attempt"}, {"attempt_id", "att-other"}, {"phase", "planning"}}, sandboxId, client,
                worker);
            REQUIRE_EQ(reply.at("error").get<std::string>(),
                       std::string("This sandbox was not started for attempt att-other, so SDScheduler does not open it"));
            client.reset();
            worker.join();
        }
        // Unconfirmed sandbox (no attempt) -> refused with exact message.
        {
            std::optional<FileDescriptor> client;
            std::thread worker;
            const auto reply = openAttempt(
                {{"command", "attempt"}, {"attempt_id", ownAttempt}, {"phase", "planning"}}, unconfirmedId, client,
                worker);
            REQUIRE_EQ(reply.at("error").get<std::string>(),
                       "This sandbox was not started for attempt " + ownAttempt + ", so SDScheduler does not open it");
            client.reset();
            worker.join();
        }
        // Own attempt accepted with forged chat/kind replaced by sandbox's, then reopened and taken over.
        {
            std::optional<FileDescriptor> firstClient;
            std::thread firstWorker;
            const auto opened1 = openAttempt(
                {{"command", "attempt"},
                 {"attempt_id", ownAttempt},
                 {"chat_id", forgedChat},
                 {"request_kind", "merge_manager"},
                 {"phase", "planning"}},
                sandboxId, firstClient, firstWorker);
            REQUIRE(opened1.value("done", false));
            const auto status1 = service.answer({{"command", "attempt-status"}, {"attempt_id", ownAttempt}}, nullptr);
            REQUIRE_EQ(status1.at("attempt").at("chat_id").get<std::string>(), realChat);
            REQUIRE_EQ(status1.at("attempt").at("request_kind").get<std::string>(), std::string("authoritative_gate"));
            REQUIRE_EQ(status1.at("attempt").at("phase").get<std::string>(), std::string("planning"));
            REQUIRE_EQ(status1.at("attempt").at("link").get<std::string>(), std::string("live"));

            std::optional<FileDescriptor> secondClient;
            std::thread secondWorker;
            const auto opened2 = openAttempt(
                {{"command", "attempt"},
                 {"attempt_id", ownAttempt},
                 {"chat_id", forgedChat},
                 {"request_kind", "release_gate"},
                 {"phase", "running"}},
                sandboxId, secondClient, secondWorker);
            REQUIRE(opened2.value("done", false));

            // Close the earlier connection; the reopening still holds the attempt live.
            firstClient.reset();
            firstWorker.join();

            const auto status2 = service.answer({{"command", "attempt-status"}, {"attempt_id", ownAttempt}}, nullptr);
            REQUIRE_EQ(status2.at("attempt").at("chat_id").get<std::string>(), realChat);
            REQUIRE_EQ(status2.at("attempt").at("request_kind").get<std::string>(), std::string("authoritative_gate"));
            REQUIRE_EQ(status2.at("attempt").at("phase").get<std::string>(), std::string("running"));
            REQUIRE_EQ(status2.at("attempt").at("link").get<std::string>(), std::string("live"));

            secondClient.reset();
            secondWorker.join();
        }

        service.answer({{"command", "drain"}}, nullptr);
        loop.join();
    } catch (...) {
        service.answer({{"command", "drain"}}, nullptr);
        loop.join();
        throw;
    }
}

// A restricted caller's export folder must be the folder it was judged to write, and what is below it on its mount.
void testRestrictedExportFolderStaysInTheJudgedFolder()
{
    TempDir dir("restricted-export-folder");
    const auto base = std::filesystem::canonical(dir.path);
    const auto exportDir = base / "checkout";
    const auto other = base / "other";
    std::filesystem::create_directories(exportDir);
    std::filesystem::create_directories(other);
    const auto judged = restrictedCallerFolder(exportDir);

    auto wrongFolder = judged;
    wrongFolder.inode = restrictedCallerFolder(other).inode;
    REQUIRE_EQ(thrownBy([&] { static_cast<void>(openExportFolder(exportDir, "sub/deeper", &wrongFolder)); }),
               (exportDir / "sub" / "deeper").string() +
                   " is no longer inside the folder the requesting program could write, so nothing was placed in it");
    REQUIRE(!std::filesystem::exists(exportDir / "sub"));

    auto wrongMount = judged;
    wrongMount.mountId += 1;
    REQUIRE(thrownBy([&] { static_cast<void>(openExportFolder(exportDir, "sub/deeper", &wrongMount)); })
                .find("is no longer inside the folder the requesting program could write") != std::string::npos);
    REQUIRE(!std::filesystem::exists(exportDir / "sub" / "deeper"));

    const auto held = openExportFolder(exportDir, "sub/deeper", &judged);
    REQUIRE_EQ(held.path(), exportDir / "sub" / "deeper");
    REQUIRE_EQ(identityText(held.path()), identityText(exportDir / "sub" / "deeper"));
}

void testFetchToARestrictedFolder()
{
    TempDir dir("restricted-fetch");
    const auto base = std::filesystem::canonical(dir.path);
    const auto kept = base / "kept";
    writeFile(kept / "journal.txt", "JOURNAL");
    writeFile(kept / "screens" / "1.png", "PNG");
    const auto checkout = base / "checkout";
    std::filesystem::create_directories(checkout);
    const auto judged = restrictedCallerFolder(checkout);
    const auto fetch = [&](const std::filesystem::path& dest, const CallerFolder& caller) {
        return thrownBy(
            [&] { static_cast<void>(fetchEvidenceDirectoryFromHost(Host("local"), kept.string(), dest, 1024, &caller)); });
    };
    REQUIRE_EQ(fetch(checkout / ".artifacts" / "vm" / "absent", judged), std::string{});
    REQUIRE_EQ(readFile(checkout / ".artifacts" / "vm" / "absent" / "screens" / "1.png"), "PNG");
    std::filesystem::create_directories(checkout / "empty");
    const auto emptyBefore = identityText(checkout / "empty");
    const auto refusedEmpty = fetch(checkout / "empty", judged);
    REQUIRE(refusedEmpty.find("name a folder that does not exist yet") != std::string::npos);
    REQUIRE_EQ(identityText(checkout / "empty"), emptyBefore);
    REQUIRE(std::filesystem::is_empty(checkout / "empty"));
    REQUIRE_EQ(thrownBy([&] {
                   static_cast<void>(
                       fetchEvidenceDirectoryFromHost(Host("local"), kept.string(), checkout / "empty", 1024));
               }),
               std::string{});
    REQUIRE_EQ(readFile(checkout / "empty" / "journal.txt"), "JOURNAL");
    writeFile(checkout / "full" / "precious.txt", "KEEP");
    REQUIRE(!fetch(checkout / "full", judged).empty());
    REQUIRE(treeBelow(checkout / "full") == std::set<std::string>{"precious.txt"});
    auto another = judged;
    another.inode = restrictedCallerFolder(kept).inode;
    REQUIRE(!fetch(checkout / "elsewhere" / "dest", another).empty());
    REQUIRE(!std::filesystem::exists(checkout / "elsewhere"));
    REQUIRE(!anyStagingBelow(checkout));
}

// A request naming a folder to write into is judged in the asking program's view before it is answered; a request
// naming none is not.
void testCallerCheckJudgesOnlyFoldersARequestWritesInto()
{
    const PeerProcess unknown{getpid(), -1};
    const std::string noPidfd =
        "SDScheduler cannot tell which program asks (the kernel offers no SO_PEERPIDFD), so it writes into no folder "
        "that program names";
    REQUIRE_EQ(thrownBy([&] {
                   static_cast<void>(callerCheckFor({{"command", "submit"}, {"export_dir", "/tmp/x"}}, unknown));
               }),
               noPidfd);
    REQUIRE_EQ(
        thrownBy([&] { static_cast<void>(callerCheckFor({{"command", "run"}, {"export_dir", "/tmp/x"}}, unknown)); }),
        noPidfd);
    REQUIRE_EQ(thrownBy([&] {
                   static_cast<void>(callerCheckFor({{"command", "fetch-artifacts"}, {"dest", "/tmp/x"}}, unknown));
               }),
               noPidfd);
    REQUIRE(!callerCheckFor({{"command", "submit"}, {"worktree", "/tmp"}}, unknown));
    REQUIRE(!callerCheckFor({{"command", "status"}, {"dest", "/tmp/x"}}, unknown));

    const pid_t child = fork();
    REQUIRE(child >= 0);
    if (child == 0) {
        _exit(0);
    }
    const int pidfd = static_cast<int>(syscall(SYS_pidfd_open, child, 0));
    REQUIRE(pidfd >= 0);
    int status = 0;
    REQUIRE_EQ(waitpid(child, &status, 0), child);
    const auto refusal = thrownBy([&] {
        static_cast<void>(callerCheckFor({{"command", "fetch-artifacts"}, {"dest", "/tmp/x/y"}}, {child, pidfd}));
    });
    REQUIRE(refusal.rfind("dest must name a folder the requesting program can write itself: /tmp/x/y", 0) == 0);
    REQUIRE(refusal.find("ended") != std::string::npos);
    close(pidfd);
    const int self = static_cast<int>(syscall(SYS_pidfd_open, getpid(), 0));
    const auto judged = callerCheckFor({{"command", "submit"}, {"export_dir", "/tmp"}}, {getpid(), self});
    REQUIRE(judged && !judged->restricted);
    close(self);
}

// Every fetch unpacks and places in the export sandbox on the destination's parent, whoever asks.
void testEveryFetchRunsInTheExportSandbox()
{
    TempDir dir("fetch-sandbox-shape");
    const auto base = std::filesystem::canonical(dir.path);
    const auto record = base / "sandboxes.jsonl";
    const ScopedExportSandboxBinaryForTest recording(writeRecordingBwrap(base, record).string());
    const auto kept = base / "kept";
    writeFile(kept / "journal.txt", "JOURNAL");
    const auto parent = base / "checkout" / ".artifacts" / "vm";
    std::filesystem::create_directories(parent);
    const auto judged = restrictedCallerFolder(base / "checkout");
    for (const CallerFolder* caller : {static_cast<const CallerFolder*>(nullptr), &judged}) {
        std::error_code ec;
        std::filesystem::remove(record, ec);
        const auto dest = parent / (caller ? "restricted" : "unrestricted");
        static_cast<void>(fetchEvidenceDirectoryFromHost(Host("local"), kept.string(), dest, 1024, caller));
        const auto commands = recordedSandboxes(record);
        REQUIRE_EQ(commands.size(), std::size_t{2});
        const auto unpack = requireExportSandboxShape(commands[0], parent);
        REQUIRE_EQ(unpack.front(), std::string("tar"));
        REQUIRE(unpack[2].rfind(".sds-fetch-", 0) == 0);
        const auto place = requireExportSandboxShape(commands[1], parent);
        REQUIRE(std::find(place.begin(), place.end(), std::string(dest.filename())) != place.end());
        REQUIRE_EQ(readFile(dest / "journal.txt"), "JOURNAL");
    }
}

void testFetchRefusesALinkOnTheWay()
{
    TempDir dir("fetch-link-on-the-way");
    const auto base = std::filesystem::canonical(dir.path);
    const auto kept = base / "kept";
    writeFile(kept / "journal.txt", "JOURNAL");
    const auto outside = base / "outside";
    std::filesystem::create_directories(outside);
    std::filesystem::create_directories(base / "parent-layout");
    std::filesystem::create_directory_symlink(outside, base / "parent-layout" / "link");
    REQUIRE(thrownBy([&] {
                static_cast<void>(fetchEvidenceDirectoryFromHost(Host("local"), kept.string(),
                                                                 base / "parent-layout" / "link" / "dest", 1024));
            }).find((base / "parent-layout" / "link").string()) != std::string::npos);
    std::filesystem::create_directories(base / "above-layout");
    std::filesystem::create_directory_symlink(outside, base / "above-layout" / "link");
    REQUIRE(thrownBy([&] {
                static_cast<void>(fetchEvidenceDirectoryFromHost(
                    Host("local"), kept.string(), base / "above-layout" / "link" / "parent" / "dest", 1024));
            }).find((base / "above-layout" / "link").string()) != std::string::npos);
    REQUIRE(std::filesystem::is_empty(outside));
    REQUIRE(!anyStagingBelow(base));
}

void testFetchWhoseStagingFolderIsReplacedWritesNothingOutside()
{
    if (!nestedSandboxAllowed()) {
        std::cout << "fetch staging race: nested sandboxes are not allowed here; live bwrap skipped\n";
        return;
    }
    TempDir dir("fetch-staging-race");
    const auto base = std::filesystem::canonical(dir.path);
    const auto kept = base / "kept";
    writeFile(kept / "journal.txt", "FETCHED");
    const auto outside = base / "outside";
    writeFile(outside / "journal.txt", "ORIGINAL");
    const auto parent = base / "checkout" / "vm";
    std::filesystem::create_directories(parent);
    const ScopedExportHookForTest hook([&](ExportStepForTest step, const std::filesystem::path& folder,
                                           const std::string& staging) {
        if (step == ExportStepForTest::FetchStagingMade) {
            std::filesystem::rename(folder / staging, folder / "moved-staging");
            std::filesystem::create_directory_symlink(outside, folder / staging);
        }
    });
    const auto error = thrownBy([&] {
        static_cast<void>(fetchEvidenceDirectoryFromHost(Host("local"), kept.string(), parent / "dest", 1024));
    });
    REQUIRE_EQ(readFile(outside / "journal.txt"), "ORIGINAL");
    REQUIRE(treeBelow(outside) == std::set<std::string>{"journal.txt"});
    if (error.empty()) {
        REQUIRE_EQ(readFile(parent / "dest" / "journal.txt"), "FETCHED");
    }
}

// A fetch without a destination lands in the state folder as resolved, even when it is configured through a link.
void testDefaultFetchDestinationIsTheResolvedStateFolder()
{
    TempDir dir("fetch-default-dest");
    const auto base = std::filesystem::canonical(dir.path);
    std::filesystem::create_directories(base / "real-state");
    std::filesystem::create_directory_symlink(base / "real-state", base / "state-link");
    SimulatedServiceFixture f(base, "state-link", Clock::time_point{std::chrono::seconds(950)});
    const auto kept = base / "failed-vm" / "vm-1";
    writeFile(kept / "failure.txt", "boom\n");
    saveEndedRequestRecord(f.config.stateDir, 42,
                           {{"done", true}, {"id", 42}, {"state", "failed"},
                            {"jobs", nlohmann::json::array({{{"id", "vm-boot"}, {"state", "failed"},
                                                             {"runner", "local"},
                                                             {"vm_artifacts", kept.string()}}})}},
                           64);
    f.addRunner("local", RunnerOpts{}.cpu(4.0f, 8, 80.0f).disk(50'000 * mib, "ext4:1", base / "ws").slice(8.0).sampleAt({}, std::chrono::milliseconds(50)));
    f.start({}, false);
    ScopedServiceLoop loop(*f.service);
    const auto fetched =
        f.service->answer({{"command", "fetch-artifacts"}, {"id", 42}, {"job", "vm-boot"}}, nullptr);
    REQUIRE(!fetched.contains("error"));
    const auto expected = base / "real-state" / "fetched-artifacts" / "req-42-vm-boot";
    REQUIRE_EQ(fetched.at("path").get<std::string>(), expected.string());
    REQUIRE_EQ(readFile(expected / "failure.txt"), "boom\n");
    // Every fetch is bounded: without max_bytes the reply says what came and what stayed.
    REQUIRE(fetched.contains("files"));
    REQUIRE(fetched.contains("omitted"));
    loop.drain();
}

// A failed run's kept folder is named by the run, a link is never kept, and no output names the kept path.
void testKeepFailedRunArtifactsNamesTheRunAndKeepsNoLink()
{
    TempDir dir("keep-failed-run");
    const auto base = std::filesystem::canonical(dir.path);
    const auto keptBase = base / "failed-vm-artifacts";
    const auto log = base / "job.log";
    writeFile(log, "");
    writeFile(base / "job-1" / "vm-artifacts" / "screen.png", "PNG");
    const auto vm = keepFailedRunArtifacts(Host("local"), (base / "job-1" / "vm-artifacts").string(), keptBase,
                                           "20261209-014500", "run-1", log.string(), true);
    REQUIRE_EQ(vm.path, (keptBase / "vm-20261209-014500-run-1").string());
    REQUIRE(vm.files == std::vector<std::string>{"screen.png"});
    REQUIRE(readFile(log).find("kept at " + vm.path) != std::string::npos);

    writeFile(base / "job-2" / "failure-evidence" / "trace.txt", "TRACE");
    const auto evidence = keepFailedRunArtifacts(Host("local"), (base / "job-2" / "failure-evidence").string(),
                                                 keptBase, "20261209-014501", "run-2", log.string(), false);
    REQUIRE_EQ(evidence.path, (keptBase / "evidence-20261209-014501-run-2").string());
    REQUIRE(evidence.files == std::vector<std::string>{"trace.txt"});

    writeFile(base / "outside" / "secret.txt", "SECRET");
    std::filesystem::create_directories(base / "job-3");
    std::filesystem::create_directory_symlink(base / "outside", base / "job-3" / "vm-artifacts");
    const auto linked = keepFailedRunArtifacts(Host("local"), (base / "job-3" / "vm-artifacts").string(), keptBase,
                                               "20261209-014502", "run-3", log.string(), true);
    REQUIRE(linked.path.empty());
    REQUIRE(linked.files.empty());
    REQUIRE(readFile(log).find("The failure evidence of this failed job was not kept: it is a symbolic link, not a "
                               "folder.") != std::string::npos);
    REQUIRE_EQ(readFile(base / "outside" / "secret.txt"), "SECRET");
    REQUIRE(treeBelow(base / "outside") == std::set<std::string>{"secret.txt"});
    REQUIRE(!std::filesystem::exists(keptBase / "vm-20261209-014502-run-3"));

    // A kept file's name cannot name another kept path.
    writeFile(base / "job-4" / "vm-artifacts" / "x\nKEPT_VM_ARTIFACTS /elsewhere", "X");
    const auto named = keepFailedRunArtifacts(Host("local"), (base / "job-4" / "vm-artifacts").string(), keptBase,
                                              "20261209-014503", "run-4", log.string(), true);
    REQUIRE_EQ(named.path, (keptBase / "vm-20261209-014503-run-4").string());
}

// Each run gets a private writable failure-evidence folder bound strictly below `/mnt/sds/worktree/.artifacts/`,
// exported through `SEEDDESK_TEST_FAILURE_EVIDENCE` so `seeddesk-test-seal` accepts it without sharing or polluting
// `data/artifacts/`. Failing runs retain bounded evidence + manifest retrievably via `fetch-artifacts`; passing runs
// (and failing runs that wrote nothing) retain nothing.
void testFailureEvidenceMountIsolationRetentionAndRetrieval()
{
    // 1. Workspace preparation makes real non-symlink mount-point stubs in both `source/.artifacts` and `data/artifacts`.
    {
        const WorkspacePrepareScript script("prep-failure-evidence");
        const auto repo = script.dir.path / "root-plain";
        const auto head = WorkspacePrepareScript::commit(
            repo, [&] { writeFile(repo / "tests" / "vm" / "README", "vm\n"); });
        const auto prepared = script.prepare("plain", repo, head);
        REQUIRE_EQ(prepared.status, 0);
        const auto sourceStub = script.workspaceSource("plain") / ".artifacts" / "failure-evidence";
        const auto dataStub = script.workspaceSource("plain").parent_path() / "artifacts" / "failure-evidence";
        REQUIRE(std::filesystem::is_directory(sourceStub) && !std::filesystem::is_symlink(sourceStub));
        REQUIRE(std::filesystem::is_directory(dataStub) && !std::filesystem::is_symlink(dataStub));
        REQUIRE(std::filesystem::is_empty(dataStub));
    }

    // 2. Concurrent runs bind distinct backing directories onto `/mnt/sds/worktree/.artifacts/failure-evidence`
    //    after `/mnt/sds/worktree/.artifacts`, keeping `data/artifacts/failure-evidence` empty and excluded from
    //    both whole `.artifacts` exports and evidence-file listings.
    {
        TempDir dir("failure-evidence-binds");
        const auto wsRoot = std::filesystem::canonical(dir.path) / "ws";
        auto ws = Workspace::makeSimulatedForTest("local", wsRoot);
        ws->hostTarget = (ws->data() / "target").string();
        ws->vmCacheDir = (dir.path / "vm-cache").string();
        const auto runA = runFolderOf(*ws, "run-a");
        const auto runB = runFolderOf(*ws, "run-b");
        const auto bindsA = checkoutBinds(*ws, runA);
        const auto bindsB = checkoutBinds(*ws, runB);

        const auto findSequence = [](const std::vector<std::string>& args,
                                     std::initializer_list<std::string> seq) -> std::ptrdiff_t {
            const std::vector<std::string> target(seq);
            const auto it = std::search(args.begin(), args.end(), target.begin(), target.end());
            return it == args.end() ? -1 : std::distance(args.begin(), it);
        };
        const std::string sandboxEvidence = "/mnt/sds/worktree/.artifacts/failure-evidence";
        const auto artPos = findSequence(bindsA, {"--bind", (ws->data() / "artifacts").string(),
                                                  "/mnt/sds/worktree/.artifacts"});
        const auto evPosA = findSequence(bindsA, {"--bind", runA.path + "/failure-evidence", sandboxEvidence});
        const auto envPosA = findSequence(bindsA, {"--setenv", "SEEDDESK_TEST_FAILURE_EVIDENCE", sandboxEvidence});
        const auto evPosB = findSequence(bindsB, {"--bind", runB.path + "/failure-evidence", sandboxEvidence});
        REQUIRE(artPos >= 0);
        REQUIRE(evPosA > artPos);
        REQUIRE(envPosA > evPosA);
        REQUIRE(evPosB >= 0);
        REQUIRE(runA.path != runB.path);

        // Export exclusion: whole `.artifacts` export omits the empty stub while keeping real files.
        std::filesystem::create_directories(ws->data() / "artifacts" / "failure-evidence");
        writeFile(ws->data() / "artifacts" / "bundle" / "report.txt", "ok\n");
        const auto exportDest = std::filesystem::canonical(dir.path) / "export-dest";
        std::filesystem::create_directories(exportDest);
        const auto exported = exportWorkspacePaths(Host("local"), ws->data(), {".artifacts"}, exportDest);
        REQUIRE(exported == std::vector<std::string>{".artifacts"});
        REQUIRE_EQ(readFile(exportDest / ".artifacts" / "bundle" / "report.txt"), "ok\n");
        REQUIRE(!std::filesystem::exists(exportDest / ".artifacts" / "failure-evidence"));
        const auto listed = listEvidenceFiles(Host("local"), ws->data(), ".artifacts");
        REQUIRE_EQ(listed.size(), std::size_t{1});
        REQUIRE_EQ(listed[0].path, std::string(".artifacts/bundle/report.txt"));

        // Live bubblewrap proof when nested sandboxes are allowed: both runs see real non-symlink directories at
        // `/mnt/sds/worktree/.artifacts` and `$SEEDDESK_TEST_FAILURE_EVIDENCE`, isolate writes from each other,
        // and leave `data/artifacts/failure-evidence` completely empty.
        if (nestedSandboxAllowed()) {
            const auto source = ws->data() / "source";
            layOutPreparedSnapshot(source);
            std::filesystem::create_directories(ws->data() / "target");
            std::filesystem::create_directories(ws->vmCacheDir);
            for (const auto& run : {runA, runB}) {
                std::filesystem::create_directories(run.path + "/failure-evidence");
                std::filesystem::create_directories(run.path + "/vm-artifacts");
            }
            const auto runSandbox = [&](const RunFolder& run, const std::string& tag) {
                std::vector<std::string> cmd{
                    "/usr/bin/bwrap", "--unshare-user", "--die-with-parent", "--clearenv",
                    "--ro-bind", "/", "/", "--dev", "/dev", "--proc", "/proc",
                    "--setenv", "PATH", "/usr/bin:/bin",
                    "--ro-bind", source.string(), "/mnt/sds/worktree"};
                const auto mounts = checkoutBinds(*ws, run);
                cmd.insert(cmd.end(), mounts.begin(), mounts.end());
                cmd.insert(cmd.end(), {
                    "--", "/bin/sh", "-c",
                    "set -e; "
                    "[ \"$SEEDDESK_TEST_FAILURE_EVIDENCE\" = /mnt/sds/worktree/.artifacts/failure-evidence ]; "
                    "[ -d /mnt/sds/worktree/.artifacts ] && [ ! -L /mnt/sds/worktree/.artifacts ]; "
                    "[ -d \"$SEEDDESK_TEST_FAILURE_EVIDENCE\" ] && [ ! -L \"$SEEDDESK_TEST_FAILURE_EVIDENCE\" ]; "
                    "printf '%s' \"$0\" > \"$SEEDDESK_TEST_FAILURE_EVIDENCE/who.txt\"",
                    tag});
                const auto out = runLocal(cmd);
                REQUIRE_EQ(out.status, 0);
            };
            runSandbox(runA, "alpha");
            runSandbox(runB, "beta");
            REQUIRE_EQ(readFile(std::filesystem::path(runA.path) / "failure-evidence" / "who.txt"), "alpha");
            REQUIRE_EQ(readFile(std::filesystem::path(runB.path) / "failure-evidence" / "who.txt"), "beta");
            REQUIRE(std::filesystem::is_empty(ws->data() / "artifacts" / "failure-evidence"));
        }
    }

    // 3. End-to-end `executeRun` retention and cleanup: failing runs keep manifest + marked frame retrievable via
    //    `fetch-artifacts`, empty failing runs and passing runs retain nothing, and a symlink at
    //    `data/artifacts/failure-evidence` is refused before execution.
    {
        TempDir dir("failure-evidence-e2e");
        const auto base = std::filesystem::canonical(dir.path);
        const auto binDir = base / "bin";
        writeFile(
            binDir / "python3",
            "#!/bin/sh\n"
            "set -e\n"
            "ctrl=''\n"
            "ev=''\n"
            "seen_env=0\n"
            "while [ \"$#\" -gt 0 ]; do\n"
            "  if [ \"$1\" = '--bind' ] && [ \"$#\" -ge 3 ]; then\n"
            "    if [ \"$3\" = '/mnt/sds/control' ]; then ctrl=$2; fi\n"
            "    if [ \"$3\" = '/mnt/sds/worktree/.artifacts/failure-evidence' ]; then ev=$2; fi\n"
            "    shift 3; continue\n"
            "  fi\n"
            "  if [ \"$1\" = '--setenv' ] && [ \"$#\" -ge 3 ]; then\n"
            "    if [ \"$2\" = 'SEEDDESK_TEST_FAILURE_EVIDENCE' ] && "
            "[ \"$3\" = '/mnt/sds/worktree/.artifacts/failure-evidence' ]; then seen_env=1; fi\n"
            "    shift 3; continue\n"
            "  fi\n"
            "  shift\n"
            "done\n"
            "[ -n \"$ctrl\" ] && [ -n \"$ev\" ] && [ \"$seen_env\" = 1 ] || exit 99\n"
            ": > \"$ctrl/started\"\n"
            "printf '%s\\n' \"$SDS_TEST_EXIT\" > \"$ctrl/exit-status\"\n"
            "if [ \"$SDS_TEST_WRITE_CHECK\" = 1 ]; then\n"
            "  printf '{\"event\":\"start\",\"key\":\"t1\",\"check\":\"root:fixture::ok\"}\\n' >> \"$ctrl/progress/events.jsonl\"\n"
            "  printf '{\"event\":\"finish\",\"key\":\"t1\",\"outcome\":\"passed\"}\\n' >> \"$ctrl/progress/events.jsonl\"\n"
            "fi\n"
            "if [ \"$SDS_TEST_WRITE_EVIDENCE\" = 1 ]; then\n"
            "  mkdir -p \"$ev/footage.calculator_theme-0123456789ab\"\n"
            "  printf '{\"schema\":1,\"test\":\"footage::calculator_theme\",\"files\":[{\"file\":\"frame-0095.png\"}]}\\n' "
            "> \"$ev/footage.calculator_theme-0123456789ab/manifest.json\"\n"
            "  printf 'PNG_MARKED_FRAME_95' > \"$ev/footage.calculator_theme-0123456789ab/frame-0095.png\"\n"
            "fi\n"
            "exit \"$SDS_TEST_EXIT\"\n");
        chmod((binDir / "python3").c_str(), 0755);
        const char* oldPath = std::getenv("PATH");
        ScopedEnv pathEnv("PATH", binDir.string() + ":" + (oldPath ? oldPath : "/usr/bin:/bin"));

        auto slice = CpuSlice::makeManualForTest(4.0);
        auto ws = Workspace::makeSimulatedForTest("local", base / "ws");
        ws->hostTarget = (ws->data() / "target").string();
        ws->vmCacheDir = (base / "vm-cache").string();
        ws->failedVmArtifacts = base / "failed-vm-artifacts";
        std::filesystem::create_directories(ws->logs());
        std::filesystem::create_directories(ws->leases());
        std::filesystem::create_directories(ws->data() / "artifacts" / "failure-evidence");

        const auto runOnce = [&](const std::string& runId, const char* exitCode, bool writeCheck, bool writeEvidence) {
            ScopedEnv eExit("SDS_TEST_EXIT", exitCode);
            ScopedEnv eCheck("SDS_TEST_WRITE_CHECK", writeCheck ? "1" : "0");
            ScopedEnv eEvidence("SDS_TEST_WRITE_EVIDENCE", writeEvidence ? "1" : "0");
            Decision decision;
            decision.runnerId = "local";
            decision.run.id = runId;
            decision.run.jobId = "tests-root-footage-clients";
            decision.run.systemdName = "sds-run-test-" + runId + ".service";
            TestCase tc{{}, "tests-root-footage-clients", "tests", "true", ""};
            return executeRun(decision, tc, *ws, *slice, std::chrono::seconds(60),
                              []() -> std::optional<RunUsage> { return std::nullopt; });
        };

        // (a) Passing run retains nothing and cleans up its run folder.
        const auto passed = runOnce("run-pass", "0", true, true);
        REQUIRE(passed.started);
        REQUIRE_EQ(passed.exitStatus, 0);
        REQUIRE(passed.error.empty());
        REQUIRE(passed.keptVmArtifacts.empty());
        REQUIRE(passed.keptVmArtifactFiles.empty());
        REQUIRE(!std::filesystem::exists(ws->failedVmArtifacts));
        REQUIRE(!std::filesystem::exists(ws->data() / "runs" / "run-pass"));

        // (b) Failing run that wrote no evidence retains nothing.
        const auto failedEmpty = runOnce("run-fail-empty", "1", false, false);
        REQUIRE(failedEmpty.started);
        REQUIRE_EQ(failedEmpty.exitStatus, 1);
        REQUIRE(failedEmpty.keptVmArtifacts.empty());
        REQUIRE(failedEmpty.keptVmArtifactFiles.empty());
        REQUIRE(!std::filesystem::exists(ws->failedVmArtifacts));
        REQUIRE(!std::filesystem::exists(ws->data() / "runs" / "run-fail-empty"));

        // (c) Failing run with sealed evidence retains manifest + marked frame, retrievable through `fetch-artifacts`.
        const auto failedEvidence = runOnce("run-fail-evidence", "101", false, true);
        REQUIRE(failedEvidence.started);
        REQUIRE_EQ(failedEvidence.exitStatus, 101);
        REQUIRE(!failedEvidence.keptVmArtifacts.empty());
        REQUIRE(std::filesystem::path(failedEvidence.keptVmArtifacts).filename().string().rfind("evidence-", 0) == 0);
        REQUIRE(failedEvidence.keptVmArtifactFiles ==
                (std::vector<std::string>{"footage.calculator_theme-0123456789ab/frame-0095.png",
                                          "footage.calculator_theme-0123456789ab/manifest.json"}));
        REQUIRE(!std::filesystem::exists(ws->data() / "runs" / "run-fail-evidence"));

        SimulatedServiceFixture f(base, "state", Clock::time_point{std::chrono::seconds(950)});
        saveEndedRequestRecord(
            f.config.stateDir, 77,
            {{"done", true}, {"id", 77}, {"state", "failed"},
             {"jobs", nlohmann::json::array({{{"id", "tests-root-footage-clients"}, {"state", "failed"},
                                              {"runner", "local"},
                                              {"vm_artifacts", failedEvidence.keptVmArtifacts},
                                              {"vm_artifact_files", failedEvidence.keptVmArtifactFiles}}})}},
            64);
        f.addRunner("local", RunnerOpts{}.cpu(4.0f, 8, 80.0f).disk(50'000 * mib, "ext4:1", base / "srv-ws")
                                 .slice(8.0).sampleAt({}, std::chrono::milliseconds(50)));
        f.start({}, false);
        ScopedServiceLoop loop(*f.service);
        const auto dest = base / "fetched-evidence";
        const auto fetched = f.service->answer(
            {{"command", "fetch-artifacts"}, {"id", 77}, {"job", "tests-root-footage-clients"},
             {"dest", dest.string()}},
            nullptr);
        REQUIRE(!fetched.contains("error"));
        REQUIRE_EQ(fetched.at("files").get<std::size_t>(), std::size_t{2});
        REQUIRE_EQ(readFile(dest / "footage.calculator_theme-0123456789ab" / "frame-0095.png"),
                   "PNG_MARKED_FRAME_95");
        const auto manifest = nlohmann::json::parse(
            readFile(dest / "footage.calculator_theme-0123456789ab" / "manifest.json"));
        REQUIRE_EQ(manifest.at("test").get<std::string>(), std::string("footage::calculator_theme"));
        loop.drain();

        // (d) A symlink at `data/artifacts/failure-evidence` is refused before execution.
        const auto outside = base / "outside-stub";
        std::filesystem::create_directories(outside);
        std::filesystem::remove_all(ws->data() / "artifacts" / "failure-evidence");
        std::filesystem::create_directory_symlink(outside, ws->data() / "artifacts" / "failure-evidence");
        const auto linkedRun = runOnce("run-linked-stub", "0", true, true);
        REQUIRE(!linkedRun.started);
        REQUIRE(linkedRun.error.find("Could not prepare the run's folders") != std::string::npos);
        REQUIRE(std::filesystem::is_empty(outside));
    }
}

void testFetchRefusesAKeptFolderThatIsALink()
{
    TempDir dir("fetch-linked-kept");
    const auto base = std::filesystem::canonical(dir.path);
    writeFile(base / "outside" / "secret.txt", "SECRET");
    std::filesystem::create_directories(base / "failed-vm");
    std::filesystem::create_directory_symlink(base / "outside", base / "failed-vm" / "vm-1");
    SimulatedServiceFixture f(base, "state", Clock::time_point{std::chrono::seconds(950)});
    saveEndedRequestRecord(f.config.stateDir, 42,
                           {{"done", true}, {"id", 42}, {"state", "failed"},
                            {"jobs", nlohmann::json::array({{{"id", "vm-boot"}, {"state", "failed"},
                                                             {"runner", "local"},
                                                             {"vm_artifacts", (base / "failed-vm" / "vm-1").string()}}})}},
                           64);
    f.addRunner("local", RunnerOpts{}.cpu(4.0f, 8, 80.0f).disk(50'000 * mib, "ext4:1", base / "ws").slice(8.0).sampleAt({}, std::chrono::milliseconds(50)));
    f.start({}, false);
    ScopedServiceLoop loop(*f.service);
    const auto dest = base / "fetched";
    const auto fetched = f.service->answer(
        {{"command", "fetch-artifacts"}, {"id", 42}, {"job", "vm-boot"}, {"dest", dest.string()}}, nullptr);
    REQUIRE(fetched.contains("error"));
    REQUIRE(fetched.at("error").get<std::string>().find("is a symbolic link") != std::string::npos);
    REQUIRE(!std::filesystem::exists(dest));
    loop.drain();
}

void testFetchBoundHasACeiling()
{
    REQUIRE_EQ(fetchMaxBytes(nlohmann::json::object()), std::uint64_t{1024} * 1024 * 1024);
    REQUIRE_EQ(fetchMaxBytes({{"max_bytes", std::uint64_t{5} * 1024 * 1024 * 1024}}), std::uint64_t{1024} * 1024 * 1024);
    REQUIRE_EQ(fetchMaxBytes({{"max_bytes", 100}}), std::uint64_t{100});
}

// Nothing a runner sends unpacks to more than it listed: a file it did not list, or one larger than listed, is refused
// and nothing of the fetch stays.
void testFetchRefusesWhatTheRunnerDidNotList()
{
    TempDir dir("fetch-as-listed");
    const auto base = std::filesystem::canonical(dir.path);
    const auto kept = base / "failed-vm-artifacts" / "job-1";
    writeFile(kept / "journal.txt", std::string(10, 'j'));
    const auto sparse = base / "sparse";
    std::filesystem::create_directories(sparse);
    REQUIRE_EQ(runLocal({"truncate", "-s", "1G", (sparse / "journal.txt").string()}).status, 0);
    const auto unlisted = base / "unlisted";
    writeFile(unlisted / "journal.txt", std::string(10, 'j'));
    writeFile(unlisted / "extra.txt", "EXTRA");
    const auto checkout = base / "checkout";
    std::filesystem::create_directories(checkout);
    const auto judged = restrictedCallerFolder(checkout);
    const auto sendsFrom = [](const std::filesystem::path& folder, const std::string& names) {
        return "case $1 in\n"
               "    *--ignore-failed-read*) exec tar -C '" + folder.string() + "' --sparse -cf - " + names + " ;;\n"
               "esac\n"
               "exec /bin/sh -c \"$1\"";
    };
    for (const CallerFolder* caller : {static_cast<const CallerFolder*>(nullptr), &judged}) {
        const auto fetch = [&](const std::string& address, const std::filesystem::path& dest) {
            return thrownBy([&] {
                static_cast<void>(fetchEvidenceDirectoryFromHost(Host(address), kept.string(), dest, 1024, caller));
            });
        };
        {
            const ScopedFakeSsh ssh("fetch-sparse", sendsFrom(sparse, "journal.txt"));
            const auto dest = checkout / "sparse";
            REQUIRE_EQ(fetch("sparse", dest), "sparse sent journal.txt larger than the 10 bytes it listed");
            REQUIRE(!std::filesystem::exists(dest));
        }
        {
            const ScopedFakeSsh ssh("fetch-unlisted", sendsFrom(unlisted, "journal.txt extra.txt"));
            const auto dest = checkout / "unlisted";
            REQUIRE_EQ(fetch("unlisted", dest), "unlisted sent extra.txt, which it did not list");
            REQUIRE(!std::filesystem::exists(dest));
        }
        REQUIRE(!anyStagingBelow(checkout));
    }
}

void testStagedFilesCheckRefusesALinkedRoot()
{
    TempDir dir("staged-root-link");
    const auto base = std::filesystem::canonical(dir.path);
    writeFile(base / "real" / "unlisted.txt", "U");
    std::filesystem::create_directory_symlink(base / "real", base / "staging");
    REQUIRE(thrownBy([&] { requireStagedFilesAsListed(Host("local"), base / "staging", {}); }).find("is not a folder") !=
            std::string::npos);
    REQUIRE(thrownBy([&] { requireStagedFilesAsListed(Host("local"), base / "real", {}); }) ==
            "local sent unlisted.txt, which it did not list");
    REQUIRE_EQ(thrownBy([&] { requireStagedFilesAsListed(Host("local"), base / "real", {{"unlisted.txt", 1}}); }),
               std::string{});
}

void testLoginShellMustRunCommandsAsWritten()
{
    const auto refusal = [](const std::function<void()>& run) -> std::string {
        try {
            run();
        } catch (const ConnectionLost& error) {
            return std::string("connection lost: ") + error.what();
        } catch (const std::exception& error) {
            return error.what();
        }
        return {};
    };
    const std::string remedy = "Make bash its login shell (`chsh -s /bin/bash` on that server)";
    {
        const ScopedFakeSsh ssh("login-shell-sh", "exec /bin/sh -c \"$1\"");
        REQUIRE_EQ(refusal([] { requireShellRunsCommandsAsWritten(Host("shell-sh")); }), std::string{});
    }
    {
        // Standing in for fish, which drops a backslash before a backslash or a quote inside single quotes. Nothing
        // but the test text and the question which shell it is reaches the account: the probe stops there.
        const ScopedFakeSsh ssh("login-shell-fish",
                                "case $1 in *printenv*) echo /usr/bin/fish ;; "
                                "*) /bin/sh -c \"$1\" | tr -d '\\\\' ;; esac");
        RunnerSettings server;
        server.address = "shell-fish";
        const auto message = refusal([&] { probeRemoteServer(server); });
        REQUIRE(message.find("The SSH account on `shell-fish` does not run SDScheduler's commands as written") == 0);
        REQUIRE(message.find("its login shell (`/usr/bin/fish`)") != std::string::npos);
        REQUIRE(message.find(remedy) != std::string::npos);
        const auto commands = readFile(ssh.log);
        REQUIRE(commands.find("printenv") != std::string::npos);
        REQUIRE(commands.find("getent") == std::string::npos);
        REQUIRE(commands.find("mkdir") == std::string::npos);
        REQUIRE(commands.find("sds-cap-probe") == std::string::npos);
    }
    {
        const ScopedFakeSsh ssh("login-shell-127", "exit 127");
        const auto message = refusal([] { requireShellRunsCommandsAsWritten(Host("shell-127")); });
        REQUIRE(message.find("its login shell (`unknown`)") != std::string::npos);
        REQUIRE(message.find(remedy) != std::string::npos);
    }
    {
        // A broken connection says nothing about the shell.
        const ScopedFakeSsh ssh("login-shell-255", "echo 'Permission denied (publickey).' >&2; exit 255");
        const auto message = refusal([] { requireShellRunsCommandsAsWritten(Host("shell-255")); });
        REQUIRE(message.find("connection lost: ") == 0);
    }
}

void testFailedCapabilityProbeRefusesTheServer()
{
    const auto probe = [](const ScopedFakeSsh& ssh, const std::string& address) {
        RunnerSettings server;
        server.address = address;
        server.remoteDirectory = (ssh.dir.path / "server").string();
        server.disks = {(ssh.dir.path / "server/workspaces").string()};
        probeRemoteServer(server);
    };
    {
        const ScopedFakeSsh ssh("cap-probe-fails",
                                "case $1 in *sds-cap-probe*) exit 1 ;; esac\nexec /bin/sh -c \"$1\"");
        std::string message;
        try {
            probe(ssh, "cap-probe-fails");
        } catch (const ConnectionLost&) {
            REQUIRE(false);
        } catch (const std::exception& error) {
            message = error.what();
        }
        REQUIRE(message.find("its capability probe failed: ") == 0);
        REQUIRE(std::filesystem::is_directory(ssh.dir.path / "server/workspaces"));
    }
    {
        // A connection that breaks during the probe stays a lost connection, with what SSH said.
        const ScopedFakeSsh ssh("cap-probe-lost",
                                "case $1 in *sds-cap-probe*) echo 'Permission denied (publickey).' >&2; exit 255 ;; "
                                "esac\nexec /bin/sh -c \"$1\"");
        bool lost = false;
        try {
            probe(ssh, "cap-probe-lost");
        } catch (const ConnectionLost& error) {
            lost = error.failureKind == SshFailureKind::AuthenticationFailed;
        }
        REQUIRE(lost);
    }
}

void testFinalUsageControlSubgroupAndDrainStarvationFreedom()
{
    // 1. finalUsageScript must strip systemd's `/.control` ExecStopPost subgroup (as well as `/main`)
    //    so delegated `tests` units read cpu.stat, memory.peak, memory.events* and io.* from `<unit>`.
    {
        const auto script = finalUsageScriptSource();
        REQUIRE(script.find("*/main|*/.control)") != std::string_view::npos);
        const auto runResolve = [](const std::string& rawGroup) {
            const auto out = runLocal({
                "/bin/sh", "-c",
                "group=$1; case \"$group\" in */main|*/.control) group=${group%/*} ;; esac; printf '%s' \"$group\"",
                "cg-resolve", rawGroup});
            REQUIRE_EQ(out.status, 0);
            return out.text;
        };
        REQUIRE_EQ(
            runResolve("/user.slice/user-1000.slice/user@1000.service/sdsjobs.slice/sds-run-1.service/.control"),
            "/user.slice/user-1000.slice/user@1000.service/sdsjobs.slice/sds-run-1.service");
        REQUIRE_EQ(
            runResolve("/user.slice/user-1000.slice/user@1000.service/sdsjobs.slice/sds-run-1.service/main"),
            "/user.slice/user-1000.slice/user@1000.service/sdsjobs.slice/sds-run-1.service");
        REQUIRE_EQ(
            runResolve("/user.slice/user-1000.slice/user@1000.service/sdsjobs.slice/sds-run-1.service"),
            "/user.slice/user-1000.slice/user@1000.service/sdsjobs.slice/sds-run-1.service");
    }

    // Under moderate foreign CPU blocking earliestStart() from reaching a high-CPU job's estimate,
    // determineLaunchTargets still emits a zero-spare drain reservation at the earliest active
    // release so short jobs pack (work conservation) without long low-priority jobs piling on.
    {
        TempDir dir("planner-foreign-drain");
        const auto t0 = Clock::time_point{std::chrono::seconds(5000)};
        // 32 cores @ 80% -> cpuLimit = 25.6. Active run-a uses 6.0 cores, foreign load uses 4.0 cores
        // => raw.cpu = 22.0 idle, busyCores = 10.0, budget.cpu = 15.6; max after release = 21.6 < 24.3.
        auto raw = makeResources(22.0f, 32, 60'000 * mib, 64'000 * mib, 100'000 * mib);
        raw.countedUsage["run-a"].cpu = 6.0;
        raw.countedUsage["run-a"].ram = 1'000 * mib;
        Scheduler scheduler;
        scheduler.init(dir.path, {}, makeManualRunners("local", 80.0f, raw, t0));

        TestCases jobs;
        jobs["big-head"] = TestCase{{}, "big-head", "tests", "true", ""};
        jobs["long-starver"] = TestCase{{}, "long-starver", "build", "true", ""};
        jobs["short-fill"] = TestCase{{}, "short-fill", "tests", "true", ""};
        scheduler.addTestCases(jobs);
        scheduler.recordRun("big-head", "local", TestRun{1, 24.3, 4'000 * mib, 2'000 * mib, 10 * mib, 30.0, 0});
        scheduler.recordRun("long-starver", "local", TestRun{1, 4.0, 1'000 * mib, 500 * mib, 10 * mib, 300.0, 0});
        scheduler.recordRun("short-fill", "local", TestRun{1, 4.0, 1'000 * mib, 500 * mib, 10 * mib, 20.0, 0});

        ActiveRunsByRunner active;
        active["local"].push_back(Run{"run-a", "job-a", "sds-run-a.service", "/disk", "ext4:1",
                                      RunEstimate{6.0, 1'000 * mib, 1'000 * mib, 0, 100.0, 0.0},
                                      t0 + std::chrono::seconds(100), makeKey(10), false});

        std::deque<QueueItem> queue{
            QueueItem{"big-head", makeKey(1), true, true, {}},
            QueueItem{"long-starver", makeKey(2), true, true, {}},
            QueueItem{"short-fill", makeKey(3), true, true, {}},
        };
        std::optional<BackfillReservation> reservation;
        const auto decisions = scheduler.determineLaunchTargets(
            queue, {}, active, "ext4:1", "local", nullptr, &reservation, 0, nullptr, std::nullopt, t0);
        REQUIRE(reservation.has_value());
        REQUIRE(reservation->start == t0 + std::chrono::seconds(100));
        REQUIRE_EQ(reservation->spareCpu, 0.0);
        REQUIRE_EQ(decisions.size(), std::size_t{1});
        REQUIRE_EQ(decisions[0].run.jobId, "short-fill");
        REQUIRE_EQ(queue.size(), std::size_t{2});
        REQUIRE_EQ(queue[1].waitReasons.at("local").code, "backfill");
    }

    // 3. On a completely idle runner with modest foreign load (>= 65% of cpuLimit free), an elastic
    //    high-CPU job starts alone instead of starving indefinitely; heavy foreign load (< 65% free)
    //    still holds it back.
    {
        TempDir dir("planner-idle-elastic");
        const auto t0 = Clock::time_point{std::chrono::seconds(6000)};
        RunnerSampler* sampler = nullptr;
        // 32 cores @ 80% -> cpuLimit = 25.6. Foreign = 4.0 cores => raw.cpu = 28.0, budget.cpu = 21.6 >= 16.64.
        auto modestRaw = makeResources(28.0f, 32, 60'000 * mib, 64'000 * mib, 100'000 * mib);
        Scheduler scheduler;
        scheduler.init(dir.path, {}, makeManualRunners("local", 80.0f, modestRaw, t0, std::chrono::milliseconds(50), &sampler));

        TestCases jobs;
        jobs["big-head"] = TestCase{{}, "big-head", "tests", "true", ""};
        jobs["tiny-second"] = TestCase{{}, "tiny-second", "tests", "true", ""};
        scheduler.addTestCases(jobs);
        scheduler.recordRun("big-head", "local", TestRun{1, 24.3, 4'000 * mib, 2'000 * mib, 10 * mib, 30.0, 0});
        scheduler.recordRun("tiny-second", "local", TestRun{1, 1.0, 500 * mib, 256 * mib, 10 * mib, 5.0, 0});

        std::deque<QueueItem> queue{
            QueueItem{"big-head", makeKey(1), true, true, {}},
            QueueItem{"tiny-second", makeKey(2), true, true, {}},
        };
        const auto decisions = scheduler.determineLaunchTargets(
            queue, {}, {}, "ext4:1", "local", nullptr, nullptr, 0, nullptr, std::nullopt, t0);
        REQUIRE_EQ(decisions.size(), std::size_t{1});
        REQUIRE_EQ(decisions[0].run.jobId, "big-head");
        REQUIRE_EQ(queue.size(), std::size_t{1});
        REQUIRE_EQ(queue[0].testCaseId, "tiny-second");

        // Heavy foreign load (12.0 cores busy => raw.cpu = 20.0, budget.cpu = 13.6 < 16.64) still blocks big-head.
        sampler->setSample(ResourceSample{
            makeResources(20.0f, 32, 60'000 * mib, 64'000 * mib, 100'000 * mib),
            t0 + std::chrono::seconds(1), std::chrono::milliseconds(50), nullptr});
        std::deque<QueueItem> heavyQueue{QueueItem{"big-head", makeKey(3), true, true, {}}};
        CpuWait cpuWait;
        const auto heavyDecs = scheduler.determineLaunchTargets(
            heavyQueue, {}, {}, "ext4:1", "local", &cpuWait, nullptr, 0, nullptr, std::nullopt,
            t0 + std::chrono::seconds(1));
        REQUIRE(heavyDecs.empty());
        REQUIRE(cpuWait.sampler.get() == sampler);
        REQUIRE(std::abs(cpuWait.minimumCpu - (25.6 * 0.65)) < 1e-6);
    }

    // 4. Service monotonic drain horizon: when a lower-priority spare job bursts past the higher-priority
    //    owner's initial deadline and the blocking build finishes early, strict drain engages immediately so
    //    lower-priority jobs cannot extend the backfill horizon in a chain and starve the owner.
    {
        SimulatedServiceFixture f("service-monotonic-drain", Clock::time_point{std::chrono::seconds(7000)}, 4);
        const auto wsLocal =
            f.addRunner("local", RunnerOpts{}.cpu(32.0f, 32).ram(64'000 * mib).disk(200'000 * mib, "ext4:l").slice(32.0).sampleAt({}));
        for (const char* id : {"big-head", "long-build", "spare-burst", "chain-1", "chain-2"}) {
            f.addJob(id);
        }
        f.start();
        f.recordRun("big-head", "local", 28.0, 30.0, 2'000 * mib, 1'000 * mib, 10 * mib);
        f.recordRun("long-build", "local", 10.0, 200.0, 2'000 * mib, 1'000 * mib, 10 * mib);
        f.recordRun("spare-burst", "local", 3.0, 400.0, 1'000 * mib, 500 * mib, 10 * mib);
        f.recordRun("chain-1", "local", 6.0, 180.0, 1'000 * mib, 500 * mib, 10 * mib);
        f.recordRun("chain-2", "local", 6.0, 180.0, 1'000 * mib, 500 * mib, 10 * mib);

        auto makeReq = [&](std::int64_t pri, const std::vector<std::pair<std::string, std::uint64_t>>& items) {
            std::vector<QueueItem> q;
            for (const auto& [jobId, keyNum] : items) {
                q.push_back(QueueItem{jobId, makeKey(keyNum), false, false, {}});
            }
            return f.makeReq("wt-" + std::to_string(pri), std::move(q), "main", PriorityKey(pri));
        };

        f.service->submitPreparedForTest(makeReq(50, {{"long-build", 901}}));
        f.service->stepForTest();
        REQUIRE_EQ(f.started.size(), std::size_t{1});
        REQUIRE_EQ(f.started[0].run.jobId, "long-build");
        const auto longRunId = f.started[0].run.id;

        auto updateSample = [&](const std::map<std::string, double>& liveCpu) {
            double busy = 0.0;
            auto res = makeResources(32.0f, 32, 64'000 * mib, 64'000 * mib, 200'000 * mib, wsLocal.string(), "ext4:l");
            for (const auto& [rid, c] : liveCpu) {
                busy += c;
                res.countedUsage[rid].cpu = c;
                res.countedUsage[rid].ram = 500 * mib;
            }
            res.cpu = static_cast<float>(std::max(0.0, 32.0 - busy));
            f.setSample("local", res, std::chrono::seconds(1));
        };
        updateSample({{longRunId, 10.0}});

        f.service->submitPreparedForTest(makeReq(100, {{"big-head", 902}}));
        f.service->submitPreparedForTest(makeReq(40, {{"spare-burst", 903}, {"chain-1", 904}}));
        f.service->stepForTest();

        // At t0: reqHigh reserves local at t0 + 200s (spareCpu = 4.0). spare-burst (3.0 <= 4.0) and chain-1
        // (ends at t0 + 180s <= t0 + 200s) may start.
        std::string spareRunId;
        std::string chain1RunId;
        for (const auto& dec : f.started) {
            if (dec.run.jobId == "spare-burst") {
                spareRunId = dec.run.id;
            } else if (dec.run.jobId == "chain-1") {
                chain1RunId = dec.run.id;
            }
        }
        REQUIRE(!spareRunId.empty());

        // Advance to t0 + 50s: long-build finishes early, spare-burst bursts to 10.0 live cores
        // (pushing raw earliestStart to t0 + 400s > deadline t0 + 200s), and a new low-priority request
        // arrives with chain-2 (6 cores, 180s -> ends at t0 + 230s <= t0 + 400s but > t0 + 200s).
        f.simNow += std::chrono::seconds(50);
        f.completeOk(longRunId, 50.0);
        std::map<std::string, double> liveAfterEarly{{spareRunId, 10.0}};
        if (!chain1RunId.empty()) {
            liveAfterEarly[chain1RunId] = 6.0;
        }
        updateSample(liveAfterEarly);
        f.service->submitPreparedForTest(makeReq(30, {{"chain-2", 905}}));
        f.service->stepForTest();

        // Without monotonic clamping, chain-2 (180s, ending at t0 + 230s <= t0 + 400s) would now backfill
        // behind bursting spare-burst and extend the horizon. With monotonic clamping, chain-2 must wait.
        const bool chain2StartedEarly = std::any_of(f.started.begin(), f.started.end(), [](const Decision& d) {
            return d.run.jobId == "chain-2";
        });
        REQUIRE(!chain2StartedEarly);

        f.simNow += std::chrono::seconds(160);
        if (!chain1RunId.empty()) {
            f.completeOk(chain1RunId, 160.0);
        }
        f.completeOk(spareRunId, 210.0);
        updateSample({});
        f.service->stepForTest();

        REQUIRE(!f.started.empty());
        REQUIRE_EQ(f.started.back().run.jobId, "big-head");
    }

    // Bounded same-queue activation (outranksOwnQueue): when one low-priority request is active
    // alongside maxActiveRequests higher-ranked ones, requests that only beat the low-priority one
    // must stay waiting instead of expanding the active set past maxActiveRequests.
    {
        SimulatedServiceFixture f("service-bounded-own-queue", Clock::time_point{std::chrono::seconds(8000)}, 2);
        f.addRunner("local", RunnerOpts{}.cpu(0.0f, 8).disk(50'000 * mib, "ext4:l").slice(8.0));
        f.addJob("j1");
        f.start();
        f.recordRun("j1", "local", 2.0, 10.0, 128 * mib, 64 * mib, 8 * mib);

        std::uint64_t seq = 1;
        auto submitPrio = [&](std::int64_t pri, std::chrono::system_clock::time_point subAt) {
            const auto k = seq++;
            auto req = f.makeReq("wt-" + std::to_string(k), {QueueItem{"j1", makeKey(950 + k), false, false, {}}},
                                 "main", PriorityKey(pri));
            req->submittedAt = subAt;
            const auto rep = f.service->submitPreparedForTest(req);
            f.service->stepForTest();
            return f.service->commandForTest({{"command", "status"}, {"id", rep.at("id")}})
                .at("state")
                .get<std::string>();
        };

        const auto baseSub = std::chrono::system_clock::now();
        REQUIRE_EQ(submitPrio(10, baseSub + std::chrono::milliseconds(1)), "active");
        REQUIRE_EQ(submitPrio(100, baseSub + std::chrono::milliseconds(2)), "active");
        REQUIRE_EQ(submitPrio(90, baseSub + std::chrono::milliseconds(3)), "active");
        // Now 2 active queued requests (100, 90) already rank ahead of 80/70/60; even though 80/70/60
        // outrank 10 in the same queue, they must wait instead of bypassing maxActiveRequests=2.
        REQUIRE_EQ(submitPrio(80, baseSub + std::chrono::milliseconds(4)), "waiting");
        REQUIRE_EQ(submitPrio(70, baseSub + std::chrono::milliseconds(5)), "waiting");
        REQUIRE_EQ(submitPrio(60, baseSub + std::chrono::milliseconds(6)), "waiting");
        // A genuinely top-ranked request (pri=110, or pri=100 with earlier submittedAt) still preempts at once.
        REQUIRE_EQ(submitPrio(110, baseSub + std::chrono::milliseconds(7)), "active");
        REQUIRE_EQ(submitPrio(100, baseSub), "active");
        REQUIRE_EQ(submitPrio(100, baseSub + std::chrono::milliseconds(1)), "waiting");
    }
}

void testDependencyPinnedNonHomeJobDrainsAndClaimsRunner()
{
    SimulatedServiceFixture f("service-dep-pinned-non-home-drain", Clock::time_point{std::chrono::seconds(9000)}, 4);
    const auto wsLocal = f.addRunner("local", RunnerOpts{}.cpu(32.0f, 32).ram(64'000 * mib).disk(200'000 * mib, "ext4:l").slice(32.0).sampleAt({}));
    const auto wsRemote = f.addRunner("remote", RunnerOpts{}.cpu(32.0f, 32).ram(64'000 * mib).disk(200'000 * mib, "ext4:r").slice(32.0).sampleAt({}));
    f.addJob("busy-build", "build");
    f.addJob("sneak-build", "build");
    f.addJob("root-build", "build");
    f.addJob("heavy-test", "tests");
    f.start();
    f.recordRunOnAll("busy-build", 12.0, 120.0, 1024 * mib, 512 * mib, 10 * mib);
    f.recordRunOnAll("sneak-build", 12.0, 200.0, 1024 * mib, 512 * mib, 10 * mib);
    f.recordRunOnAll("root-build", 10.0, 100.0, 1024 * mib, 512 * mib, 10 * mib);
    f.recordRunOnAll("heavy-test", 24.0, 30.0, 2048 * mib, 1024 * mib, 10 * mib);

    auto setLocalSample = [&](const std::map<std::string, double>& liveCpu) {
        double busy = 0.0;
        auto res = makeResources(32.0f, 32, 64'000 * mib, 64'000 * mib, 200'000 * mib, wsLocal.string(), "ext4:l");
        for (const auto& [rid, c] : liveCpu) {
            busy += c;
            res.countedUsage[rid].cpu = c;
            res.countedUsage[rid].ram = 512 * mib;
        }
        res.cpu = static_cast<float>(std::max(0.0, 32.0 - busy));
        f.setSample("local", res, std::chrono::seconds(1));
    };
    auto setRemoteBusy = [&]() {
        // Leave only 4 free cores on remote so sneak-build (8 cores) and extra builds cannot
        // offload there, isolating local reservation & drain behavior.
        auto res = makeResources(4.0f, 32, 64'000 * mib, 64'000 * mib, 200'000 * mib, wsRemote.string(), "ext4:r");
        f.setSample("remote", res, std::chrono::seconds(1));
    };
    setLocalSample({});
    setRemoteBusy();

    auto reqBusy = f.makeReq("wt-busy", {QueueItem{"busy-build", makeKey(980), false, false, {}}}, "main",
                             PriorityKey(std::vector<std::int64_t>{0, 0, -50}));
    reqBusy->home = "local";
    f.service->submitPreparedForTest(reqBusy);
    f.service->stepForTest();
    REQUIRE_EQ(f.started.size(), std::size_t{1});
    REQUIRE_EQ(f.started[0].runnerId, "local");
    const auto busyRunId = f.started[0].run.id;
    setLocalSample({{busyRunId, 12.0}});

    // 2. Merge Manager request ([0, 50] in main) has home=remote, but its LocalBuildOutput dependency `root-build`
    //    completed on local (not on remote), leaving `heavy-test` (24 cores) pinned to local.
    const auto rootBuildKey = makeKey(981);
    auto reqMM = f.makeReq("wt-mm",
                           {QueueItem{"heavy-test", makeKey(982), false, false,
                                      {QueueDependency{rootBuildKey, DependencyRequirement::LocalBuildOutput}}}},
                           "main", PriorityKey(std::vector<std::int64_t>{0, 50}));
    reqMM->home = "remote";
    reqMM->completed["local"].insert(rootBuildKey);
    reqMM->selected.emplace("root-build", QueueItem{"root-build", rootBuildKey, false, false, {}});
    reqMM->jobs["root-build"].state = JobState::Passed;

    // 3. Another Normal request with home=local queues sneak-build (8 cores, 200s) which would
    //    fit right now in the 20 free cores on local if Merge Manager failed to reserve local.
    auto reqSneak = f.makeReq("wt-sneak", {QueueItem{"sneak-build", makeKey(983), false, false, {}}}, "main",
                              PriorityKey(std::vector<std::int64_t>{0, 0, -10}));
    reqSneak->home = "local";

    f.service->submitPreparedForTest(reqMM);
    f.service->submitPreparedForTest(reqSneak);
    f.service->stepForTest();

    const bool sneakStartedEarly = std::any_of(f.started.begin(), f.started.end(), [](const Decision& d) {
        return d.run.jobId == "sneak-build" && d.runnerId == "local";
    });
    REQUIRE(!sneakStartedEarly);

    f.simNow += std::chrono::seconds(120);
    f.completeOk(busyRunId, 120.0);
    setLocalSample({});
    setRemoteBusy();
    f.service->stepForTest();

    const bool heavyStartedOnLocal = std::any_of(f.started.begin(), f.started.end(), [](const Decision& d) {
        return d.run.jobId == "heavy-test" && d.runnerId == "local";
    });
    REQUIRE(heavyStartedOnLocal);
    const auto heavyPos = std::find_if(f.started.begin(), f.started.end(), [](const Decision& d) {
        return d.run.jobId == "heavy-test";
    });
    const auto sneakLocalPos = std::find_if(f.started.begin(), f.started.end(), [](const Decision& d) {
        return d.run.jobId == "sneak-build" && d.runnerId == "local";
    });
    REQUIRE(sneakLocalPos == f.started.end() || heavyPos < sneakLocalPos);

    // Underutilized remote runner slot bypass: even when lower-category, local-pinned, and a 1-core
    // High job (blocking its queue) on a 32-core remote runner fill maxActiveRequests, a waiting
    // Normal request with ready remote work must activate to use the 31 free cores.
    {
        SimulatedServiceFixture f2("service-underutilized-remote-bypass",
                                   Clock::time_point{std::chrono::seconds(9500)}, 2);
        f2.addRunner("local", RunnerOpts{}.cpu(0.5f, 32).ram(64'000 * mib).disk(200'000 * mib, "ext4:l").slice(32.0));
        f2.addRunner("remote", RunnerOpts{}.cpu(31.0f, 32).ram(64'000 * mib).disk(200'000 * mib, "ext4:r").slice(32.0));
        f2.addJob("pass-1", "tests");
        f2.addJob("pass-2", "tests");
        f2.addJob("local-tail", "tests");
        f2.addJob("app-job", "build");
        f2.addJob("remote-work", "build");
        f2.start();
        f2.recordRunOnAll("pass-1", 1.0, 300.0, 512 * mib, 256 * mib, 10 * mib);
        f2.recordRunOnAll("pass-2", 1.0, 300.0, 512 * mib, 256 * mib, 10 * mib);
        f2.recordRunOnAll("local-tail", 24.0, 60.0, 2048 * mib, 1024 * mib, 10 * mib);
        f2.recordRunOnAll("app-job", 4.0, 60.0, 512 * mib, 256 * mib, 10 * mib);
        f2.recordRunOnAll("remote-work", 8.0, 60.0, 1024 * mib, 512 * mib, 10 * mib);

        for (int i = 0; i < 3; ++i) {
            auto rApp = f2.makeReq("wt-app-" + std::to_string(i), {QueueItem{"app-job", makeKey(990 + i), false, false, {}}},
                                   "main", PriorityKey(std::vector<std::int64_t>{0, -50}));
            rApp->home = "local";
            f2.service->submitPreparedForTest(rApp);
            f2.service->stepForTest();
        }

        const auto pass1Key = makeKey(994);
        auto rHigh = f2.makeReq("wt-high",
                                {QueueItem{"pass-1", pass1Key, false, false, {}},
                                 QueueItem{"pass-2", makeKey(995), false, false,
                                           {QueueDependency{pass1Key, DependencyRequirement::Success}}}},
                                "main", PriorityKey(std::vector<std::int64_t>{0, 100}));
        rHigh->home = "remote";
        f2.service->submitPreparedForTest(rHigh);
        f2.service->stepForTest();

        const auto depLocalKey = makeKey(996);
        auto rNormLocal =
            f2.makeReq("wt-norm-local",
                       {QueueItem{"local-tail", makeKey(997), false, false,
                                  {QueueDependency{depLocalKey, DependencyRequirement::LocalBuildOutput}}}},
                       "main", PriorityKey(std::vector<std::int64_t>{0, 0, -1}));
        rNormLocal->home = "local";
        rNormLocal->completed["local"].insert(depLocalKey);
        f2.service->submitPreparedForTest(rNormLocal);
        f2.service->stepForTest();

        // Now submit a lower-priority Normal request with ready work for remote. Even though
        // active.size() == 5 >= maxTotalActive(4) and remote has 1 running job (pass-1), remote
        // has 31/32 free cores and zero active ready jobs -> rNormRemote must activate and start.
        auto rNormRemote = f2.makeReq("wt-norm-remote", {QueueItem{"remote-work", makeKey(998), false, false, {}}},
                                      "main", PriorityKey(std::vector<std::int64_t>{0, 0, -2}));
        const auto repRemote = f2.service->submitPreparedForTest(rNormRemote);
        f2.service->stepForTest();

        const auto stRemote = f2.service->commandForTest({{"command", "status"}, {"id", repRemote.at("id")}});
        REQUIRE_EQ(stRemote.at("state").get<std::string>(), "active");
        const bool startedOnRemote = std::any_of(f2.started.begin(), f2.started.end(), [](const Decision& d) {
            return d.run.jobId == "remote-work" && d.runnerId == "remote";
        });
        REQUIRE(startedOnRemote);
    }
}

void testInFlightProofDedupDefersDuplicateAndPrunesOnPass()
{
    SimulatedServiceFixture f("sds-unit-inflight-proof-dedup", Clock::time_point{std::chrono::seconds(4000)}, 4);
    f.addRunner("local", RunnerOpts{}.cpu(16.0f, 16, 80.0f).ram(32'000 * mib).disk(100'000 * mib).slice(16.0));
    for (const auto& name : {"shared-test", "other-test", "flaky-test"}) {
        f.addJob(name);
    }
    f.start();
    for (const auto& name : {"shared-test", "other-test", "flaky-test"}) {
        f.recordRun(name, "local", 2.0, 30.0, 256 * mib, 128 * mib, 10 * mib);
    }

    const auto sharedKey = makeKey(1201);
    const auto otherKey = makeKey(1202);
    const auto flakyKey = makeKey(1203);

    // Part 1: req1 runs shared-test (recordProof=true). req2 has both shared-test (same key, allowProofReuse=true)
    // and other-test. req2 must skip launching a duplicate shared-test, launch other-test immediately, and prune
    // shared-test as Proven the moment req1 passes.
    auto makeReq = [&](const std::string& tag, const std::vector<std::pair<std::string, JobKey>>& items) {
        std::vector<QueueItem> q;
        for (const auto& [jid, key] : items) {
            q.push_back(QueueItem{jid, key, true, true, {}});
        }
        return f.makeReq(tag, std::move(q));
    };

    const auto r1 = f.service->submitPreparedForTest(makeReq("wt-1", {{"shared-test", sharedKey}}));
    const auto r2 = f.service->submitPreparedForTest(
        makeReq("wt-2", {{"shared-test", sharedKey}, {"other-test", otherKey}}));
    f.service->stepForTest();

    const auto countJob = [&](const std::string& id) {
        return static_cast<std::size_t>(std::count_if(f.started.begin(), f.started.end(),
                                                      [&](const Decision& d) { return d.run.jobId == id; }));
    };
    REQUIRE_EQ(countJob("shared-test"), std::size_t{1});
    REQUIRE_EQ(countJob("other-test"), std::size_t{1});

    for (const auto& dec : f.started) {
        f.completeOk(dec.run.id, 5.0);
    }
    f.service->stepForTest();
    REQUIRE_EQ(countJob("shared-test"), std::size_t{1});
    const auto st1 = f.service->commandForTest({{"command", "status"}, {"id", r1.at("id")}});
    const auto st2 = f.service->commandForTest({{"command", "status"}, {"id", r2.at("id")}});
    REQUIRE_EQ(st1.at("state").get<std::string>(), "passed");
    REQUIRE_EQ(st2.at("state").get<std::string>(), "passed");
    bool req2SharedProven = false;
    for (const auto& jobEntry : st2.at("jobs")) {
        if (jobEntry.at("id") == "shared-test") {
            req2SharedProven = jobEntry.at("state") == "proven";
        }
    }
    REQUIRE(req2SharedProven);

    // Part 2: When an in-flight proof-recording job fails, the waiting duplicate request must immediately run it.
    const auto r3 = f.service->submitPreparedForTest(makeReq("wt-3", {{"flaky-test", flakyKey}}));
    const auto r4 = f.service->submitPreparedForTest(makeReq("wt-4", {{"flaky-test", flakyKey}}));
    f.service->stepForTest();
    REQUIRE_EQ(countJob("flaky-test"), std::size_t{1});

    f.completeFail(f.started.back().run.id, 1, {}, 2.0);
    f.service->stepForTest();
    REQUIRE_EQ(countJob("flaky-test"), std::size_t{2});
    const auto st3 = f.service->commandForTest({{"command", "status"}, {"id", r3.at("id")}});
    REQUIRE_EQ(st3.at("state").get<std::string>(), "failed");

    f.completeOk(f.started.back().run.id, 2.0);
    f.service->stepForTest();
    const auto st4 = f.service->commandForTest({{"command", "status"}, {"id", r4.at("id")}});
    REQUIRE_EQ(st4.at("state").get<std::string>(), "passed");
}

void testWorkspacePrepProtectsSlotAndSshConnectionPool()
{
    // Part 1: Slot protection during async workspace prep. A high-priority request whose workspace is preparing
    // on an open runner must prevent a lower-priority request (already holding a workspace on that runner) from
    // snatching the slot, and must launch immediately once its workspace prep completes.
    {
        SimulatedServiceFixture f("sds-unit-prep-slot-protect", Clock::time_point{std::chrono::seconds(5000)}, 4);
        f.addRunner("local", RunnerOpts{}.cpu(0.0f, 4, 80.0f).ram(8'000 * mib).disk(100'000 * mib).slice(4.0));
        f.addRunner("remote-1", RunnerOpts{}.disk(100'000 * mib, "ext4:remote").slice(8.0).configOnly());
        f.addJob("high-job");
        f.addJob("low-job");
        f.start();
        f.recordRun("high-job", "remote-1", 6.0, 30.0, 256 * mib, 128 * mib, 10 * mib);
        f.recordRun("low-job", "remote-1", 6.0, 30.0, 256 * mib, 128 * mib, 10 * mib);

        auto makeReq = [&](const std::string& tag, PriorityKey prio, const std::string& jobId, JobKey key) {
            auto req = f.makeReq(tag, {QueueItem{jobId, key, true, true, {}}}, "main", std::move(prio));
            req->home = "remote-1";
            return req;
        };

        auto highReq = makeReq("high-wt", PriorityKey(std::vector<std::int64_t>{0, 100}), "high-job", makeKey(1301));
        auto lowReq = makeReq("low-wt", PriorityKey(std::vector<std::int64_t>{0, 0}), "low-job", makeKey(1302));
        lowReq->workspaces.emplace("remote-1", Workspace::makeSimulatedForTest("remote-1", f.root / "ws-low-warm"));

        const auto rHigh = f.service->submitPreparedForTest(highReq);
        const auto highId = rHigh.at("id").get<std::uint64_t>();
        f.service->simulateWorkspacePrepPendingForTest(highId, "remote-1");
        f.service->submitPreparedForTest(lowReq);

        f.service->stepForTest();
        REQUIRE_EQ(f.started.size(), std::size_t{0});

        f.service->finishSimulatedWorkspacePrepForTest(highId, "remote-1");
        f.service->stepForTest();
        REQUIRE_EQ(f.started.size(), std::size_t{1});
        REQUIRE_EQ(f.started.front().run.jobId, "high-job");
        REQUIRE_EQ(f.started.front().runnerId, "remote-1");
    }

    // Part 2: SshConnections soft-cap (8 concurrent users proactively spill to a 2nd ControlMaster)
    // and keeps up to 2 idle persistent ControlMasters warm without teardown churn.
    {
        TempDir dir("sds-unit-ssh-pool");
        const auto binDir = dir.path / "bin";
        const auto ctlDir = dir.path / "ctl";
        std::filesystem::create_directories(binDir);
        std::filesystem::create_directories(ctlDir);
        const auto fakeSsh = binDir / "ssh";
        writeFile(fakeSsh, "#!/bin/sh\nexit 0\n");
        chmod(fakeSsh.c_str(), 0755);

        const char* oldPath = std::getenv("PATH");
        const ScopedEnv pathEnv("PATH", binDir.string() + (oldPath ? std::string(":") + oldPath : std::string{}));

        const pid_t pid = fork();
        REQUIRE(pid >= 0);
        if (pid == 0) {
            auto& ssh = SshConnections::instance();
            ssh.setControlDirectory(ctlDir);
            std::vector<std::uint64_t> ids;
            for (int i = 0; i < 9; ++i) {
                ids.push_back(ssh.acquire("pool-host"));
            }
            for (int i = 1; i < 8; ++i) {
                if (ids[i] != ids[0]) {
                    _exit(21);
                }
            }
            if (ids[8] == ids[0]) {
                _exit(22);
            }
            for (const auto id : ids) {
                ssh.release("pool-host", id);
            }
            std::vector<std::uint64_t> second;
            for (int i = 0; i < 9; ++i) {
                second.push_back(ssh.acquire("pool-host"));
            }
            if (second[0] != ids[0] && second[0] != ids[8]) {
                _exit(23);
            }
            if (second[8] != ids[0] && second[8] != ids[8]) {
                _exit(24);
            }
            for (const auto id : second) {
                ssh.release("pool-host", id);
            }
            ssh.closeAll();
            _exit(0);
        }
        int status = 0;
        while (waitpid(pid, &status, 0) < 0 && errno == EINTR) {
        }
        REQUIRE(WIFEXITED(status));
        REQUIRE_EQ(WEXITSTATUS(status), 0);
    }
}

void testBackgroundWorkUnavailableRefusesSubmitAndRun()
{
    SimulatedServiceFixture f("bg-status");
    const auto statusPath = f.root / "background-work-status-v1.json";

    // Missing status file leaves standalone invocations unblocked.
    REQUIRE(!backgroundWorkRefusalReason(statusPath, "scheduled test or build job").has_value());

    writeFile(statusPath, R"({"schema":1,"available":false,"reason":"cgroup missing"})");
    const auto refusal = backgroundWorkRefusalReason(statusPath, "scheduled test or build job");
    REQUIRE(refusal.has_value());
    REQUIRE(refusal->find("background work protection is unavailable") != std::string::npos);
    REQUIRE(refusal->find("cgroup missing") != std::string::npos);
    REQUIRE(refusal->find("Retry") != std::string::npos);

    f.config.runtimeDir = f.root / "runtime";
    f.config.socketPath = f.config.runtimeDir / "socket";
    f.config.adminSocketPath = f.config.runtimeDir / "admin.sock";
    f.config.lockPath = f.config.runtimeDir / "lock";
    f.config.sshControlDir = f.config.runtimeDir;
    f.config.sharedProofDir = f.config.stateDir / "proofs";
    f.config.fallbackLocalDisk = f.root;
    f.config.backgroundWorkStatusPath = statusPath;
    std::filesystem::create_directories(f.config.runtimeDir);
    f.start({}, false);

    for (const auto& cmd : std::vector<nlohmann::json>{
             nlohmann::json{{"command", "submit"}, {"worktree", f.root.string()}},
             nlohmann::json{{"command", "run"}, {"workdir", f.root.string()}, {"exec", "true"}},
         }) {
        const auto reply = f.service->answer(cmd, [](const nlohmann::json&) { return true; });
        REQUIRE_EQ(reply.value("done", false), true);
        REQUIRE(reply.contains("error"));
        const auto err = reply.value("error", std::string{});
        REQUIRE(err.find("background work protection is unavailable") != std::string::npos);
        REQUIRE(err.find("cgroup missing") != std::string::npos);
        REQUIRE(err.find("Retry") != std::string::npos);
    }

    // Malformed status file and symlinks fail closed.
    writeFile(statusPath, "{corrupt json");
    REQUIRE(backgroundWorkRefusalReason(statusPath, "ad-hoc build or test job").has_value());
    const auto targetPath = f.root / "target.json";
    writeFile(targetPath, R"({"schema":1,"available":true})");
    std::filesystem::remove(statusPath);
    std::filesystem::create_symlink(targetPath, statusPath);
    REQUIRE(backgroundWorkRefusalReason(statusPath, "ad-hoc build or test job").has_value());
    std::filesystem::remove(statusPath);

    writeFile(statusPath, R"({"schema":1,"available":true})");
    REQUIRE(!backgroundWorkRefusalReason(statusPath, "scheduled test or build job").has_value());
}

void testElasticAdmissionReboundAndCpuWait()
{
    // 1. Small active job (e.g. fresh-install using 2.5 / 3.0 cores) + modest foreign load (5.0 cores)
    //    leaves 17.6 sustained cores free (>= 65% of 25.6 = 16.64), so a high-CPU elastic job starts
    //    immediately without the binary runnerIdle cliff, and reserves full plannedCpu so nothing else packs.
    {
        TempDir dir("planner-small-active-elastic");
        const auto t0 = Clock::time_point{std::chrono::seconds(8000)};
        // 32 cores @ 80% -> cpuLimit = 25.6. Busy = 2.5 (small-job) + 5.0 (foreign) = 7.5 => raw.cpu = 24.5,
        // budget.cpu = 18.1, activeReboundCpu = 0.5, sustainedFreeCpu = 17.6 >= 16.64.
        auto raw = makeResources(24.5f, 32, 60'000 * mib, 64'000 * mib, 100'000 * mib);
        raw.countedUsage["run-small"].cpu = 2.5;
        raw.countedUsage["run-small"].ram = 512 * mib;
        Scheduler scheduler;
        scheduler.init(dir.path, {}, makeManualRunners("local", 80.0f, raw, t0));

        TestCases jobs;
        jobs["big-head"] = TestCase{{}, "big-head", "tests", "true", ""};
        jobs["tiny-second"] = TestCase{{}, "tiny-second", "tests", "true", ""};
        scheduler.addTestCases(jobs);
        scheduler.recordRun("big-head", "local", TestRun{1, 23.1, 4'000 * mib, 2'000 * mib, 10 * mib, 30.0, 0});
        scheduler.recordRun("tiny-second", "local", TestRun{1, 1.0, 500 * mib, 256 * mib, 10 * mib, 5.0, 0});

        ActiveRunsByRunner active;
        active["local"].push_back(Run{"run-small", "fresh-install", "sds-run-small.service", "/disk", "ext4:1",
                                      RunEstimate{3.0, 512 * mib, 512 * mib, 0, 120.0, 0.0},
                                      t0 + std::chrono::seconds(120), makeKey(10), false});

        std::deque<QueueItem> queue{
            QueueItem{"big-head", makeKey(1), true, true, {}},
            QueueItem{"tiny-second", makeKey(2), true, true, {}},
        };
        const auto decisions = scheduler.determineLaunchTargets(
            queue, {}, active, "ext4:1", "local", nullptr, nullptr, 0, nullptr, std::nullopt, t0);
        REQUIRE_EQ(decisions.size(), std::size_t{1});
        REQUIRE_EQ(decisions[0].run.jobId, "big-head");
        REQUIRE_EQ(queue.size(), std::size_t{1});
        REQUIRE_EQ(queue[0].testCaseId, "tiny-second");
    }

    // 2. Heavy active job (16.0 cores avg) momentarily dipping to 5.0 cores (activeReboundCpu = 11.0)
    //    must still block a second 23.1-core elastic job (no double-packing during brief compiler lulls),
    //    and CpuWait must not spuriously wake during an even deeper lull until the heavy job exits.
    {
        TempDir dir("planner-heavy-lull-no-double-pack");
        const auto t0 = Clock::time_point{std::chrono::seconds(8100)};
        RunnerSampler* sampler = nullptr;
        // Busy = 5.0 (heavy-job in lull) + 3.0 (foreign) = 8.0 => raw.cpu = 24.0, budget.cpu = 17.6,
        // activeReboundCpu = 11.0 => sustainedFreeCpu = 6.6 < 16.64.
        auto lullRaw = makeResources(24.0f, 32, 60'000 * mib, 64'000 * mib, 100'000 * mib);
        lullRaw.countedUsage["run-heavy"].cpu = 5.0;
        lullRaw.countedUsage["run-heavy"].ram = 4'000 * mib;
        Scheduler scheduler;
        scheduler.init(dir.path, {}, makeManualRunners("local", 80.0f, lullRaw, t0, std::chrono::milliseconds(50), &sampler));

        TestCases jobs;
        jobs["big-head"] = TestCase{{}, "big-head", "tests", "true", ""};
        scheduler.addTestCases(jobs);
        scheduler.recordRun("big-head", "local", TestRun{1, 23.1, 4'000 * mib, 2'000 * mib, 10 * mib, 30.0, 0});

        ActiveRunsByRunner active;
        active["local"].push_back(Run{"run-heavy", "build-rust-mutator", "sds-run-heavy.service", "/disk", "ext4:1",
                                      RunEstimate{16.0, 4'000 * mib, 4'000 * mib, 0, 120.0, 0.0},
                                      t0 + std::chrono::seconds(120), makeKey(11), false});

        std::deque<QueueItem> queue{QueueItem{"big-head", makeKey(1), true, true, {}}};
        CpuWait cpuWait;
        const auto decisions = scheduler.determineLaunchTargets(
            queue, {}, active, "ext4:1", "local", &cpuWait, nullptr, 0, nullptr, std::nullopt, t0);
        REQUIRE(decisions.empty());
        REQUIRE(cpuWait.sampler.get() == sampler);
        REQUIRE(std::abs(cpuWait.minimumSustainedCpu - (25.6 * 0.65)) < 1e-6);

        // Even deeper lull (heavy-job at 2.0, foreign 2.0 => budget.cpu = 21.6, activeReboundCpu = 14.0,
        // sustainedFreeCpu = 7.6 < 16.64): must not wake spuriously.
        auto deeperLull = makeResources(28.0f, 32, 60'000 * mib, 64'000 * mib, 100'000 * mib);
        deeperLull.countedUsage["run-heavy"].cpu = 2.0;
        deeperLull.countedUsage["run-heavy"].ram = 4'000 * mib;
        sampler->setSample(ResourceSample{deeperLull, t0 + std::chrono::seconds(1), std::chrono::milliseconds(50), nullptr});
        REQUIRE(!cpuWait.canStart(active["local"], t0 + std::chrono::seconds(1)));

        // Once the heavy job exits (active empty, foreign 6.0 => budget.cpu = 19.6 >= 16.64), CpuWait wakes.
        auto postExit = makeResources(26.0f, 32, 60'000 * mib, 64'000 * mib, 100'000 * mib);
        sampler->setSample(ResourceSample{postExit, t0 + std::chrono::seconds(2), std::chrono::milliseconds(50), nullptr});
        REQUIRE(cpuWait.canStart({}, t0 + std::chrono::seconds(2)));
    }

    // 3. CpuWait wakes accurately when foreign load drops beside a small active job even if the small job's
    //    live usage dips slightly (increasing activeReboundCpu while sustainedFreeCpu crosses 0.65 * cpuLimit).
    {
        TempDir dir("planner-small-active-cpuwait-wake");
        const auto t0 = Clock::time_point{std::chrono::seconds(8200)};
        RunnerSampler* sampler = nullptr;
        // Busy = 2.5 (small-job) + 7.0 (foreign) = 9.5 => raw.cpu = 22.5, budget.cpu = 16.1,
        // activeReboundCpu = 0.5 => sustainedFreeCpu = 15.6 < 16.64.
        auto blockedRaw = makeResources(22.5f, 32, 60'000 * mib, 64'000 * mib, 100'000 * mib);
        blockedRaw.countedUsage["run-small"].cpu = 2.5;
        Scheduler scheduler;
        scheduler.init(dir.path, {}, makeManualRunners("local", 80.0f, blockedRaw, t0, std::chrono::milliseconds(50), &sampler));

        TestCases jobs;
        jobs["big-head"] = TestCase{{}, "big-head", "tests", "true", ""};
        scheduler.addTestCases(jobs);
        scheduler.recordRun("big-head", "local", TestRun{1, 23.1, 4'000 * mib, 2'000 * mib, 10 * mib, 30.0, 0});

        ActiveRunsByRunner active;
        active["local"].push_back(Run{"run-small", "fresh-install", "sds-run-small.service", "/disk", "ext4:1",
                                      RunEstimate{3.0, 512 * mib, 512 * mib, 0, 120.0, 0.0},
                                      t0 + std::chrono::seconds(120), makeKey(12), false});

        std::deque<QueueItem> queue{QueueItem{"big-head", makeKey(1), true, true, {}}};
        CpuWait cpuWait;
        const auto decisions = scheduler.determineLaunchTargets(
            queue, {}, active, "ext4:1", "local", &cpuWait, nullptr, 0, nullptr, std::nullopt, t0);
        REQUIRE(decisions.empty());
        REQUIRE(std::abs(cpuWait.minimumCpu - (25.6 * 0.65 + 0.5)) < 1e-6);
        REQUIRE(std::abs(cpuWait.minimumSustainedCpu - (25.6 * 0.65)) < 1e-6);

        // Foreign load drops to 5.0 while small-job dips to 2.0 => budget.cpu = 18.6, activeReboundCpu = 1.0,
        // sustainedFreeCpu = 17.6 >= 16.64 => CpuWait wakes.
        auto unblockedRaw = makeResources(25.0f, 32, 60'000 * mib, 64'000 * mib, 100'000 * mib);
        unblockedRaw.countedUsage["run-small"].cpu = 2.0;
        sampler->setSample(ResourceSample{unblockedRaw, t0 + std::chrono::seconds(1), std::chrono::milliseconds(50), nullptr});
        REQUIRE(cpuWait.canStart(active["local"], t0 + std::chrono::seconds(1)));

        // CpuWait::merge preserves minimumSustainedCpu even when another wait has a smaller plain minimumCpu.
        CpuWait merged = cpuWait;
        CpuWait smallWait{cpuWait.sampler, t0 + std::chrono::seconds(1), 8.0, false, 0.0};
        merged.merge(smallWait);
        REQUIRE(std::abs(merged.minimumCpu - 8.0) < 1e-6);
        REQUIRE(std::abs(merged.minimumSustainedCpu - (25.6 * 0.65)) < 1e-6);
    }
}

void testCompilerStoreCollectionDecisions()
{
    // The schedule: a missing, unreadable or incomplete one means a pass is due now; otherwise at its `due` time.
    REQUIRE(compilerStoreCollectionDue(std::nullopt, 1000));
    REQUIRE(compilerStoreCollectionDue(std::string("{"), 1000));
    REQUIRE(compilerStoreCollectionDue(std::string("[1]"), 1000));
    REQUIRE(compilerStoreCollectionDue(std::string(R"({"schema":1})"), 1000));
    REQUIRE(compilerStoreCollectionDue(std::string(R"({"due":true})"), 1000));
    REQUIRE(compilerStoreCollectionDue(std::string(R"({"due":"2000"})"), 1000));
    REQUIRE(!compilerStoreCollectionDue(std::string(R"({"schema":1,"finished":900,"due":1060.5,"unfinished":null})"),
                                        1000));
    REQUIRE(compilerStoreCollectionDue(std::string(R"({"schema":1,"finished":900,"due":1000,"unfinished":"budget"})"),
                                       1000));
    REQUIRE(compilerStoreCollectionDue(std::string(R"({"due":999})"), 1000));

    // What the machine said, in the order the inspection prints it; the schedule is the rest, whatever it holds.
    const auto inspected = parseCompilerStoreInspection("NOW\t1700000000\nPRESENT\nBUSY\nSCHEDULE\n{\"due\":\n5}\n");
    REQUIRE_NEAR(inspected.now, 1700000000.0, 0.5);
    REQUIRE(inspected.present);
    REQUIRE(inspected.busy);
    REQUIRE(!inspected.collectedByCheckout);
    REQUIRE(inspected.schedule.has_value());
    REQUIRE_EQ(*inspected.schedule, std::string("{\"due\":\n5}\n"));
    const auto absent = parseCompilerStoreInspection("NOW\t5\n");
    REQUIRE(!absent.present);
    REQUIRE(!absent.schedule.has_value());

    // An absent store has nothing to collect; one its repository's maintenance collects is left to it; a busy
    // lock means a pass runs, and is not waited for; otherwise the schedule decides.
    CompilerStoreInspection inspection;
    inspection.now = 1000;
    REQUIRE(decideCompilerStoreCollection(inspection) == CompilerStoreCollectionOutcome::NoStore);
    inspection.present = true;
    REQUIRE(decideCompilerStoreCollection(inspection) == CompilerStoreCollectionOutcome::Started);
    inspection.schedule = R"({"due":4600})";
    REQUIRE(decideCompilerStoreCollection(inspection) == CompilerStoreCollectionOutcome::NotDue);
    inspection.schedule = R"({"due":1000})";
    REQUIRE(decideCompilerStoreCollection(inspection) == CompilerStoreCollectionOutcome::Started);
    inspection.busy = true;
    REQUIRE(decideCompilerStoreCollection(inspection) == CompilerStoreCollectionOutcome::Busy);
    inspection.collectedByCheckout = true;
    REQUIRE(decideCompilerStoreCollection(inspection) == CompilerStoreCollectionOutcome::CollectedByCheckout);

    // The pass: the revision's own collector, over the store, in a sandbox where only the store is writable.
    const CompilerStoreSite site{"server", "/srv/repos/seeddesk.git/seeddesk/compiler-cache", "abc123",
                                 {"/home/runner/sdscheduler/workspaces", "/mnt/second-disk/workspaces"}};
    // What the machine listed: its folders resolved, a workspace's target on each disk (one twice, as two folders
    // that resolve alike list it), and what is no workspace's target in a folder it resolved, which is never bound.
    auto view = parseCompilerStoreInspection(
        "NOW\t1700000100\nPRESENT\n"
        "FOLDER\t/home/runner/sdscheduler/workspaces\n"
        "FOLDER\t/mnt/second-disk/workspaces\n"
        "TARGET\t/home/runner/sdscheduler/workspaces/sds-execution-AAAA/data/target\n"
        "TARGET\t/home/runner/sdscheduler/workspaces/sds-execution-AAAA/data/target\n"
        "TARGET\t/mnt/second-disk/workspaces/sds-execution-BBBB/data/target\n"
        "TARGET\t/home/runner/sdscheduler/workspaces/sds-execution-AAAA/data/runs/r1/app-targets\n"
        "TARGET\t/mnt/second-disk/workspaces/sds-execution-BBBB/data/runs/r2/app-targets\n"
        "TARGET\t/mnt/second-disk/workspaces/sds-execution-BBBB/data/runs/../app-targets\n"
        "TARGET\t/mnt/second-disk/workspaces/sds-execution-BBBB/data/runs/r2/home\n"
        "TARGET\t/mnt/second-disk/workspaces/sds-execution-BBBB/data/runs/r2/x/app-targets\n"
        "TARGET\t/home/runner/elsewhere/sds-execution-CCCC/data/target\n"
        "TARGET\t/home/runner/sdscheduler/workspaces/sds-execution-DDDD/data/source\n"
        "TARGET\t/home/runner/sdscheduler/workspaces/other/data/target\n"
        "TARGET\t/home/runner/sdscheduler/workspaces/sds-execution-EEEE/data/target/../../logs/data/target\n"
        "SCHEDULE\n{}\n");
    REQUIRE_EQ(view.targets.size(), std::size_t{12});
    REQUIRE((view.folders ==
             std::vector<std::string>{"/home/runner/sdscheduler/workspaces", "/mnt/second-disk/workspaces"}));
    // The listing time is the clock read before the folders were, not the inspection's own.
    REQUIRE_EQ(view.listedAt, 0.0);
    view.listedAt = 1700000000.4;
    const auto plain = compilerStorePassCommand(site, "/srv/repos/seeddesk.git/seeddesk/compiler-cache-collector.1",
                                                view, false);
    REQUIRE((plain == std::vector<std::string>{
                 "python3", "-B", "/srv/repos/seeddesk.git/seeddesk/compiler-cache-collector.1/scripts/cache_maintenance.py",
                 "--collector", "objects", "--apply", "--compiler-cache", site.store,
                 "--workspaces-listed-at", "1700000000"}));
    const auto sandboxed = compilerStorePassCommand(site, "/srv/c", view, true);
    REQUIRE_EQ(afterUserNamespacePrefix(sandboxed).front(), std::string("/usr/bin/bwrap"));
    const auto has = [&](std::initializer_list<std::string_view> run) {
        const std::vector<std::string> wanted(run.begin(), run.end());
        return std::search(sandboxed.begin(), sandboxed.end(), wanted.begin(), wanted.end()) != sandboxed.end();
    };
    REQUIRE(has({"--unshare-net"}));
    REQUIRE(has({"--clearenv"}));
    // A fixed root of the system folders, right after the namespaces, that lists nothing of the host; `/` itself is
    // remounted read-only once the store is bound, before the environment is set.
    // The workspace targets the pass binds, read-only: those beyond the system root's own.
    const auto targetBinds = [](const std::vector<std::string>& command) {
        const auto systemRoot = systemFoldersRoot();
        return std::count(command.begin(), command.end(), std::string("--ro-bind-try")) -
            std::count(systemRoot.begin(), systemRoot.end(), std::string("--ro-bind-try"));
    };
    const auto clearenv = std::find(sandboxed.begin(), sandboxed.end(), std::string("--clearenv"));
    REQUIRE(clearenv != sandboxed.end());
    const auto systemRoot = systemFoldersRoot();
    REQUIRE(std::equal(systemRoot.begin(), systemRoot.end(), clearenv + 1));
    REQUIRE(std::find(sandboxed.begin(), sandboxed.end(), std::string("/home")) == sandboxed.end());
    const auto storeBind = std::find(sandboxed.begin(), sandboxed.end(), std::string("--bind"));
    const std::vector<std::string> remount{"--remount-ro", "/"};
    const auto remounted = std::search(sandboxed.begin(), sandboxed.end(), remount.begin(), remount.end());
    const auto firstSetenv = std::find(sandboxed.begin(), sandboxed.end(), std::string("--setenv"));
    REQUIRE(remounted != sandboxed.end());
    REQUIRE(storeBind < remounted);
    REQUIRE(remounted < firstSetenv);
    REQUIRE(has({"--ro-bind", "/srv/c", "/mnt/sds/collector"}));
    REQUIRE(has({"--bind", site.store, site.store}));
    REQUIRE(has({"--", "python3", "-B", "/mnt/sds/collector/scripts/cache_maintenance.py", "--collector", "objects",
                 "--apply", "--compiler-cache", site.store, "--workspaces-listed-at", "1700000000"}));
    REQUIRE_EQ(std::count(sandboxed.begin(), sandboxed.end(), std::string("--bind")), 1);
    // Each workspace's target on either disk is seen read-only, once, after the system folders and the private /tmp
    // and /var/tmp, so the pass sees every job's links by where its workspace lies; nothing else of
    // a workspace, and nothing outside the folders the machine resolved, is bound.
    REQUIRE(has({"--tmpfs", "/tmp", "--tmpfs", "/var/tmp", "--tmpfs", "/run"}));
    const auto masked = std::find(sandboxed.begin(), sandboxed.end(), std::string("/run"));
    REQUIRE(masked != sandboxed.end());
    const std::vector<std::string> targets{
        "--ro-bind-try", "/home/runner/sdscheduler/workspaces/sds-execution-AAAA/data/target",
        "/home/runner/sdscheduler/workspaces/sds-execution-AAAA/data/target",
        "--ro-bind-try", "/mnt/second-disk/workspaces/sds-execution-BBBB/data/target",
        "/mnt/second-disk/workspaces/sds-execution-BBBB/data/target",
        "--ro-bind-try", "/home/runner/sdscheduler/workspaces/sds-execution-AAAA/data/runs/r1/app-targets",
        "/home/runner/sdscheduler/workspaces/sds-execution-AAAA/data/runs/r1/app-targets",
        "--ro-bind-try", "/mnt/second-disk/workspaces/sds-execution-BBBB/data/runs/r2/app-targets",
        "/mnt/second-disk/workspaces/sds-execution-BBBB/data/runs/r2/app-targets"};
    REQUIRE(std::search(masked, sandboxed.end(), targets.begin(), targets.end()) == masked + 1);
    REQUIRE_EQ(targetBinds(sandboxed), 4);
    auto unresolved = view;
    unresolved.folders.clear();
    const auto unwatched = compilerStorePassCommand(site, "/srv/c", unresolved, true);
    REQUIRE_EQ(targetBinds(unwatched), 0);

    // The machine lists every workspace's target in every folder, by the folder's resolved name: a workspace
    // without its data any more, a link in a target's place, and folders that are no workspace are not listed; a
    // disk configured as a symlink is listed where it leads.
    {
        TempDir disks("compiler-store-targets");
        const auto first = disks.path / "first";
        const auto second = disks.path / "second disk";
        const auto store = disks.path / "repository/seeddesk/compiler-cache";
        std::filesystem::create_directories(store);
        for (const auto& made : {first / "sds-execution-a1/data/target", second / "sds-execution-b2/data/target",
                                 first / "sds-execution-gone/logs", first / "other/data/target",
                                 first / "sds-execution-c3/data/source", disks.path / "elsewhere"}) {
            std::filesystem::create_directories(made);
        }
        std::filesystem::create_directories(second / "sds-execution-l4/data");
        std::filesystem::create_directory_symlink(disks.path / "elsewhere", second / "sds-execution-l4/data/target");
        const auto real = disks.path / "real disk";
        const auto linked = disks.path / "linked disk";
        std::filesystem::create_directories(real / "sds-execution-c5/data/target");
        // Running runs' app targets on two disks, the second reached through a symlink; a run without app targets,
        // and a link in their place, are not listed.
        std::filesystem::create_directories(first / "sds-execution-a1/data/runs/r1/app-targets/calculator");
        std::filesystem::create_directories(real / "sds-execution-c5/data/runs/r2/app-targets");
        std::filesystem::create_directories(real / "sds-execution-c5/data/runs/r3/home");
        std::filesystem::create_directories(real / "sds-execution-c5/data/runs/r4");
        std::filesystem::create_directory_symlink(disks.path / "elsewhere",
                                                  real / "sds-execution-c5/data/runs/r4/app-targets");
        std::filesystem::create_directory_symlink(real, linked);
        const auto listed = runLocal({"sh", "-c", std::string(compilerStoreInspectionScript()),
                                      "sds-compiler-cache-inspect", store.string(), first.string(), second.string(),
                                      (disks.path / "missing").string(), linked.string()});
        REQUIRE_EQ(listed.status, 0);
        const auto seen = parseCompilerStoreInspection(listed.text);
        REQUIRE(seen.present);
        REQUIRE(seen.now > 0);
        const auto resolved = [](const std::filesystem::path& path) {
            return std::filesystem::canonical(path).string();
        };
        REQUIRE((seen.folders == std::vector<std::string>{resolved(first), resolved(second), resolved(real)}));
        REQUIRE((seen.targets ==
                 std::vector<std::string>{resolved(first) + "/sds-execution-a1/data/target",
                                          resolved(first) + "/sds-execution-a1/data/runs/r1/app-targets",
                                          resolved(second) + "/sds-execution-b2/data/target",
                                          resolved(real) + "/sds-execution-c5/data/target",
                                          resolved(real) + "/sds-execution-c5/data/runs/r2/app-targets"}));
        auto listedView = seen;
        listedView.listedAt = seen.now;
        const auto bound = compilerStorePassCommand(site, "/srv/c", listedView, true);
        REQUIRE_EQ(targetBinds(bound), 5);
    }

    // A store and a revision that are not what workspace preparation records are refused before anything runs.
    REQUIRE_THROWS(collectCompilerStore({"local", "/tmp/elsewhere", "abc", {}}, false), std::runtime_error);
    REQUIRE_THROWS(collectCompilerStore({"local", "/r/.git/seeddesk/compiler-cache", "HEAD; rm", {}}, false),
                   std::runtime_error);

    // The service's record: one entry per machine and store, with the newest revision a workspace checked out;
    // a machine that leaves takes its stores with it, and a store that cannot be collected does not stop the
    // others.
    std::vector<std::string> looked;
    std::vector<std::vector<std::string>> asked;
    CompilerStoreCollection* watched = nullptr;
    CompilerStoreCollection collection([&](const CompilerStoreSite& at, const CompilerStoreFolders& current) {
        looked.push_back(at.host + " " + at.revision);
        if (at.host == "broken") {
            throw std::runtime_error("unreachable");
        }
        CompilerStoreCollectionResult result;
        if (at.revision == "old-local") {
            result.outcome = CompilerStoreCollectionOutcome::NoCollector;
            return result;
        }
        if (at.revision == "old-base") {
            result.outcome = CompilerStoreCollectionOutcome::Started;
            result.pid = 43;
            result.fallbackRevision = "2";
            return result;
        }
        if (at.host == "server" && asked.empty()) {
            // A preparation on another disk while this store is looked at: the folders asked for after the
            // machine's clock was read hold it.
            watched->remember({"server", "/s/seeddesk/compiler-cache", at.revision, {"/disk-late"}});
            asked.push_back(current());
        }
        result.outcome = at.host == "local" ? CompilerStoreCollectionOutcome::NotDue
                                            : CompilerStoreCollectionOutcome::Started;
        if (result.outcome == CompilerStoreCollectionOutcome::Started) {
            result.pid = 42;
        }
        return result;
    });
    watched = &collection;
    collection.remember({"broken", "/b/seeddesk/compiler-cache", "1", {}});
    collection.remember({"local", "/l/seeddesk/compiler-cache", "1", {"/l/workspaces"}});
    collection.remember({"server", "/s/seeddesk/compiler-cache", "1", {"/disk-a/workspaces/", "/disk-b"}});
    collection.remember({"server", "/s/seeddesk/compiler-cache", "2", {"/disk-c", "/disk-a/workspaces"}});
    REQUIRE_EQ(collection.sites().size(), std::size_t{3});
    for (const auto& known : collection.sites()) {
        if (known.host == "server") {
            REQUIRE((known.workspaceFolders ==
                     std::vector<std::string>{"/disk-a/workspaces", "/disk-b", "/disk-c"}));
        }
    }
    const auto said = collection.tick();
    REQUIRE((looked == std::vector<std::string>{"broken 1", "local 1", "server 2"}));
    REQUIRE_EQ(said.at("broken:/b/seeddesk/compiler-cache"), std::string("failed: unreachable"));
    REQUIRE_EQ(said.at("local:/l/seeddesk/compiler-cache"), std::string("not due"));
    REQUIRE_EQ(said.at("server:/s/seeddesk/compiler-cache"), std::string("started (process 42)"));
    REQUIRE((asked == std::vector<std::vector<std::string>>{
                          {"/disk-a/workspaces", "/disk-b", "/disk-c", "/disk-late"}}));

    // A preparation on a revision older than the collection's flags is the newest: the machine runs the store's
    // pinned collector, and says so; one with nothing pinned starts none.
    collection.remember({"server", "/s/seeddesk/compiler-cache", "old-base", {}});
    collection.remember({"local", "/l/seeddesk/compiler-cache", "old-local", {}});
    looked.clear();
    const auto meanwhile = collection.tick();
    REQUIRE((looked == std::vector<std::string>{"broken 1", "local old-local", "server old-base"}));
    REQUIRE_EQ(meanwhile.at("server:/s/seeddesk/compiler-cache"),
               std::string("started with the collector of 2 (process 43)"));
    REQUIRE_EQ(meanwhile.at("local:/l/seeddesk/compiler-cache"), std::string("no collector in its revision"));
    collection.forget("server");
    looked.clear();
    collection.tick();
    REQUIRE((looked == std::vector<std::string>{"broken 1", "local old-local"}));

    // The service names every disk configured for the workspace's machine among the store's folders.
    {
        auto workspace = Workspace::makeSimulatedForTest("server", "/srv/ws");
        std::map<std::string, RunnerSettings> runners;
        REQUIRE(!compilerStoreSiteOf(*workspace, runners).has_value());
        workspace->compilerStoreSite =
            CompilerStoreSite{"server", "/s/seeddesk/compiler-cache", "2", {"/disk-b/workspaces"}};
        RunnerSettings server;
        server.disks = {"/disk-a/workspaces", "/disk-b/workspaces"};
        runners["server"] = server;
        RunnerSettings other;
        other.disks = {"/elsewhere"};
        runners["other"] = other;
        const auto withDisks = compilerStoreSiteOf(*workspace, runners);
        REQUIRE(withDisks.has_value());
        REQUIRE((withDisks->workspaceFolders ==
                 std::vector<std::string>{"/disk-b/workspaces", "/disk-a/workspaces", "/disk-b/workspaces"}));
        runners.erase("server");
        REQUIRE((compilerStoreSiteOf(*workspace, runners)->workspaceFolders ==
                 std::vector<std::string>{"/disk-b/workspaces"}));
    }
}

// A repository whose newest commit carries a stand-in for the objects collector, and whose older one carries a
// collector from before `--compiler-cache`. The stand-in holds the store's collection lock as the real one does,
// says through a FIFO that it runs, waits until the test lets it finish, and records its schedule.
struct CollectorRepository
{
    std::string oldRevision;
    std::string revision;
};

CollectorRepository makeCollectorRepository(const std::filesystem::path& checkout)
{
    const auto run = [&](const std::vector<std::string>& command) {
        const auto out = runLocal(command);
        if (out.status != 0) {
            throw TestFailure("command failed: " + out.said());
        }
        return withoutNewline(out.text);
    };
    run({"git", "init", "-q", "-b", "main", checkout.string()});
    const std::vector<std::string> git{"git", "-C", checkout.string(), "-c", "user.name=t", "-c", "user.email=t@t"};
    const auto commit = [&](const std::string& message) {
        auto add = git;
        add.insert(add.end(), {"add", "-A"});
        run(add);
        auto make = git;
        make.insert(make.end(), {"commit", "-q", "-m", message});
        run(make);
        auto head = git;
        head.insert(head.end(), {"rev-parse", "HEAD"});
        return run(head);
    };
    writeFile(checkout / "scripts/cache_maintenance.py",
              "raise SystemExit('a collector that sees whole workspace folders, with --compiler-cache only')\n");
    CollectorRepository repository;
    repository.oldRevision = commit("old collector");
    writeFile(checkout / "scripts/collector_name.py", "NAME = 'exported with its collector'\n");
    writeFile(checkout / "scripts/cache_maintenance.py",
              "import fcntl, json, os, select, subprocess, sys, time\n"
              "import collector_name\n"
              "store = sys.argv[sys.argv.index('--compiler-cache') + 1]\n"
              "listed = int(sys.argv[sys.argv.index('--workspaces-listed-at') + 1])\n"
              "probe = os.path.join(store, 'probe.json')\n"
              "paths = json.load(open(probe)) if os.path.exists(probe) else []\n"
              "seen = {path: os.path.exists(path) for path in paths}\n"
              "lock = os.open(os.path.join(store, 'collection.lock'), os.O_RDWR | os.O_CREAT, 0o600)\n"
              "fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)\n"
              "release = os.open(os.path.join(store, 'release.fifo'), os.O_RDONLY | os.O_NONBLOCK)\n"
              "try:\n"
              "    io = subprocess.run(['ionice', '-p', str(os.getpid())], capture_output=True, text=True).stdout\n"
              "except OSError:\n"
              "    io = ''\n"
              "with open(os.path.join(store, 'pass.json'), 'w') as out:\n"
              "    json.dump(dict(argv=sys.argv[1:], nice=os.nice(0), program=os.path.abspath(__file__),\n"
              "                   name=collector_name.NAME, io=io.strip(), listed=listed, seen=seen), out)\n"
              "with open(os.path.join(store, 'started.fifo'), 'w') as fifo:\n"
              "    fifo.write('started')\n"
              "select.select([release], [], [])\n"
              "os.read(release, 16)\n"
              "now = time.time()\n"
              "with open(os.path.join(store, 'collection.json'), 'w') as out:\n"
              "    json.dump(dict(schema=1, finished=now, due=now + 3600, unfinished=None), out)\n");
    repository.revision = commit("collector with server stores");
    return repository;
}

// Waits until `fd` can be read or its process ended, the event itself; the bound only ends a test that broke.
bool waitReadable(int fd)
{
    pollfd watched{fd, POLLIN, 0};
    return ::poll(&watched, 1, 120'000) == 1;
}

// One pass the collection starts over `site`, followed from its start to the end of its detached process: what it
// recorded (`pass.json`).
nlohmann::json followCollectorPass(const CompilerStoreSite& site, bool sandboxed,
                                   const CompilerStoreFolders& current = {},
                                   const std::optional<std::string>& fallback = std::nullopt)
{
    const std::filesystem::path store = site.store;
    const auto state = store.parent_path();
    for (const auto* name : {"started.fifo", "release.fifo"}) {
        std::filesystem::remove(store / name);
        REQUIRE_EQ(mkfifo((store / name).c_str(), 0600), 0);
    }
    const int started = ::open((store / "started.fifo").c_str(), O_RDONLY | O_NONBLOCK | O_CLOEXEC);
    REQUIRE(started >= 0);
    const auto result = collectCompilerStore(site, sandboxed, current);
    REQUIRE(result.outcome == CompilerStoreCollectionOutcome::Started);
    REQUIRE(result.fallbackRevision == fallback);
    REQUIRE(result.pid.has_value());
    // The pass process is not this one's child: its machine's session owns it. Its pidfd tells when it ends.
    const int process = static_cast<int>(syscall(SYS_pidfd_open, static_cast<pid_t>(*result.pid), 0));
    REQUIRE(waitReadable(started));
    char said[16] = {};
    REQUIRE(::read(started, said, sizeof said) > 0);
    ::close(started);
    REQUIRE_EQ(std::string(said), std::string("started"));

    // While it runs, it holds the lock: the next look starts nothing and does not wait.
    REQUIRE(collectCompilerStore(site, sandboxed).outcome == CompilerStoreCollectionOutcome::Busy);
    const auto pass = nlohmann::json::parse(readFile(store / "pass.json"));
    // The machine's clock when the workspaces were listed, which was before the pass began.
    const auto listed = pass.at("listed").get<long long>();
    REQUIRE(listed > 0 && listed <= static_cast<long long>(std::time(nullptr)));
    REQUIRE((pass.at("argv").get<std::vector<std::string>>() ==
             std::vector<std::string>{"--collector", "objects", "--apply", "--compiler-cache", site.store,
                                      "--workspaces-listed-at", std::to_string(listed)}));
    REQUIRE_EQ(pass.at("nice").get<int>(), 19);
    REQUIRE_EQ(pass.at("name").get<std::string>(), std::string("exported with its collector"));
    // Idle I/O priority wherever the machine lets a process take it.
    if (runLocal({"sh", "-c", "ionice -c 3 true"}).status == 0) {
        REQUIRE_EQ(pass.at("io").get<std::string>(), std::string("idle"));
    }
    const std::filesystem::path program = pass.at("program").get<std::string>();
    if (sandboxed) {
        REQUIRE_EQ(program, std::filesystem::path("/mnt/sds/collector/scripts/cache_maintenance.py"));
    } else {
        REQUIRE(program.parent_path().parent_path().filename().string().rfind("compiler-cache-collector.", 0) == 0);
        REQUIRE_EQ(program.parent_path().parent_path().parent_path(), state);
    }

    const int release = ::open((store / "release.fifo").c_str(), O_WRONLY | O_NONBLOCK | O_CLOEXEC);
    REQUIRE(release >= 0);
    REQUIRE_EQ(::write(release, "go", 2), 2);
    ::close(release);
    if (process >= 0) {
        REQUIRE(waitReadable(process));
        ::close(process);
    } else {
        REQUIRE_EQ(errno, ESRCH);
    }
    // It recorded when the next pass is due and took its collector with it.
    REQUIRE(std::filesystem::exists(store / "collection.json"));
    for (const auto& entry : std::filesystem::directory_iterator(state)) {
        REQUIRE(entry.path().filename().string().rfind("compiler-cache-collector.", 0) != 0 ||
                entry.path().filename() == "compiler-cache-collector.recent");
    }
    return pass;
}

void testCompilerStoreCollectionStartsDuePassesOnLocalAndRemoteHosts()
{
    TempDir dir("compiler-store-collection");
    const auto repository = makeCollectorRepository(dir.path / "checkout");
    const auto common = dir.path / "checkout/.git";
    const auto state = common / "seeddesk";
    const auto store = state / "compiler-cache";
    CompilerStoreSite site{"local", store.string(), repository.revision, {}};

    REQUIRE(collectCompilerStore(site, false).outcome == CompilerStoreCollectionOutcome::NoStore);
    std::filesystem::create_directories(state);
    REQUIRE_EQ(mkdir(store.c_str(), 0700), 0);

    // A revision whose collector predates `--workspaces-listed-at`, with no collector pinned yet, starts nothing and
    // leaves nothing behind.
    const CompilerStoreSite older{"local", store.string(), repository.oldRevision, {}};
    const auto collectorsBeside = [&] {
        std::size_t collectors = 0;
        for (const auto& entry : std::filesystem::directory_iterator(state)) {
            collectors += entry.path().filename().string().rfind("compiler-cache-collector.", 0) == 0 ? 1 : 0;
        }
        return collectors;
    };
    REQUIRE(collectCompilerStore(older, false).outcome == CompilerStoreCollectionOutcome::NoCollector);
    REQUIRE_EQ(collectorsBeside(), std::size_t{0});
    const std::vector<std::string> git{"git", "--git-dir", common.string()};
    const auto pinned = [&] {
        auto command = git;
        command.insert(command.end(), {"rev-parse", "-q", "--verify", std::string(compilerStoreCollectorRef)});
        return withoutNewline(runLocal(command).text);
    };
    REQUIRE(pinned().empty());

    // A collector an earlier pass left an hour ago is removed when the next starts; a recent one may be a pass
    // that is still starting, and stays.
    writeFile(state / "compiler-cache-collector.stale/scripts/cache_maintenance.py", "");
    writeFile(state / "compiler-cache-collector.recent/scripts/cache_maintenance.py", "");
    const auto twoHoursAgo = std::filesystem::file_time_type::clock::now() - std::chrono::hours(2);
    std::filesystem::last_write_time(state / "compiler-cache-collector.stale", twoHoursAgo);

    followCollectorPass(site, false);
    REQUIRE(!std::filesystem::exists(state / "compiler-cache-collector.stale"));
    REQUIRE(std::filesystem::exists(state / "compiler-cache-collector.recent"));
    const auto schedule = nlohmann::json::parse(readFile(store / "collection.json"));
    REQUIRE(schedule.at("due").get<double>() > static_cast<double>(std::time(nullptr)) + 3000);

    REQUIRE(collectCompilerStore(site, false).outcome == CompilerStoreCollectionOutcome::NotDue);

    // Due again, as after a pass that ran out of its time budget: the next look starts one at once.
    writeFile(store / "collection.json",
              R"({"schema":1,"finished":1,"due":)" + std::to_string(std::time(nullptr) - 1) +
                  R"(,"unfinished":"budget"})");
    followCollectorPass(site, false);

    // The collector that started those passes is pinned in the repository: a preparation on the older revision now
    // runs it.
    REQUIRE_EQ(pinned(), repository.revision);
    writeFile(store / "collection.json", R"({"schema":1,"due":0})");
    followCollectorPass(older, false, {}, repository.revision);

    // Its repository's own maintenance tick collects it, with the checkouts' links in view: left to that.
    writeFile(state / "maintenance/objects.json", R"({"schema":1,"due":0})");
    REQUIRE(collectCompilerStore(site, false).outcome == CompilerStoreCollectionOutcome::CollectedByCheckout);
    std::filesystem::remove_all(state / "maintenance");

    // A real sandbox where this machine allows one inside the test's own.
    if (runLocal({"/usr/bin/bwrap", "--ro-bind", "/", "/", "/bin/true"}).status == 0) {
        CompilerStoreSite sandboxedSite = site;
        // Workspaces on two disks, the second configured through a symlink: the pass sees each one's target, by
        // the resolved name its jobs record links by, and nothing else of it. The disks lie below /tmp whatever
        // TMPDIR names, so only the pass's binds can show them: its /tmp is a fresh one.
        struct Removed
        {
            std::filesystem::path path;
            ~Removed() { std::filesystem::remove_all(path); }
        } base{std::filesystem::path("/tmp") /
               ("sds-unit-compiler-store-disks-" + std::to_string(getpid()) + "-" +
                dir.path.filename().string())};
        std::filesystem::remove_all(base.path);
        const auto first = base.path / "disk-a";
        const auto secondReal = base.path / "disk-b real";
        const auto secondLink = base.path / "disk-b link";
        std::filesystem::create_directories(secondReal);
        std::filesystem::create_directory_symlink(secondReal, secondLink);
        sandboxedSite.workspaceFolders = {first.string(), secondLink.string()};
        const auto resolvedFirst = [&] {
            std::filesystem::create_directories(first);
            return std::filesystem::canonical(first);
        }();
        const auto resolvedSecond = std::filesystem::canonical(secondReal);
        const std::vector<std::filesystem::path> targets{
            resolvedFirst / "sds-execution-a1/data/target", resolvedSecond / "sds-execution-b2/data/target",
            resolvedFirst / "sds-execution-a1/data/runs/r1/app-targets/calculator",
            resolvedSecond / "sds-execution-b2/data/runs/r2/app-targets/notes"};
        const std::vector<std::filesystem::path> hidden{resolvedFirst / "sds-execution-a1/data/source",
                                                        resolvedSecond / "sds-execution-b2/logs",
                                                        secondLink / "sds-execution-b2/logs",
                                                        resolvedSecond / "sds-execution-b2/data/runs/r2/home"};
        auto probe = nlohmann::json::array();
        for (const auto& folder : targets) {
            std::filesystem::create_directories(folder);
            writeFile(folder / "linked", "");
            probe.push_back((folder / "linked").string());
        }
        for (const auto& folder : hidden) {
            std::filesystem::create_directories(folder);
            probe.push_back(folder.string());
        }
        writeFile(store / "probe.json", probe.dump());
        writeFile(store / "collection.json", R"({"schema":1,"due":0})");
        const auto pass = followCollectorPass(sandboxedSite, true);
        std::filesystem::remove(store / "probe.json");
        for (const auto& folder : targets) {
            REQUIRE(pass.at("seen").at((folder / "linked").string()).get<bool>());
        }
        for (const auto& folder : hidden) {
            REQUIRE(!pass.at("seen").at(folder.string()).get<bool>());
        }
    } else {
        std::cout << "compiler store collection: nested sandboxes are not allowed here; the sandboxed pass is not run\n";
    }

    // A server: its store sits in the bare repository SDScheduler pushes to, reached over SSH. The stand-in ssh
    // runs the command here, as sshd would there; the pass still has to leave the session for the command to end.
    const auto bare = dir.path / "server/repositories/seeddesk.git";
    REQUIRE_EQ(runLocal({"git", "clone", "-q", "--bare", (dir.path / "checkout").string(), bare.string()}).status, 0);
    const auto serverStore = bare / "seeddesk/compiler-cache";
    std::filesystem::create_directories(serverStore.parent_path());
    REQUIRE_EQ(mkdir(serverStore.c_str(), 0700), 0);
    const auto binDir = dir.path / "bin";
    const auto ctlDir = dir.path / "ctl";
    std::filesystem::create_directories(ctlDir);
    writeFile(binDir / "ssh",
              "#!/bin/sh\n"
              "while [ $# -gt 0 ]; do\n"
              "    case $1 in\n"
              "        -f|-O) exit 0 ;;\n"
              "        --) shift; shift\n"
              "            case $1 in\n"
              "                *sds-compiler-cache-clock*) echo clock >> \"$SDS_TEST_REMOTE_LOG\" ;;\n"
              "                *sds-compiler-cache-inspect*) echo listing >> \"$SDS_TEST_REMOTE_LOG\" ;;\n"
              "            esac\n"
              "            exec sh -c \"$1\" ;;\n"
              "    esac\n"
              "    shift\n"
              "done\n"
              "exit 0\n");
    chmod((binDir / "ssh").c_str(), 0755);
    const char* oldPath = std::getenv("PATH");
    const ScopedEnv pathEnv("PATH", binDir.string() + (oldPath ? std::string(":") + oldPath : std::string{}));
    SshConnections::instance().setControlDirectory(ctlDir);
    const auto remoteLog = dir.path / "remote.log";
    const ScopedEnv logEnv("SDS_TEST_REMOTE_LOG", remoteLog.string());
    const CompilerStoreSite server{"collector-server", serverStore.string(), repository.revision, {}};
    // The machine's clock is read before the site's folders are, and the workspaces are listed in those folders
    // after both: a folder a preparation adds after the clock holds no reference recorded before it.
    const auto serverDisk = dir.path / "server/workspaces";
    std::filesystem::create_directories(serverDisk / "sds-execution-s1/data/target");
    std::vector<std::string> asked;
    const auto pass = followCollectorPass(server, false, [&] {
        std::ofstream(remoteLog, std::ios::app) << "folders\n";
        asked.push_back(serverDisk.string());
        return std::vector<std::string>{serverDisk.string()};
    });
    // The pass's own look; the busy look that follows it reads the clock and lists again.
    const std::string ordered = "clock\nfolders\nlisting\n";
    REQUIRE_EQ(readFile(remoteLog).substr(0, ordered.size()), ordered);
    REQUIRE_EQ(asked.size(), std::size_t{1});
    REQUIRE(pass.at("listed").get<long long>() > 0);
    REQUIRE(collectCompilerStore(server, false).outcome == CompilerStoreCollectionOutcome::NotDue);
    REQUIRE(std::filesystem::exists(serverStore / "collection.json"));
    SshConnections::instance().closeAll();

    // The pin keeps its commit when nothing else does: with every branch moved off it and the repository collected,
    // as a server's repository is once a request's refs are dropped, an older preparation still runs the pinned
    // collector.
    const auto inRepository = [&](std::initializer_list<std::string> arguments) {
        auto command = git;
        command.insert(command.end(), arguments);
        return runLocal(command).status;
    };
    REQUIRE_EQ(inRepository({"update-ref", "refs/heads/main", repository.oldRevision}), 0);
    REQUIRE_EQ(inRepository({"reflog", "expire", "--expire=now", "--all"}), 0);
    REQUIRE_EQ(inRepository({"gc", "--prune=now", "-q"}), 0);
    REQUIRE_EQ(inRepository({"cat-file", "-e", repository.revision + "^{commit}"}), 0);
    writeFile(store / "collection.json", R"({"schema":1,"due":0})");
    followCollectorPass(older, false, {}, repository.revision);
    // Without the pin, the same collection takes the commit, and nothing is left to run.
    REQUIRE_EQ(inRepository({"update-ref", "-d", std::string(compilerStoreCollectorRef)}), 0);
    REQUIRE_EQ(inRepository({"reflog", "expire", "--expire=now", "--all"}), 0);
    REQUIRE_EQ(inRepository({"gc", "--prune=now", "-q"}), 0);
    REQUIRE(inRepository({"cat-file", "-e", repository.revision + "^{commit}"}) != 0);
    writeFile(store / "collection.json", R"({"schema":1,"due":0})");
    REQUIRE(collectCompilerStore(older, false).outcome == CompilerStoreCollectionOutcome::NoCollector);
}

void testQueueFairnessAndCreditBasedGigaJobDraining()
{
    TempDir dir("queue-fairness-giga-drain");
    const auto wsLocal = dir.path / "ws-local";
    std::filesystem::create_directories(wsLocal);

    // Part 1: Cross-queue fairness regardless of priority tuples (Priority in main must not starve side).
    {
        std::vector<std::pair<std::string, Decision>> started;
        SimulatedServiceFixture f(dir.path, "s1", Clock::time_point{std::chrono::seconds(10000)}, 4);
        f.addRunner("local", RunnerOpts{}.ram(32'000 * mib).disk(200'000 * mib, "ext4:l", wsLocal).slice(8.0));
        f.addJob("j-2c");
        f.start({}, false);
        f.recordRun("j-2c", "local", 2.0, 10.0, 256 * mib, 128 * mib, 10 * mib);
        f.installSimulatedHooks(nullptr, [&](const Request& req, const Decision& dec, const TestCase&) {
            started.emplace_back(req.queueName, dec);
        });

        auto makeFourJobReq = [&](const std::string& tag, const std::string& queueName, PriorityKey prio,
                                  std::uint64_t baseKey) {
            std::vector<QueueItem> items;
            for (int i = 0; i < 4; ++i) {
                QueueItem item{"j-2c", makeKey(baseKey + i), false, false, {}};
                item.occurrenceId = "j-2c#" + std::to_string(i);
                items.push_back(std::move(item));
            }
            return f.makeReq(tag, std::move(items), queueName, std::move(prio));
        };

        f.service->submitPreparedForTest(
            makeFourJobReq("wt-main-hi", "main", PriorityKey(std::vector<std::int64_t>{0, 100, -1}), 2100));
        f.service->submitPreparedForTest(
            makeFourJobReq("wt-side-norm", "side", PriorityKey(std::vector<std::int64_t>{0, 0, -1}), 2200));
        f.service->stepForTest();

        REQUIRE_EQ(started.size(), std::size_t{4});
        std::size_t mainStarts = 0;
        std::size_t sideStarts = 0;
        for (const auto& [queueName, dec] : started) {
            static_cast<void>(dec);
            if (queueName == "main") {
                ++mainStarts;
            } else if (queueName == "side") {
                ++sideStarts;
            }
        }
        REQUIRE_EQ(mainStarts, std::size_t{2});
        REQUIRE_EQ(sideStarts, std::size_t{2});
    }

    // Part 2: Credit-based Giga-Job draining ("Ansparen") across contending queues,
    // plus catch-up fairness afterward.
    {
        std::vector<std::pair<std::string, Decision>> started;
        std::map<std::string, double> liveRunsCpu;
        SimulatedServiceFixture f(dir.path, "s2", Clock::time_point{std::chrono::seconds(11000)}, 4);
        f.addRunner("local", RunnerOpts{}.ram(32'000 * mib).disk(200'000 * mib, "ext4:l", wsLocal).slice(8.0));
        for (const char* id : {"small-2c", "short-fill", "long-side", "giga-8c"}) {
            f.addJob(id);
        }
        f.start({}, false);
        f.recordRun("small-2c", "local", 2.0, 10.0, 256 * mib, 128 * mib, 10 * mib);
        f.recordRun("short-fill", "local", 2.0, 3.0, 256 * mib, 128 * mib, 10 * mib);
        f.recordRun("long-side", "local", 2.0, 25.0, 256 * mib, 128 * mib, 10 * mib);
        f.recordRun("giga-8c", "local", 8.0, 20.0, 256 * mib, 128 * mib, 10 * mib);

        auto refreshSample = [&]() {
            double busy = 0.0;
            auto res = makeResources(8.0f, 8, 32'000 * mib, 32'000 * mib, 200'000 * mib, wsLocal.string(), "ext4:l");
            for (const auto& [rid, cores] : liveRunsCpu) {
                busy += cores;
                res.countedUsage[rid] = {cores, 128 * mib, 0, 10 * mib};
            }
            res.cpu = static_cast<float>(std::max(0.0, 8.0 - busy));
            f.setSample("local", res);
        };
        f.installSimulatedHooks(nullptr, [&](const Request& req, const Decision& dec, const TestCase&) {
            started.emplace_back(req.queueName, dec);
            liveRunsCpu[dec.run.id] = dec.run.estimate.cpu_avg;
        });

        std::vector<QueueItem> sideItems;
        for (int i = 0; i < 4; ++i) {
            QueueItem q{"small-2c", makeKey(2300 + i), false, false, {}};
            q.occurrenceId = "small-2c#" + std::to_string(i);
            sideItems.push_back(std::move(q));
        }
        f.service->submitPreparedForTest(
            f.makeReq("wt-side-stream", std::move(sideItems), "side", PriorityKey(std::vector<std::int64_t>{0, 0, -1})));
        f.service->stepForTest();
        REQUIRE_EQ(started.size(), std::size_t{4});
        refreshSample();

        f.service->submitPreparedForTest(
            f.makeReq("wt-main-giga", {QueueItem{"giga-8c", makeKey(2400), false, false, {}}}, "main",
                      PriorityKey(std::vector<std::int64_t>{0, 100, -1})));
        f.service->stepForTest();

        // At t0 (0 saved credit), giga-8c must wait with `queue_fairness` instead of blocking `side`.
        const auto snap0 = f.service->snapshotForTest();
        bool sawQueueFairness = false;
        for (const auto& a : snap0.active) {
            if (a.queueName == "main") {
                for (const auto& qi : a.queuedItems) {
                    if (qi.jobId == "giga-8c" && qi.waitCodes.count("local") &&
                        qi.waitCodes.at("local") == "queue_fairness") {
                        sawQueueFairness = true;
                    }
                }
            }
        }
        REQUIRE(sawQueueFairness);

        // 3. Advance only 2s (credit = 8 < requiredCredit = 32): finish one side job early and submit a new
        //    long-side (25s) job in `side` -> `side` must still be allowed to run it while `main` saves up.
        f.simNow += std::chrono::seconds(2);
        const std::string sideRun0 = started[0].second.run.id;
        liveRunsCpu.erase(sideRun0);
        f.completeOk(sideRun0, 2.0);
        refreshSample();

        f.service->submitPreparedForTest(
            f.makeReq("wt-side-2", {QueueItem{"long-side", makeKey(2401), false, false, {}}}, "side",
                      PriorityKey(std::vector<std::int64_t>{0, 0, -2})));
        f.service->stepForTest();
        REQUIRE_EQ(started.size(), std::size_t{5});
        REQUIRE_EQ(started.back().second.run.jobId, "long-side");
        const std::string longSideRunId = started.back().second.run.id;
        refreshSample();

        // 4. Advance 16s more (now = t0 + 18s; `side` ran 8 cores for 18s -> `main` saved 72 core-s credit,
        //    exceeding requiredCredit for the remaining 9s of long-side (0.5 * 9 * 2 = 9 core-s)).
        //    Finish the 3 original small-2c jobs so only long-side (ending at t0 + 27s) remains.
        f.simNow += std::chrono::seconds(16);
        for (int i = 1; i < 4; ++i) {
            const std::string rid = started[i].second.run.id;
            liveRunsCpu.erase(rid);
            f.completeOk(rid, 10.0);
        }
        refreshSample();

        // Submit both a long 25s side job (must be blocked by `main`'s drain reservation) and a short 3s
        // backfill job (ends at t0 + 21s < t0 + 27s -> must still backfill cleanly).
        f.service->submitPreparedForTest(
            f.makeReq("wt-side-3",
                      {QueueItem{"long-side", makeKey(2402), false, false, {}},
                       QueueItem{"short-fill", makeKey(2403), false, false, {}}},
                      "side", PriorityKey(std::vector<std::int64_t>{0, 0, -3})));
        f.service->stepForTest();

        REQUIRE_EQ(started.size(), std::size_t{6});
        REQUIRE_EQ(started.back().second.run.jobId, "short-fill");
        const std::string shortFillRunId = started.back().second.run.id;
        refreshSample();

        // 5. Complete short-fill and long-side at t0 + 27s -> `main`'s giga-8c must claim local immediately.
        f.simNow += std::chrono::seconds(9);
        for (const auto& rid : {shortFillRunId, longSideRunId}) {
            liveRunsCpu.erase(rid);
            f.completeOk(rid, 9.0);
        }
        refreshSample();
        f.service->stepForTest();
        REQUIRE_EQ(started.size(), std::size_t{7});
        REQUIRE_EQ(started.back().first, "main");
        REQUIRE_EQ(started.back().second.run.jobId, "giga-8c");
        const std::string gigaRunId = started.back().second.run.id;
        refreshSample();

        // 6. Complete giga-8c after 30s -> `main` was charged 8 * 30 = 240 core-s (exceeding `side`'s
        //    180 core-s accumulated while `main` saved credit). Submit a new `main` small-2c job;
        //    `side`'s waiting `long-side` must now start ahead of `main` to catch up on its fair share.
        f.simNow += std::chrono::seconds(30);
        liveRunsCpu.erase(gigaRunId);
        f.completeOk(gigaRunId, 30.0);
        refreshSample();

        f.service->submitPreparedForTest(
            f.makeReq("wt-main-next", {QueueItem{"small-2c", makeKey(2404), false, false, {}}}, "main",
                      PriorityKey(std::vector<std::int64_t>{0, 100, -1})));
        f.service->stepForTest();

        REQUIRE(started.size() >= std::size_t{8});
        REQUIRE_EQ(started[7].first, "side");
        REQUIRE_EQ(started[7].second.run.jobId, "long-side");
    }

    {
        std::vector<std::string> launchOrder;
        std::string activeRunId;
        SimulatedServiceFixture f(dir.path, "s3", Clock::time_point{std::chrono::seconds(12000)}, 8);
        f.addRunner("local", RunnerOpts{}.cpu(2.0f, 2).disk(100'000 * mib, "ext4:l", wsLocal).slice(2.0));
        f.addJob("j2");
        f.start({}, false);
        f.recordRun("j2", "local", 2.0, 5.0, 256 * mib, 128 * mib, 10 * mib);
        f.installSimulatedHooks(nullptr, [&](const Request& req, const Decision& dec, const TestCase&) {
            launchOrder.push_back(std::filesystem::path(req.worktree).filename().string());
            activeRunId = dec.run.id;
            auto busy = makeResources(0.0f, 2, 16'000 * mib, 16'000 * mib, 100'000 * mib, wsLocal.string(), "ext4:l");
            busy.countedUsage[dec.run.id] = {2.0, 128 * mib, 0, 10 * mib};
            f.setSample("local", busy);
        });

        const std::vector<std::pair<std::string, std::vector<std::int64_t>>> submissions{
            {"unrelated", {0, 0, -39}},
            {"grandchild", {0, 0, -19, -21, -22}},
            {"subcoord", {0, 0, -19, -21}},
            {"childA", {0, 0, -19, -20}},
            {"parent", {0, 0, -19}},
            {"priority", {0, 100, -50}},
        };
        std::uint64_t k = 2500;
        for (const auto& [name, prio] : submissions) {
            f.service->submitPreparedForTest(
                f.makeReq(name, {QueueItem{"j2", makeKey(k++), false, false, {}}}, "main", PriorityKey(prio)));
        }
        for (std::size_t step = 0; step < submissions.size(); ++step) {
            f.service->stepForTest();
            REQUIRE(!activeRunId.empty());
            f.simNow += std::chrono::seconds(5);
            const std::string finId = std::move(activeRunId);
            activeRunId.clear();
            f.completeOk(finId, 5.0);
            f.setSample("local",
                        makeResources(2.0f, 2, 16'000 * mib, 16'000 * mib, 100'000 * mib, wsLocal.string(), "ext4:l"));
        }
        const std::vector<std::string> expected{
            "priority", "parent", "childA", "subcoord", "grandchild", "unrelated"};
        REQUIRE_EQ(launchOrder.size(), expected.size());
        for (std::size_t i = 0; i < expected.size(); ++i) {
            REQUIRE_EQ(launchOrder[i], expected[i]);
        }
    }
}

void testAllocatorArenaCapPeriodicHeapTrimAndEndedRequestCleanup()
{
    // Part 1: Allocator arena cap respects explicit MALLOC_ARENA_MAX overrides and applies cleanly by default.
    REQUIRE(!configureServiceAllocator("8"));
#if defined(__GLIBC__) && defined(M_ARENA_MAX)
    REQUIRE(configureServiceAllocator(nullptr));
    REQUIRE(configureServiceAllocator(""));
#endif
    trimProcessHeap();

    TempDir dir("sds-heap-trim");
    const auto wsLocal = dir.path / "ws-local";
    std::filesystem::create_directories(wsLocal);

    {
        std::size_t trimCalls = 0;
        std::string activeRunId;
        SimulatedServiceFixture f(dir.path, "s1", Clock::time_point{std::chrono::seconds(1000)}, 4);
        f.addRunner("local", RunnerOpts{}.cpu(2.0f, 2).disk(100'000 * mib, "ext4:l", wsLocal).slice(2.0).sampleAt(std::chrono::hours(2)));
        f.addJob("j1");
        f.start({}, false);
        f.recordRun("j1", "local", 1.0, 5.0, 128 * mib, 64 * mib, 10 * mib);

        auto hooks = f.defaultHooks();
        hooks.trimHeap = [&] { ++trimCalls; };
        hooks.startRun = [&](const Request&, const Decision& dec, const TestCase&) { activeRunId = dec.run.id; };
        f.setHooks(std::move(hooks));

        f.service->stepForTest();
        f.simNow += std::chrono::hours(1);
        f.service->stepForTest();
        REQUIRE_EQ(trimCalls, std::size_t{0});

        // A heavy read-only RPC marks heap dirty; idle trim fires at kHeapTrimIdleDelay and not earlier.
        const auto statsReply = f.service->commandForTest({{"command", "job-stats"}});
        REQUIRE(statsReply.value("done", false));
        f.service->stepForTest();
        REQUIRE_EQ(trimCalls, std::size_t{0});
        f.simNow += Service::kHeapTrimIdleDelay - std::chrono::seconds(1);
        f.service->stepForTest();
        REQUIRE_EQ(trimCalls, std::size_t{0});
        f.simNow += std::chrono::seconds(1);
        f.service->stepForTest();
        REQUIRE_EQ(trimCalls, std::size_t{1});

        f.simNow += std::chrono::hours(1);
        f.service->stepForTest();
        REQUIRE_EQ(trimCalls, std::size_t{1});

        // Read-only status wakes still advance trim scheduling so polling cannot starve trimming.
        REQUIRE(f.service->commandForTest({{"command", "job-stats"}}).value("done", false));
        REQUIRE(f.service->commandForTest({{"command", "status"}}).value("done", false));
        REQUIRE_EQ(trimCalls, std::size_t{1});
        f.simNow += Service::kHeapTrimIdleDelay;
        REQUIRE(f.service->commandForTest({{"command", "status"}}).value("done", false));
        REQUIRE_EQ(trimCalls, std::size_t{2});

        // Submit a request with planJson and hostRequirementsJson; replyToSubmits delivers and frees planJson.
        auto req = f.makeReq("wt", {QueueItem{"j1", makeKey(9101), false, false, {}}});
        req->planJson = R"({"pending":["j1"]})";
        req->hostRequirementsJson = R"({
            "schema": 3,
            "profiles": [{
                "id": "simos",
                "backend": "dpkg",
                "releases": [{"id": "sim-linux", "matches": [{"id": "simos", "version_id": "1"}]}],
                "test_environment": [],
                "packages": {}
            }]
        })";
        const auto submitReply = f.service->submitPreparedForTest(req);
        REQUIRE(submitReply.value("done", false));
        REQUIRE(submitReply.contains("plan"));
        REQUIRE_EQ(submitReply.at("plan").at("pending").size(), std::size_t{1});
        REQUIRE(req->planJson.empty());

        // While active, idle delay does not fire; busy periodic trim fires at kHeapTrimBusyInterval.
        f.service->stepForTest();
        REQUIRE(!activeRunId.empty());
        REQUIRE_EQ(trimCalls, std::size_t{2});
        REQUIRE(f.service->commandForTest({{"command", "job-stats"}}).value("done", false));
        f.service->stepForTest();
        f.simNow += Service::kHeapTrimIdleDelay;
        f.service->stepForTest();
        REQUIRE_EQ(trimCalls, std::size_t{2});
        f.simNow += Service::kHeapTrimBusyInterval - Service::kHeapTrimIdleDelay - std::chrono::seconds(1);
        f.service->stepForTest();
        REQUIRE_EQ(trimCalls, std::size_t{2});
        f.simNow += std::chrono::seconds(1);
        f.service->stepForTest();
        REQUIRE_EQ(trimCalls, std::size_t{3});

        // Finish run with telemetry: collect() moves telemetry intact and endRequest() clears dead scheduling state.
        auto fin = makeRunResult(activeRunId, 0, 5.0);
        fin.checkTelemetry.executed = {"pkg::test_one", "pkg::test_two"};
        fin.checkTelemetry.durations["pkg::test_one"] = {0.25, 1};
        fin.checkTelemetry.durations["pkg::test_two"] = {0.50, 1};
        fin.vmRunsJson = {R"({"guest":"g1"})"};
        f.service->completeRunForTest(std::move(fin));
        f.simNow += std::chrono::seconds(5);
        f.service->stepForTest();

        REQUIRE(req->state == RequestState::Passed);
        REQUIRE(req->selected.empty());
        REQUIRE(req->selectedByKeyCache.byKey.empty());
        REQUIRE(req->completed.empty());
        REQUIRE(req->unsuccessful.empty());
        REQUIRE(req->extraBuilt.empty());
        REQUIRE(req->groupMachines.empty());
        REQUIRE(!req->hostRequirementsJson.has_value());
        REQUIRE(req->stoppedSiblingBaseJobs.empty());
        REQUIRE(req->lostRunsOnRunner.empty());
        REQUIRE_EQ(req->jobs.at("j1").checkTelemetry.executed.size(), std::size_t{2});
        REQUIRE_EQ(req->jobs.at("j1").checkTelemetry.durations.size(), std::size_t{2});
        REQUIRE_EQ(req->jobs.at("j1").vmRunsJson.size(), std::size_t{1});

        const auto endedStatus = f.service->commandForTest({{"command", "status"}, {"id", req->id}});
        REQUIRE(endedStatus.value("done", false));
        REQUIRE_EQ(endedStatus.at("state").get<std::string>(), "passed");
        REQUIRE_EQ(endedStatus.at("jobs").at(0).at("checks").at("executed").size(), std::size_t{2});

        f.simNow += Service::kHeapTrimIdleDelay - std::chrono::seconds(1);
        f.service->stepForTest();
        REQUIRE_EQ(trimCalls, std::size_t{3});
        f.simNow += std::chrono::seconds(1);
        f.service->stepForTest();
        REQUIRE_EQ(trimCalls, std::size_t{4});
    }

    {
        const auto loopThreadId = std::this_thread::get_id();
        std::promise<std::thread::id> enteredFirst;
        auto enteredFirstFuture = enteredFirst.get_future();
        std::promise<void> releaseFirst;
        auto releaseFirstFuture = releaseFirst.get_future().share();
        std::atomic<int> calls{0};

        SimulatedServiceFixture f(dir.path, "s2", Clock::time_point{std::chrono::seconds(5000)});
        f.addRunner("local", RunnerOpts{}.cpu(2.0f, 2).disk(100'000 * mib, "ext4:l", wsLocal).slice(2.0).sampleAt(std::chrono::hours(2)));
        f.start({}, false);

        ServiceHooks hooks;
        hooks.simulated = false;
        hooks.now = [&] { return f.simNow; };
        hooks.trimHeap = [&] {
            const int n = ++calls;
            if (n == 1) {
                enteredFirst.set_value(std::this_thread::get_id());
                releaseFirstFuture.wait();
            }
        };
        f.setHooks(std::move(hooks));

        REQUIRE(f.service->commandForTest({{"command", "job-stats"}}).value("done", false));
        f.service->stepForTest();
        f.simNow += Service::kHeapTrimIdleDelay;
        f.service->stepForTest();

        const auto workerId = enteredFirstFuture.get();
        REQUIRE(workerId != loopThreadId);

        // Concurrent heavy work while trim #1 is in flight must not double-schedule now,
        // and must trigger a follow-up trim once trim #1 finishes and the idle window elapses.
        REQUIRE(f.service->commandForTest({{"command", "job-stats"}}).value("done", false));
        f.simNow += Service::kHeapTrimIdleDelay;
        f.service->stepForTest();
        REQUIRE_EQ(calls.load(), 1);

        releaseFirst.set_value();
        f.service->waitForHeapTrimForTest();

        // Next step observes the dirty mark left during trim #1 and schedules trim #2 after the idle window.
        f.service->stepForTest();
        f.simNow += Service::kHeapTrimIdleDelay;
        f.service->stepForTest();
        f.service->waitForHeapTrimForTest();
        REQUIRE_EQ(calls.load(), 2);
    }
}

void testNamedCachePerDiskPartsLayoutAndStability()
{
    REQUIRE(persistentCachePartsFor({"/a/workspaces"}, "/a/workspaces", "").empty());

    const std::string fallback = "/home/user/SeedDesk/.git/seeddesk/sdscheduler/workspaces";
    const std::string baseA = "/media/user/disk-a/.seeddesk-mutator-worktrees/SeedDesk/.seeddesk-private/sdscheduler/workspaces";
    const std::string baseB = "/media/user/disk-b/.seeddesk-mutator-worktrees/SeedDesk/.seeddesk-private/sdscheduler/workspaces";
    const std::string customA = "/tmp/custom-disk-a";
    const std::string customB = "/tmp/custom-disk-b";

    REQUIRE_EQ(persistentCacheDiskBase(fallback), "/home/user/SeedDesk/.git/seeddesk/sdscheduler");
    REQUIRE_EQ(persistentCacheDiskBase(baseA + "/"),
               "/media/user/disk-a/.seeddesk-mutator-worktrees/SeedDesk/.seeddesk-private/sdscheduler");
    REQUIRE_EQ(persistentCacheDiskBase(customA), customA);
    REQUIRE_EQ(persistentCacheDiskBase(customB), customB);
    REQUIRE(persistentCachePartId(customA) != persistentCachePartId(customB));
    REQUIRE_EQ(persistentCachePartId(baseA).size(), std::size_t{16});

    const auto order1 = persistentCachePartsFor({fallback, baseA, baseB}, baseA, "fresh-install");
    const auto order2 = persistentCachePartsFor({baseB, fallback, baseA + "/"}, baseA, "fresh-install");
    REQUIRE_EQ(order1.size(), std::size_t{3});
    REQUIRE_EQ(order2.size(), std::size_t{3});
    for (std::size_t i = 0; i < order1.size(); ++i) {
        REQUIRE_EQ(order1[i].id, order2[i].id);
        REQUIRE_EQ(order1[i].hostDir, order2[i].hostDir);
        REQUIRE_EQ(order1[i].sandboxDir, order2[i].sandboxDir);
        REQUIRE_EQ(order1[i].chosen, order2[i].chosen);
    }

    std::size_t chosenCount = 0;
    for (const auto& part : order1) {
        REQUIRE_EQ(part.sandboxDir, "/mnt/sds/cache-parts/fresh-install/" + part.id);
        if (part.diskPath == baseA) {
            REQUIRE(part.chosen);
            REQUIRE_EQ(part.hostDir,
                       "/media/user/disk-a/.seeddesk-mutator-worktrees/SeedDesk/.seeddesk-private/sdscheduler/cache-parts/fresh-install");
            ++chosenCount;
        } else {
            REQUIRE(!part.chosen);
        }
        if (part.diskPath == fallback) {
            REQUIRE_EQ(part.hostDir, "/home/user/SeedDesk/.git/seeddesk/sdscheduler/cache-parts/fresh-install");
        }
    }
    REQUIRE_EQ(chosenCount, std::size_t{1});

    // Chosen disk is always included even if removed from the runner disk list (e.g. concurrent config reload).
    const auto remoteParts = persistentCachePartsFor({"/srv/fast/workspaces"}, "/srv/big/workspaces", "fresh-install");
    REQUIRE_EQ(remoteParts.size(), std::size_t{2});
    const auto bigIt = std::find_if(remoteParts.begin(), remoteParts.end(),
                                    [](const PersistentCachePart& p) { return p.diskPath == "/srv/big/workspaces"; });
    REQUIRE(bigIt != remoteParts.end());
    REQUIRE(bigIt->chosen);
    REQUIRE_EQ(bigIt->hostDir, "/srv/big/cache-parts/fresh-install");
}

void testWorkspaceMountsPerDiskNamedCachePartsAndSkipsUnmountedDisks()
{
    TempDir dir("ws-pcache-parts");
    const auto stateDir = dir.path / "state";
    const auto fallbackWs = stateDir / "workspaces";
    const auto storageA = dir.path / "storage-a" / ".seeddesk-private" / "sdscheduler";
    const auto storageAWs = storageA / "workspaces";
    const auto storageB = dir.path / "storage-b" / ".seeddesk-private" / "sdscheduler";
    const auto storageBWs = storageB / "workspaces";
    const auto unmountedMount = dir.path / "unmounted-drive";
    const auto unmountedWs = unmountedMount / ".seeddesk-mutator-worktrees" / "SeedDesk" / ".seeddesk-private" /
        "sdscheduler" / "workspaces";
    const auto vmCache = dir.path / "vm-cache";
    const auto vmOverlays = dir.path / "vm-overlays";
    const auto sharedCache = stateDir / "caches" / "fresh-install";
    const std::string uidStr = std::to_string(geteuid());

    std::filesystem::create_directories(fallbackWs);
    std::filesystem::create_directories(storageAWs);
    std::filesystem::create_directories(storageBWs);
    std::filesystem::create_directories(unmountedMount);

    const std::vector<std::string> disksOrder1{fallbackWs.string(), storageAWs.string(), storageBWs.string(),
                                               unmountedWs.string()};
    const std::vector<std::string> disksOrder2{storageBWs.string(), unmountedWs.string(), storageAWs.string(),
                                               fallbackWs.string()};

    const auto runPrepare = [&](const std::string& chosenWs, const std::vector<std::string>& disks) {
        const auto requested = persistentCachePartsFor(disks, chosenWs, "fresh-install");
        std::vector<std::string> cmd{
            "sh", "-c", workspacePrepareScript(), "sds-ws-prepare",
            chosenWs, "test-owner", uidStr, "1", vmCache.string(), vmOverlays.string(), "0",
            sharedCache.string(), "", "0", std::to_string(requested.size()),
        };
        for (const auto& part : requested) {
            cmd.push_back(part.id);
            cmd.push_back(part.diskPath);
            cmd.push_back(part.parentDir);
            cmd.push_back(part.hostDir);
            cmd.push_back(part.chosen ? "1" : "0");
        }
        return std::make_pair(requested, runLocal(cmd, "#!/bin/sh\n"));
    };

    const auto findEnv = [](const std::vector<std::string>& args, const std::string& name) -> std::optional<std::string> {
        for (std::size_t i = 0; i + 2 < args.size(); ++i) {
            if (args[i] == "--setenv" && args[i + 1] == name) {
                return args[i + 2];
            }
        }
        return std::nullopt;
    };
    const auto findBinds = [](const std::vector<std::string>& args, const std::string& prefix) {
        std::map<std::string, std::string> binds;
        for (std::size_t i = 0; i + 2 < args.size(); ++i) {
            if (args[i] == "--bind" && args[i + 2].rfind(prefix, 0) == 0) {
                binds.emplace(args[i + 2], args[i + 1]);
            }
        }
        return binds;
    };

    const std::string chosenId = persistentCachePartId(storageAWs.string());
    const std::string fallbackId = persistentCachePartId(fallbackWs.string());
    const std::string storageBId = persistentCachePartId(storageBWs.string());
    const std::string expectedChosenSandbox = "/mnt/sds/cache-parts/fresh-install/" + chosenId;

    std::map<std::string, std::string> bindsOrder1;
    {
        const auto [requested, out] = runPrepare(storageAWs.string(), disksOrder1);
        REQUIRE_EQ(out.status, 0);
        const auto prepared = parsePreparedCacheParts(out.text, requested);
        const auto mounts = persistentCacheMounts(sharedCache.string(), "fresh-install", requested, prepared, "local");

        REQUIRE_EQ(findEnv(mounts, "SDSCHEDULER_CACHE_DIR").value_or(""), "/mnt/sds/cache/fresh-install");
        REQUIRE_EQ(findEnv(mounts, "SDSCHEDULER_CACHE_PARTS_DIR").value_or(""), "/mnt/sds/cache-parts/fresh-install");
        REQUIRE_EQ(findEnv(mounts, "SDSCHEDULER_CACHE_DISK_DIR").value_or(""), expectedChosenSandbox);

        bindsOrder1 = findBinds(mounts, "/mnt/sds/cache-parts/fresh-install/");
        REQUIRE_EQ(bindsOrder1.size(), std::size_t{3});
        REQUIRE_EQ(bindsOrder1.at("/mnt/sds/cache-parts/fresh-install/" + fallbackId),
                   (stateDir / "cache-parts" / "fresh-install").string());
        REQUIRE_EQ(bindsOrder1.at("/mnt/sds/cache-parts/fresh-install/" + chosenId),
                   (storageA / "cache-parts" / "fresh-install").string());
        REQUIRE_EQ(bindsOrder1.at("/mnt/sds/cache-parts/fresh-install/" + storageBId),
                   (storageB / "cache-parts" / "fresh-install").string());

        // Unmounted mount point must stay completely empty (never create directories on it).
        REQUIRE(std::filesystem::is_empty(unmountedMount));

        // Created host directories (shared cache and per-disk parts) are private 0700.
        struct stat st{};
        REQUIRE_EQ(lstat(sharedCache.c_str(), &st), 0);
        REQUIRE(S_ISDIR(st.st_mode));
        REQUIRE_EQ(static_cast<int>(st.st_mode & 0777), 0700);
        for (const auto& [sandboxPath, hostPath] : bindsOrder1) {
            static_cast<void>(sandboxPath);
            REQUIRE_EQ(lstat(hostPath.c_str(), &st), 0);
            REQUIRE(S_ISDIR(st.st_mode));
            REQUIRE_EQ(static_cast<int>(st.st_mode & 0777), 0700);
        }
    }

    // Reordering Settings/disk list keeps identical stable sandbox mount paths.
    {
        const auto [requested, out] = runPrepare(storageAWs.string(), disksOrder2);
        REQUIRE_EQ(out.status, 0);
        const auto prepared = parsePreparedCacheParts(out.text, requested);
        const auto mounts = persistentCacheMounts(sharedCache.string(), "fresh-install", requested, prepared, "local");
        REQUIRE_EQ(findEnv(mounts, "SDSCHEDULER_CACHE_DISK_DIR").value_or(""), expectedChosenSandbox);
        REQUIRE(findBinds(mounts, "/mnt/sds/cache-parts/fresh-install/") == bindsOrder1);
    }

    {
        const auto requested = persistentCachePartsFor(disksOrder1, storageAWs.string(), "fresh-install");
        REQUIRE_THROWS(persistentCacheMounts(sharedCache.string(), "fresh-install", requested, {}, "local"),
                       std::runtime_error);
    }

    // Symlink at a per-disk cache part refuses workspace preparation cleanly and cleans up data/.
    const auto decoyDir = dir.path / "decoy";
    std::filesystem::create_directories(decoyDir);
    const auto partBDir = storageB / "cache-parts" / "fresh-install";
    std::filesystem::remove_all(partBDir);
    std::filesystem::create_directory_symlink(decoyDir, partBDir);
    {
        const auto [requested, out] = runPrepare(storageAWs.string(), disksOrder1);
        static_cast<void>(requested);
        REQUIRE(out.status != 0);
        REQUIRE(out.errors.find("not a real directory of this account") != std::string::npos);
    }
}

// A program that records each start in `marker` and passes its input through, so it serves as an fsmonitor hook and
// as a clean filter alike. A test that names it in a repository's configuration proves Git never started it.
std::filesystem::path writeMarkerProgram(const std::filesystem::path& folder, const std::filesystem::path& marker)
{
    const auto program = folder / "marker-program";
    writeFile(program, "#!/bin/sh\necho started >> '" + marker.string() + "'\ncat\n");
    REQUIRE_EQ(chmod(program.c_str(), 0755), 0);
    return program;
}

void nameMarkerProgram(const std::filesystem::path& repo, const std::filesystem::path& program)
{
    runCheckedGit(repo, {"config", "core.fsmonitor", program.string()});
    runCheckedGit(repo, {"config", "filter.marker.clean", program.string()});
    writeFile(repo / ".gitattributes", "* filter=marker\n");
}

// Gives `tree`, a repository a test made, a nested repository at a committed gitlink `nested`, whose `.gitmodules`
// entry asks for its dirty state (`ignore = none`) and whose own configuration names `program`. The nested
// repository is left with an uncommitted change, so any Git that looked inside it would start the program.
void plantNestedMarkerRepository(const std::filesystem::path& tree, const std::filesystem::path& program)
{
    const auto nested = tree / "nested";
    initGitRepo(nested);
    writeFile(nested / "inner.txt", "inner\n");
    commitAll(nested, "nested");
    writeFile(tree / ".gitmodules", "[submodule \"nested\"]\n\tpath = nested\n\turl = ./nested\n\tignore = none\n");
    runCheckedGit(tree, {"add", ".gitmodules", "nested"});
    runCheckedGit(tree, {"commit", "-q", "-m", "nested"});
    nameMarkerProgram(nested, program);
    writeFile(nested / "inner.txt", "inner, changed and longer\n");
}

void testPlannedTreeOpensOnlyTrustedRepositories()
{
    TempDir dir("planned-tree");
    const auto trusted = dir.path / "trusted";
    initGitRepo(trusted);
    writeFile(trusted / "a.txt", "a\n");
    commitAll(trusted);

    const auto own = PlannedTree::open(trusted.string());
    REQUIRE_EQ(own.commonDir, std::filesystem::canonical(trusted / ".git").string());
    REQUIRE_EQ(own.gitDir, own.commonDir);
    const auto linked = dir.path / "linked";
    runCheckedGit(trusted, {"worktree", "add", "-q", "--detach", linked.string()});
    const auto opened = PlannedTree::open(linked.string());
    REQUIRE_EQ(opened.commonDir, own.commonDir);
    REQUIRE_EQ(opened.gitDir, own.commonDir + "/worktrees/linked");
    REQUIRE_EQ(opened.worktree, std::filesystem::canonical(linked).string());

    const auto stranger = dir.path / "stranger";
    std::filesystem::create_directories(stranger);
    runCheckedGit(stranger, {"init", "-q"});
    const auto refusal = "SDScheduler plans only SeedDesk's own repository, its worktrees, and the app repositories' "
                         "clones and their worktrees; " + stranger.string() + " is none of these.";
    REQUIRE_EQ(runtimeErrorOf([&] { PlannedTree::open(stranger.string()); }), refusal);
    REQUIRE_EQ(runtimeErrorOf([&] { planPendingJobs("", stranger.string(), {}, {}, SelectionOptions{}); }), refusal);
    REQUIRE_EQ(runtimeErrorOf([&] { PlannedTree::open(dir.path.string()); }),
               "SDScheduler plans only SeedDesk's own repository, its worktrees, and the app repositories' clones "
               "and their worktrees; " + dir.path.string() + " is none of these.");

    // A `.git` naming another worktree's private directory is refused: that directory points back elsewhere.
    const auto other = dir.path / "other";
    runCheckedGit(trusted, {"worktree", "add", "-q", "--detach", other.string()});
    const auto posing = dir.path / "posing";
    std::filesystem::create_directories(posing);
    writeFile(posing / ".git", "gitdir: " + own.commonDir + "/worktrees/other\n");
    REQUIRE(!PlannedTree::tryOpen(posing.string()));
    // So is a `.git` naming a directory outside a repository's `worktrees`.
    writeFile(posing / ".git", "gitdir: " + own.commonDir + "\n");
    REQUIRE(!PlannedTree::tryOpen(posing.string()));

    // Per-worktree configuration in the repository refuses its linked worktrees, not the repository itself.
    runCheckedGit(trusted, {"config", "extensions.worktreeConfig", "true"});
    REQUIRE_EQ(runtimeErrorOf([&] { PlannedTree::open(linked.string()); }),
               "Git's per-worktree configuration (`extensions.worktreeConfig`) is switched on in " + own.commonDir +
                   ". SeedDesk does not run Git on a chat's worktree with it, because a chat's agent can write that "
                   "file.");
    REQUIRE_EQ(PlannedTree::open(trusted.string()).commonDir, own.commonDir);
    runCheckedGit(trusted, {"config", "--unset", "extensions.worktreeConfig"});
    REQUIRE_EQ(PlannedTree::open(linked.string()).gitDir, opened.gitDir);
}

void testRepositoryConfigWorktreeConfigIsReadAsGitReadsIt()
{
    REQUIRE(repositoryConfigEnablesWorktreeConfig("[extensions]\n\tworktreeConfig = true\n"));
    REQUIRE(repositoryConfigEnablesWorktreeConfig("[Extensions]\n\tWORKTREECONFIG\n"));
    REQUIRE(repositoryConfigEnablesWorktreeConfig("[extensions] worktreeconfig = yes ; on\n"));
    REQUIRE(repositoryConfigEnablesWorktreeConfig("[extensions]\nworktreeConfig = 1\n"));
    REQUIRE(!repositoryConfigEnablesWorktreeConfig("[extensions]\nworktreeConfig = false\n"));
    REQUIRE(!repositoryConfigEnablesWorktreeConfig("[extensions]\nworktreeConfig = true\nworktreeConfig = off\n"));
    REQUIRE(!repositoryConfigEnablesWorktreeConfig("[extensions \"x\"]\nworktreeConfig = true\n"));
    REQUIRE(!repositoryConfigEnablesWorktreeConfig("[core]\nworktreeConfig = true\n"));
    REQUIRE(!repositoryConfigEnablesWorktreeConfig("# [extensions]\n[core]\n\tbare = false\n"));
}

void testSnapshotShapedAssetIsRefusedNamingTheFix()
{
    PlanFixture fixture;
    const auto& repo = fixture.repo;
    writeSimpleJobDefs(repo, {{{"id", "tests-a"}, {"kind", "tests"}, {"command", "true"}}});
    writeFile(repo / "tjm.json", R"({"a.txt": {"jobs": ["tests-a"]}, ".gitignore": {"jobs": []}})");
    writeFile(repo / "a.txt", "a\n");
    writeFile(repo / ".gitignore", "target/\n");
    const auto base = fixture.commit("base");
    const auto marker = fixture.dir.path / "marker";
    const auto program = writeMarkerProgram(fixture.dir.path, marker);

    // A repository made below the worktree's snapshot folder, as an older gate's scripts make one.
    const auto snapshot = repo / "target" / "app-repository-snapshots" / "demo" / base;
    std::filesystem::create_directories(snapshot);
    runCheckedGit(snapshot, {"init", "-q"});
    runCheckedGit(snapshot, {"config", "user.email", "test@example.com"});
    runCheckedGit(snapshot, {"config", "user.name", "Test"});
    writeFile(snapshot / "demo.txt", "demo\n");
    runCheckedGit(snapshot, {"add", "demo.txt"});
    runCheckedGit(snapshot, {"commit", "-q", "-m", "demo"});
    nameMarkerProgram(snapshot, program);
    writeFile(snapshot / "demo.txt", "demo, changed\n");

    const std::vector<AssetRepository> assets{{"demo", snapshot.string(), std::nullopt}};
    const auto said = runtimeErrorOf([&] { planPendingJobs(base, repo.string(), assets, {}, SelectionOptions{}); });
    REQUIRE_EQ(said, "SDScheduler plans only SeedDesk's own repository, its worktrees, and the app repositories' "
                     "clones and their worktrees; " + snapshot.string() + " is none of these. This gate's scripts are "
                     "older than SDScheduler: merge canon into the chat and run the gate again.");
    SelectionOptions dirty;
    dirty.dirty = true;
    REQUIRE_EQ(runtimeErrorOf([&] { makeRequest(1, repo.string(), base, assets, {}, dirty); }), said);
    REQUIRE(!std::filesystem::exists(marker));
}

void testPinnedRustTargetsAreVerifiedAndKeyed()
{
    PlanFixture fixture("rust-targets");
    const auto& repo = fixture.repo;
    const auto installed = fixture.dir.path / "installed-targets";
    const auto rustup = fixture.dir.path / "rustup";
    writeFile(rustup, "#!/bin/sh\n"
                      "case \"$*\" in\n"
                      "'run 1.99.0 rustc -vV')\n"
                      "    echo 'rustc 1.99.0 (000000000 2026-01-01)'\n"
                      "    echo 'commit-hash: 0123456789abcdef0123456789abcdef01234567' ;;\n"
                      "'target list --installed --toolchain 1.99.0') cat " + shellQuote(installed.string()) + " ;;\n"
                      "*) exit 1 ;;\n"
                      "esac\n");
    REQUIRE_EQ(chmod(rustup.c_str(), 0755), 0);
    writeSimpleJobDefs(repo, {{{"id", "tests-a"}, {"kind", "tests"}, {"command", "true"}}});
    writeFile(repo / "tjm.json", R"({"a.txt": {"jobs": ["tests-a"]}, "rust-toolchain.toml": {"jobs": []}})");
    writeFile(repo / "a.txt", "a\n");
    const auto pin = [&](const std::string& targets) {
        writeFile(repo / "rust-toolchain.toml",
                  "# targets = [\"a-comment\"]\n[toolchain]\nchannel = \"1.99.0\"\n" + targets);
        return fixture.commit("pin " + targets);
    };
    SelectionOptions options;
    options.rustupForTests = rustup.string();
    SelectionOptions keyed = options;
    keyed.ignoreProofs = true;
    keyed.keyJobs = {"tests-a"};
    const auto key = [&](const std::string& base) {
        return planPendingJobs(base, repo.string(), {}, {}, keyed).namedKeys.at("tests-a");
    };

    // Without pinned targets nothing asks for the installed ones: no list exists here to answer with.
    const auto base = pin("");
    const auto released = key(base);
    REQUIRE(!released.empty());
    pin("targets = []\n");
    REQUIRE_EQ(key(base), released);

    // A pinned target this account lacks stops the plan with its repair.
    writeFile(installed, "x86_64-unknown-linux-gnu\n");
    pin("targets = [\"wasm32-unknown-unknown\"]\n");
    const auto said = runtimeErrorOf([&] { key(base); });
    REQUIRE(said.find("Rust 1.99.0 is missing wasm32-unknown-unknown") == 0);
    REQUIRE(said.find("scripts/cargo.sh install-toolchain") != std::string::npos);

    // Installed, it makes another compiler identity, and the plan says which.
    writeFile(installed, "wasm32-unknown-unknown\naarch64-unknown-linux-gnu\nx86_64-unknown-linux-gnu\n");
    const auto targeted = key(base);
    REQUIRE(targeted != released);
    const auto plan = planPendingJobs(base, repo.string(), {}, {}, options);
    REQUIRE_EQ(plan.headToolchain, "1.99.0 with wasm32-unknown-unknown");
    REQUIRE_EQ(plan.baseToolchain, "1.99.0");
    REQUIRE((plannedIds(plan) == std::vector<std::string>{"tests-a"}));

    // Every list the Python reader accepts reads the same, in any order.
    pin("targets = [\"wasm32-unknown-unknown\", \"aarch64-unknown-linux-gnu\"]\n");
    const auto both = key(base);
    REQUIRE(both != targeted);
    const auto spanning = pin("targets = [ # two of them\n  'aarch64-unknown-linux-gnu',\n"
                              "  \"wasm32-unknown-unknown\", # last\n]\n");
    REQUIRE_EQ(key(base), both);

    // A list scripts/rust_toolchain.py refuses is refused, never read in part.
    const std::string longest(64, 'a');
    writeFile(installed, longest + "\n");
    pin("targets = [\"" + longest + "\"]\n");
    REQUIRE(!key(base).empty());
    for (const std::string& refused : {
             std::string("targets = \"wasm32-unknown-unknown\"\n"),
             std::string("targets = [\"wasm32-unknown-unknown\"\n"),
             std::string("targets = []\ntargets = [\"wasm32-unknown-unknown\"]\n"),
             std::string("targets = [\n]\ntargets = []\n"),
             std::string("targets = [\"wasm32-unknown-unknown\", 'wasm32-unknown-unknown']\n"),
             std::string("targets = [\"all\"]\n"),
             std::string("targets = [\"-wasm32\"]\n"),
             std::string("targets = [\"_wasm32\"]\n"),
             std::string("targets = [\"" + longest + "a\"]\n"),
         }) {
        pin(refused);
        if (runtimeErrorOf([&] { key(base); }).find("a list of quoted Rust target names") == std::string::npos) {
            throw TestFailure("this list was not refused: " + refused);
        }
    }

    // Only the tree being tested needs its targets installed: a base that pinned more is simply another compiler.
    writeFile(installed, "x86_64-unknown-linux-gnu\n");
    pin("");
    REQUIRE_EQ(key(spanning), released);
    REQUIRE((plannedIds(planPendingJobs(spanning, repo.string(), {}, {}, options)) ==
             std::vector<std::string>{"tests-a"}));
}

void testPinnedAssetCommitPlansThatCommitNotItsCheckout()
{
    PlanFixture fixture;
    const auto& repo = fixture.repo;
    writeSimpleJobDefs(repo, {{{"id", "tests-x"}, {"kind", "tests"}, {"command", "true"}},
                              {{"id", "tests-y"}, {"kind", "tests"}, {"command", "true"}}});
    writeFile(repo / "a.txt", "a\n");
    writeFile(repo / "tjm.json", R"({"a.txt": {"jobs": []}})");
    const auto base = fixture.commit("base");

    const auto clone = fixture.dir.path / "clone";
    initGitRepo(clone);
    writeFile(clone / "tjm.json", R"({"x.txt": {"jobs": ["tests-x"]}, "y.txt": {"jobs": ["tests-y"]}})");
    writeFile(clone / "x.txt", "x1\n");
    writeFile(clone / "y.txt", "y1\n");
    const auto cloneBase = commitAll(clone, "base");
    writeFile(clone / "x.txt", "x2\n");
    const auto pinned = commitAll(clone, "pinned");
    writeFile(clone / "y.txt", "y2\n");
    commitAll(clone, "later");
    writeFile(clone / "x.txt", "uncommitted\n");

    const std::vector<AssetRepository> assets{{"things", clone.string(), cloneBase, pinned}};
    auto plan = planPendingJobs(base, repo.string(), assets, {}, SelectionOptions{});
    REQUIRE((plannedIds(plan) == std::vector<std::string>{"tests-x"}));
    REQUIRE(plan.unkeyed.empty());
    REQUIRE(plan.dirtyRepositories.empty());
    // The commit's key is the key of that commit checked out.
    SelectionOptions keyed;
    keyed.ignoreProofs = true;
    keyed.keyJobs = {"tests-x"};
    const auto pinnedKey = planPendingJobs(base, repo.string(), assets, {}, keyed).namedKeys.at("tests-x");

    // Even a dirty request reads the commit, never the clone's working tree, and carries no overlay of it.
    SelectionOptions dirty;
    dirty.dirty = true;
    const auto request = makeRequest(1, repo.string(), base, assets, {}, dirty);
    REQUIRE_EQ(request.dirtyOverlays->count("things"), std::size_t{0});
    const auto asset = std::find_if(request.checkouts.begin(), request.checkouts.end(),
                                    [](const ExecutionCheckout& checkout) { return checkout.name == "things"; });
    REQUIRE(asset != request.checkouts.end());
    REQUIRE_EQ(asset->head, pinned);
    REQUIRE(asset->pinnedCommit);
    REQUIRE(!asset->dirty);

    // Its job workspace holds that commit's files: the preparation clones from the clone's common Git directory.
    const auto parent = fixture.dir.path / "ws";
    std::filesystem::create_directories(parent);
    const auto uid = std::to_string(getuid());
    const auto prepared = runLocal({"sh", "-c", workspacePrepareScript(), "sds-ws-prepare", parent.string(),
                                    "test-owner", uid, "1", (fixture.dir.path / "vm-cache").string(),
                                    (fixture.dir.path / "vm-overlays").string(), "0", "", "", "2",
                                    PlannedTree::open(repo.string()).commonDir, "source", base, "",
                                    PlannedTree::open(clone.string()).commonDir, "assets/things", pinned, "things"},
                                   "#!/bin/sh\n");
    if (prepared.status != 0) {
        throw TestFailure("the workspace preparation failed: " + prepared.said());
    }
    std::filesystem::path data;
    for (const auto& entry : std::filesystem::directory_iterator(parent)) {
        data = entry.path() / "data";
    }
    REQUIRE_EQ(readFile(data / "assets" / "things" / "x.txt"), "x2\n");
    REQUIRE_EQ(readFile(data / "assets" / "things" / "y.txt"), "y1\n");

    runCheckedGit(clone, {"checkout", "-q", "--", "x.txt"});
    runCheckedGit(clone, {"checkout", "-q", pinned});
    const std::vector<AssetRepository> checkedOut{{"things", clone.string(), cloneBase}};
    REQUIRE_EQ(planPendingJobs(base, repo.string(), checkedOut, {}, keyed).namedKeys.at("tests-x"), pinnedKey);
}

void testPinnedAssetCommitTheCloneLacksIsRefused()
{
    PlanFixture fixture;
    const auto& repo = fixture.repo;
    writeSimpleJobDefs(repo, {{{"id", "tests-x"}, {"kind", "tests"}, {"command", "true"}}});
    writeFile(repo / "tjm.json", R"({"a.txt": {"jobs": []}})");
    writeFile(repo / "a.txt", "a\n");
    const auto base = fixture.commit("base");
    const auto clone = fixture.dir.path / "clone";
    initGitRepo(clone);
    writeFile(clone / "x.txt", "x\n");
    commitAll(clone);
    const std::string missing(40, 'e');
    const std::vector<AssetRepository> assets{{"things", clone.string(), std::nullopt, missing}};
    const auto refusal = "Asset repository things: commit " + missing + " is not in " + clone.string() + ".";
    REQUIRE_EQ(runtimeErrorOf([&] { planPendingJobs(base, repo.string(), assets, {}, SelectionOptions{}); }),
               refusal);
    const std::vector<AssetRepository> foreign{{"things", clone.string(), std::nullopt, base}};
    REQUIRE_EQ(runtimeErrorOf([&] { planPendingJobs(base, repo.string(), foreign, {}, SelectionOptions{}); }),
               "Asset repository things: commit " + base + " is not in " + clone.string() + ".");
    AdHocRunOptions run;
    run.workdir = repo.string();
    run.command = "true";
    run.assetRepositories = assets;
    REQUIRE_EQ(runtimeErrorOf([&] { makeAdHocRequest(1, run); }), refusal);
    // A `commit` that is no full object name is refused where a message is read.
    REQUIRE_EQ(runtimeErrorOf([&] {
                   parseAssetsField(nlohmann::json{
                       {"assets", {{{"name", "things"}, {"checkout", clone.string()}, {"commit", "HEAD"}}}}});
               }),
               "Asset repository things: commit HEAD is not a full object name");
    const auto parsed = parseAssetsField(
        nlohmann::json{{"assets", {{{"name", "things"}, {"checkout", clone.string()}, {"commit", missing}}}}});
    REQUIRE_EQ(parsed.size(), std::size_t{1});
    REQUIRE(parsed.front().commit == std::optional<std::string>(missing));
}

void testAdHocRunInsideAnUntrustedRepositoryRunsItsFolderAsPlainFiles()
{
    TempDir dir("adhoc-untrusted");
    const auto repo = dir.path / "repo";
    initGitRepo(repo);
    writeFile(repo / "f.txt", "f\n");
    const auto head = commitAll(repo);
    const auto marker = dir.path / "marker";
    const auto program = writeMarkerProgram(dir.path, marker);

    std::filesystem::create_directories(repo / "sub" / "deeper");
    AdHocRunOptions options;
    options.workdir = (repo / "sub" / "deeper").string();
    options.command = "true";
    auto request = makeAdHocRequest(1, options);
    REQUIRE_EQ(request.worktree, std::filesystem::weakly_canonical(repo).string());
    REQUIRE_EQ(request.base, head);
    REQUIRE_EQ(request.testCases.at("adhoc").subdir, std::string("sub/deeper"));

    // From inside a repository made in it, whose configuration names the marker: its folder, as plain files.
    const auto inner = repo / "sub" / "made";
    std::filesystem::create_directories(inner);
    runCheckedGit(inner, {"init", "-q"});
    runCheckedGit(inner, {"config", "user.email", "test@example.com"});
    runCheckedGit(inner, {"config", "user.name", "Test"});
    writeFile(inner / "g.txt", "g\n");
    runCheckedGit(inner, {"add", "g.txt"});
    runCheckedGit(inner, {"commit", "-q", "-m", "inner"});
    nameMarkerProgram(inner, program);
    writeFile(inner / "g.txt", "g, changed\n");
    std::filesystem::create_directories(inner / "deeper");
    options.workdir = (inner / "deeper").string();
    request = makeAdHocRequest(2, options);
    REQUIRE_EQ(request.base, std::string("adhoc"));
    REQUIRE_EQ(request.worktree, std::filesystem::weakly_canonical(inner / "deeper").string());
    REQUIRE(request.checkouts.empty());
    REQUIRE(!adHocRunTree(options.workdir));
    REQUIRE(!std::filesystem::exists(marker));
}

void testPlannedTreeWithANestedRepositoryStartsNoProgramOfIt()
{
    PlanFixture fixture;
    const auto& repo = fixture.repo;
    writeSimpleJobDefs(repo, {{{"id", "tests-a"}, {"kind", "tests"}, {"command", "true"}}});
    writeFile(repo / "tjm.json", R"({"a.txt": {"jobs": ["tests-a"]}, ".gitmodules": {"jobs": []}})");
    writeFile(repo / "a.txt", "a\n");
    const auto base = fixture.commit("base");
    const auto marker = fixture.dir.path / "marker";
    const auto program = writeMarkerProgram(fixture.dir.path, marker);
    plantNestedMarkerRepository(repo, program);
    const auto head = gitHead(repo);

    // Planning: the nested repository's own uncommitted change leaves the tree clean, and Git never looks inside it.
    static_cast<void>(planPendingJobs(base, repo.string(), {}, {}, SelectionOptions{}));
    SelectionOptions dirty;
    dirty.dirty = true;
    const auto request = makeRequest(1, repo.string(), base, {}, {}, dirty);
    REQUIRE_EQ(request.dirtyOverlays->count(""), std::size_t{1});
    REQUIRE(!std::filesystem::exists(marker));

    const auto parent = fixture.dir.path / "ws";
    std::filesystem::create_directories(parent);
    const auto common = PlannedTree::open(repo.string()).commonDir;
    const auto prepared = runLocal({"sh", "-c", workspacePrepareScript(), "sds-ws-prepare", parent.string(),
                                    "test-owner", std::to_string(getuid()), "1",
                                    (fixture.dir.path / "vm-cache").string(),
                                    (fixture.dir.path / "vm-overlays").string(), "0", "", "", "1", common, "source",
                                    head, ""},
                                   "#!/bin/sh\n");
    if (prepared.status != 0) {
        throw TestFailure("the workspace preparation failed: " + prepared.said());
    }
    REQUIRE(!std::filesystem::exists(marker));

    // The push to a runner: a stand-in ssh runs the runner's side here, into a bare repository.
    const auto binDir = fixture.dir.path / "ssh-bin";
    const auto ctlDir = fixture.dir.path / "ssh-ctl";
    std::filesystem::create_directories(ctlDir);
    writeFile(binDir / "ssh",
              "#!/bin/sh\n"
              "for argument in \"$@\"; do\n"
              "    case $argument in -f|-O) exit 0 ;; esac\n"
              "    command=$argument\n"
              "done\n"
              "exec env -u GIT_DIR -u GIT_COMMON_DIR -u GIT_WORK_TREE /bin/sh -c \"$command\"\n");
    REQUIRE_EQ(chmod((binDir / "ssh").c_str(), 0755), 0);
    const char* oldPath = std::getenv("PATH");
    const ScopedEnv path("PATH", binDir.string() + ":" + (oldPath ? oldPath : "/usr/bin:/bin"));
    SshConnections::instance().setControlDirectory(ctlDir);
    RunnerSettings runner;
    runner.address = "stand-in-runner";
    runner.repositories = (fixture.dir.path / "runner" / "repositories").string();
    const std::vector<ExecutionCheckout> checkouts{{repo.string(), head, {}, base}};
    const auto sources = Service::pushCommitsForTest(7, checkouts, runner, "test-owner");
    SshConnections::instance().closeAll();
    REQUIRE_EQ(sources.size(), std::size_t{1});
    const auto pushed = runLocal({"git", "--git-dir=" + sources.front(), "rev-parse", "--verify",
                                  remoteGitRef("test-owner", 7, "seeddesk")});
    REQUIRE_EQ(pushed.status, 0);
    REQUIRE_EQ(withoutNewline(pushed.text), head);
    REQUIRE(!std::filesystem::exists(marker));

    // The fixture would start the program for a Git that looked inside the nested repository.
    static_cast<void>(runLocal({"git", "-C", repo.string(), "status", "--ignore-submodules=none"}));
    REQUIRE(std::filesystem::exists(marker));
}

namespace {

bool noReaderOnPipe(const std::filesystem::path& pipePath)
{
    const int fd = ::open(pipePath.c_str(), O_WRONLY | O_NONBLOCK | O_CLOEXEC);
    if (fd >= 0) {
        ::close(fd);
        return false;
    }
    return errno == ENXIO;
}

struct ScopedExecutionInterruptedGuard
{
    bool previous = false;

    explicit ScopedExecutionInterruptedGuard(bool value) noexcept
        : previous(executionInterrupted.exchange(value, std::memory_order_relaxed))
    {}

    ~ScopedExecutionInterruptedGuard() { executionInterrupted.store(previous, std::memory_order_relaxed); }

    ScopedExecutionInterruptedGuard(const ScopedExecutionInterruptedGuard&) = delete;
    ScopedExecutionInterruptedGuard& operator=(const ScopedExecutionInterruptedGuard&) = delete;
};

struct ScopedNofileLimit
{
    rlimit previous{};
    bool active = false;

    explicit ScopedNofileLimit(rlim_t headroom)
    {
        REQUIRE_EQ(::getrlimit(RLIMIT_NOFILE, &previous), 0);
        rlim_t maxOpen = 2;
        std::error_code ec;
        for (const auto& entry : std::filesystem::directory_iterator("/proc/self/fd", ec)) {
            try {
                const auto fd = static_cast<rlim_t>(std::stoull(entry.path().filename().string()));
                maxOpen = std::max(maxOpen, fd);
            } catch (...) {
            }
        }
        rlimit lowered = previous;
        const rlim_t target = maxOpen + headroom;
        if (target < lowered.rlim_cur) {
            lowered.rlim_cur = target;
            REQUIRE_EQ(::setrlimit(RLIMIT_NOFILE, &lowered), 0);
            active = true;
        }
    }

    ~ScopedNofileLimit()
    {
        if (active) {
            ::setrlimit(RLIMIT_NOFILE, &previous);
        }
    }

    ScopedNofileLimit(const ScopedNofileLimit&) = delete;
    ScopedNofileLimit& operator=(const ScopedNofileLimit&) = delete;
};

}

void testRunLocalTimeLimitAndLargeOutput()
{
    TempDir dir("run-local-limit");
    const auto pipePath = dir.path / "wait.fifo";
    REQUIRE_EQ(::mkfifo(pipePath.c_str(), 0600), 0);

    // 1. A command waiting on a named pipe ends at the limit and leaves no reader behind.
    {
        const auto out = runLocal({"/bin/cat", pipePath.string()}, {}, -1, nullptr, std::chrono::milliseconds(200));
        REQUIRE(out.endedBy == CommandEndedBy::TimeLimit);
        REQUIRE(noReaderOnPipe(pipePath));
    }

    // 2. A background child started by the command is in the same process group and ends with it.
    {
        const auto out = runLocal({"/bin/sh", "-c", "cat \"$1\" & cat \"$1\"", "sh", pipePath.string()}, {}, -1,
                                  nullptr, std::chrono::milliseconds(200));
        REQUIRE(out.endedBy == CommandEndedBy::TimeLimit);
        REQUIRE(noReaderOnPipe(pipePath));
    }

    {
        const std::vector<std::string> cmd{
            "/usr/bin/python3", "-c",
            "import sys; sys.stdout.buffer.write(b'O' * 1048576); "
            "sys.stderr.buffer.write(b'E' * 1048576); sys.exit(3)"};
        const std::string expectedOut(1024 * 1024, 'O');
        const std::string expectedErr(1024 * 1024, 'E');

        const auto unlimited = runLocal(cmd);
        REQUIRE(unlimited.endedBy == CommandEndedBy::Itself);
        REQUIRE_EQ(unlimited.status, 3);
        REQUIRE_EQ(unlimited.text, expectedOut);
        REQUIRE_EQ(unlimited.errors, expectedErr);

        const auto limited = runLocal(cmd, {}, -1, nullptr, std::chrono::seconds(30));
        REQUIRE(limited.endedBy == CommandEndedBy::Itself);
        REQUIRE_EQ(limited.status, 3);
        REQUIRE_EQ(limited.text, expectedOut);
        REQUIRE_EQ(limited.errors, expectedErr);
    }
}

void testGitTimeLimitAndStopOnNamedPipes()
{
    PlanFixture fixture("git-pipe-limit");
    const auto& repo = fixture.repo;
    writeSimpleJobDefs(repo, {{{"id", "tests-a"}, {"kind", "tests"}, {"command", "true"}}});
    writeFile(repo / "tjm.json", R"({"a.txt": {"jobs": ["tests-a"]}, "sub/file.txt": {"jobs": ["tests-a"]}})");
    writeFile(repo / "a.txt", "a\n");
    writeFile(repo / "sub" / "file.txt", "v1\n");
    const auto base = fixture.commit("base");

    // Create all linked worktrees before placing any named pipe under .git/worktrees/: `git worktree add` reads
    // every existing linked worktree's HEAD to check whether a branch is already checked out.
    const auto wtGitignore = fixture.dir.path / "wt-gitignore";
    const auto wtHead = fixture.dir.path / "wt-head";
    const auto wtIndex = fixture.dir.path / "wt-index";
    runCheckedGit(repo, {"worktree", "add", "-q", "-b", "wt-gitignore", wtGitignore.string()});
    runCheckedGit(repo, {"worktree", "add", "-q", "-b", "wt-head", wtHead.string()});
    runCheckedGit(repo, {"worktree", "add", "-q", "-b", "wt-index", wtIndex.string()});

    {
        const auto& wt = wtGitignore;
        const auto pipePath = wt / "sub" / ".gitignore";
        REQUIRE_EQ(::mkfifo(pipePath.c_str(), 0600), 0);

        {
            const ScopedTreeGitLimitForTest shortLimit(std::chrono::milliseconds(200));

            const auto cleanErr = runtimeErrorOf([&] {
                static_cast<void>(planPendingJobs(base, wt.string(), {}, {}, SelectionOptions{}));
            });
            REQUIRE(cleanErr.find("within 90 seconds") != std::string::npos);
            REQUIRE(cleanErr.find(std::filesystem::weakly_canonical(wt).string()) != std::string::npos);
            REQUIRE(noReaderOnPipe(pipePath));

            SelectionOptions dirtyOpts;
            dirtyOpts.dirty = true;
            const auto dirtyErr = runtimeErrorOf([&] {
                static_cast<void>(makeRequest(1, wt.string(), base, {}, {}, dirtyOpts));
            });
            REQUIRE(dirtyErr.find("within 90 seconds") != std::string::npos);
            REQUIRE(dirtyErr.find(std::filesystem::weakly_canonical(wt).string()) != std::string::npos);
            REQUIRE(noReaderOnPipe(pipePath));
        }

        // Ordinary 90 s limit with executionInterrupted set ends on the stop message.
        {
            const ScopedExecutionInterruptedGuard stopGuard(true);
            const auto stopErr = runtimeErrorOf([&] {
                static_cast<void>(planPendingJobs(base, wt.string(), {}, {}, SelectionOptions{}));
            });
            REQUIRE_EQ(stopErr, std::string("SDScheduler is stopping. Ask again once it runs."));
            REQUIRE(noReaderOnPipe(pipePath));
        }
    }

    {
        const auto& wt = wtHead;
        const auto privateGitDir = std::filesystem::path(PlannedTree::open(wt.string()).gitDir);
        const auto headPipe = privateGitDir / "HEAD";
        std::filesystem::remove(headPipe);
        REQUIRE_EQ(::mkfifo(headPipe.c_str(), 0600), 0);

        const ScopedTreeGitLimitForTest shortLimit(std::chrono::milliseconds(200));
        AdHocRunOptions runOpts;
        runOpts.workdir = wt.string();
        runOpts.command = "true";
        const auto err = runtimeErrorOf([&] { static_cast<void>(makeAdHocRequest(2, runOpts)); });
        REQUIRE(err.find("within 90 seconds") != std::string::npos);
        REQUIRE(noReaderOnPipe(headPipe));
    }

    {
        const auto& wt = wtIndex;
        const auto privateGitDir = std::filesystem::path(PlannedTree::open(wt.string()).gitDir);
        const auto indexPipe = privateGitDir / "index";
        std::filesystem::remove(indexPipe);
        REQUIRE_EQ(::mkfifo(indexPipe.c_str(), 0600), 0);

        const ScopedTreeGitLimitForTest shortLimit(std::chrono::milliseconds(200));
        const auto err = runtimeErrorOf([&] {
            static_cast<void>(planPendingJobs(base, wt.string(), {}, {}, SelectionOptions{}));
        });
        REQUIRE(err.find("within 90 seconds") != std::string::npos);
        REQUIRE(err.find(std::filesystem::weakly_canonical(wt).string()) != std::string::npos);
        REQUIRE(noReaderOnPipe(indexPipe));
    }
}

void testNonWaitingCheckoutReadsOnNamedPipes()
{
    // 1. Named pipe at config/host-requirements.json of a plain (non-Git) ad-hoc run tree is treated as absent.
    {
        TempDir dir("adhoc-pipe-req");
        const auto reqDir = dir.path / "config";
        std::filesystem::create_directories(reqDir);
        const auto reqPipe = reqDir / "host-requirements.json";
        REQUIRE_EQ(::mkfifo(reqPipe.c_str(), 0600), 0);

        AdHocRunOptions opts;
        opts.workdir = dir.path.string();
        opts.command = "true";
        const auto req = makeAdHocRequest(1, opts);
        REQUIRE(!req.hostRequirementsJson.has_value());
    }

    // 2. Dirty overlay file replaced after lstat (by a named pipe or symlink) throws without waiting.
    {
        PlanFixture fixture("dirty-overlay-swap");
        const auto& repo = fixture.repo;
        writeSimpleJobDefs(repo, {{{"id", "tests-a"}, {"kind", "tests"}, {"command", "true"}}});
        writeFile(repo / "tjm.json", R"({"a.txt": {"jobs": ["tests-a"]}})");
        writeFile(repo / "a.txt", "v1\n");
        const auto base = fixture.commit("base");

        const auto target = std::filesystem::weakly_canonical(repo) / "a.txt";
        writeFile(target, "v2\n");

        SelectionOptions dirtyOpts;
        dirtyOpts.dirty = true;

        {
            const ScopedDirtyOverlayReadHookForTest hook([&](const std::filesystem::path& path) {
                if (path == target) {
                    std::filesystem::remove(path);
                    REQUIRE_EQ(::mkfifo(path.c_str(), 0600), 0);
                }
            });
            const auto err = runtimeErrorOf([&] {
                static_cast<void>(makeRequest(1, repo.string(), base, {}, {}, dirtyOpts));
            });
            REQUIRE_EQ(err, target.string() + " changed while SDScheduler read it; ask again.");
        }

        std::filesystem::remove(target);
        writeFile(target, "v3\n");
        const auto outside = fixture.dir.path / "outside.txt";
        writeFile(outside, "secret\n");
        {
            const ScopedDirtyOverlayReadHookForTest hook([&](const std::filesystem::path& path) {
                if (path == target) {
                    std::filesystem::remove(path);
                    std::filesystem::create_symlink(outside, path);
                }
            });
            const auto err = runtimeErrorOf([&] {
                static_cast<void>(makeRequest(2, repo.string(), base, {}, {}, dirtyOpts));
            });
            REQUIRE_EQ(err, target.string() + " changed while SDScheduler read it; ask again.");
        }
    }
}

void testWorkspacePrepareScriptLimitAndRootExtraction()
{
    {
        const WorkspacePrepareScript script("prep-pipe-limit");
        const auto root = script.dir.path / "root";
        const auto rootHead = WorkspacePrepareScript::commit(root, [] {});
        const auto alternatesPipe = root / ".git" / "objects" / "info" / "alternates";
        std::filesystem::create_directories(alternatesPipe.parent_path());
        REQUIRE_EQ(::mkfifo(alternatesPipe.c_str(), 0600), 0);

        const auto out = script.prepare("pipe", root, rootHead, {}, std::chrono::milliseconds(200));
        REQUIRE(out.endedBy == CommandEndedBy::TimeLimit);
        REQUIRE(noReaderOnPipe(alternatesPipe));
    }

    {
        REQUIRE_EQ(workspacePrepareRootFromOutput(
                       "ROOT\t/tmp/ws/sds-execution-abc\nHOST_TARGET\t/tmp/ws/sds-execution-abc/data/target\n")
                       .value_or(""),
                   std::string("/tmp/ws/sds-execution-abc"));
        REQUIRE_EQ(workspacePrepareRootFromOutput("NOISE\tx\nROOT\t/var/tmp/ws-1\r\n").value_or(""),
                   std::string("/var/tmp/ws-1"));
        REQUIRE(!workspacePrepareRootFromOutput("HOST_TARGET\t/tmp/ws/target\nOBJECTS\t/repo/objects\n").has_value());
        REQUIRE(!workspacePrepareRootFromOutput("ROOT\t\n").has_value());
        REQUIRE(!workspacePrepareRootFromOutput("").has_value());
    }
}

void testServiceRunCallsEndingHookOnDrain()
{
    SimulatedServiceFixture f("service-ending-hook", Clock::now());
    f.start({}, false);
    std::atomic<int> endingCalls{0};
    std::thread loop([&] {
        f.service->run([&] { endingCalls.fetch_add(1, std::memory_order_relaxed); });
    });
    const auto reply = f.service->answer({{"command", "drain"}}, nullptr);
    REQUIRE(!reply.contains("error"));
    loop.join();
    REQUIRE_EQ(endingCalls.load(std::memory_order_relaxed), 1);
}

void testLiveEventsAndRunFinalReportIgnorePipesAndLinks()
{
    TempDir dir("live-events-final-report");

    // 1. updateLiveEventsTelemetry on a named pipe returns an empty snapshot without waiting.
    {
        const auto pipeEvents = dir.path / "events.jsonl";
        REQUIRE_EQ(::mkfifo(pipeEvents.c_str(), 0600), 0);
        RunLiveTelemetry live;
        const auto snap = updateLiveEventsTelemetry(live, pipeEvents);
        REQUIRE(snap.kinds.empty());
        REQUIRE(snap.unfinished.empty());
        REQUIRE_EQ(snap.failedChecks, std::size_t{0});
    }

    const auto finalUsage = dir.path / "final-usage.txt";
    const auto jobDir = dir.path / "job";
    std::filesystem::create_directories(jobDir);
    const auto runReport = [&](const std::filesystem::path& control) {
        const auto out = runLocal({"/bin/sh", "-c", std::string(runFinalReportScriptSource()), control.string(),
                                   finalUsage.string(), jobDir.string()});
        REQUIRE_EQ(out.status, 0);
        return parseFinalUsageReport(out.text);
    };

    {
        const auto control = dir.path / "control-normal";
        std::filesystem::create_directories(control);
        const auto wrapped = runLocal({"/usr/bin/env", "LC_ALL=C.UTF-8", "/usr/bin/bash", "-c",
                                       std::string(jobCommandScriptSource()), "sds-job", "exit 3", control.string()});
        REQUIRE_EQ(wrapped.status, 3);
        const auto parsed = runReport(control);
        REQUIRE(parsed.started);
        REQUIRE(parsed.commandStatus == std::optional<int>(3));
    }
    {
        const auto control = dir.path / "control-pipe";
        std::filesystem::create_directories(control);
        writeFile(control / "started", "1\n");
        REQUIRE_EQ(::mkfifo((control / "exit-status").c_str(), 0600), 0);
        const auto parsed = runReport(control);
        REQUIRE(parsed.started);
        REQUIRE(!parsed.commandStatus.has_value());
    }
    {
        const auto control = dir.path / "control-dev-zero";
        std::filesystem::create_directories(control);
        writeFile(control / "started", "1\n");
        std::filesystem::create_symlink("/dev/zero", control / "exit-status");
        const auto parsed = runReport(control);
        REQUIRE(parsed.started);
        REQUIRE(!parsed.commandStatus.has_value());
    }
}

void testAcceptorRecoversAfterDescriptorExhaustion()
{
    ScopedSilenceStreams silence;
    SimulatedServiceFixture f("acceptor-recover", Clock::now());
    f.start({}, false);

    const SocketAddress address(f.config.socketPath);
    const FileDescriptor listening(::socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0));
    REQUIRE(listening.get() >= 0);
    REQUIRE_EQ(::bind(listening.get(), address.get(), address.size()), 0);
    REQUIRE_EQ(::listen(listening.get(), 16), 0);

    const FileDescriptor client1(::socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0));
    const FileDescriptor client2(::socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0));
    REQUIRE(client1.get() >= 0 && client2.get() >= 0);

    std::mutex refusalMutex;
    std::condition_variable refusalCv;
    int refusals = 0;
    int lastErrno = 0;

    Connections connections;
    std::optional<Acceptor> acceptor;
    acceptor.emplace(listening.get(), *f.service, connections, false, [&](int err) {
        {
            const std::lock_guard lock(refusalMutex);
            ++refusals;
            lastErrno = err;
        }
        refusalCv.notify_all();
    });

    {
        const ScopedNofileLimit nofileGuard(32);
        std::deque<FileDescriptor> fillers;
        while (true) {
            const int fd = ::open("/dev/null", O_RDONLY | O_CLOEXEC);
            if (fd < 0) {
                REQUIRE_EQ(errno, EMFILE);
                break;
            }
            fillers.emplace_back(fd);
        }

        REQUIRE_EQ(::connect(client1.get(), address.get(), address.size()), 0);
        {
            std::unique_lock lock(refusalMutex);
            refusalCv.wait(lock, [&] { return refusals > 0; });
            REQUIRE_EQ(lastErrno, EMFILE);
        }

        REQUIRE_EQ(::connect(client2.get(), address.get(), address.size()), 0);
        fillers.clear();

        const std::string broken = "{broken\n";
        std::size_t sent = 0;
        while (sent < broken.size()) {
            const ssize_t n = ::send(client2.get(), broken.data() + sent, broken.size() - sent, MSG_NOSIGNAL);
            if (n < 0 && errno == EINTR) {
                continue;
            }
            REQUIRE(n > 0);
            sent += static_cast<std::size_t>(n);
        }
        std::string buffer;
        const auto line = receiveLine(client2.get(), buffer);
        REQUIRE(line.has_value());
        const auto reply = nlohmann::json::parse(*line);
        REQUIRE(reply.contains("error"));

        acceptor.reset();
        connections.closeAll();
    }
}

void testAcceptorStopsWhileDescriptorTableIsFull()
{
    ScopedSilenceStreams silence;
    SimulatedServiceFixture f("acceptor-stop-full", Clock::now());
    f.start({}, false);

    const SocketAddress address(f.config.socketPath);
    const FileDescriptor listening(::socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0));
    REQUIRE(listening.get() >= 0);
    REQUIRE_EQ(::bind(listening.get(), address.get(), address.size()), 0);
    REQUIRE_EQ(::listen(listening.get(), 16), 0);

    const FileDescriptor client1(::socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0));
    REQUIRE(client1.get() >= 0);

    std::mutex refusalMutex;
    std::condition_variable refusalCv;
    int refusals = 0;
    int lastErrno = 0;

    Connections connections;
    std::optional<Acceptor> acceptor;
    acceptor.emplace(listening.get(), *f.service, connections, false, [&](int err) {
        {
            const std::lock_guard lock(refusalMutex);
            ++refusals;
            lastErrno = err;
        }
        refusalCv.notify_all();
    });

    {
        const ScopedNofileLimit nofileGuard(32);
        std::deque<FileDescriptor> fillers;
        while (true) {
            const int fd = ::open("/dev/null", O_RDONLY | O_CLOEXEC);
            if (fd < 0) {
                REQUIRE_EQ(errno, EMFILE);
                break;
            }
            fillers.emplace_back(fd);
        }

        REQUIRE_EQ(::connect(client1.get(), address.get(), address.size()), 0);
        {
            std::unique_lock lock(refusalMutex);
            refusalCv.wait(lock, [&] { return refusals > 0; });
            REQUIRE_EQ(lastErrno, EMFILE);
        }

        // Leave fillers and client1 open while stopping the acceptor and closing connections.
        acceptor.reset();
        connections.closeAll();
        fillers.clear();
    }
}

void testOomCeilingProcessAndBuildStepReporting()
{
    const std::string kernelLog =
        "[100.1] oom-kill:constraint=CONSTRAINT_MEMCG,task_memcg=/user.slice/sdsjobs.slice/sds-run-42.service/main,task=rustc,pid=1234,uid=1000\n"
        "[100.2] Memory cgroup out of memory: Killed process 1234 (rustc) total-vm:18000000kB\n"
        "[100.3] oom-kill:constraint=CONSTRAINT_MEMCG,task_memcg=/user.slice/sdsjobs.slice/sds-run-420.service/main,task=ld.lld,pid=9999,uid=1000\n"
        "[100.4] Memory cgroup out of memory: Killed process 9999 (ld.lld) total-vm:9000000kB\n"
        "[100.5] oom-kill:constraint=CONSTRAINT_MEMCG,task_memcg=/user.slice/sdsjobs.slice/sds-run-42.service/sub,task=cc1plus,pid=5678,uid=1000\n"
        "[100.6] Memory cgroup out of memory: Killed process 5678 (cc1plus) total-vm:4000000kB\n";

    // Sibling unit sds-run-420.service must never match sds-run-42.service.
    const auto victims = parseOomKilledProcesses(kernelLog, "sds-run-42.service");
    REQUIRE_EQ(victims.size(), std::size_t{2});
    REQUIRE_EQ(victims[0], "rustc (pid 1234)");
    REQUIRE_EQ(victims[1], "cc1plus (pid 5678)");

    // Unit without `.service` suffix still matches `.service` cgroup segment.
    const auto victimsBare = parseOomKilledProcesses(kernelLog, "sds-run-42");
    REQUIRE_EQ(victimsBare.size(), std::size_t{2});
    REQUIRE_EQ(victimsBare[0], "rustc (pid 1234)");

    // Missing task= on matching oom-kill line falls back to the following Killed process line.
    const auto fallbackKilled = parseOomKilledProcesses(
        "[200.1] oom-kill:constraint=CONSTRAINT_MEMCG,oom_memcg=/sdsjobs.slice/sds-run-42.service\n"
        "[200.2] Memory cgroup out of memory: Killed process 4242 (rustc) total-vm:16000000kB\n",
        "sds-run-42.service");
    REQUIRE_EQ(fallbackKilled.size(), std::size_t{1});
    REQUIRE_EQ(fallbackKilled[0], "rustc (pid 4242)");
    REQUIRE(parseOomKilledProcesses(kernelLog, "").empty());

    // Progress events prefer active descriptive spans over finished spans and generic Cargo hash spans.
    const std::string eventsJsonl =
        R"({"event":"start","key":"done-1","kind":"build","name":"app build: seedterm"})" "\n"
        R"({"event":"finish","key":"done-1","outcome":"passed"})" "\n"
        R"({"event":"start","key":"outer","kind":"build","name":"fault build: build-rust-desktop-all-features"})" "\n"
        R"({"event":"start","key":"inner","kind":"build","name":"Cargo build deadbeef01234567"})" "\n";
    REQUIRE_EQ(inferActiveBuildStep(eventsJsonl, "   Compiling smithay v0.7.0\n"),
               "fault build: build-rust-desktop-all-features");

    const std::string nestedEvents =
        R"({"event":"start","key":"outer","kind":"build","name":"fault build: build-rust-root-all-features"})" "\n"
        R"({"event":"start","key":"inner","kind":"build","name":"root release build"})" "\n";
    REQUIRE_EQ(inferActiveBuildStep(nestedEvents, ""),
               "fault build: build-rust-root-all-features / root release build");

    REQUIRE_EQ(inferActiveBuildStep("", "Building the fault executables of build-rust-root-all-features.\n   Compiling smithay v0.7.0\n"),
               "fault build: build-rust-root-all-features");
    REQUIRE_EQ(inferActiveBuildStep("", "[production] Starting seeddesk-desktop release build.\n   Compiling winit v0.30.0\n"),
               "seeddesk-desktop release build");
    REQUIRE_EQ(inferActiveBuildStep("", "   Compiling smithay v0.7.0\n"),
               "compiling smithay");

    // Formatting preserves the legacy wording when no process or step is known and enriches it otherwise.
    constexpr std::int64_t sixteenGiB = std::int64_t{16} << 30;
    REQUIRE_EQ(formatMemoryCeilingError("test-vm-full", sixteenGiB, {}, ""),
               "test-vm-full reached its memory ceiling of 16.0 GiB, and the kernel ended one of its processes");
    REQUIRE_EQ(formatMemoryCeilingError("test-vm-full", sixteenGiB, {"rustc (pid 1234)"},
                                        "fault build: build-rust-desktop-all-features"),
               "test-vm-full reached its memory ceiling of 16.0 GiB, and the kernel ended rustc (pid 1234) "
               "during \"fault build: build-rust-desktop-all-features\"");
    const auto truncated = formatMemoryCeilingError(
        "test-vm-full", sixteenGiB,
        {"p0 (pid 0)", "p1 (pid 1)", "p2 (pid 2)", "p3 (pid 3)", "p4 (pid 4)", "p5 (pid 5)"},
        "");
    REQUIRE(truncated.find("p0 (pid 0), p1 (pid 1), p2 (pid 2), p3 (pid 3), and 2 more") != std::string::npos);
}

namespace {

std::filesystem::path pickDiskBackedTempParent()
{
    const auto isDiskBacked = [](const std::filesystem::path& candidate) {
        std::error_code ec;
        if (candidate.empty() || !std::filesystem::is_directory(candidate, ec) || ec) {
            return false;
        }
        struct statfs info{};
        if (::statfs(candidate.c_str(), &info) != 0) {
            return false;
        }
        return !isDisallowedDiagnosticScratchFilesystem(static_cast<std::uint64_t>(info.f_type));
    };
    for (const char* envName : {"SDSCHEDULER_WORK_DIR", "SEEDDESK_JOB_OUTPUT_DIRECTORY"}) {
        if (const char* value = std::getenv(envName); value != nullptr && value[0] != '\0') {
            const std::filesystem::path p(value);
            if (isDiskBacked(p)) {
                return p;
            }
        }
    }
    const auto tmp = std::filesystem::temp_directory_path();
    if (isDiskBacked(tmp)) {
        return tmp;
    }
    const auto cwd = std::filesystem::current_path();
    if (isDiskBacked(cwd)) {
        return cwd;
    }
    throw TestFailure("No disk-backed directory available for diagnostic inputs test");
}

struct DiskTempDir
{
    std::filesystem::path path;

    explicit DiskTempDir(std::string_view label)
    {
        static std::atomic<std::uint64_t> counter{0};
        const auto id = counter.fetch_add(1, std::memory_order_relaxed);
        path = pickDiskBackedTempParent() /
            ("sds-disk-" + std::string(label) + "-" + std::to_string(getpid()) + "-" + std::to_string(id));
        std::filesystem::remove_all(path);
        std::filesystem::create_directories(path);
    }

    ~DiskTempDir()
    {
        std::error_code ec;
        for (const auto& entry : std::filesystem::recursive_directory_iterator(
                 path, std::filesystem::directory_options::skip_permission_denied, ec)) {
            if (!entry.is_symlink(ec) && entry.is_directory(ec)) {
                ::chmod(entry.path().c_str(), 0700);
            }
        }
        ::chmod(path.c_str(), 0700);
        std::filesystem::remove_all(path, ec);
    }

    DiskTempDir(const DiskTempDir&) = delete;
    DiskTempDir& operator=(const DiskTempDir&) = delete;
};

std::string encodeBase64ForTest(std::string_view bytes)
{
    constexpr char alphabet[] = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    std::string out;
    out.reserve(4 * ((bytes.size() + 2) / 3));
    std::size_t i = 0;
    while (i + 3 <= bytes.size()) {
        const unsigned int n = (static_cast<unsigned char>(bytes[i]) << 16) |
            (static_cast<unsigned char>(bytes[i + 1]) << 8) | static_cast<unsigned char>(bytes[i + 2]);
        out.push_back(alphabet[(n >> 18) & 63]);
        out.push_back(alphabet[(n >> 12) & 63]);
        out.push_back(alphabet[(n >> 6) & 63]);
        out.push_back(alphabet[n & 63]);
        i += 3;
    }
    const std::size_t rem = bytes.size() - i;
    if (rem == 1) {
        const unsigned int n = static_cast<unsigned char>(bytes[i]) << 16;
        out.push_back(alphabet[(n >> 18) & 63]);
        out.push_back(alphabet[(n >> 12) & 63]);
        out.push_back('=');
        out.push_back('=');
    } else if (rem == 2) {
        const unsigned int n = (static_cast<unsigned char>(bytes[i]) << 16) |
            (static_cast<unsigned char>(bytes[i + 1]) << 8);
        out.push_back(alphabet[(n >> 18) & 63]);
        out.push_back(alphabet[(n >> 12) & 63]);
        out.push_back(alphabet[(n >> 6) & 63]);
        out.push_back('=');
    }
    return out;
}

nlohmann::json makeDiagnosticInputFileJson(const std::string& name, const std::string& source,
                                           const std::string& payload)
{
    return nlohmann::json{
        {"name", name},
        {"source", source},
        {"size_bytes", payload.size()},
        {"sha256", sha256Hex(payload)},
        {"data_base64", encodeBase64ForTest(payload)},
    };
}

} // namespace

void testDiagnosticInputsPackageValidationAndReservedEnv()
{
    // 1. Canonical single-file example from docs/agents/reference/TESTING.md ("tiny").
    const nlohmann::json tinyPkg{
        {"schema", 1},
        {"files", nlohmann::json::array({makeDiagnosticInputFileJson("fixture.txt", "external/fixture.txt", "tiny")})},
    };
    const auto parsed = parseDiagnosticInputPackage(tinyPkg);
    REQUIRE_EQ(parsed.schema, 1);
    REQUIRE_EQ(parsed.files.size(), std::size_t{1});
    REQUIRE_EQ(parsed.files[0].name, "fixture.txt");
    REQUIRE_EQ(parsed.files[0].source, "external/fixture.txt");
    REQUIRE_EQ(parsed.files[0].sizeBytes, std::uint64_t{4});
    REQUIRE_EQ(parsed.files[0].sha256, "8950abfda7b727630760dd35bcf5c3daa7631aff223a90f7728c0d2521dde10c");
    REQUIRE_EQ(parsed.files[0].data, "tiny");
    const std::string expectedCanonical =
        R"({"files":[{"name":"fixture.txt","sha256":"8950abfda7b727630760dd35bcf5c3daa7631aff223a90f7728c0d2521dde10c","size_bytes":4,"source":"external/fixture.txt"}],"schema":1})";
    REQUIRE_EQ(parsed.manifestJson, expectedCanonical);
    REQUIRE_EQ(parsed.manifestSha256, sha256Hex(expectedCanonical));

    // 2. Empty file + binary file with NUL and high bytes round-trip cleanly.
    std::string binPayload;
    binPayload.push_back('\0');
    binPayload.push_back('\x01');
    binPayload.push_back('\xff');
    binPayload.push_back('Z');
    const nlohmann::json multiPkg{
        {"schema", 1},
        {"files", nlohmann::json::array({
                      makeDiagnosticInputFileJson("empty.txt", "external/empty.txt", ""),
                      makeDiagnosticInputFileJson("binary.bin", "external/sub/binary.bin", binPayload),
                  })},
    };
    const auto multiParsed = parseDiagnosticInputPackage(multiPkg);
    REQUIRE_EQ(multiParsed.files.size(), std::size_t{2});
    REQUIRE_EQ(multiParsed.files[0].data, "");
    REQUIRE_EQ(multiParsed.files[1].data, binPayload);

    // 3. Reject malformed/tampered/oversized inputs.
    const auto expectRejected = [](const nlohmann::json& bad, const std::string& label) {
        bool threw = false;
        try {
            static_cast<void>(parseDiagnosticInputPackage(bad));
        } catch (const std::exception&) {
            threw = true;
        }
        if (!threw) {
            throw TestFailure("Expected parseDiagnosticInputPackage to reject: " + label);
        }
    };
    expectRejected(nlohmann::json::array(), "non-object");
    expectRejected({{"schema", 2}, {"files", tinyPkg["files"]}}, "schema 2");
    expectRejected({{"schema", true}, {"files", tinyPkg["files"]}}, "bool schema");
    expectRejected({{"schema", 1}, {"files", nlohmann::json::array()}}, "empty files");
    expectRejected({{"schema", 1}, {"files", tinyPkg["files"]}, {"extra", 1}}, "unknown top-level key");
    {
        auto doc = tinyPkg;
        doc["files"][0]["extra"] = "bad";
        expectRejected(doc, "unknown file key");
    }
    {
        auto doc = tinyPkg;
        doc["files"][0]["name"] = "manifest.json";
        expectRejected(doc, "reserved manifest.json name");
    }
    {
        auto doc = tinyPkg;
        doc["files"][0]["name"] = "../escape";
        expectRejected(doc, "traversal filename");
    }
    {
        auto doc = tinyPkg;
        doc["files"][0]["name"] = ".hidden";
        expectRejected(doc, "leading dot filename");
    }
    {
        auto doc = tinyPkg;
        doc["files"].push_back(doc["files"][0]);
        expectRejected(doc, "duplicate filename");
    }
    {
        auto doc = tinyPkg;
        doc["files"][0]["source"] = "/etc/passwd";
        expectRejected(doc, "absolute source");
    }
    {
        auto doc = tinyPkg;
        doc["files"][0]["source"] = "a/../b";
        expectRejected(doc, "traversal source");
    }
    {
        auto doc = tinyPkg;
        doc["files"][0]["source"] = "a//b";
        expectRejected(doc, "double slash source");
    }
    {
        auto doc = tinyPkg;
        doc["files"][0]["sha256"] = std::string(64, '0');
        expectRejected(doc, "wrong sha256");
    }
    {
        auto doc = tinyPkg;
        doc["files"][0]["sha256"] = "8950ABFDA7B727630760DD35BCF5C3DAA7631AFF223A90F7728C0D2521DDE10C";
        expectRejected(doc, "uppercase sha256");
    }
    {
        auto doc = tinyPkg;
        doc["files"][0]["size_bytes"] = 3;
        expectRejected(doc, "size mismatch");
    }
    {
        auto doc = tinyPkg;
        doc["files"][0]["size_bytes"] = -1;
        expectRejected(doc, "negative size");
    }
    {
        // "dGlueR==" has non-zero canonical base64 padding bits for 4-byte "tiny" ("dGlueQ==").
        auto doc = tinyPkg;
        doc["files"][0]["data_base64"] = "dGlueR==";
        expectRejected(doc, "non-zero base64 padding bits");
    }
    {
        // 17 files exceeds the 16-file limit.
        nlohmann::json seventeen = nlohmann::json::array();
        for (int i = 0; i < 17; ++i) {
            seventeen.push_back(makeDiagnosticInputFileJson("f" + std::to_string(i), "ext/f" + std::to_string(i), "x"));
        }
        expectRejected({{"schema", 1}, {"files", std::move(seventeen)}}, "17 files");
    }
    {
        // Aggregate > 8,000,000 bytes across 2 files.
        const std::string half(4'000'001, 'a');
        expectRejected({{"schema", 1},
                        {"files", nlohmann::json::array({
                                      makeDiagnosticInputFileJson("a.bin", "ext/a.bin", half),
                                      makeDiagnosticInputFileJson("b.bin", "ext/b.bin", half),
                                  })}},
                       "aggregate over 8,000,000 bytes");
    }

    // 4. Reserved env names and disallowed scratch filesystems.
    REQUIRE(!validExtraEnvName(diagnosticInputsEnvName));
    REQUIRE(!validExtraEnvName(diagnosticScratchEnvName));
    REQUIRE(isDisallowedDiagnosticScratchFilesystem(0x01021994u)); // tmpfs
    REQUIRE(isDisallowedDiagnosticScratchFilesystem(0x858458f6u)); // ramfs
    REQUIRE(isDisallowedDiagnosticScratchFilesystem(0x65735546u)); // FUSE
    REQUIRE(!isDisallowedDiagnosticScratchFilesystem(0xef53u));    // ext4
}

void testDiagnosticInputsServiceIpcAndExportRoute()
{
    SimulatedServiceFixture f("diag-inputs-ipc", Clock::now());
    const auto wsDir = f.addRunner("local", RunnerOpts{}.cpu(8.0f, 8, 80.0f)
                                                .disk(50'000 * mib, "ext4:1", f.root / "ws")
                                                .slice(8.0)
                                                .sampleAt(std::chrono::hours(1), std::chrono::milliseconds(10)));
    f.start({}, false);

    std::mutex captureMutex;
    std::vector<std::shared_ptr<const DiagnosticInputPackage>> seenInputs;
    std::vector<std::vector<std::string>> seenExports;

    ServiceHooks hooks;
    hooks.simulated = true;
    hooks.prepareWorkspace = [wsDir](const Request&, const std::string& runner, const LocalExecutionDisk&) {
        return Workspace::makeSimulatedForTest(runner, wsDir);
    };
    hooks.startRun = [&](const Request& req, const Decision& dec, const TestCase& tc) {
        {
            const std::lock_guard lock(captureMutex);
            seenInputs.push_back(tc.diagnosticInputs);
            seenExports.push_back(req.exportResults);
        }
        if (!req.exportResults.empty()) {
            writeFile(wsDir / "data" / "artifacts" / "out" / "result.txt", "exported-with-inputs\n");
        }
        f.service->completeRunForTest({dec.run.id, 0, true, 0.1, "", {}, {}, false});
        f.wakeup->changed.notify_one();
    };
    f.setHooks(std::move(hooks));

    const auto& sockPath = f.config.socketPath;
    const SocketAddress address(sockPath);
    const FileDescriptor listening(socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0));
    REQUIRE(listening.get() >= 0);
    REQUIRE_EQ(bind(listening.get(), address.get(), address.size()), 0);
    REQUIRE_EQ(listen(listening.get(), 16), 0);

    Connections connections;
    std::thread loop([&] { f.service->run(); });
    {
        Acceptor acceptor(listening.get(), *f.service, connections);
        auto rpc = [&](const nlohmann::json& payload) -> nlohmann::json {
            const FileDescriptor fd(socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0));
            REQUIRE(fd.get() >= 0);
            REQUIRE_EQ(connect(fd.get(), address.get(), address.size()), 0);
            REQUIRE(sendLine(fd.get(), payload));
            std::string buf;
            const auto line = receiveLine(fd.get(), buf);
            REQUIRE(line.has_value());
            return nlohmann::json::parse(*line);
        };

        // 1. Service advertises diagnostic_inputs_v1.
        const auto overall = rpc({{"command", "status"}});
        const auto& features = overall.at("features");
        REQUIRE(std::find(features.begin(), features.end(), "diagnostic_inputs_v1") != features.end());

        const std::string sentinel = "SECRET_EXTERNAL_DIAGNOSTIC_PAYLOAD_42";
        const nlohmann::json pkg{
            {"schema", 1},
            {"files", nlohmann::json::array({makeDiagnosticInputFileJson("measure.py", "external/measure.py", sentinel)})},
        };
        const auto expectedPkg = parseDiagnosticInputPackage(pkg);

        // 2. Plain ad-hoc run with diagnostic_inputs.
        const auto workdir = f.root / "checkout";
        std::filesystem::create_directories(workdir);
        const auto run1 = rpc({{"command", "run"},
                               {"workdir", workdir.string()},
                               {"exec", "true"},
                               {"kind", "check"},
                               {"label", "focused"},
                               {"diagnostic_inputs", pkg}});
        REQUIRE(!run1.contains("error"));
        const auto req1 = run1.at("id").get<std::uint64_t>();

        // 3. Ad-hoc run with BOTH diagnostic_inputs AND export_results (`EXPORT=` local route).
        const auto run2 = rpc({{"command", "run"},
                               {"workdir", workdir.string()},
                               {"exec", "true"},
                               {"kind", "check"},
                               {"label", "focused"},
                               {"export_dir", workdir.string()},
                               {"export_results", nlohmann::json::array({".artifacts/out"})},
                               {"diagnostic_inputs", pkg}});
        REQUIRE(!run2.contains("error"));
        const auto req2 = run2.at("id").get<std::uint64_t>();

        // Wait for both requests to complete.
        const auto waitDone = [&](std::uint64_t reqId) {
            nlohmann::json st;
            const auto deadline = Clock::now() + std::chrono::seconds(10);
            while (Clock::now() < deadline) {
                st = rpc({{"command", "status"}, {"id", reqId}});
                if (st.value("state", std::string{}) == "passed") {
                    return st;
                }
                std::this_thread::sleep_for(std::chrono::milliseconds(10));
            }
            throw TestFailure("Request " + std::to_string(reqId) + " did not pass: " + st.dump());
        };
        const auto st1 = waitDone(req1);
        const auto st2 = waitDone(req2);

        REQUIRE_EQ(st1.value("diagnostic_inputs_manifest_sha256", std::string{}), expectedPkg.manifestSha256);
        REQUIRE_EQ(st2.value("diagnostic_inputs_manifest_sha256", std::string{}), expectedPkg.manifestSha256);
        // Retained status JSON must never include external payload bytes.
        REQUIRE(st1.dump().find(sentinel) == std::string::npos);
        REQUIRE(st2.dump().find(sentinel) == std::string::npos);
        REQUIRE_EQ(readFile(workdir / ".artifacts" / "out" / "result.txt"), "exported-with-inputs\n");

        {
            const std::lock_guard lock(captureMutex);
            REQUIRE_EQ(seenInputs.size(), std::size_t{2});
            for (const auto& received : seenInputs) {
                REQUIRE(received != nullptr);
                REQUIRE_EQ(received->manifestSha256, expectedPkg.manifestSha256);
                REQUIRE_EQ(received->files.size(), std::size_t{1});
                REQUIRE_EQ(received->files[0].data, sentinel);
            }
            REQUIRE(seenExports[0].empty());
            REQUIRE(seenExports[1] == std::vector<std::string>{".artifacts/out"});
        }

        // 4. Tampered diagnostic_inputs is refused.
        auto badPkg = pkg;
        badPkg["files"][0]["sha256"] = std::string(64, '0');
        const auto badRun = rpc({{"command", "run"},
                                 {"workdir", workdir.string()},
                                 {"exec", "true"},
                                 {"kind", "check"},
                                 {"label", "focused"},
                                 {"diagnostic_inputs", badPkg}});
        REQUIRE(badRun.contains("error"));

        // 5. Spoofing SEEDDESK_DIAGNOSTIC_INPUTS or SEEDDESK_DIAGNOSTIC_SCRATCH via env is refused.
        for (const char* envKey : {"SEEDDESK_DIAGNOSTIC_INPUTS", "SEEDDESK_DIAGNOSTIC_SCRATCH"}) {
            const auto spoofed = rpc({{"command", "run"},
                                      {"workdir", workdir.string()},
                                      {"exec", "true"},
                                      {"kind", "check"},
                                      {"label", "focused"},
                                      {"env", nlohmann::json{{envKey, "/tmp/spoof"}}}});
            REQUIRE(spoofed.contains("error"));
        }

        // 6. submit rejects diagnostic_inputs.
        const auto badSubmit = rpc({{"command", "submit"},
                                    {"worktree", workdir.string()},
                                    {"diagnostic_inputs", pkg}});
        REQUIRE(badSubmit.contains("error"));

        const auto drainRep = rpc({{"command", "drain"}});
        REQUIRE(drainRep.value("done", false));
        shutdown(listening.get(), SHUT_RDWR);
    }
    connections.closeAll();
    loop.join();
}

void testDiagnosticInputsLocalAndRemoteStagingBwrapArgsAndCleanup()
{
    DiskTempDir diskDir("diag-stage");
    std::string binaryBytes("raw\0bytes\xff!", 11);
    const auto pkg = parseDiagnosticInputPackage({
        {"schema", 1},
        {"files", nlohmann::json::array({
                      makeDiagnosticInputFileJson("fixture.txt", "external/fixture.txt", "authored tiny fixture\n"),
                      makeDiagnosticInputFileJson("data.bin", "external/data.bin", binaryBytes),
                  })},
    });
    const auto pkgPtr = std::make_shared<DiagnosticInputPackage>(pkg);

    // 1. Local staging verifies permissions (0500 dir, 0400 files, 0700 scratch) and exact bytes.
    const auto localJob = diskDir.path / "local-job";
    std::filesystem::create_directories(localJob);
    stageDiagnosticInputs(Host("local"), localJob.string(), pkg);
    struct stat st{};
    REQUIRE_EQ(::lstat((localJob / "diagnostic-inputs").c_str(), &st), 0);
    REQUIRE(S_ISDIR(st.st_mode));
    REQUIRE_EQ(st.st_mode & 0777, mode_t{0500});
    REQUIRE_EQ(::lstat((localJob / "diagnostic-scratch").c_str(), &st), 0);
    REQUIRE(S_ISDIR(st.st_mode));
    REQUIRE_EQ(st.st_mode & 0777, mode_t{0700});
    for (const auto& file : pkg.files) {
        const auto staged = localJob / "diagnostic-inputs" / file.name;
        REQUIRE_EQ(::lstat(staged.c_str(), &st), 0);
        REQUIRE(S_ISREG(st.st_mode));
        REQUIRE_EQ(st.st_nlink, nlink_t{1});
        REQUIRE_EQ(st.st_mode & 0777, mode_t{0400});
        REQUIRE_EQ(readFile(staged), file.data);
    }
    REQUIRE_EQ(readFile(localJob / "diagnostic-inputs" / "manifest.json"), pkg.manifestJson);

    // 2. Tampered wire payload fails closed and cleans up any partial directories.
    const auto badWireJob = diskDir.path / "bad-wire-job";
    std::filesystem::create_directories(badWireJob);
    std::string tamperedWire = serializeDiagnosticInputsWire(pkg);
    tamperedWire.back() ^= 0x01;
    const auto tamperedOut = runLocal(
        {"/usr/bin/python3", "-I", "-c", std::string(stageDiagnosticInputsScriptSource()), badWireJob.string()},
        tamperedWire);
    REQUIRE(tamperedOut.status != 0);
    REQUIRE(tamperedOut.errors.find("SHA-256") != std::string::npos);
    REQUIRE(!std::filesystem::exists(badWireJob / "diagnostic-inputs"));
    REQUIRE(!std::filesystem::exists(badWireJob / "diagnostic-scratch"));

    // 3. Staging onto tmpfs (/dev/shm) is refused and leaves nothing behind.
    {
        struct statfs shmFs{};
        if (::statfs("/dev/shm", &shmFs) == 0 &&
            isDisallowedDiagnosticScratchFilesystem(static_cast<std::uint64_t>(shmFs.f_type))) {
            const auto shmJob = std::filesystem::path("/dev/shm") /
                ("sds-diag-tmpfs-test-" + std::to_string(getpid()));
            std::filesystem::remove_all(shmJob);
            std::filesystem::create_directories(shmJob);
            struct ShmGuard
            {
                std::filesystem::path p;
                ~ShmGuard()
                {
                    std::error_code ec;
                    std::filesystem::remove_all(p, ec);
                }
            } guard{shmJob};
            bool threw = false;
            std::string errMsg;
            try {
                stageDiagnosticInputs(Host("local"), shmJob.string(), pkg);
            } catch (const std::exception& error) {
                threw = true;
                errMsg = error.what();
            }
            REQUIRE(threw);
            REQUIRE(errMsg.find("disk-backed") != std::string::npos);
            REQUIRE(!std::filesystem::exists(shmJob / "diagnostic-inputs"));
            REQUIRE(!std::filesystem::exists(shmJob / "diagnostic-scratch"));
        }
    }

    // 4. Remote SSH staging through runOn(Host("remote-diag-host"), ...) with fake ssh forwarding stdin intact.
    {
        const auto binDir = diskDir.path / "ssh-bin";
        const auto ctlDir = diskDir.path / "ssh-ctl";
        const auto remoteJob = diskDir.path / "remote-job";
        const auto recordedHost = diskDir.path / "ssh-host.txt";
        std::filesystem::create_directories(binDir);
        std::filesystem::create_directories(ctlDir);
        std::filesystem::create_directories(remoteJob);
        const auto fakeSsh = binDir / "ssh";
        writeFile(fakeSsh,
                  "#!/bin/sh\n"
                  "for arg in \"$@\"; do\n"
                  "  if [ \"$arg\" = \"-f\" ] || [ \"$arg\" = \"-O\" ]; then\n"
                  "    exit 0\n"
                  "  fi\n"
                  "done\n"
                  "while [ \"$#\" -gt 0 ]; do\n"
                  "  if [ \"$1\" = \"--\" ]; then\n"
                  "    shift\n"
                  "    break\n"
                  "  fi\n"
                  "  shift\n"
                  "done\n"
                  "printf '%s' \"$1\" > \"$SDS_TEST_SSH_HOST\"\n"
                  "shift\n"
                  "exec /bin/sh -c \"$1\"\n");
        chmod(fakeSsh.c_str(), 0755);
        const char* oldPath = std::getenv("PATH");
        const ScopedEnv pathEnv("PATH", binDir.string() + ":" + (oldPath ? oldPath : "/usr/bin:/bin"));
        const ScopedEnv hostEnv("SDS_TEST_SSH_HOST", recordedHost.string());
        auto& ssh = SshConnections::instance();
        ssh.setControlDirectory(ctlDir);
        stageDiagnosticInputs(Host("remote-diag-host"), remoteJob.string(), pkg);
        ssh.closeAll();

        REQUIRE_EQ(readFile(recordedHost), "remote-diag-host");
        REQUIRE_EQ(readFile(remoteJob / "diagnostic-inputs" / "fixture.txt"), "authored tiny fixture\n");
        REQUIRE_EQ(readFile(remoteJob / "diagnostic-inputs" / "data.bin"), binaryBytes);
        REQUIRE_EQ(readFile(remoteJob / "diagnostic-inputs" / "manifest.json"), pkg.manifestJson);
        REQUIRE_EQ(::lstat((remoteJob / "diagnostic-inputs").c_str(), &st), 0);
        REQUIRE_EQ(st.st_mode & 0777, mode_t{0500});
        REQUIRE_EQ(::lstat((remoteJob / "diagnostic-scratch").c_str(), &st), 0);
        REQUIRE_EQ(st.st_mode & 0777, mode_t{0700});
    }

    // 5. executeRun mounts diagnostic inputs RO and scratch RW AFTER /tmp, passes manifestSha256 to jobCommandScript
    //    for both check and tests kinds, and cleans up staged inputs & scratch after execution and pre-start cancel.
    {
        const auto binDir = diskDir.path / "py-bin";
        const auto recorded = diskDir.path / "argv";
        const auto stagedCheck = diskDir.path / "staged-during-run.txt";
        std::filesystem::create_directories(binDir);
        // Fake `python3` stands in for `leaseHolder` (which executeRun invokes unqualified on PATH) while
        // `stageDiagnosticInputs` invokes `/usr/bin/python3` directly. Verify staged dirs exist when the unit runs!
        writeFile(binDir / "python3",
                  "#!/bin/sh\n"
                  "printf '%s\\0' \"$@\" > \"$SDS_TEST_ARGV\"\n"
                  "if [ -d \"$SDS_TEST_EXPECT_JOB/diagnostic-inputs\" ] && "
                  "[ -d \"$SDS_TEST_EXPECT_JOB/diagnostic-scratch\" ]; then\n"
                  "  printf 'staged' > \"$SDS_TEST_STAGED_CHECK\"\n"
                  "fi\n");
        chmod((binDir / "python3").c_str(), 0755);
        const char* oldPath = std::getenv("PATH");
        const ScopedEnv pathEnv("PATH", binDir.string() + ":" + (oldPath ? oldPath : "/usr/bin:/bin"));
        const ScopedEnv argvEnv("SDS_TEST_ARGV", recorded.string());
        const ScopedEnv stagedEnv("SDS_TEST_STAGED_CHECK", stagedCheck.string());
        const auto slice = CpuSlice::makeManualForTest(4.0);
        const auto workspace = Workspace::makeSimulatedForTest("local", diskDir.path / "ws");
        std::filesystem::create_directories(workspace->logs());
        std::filesystem::create_directories(workspace->leases());

        for (const std::string kind : {"check", "tests"}) {
            std::filesystem::remove(recorded);
            std::filesystem::remove(stagedCheck);
            const std::string runId = "run-diag-" + kind;
            const auto runPath = runFolderOf(*workspace, runId).path;
            const ScopedEnv jobEnv("SDS_TEST_EXPECT_JOB", runPath);
            Decision decision;
            decision.runnerId = "local";
            decision.run.id = runId;
            decision.run.jobId = "focused";
            decision.run.systemdName = "sds-run-diag-" + kind + ".service";
            TestCase tc;
            tc.id = "focused";
            tc.kind = kind;
            tc.command = "cat \"$SEEDDESK_DIAGNOSTIC_INPUTS/fixture.txt\"";
            tc.adHoc = true;
            tc.diagnosticInputs = pkgPtr;
            static_cast<void>(executeRun(decision, tc, *workspace, *slice, std::chrono::seconds(60),
                                         []() -> std::optional<RunUsage> { return std::nullopt; }));
            // Staged inputs & scratch existed while the unit launched, and were removed after executeRun finished.
            REQUIRE_EQ(readFile(stagedCheck), "staged");
            REQUIRE(!std::filesystem::exists(runPath));

            std::vector<std::string> arguments;
            std::istringstream lines(readFile(recorded));
            for (std::string arg; std::getline(lines, arg, '\0');) {
                std::string unescaped;
                for (std::size_t i = 0; i < arg.size(); ++i) {
                    unescaped.push_back(arg[i]);
                    if (arg[i] == '$' && i + 1 < arg.size() && arg[i + 1] == '$') {
                        ++i;
                    }
                }
                arguments.push_back(std::move(unescaped));
            }
            const auto bwrap = RecordedJobCommands::bubblewrapArguments(arguments);
            const auto tmpPos = std::find(bwrap.begin(), bwrap.end(), std::string("/tmp"));
            REQUIRE(tmpPos != bwrap.end());
            const std::vector<std::string> expectedRo{"--ro-bind", runPath + "/diagnostic-inputs",
                                                      std::string(diagnosticInputsSandboxPath)};
            const std::vector<std::string> expectedScratch{"--bind", runPath + "/diagnostic-scratch",
                                                           std::string(diagnosticScratchSandboxPath)};
            const auto roPos = std::search(bwrap.begin(), bwrap.end(), expectedRo.begin(), expectedRo.end());
            const auto scratchPos = std::search(bwrap.begin(), bwrap.end(), expectedScratch.begin(),
                                                expectedScratch.end());
            REQUIRE(roPos != bwrap.end());
            REQUIRE(scratchPos != bwrap.end());
            // Both mounts must come AFTER `/tmp` so the fresh `/tmp` mount never hides them.
            REQUIRE(roPos > tmpPos);
            REQUIRE(scratchPos > tmpPos);
            REQUIRE(RecordedJobCommands::contains(
                bwrap, {"--setenv", diagnosticInputsEnvName, diagnosticInputsSandboxPath}));
            REQUIRE(RecordedJobCommands::contains(
                bwrap, {"--setenv", diagnosticScratchEnvName, diagnosticScratchSandboxPath}));
            // Expected manifest SHA-256 is forwarded to the in-sandbox preflight.
            REQUIRE(std::find(arguments.begin(), arguments.end(), pkg.manifestSha256) != arguments.end());
        }
    }
}

void testDiagnosticInputsPreflightFailClosedAndLiveBwrap()
{
    const auto preflight = diagnosticInputsPreflightScriptSource();
    REQUIRE(preflight.find('\'') == std::string_view::npos);
    REQUIRE(preflight.find('$') == std::string_view::npos);

    DiskTempDir diskDir("diag-preflight");
    const auto control = diskDir.path / "ctrl";
    std::filesystem::create_directories(control);
    const auto marker = diskDir.path / "command-ran-marker";
    const std::string cmd = "printf ran > " + shellQuote(marker.string());

    const auto pkg = parseDiagnosticInputPackage({
        {"schema", 1},
        {"files", nlohmann::json::array({makeDiagnosticInputFileJson("fixture.txt", "external/fixture.txt", "tiny")})},
    });

    // 1. Always-run fail-closed checks via jobCommandScriptSource() without touching global /tmp paths.
    const auto runPreflightCase = [&](const std::vector<std::string>& env, const std::string& expectedSha) {
        std::filesystem::remove(marker);
        return runLocal(
            {"/usr/bin/bash", "-c", std::string(jobCommandScriptSource()), "sds-job", cmd, control.string(),
             expectedSha},
            {}, -1, &env);
    };
    const std::vector<std::string> baseEnv{"PATH=/usr/local/bin:/usr/bin:/bin", "LC_ALL=C.UTF-8"};
    {
        // Both env vars missing -> fails closed before running command.
        const auto out = runPreflightCase(baseEnv, pkg.manifestSha256);
        REQUIRE_EQ(out.status, 1);
        REQUIRE(out.errors.find("SEEDDESK_DIAGNOSTIC_INPUTS is missing") != std::string::npos);
        REQUIRE(!std::filesystem::exists(marker));
    }
    {
        // SEEDDESK_DIAGNOSTIC_SCRATCH missing -> fails closed before running command.
        auto env = baseEnv;
        env.push_back(std::string(diagnosticInputsEnvName) + "=" + std::string(diagnosticInputsSandboxPath));
        const auto out = runPreflightCase(env, pkg.manifestSha256);
        REQUIRE_EQ(out.status, 1);
        REQUIRE(out.errors.find("SEEDDESK_DIAGNOSTIC_SCRATCH is missing") != std::string::npos);
        REQUIRE(!std::filesystem::exists(marker));
    }
    {
        // Malformed manifest digest -> fails closed before running command.
        auto env = baseEnv;
        env.push_back(std::string(diagnosticInputsEnvName) + "=" + std::string(diagnosticInputsSandboxPath));
        env.push_back(std::string(diagnosticScratchEnvName) + "=" + std::string(diagnosticScratchSandboxPath));
        const auto out = runPreflightCase(env, "not-a-sha256");
        REQUIRE_EQ(out.status, 1);
        REQUIRE(out.errors.find("manifest SHA-256") != std::string::npos);
        REQUIRE(!std::filesystem::exists(marker));
    }

    // 2. When nested bwrap is permitted on this host, exercise the full real bwrap sandbox end-to-end:
    //    RO inputs, writable disk-backed scratch, SHA-256 verification, and fail-closed on missing/tampered/writable/tmpfs.
    if (runLocal({"/usr/bin/bwrap", "--ro-bind", "/", "/", "/bin/true"}).status != 0) {
        std::cout << "diagnostic inputs live bwrap: nested sandboxes are not allowed here; live bwrap skipped\n";
        return;
    }

    const auto jobDir = diskDir.path / "live-job";
    std::filesystem::create_directories(jobDir);
    stageDiagnosticInputs(Host("local"), jobDir.string(), pkg);

    const auto runInBwrap = [&](const std::vector<std::string>& extraMounts, const std::string& innerCmd,
                                const std::string& expectedSha) {
        std::vector<std::string> args{
            "/usr/bin/bwrap", "--unshare-user", "--unshare-pid", "--die-with-parent", "--clearenv",
            "--ro-bind", "/", "/", "--dev", "/dev", "--proc", "/proc", "--tmpfs", "/tmp",
            "--bind", control.string(), control.string(),
            "--bind", diskDir.path.string(), diskDir.path.string(),
            "--setenv", "PATH", "/usr/local/bin:/usr/bin:/bin",
            "--setenv", "LC_ALL", "C.UTF-8",
        };
        args.insert(args.end(), extraMounts.begin(), extraMounts.end());
        args.insert(args.end(), {"--", "/usr/bin/bash", "-c", std::string(jobCommandScriptSource()),
                                 "sds-job", innerCmd, control.string(), expectedSha});
        return runLocal(args);
    };

    // Happy path: reads supplied file via $SEEDDESK_DIAGNOSTIC_INPUTS, verifies SHA-256, proves inputs is RO,
    // writes into $SEEDDESK_DIAGNOSTIC_SCRATCH.
    {
        const std::string happyCmd =
            "set -eu; "
            "got=$(sha256sum \"$SEEDDESK_DIAGNOSTIC_INPUTS/fixture.txt\" | cut -d' ' -f1); "
            "[ \"$got\" = \"8950abfda7b727630760dd35bcf5c3daa7631aff223a90f7728c0d2521dde10c\" ]; "
            "! touch \"$SEEDDESK_DIAGNOSTIC_INPUTS/should-fail\" 2>/dev/null; "
            "printf 'derived' > \"$SEEDDESK_DIAGNOSTIC_SCRATCH/out.txt\"; "
            "[ \"$(cat \"$SEEDDESK_DIAGNOSTIC_SCRATCH/out.txt\")\" = 'derived' ]";
        const auto out = runInBwrap(
            {"--ro-bind", (jobDir / "diagnostic-inputs").string(), std::string(diagnosticInputsSandboxPath),
             "--bind", (jobDir / "diagnostic-scratch").string(), std::string(diagnosticScratchSandboxPath),
             "--setenv", std::string(diagnosticInputsEnvName), std::string(diagnosticInputsSandboxPath),
             "--setenv", std::string(diagnosticScratchEnvName), std::string(diagnosticScratchSandboxPath)},
            happyCmd, pkg.manifestSha256);
        REQUIRE_EQ(out.status, 0);
    }

    // Fail-closed: inputs mounted writable (--bind instead of --ro-bind).
    {
        std::filesystem::remove(marker);
        const auto out = runInBwrap(
            {"--bind", (jobDir / "diagnostic-inputs").string(), std::string(diagnosticInputsSandboxPath),
             "--bind", (jobDir / "diagnostic-scratch").string(), std::string(diagnosticScratchSandboxPath),
             "--setenv", std::string(diagnosticInputsEnvName), std::string(diagnosticInputsSandboxPath),
             "--setenv", std::string(diagnosticScratchEnvName), std::string(diagnosticScratchSandboxPath)},
            cmd, pkg.manifestSha256);
        REQUIRE_EQ(out.status, 1);
        REQUIRE(out.errors.find("read-only") != std::string::npos);
        REQUIRE(!std::filesystem::exists(marker));
    }

    // Fail-closed: scratch mounted on tmpfs.
    {
        std::filesystem::remove(marker);
        const auto out = runInBwrap(
            {"--ro-bind", (jobDir / "diagnostic-inputs").string(), std::string(diagnosticInputsSandboxPath),
             "--perms", "0700", "--tmpfs", std::string(diagnosticScratchSandboxPath),
             "--setenv", std::string(diagnosticInputsEnvName), std::string(diagnosticInputsSandboxPath),
             "--setenv", std::string(diagnosticScratchEnvName), std::string(diagnosticScratchSandboxPath)},
            cmd, pkg.manifestSha256);
        REQUIRE_EQ(out.status, 1);
        REQUIRE(out.errors.find("disk-backed") != std::string::npos);
        REQUIRE(!std::filesystem::exists(marker));
    }

    // Fail-closed: tampered file (same size, wrong SHA-256) inside mounted inputs dir.
    {
        const auto tamperedInputs = diskDir.path / "tampered-inputs";
        std::filesystem::create_directories(tamperedInputs);
        writeFile(tamperedInputs / "manifest.json", pkg.manifestJson);
        writeFile(tamperedInputs / "fixture.txt", "XXXX");
        std::filesystem::remove(marker);
        const auto out = runInBwrap(
            {"--ro-bind", tamperedInputs.string(), std::string(diagnosticInputsSandboxPath),
             "--bind", (jobDir / "diagnostic-scratch").string(), std::string(diagnosticScratchSandboxPath),
             "--setenv", std::string(diagnosticInputsEnvName), std::string(diagnosticInputsSandboxPath),
             "--setenv", std::string(diagnosticScratchEnvName), std::string(diagnosticScratchSandboxPath)},
            cmd, pkg.manifestSha256);
        REQUIRE_EQ(out.status, 1);
        REQUIRE(out.errors.find("fixture.txt") != std::string::npos);
        REQUIRE(!std::filesystem::exists(marker));
    }

    // Fail-closed: missing declared file inside mounted inputs dir.
    {
        const auto missingInputs = diskDir.path / "missing-inputs";
        std::filesystem::create_directories(missingInputs);
        writeFile(missingInputs / "manifest.json", pkg.manifestJson);
        std::filesystem::remove(marker);
        const auto out = runInBwrap(
            {"--ro-bind", missingInputs.string(), std::string(diagnosticInputsSandboxPath),
             "--bind", (jobDir / "diagnostic-scratch").string(), std::string(diagnosticScratchSandboxPath),
             "--setenv", std::string(diagnosticInputsEnvName), std::string(diagnosticInputsSandboxPath),
             "--setenv", std::string(diagnosticScratchEnvName), std::string(diagnosticScratchSandboxPath)},
            cmd, pkg.manifestSha256);
        REQUIRE_EQ(out.status, 1);
        REQUIRE(out.errors.find("manifest.json") != std::string::npos);
        REQUIRE(!std::filesystem::exists(marker));
    }
}

void testAdHocHistoryOptInNamespaceAndStatusKind()
{
    SimulatedServiceFixture f("adhoc-history", Clock::now(), 1);
    const auto wsDir = f.addRunner("local", RunnerOpts{}.cpu(8.0f, 8, 80.0f)
                                                .ram(8'192 * mib, 8'192 * mib)
                                                .disk(50'000 * mib, "ext4:1", f.root / "ws")
                                                .withCaps(makeTestCaps(true))
                                                .slice(8.0)
                                                .sampleAt(std::chrono::hours(1), std::chrono::milliseconds(10)));
    f.start({}, false);

    struct StartedRun
    {
        std::string runId;
        Decision decision;
        TestCase testCase;
    };
    std::mutex startMutex;
    std::condition_variable startCv;
    std::deque<StartedRun> started;
    std::set<std::string> inFlightRuns;
    std::atomic<bool> unwinding{false};

    ServiceHooks hooks;
    hooks.simulated = true;
    hooks.prepareWorkspace = [wsDir](const Request&, const std::string& runner, const LocalExecutionDisk&) {
        return Workspace::makeSimulatedForTest(runner, wsDir);
    };
    hooks.startRun = [&](const Request&, const Decision& dec, const TestCase& tc) {
        if (unwinding.load(std::memory_order_relaxed)) {
            f.service->completeRunForTest(makeRunResult(dec.run.id, 1, 0.1, true));
            f.wakeup->changed.notify_one();
            return;
        }
        {
            const std::lock_guard lock(startMutex);
            started.push_back({dec.run.id, dec, tc});
            inFlightRuns.insert(dec.run.id);
        }
        startCv.notify_all();
    };
    f.setHooks(std::move(hooks));

    ScopedServiceLoop loop(*f.service);
    struct InFlightGuard
    {
        Service& service;
        std::shared_ptr<ExecutionWakeup> wakeup;
        std::mutex& mutex;
        std::set<std::string>& inFlight;
        std::atomic<bool>& unwinding;
        ~InFlightGuard()
        {
            unwinding.store(true, std::memory_order_relaxed);
            std::set<std::string> remaining;
            {
                const std::lock_guard lock(mutex);
                remaining.swap(inFlight);
            }
            for (const auto& runId : remaining) {
                service.completeRunForTest(makeRunResult(runId, 1, 0.1, true));
            }
            if (!remaining.empty()) {
                wakeup->changed.notify_one();
            }
        }
    } guard{*f.service, f.wakeup, startMutex, inFlightRuns, unwinding};

    auto rpc = [&](const nlohmann::json& payload) -> nlohmann::json {
        return f.service->answer(payload, nullptr);
    };
    auto completeRun = [&](const std::string& runId, int exitStatus, double seconds, std::optional<TestRun> hist) {
        {
            const std::lock_guard lock(startMutex);
            inFlightRuns.erase(runId);
        }
        f.service->completeRunForTest(makeRunResult(runId, exitStatus, seconds, true, {}, std::move(hist)));
        f.wakeup->changed.notify_one();
    };
    auto awaitStarted = [&]() -> StartedRun {
        std::unique_lock lock(startMutex);
        REQUIRE(startCv.wait_for(lock, std::chrono::seconds(10), [&] { return !started.empty(); }));
        auto item = std::move(started.front());
        started.pop_front();
        return item;
    };
    auto waitPassed = [&](std::uint64_t reqId) -> nlohmann::json {
        const auto deadline = Clock::now() + std::chrono::seconds(10);
        nlohmann::json st;
        while (Clock::now() < deadline) {
            st = rpc({{"command", "status"}, {"id", reqId}});
            if (st.value("state", std::string{}) == "passed") {
                return st;
            }
            std::this_thread::sleep_for(std::chrono::milliseconds(10));
        }
        throw TestFailure("Request " + std::to_string(reqId) + " did not pass: " + st.dump());
    };

    // 1. Service advertises adhoc_history_v1.
    const auto overall = rpc({{"command", "status"}});
    const auto& features = overall.at("features");
    REQUIRE(std::find(features.begin(), features.end(), "adhoc_history_v1") != features.end());

    const auto workdir = f.root / "checkout";
    std::filesystem::create_directories(workdir);

    // 2. Malformed history_key is refused cleanly.
    for (const nlohmann::json& badKey :
         {nlohmann::json(123), nlohmann::json("BadUpper"), nlohmann::json("a:b"), nlohmann::json("a/b"),
          nlohmann::json(std::string(65, 'a'))}) {
        const auto bad = rpc({{"command", "run"},
                              {"workdir", workdir.string()},
                              {"exec", "true"},
                              {"kind", "vm"},
                              {"label", "fresh-install-run"},
                              {"history_key", badKey}});
        REQUIRE(bad.contains("error"));
    }

    // 3. Unkeyed ad-hoc run exposes kind in status.runs, omits history_key, and writes no history.
    const auto unkeyedReply = rpc({{"command", "run"},
                                   {"workdir", workdir.string()},
                                   {"exec", "true"},
                                   {"kind", "check"},
                                   {"label", "focused"}});
    REQUIRE(!unkeyedReply.contains("error"));
    const auto unkeyedReqId = unkeyedReply.at("id").get<std::uint64_t>();
    const auto unkeyedRun = awaitStarted();
    REQUIRE(!unkeyedRun.decision.recordHistory);
    REQUIRE(unkeyedRun.decision.historyKey.empty());

    const auto liveUnkeyed = rpc({{"command", "status"}});
    REQUIRE_EQ(liveUnkeyed.at("runs").size(), std::size_t{1});
    REQUIRE_EQ(liveUnkeyed.at("runs")[0].at("job").get<std::string>(), "focused");
    REQUIRE_EQ(liveUnkeyed.at("runs")[0].at("kind").get<std::string>(), "check");
    REQUIRE(!liveUnkeyed.at("runs")[0].contains("history_key"));

    const TestRun unkeyedHist{1000, 1.5, 512 * mib, 256 * mib, 32 * mib, 12.0, 0, true};
    completeRun(unkeyedRun.runId, 0, 12.0, unkeyedHist);
    static_cast<void>(waitPassed(unkeyedReqId));
    REQUIRE(!std::filesystem::exists(f.config.historyPath / "local" / "focused.csv"));
    REQUIRE(!std::filesystem::exists(f.config.historyPath / "local" / "adhoc:focused.csv"));

    // 4. Keyed ad-hoc run records under adhoc:<key>, exposes kind + history_key + queued_job_kinds
    //    (in both active and waiting lists), and feeds the planner's demand estimate on subsequent runs.
    const auto submitFreshInstall = [&]() {
        return rpc({{"command", "run"},
                    {"workdir", workdir.string()},
                    {"exec", "true"},
                    {"kind", "vm"},
                    {"label", "fresh-install-run"},
                    {"history_key", "fresh-install-arch-run-uninstall"},
                    {"memory_mib", 6144},
                    {"dirty", false}});
    };
    const auto firstReply = submitFreshInstall();
    REQUIRE(!firstReply.contains("error"));
    const auto firstReqId = firstReply.at("id").get<std::uint64_t>();
    const auto firstRun = awaitStarted();
    REQUIRE(firstRun.decision.recordHistory);
    REQUIRE_EQ(firstRun.decision.historyKey, "adhoc:fresh-install-arch-run-uninstall");
    REQUIRE(firstRun.decision.run.estimate.isFallback());

    // With 8 GiB RAM and maxActiveRequests = 1 (maxTotalActive = 2):
    // - Request 2 activates as a tail-drain active request but cannot start (needs 6 GiB, only 2 GiB free),
    //   exposing active[].queued_job_kinds.
    // - Request 3 stays in waiting[], exposing waiting[].queued_job_kinds.
    const auto secondReply = submitFreshInstall();
    REQUIRE(!secondReply.contains("error"));
    const auto secondReqId = secondReply.at("id").get<std::uint64_t>();
    const auto thirdReply = submitFreshInstall();
    REQUIRE(!thirdReply.contains("error"));
    const auto thirdReqId = thirdReply.at("id").get<std::uint64_t>();

    const auto liveKeyed = rpc({{"command", "status"}});
    REQUIRE_EQ(liveKeyed.at("runs").size(), std::size_t{1});
    REQUIRE_EQ(liveKeyed.at("runs")[0].at("job").get<std::string>(), "fresh-install-run");
    REQUIRE_EQ(liveKeyed.at("runs")[0].at("kind").get<std::string>(), "vm");
    REQUIRE_EQ(liveKeyed.at("runs")[0].at("history_key").get<std::string>(),
               "adhoc:fresh-install-arch-run-uninstall");
    bool sawActiveQueuedKind = false;
    for (const auto& entry : liveKeyed.at("active")) {
        if (entry.contains("queued_job_kinds") &&
            entry.at("queued_job_kinds").value("fresh-install-run", std::string{}) == "vm") {
            sawActiveQueuedKind = true;
        }
    }
    REQUIRE(sawActiveQueuedKind);
    REQUIRE_EQ(liveKeyed.at("waiting").size(), std::size_t{1});
    REQUIRE_EQ(liveKeyed.at("waiting")[0].at("queued_job_kinds").at("fresh-install-run").get<std::string>(), "vm");

    const TestRun firstHist{2000, 2.5, 5'120 * mib, 4'096 * mib, 1'024 * mib, 1260.0, 0, false};
    completeRun(firstRun.runId, 0, 1260.0, firstHist);
    const auto firstStatus = waitPassed(firstReqId);
    REQUIRE_EQ(firstStatus.at("jobs")[0].at("history_key").get<std::string>(),
               "adhoc:fresh-install-arch-run-uninstall");

    // Second run must now plan from the recorded history (not the 60 s ad-hoc fallback).
    const auto secondRun = awaitStarted();
    REQUIRE(!secondRun.decision.run.estimate.isFallback());
    REQUIRE(std::abs(secondRun.decision.run.estimate.duration_seconds - 1260.0) < 1e-6);
    REQUIRE_EQ(secondRun.decision.run.estimate.ram_peak, 5'120 * mib);
    REQUIRE(std::abs(secondRun.decision.run.estimate.cpu_avg - 2.5) < 1e-6);
    REQUIRE_EQ(secondRun.testCase.pastRuns.at("local").size(), std::size_t{1});
    const TestRun secondHist{3000, 2.5, 5'120 * mib, 4'096 * mib, 1'024 * mib, 1200.0, 0, false};
    completeRun(secondRun.runId, 0, 1200.0, secondHist);
    static_cast<void>(waitPassed(secondReqId));

    const auto thirdRun = awaitStarted();
    REQUIRE(!thirdRun.decision.run.estimate.isFallback());
    const TestRun thirdHist{3500, 2.5, 5'120 * mib, 4'096 * mib, 1'024 * mib, 1140.0, 0, false};
    completeRun(thirdRun.runId, 0, 1140.0, thirdHist);
    static_cast<void>(waitPassed(thirdReqId));

    // Verify CSV namespace isolation on disk and via job-stats.
    REQUIRE(!std::filesystem::exists(f.config.historyPath / "local" / "fresh-install-run.csv"));
    REQUIRE(std::filesystem::exists(f.config.historyPath / "local" / "adhoc:fresh-install-arch-run-uninstall.csv"));
    const auto stats = rpc({{"command", "job-stats"}});
    const auto& jobsStats = stats.at("jobs");
    REQUIRE(!jobsStats.contains("focused"));
    REQUIRE(!jobsStats.contains("fresh-install-run"));
    REQUIRE(jobsStats.contains("adhoc:fresh-install-arch-run-uninstall"));
    REQUIRE(std::abs(jobsStats.at("adhoc:fresh-install-arch-run-uninstall")
                         .at("overall")
                         .at("mean_seconds")
                         .get<double>() -
                     1200.0) < 1e-6);

    // 5. A history_key equal to a catalog job name still writes only under adhoc:<key>.csv.
    const auto collisionReply = rpc({{"command", "run"},
                                     {"workdir", workdir.string()},
                                     {"exec", "true"},
                                     {"kind", "build"},
                                     {"label", "tests-demo"},
                                     {"history_key", "tests-demo"},
                                     {"dirty", false}});
    REQUIRE(!collisionReply.contains("error"));
    const auto collisionReqId = collisionReply.at("id").get<std::uint64_t>();
    const auto collisionRun = awaitStarted();
    const TestRun collisionHist{4000, 2.0, 1'024 * mib, 512 * mib, 64 * mib, 45.0, 0, false};
    completeRun(collisionRun.runId, 0, 45.0, collisionHist);
    static_cast<void>(waitPassed(collisionReqId));
    REQUIRE(!std::filesystem::exists(f.config.historyPath / "local" / "tests-demo.csv"));
    REQUIRE(std::filesystem::exists(f.config.historyPath / "local" / "adhoc:tests-demo.csv"));

    // 6. Reloading HistoryStore from disk restores adhoc:<key> histories cleanly.
    HistoryStore reloaded;
    reloaded.loadAll(f.config.historyPath);
    REQUIRE_EQ(reloaded.copyJobRuns("adhoc:fresh-install-arch-run-uninstall").at("local").size(), std::size_t{3});
    REQUIRE_EQ(reloaded.copyJobRuns("adhoc:tests-demo").at("local").size(), std::size_t{1});

    REQUIRE(loop.drain().value("done", false));
}

struct RegisteredTest
{
    std::string name;
    std::function<void()> fn;
    bool heavy = false;
};

const std::vector<RegisteredTest>& allTests()
{
    static const std::vector<RegisteredTest> tests{
        {"sha256_nist_vectors", testSha256NistVectors},
        {"lease_token_format_and_uniqueness", testLeaseTokenFormatAndUniqueness},
        {"job_key_and_formatting_helpers", testJobKeyAndFormattingHelpers},
        {"proofs_load_append_and_missing", testProofsLoadAppendAndMissing},
        {"history_torn_line_and_header_recovery", testHistoryTornLineAndHeaderRecovery},
        {"history_append_and_load_runners", testHistoryAppendAndLoadRunners},
        {"estimate_demand_percentiles_peaks_scratch_and_vm_floor", testEstimateDemandPercentilesPeaksScratchAndVmFloor},
        {"fallback_resource_estimates_margin_history_override_and_key_invariance",
         testFallbackResourceEstimatesMarginHistoryOverrideAndKeyInvariance},
        {"history_estimates_ignore_memory_peaks_above_the_job_ceiling",
         testHistoryEstimatesIgnoreMemoryPeaksAboveTheJobCeiling},
        {"recorder_refuses_memory_peaks_above_the_job_ceiling", testRecorderRefusesMemoryPeaksAboveTheJobCeiling},
        {"resource_probe_parser", testResourceProbeParser},
        {"runner_budget_reservations_and_exited_runs", testRunnerBudgetReservationsAndExitedRuns},
        {"prioritize_queue_critical_path_and_cycle", testPrioritizeQueueCriticalPathAndCycle},
        {"determine_launch_targets_cpu_cap_ram_and_blocker", testDetermineLaunchTargetsCpuCapRamAndBlocker},
        {"backfill_reservation_prevents_starvation", testBackfillReservationPreventsStarvation},
        {"exclusive_dependencies_and_affinity", testExclusiveDependenciesAndAffinity},
        {"sample_overlapped_exit_and_cpu_wait", testSampleOverlappedExitAndCpuWait},
        {"config_validators_and_cli_parsing", testConfigValidatorsAndCliParsing},
        {"config_xdg_standalone_and_precedence", testConfigXdgStandaloneAndPrecedence},
        {"config_seeddesk_repo_mutator_and_servers", testConfigSeedDeskRepoMutatorAndServers},
        {"storage_base_permissions_allow_only_the_account_to_write",
         testStorageBasePermissionsAllowOnlyTheAccountToWrite},
        {"an_access_control_list_naming_another_writer_shares_a_storage_base",
         testAnAccessControlListNamingAnotherWriterSharesAStorageBase},
        {"extracted_tree_from_a_server_holds_only_files_and_directories",
         testExtractedTreeFromAServerHoldsOnlyFilesAndDirectories},
        {"selection_diff_proofs_deps_and_build_groups", testSelectionDiffProofsDepsAndBuildGroups},
        {"plan_reasons_ways_pulled_order_and_canonical", testPlanReasonsWaysPulledOrderAndCanonical},
        {"plan_dirty_asset_unkeyed_and_submit_plan", testPlanDirtyAssetUnkeyedAndSubmitPlan},
        {"plan_skips_an_unreadable_asset_app_only_when_asked", testPlanSkipsAnUnreadableAssetAppOnlyWhenAsked},
        {"env_probe_passes_vm_cache_and_does_not_cache_guest_unavailable",
         testEnvProbePassesVmCacheAndDoesNotCacheGuestUnavailable},
        {"env_probe_sandbox_command_contract", testEnvProbeSandboxCommandContract},
        {"env_probe_sandbox_failure_fails_planning_without_plain_fallback",
         testEnvProbeSandboxFailureFailsPlanningWithoutPlainFallback},
        {"env_probe_runs_confined_in_bubblewrap", testEnvProbeRunsConfinedInBubblewrap},
        {"env_probe_refuses_a_folder_changed_after_it_was_checked", testEnvProbeRefusesAFolderChangedAfterItWasChecked},
        {"env_probe_stages_immutable_objects_for_alternates_and_confines_host_paths",
         testEnvProbeStagesImmutableObjectsForAlternatesAndConfinesHostPaths},
        {"planned_tree_opens_only_trusted_repositories", testPlannedTreeOpensOnlyTrustedRepositories},
        {"repository_config_worktree_config_is_read_as_git_reads_it",
         testRepositoryConfigWorktreeConfigIsReadAsGitReadsIt},
        {"snapshot_shaped_asset_is_refused_naming_the_fix", testSnapshotShapedAssetIsRefusedNamingTheFix},
        {"pinned_asset_commit_plans_that_commit_not_its_checkout", testPinnedAssetCommitPlansThatCommitNotItsCheckout},
        {"pinned_asset_commit_the_clone_lacks_is_refused", testPinnedAssetCommitTheCloneLacksIsRefused},
        {"adhoc_run_inside_an_untrusted_repository_runs_its_folder_as_plain_files",
         testAdHocRunInsideAnUntrustedRepositoryRunsItsFolderAsPlainFiles},
        {"planned_tree_with_a_nested_repository_starts_no_program_of_it",
         testPlannedTreeWithANestedRepositoryStartsNoProgramOfIt},
        {"proof_lines_count_append_bound_and_remove", testProofLinesCountAppendBoundAndRemove},
        {"proof_lines_drop_the_oldest_half_at_their_limit", testProofLinesDropTheOldestHalfAtTheirLimit},
        {"acceptance_keys_name_each_app", testAcceptanceKeysNameEachApp},
        {"plan_keys_named_jobs_of_a_tree_in_place_of_head", testPlanKeysNamedJobsOfATreeInPlaceOfHead},
        {"flake_plan_standing_repairs_and_no_base", testFlakePlanStandingRepairsAndNoBase},
        {"ipc_send_receive_line_and_limit", testIpcSendReceiveLineAndLimit},
        {"hygiene_sweep_orphaned_data_and_log_retention", testHygieneSweepOrphanedDataAndLogRetention},
        {"hygiene_prune_failed_vm_artifacts", testHygienePruneFailedVmArtifacts},
        {"hygiene_sweep_vm_overlays_reclaims_stale_and_preserves_live",
         testHygieneSweepVmOverlaysReclaimsStaleAndPreservesLive},
        {"vm_overlays_unpredictable_name_and_strict_owner_check",
         testVmOverlaysUnpredictableNameAndStrictOwnerCheck},
        {"persistent_request_id_and_ended_records", testPersistentRequestIdAndEndedRecords},
        {"config_retention_section", testConfigRetentionSection},
        {"service_persistent_ids_eviction_and_disk_fallback", testServicePersistentIdsEvictionAndDiskFallback},
        {"multi_distro_packages_and_profiles", testMultiDistroPackagesAndProfiles},
        {"builtin_app_shadowing_in_selection", testBuiltinAppShadowingInSelection},
        {"theme_package_declares_no_jobs_or_groups_of_its_own", testThemePackageDeclaresNoJobsOrGroupsOfItsOwn},
        {"runner_capabilities_and_multi_runner_placement", testRunnerCapabilitiesAndMultiRunnerPlacement},
        {"cpu_list_oom_ceiling_and_memory_limits", testCpuListOomCeilingAndMemoryLimits},
        {"zero_test_guard_certificates_and_only_no_proof", testZeroTestGuardCertificatesAndOnlyNoProof},
        {"ssh_error_classification_and_tailscale_login", testSshErrorClassificationAndTailscaleLogin},
        {"config_watcher_inotify_atomic_rename", testConfigWatcherInotifyAtomicRename},
        {"service_hot_reload_and_per_runner_drain_resume", testServiceHotReloadAndPerRunnerDrainResume},
        {"priority_category_and_peer_uid_check", testPriorityCategoryAndPeerUidCheck},
        {"service_categories_batch_prioritize_and_replacement_scoping", testServiceCategoriesBatchPrioritizeAndReplacementScoping},
        {"explicit_jobs_proof_rules_focus_repeat_and_contention_seed", testExplicitJobsProofRulesFocusRepeatAndContentionSeed},
        {"dirty_overlay_capture_and_dirty_submit_selection", testDirtyOverlayCaptureAndDirtySubmitSelection},
        {"dirty_history_recording_legacy_compat_and_estimation", testDirtyHistoryRecordingLegacyCompatAndEstimation},
        {"ad_hoc_run_request_and_service_integration", testAdHocRunRequestAndServiceIntegration},
        {"wait_reason_codes_and_protocol_version", testWaitReasonCodesAndProtocolVersion},
        {"workspace_export_and_fetch_artifacts", testWorkspaceExportAndFetchArtifacts},
        {"build_group_skips_ineligible_runner_and_transitive_deps", testBuildGroupSkipsIneligibleRunnerAndTransitiveDeps},
        {"job_specs_pass_order_after_occurrences", testJobSpecsPassOrderAfterOccurrences},
        {"multi_instance_isolation_ssh_control_and_workspace_owner_sweep",
         testMultiInstanceIsolationSshControlAndWorkspaceOwnerSweep},
        {"straggler_tail_slot_activation", testStragglerTailSlotActivation},
        {"occurrences_start_early_only_while_nothing_else_is_queued",
         testOccurrencesStartEarlyOnlyWhileNothingElseIsQueued},
        {"cargo_workspace_lock_and_parallel_extra_builds", testCargoWorkspaceLockAndParallelExtraBuilds},
        {"deterministic_simulation_fuzzer_invariants_1", testDeterministicSimulationFuzzerInvariants1, true},
        {"deterministic_simulation_fuzzer_invariants_2", testDeterministicSimulationFuzzerInvariants2, true},
        {"deterministic_simulation_fuzzer_invariants_3", testDeterministicSimulationFuzzerInvariants3, true},
        {"deterministic_simulation_fuzzer_invariants_4", testDeterministicSimulationFuzzerInvariants4, true},
        {"starvation_freedom_continuous_arrivals_full_machine_and_misprediction",
         testStarvationFreedomContinuousArrivalsFullMachineAndMisprediction, true},
        {"pure_and_mixed_adversarial_scenarios_local_foreign_load", testPureScenarioLocalForeignLoad, true},
        {"pure_and_mixed_adversarial_scenarios_flapping", testPureScenarioFlapping, true},
        {"pure_and_mixed_adversarial_scenarios_priority_inversion", testPureScenarioPriorityInversion, true},
        {"pure_and_mixed_adversarial_scenarios_resource_chaos", testPureScenarioResourceChaos, true},
        {"pure_and_mixed_adversarial_scenarios_replace_storm", testPureScenarioReplaceStorm, true},
        {"pure_and_mixed_adversarial_scenarios_proof_reuse", testPureScenarioProofReuse, true},
        {"pure_and_mixed_adversarial_scenarios_hetero_fleet", testPureScenarioHeteroFleet, true},
        {"pure_and_mixed_adversarial_scenarios_async_probes", testPureScenarioAsyncProbes, true},
        {"pure_and_mixed_adversarial_scenarios_lifecycle", testPureScenarioLifecycle, true},
        {"pure_and_mixed_adversarial_scenarios_random_mix_1", testMixedScenarioBatch1, true},
        {"pure_and_mixed_adversarial_scenarios_random_mix_2", testMixedScenarioBatch2, true},
        {"pure_and_mixed_adversarial_scenarios_random_mix_3", testMixedScenarioBatch3, true},
        {"parser_and_protocol_property_fuzzing", testParserAndProtocolPropertyFuzzing, true},
        {"real_boundary_socket_ipc_and_bwrap_log_contract", testRealBoundarySocketIpcAndBwrapLogContract},
        {"background_work_unavailable_refuses_submit_and_run", testBackgroundWorkUnavailableRefusesSubmitAndRun},
        {"distinct_loss_episodes_and_bounded_multi_queue_activation",
         testDistinctLossEpisodesAndBoundedMultiQueueActivation},
        {"ssh_connections_safety_and_refused_race", testSshConnectionsSafetyAndRefusedRace},
        {"scheduler_runners_concurrency", testSchedulerRunnersConcurrency},
        {"runner_lifecycle_reload_resume_and_lost_drain", testRunnerLifecycleReloadResumeAndLostDrain},
        {"ipc_validation_utf8_storage_and_drain_shutdown", testIpcValidationUtf8StorageAndDrainShutdown},
        {"proof_reuse_deadlock_and_per_request_test_cases", testProofReuseDeadlockAndPerRequestTestCases},
        {"heterogeneous_capacity_multi_disk_and_build_group", testHeterogeneousCapacityMultiDiskAndBuildGroup},
        {"exporting_requests_build_only_on_this_machine", testExportingRequestsBuildOnlyOnThisMachine},
        {"evidence_selection_is_bounded_smallest_first", testEvidenceSelectionIsBoundedSmallestFirst},
        {"evidence_exports_however_the_request_ends", testEvidenceExportsHoweverTheRequestEnds},
        {"result_exports_come_back_whole_however_the_request_ends",
         testResultExportsComeBackWholeHoweverTheRequestEnds},
        {"export_dir_restricted_to_request_worktree", testExportDirRestrictedToRequestWorktree},
        {"bounded_artifact_fetch_keeps_smallest_files", testBoundedArtifactFetchKeepsSmallestFiles},
        {"bounded_artifact_fetch_stops_a_machine_that_sends_more", testBoundedArtifactFetchStopsAMachineThatSendsMore},
        {"open_export_folder_holds_the_destinations_folder", testOpenExportFolderHoldsTheDestinationsFolder},
        {"export_sandboxes_carry_the_folder_check", testExportSandboxesCarryTheFolderCheck},
        {"an_export_whose_folder_changed_places_nothing", testAnExportWhoseFolderChangedPlacesNothing},
        {"exports_place_only_inside_the_export_folder_while_its_folders_change",
         testExportsPlaceOnlyInsideTheExportFolderWhileItsFoldersChange},
        {"evidence_merges_into_the_destination_and_exports_replace_whole",
         testEvidenceMergesIntoTheDestinationAndExportsReplaceWhole},
        {"open_caller_folder_resolves_below_the_callers_root", testOpenCallerFolderResolvesBelowTheCallersRoot},
        {"caller_folder_for_this_process_and_one_that_ended", testCallerFolderForThisProcessAndOneThatEnded},
        {"peer_pidfd_of_a_socket_pair", testPeerPidfdOfASocketPair},
        {"caller_folder_in_a_real_sandbox", testCallerFolderInARealSandbox},
        {"caller_identity_scripted_process_view", testCallerIdentityScriptedProcessView},
        {"caller_identity_in_a_real_sandbox", testCallerIdentityInARealSandbox},
        {"service_enforces_sandbox_caller_identity", testServiceEnforcesSandboxCallerIdentity},
        {"restricted_export_folder_stays_in_the_judged_folder", testRestrictedExportFolderStaysInTheJudgedFolder},
        {"fetch_to_a_restricted_folder", testFetchToARestrictedFolder},
        {"caller_check_judges_only_folders_a_request_writes_into", testCallerCheckJudgesOnlyFoldersARequestWritesInto},
        {"every_fetch_runs_in_the_export_sandbox", testEveryFetchRunsInTheExportSandbox},
        {"fetch_refuses_a_link_on_the_way", testFetchRefusesALinkOnTheWay},
        {"fetch_whose_staging_folder_is_replaced_writes_nothing_outside",
         testFetchWhoseStagingFolderIsReplacedWritesNothingOutside},
        {"default_fetch_destination_is_the_resolved_state_folder", testDefaultFetchDestinationIsTheResolvedStateFolder},
        {"keep_failed_run_artifacts_names_the_run_and_keeps_no_link", testKeepFailedRunArtifactsNamesTheRunAndKeepsNoLink},
        {"failure_evidence_mount_isolation_retention_and_retrieval", testFailureEvidenceMountIsolationRetentionAndRetrieval},
        {"fetch_refuses_a_kept_folder_that_is_a_link", testFetchRefusesAKeptFolderThatIsALink},
        {"fetch_bound_has_a_ceiling", testFetchBoundHasACeiling},
        {"fetch_refuses_what_the_runner_did_not_list", testFetchRefusesWhatTheRunnerDidNotList},
        {"staged_files_check_refuses_a_linked_root", testStagedFilesCheckRefusesALinkedRoot},
        {"stop_jobs_dag_settled_stale_run_and_stranded_extra", testStopJobsDagSettledStaleRunAndStrandedExtra},
        {"priority_starvation_drain_bounded_activation_and_replay",
         testPriorityStarvationDrainBoundedActivationAndReplay},
        {"pipe_deadlock_dirty_overlay_and_permissions", testPipeDeadlockDirtyOverlayAndPermissions},
        {"overlay_sandbox_command_writes_only_the_checkout", testOverlaySandboxCommandWritesOnlyTheCheckout},
        {"overlay_sandbox_hides_host_folders_and_run", testOverlaySandboxHidesHostFoldersAndRun},
        {"dirty_overlay_cannot_write_through_a_committed_link", testDirtyOverlayCannotWriteThroughACommittedLink},
        {"workspace_prepare_refuses_reserved_folders_recorded_as_links",
         testWorkspacePrepareRefusesReservedFoldersRecordedAsLinks},
        {"workspace_prepare_accepts_own_folders_when_stat_speaks_another_language",
         testWorkspacePrepareAcceptsOwnFoldersWhenStatSpeaksAnotherLanguage},
        {"valid_app_folder_name", testValidAppFolderName},
        {"workspace_prepare_refuses_app_folders_that_are_no_app_identifier",
         testWorkspacePrepareRefusesAppFoldersThatAreNoAppIdentifier},
        {"workspace_prepare_binds_only_each_repositorys_own_objects",
         testWorkspacePrepareBindsOnlyEachRepositorysOwnObjects},
        {"checkout_mount_folders_name_parents_first", testCheckoutMountFoldersNameParentsFirst},
        {"require_real_mount_folders_refuses_links_on_the_way", testRequireRealMountFoldersRefusesLinksOnTheWay},
        {"uncommitted_links_on_the_way_to_mount_folders_are_refused",
         testUncommittedLinksOnTheWayToMountFoldersAreRefused},
        {"sandbox_escaping_symlink_safety_and_isolation", testSandboxEscapingSymlinkSafetyAndIsolation},
        {"accept_known_advisories_only_for_a_persons_runtime_build", testAcceptKnownAdvisoriesOnlyForAPersonsRuntimeBuild},
        {"accept_unreadable_audits_only_for_a_persons_runtime_build",
         testAcceptUnreadableAuditsOnlyForAPersonsRuntimeBuild},
        {"resources_probes_history_and_sampling", testResourcesProbesHistoryAndSampling},
        {"proof_pruning_respects_local_build_output_and_success_deps",
         testProofPruningRespectsLocalBuildOutputAndSuccessDeps},
        {"required_extra_build_not_starved_by_lower_category_or_stream",
         testRequiredExtraBuildNotStarvedByLowerCategoryOrStream},
        {"cpu_slice_uses_minimum_cpu_weight_instead_of_idle", testCpuSliceUsesMinimumCpuWeightInsteadOfIdle},
        {"systemd_unit_stop_timeout_and_cancel_retry_pacing",
         testSystemdUnitStopTimeoutAndCancelRetryPacing},
        {"idle_remote_runner_activates_waiting_request_past_local_only_tail",
         testIdleRemoteRunnerActivatesWaitingRequestPastLocalOnlyTail},
        {"idle_runner_activates_waiting_request_past_group_pinned_builds",
         testIdleRunnerActivatesWaitingRequestPastGroupPinnedBuilds},
        {"idle_runner_activates_first_waiting_request_that_can_use_it",
         testIdleRunnerActivatesFirstWaitingRequestThatCanUseIt},
        {"homeless_sole_runner_establishes_reservation_and_home_wait",
         testHomelessSoleRunnerEstablishesReservationAndHomeWait},
        {"settled_intermediate_build_with_failed_leaf_blocks_without_deadlock_or_churn",
         testSettledIntermediateBuildWithFailedLeafBlocksWithoutDeadlockOrChurn},
        {"stop_siblings_on_failure_suppresses_lost_sibling_requeue",
         testStopSiblingsOnFailureSuppressesLostSiblingRequeue},
        {"build_cpu_floor_and_send_line_backpressure_shutdown", testBuildCpuFloorAndSendLineBackpressureShutdown},
        {"overall_status_telemetry_and_server_updates", testOverallStatusTelemetryAndServerUpdates},
        {"attempt_id_metadata_and_non_blocking_cancel", testAttemptIdMetadataAndNonBlockingCancel},
        {"multi_chat_host_requirements_and_package_parsing",
         testMultiChatHostRequirementsAndPackageParsing},
        {"concurrency_streaming_events_and_adhoc",
         testConcurrencyStreamingEventsAndAdHoc},
        {"history_store_job_stats_and_history_rpc",
         testHistoryStoreJobStatsAndHistoryRpc},
        {"subscribe_push_stream_and_clean_shutdown",
         testSubscribePushStreamAndCleanShutdown},
        {"wait_reasons_metadata_pass_failed_checks_and_attempt_lookup",
         testWaitReasonsMetadataPassFailedChecksAndAttemptLookup},
        {"gate_attempt_progress_comes_from_its_requests", testGateAttemptProgressComesFromItsRequests},
        {"stop_jobs_cancellation_does_not_inflate_attempt_failures",
         testStopJobsCancellationDoesNotInflateAttemptFailures},
        {"attempt_reports_are_validated", testAttemptReportsAreValidated},
        {"attempt_connection_holds_and_releases_its_attempt", testAttemptConnectionHoldsAndReleasesItsAttempt},
        {"proof_store_and_hmac_capability_receipts",
         testFirstBuildAndHmacCapabilityReceipts},
        {"dual_socket_admin_security_and_immediate_abort",
         testDualSocketAdminSecurityAndImmediateAbort},
        {"mechanical_selection_parity_helpers",
         testMechanicalSelectionParityHelpers},
        {"telemetry_io_checks_vm_runs_and_service_propagation",
         testTelemetryIoChecksVmRunsAndServicePropagation},
        {"server_plan_flake_plan_and_pending_submit_ipc",
         testServerPlanFlakePlanAndPendingSubmitIpc},
        {"service_never_runs_the_rustup_stand_in", testServiceNeverRunsTheRustupStandIn},
        {"pinned_rust_targets_are_verified_and_keyed", testPinnedRustTargetsAreVerifiedAndKeyed},
        {"compiled_rustup_candidates_match_the_selector_file", testCompiledRustupCandidatesMatchTheSelectorFile},
        {"sockets_below_a_long_folder_are_bound_and_reached_at_their_full_path",
         testSocketsBelowALongFolderAreBoundAndReachedAtTheirFullPath},
        {"bind_unix_listen_socket_links_second_name_and_tolerates_failure",
         testBindUnixListenSocketLinksSecondNameAndToleratesFailure},
        {"real_dual_socket_ndjson_e2e_contract",
         testRealDualSocketNdjsonE2eContract},
        {"zero_test_guard_and_capability_receipts_e2e",
         testZeroTestGuardAndCapabilityReceiptsE2e},
        {"binary_identity_readonly_revision_zero_copy_and_wait_reasons",
         testBinaryIdentityReadOnlyRevisionZeroCopyAndWaitReasons},
        {"warm_build_runner_affinity", testWarmBuildRunnerAffinity},
        {"read_log_remote_fallback_atomic_mirror_and_retention",
         testReadLogRemoteFallbackAtomicMirrorAndRetention},
        {"exclusive_easy_backfill_helper_drain_and_fallbacks",
         testExclusiveEasyBackfillHelperDrainAndFallbacks},
        {"work_conservation_fuzz_regression", testWorkConservationFuzzRegression, true},
        {"long_vm_mix_fuzz_regression", testLongVmMixFuzzRegression, true},
        {"final_usage_control_subgroup_and_drain_starvation_freedom",
         testFinalUsageControlSubgroupAndDrainStarvationFreedom},
        {"job_command_reports_full_disk_as_host_condition", testJobCommandReportsFullDiskAsHostCondition},
        {"jobs_start_inside_the_abstract_socket_scope", testJobsStartInsideTheAbstractSocketScope},
        {"user_namespace_prefix_keeps_the_commands_process", testUserNamespacePrefixKeepsTheCommandsProcess},
        {"every_sandbox_starts_through_the_user_namespace_entry_where_usable",
         testEverySandboxStartsThroughTheUserNamespaceEntryWhereUsable},
        {"job_sandbox_binds_below_the_checkout_only_over_checked_folders",
         testJobSandboxBindsBelowTheCheckoutOnlyOverCheckedFolders},
        {"job_root_mounts_mirror_the_folders_above_kept_paths", testJobRootMountsMirrorTheFoldersAboveKeptPaths},
        {"job_root_starts_whatever_vanished_below_its_top_level", testJobRootStartsWhateverVanishedBelowItsTopLevel},
        {"job_root_and_shared_caches_are_checked_for_each_run", testJobRootAndSharedCachesAreCheckedForEachRun},
        {"jobs_see_the_crate_standing_table_only_read_only", testJobsSeeTheCrateStandingTableOnlyReadOnly},
        {"abstract_socket_scope_connects_only_to_its_own_sockets",
         testAbstractSocketScopeConnectsOnlyToItsOwnSockets},
        {"login_shell_must_run_commands_as_written", testLoginShellMustRunCommandsAsWritten},
        {"failed_capability_probe_refuses_the_server", testFailedCapabilityProbeRefusesTheServer},
        {"dependency_pinned_non_home_job_drains_and_claims_runner",
         testDependencyPinnedNonHomeJobDrainsAndClaimsRunner},
        {"in_flight_proof_dedup_defers_duplicate_and_prunes_on_pass",
         testInFlightProofDedupDefersDuplicateAndPrunesOnPass},
        {"workspace_prep_protects_slot_and_ssh_connection_pool",
         testWorkspacePrepProtectsSlotAndSshConnectionPool},
        {"elastic_admission_rebound_and_cpu_wait", testElasticAdmissionReboundAndCpuWait},
        {"compiler_store_collection_decisions", testCompilerStoreCollectionDecisions},
        {"compiler_store_collection_starts_due_passes_on_local_and_remote_hosts",
         testCompilerStoreCollectionStartsDuePassesOnLocalAndRemoteHosts},
        {"queue_fairness_and_credit_based_giga_job_draining", testQueueFairnessAndCreditBasedGigaJobDraining},
        {"allocator_arena_cap_periodic_heap_trim_and_ended_request_cleanup",
         testAllocatorArenaCapPeriodicHeapTrimAndEndedRequestCleanup},
        {"named_cache_per_disk_parts_layout_and_stability", testNamedCachePerDiskPartsLayoutAndStability},
        {"workspace_mounts_per_disk_named_cache_parts_and_skips_unmounted_disks",
         testWorkspaceMountsPerDiskNamedCachePartsAndSkipsUnmountedDisks},
        {"run_local_time_limit_and_large_output", testRunLocalTimeLimitAndLargeOutput},
        {"git_time_limit_and_stop_on_named_pipes", testGitTimeLimitAndStopOnNamedPipes},
        {"non_waiting_checkout_reads_on_named_pipes", testNonWaitingCheckoutReadsOnNamedPipes},
        {"workspace_prepare_script_limit_and_root_extraction", testWorkspacePrepareScriptLimitAndRootExtraction},
        {"service_run_calls_ending_hook_on_drain", testServiceRunCallsEndingHookOnDrain},
        {"live_events_and_run_final_report_ignore_pipes_and_links",
         testLiveEventsAndRunFinalReportIgnorePipesAndLinks},
        {"acceptor_recovers_after_descriptor_exhaustion", testAcceptorRecoversAfterDescriptorExhaustion},
        {"acceptor_stops_while_descriptor_table_is_full", testAcceptorStopsWhileDescriptorTableIsFull},
        {"oom_ceiling_process_and_build_step_reporting", testOomCeilingProcessAndBuildStepReporting},
        {"diagnostic_inputs_package_validation_and_reserved_env", testDiagnosticInputsPackageValidationAndReservedEnv},
        {"diagnostic_inputs_service_ipc_and_export_route", testDiagnosticInputsServiceIpcAndExportRoute},
        {"diagnostic_inputs_local_and_remote_staging_bwrap_args_and_cleanup",
         testDiagnosticInputsLocalAndRemoteStagingBwrapArgsAndCleanup},
        {"diagnostic_inputs_preflight_fail_closed_and_live_bwrap",
         testDiagnosticInputsPreflightFailClosedAndLiveBwrap},
        {"adhoc_history_opt_in_namespace_and_status_kind",
         testAdHocHistoryOptInNamespaceAndStatusKind},
        {"host_helpers", testHostHelpers},
    };
    return tests;
}

double nowEpochSeconds()
{
    return std::chrono::duration<double>(std::chrono::system_clock::now().time_since_epoch()).count();
}

std::size_t defaultTestJobs()
{
    std::size_t cpus = std::max<std::size_t>(1, std::thread::hardware_concurrency());
    if (const char* env = std::getenv("SEEDDESK_TEST_WORKER_CPUS"); env != nullptr && env[0] != '\0') {
        try {
            const auto parsed = std::stoull(env);
            if (parsed >= 1) {
                cpus = std::min<std::size_t>(cpus, static_cast<std::size_t>(parsed));
            }
        } catch (...) {
        }
    }
    return std::max<std::size_t>(1, std::min<std::size_t>(cpus, 8));
}

void writeProgressEvent(const std::optional<std::filesystem::path>& progressPath, const nlohmann::json& event)
{
    if (!progressPath) {
        return;
    }
    if (const auto parent = progressPath->parent_path(); !parent.empty()) {
        std::filesystem::create_directories(parent);
    }
    nlohmann::json stamped = event;
    if (!stamped.contains("at")) {
        stamped["at"] = nowEpochSeconds();
    }
    std::ofstream out(*progressPath, std::ios::app);
    out << stamped.dump() << '\n' << std::flush;
}

}

int main(int argc, char** argv)
{
    bool listOnly = false;
    std::string filter;
    std::optional<std::filesystem::path> progressPath;
    std::optional<std::uint64_t> simSeed;
    std::optional<std::uint64_t> starvationSeed;
    std::optional<ScenarioMode> scenarioMode;
    std::optional<std::uint64_t> fuzzSeconds;
    std::optional<std::size_t> testJobs;
    std::uint64_t seedStart = 1;
    std::size_t fuzzThreads = 1;

    for (int i = 1; i < argc; ++i) {
        const std::string_view arg(argv[i]);
        if (arg == "--list") {
            listOnly = true;
        } else if (arg == "--filter" && i + 1 < argc) {
            filter = argv[++i];
        } else if (arg == "--jobs" && i + 1 < argc) {
            testJobs = std::max<std::size_t>(1, std::stoull(argv[++i]));
        } else if (arg == "--progress-jsonl" && i + 1 < argc) {
            progressPath = argv[++i];
        } else if (arg == "--sim-seed" && i + 1 < argc) {
            simSeed = std::stoull(argv[++i]);
        } else if (arg == "--starvation-seed" && i + 1 < argc) {
            starvationSeed = std::stoull(argv[++i]);
        } else if (arg == "--fuzz-seconds" && i + 1 < argc) {
            fuzzSeconds = std::stoull(argv[++i]);
        } else if (arg == "--seed-start" && i + 1 < argc) {
            seedStart = std::stoull(argv[++i]);
        } else if (arg == "--threads" && i + 1 < argc) {
            fuzzThreads = std::max<std::size_t>(1, std::stoull(argv[++i]));
        } else if (arg == "--scenario" && i + 1 < argc) {
            ScenarioMode parsed{};
            if (!parseScenarioMode(argv[++i], parsed)) {
                std::cerr << "Unknown --scenario value\n";
                return 2;
            }
            scenarioMode = parsed;
        } else {
            std::cerr << "Usage: SDScheduler-tests [--list] [--filter <substr>] [--jobs <N>] "
                         "[--progress-jsonl <path>] [--scenario <name>] [--sim-seed <N>] [--starvation-seed <N>] "
                         "[--fuzz-seconds <S>] [--seed-start <N>] [--threads <T>]\n";
            return 2;
        }
    }

    if (fuzzSeconds.has_value()) {
        const ScenarioMode mode = scenarioMode.value_or(ScenarioMode::PureWorkConservation);
        // Silence noisy per-step Service std::cout traces during multi-threaded fuzz campaigns while
        // keeping progress/failure reporting on std::cerr (flushed every 30 s).
        auto* savedCoutBuf = std::cout.rdbuf(nullptr);
        struct CoutRestorer
        {
            std::streambuf* buf;
            ~CoutRestorer() { std::cout.rdbuf(buf); }
        } restoreCout{savedCoutBuf};
        const auto startWall = std::chrono::steady_clock::now();
        const auto deadline = startWall + std::chrono::seconds(*fuzzSeconds);
        std::atomic<std::uint64_t> nextSeed{seedStart};
        std::atomic<std::uint64_t> seedsDone{0};
        std::atomic<std::uint64_t> totalRuns{0};
        std::atomic<std::uint64_t> totalWcChecks{0};
        std::atomic<std::uint64_t> totalBackfills{0};
        std::atomic<bool> failed{false};
        std::mutex errMutex;
        std::string firstError;

        auto worker = [&]() {
            while (!failed.load(std::memory_order_relaxed) && std::chrono::steady_clock::now() < deadline) {
                const std::uint64_t s = nextSeed.fetch_add(1, std::memory_order_relaxed);
                try {
                    const auto st = runScenarioSeed(mode, s, false);
                    seedsDone.fetch_add(1, std::memory_order_relaxed);
                    totalRuns.fetch_add(st.runsStarted, std::memory_order_relaxed);
                    totalWcChecks.fetch_add(st.workConservationChecks, std::memory_order_relaxed);
                    totalBackfills.fetch_add(st.shortJobsBackfilledDuringLongVm, std::memory_order_relaxed);
                } catch (const std::exception& error) {
                    const std::lock_guard lock(errMutex);
                    if (!failed.exchange(true, std::memory_order_relaxed)) {
                        firstError = error.what();
                    }
                    return;
                }
            }
        };

        std::vector<std::thread> pool;
        pool.reserve(fuzzThreads);
        for (std::size_t t = 0; t < fuzzThreads; ++t) {
            pool.emplace_back(worker);
        }
        auto nextReport = startWall + std::chrono::seconds(30);
        while (!failed.load(std::memory_order_relaxed) && std::chrono::steady_clock::now() < deadline) {
            std::this_thread::sleep_for(std::chrono::milliseconds(500));
            const auto nowWall = std::chrono::steady_clock::now();
            if (nowWall >= nextReport) {
                const auto elapsed = std::chrono::duration_cast<std::chrono::seconds>(nowWall - startWall).count();
                std::cerr << "[FUZZ] scenario=" << toString(mode) << " elapsed=" << elapsed << "s/" << *fuzzSeconds
                          << "s seeds=" << seedsDone.load(std::memory_order_relaxed)
                          << " runs=" << totalRuns.load(std::memory_order_relaxed)
                          << " wc_checks=" << totalWcChecks.load(std::memory_order_relaxed)
                          << " long_vm_backfills=" << totalBackfills.load(std::memory_order_relaxed) << '\n'
                          << std::flush;
                nextReport = nowWall + std::chrono::seconds(30);
            }
        }
        for (auto& th : pool) {
            th.join();
        }
        std::cout.rdbuf(savedCoutBuf);
        const auto elapsed = std::chrono::duration_cast<std::chrono::seconds>(
                                 std::chrono::steady_clock::now() - startWall)
                                 .count();
        if (failed.load(std::memory_order_relaxed)) {
            std::cerr << "[FUZZ-FAIL] scenario=" << toString(mode) << " elapsed=" << elapsed << "s seeds="
                      << seedsDone.load(std::memory_order_relaxed) << " error=" << firstError << '\n'
                      << std::flush;
            return 1;
        }
        std::cerr << "[FUZZ-PASS] scenario=" << toString(mode) << " elapsed=" << elapsed << "s/" << *fuzzSeconds
                  << "s seeds=" << seedsDone.load(std::memory_order_relaxed)
                  << " runs=" << totalRuns.load(std::memory_order_relaxed)
                  << " wc_checks=" << totalWcChecks.load(std::memory_order_relaxed)
                  << " long_vm_backfills=" << totalBackfills.load(std::memory_order_relaxed) << '\n'
                  << std::flush;
        return 0;
    }

    if (simSeed.has_value()) {
        try {
            const auto stats = scenarioMode.has_value()
                                   ? runScenarioSeed(*scenarioMode, *simSeed, true)
                                   : runSimulationSeed(*simSeed, true);
            std::cout << "[PASS] " << (stats.profileSummary.empty() ? "sim" : stats.profileSummary)
                      << " seed=" << stats.seed << " reqs=" << stats.requestsSubmitted
                      << " runs=" << stats.runsStarted << " extra=" << stats.extraBuildsStarted
                      << " lost=" << stats.runsLost << " flaps=" << stats.runnerFlaps
                      << " offload=" << stats.remoteRunsUnderLocalForeignLoad
                      << " replaced=" << stats.replacedRequests
                      << " controls=" << stats.controlActions << '\n';
            return 0;
        } catch (const std::exception& error) {
            std::cerr << "[FAIL] " << error.what() << '\n';
            return 1;
        }
    }

    if (starvationSeed.has_value()) {
        try {
            const auto stats = runContinuousArrivalStarvationSeed(*starvationSeed, true);
            std::cout << "[PASS] starvation-seed=" << stats.seed << " reqs=" << stats.requestsSubmitted
                      << " runs=" << stats.runsStarted << " passed=" << stats.runsPassed << '\n';
            return 0;
        } catch (const std::exception& error) {
            std::cerr << "[FAIL] " << error.what() << '\n';
            return 1;
        }
    }

    if (!progressPath) {
        if (const char* dir = std::getenv("SEEDDESK_GATE_PROGRESS_DIRECTORY"); dir != nullptr && dir[0] != '\0') {
            progressPath = std::filesystem::path(dir) / "events.jsonl";
        }
    }

    if (listOnly) {
        for (const auto& test : allTests()) {
            const auto key = "sdscheduler::" + test.name;
            if (filter.empty() || key.find(filter) != std::string::npos) {
                std::cout << key << '\n';
            }
        }
        return 0;
    }

    std::vector<const RegisteredTest*> selected;
    for (const auto& test : allTests()) {
        const auto key = "sdscheduler::" + test.name;
        if (!filter.empty() && key.find(filter) == std::string::npos) {
            continue;
        }
        selected.push_back(&test);
    }
    if (selected.empty()) {
        std::cerr << "No tests matched filter '" << filter << "'\n";
        return 1;
    }

    // Where a test may not start bubblewrap inside the sandbox it runs in, exports and fetches run through a stand-in
    // that honours --chdir and runs what follows --, the folder check included, which then compares the host's folder
    // with the held one. So their behaviour is checked in every gate; the tests of the real sandbox need nested ones.
    std::optional<TempDir> passThroughDir;
    std::optional<ScopedExportSandboxBinaryForTest> passThrough;
    if (!nestedSandboxAllowed()) {
        passThroughDir.emplace("pass-through-bwrap");
        const auto stand = passThroughDir->path / "bwrap";
        writeFile(stand, "#!/bin/sh\n"
                         "dir=.\n"
                         "while [ $# -gt 0 ]; do\n"
                         "    case $1 in\n"
                         "        --chdir) dir=$2; shift ;;\n"
                         "        --) shift; break ;;\n"
                         "    esac\n"
                         "    shift\n"
                         "done\n"
                         "cd \"$dir\" || exit 1\n"
                         "exec \"$@\"\n");
        if (chmod(stand.c_str(), 0755) != 0) {
            std::cerr << "Could not make the pass-through bubblewrap executable\n";
            return 1;
        }
        passThrough.emplace(stand.string());
    }

    const std::size_t maxWorkers = std::min(selected.size(), testJobs.value_or(defaultTestJobs()));
    std::size_t ran = selected.size();
    std::size_t passed = 0;
    std::size_t failed = 0;

    if (maxWorkers <= 1) {
        for (const auto* test : selected) {
            const auto key = "sdscheduler::" + test->name;
            writeProgressEvent(progressPath, {{"event", "start"}, {"key", key}, {"check", key}});
            try {
                test->fn();
                ++passed;
                writeProgressEvent(progressPath, {{"event", "finish"}, {"key", key}, {"outcome", "passed"}});
                std::cout << "[PASS] " << key << '\n' << std::flush;
            } catch (const std::exception& error) {
                ++failed;
                writeProgressEvent(progressPath, {{"event", "finish"}, {"key", key}, {"outcome", "failed"}});
                std::cerr << "[FAIL] " << key << ": " << error.what() << '\n' << std::flush;
            }
        }
    } else {
        // Schedule heavy simulation batches first so no single long test forms a tail straggler.
        std::vector<const RegisteredTest*> ordered;
        ordered.reserve(selected.size());
        for (const auto* test : selected) {
            if (test->heavy) {
                ordered.push_back(test);
            }
        }
        for (const auto* test : selected) {
            if (!test->heavy) {
                ordered.push_back(test);
            }
        }

        TempDir logDir("sds-test-runner");
        struct ActiveChild
        {
            std::string key;
            std::filesystem::path logPath;
        };
        std::map<pid_t, ActiveChild> active;
        std::size_t nextIndex = 0;

        const auto reapOne = [&]() {
            int status = 0;
            pid_t donePid = -1;
            do {
                donePid = ::waitpid(-1, &status, 0);
            } while (donePid < 0 && errno == EINTR);
            if (donePid <= 0) {
                return;
            }
            const auto it = active.find(donePid);
            if (it == active.end()) {
                return;
            }
            const auto child = std::move(it->second);
            active.erase(it);
            const bool ok = WIFEXITED(status) && WEXITSTATUS(status) == 0;
            if (ok) {
                ++passed;
                writeProgressEvent(progressPath, {{"event", "finish"}, {"key", child.key}, {"outcome", "passed"}});
                std::cout << "[PASS] " << child.key << '\n' << std::flush;
            } else {
                ++failed;
                writeProgressEvent(progressPath, {{"event", "finish"}, {"key", child.key}, {"outcome", "failed"}});
                std::string details;
                if (std::ifstream in(child.logPath); in) {
                    std::ostringstream buf;
                    buf << in.rdbuf();
                    details = buf.str();
                    while (!details.empty() && (details.back() == '\n' || details.back() == '\r')) {
                        details.pop_back();
                    }
                }
                if (details.empty()) {
                    if (WIFSIGNALED(status)) {
                        details = "terminated by signal " + std::to_string(WTERMSIG(status));
                    } else if (WIFEXITED(status)) {
                        details = "exited with status " + std::to_string(WEXITSTATUS(status));
                    } else {
                        details = "ended abnormally";
                    }
                }
                std::cerr << "[FAIL] " << child.key << ": " << details << '\n' << std::flush;
            }
            std::error_code ec;
            std::filesystem::remove(child.logPath, ec);
        };

        while (nextIndex < ordered.size() || !active.empty()) {
            while (nextIndex < ordered.size() && active.size() < maxWorkers) {
                const auto* test = ordered[nextIndex];
                const auto key = "sdscheduler::" + test->name;
                const auto logPath = logDir.path / ("test-" + std::to_string(nextIndex) + ".log");
                ++nextIndex;
                writeProgressEvent(progressPath, {{"event", "start"}, {"key", key}, {"check", key}});
                std::cout.flush();
                std::cerr.flush();
                const int logFd = ::open(logPath.c_str(), O_WRONLY | O_CREAT | O_TRUNC | O_CLOEXEC, 0600);
                const pid_t pid = ::fork();
                if (pid < 0) {
                    if (logFd >= 0) {
                        ::close(logFd);
                    }
                    // Fallback to in-process execution if fork fails transiently.
                    try {
                        test->fn();
                        ++passed;
                        writeProgressEvent(progressPath, {{"event", "finish"}, {"key", key}, {"outcome", "passed"}});
                        std::cout << "[PASS] " << key << '\n' << std::flush;
                    } catch (const std::exception& error) {
                        ++failed;
                        writeProgressEvent(progressPath, {{"event", "finish"}, {"key", key}, {"outcome", "failed"}});
                        std::cerr << "[FAIL] " << key << ": " << error.what() << '\n' << std::flush;
                    }
                    continue;
                }
                if (pid == 0) {
                    if (logFd >= 0) {
                        ::dup2(logFd, STDOUT_FILENO);
                        ::dup2(logFd, STDERR_FILENO);
                        ::close(logFd);
                    }
                    try {
                        test->fn();
                        std::cout.flush();
                        std::cerr.flush();
                        ::_exit(0);
                    } catch (const std::exception& error) {
                        std::cerr << error.what() << '\n' << std::flush;
                        ::_exit(1);
                    } catch (...) {
                        std::cerr << "unknown exception\n" << std::flush;
                        ::_exit(1);
                    }
                }
                if (logFd >= 0) {
                    ::close(logFd);
                }
                active.emplace(pid, ActiveChild{key, logPath});
            }
            if (!active.empty()) {
                reapOne();
            }
        }
    }

    std::cout << "Summary: " << passed << " passed, " << failed << " failed (of " << ran << ")\n";
    return failed == 0 ? 0 : 1;
}
