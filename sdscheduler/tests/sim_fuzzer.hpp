#pragma once

#include <cstddef>
#include <cstdint>
#include <string>
#include <string_view>

enum class ScenarioMode
{
    PureGeneral,
    PureStarvation,
    PureLocalForeignLoad,
    PureFlapping,
    PurePriorityInversion,
    PureResourceChaos,
    PureReplaceStorm,
    PureProofReuse,
    PureHeteroFleet,
    PureAsyncProbes,
    PureLifecycle,
    PureWorkConservation,
    PureLongVmMix,
    RandomMix,
};

const char* toString(ScenarioMode mode) noexcept;
bool parseScenarioMode(std::string_view name, ScenarioMode& out) noexcept;

struct SimStats
{
    std::uint64_t seed = 0;
    ScenarioMode mode = ScenarioMode::PureGeneral;
    std::string profileSummary;
    std::size_t ticks = 0;
    std::size_t requestsSubmitted = 0;
    std::size_t runsStarted = 0;
    std::size_t runsPassed = 0;
    std::size_t runsFailed = 0;
    std::size_t runsLost = 0;
    std::size_t runsStopped = 0;
    std::size_t extraBuildsStarted = 0;
    std::size_t controlActions = 0;
    std::size_t remoteRunsUnderLocalForeignLoad = 0;
    std::size_t runnerFlaps = 0;
    std::size_t replacedRequests = 0;
    std::size_t targetedStopJobs = 0;
    std::size_t workspacePrepFailures = 0;
    std::size_t proofReuses = 0;
    std::size_t workConservationChecks = 0;
    std::size_t shortJobsBackfilledDuringLongVm = 0;
};

// Runs one deterministic virtual-clock simulation against Service + Scheduler, checking liveness,
// DAG/build-output soundness, workspace-lock exclusivity, capability/localOnly placement, exclusive
// isolation, straggler work-conservation, and failure observability on every tick.
// Throws std::runtime_error naming the seed and violated invariant on failure.
SimStats runSimulationSeed(std::uint64_t seed, bool verbose = false);

// Stress-tests starvation freedom when the first 3 requests carry full-machine CPU, full-machine
// RAM, or exclusive no-history jobs under continuous arrivals and systematic runtime overruns
// (2.5x-4x) or underruns (0.2x).
// Throws std::runtime_error if any of the first 3 requests starves or an invariant fails.
SimStats runContinuousArrivalStarvationSeed(std::uint64_t seed, bool verbose = false);

// Unified composable scenario runner supporting both pure-form adversarial scenarios (PureLocalForeignLoad,
// PureFlapping, PurePriorityInversion, PureResourceChaos, PureReplaceStorm, PureStarvation, PureGeneral) and
// randomly weighted mixtures (RandomMix) whose exact stressor percentages are derived deterministically from `seed`.
SimStats runScenarioSeed(ScenarioMode mode, std::uint64_t seed, bool verbose = false);

// Exercises SDScheduler parsers, validators, torn-file loaders, and Service::answer IPC dispatch across
// randomized adversarial inputs. Throws std::runtime_error on any invariant failure.
void runParserPropertyFuzz(std::uint64_t seed, std::size_t iterations = 400);
