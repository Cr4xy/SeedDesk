#pragma once

#include "src/common.hpp"
#include "src/host.hpp"
#include "third-party/nlohmann/json.hpp"

#include <array>
#include <cstdint>
#include <filesystem>
#include <functional>
#include <map>
#include <optional>
#include <set>
#include <string>
#include <string_view>
#include <unordered_set>
#include <vector>


struct HostProfileMatch
{
    bool supported = false;
    std::string profileId;
    std::string backend = "dpkg";
    std::vector<std::string> buildPackages;
    // need_id -> candidate package names (nullopt = declared gap / unavailable; empty vector = not_applicable).
    std::map<std::string, std::optional<std::vector<std::string>>> needPackages;
};

std::map<std::string, std::string> parseOsRelease(std::string_view text);
HostProfileMatch matchHostProfile(const std::string& requirementsJson,
                                  const std::map<std::string, std::string>& osRelease);
bool validPackageName(std::string_view name, std::string_view backend);
std::string upstreamPackageVersion(std::string_view version, std::string_view backend);
std::vector<std::string> packageQueryCommand(std::string_view backend, const std::vector<std::string>& packages);
std::map<std::string, std::string> parsePackageVersionsOutput(std::string_view output, std::string_view backend,
                                                              const std::unordered_set<std::string>& wanted);
std::map<std::string, std::string> parseAllPackageVersionsOutput(std::string_view output, std::string_view backend);
bool isLocalOnlyDependencyJob(std::string_view jobId, std::string_view kind, std::string_view command);
std::map<std::string, std::string> xserverResourcePaths();
// One location of the distribution's root-owned rustup, run as `argv0` when that is set (a multi-call program
// that is rustup under another name) and under its own name otherwise.
struct RustupCandidate
{
    std::string path;
    std::string argv0;
};
// The compiled list the compiler probe takes its rustup from, in order; it mirrors `config/rustup-selector.json`.
const std::vector<RustupCandidate>& systemRustupCandidates();
// The command that runs `rustupArgs` with the first present candidate of `candidates`, each entry of whose path, from
// `/` on, must be no link, root's, not writable by group or other, and of its kind. Absent when no candidate is
// present; throws, naming the candidate, the entry and the rule, when a present one fails.
std::optional<std::vector<std::string>> resolveRustupCommandFrom(const std::vector<RustupCandidate>& candidates,
                                                                 const std::vector<std::string>& rustupArgs);
// `resolveRustupCommandFrom` of `systemRustupCandidates()`, unless `rustupForTests` names a stand-in, which runs
// under its own name without the walk.
std::optional<std::vector<std::string>> resolveRustupCommand(const std::vector<std::string>& rustupArgs,
                                                             const std::string& rustupForTests = {});
// `SDSCHEDULER_RUSTUP_FOR_TESTS`, which only the offline commands `plan`, `flake-plan` and `dry-submit` read into
// their options. The service never reads it.
std::string rustupForTestsFromEnvironment();
std::string computeFlakeKey(std::string_view jobIdentityJson, std::string_view verdictEnvJson,
                            std::string_view path, std::string_view blobOid);

// Parameters for running a checkout's planning probe (`scripts/sdscheduler_env_probe.py`) in bubblewrap.
struct EnvProbeSandboxSpec
{
    std::string bwrapPath = "/usr/bin/bwrap";
    HeldPlace worktree;
    std::string commonGitDir;
    // Extra Git directories not already inside `worktree` or `commonGitDir`.
    std::vector<std::string> extraGitDirs{};
    std::vector<HeldPlace> assetCheckouts{};
    std::vector<std::string> assetCommonGitDirs{};
    // (hostSourceDir, sandboxDestDir) read-only bind mounts applied after ancestor binds.
    std::vector<std::pair<std::string, std::string>> roBindOverrides{};
    // Existing `<commonGitDir>/seeddesk` entries to hide inside the sandbox (directories masked with tmpfs,
    // non-directories masked with /dev/null); only `vmCache` may re-appear inside one.
    std::vector<std::string> maskedSeeddeskDirs{};
    std::vector<std::string> maskedSeeddeskFiles{};
    std::string vmCache{};
    std::vector<std::string> devices{};
    // Delegated background cgroup paths bound read-write so capability probes see the real delegation.
    std::vector<std::string> cgroupBinds{};
    // Value of SEEDDESK_TEST_WORKER_CGROUP when set in SDScheduler's environment.
    std::optional<std::string> workerCgroupEnv{};
    std::vector<std::string> probeCommand{};
};

std::vector<std::string> envProbeSandboxCommand(const EnvProbeSandboxSpec& spec);

class ScopedEnvProbeSandboxBinaryForTest
{
public:
    explicit ScopedEnvProbeSandboxBinaryForTest(std::string bwrapPath);
    ~ScopedEnvProbeSandboxBinaryForTest();

    ScopedEnvProbeSandboxBinaryForTest(const ScopedEnvProbeSandboxBinaryForTest&) = delete;
    ScopedEnvProbeSandboxBinaryForTest& operator=(const ScopedEnvProbeSandboxBinaryForTest&) = delete;

private:
    std::string previous;
};

// Process-internal test seam invoked between `lstat` and `open` when reading a dirty checkout file.
using DirtyOverlayReadHookForTest = std::function<void(const std::filesystem::path&)>;

class ScopedDirtyOverlayReadHookForTest
{
public:
    explicit ScopedDirtyOverlayReadHookForTest(DirtyOverlayReadHookForTest hook);
    ~ScopedDirtyOverlayReadHookForTest();

    ScopedDirtyOverlayReadHookForTest(const ScopedDirtyOverlayReadHookForTest&) = delete;
    ScopedDirtyOverlayReadHookForTest& operator=(const ScopedDirtyOverlayReadHookForTest&) = delete;

private:
    DirtyOverlayReadHookForTest previous;
};

// One fact that made a job pending, as a person reads it and as the check history records it: `kind` is one of
// new, definition, host-needs, compiler, dependency, file, pulled, canonical or every-job.
struct PendingReason
{
    std::string kind;
    std::string subject{};
    std::string group{};
    std::string change{};
};

struct PlannedJobInfo
{
    std::string id;
    std::string kind;
    std::string key;
    std::string command;
    std::string description;
    std::vector<std::string> dependsOn;
    bool proven = false;
    bool skipHashing = false;
    bool mustRun = false;
    bool localOnly = false;
    std::string hostCondition;
    std::vector<PendingReason> reasons{};
    // A dirty asset repository reaches it: its key describes no commit, and no proof is read or written for it.
    bool unkeyed = false;
    // The verdict environment its key covers (compact JSON).
    std::string environmentJson{};
    bool failedBefore = false;
};

struct PlanSummary
{
    std::string head;
    // Empty for a checkout with no base (canonical).
    std::string base;
    std::vector<ExecutionCheckout> checkouts;
    // Pending jobs in run order: definition order, previously failed jobs and what they depend on first.
    std::vector<PlannedJobInfo> pending;
    std::vector<std::string> proven;
    // Keys of pending and proven jobs; unkeyed jobs have none.
    std::map<std::string, std::string> keys;
    std::map<std::string, std::string> hostConditions;
    std::vector<std::string> unkeyed;
    std::vector<std::string> dirtyRepositories;
    std::string headToolchain;
    std::string baseToolchain;
    // The `keyJobs` of the request: key and environment document (compact JSON) of each, at HEAD.
    std::map<std::string, std::string> namedKeys;
    std::map<std::string, std::string> namedEnvironments;
    // Asset repository apps left out because their jobs could not be read (`skipUnreadableAssetApps`), with why.
    std::vector<std::string> unreadableApps;
    double selectionMilliseconds = 0.0;
};

struct FlakePlanEntry
{
    std::string job;
    std::string kind;
    std::string path;
    std::string blob;
    std::string key;
    std::string environmentJson;
    // The job's definition identity its key covers (compact JSON).
    std::string identityJson{};
};

struct FlakePlanSummary
{
    std::string head;
    // Empty for a checkout with no base, which owes no flake proof.
    std::string base;
    std::vector<std::string> changedFlaggedFiles;
    std::vector<FlakePlanEntry> entries;
    // Whether the merge manager's own repairs decided which changed files are this range's.
    bool repairs = false;
    // The clippy and format checks the changed flagged files name, and every job they depend on with its
    // dependencies.
    std::vector<std::string> lintSelected;
    std::map<std::string, std::vector<std::string>> lintDependencies;
    // The pending lint checks, with the pending jobs they need, in run order, with why each is pending.
    std::vector<std::string> lintJobs;
    PlanSummary lintPlan;
    double selectionMilliseconds = 0.0;
};

// Narrows the changed flagged files to those the merge manager's repairs wrote, given HEAD's files.
using FlakeRepairFilter = std::function<std::vector<std::string>(
    const std::vector<std::string>& changed, const std::map<std::string, std::array<std::string, 2>>& headFiles)>;


struct FlakeTargetSpec
{
    std::string path;
    int run = 1;
    std::string profile{};
    std::string seed{};
};

struct JobSpec
{
    std::string jobId;
    std::string occurrenceId;
    std::vector<std::string> onlyTests{};
    std::vector<std::string> focusTests{};
    std::optional<std::uint64_t> contentionSeed = std::nullopt;
    std::map<std::string, std::string> extraEnv{};
    std::size_t passOrder = 0;
    std::vector<std::string> afterOccurrences{};
    // Flake proof targets (path, run, profile, seed) resolved by SDScheduler from the immutable commit.
    std::vector<FlakeTargetSpec> flakeTargets{};
};

struct SelectionOptions
{
    bool ignoreProofs = false;
    bool selectAll = false;
    // Explicit target job IDs (e.g. `make job ID=...`); empty means standard git-diff selection.
    // Target jobs run without reusing proofs by default, and still record proofs when clean, full, and repeat == 1.
    std::vector<std::string> explicitJobs{};
    // Explicit per-occurrence specifications (e.g. Flake Gate passes sharing one request and its builds).
    std::vector<JobSpec> jobSpecs{};
    // Whether full, clean, non-narrowed jobs may write proofs into proofs.txt.
    bool recordProofs = true;
    // Diagnostic narrowing (`SEEDDESK_TEST_JOB_ONLY`) applied to target jobs (disables proofs & history).
    std::vector<std::string> onlyTests{};
    // Flake Gate narrowing (`SEEDDESK_TEST_JOB_FOCUS`) applied to target jobs (disables proofs & history).
    std::vector<std::string> focusTests{};
    // Repetitions for target jobs (1..1000). Build prerequisites run once.
    std::size_t repeat = 1;
    // Optional lock-contention seed (`SEEDDESK_LOCK_CONTENTION_SEED`); derived per repetition when repeat > 1.
    std::optional<std::uint64_t> contentionSeed = std::nullopt;
    // Optional extra validated environment variables applied to target jobs.
    std::map<std::string, std::string> extraEnv{};
    // Allow dirty working-tree modifications/untracked files (forbids proofs & history, overlays onto sandbox).
    bool dirty = false;
    // A person's runtime build continuing past a known security advisory (`accept_known_advisories`): every item
    // is marked QueueItem::acceptKnownAdvisories and records no proof. Only a request
    // acceptKnownAdvisoriesRefusal admits carries it.
    bool acceptKnownAdvisories = false;
    // The same for a person's runtime build accepting a crate only an unreadable audit set might vouch for
    // (`accept_unreadable_audits`): items are marked QueueItem::acceptUnreadableAudits.
    bool acceptUnreadableAudits = false;
    // Plans HEAD as committed even with uncommitted files beside it (diagnostics, the Flake Gate and tests).
    bool skipCleanCheck = false;
    // Jobs that failed in this environment's previous gate: they and what they depend on run first. This only
    // reorders pending jobs; it never adds, removes or skips one.
    std::vector<std::string> failed{};
    // Jobs whose exact keys and environment documents a plan reports whether or not they are pending.
    std::vector<std::string> keyJobs{};
    // Only these jobs are compared and pending (each with the jobs it depends on); empty means every job.
    std::set<std::string> scope{};
    // A tree (or commit) to read in place of the worktree's HEAD, and of named asset repositories' checked-out
    // commits: what a trial merge wrote, say, whose `keyJobs` keys a gate compares with its own.
    std::string headTree{};
    std::map<std::string, std::string> assetTrees{};
    // Leaves out an asset repository's app whose jobs cannot be read, naming it in the plan, rather than refusing
    // the whole tree: the builder of that repository's other apps asks for it, never a gate.
    bool skipUnreadableAssetApps = false;
    // Local VM cache directory bound to `<sandbox>/tests/vm/cache` when jobs run; empty falls back to the checkout's.
    std::string vmCache{};
    // A stand-in rustup the compiler probe runs instead of the system's (`resolveRustupCommand`); empty means none.
    // Only the offline commands fill it (`rustupForTestsFromEnvironment`); no request maps to it. A probe with it set
    // neither reads nor writes the identity cache.
    std::string rustupForTests{};
};

struct AdHocRunOptions
{
    std::string workdir;
    std::string command;
    std::string kind = "check";
    std::string label = "adhoc";
    // Optional stable workload key (`validCacheName`) opting this ad-hoc run into per-key history (`adhoc:<key>`).
    std::string historyKey{};
    bool dirty = true;
    bool localOnly = false;
    std::int64_t memoryLimitBytes = 0;
    std::int64_t timeLimitSeconds = 0;
    std::string cacheName{};
    std::map<std::string, std::string> extraEnv{};
    std::vector<AssetRepository> assetRepositories{};
    // A commit of the working folder's repository to run instead of what is checked out there: the job's checkout
    // is that commit, with its Git data, and nothing of the working tree is read. Needs a tree SDScheduler plans.
    std::optional<std::string> commit{};
    // Optional validated diagnostic input package (`diagnostic_inputs`) staged read-only for the run.
    std::shared_ptr<const DiagnosticInputPackage> diagnosticInputs{};
};

DiagnosticInputPackage parseDiagnosticInputPackage(const nlohmann::json& doc);
Request makeAdHocRequest(std::uint64_t id, const AdHocRunOptions& options);

// The tree an ad-hoc run's working folder lies in: the nearest folder at or above `workdir` holding a `.git` entry,
// found by descriptor without following links, when it is a tree SDScheduler plans (`PlannedTree::open`) with a
// commit checked out. Nothing otherwise: the folder then runs as plain files, with no Git started in it.
struct AdHocRunTree
{
    PlannedTree tree;
    std::filesystem::path root;
    std::string head;
};
std::optional<AdHocRunTree> adHocRunTree(const std::filesystem::path& workdir);

// With `planOut`, also says why each selected job is pending, as `planPendingJobs` does, from the same selection.
std::vector<QueueItem> getTestsToRun(const std::string& baseCommit, const std::string& path,
                                     const std::vector<AssetRepository>& assetRepositories,
                                     const Proofs& proofs, TestCases* selectedTestCases,
                                     std::vector<ExecutionCheckout>* selectedCheckouts,
                                     const SelectionOptions& options,
                                     std::optional<std::string>* hostRequirementsOut = nullptr,
                                     PlanSummary* planOut = nullptr);

std::vector<QueueItem> getTestsToRun(const std::string& baseCommit, const std::string& path,
                                     const std::vector<AssetRepository>& assetRepositories,
                                     const Proofs& proofs = {}, TestCases* selectedTestCases = nullptr,
                                     std::vector<ExecutionCheckout>* selectedCheckouts = nullptr,
                                     bool ignoreProofs = false, bool selectAll = false,
                                     std::optional<std::string>* hostRequirementsOut = nullptr);

// Selects the Test Jobs of a worktree and its asset repositories against their base commits. Every
// checkout must be clean; the request keeps the commits it found.
// With `planOut`, the plan of exactly the jobs the request queues.
Request makeRequest(std::uint64_t id, std::string worktree, std::string base,
                    std::vector<AssetRepository> assetRepositories, const Proofs& proofs,
                    const SelectionOptions& options, PlanSummary* planOut = nullptr);

Request makeRequest(std::uint64_t id, std::string worktree, std::string base,
                    std::vector<AssetRepository> assetRepositories, const Proofs& proofs,
                    bool ignoreProofs = false, bool selectAll = false);

// Whether a request must run all of its jobs on this machine: the caller asked for it (`local_only`), or it
// exports outputs this machine may install or run (every export not declared evidence-only). A gate runner server
// may verify and decide whether jobs pass, but nothing built there is installed or run here.
bool requestMustStayLocal(const Request& request, bool localOnlyRequested) noexcept;

void pinRequestToLocal(Request& request);

// The machines whose workspaces may hand a request's exported paths over, in the order to try them: only this
// machine's, unless the export is evidence-only, when machines whose jobs completed come first, then the home.
std::vector<std::string> exportSourceRunners(const Request& request);

PlanSummary planPendingJobs(const std::string& baseCommit, const std::string& path,
                            const std::vector<AssetRepository>& assetRepositories,
                            const Proofs& proofs, const SelectionOptions& options);

struct FlakePlanOptions
{
    // The merge manager's repair declaration (`SEEDDESK_GATE_REPAIRS`, a JSON document), when it made one, and
    // the gate base it declared (`SEEDDESK_GATE_BASE_OID`); a declaration that names another range is refused.
    std::optional<nlohmann::json> repairs{};
    std::string gateBase{};
    // Ordering of the lint checks' pending jobs, as a gate's.
    std::vector<std::string> failed{};
    std::string vmCache{};
    // As `SelectionOptions::rustupForTests`.
    std::string rustupForTests{};
};

// What the Flake Gate owes for the worktree's HEAD against its base: one proof per test job and changed
// flagged file it names, with each proof's key, record and standing, and the lint checks to run first.
FlakePlanSummary planFlakeGate(const std::string& baseCommit, const std::string& path,
                               const std::vector<AssetRepository>& assetRepositories,
                               const FlakePlanOptions& options, const Proofs& proofs = {});

