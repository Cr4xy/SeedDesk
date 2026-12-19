#include "tests/sim_fuzzer.hpp"

#include <atomic>
#include <chrono>
#include <csignal>
#include <cstdint>
#include <cstdio>
#include <fstream>
#include <iostream>
#include <mutex>
#include <optional>
#include <streambuf>
#include <string>
#include <string_view>
#include <thread>
#include <vector>

namespace {

std::atomic<bool> stopRequested{false};

void handleSignal(int)
{
    stopRequested.store(true, std::memory_order_relaxed);
}

// Deterministic mapping used by the multi-seed soak:
// 50% pure adversarial scenarios (even seeds rotating across all 11),
// 50% randomly weighted RandomMix combinations (odd seeds).
ScenarioMode soakModeForSeed(std::uint64_t seed) noexcept
{
    if ((seed % 2) == 0) {
        static constexpr ScenarioMode pureModes[11] = {
            ScenarioMode::PureGeneral,
            ScenarioMode::PureStarvation,
            ScenarioMode::PureLocalForeignLoad,
            ScenarioMode::PureFlapping,
            ScenarioMode::PurePriorityInversion,
            ScenarioMode::PureResourceChaos,
            ScenarioMode::PureReplaceStorm,
            ScenarioMode::PureProofReuse,
            ScenarioMode::PureHeteroFleet,
            ScenarioMode::PureAsyncProbes,
            ScenarioMode::PureLifecycle,
        };
        return pureModes[(seed / 2) % 11];
    }
    return ScenarioMode::RandomMix;
}

class NullStreamBuf final : public std::streambuf
{
protected:
    int_type overflow(int_type ch) override { return traits_type::not_eof(ch); }
    std::streamsize xsputn(const char*, std::streamsize count) override { return count; }
};

void usage()
{
    std::cerr << "Usage: SDScheduler-sim-soak [--duration <sec>] [--seeds <N>] [--seed <S>] "
                 "[--start-seed <S>] [--scenario <name>] [--threads <T>] [--parser-every <K>] [--verbose]\n";
}

}

int main(int argc, char** argv)
{
    double durationSec = 60.0;
    std::uint64_t maxSeeds = 0; // 0 => bounded by durationSec
    bool singleSeedMode = false;
    std::uint64_t singleSeed = 1;
    std::uint64_t startSeed = 1;
    std::optional<ScenarioMode> forcedScenario;
    std::size_t threads = std::max<std::size_t>(1, std::min<std::size_t>(std::thread::hardware_concurrency(), 8));
    std::uint64_t parserEvery = 50;
    bool verbose = false;

    for (int i = 1; i < argc; ++i) {
        const std::string_view arg(argv[i]);
        auto nextVal = [&](const char* name) -> std::string {
            if (i + 1 >= argc) {
                std::cerr << "Missing value for " << name << '\n';
                std::exit(2);
            }
            return argv[++i];
        };
        if (arg == "--duration") {
            durationSec = std::stod(nextVal("--duration"));
        } else if (arg == "--seeds") {
            maxSeeds = std::stoull(nextVal("--seeds"));
        } else if (arg == "--seed") {
            singleSeedMode = true;
            singleSeed = std::stoull(nextVal("--seed"));
        } else if (arg == "--start-seed") {
            startSeed = std::stoull(nextVal("--start-seed"));
        } else if (arg == "--scenario") {
            const auto name = nextVal("--scenario");
            ScenarioMode parsed{};
            if (!parseScenarioMode(name, parsed)) {
                std::cerr << "Unknown scenario '" << name << "'\n";
                return 2;
            }
            forcedScenario = parsed;
        } else if (arg == "--threads") {
            threads = std::max<std::size_t>(1, std::stoull(nextVal("--threads")));
        } else if (arg == "--parser-every") {
            parserEvery = std::stoull(nextVal("--parser-every"));
        } else if (arg == "--verbose") {
            verbose = true;
        } else if (arg == "-h" || arg == "--help") {
            usage();
            return 0;
        } else {
            usage();
            return 2;
        }
    }

    if (singleSeedMode) {
        const ScenarioMode mode = forcedScenario.value_or(soakModeForSeed(singleSeed));
        std::cout << "Running simulation seed=" << singleSeed << " scenario=" << toString(mode) << '\n' << std::flush;
        try {
            const auto stats = runScenarioSeed(mode, singleSeed, verbose);
            std::cout << "PASS seed=" << stats.seed << " scenario=" << toString(stats.mode)
                      << " ticks=" << stats.ticks << " reqs=" << stats.requestsSubmitted
                      << " started=" << stats.runsStarted << " passed=" << stats.runsPassed
                      << " failed=" << stats.runsFailed << " lost=" << stats.runsLost
                      << " stopped=" << stats.runsStopped << " extra=" << stats.extraBuildsStarted
                      << " controls=" << stats.controlActions;
            if (!stats.profileSummary.empty()) {
                std::cout << " [" << stats.profileSummary << "]";
            }
            std::cout << '\n';
            return 0;
        } catch (const std::exception& error) {
            std::cerr << "FAIL seed=" << singleSeed << " scenario=" << toString(mode) << ": "
                      << error.what() << '\n';
            return 1;
        }
    }

    std::signal(SIGINT, handleSignal);
    std::signal(SIGTERM, handleSignal);

    const auto t0 = std::chrono::steady_clock::now();
    const auto deadline = t0 + std::chrono::duration_cast<std::chrono::steady_clock::duration>(
                                   std::chrono::duration<double>(durationSec));

    std::atomic<std::uint64_t> nextSeed{startSeed};
    std::atomic<std::uint64_t> completedSeeds{0};
    std::atomic<std::uint64_t> totalReqs{0};
    std::atomic<std::uint64_t> totalRuns{0};
    std::atomic<std::uint64_t> totalLost{0};
    std::atomic<std::uint64_t> totalExtra{0};
    std::atomic<std::uint64_t> totalControls{0};
    std::atomic<bool> failed{false};
    std::mutex printMutex;
    std::mutex failMutex;
    std::string failureMessage;
    std::uint64_t failedSeed = 0;
    ScenarioMode failedMode = ScenarioMode::RandomMix;

    std::cout << "Starting SDScheduler deterministic simulation soak: threads=" << threads
              << " duration=" << durationSec << "s start_seed=" << startSeed
              << " scenario=" << (forcedScenario ? toString(*forcedScenario) : "all+random-mix")
              << (maxSeeds > 0 ? (" max_seeds=" + std::to_string(maxSeeds)) : "")
              << " (replay any seed: ./scripts/sdscheduler-stress.sh --sim-seed <S>)\n"
              << std::flush;

    // Stateless streambuf avoids std::filebuf buffer races across concurrent worker threads.
    NullStreamBuf nullBuf;
    std::streambuf* savedCout = nullptr;
    std::streambuf* savedCerr = nullptr;
    if (!verbose) {
        savedCout = std::cout.rdbuf(&nullBuf);
        savedCerr = std::cerr.rdbuf(&nullBuf);
    }

    std::vector<std::thread> workers;
    workers.reserve(threads);
    for (std::size_t w = 0; w < threads; ++w) {
        workers.emplace_back([&] {
            while (!stopRequested.load(std::memory_order_relaxed) && !failed.load(std::memory_order_relaxed)) {
                if (maxSeeds == 0 && std::chrono::steady_clock::now() >= deadline) {
                    break;
                }
                const auto seed = nextSeed.fetch_add(1, std::memory_order_relaxed);
                if (maxSeeds > 0 && seed >= startSeed + maxSeeds) {
                    break;
                }
                const ScenarioMode mode = forcedScenario.value_or(soakModeForSeed(seed));
                {
                    const std::lock_guard lock(printMutex);
                    std::fprintf(stdout, "[sim-start] seed=%llu scenario=%s\n",
                                 static_cast<unsigned long long>(seed), toString(mode));
                    std::fflush(stdout);
                }
                try {
                    const auto st = runScenarioSeed(mode, seed, false);
                    completedSeeds.fetch_add(1, std::memory_order_relaxed);
                    totalReqs.fetch_add(st.requestsSubmitted, std::memory_order_relaxed);
                    totalRuns.fetch_add(st.runsStarted, std::memory_order_relaxed);
                    totalLost.fetch_add(st.runsLost, std::memory_order_relaxed);
                    totalExtra.fetch_add(st.extraBuildsStarted, std::memory_order_relaxed);
                    totalControls.fetch_add(st.controlActions, std::memory_order_relaxed);
                    if (parserEvery > 0 && (seed % parserEvery) == 0) {
                        runParserPropertyFuzz(seed, 120);
                    }
                } catch (const std::exception& error) {
                    failed.store(true, std::memory_order_relaxed);
                    const std::lock_guard lock(failMutex);
                    if (failureMessage.empty()) {
                        failureMessage = error.what();
                        failedSeed = seed;
                        failedMode = mode;
                    }
                    break;
                }
            }
        });
    }

    auto lastReport = t0;
    while (!stopRequested.load(std::memory_order_relaxed) && !failed.load(std::memory_order_relaxed)) {
        const auto now = std::chrono::steady_clock::now();
        if (maxSeeds == 0 && now >= deadline) {
            break;
        }
        if (maxSeeds > 0 && completedSeeds.load(std::memory_order_relaxed) >= maxSeeds) {
            break;
        }
        if (now - lastReport >= std::chrono::seconds(5)) {
            const double elapsed = std::chrono::duration<double>(now - t0).count();
            const auto seedsDone = completedSeeds.load(std::memory_order_relaxed);
            {
                const std::lock_guard lock(printMutex);
                std::fprintf(stdout,
                             "[T+%ds] seeds=%llu (%d/s) reqs=%llu runs=%llu extra=%llu lost=%llu controls=%llu violations=0\n",
                             static_cast<int>(elapsed), static_cast<unsigned long long>(seedsDone),
                             static_cast<int>(seedsDone / std::max(0.1, elapsed)),
                             static_cast<unsigned long long>(totalReqs.load(std::memory_order_relaxed)),
                             static_cast<unsigned long long>(totalRuns.load(std::memory_order_relaxed)),
                             static_cast<unsigned long long>(totalExtra.load(std::memory_order_relaxed)),
                             static_cast<unsigned long long>(totalLost.load(std::memory_order_relaxed)),
                             static_cast<unsigned long long>(totalControls.load(std::memory_order_relaxed)));
                std::fflush(stdout);
            }
            lastReport = now;
        }
        std::this_thread::sleep_for(std::chrono::milliseconds(100));
    }

    for (auto& t : workers) {
        t.join();
    }
    if (savedCout) {
        std::cout.rdbuf(savedCout);
    }
    if (savedCerr) {
        std::cerr.rdbuf(savedCerr);
    }

    const double elapsed = std::chrono::duration<double>(std::chrono::steady_clock::now() - t0).count();
    const auto seedsDone = completedSeeds.load();
    const auto lastSeedStarted = nextSeed.load() > startSeed ? nextSeed.load() - 1 : startSeed;
    if (failed.load(std::memory_order_relaxed)) {
        std::cerr << "\nINVARIANT VIOLATION FOUND on seed=" << failedSeed
                  << " (scenario=" << toString(failedMode) << ") after " << seedsDone << " seeds ("
                  << elapsed << "s):\n  " << failureMessage
                  << "\nReplay: ./scripts/sdscheduler-stress.sh --sim-seed " << failedSeed;
        if (forcedScenario) {
            std::cerr << " --scenario " << toString(*forcedScenario);
        }
        std::cerr << '\n';
        return 1;
    }

    std::cout << "\nSimulation soak COMPLETE: " << seedsDone << " seeds (range " << startSeed
              << ".." << lastSeedStarted << ") in " << elapsed << "s"
              << " | reqs=" << totalReqs.load() << " runs=" << totalRuns.load()
              << " extra=" << totalExtra.load() << " lost=" << totalLost.load()
              << " controls=" << totalControls.load() << " | 0 violations\n";
    return 0;
}
