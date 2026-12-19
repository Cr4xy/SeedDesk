#include "src/common.hpp"
#include "src/config.hpp"
#include "src/host.hpp"
#include "src/selection.hpp"
#include "src/service.hpp"
#include "src/storage.hpp"
#include "third-party/nlohmann/json.hpp"

#include <algorithm>
#include <array>
#include <cerrno>
#include <chrono>
#include <ctime>
#include <fcntl.h>
#include <filesystem>
#include <functional>
#include <iomanip>
#include <iostream>
#include <optional>
#include <poll.h>
#include <stdexcept>
#include <string>
#include <sys/inotify.h>
#include <system_error>
#include <unistd.h>
#include <utility>
#include <vector>

namespace {

// What a submit would queue, worked out here from the checkouts, the proofs and the history, without the service.
int dryRun(const Config& config, const std::string& worktree, const std::string& base,
           std::vector<AssetRepository> repositories, const SelectionOptions& selectionOptions)
{
    const auto proofs = loadProofs(config.proofPath.string());
    auto opts = selectionOptions;
    if (opts.vmCache.empty()) {
        opts.vmCache = config.local.vmCache;
    }
    auto request = makeRequest(0, worktree, base, std::move(repositories), proofs, opts);
    loadHistory(config.historyPath, request.testCases);

    std::size_t runs = 0;
    std::size_t proven = 0;
    std::size_t unknown = 0;
    double duration = 0;
    std::int64_t ramPeak = 0;
    std::int64_t disk = 0;
    std::cout << request.queue.size() << " jobs selected for " << worktree
              << (selectionOptions.selectAll ? " (all jobs)" :
                  !selectionOptions.explicitJobs.empty() ? " (explicit jobs)" :
                  " against " + base) << '\n';
    for (const auto& item : request.queue) {
        std::cout << "  ";
        if (item.allowProofReuse && item.onlyTests.empty() && item.focusTests.empty() &&
            proofs.count(item.jobKey)) {
            ++proven;
            std::cout << "proven   " << item.effectiveId() << '\n';
            continue;
        }
        ++runs;
        std::cout << "runs     " << item.effectiveId();
        if (const auto estimate = estimateDemand(request.testCases.at(item.testCaseId), "local")) {
            duration += estimate->duration_seconds;
            ramPeak = std::max(ramPeak, estimate->ram_peak);
            disk += estimate->disk_peak.value_or(0);
            std::cout << "  " << formatSeconds(estimate->duration_seconds) << ", CPU " << std::fixed
                      << std::setprecision(1) << estimate->cpu_avg << " cores, RAM peak "
                      << formatBytes(static_cast<double>(estimate->ram_peak));
            if (estimate->disk_peak) {
                std::cout << ", disk " << formatBytes(static_cast<double>(*estimate->disk_peak));
            }
        } else {
            ++unknown;
            std::cout << "  no history";
        }
        std::cout << '\n';
    }
    std::cout << runs << " would run, " << proven << " are covered by proofs";
    if (runs > unknown) {
        std::cout << ". Of those with history: " << formatSeconds(duration) << " of run time one after another, "
                  << "largest RAM peak " << formatBytes(static_cast<double>(ramPeak)) << ", disk "
                  << formatBytes(static_cast<double>(disk)) << " if all ran at once";
    }
    if (unknown) {
        std::cout << ". " << unknown << " have no history and run alone on an idle machine";
    }
    std::cout << ".\nSelection took " << std::fixed << std::setprecision(0) << request.selectionMilliseconds
              << " ms. Nothing was queued.\n";
    return 0;
}

void appendCommaSeparated(std::vector<std::string>& out, std::string_view raw)
{
    std::size_t pos = 0;
    while (pos <= raw.size()) {
        const auto comma = raw.find(',', pos);
        const auto part = raw.substr(pos, comma == std::string_view::npos ? std::string_view::npos : comma - pos);
        if (!part.empty()) {
            out.emplace_back(part);
        }
        if (comma == std::string_view::npos) {
            break;
        }
        pos = comma + 1;
    }
}

std::string formatPriorityJson(const nlohmann::json& value)
{
    if (const auto key = parsePriorityKeyJson(value)) {
        return formatPriorityKey(*key);
    }
    return "0";
}

std::optional<nlohmann::json> sendRpcOrFail(const Config& config, const nlohmann::json& message,
                                            const std::function<void(const nlohmann::json&)>& progress = {})
{
    const auto reply = ask(config, message, progress);
    if (!reply) {
        std::cerr << notRunningMessage(config) << '\n';
        return std::nullopt;
    }
    if (reply->contains("error")) {
        std::cerr << reply->at("error").get<std::string>() << '\n';
        return std::nullopt;
    }
    return reply;
}

std::optional<AssetRepository> parseAssetFlag(const std::string& value)
{
    const auto equals = value.find('=');
    if (equals == std::string::npos || equals == 0 || equals + 1 == value.size()) {
        std::cerr << "--asset takes name=path or name=path@base, where base is a full commit\n";
        return std::nullopt;
    }
    auto path = value.substr(equals + 1);
    std::optional<std::string> base;
    if (const auto at = path.rfind('@'); at != std::string::npos && isFullCommit(path.substr(at + 1))) {
        base = path.substr(at + 1);
        path.erase(at);
    }
    return AssetRepository{value.substr(0, equals), absolutePath(path), std::move(base)};
}

nlohmann::json assetsToJson(const std::vector<AssetRepository>& assets)
{
    auto out = nlohmann::json::array();
    for (const auto& asset : assets) {
        nlohmann::json entry{{"name", asset.name},
                             {"checkout", asset.checkout},
                             {"base", asset.base ? nlohmann::json(*asset.base) : nlohmann::json(nullptr)}};
        if (asset.commit) {
            entry["commit"] = *asset.commit;
        }
        out.push_back(std::move(entry));
    }
    return out;
}

struct CommonRequestFlags
{
    bool localOnly = false;
    std::vector<std::string> exportPaths;
    std::string exportDir;
    std::map<std::string, std::string> extraEnv;
    std::optional<std::string> queueName;
    std::optional<PriorityKey> priority;
    std::optional<std::string> replaceKey;
    std::vector<AssetRepository> assets;
};

enum class FlagParse { NotMatched, Matched, Error };

FlagParse parseCommonRequestFlag(const std::vector<std::string>& args, std::size_t& i, CommonRequestFlags& out)
{
    const auto& arg = args[i];
    if (arg == "--local-only") {
        out.localOnly = true;
        return FlagParse::Matched;
    }
    if (arg == "--export" && i + 1 < args.size()) {
        const auto& rel = args[++i];
        if (!validExportPath(rel)) {
            std::cerr << "--export expects target, .artifacts or a path below one of them (e.g. target/release/seeddesk)\n";
            return FlagParse::Error;
        }
        out.exportPaths.push_back(rel);
        return FlagParse::Matched;
    }
    if (arg == "--export-dir" && i + 1 < args.size()) {
        out.exportDir = absolutePath(args[++i]);
        return FlagParse::Matched;
    }
    if (arg == "--env" && i + 1 < args.size()) {
        const auto& kv = args[++i];
        const auto eq = kv.find('=');
        if (eq == std::string::npos || eq == 0 || !validExtraEnvName(std::string_view(kv).substr(0, eq))) {
            std::cerr << "--env expects KEY=VALUE with a valid non-reserved variable name\n";
            return FlagParse::Error;
        }
        out.extraEnv[kv.substr(0, eq)] = kv.substr(eq + 1);
        return FlagParse::Matched;
    }
    if (arg == "--queue" && i + 1 < args.size()) {
        out.queueName = args[++i];
        return FlagParse::Matched;
    }
    if (arg == "--priority" && i + 1 < args.size()) {
        out.priority = parsePriorityKey(args[++i]);
        if (!out.priority) {
            std::cerr << "--priority takes an integer or comma-separated tuple of integers (higher runs first, 0 is the default)\n";
            return FlagParse::Error;
        }
        return FlagParse::Matched;
    }
    if (arg == "--replace-key" && i + 1 < args.size()) {
        out.replaceKey = args[++i];
        return FlagParse::Matched;
    }
    if (arg == "--asset" && i + 1 < args.size()) {
        auto parsed = parseAssetFlag(args[++i]);
        if (!parsed) {
            return FlagParse::Error;
        }
        out.assets.push_back(std::move(*parsed));
        return FlagParse::Matched;
    }
    return FlagParse::NotMatched;
}

void applyCommonRequestFlags(nlohmann::json& message, const CommonRequestFlags& flags, bool alwaysSetLocalOnly)
{
    message["assets"] = assetsToJson(flags.assets);
    if (!flags.exportPaths.empty()) {
        message["export_paths"] = flags.exportPaths;
        message["export_dir"] = flags.exportDir;
    }
    if (alwaysSetLocalOnly || flags.localOnly) {
        message["local_only"] = flags.localOnly;
    }
    if (!flags.extraEnv.empty()) {
        message["env"] = flags.extraEnv;
    }
    if (flags.priority) {
        message["priority"] = priorityKeyToJson(*flags.priority);
    }
    if (flags.queueName) {
        message["queue"] = *flags.queueName;
    }
    if (flags.replaceKey) {
        message["replace_key"] = *flags.replaceKey;
    }
}

// What a gate of the worktree would find pending, worked out here from the checkouts and the proof store without
// the service, as the `plan` request's JSON reply.
int planCommand(const Config& config, const std::vector<std::string>& args)
{
    std::string worktree;
    nlohmann::json message{{"command", "plan"}, {"base", ""}};
    std::vector<AssetRepository> repositories;
    bool environments = false;
    for (std::size_t i = 1; i < args.size(); ++i) {
        const auto& arg = args[i];
        if (arg == "--base" && i + 1 < args.size()) {
            message["base"] = args[++i];
        } else if (arg == "--failed" && i + 1 < args.size()) {
            std::vector<std::string> failed;
            appendCommaSeparated(failed, args[++i]);
            message["failed"] = failed;
        } else if (arg == "--dirty") {
            message["dirty"] = true;
        } else if (arg == "--ignore-proofs") {
            message["ignore_proofs"] = true;
        } else if (arg == "--all") {
            message["all"] = true;
        } else if (arg == "--environments") {
            environments = true;
        } else if (arg == "--key-jobs" && i + 1 < args.size()) {
            std::vector<std::string> named;
            appendCommaSeparated(named, args[++i]);
            message["key_jobs"] = named;
        } else if (arg == "--head-tree" && i + 1 < args.size()) {
            message["head_tree"] = args[++i];
        } else if (arg == "--asset-tree" && i + 1 < args.size()) {
            const auto& value = args[++i];
            const auto equals = value.find('=');
            if (equals == std::string::npos || equals == 0 || equals + 1 == value.size()) {
                std::cerr << "--asset-tree takes name=tree\n";
                return 2;
            }
            message["asset_trees"][value.substr(0, equals)] = value.substr(equals + 1);
        } else if (arg == "--skip-clean-check") {
            // Plans HEAD as committed even with uncommitted files beside it (diagnostics and tests only).
            message["skip_clean_check"] = true;
        } else if (arg == "--skip-unreadable-apps") {
            // Leaves out an asset repository's app whose jobs cannot be read, naming it (the app builder).
            message["skip_unreadable_apps"] = true;
        } else if (arg == "--asset" && i + 1 < args.size()) {
            auto parsed = parseAssetFlag(args[++i]);
            if (!parsed) {
                return 2;
            }
            repositories.push_back(std::move(*parsed));
        } else if (worktree.empty() && !arg.empty() && arg.front() != '-') {
            worktree = arg;
        } else {
            std::cerr << "Unexpected argument " << arg << '\n';
            return 2;
        }
    }
    if (worktree.empty()) {
        std::cerr << "Usage: SDScheduler plan <worktree> [--base <commit>] [--failed <id,...>] [--dirty] "
                     "[--ignore-proofs] [--all] [--environments] [--asset name=path[@base] ...]\n";
        return 2;
    }
    const auto proofs = loadProofs(config.proofPath.string());
    auto options = planQueryOptions(message);
    options.vmCache = config.local.vmCache;
    options.rustupForTests = rustupForTestsFromEnvironment();
    const auto summary = planPendingJobs(message.at("base").get<std::string>(), absolutePath(worktree),
                                         repositories, proofs, options);
    std::cout << planSummaryToJson(summary, environments).dump(-1, ' ', true) << '\n';
    return 0;
}

// What the Flake Gate of the worktree owes against --base, worked out here without the service, as the
// `flake-plan` reply. The merge manager's repair declaration is read from the environment its gate received.
int flakePlanCommand(const Config& config, const std::vector<std::string>& args)
{
    std::string worktree;
    std::string base;
    FlakePlanOptions options;
    std::vector<AssetRepository> repositories;
    for (std::size_t i = 1; i < args.size(); ++i) {
        const auto& arg = args[i];
        if (arg == "--base" && i + 1 < args.size()) {
            base = args[++i];
        } else if (arg == "--failed" && i + 1 < args.size()) {
            appendCommaSeparated(options.failed, args[++i]);
        } else if (arg == "--asset" && i + 1 < args.size()) {
            auto parsed = parseAssetFlag(args[++i]);
            if (!parsed) {
                return 2;
            }
            repositories.push_back(std::move(*parsed));
        } else if (worktree.empty() && !arg.empty() && arg.front() != '-') {
            worktree = arg;
        } else {
            std::cerr << "Unexpected argument " << arg << '\n';
            return 2;
        }
    }
    if (worktree.empty()) {
        std::cerr << "Usage: SDScheduler flake-plan <worktree> [--base <commit>] [--failed <id,...>] "
                     "[--asset name=path[@base] ...]\n";
        return 2;
    }
    if (const char* declared = std::getenv("SEEDDESK_GATE_REPAIRS"); declared != nullptr) {
        options.repairs = nlohmann::json::parse(declared);
    }
    if (const char* gateBase = std::getenv("SEEDDESK_GATE_BASE_OID"); gateBase != nullptr) {
        options.gateBase = gateBase;
    }
    const auto proofs = loadProofs(config.proofPath.string());
    const ProofLines flakes(flakeProofPath(config.proofPath));
    options.vmCache = config.local.vmCache;
    options.rustupForTests = rustupForTestsFromEnvironment();
    const auto summary = planFlakeGate(base, absolutePath(worktree), repositories, options, proofs);
    std::cout << flakePlanToJson(summary, &flakes).dump(-1, ' ', true) << '\n';
    return 0;
}

// What a `submit` message (read as JSON from standard input) would queue, selected exactly as the service selects
// it from the checkouts and the proofs, printed as JSON; nothing is queued and no service is asked.
int drySubmitCommand(const Config& config)
{
    const auto message = nlohmann::json::parse(std::cin);
    SelectionOptions selOpts;
    if (const auto refusal = parseSubmitSelection(message, selOpts)) {
        std::cerr << *refusal << '\n';
        return 2;
    }
    selOpts.vmCache = config.local.vmCache;
    selOpts.rustupForTests = rustupForTestsFromEnvironment();
    const auto proofs = loadProofs(config.proofPath.string());
    const bool reportPlan = (message.contains("mode") && message["mode"].is_string() &&
                             message["mode"].get<std::string>() == "pending") ||
        (message.contains("report_plan") && message["report_plan"].is_boolean() && message["report_plan"].get<bool>());
    std::optional<PlanSummary> plan;
    if (reportPlan) {
        plan.emplace();
    }
    const auto request = makeRequest(0, absolutePath(message.at("worktree").get<std::string>()),
                                     message.value("base", std::string{}), parseAssetsField(message), proofs, selOpts,
                                     plan ? &*plan : nullptr);
    const auto requirement = [](DependencyRequirement value) {
        switch (value) {
        case DependencyRequirement::ProofOrSuccess:
            return "proof_or_success";
        case DependencyRequirement::Success:
            return "success";
        case DependencyRequirement::LocalBuildOutput:
            return "local_build_output";
        }
        return "success";
    };
    auto queue = nlohmann::json::array();
    for (const auto& item : request.queue) {
        auto dependencies = nlohmann::json::array();
        for (const auto& dependency : item.dependencies) {
            dependencies.push_back({{"key", formatJobKey(dependency.jobKey)},
                                    {"requirement", requirement(dependency.requirement)}});
        }
        auto targets = nlohmann::json::array();
        for (const auto& target : item.flakeTargets) {
            targets.push_back({{"key", target.key}, {"path", target.path}, {"blob", target.blob},
                               {"run", target.run}, {"profile", target.profile}, {"seed", target.seed},
                               {"environment", target.verdictEnvJson.empty() ? nlohmann::json(nullptr)
                                                                             : nlohmann::json::parse(target.verdictEnvJson)}});
        }
        queue.push_back({
            {"occurrence", item.effectiveId()},
            {"job", item.testCaseId},
            {"key", formatJobKey(item.jobKey)},
            {"allow_proof_reuse", item.allowProofReuse},
            {"proven", item.allowProofReuse && proofs.count(item.jobKey) != 0},
            {"record_proof", item.recordProof},
            {"dirty", item.dirtyRun},
            {"dependencies", std::move(dependencies)},
            {"flake_targets", std::move(targets)},
            {"only", item.onlyTests},
            {"focus", item.focusTests},
            {"contention_seed", item.contentionSeed ? nlohmann::json(*item.contentionSeed) : nlohmann::json(nullptr)},
            {"pass", item.passOrder},
            {"env", item.extraEnv},
        });
    }
    auto cases = nlohmann::json::object();
    for (const auto& [id, testCase] : request.testCases) {
        cases[id] = {{"kind", testCase.kind}, {"command", testCase.command},
                     {"key", testCase.jobKeyHex.empty() ? nlohmann::json(nullptr) : nlohmann::json(testCase.jobKeyHex)},
                     {"environment", testCase.environmentDocJson.empty() ? nlohmann::json(nullptr)
                                                                         : nlohmann::json::parse(testCase.environmentDocJson)}};
    }
    auto checkouts = nlohmann::json::array();
    for (const auto& checkout : request.checkouts) {
        checkouts.push_back({{"path", checkout.path}, {"head", checkout.head}, {"name", checkout.name},
                             {"dirty", checkout.dirty}});
    }
    nlohmann::json reply{{"done", true}, {"base", request.base}, {"queue", std::move(queue)},
                         {"test_cases", std::move(cases)}, {"checkouts", std::move(checkouts)},
                         {"dirty_overlays", [&] {
                              auto names = nlohmann::json::array();
                              for (const auto& [name, overlay] : *request.dirtyOverlays) {
                                  names.push_back(name);
                              }
                              return names;
                          }()}};
    if (plan) {
        reply["plan"] = planSummaryToJson(*plan, message.value("environments", false));
    }
    std::cout << reply.dump(-1, ' ', true) << '\n';
    return 0;
}

// Reads/records proofs directly in proofs.txt (--proof-store), proofs_flake.txt, and shared
// first-build proofs without the service.
// Normally the service records every gate's passes; this subcommand exists for maintenance and test
// fixtures standing in for the service.
int proofsCommand(const Config& config, const std::vector<std::string>& args)
{
    if (args.size() != 2) {
        std::cerr << "Usage: SDScheduler proofs status|flake-status|record-job|record-flake-pass|fail-flake|"
                     "acceptance|accept-repository|first-build|record-first-build|sign-off-flake|sign-off-flake-run "
                     "< document.json\n";
        return 2;
    }
    const auto document = nlohmann::json::parse(std::cin);
    const ProofLines jobs(config.proofPath);
    const ProofLines flakes(flakeProofPath(config.proofPath));
    const ProofStore store(config.sharedProofDir);
    constexpr auto required = static_cast<std::size_t>(ProofStore::flakeRequiredRuns);
    const auto& operation = args[1];
    const auto text = [&](const char* name) { return document.at(name).get<std::string>(); };
    const auto refuseAcceptance = [&]() {
        if (const auto refusal = ProofStore::acceptanceRefusal(text("seeddesk"), text("repository"), text("commit"))) {
            throw std::invalid_argument(*refusal);
        }
    };
    nlohmann::json reply{{"done", true}};
    if (operation == "status") {
        const auto held = loadProofs(config.proofPath.string());
        auto proven = nlohmann::json::object();
        for (const auto& key : document.at("keys")) {
            const auto parsed = parseJobKey(key.get<std::string>());
            proven[key.get<std::string>()] = parsed && held.count(*parsed) != 0;
        }
        reply["proven"] = std::move(proven);
    } else if (operation == "flake-status") {
        auto passes = nlohmann::json::object();
        for (const auto& key : document.at("keys")) {
            passes[key.get<std::string>()] = flakes.count(key.get<std::string>());
        }
        reply["passes"] = std::move(passes);
    } else if (operation == "record-job") {
        const auto key = text("key");
        const auto parsed = parseJobKey(key);
        if (!parsed || !ProofStore::isHexKey(key)) {
            throw std::invalid_argument("Invalid proof key: " + key);
        }
        const bool held = loadProofs(config.proofPath.string()).count(*parsed) != 0;
        if (!held) {
            jobs.append(key);
        }
        reply["recorded"] = !held;
    } else if (operation == "record-flake-pass" || operation == "sign-off-flake-run") {
        const auto appended = flakes.append(text("key"), 1, required);
        reply[operation == "record-flake-pass" ? "recorded" : "signed_off"] = appended.added > 0;
        reply["passes"] = appended.held;
    } else if (operation == "sign-off-flake") {
        const auto appended = flakes.append(text("key"), required, required);
        reply["signed_off"] = appended.added > 0;
        reply["passes"] = appended.held;
    } else if (operation == "fail-flake") {
        reply["removed"] = flakes.removeAll(text("key"));
    } else if (operation == "acceptance") {
        refuseAcceptance();
        const auto held = loadProofs(config.proofPath.string());
        auto accepted = nlohmann::json::array();
        for (const auto& app : document.value("apps", nlohmann::json::array())) {
            const auto key = parseJobKey(
                ProofStore::acceptanceKey(text("seeddesk"), text("repository"), text("commit"), app.get<std::string>()));
            if (key && held.count(*key) != 0) {
                accepted.push_back(app);
            }
        }
        reply["accepted_apps"] = std::move(accepted);
    } else if (operation == "accept-repository") {
        refuseAcceptance();
        const auto held = loadProofs(config.proofPath.string());
        std::size_t recorded = 0;
        for (const auto& app : document.at("apps")) {
            const auto key =
                ProofStore::acceptanceKey(text("seeddesk"), text("repository"), text("commit"), app.get<std::string>());
            if (const auto parsed = parseJobKey(key); parsed && held.count(*parsed) == 0) {
                jobs.append(key);
                ++recorded;
            }
        }
        reply["recorded"] = recorded;
    } else if (operation == "first-build") {
        const auto record = store.readFirstBuild(text("repository"), text("commit"));
        reply["recorded"] = record.has_value();
        reply["record"] = record ? *record : nlohmann::json(nullptr);
    } else if (operation == "record-first-build") {
        reply["recorded"] = store.recordFirstBuild(text("seeddesk"), text("repository"), text("commit"));
    } else {
        std::cerr << "Unknown proofs operation " << operation << '\n';
        return 2;
    }
    std::cout << reply.dump(-1, ' ', true) << '\n';
    return 0;
}

int submitCommand(const Config& config, const std::vector<std::string>& args)
{
    std::string worktree;
    std::string base;
    bool dry = false;
    SelectionOptions selOpts;
    bool noReplace = false;
    CommonRequestFlags common;
    for (std::size_t i = 1; i < args.size(); ++i) {
        const auto parsedCommon = parseCommonRequestFlag(args, i, common);
        if (parsedCommon == FlagParse::Error) {
            return 2;
        }
        if (parsedCommon == FlagParse::Matched) {
            continue;
        }
        const auto& arg = args[i];
        if (arg == "--dry") {
            dry = true;
        } else if (arg == "--ignore-proofs") {
            selOpts.ignoreProofs = true;
        } else if (arg == "--no-proof") {
            selOpts.recordProofs = false;
        } else if (arg == "--all") {
            selOpts.selectAll = true;
        } else if (arg == "--dirty") {
            selOpts.dirty = true;
        } else if ((arg == "--job" || arg == "--jobs") && i + 1 < args.size()) {
            appendCommaSeparated(selOpts.explicitJobs, args[++i]);
        } else if (arg == "--only" && i + 1 < args.size()) {
            appendCommaSeparated(selOpts.onlyTests, args[++i]);
        } else if (arg == "--focus" && i + 1 < args.size()) {
            appendCommaSeparated(selOpts.focusTests, args[++i]);
        } else if (arg == "--repeat" && i + 1 < args.size()) {
            const auto parsed = parseId(args[++i]);
            if (!parsed || *parsed == 0 || *parsed > 1000) {
                std::cerr << "--repeat expects a whole number between 1 and 1000\n";
                return 2;
            }
            selOpts.repeat = static_cast<std::size_t>(*parsed);
        } else if (arg == "--contention-seed" && i + 1 < args.size()) {
            const auto parsed = parseId(args[++i]);
            if (!parsed) {
                std::cerr << "--contention-seed expects an unsigned 64-bit integer\n";
                return 2;
            }
            selOpts.contentionSeed = *parsed;
        } else if (arg == "--no-replace") {
            noReplace = true;
        } else if (arg == "--base" && i + 1 < args.size()) {
            base = args[++i];
        } else if (worktree.empty() && !arg.empty() && arg.front() != '-') {
            worktree = arg;
        } else {
            std::cerr << "Unexpected argument " << arg << '\n';
            return 2;
        }
    }
    if (worktree.empty() || (base.empty() && !selOpts.selectAll && selOpts.explicitJobs.empty())) {
        std::cerr << "Usage: SDScheduler submit [--dry] [--all] [--dirty] [--jobs <id,...>] [--only <prefix,...>] "
                     "[--focus <prefix,...>] [--repeat <n>] [--ignore-proofs] [--no-proof] "
                     "[--contention-seed <u64>] [--env K=V ...] <worktree> [--base <commit>] "
                     "[--queue <name>] [--priority <n[,n...]>] [--replace-key <key> | --no-replace] "
                     "[--asset name=path[@base] ...] [--local-only] [--export <target|.artifacts[/path]> ... --export-dir <dir>]\n";
        return 2;
    }
    if (!common.exportPaths.empty() && common.exportDir.empty()) {
        std::cerr << "--export requires --export-dir <directory>\n";
        return 2;
    }
    if (dry) {
        selOpts.extraEnv = std::move(common.extraEnv);
        return dryRun(config, absolutePath(worktree), base, std::move(common.assets), selOpts);
    }
    nlohmann::json message{{"command", "submit"}, {"worktree", absolutePath(worktree)}, {"base", base}};
    applyCommonRequestFlags(message, common, false);
    if (selOpts.ignoreProofs) {
        message["ignore_proofs"] = true;
    }
    if (!selOpts.recordProofs) {
        message["record_proofs"] = false;
    }
    if (selOpts.selectAll) {
        message["all"] = true;
    }
    if (selOpts.dirty) {
        message["dirty"] = true;
    }
    if (!selOpts.explicitJobs.empty()) {
        message["jobs"] = selOpts.explicitJobs;
    }
    if (!selOpts.onlyTests.empty()) {
        message["only"] = selOpts.onlyTests;
    }
    if (!selOpts.focusTests.empty()) {
        message["focus"] = selOpts.focusTests;
    }
    if (selOpts.repeat > 1) {
        message["repeat"] = selOpts.repeat;
    }
    if (selOpts.contentionSeed) {
        message["contention_seed"] = *selOpts.contentionSeed;
    }
    if (!common.replaceKey && noReplace) {
        message["replaceable"] = false;
    }
    const auto reply = sendRpcOrFail(config, message);
    if (!reply) {
        return 1;
    }
    const auto id = reply->at("id").get<std::uint64_t>();
    const auto state = reply->at("state").get<std::string>();
    std::cout << "Request " << id << ": " << reply->at("jobs").get<std::size_t>() << " jobs, queue "
              << reply->at("queue").get<std::string>() << ", priority "
              << formatPriorityJson(reply->at("priority")) << ", " << state;
    if (reply->contains("position")) {
        std::cout << " (position " << reply->at("position").get<std::size_t>() << ')';
    }
    std::cout << '\n';
    if (reply->contains("replaced")) {
        std::cout << "It takes the place of waiting request " << reply->at("replaced").get<std::uint64_t>() << '\n';
    }
    if (reply->contains("reason")) {
        std::cout << reply->at("reason").get<std::string>() << '\n';
    }
    return 0;
}

int waitCommand(const Config& config, const std::vector<std::string>& args)
{
    constexpr int unknown = 4;
    std::optional<std::uint64_t> id;
    bool follow = false;
    for (std::size_t i = 1; i < args.size(); ++i) {
        if (args[i] == "-f") {
            follow = true;
        } else if (!id) {
            id = parseId(args[i]);
            if (!id) {
                break;
            }
        } else {
            id.reset();
            break;
        }
    }
    if (!id) {
        std::cerr << "Usage: SDScheduler wait <id> [-f]\n";
        return 2;
    }
    const auto show = [](const nlohmann::json& progress) {
        const auto now = std::chrono::system_clock::to_time_t(std::chrono::system_clock::now());
        std::tm local{};
        localtime_r(&now, &local);
        std::cout << std::put_time(&local, "%H:%M:%S") << ' ' << progress.value("line", std::string{}) << '\n'
                  << std::flush;
    };
    const auto reply = sendRpcOrFail(config, {{"command", "wait"}, {"id", *id}, {"follow", follow}},
                                     follow ? std::function<void(const nlohmann::json&)>(show) : nullptr);
    if (!reply) {
        return unknown;
    }
    const auto state = reply->at("state").get<std::string>();
    if (state == "replaced") {
        std::cout << "Request " << *id << " was replaced by request " << reply->at("replacedBy").get<std::uint64_t>()
                  << '\n';
        return 3;
    }
    std::cout << "Request " << *id << ' ' << state << '\n';
    if (reply->contains("reason")) {
        std::cout << reply->at("reason").get<std::string>() << '\n';
    }
    if (state == "passed") {
        return 0;
    }
    return state == "failed" ? 1 : 2;
}

int runCommand(const Config& config, const std::vector<std::string>& args)
{
    std::string workdir = std::filesystem::current_path().string();
    std::string kind = "check";
    std::string label = "adhoc";
    bool dirty = true;
    bool noWait = false;
    std::optional<std::int64_t> memoryMib;
    std::string cacheName;
    CommonRequestFlags common;
    std::optional<std::string> shellCmd;
    std::vector<std::string> argvCmd;

    for (std::size_t i = 1; i < args.size(); ++i) {
        const auto& arg = args[i];
        if (arg == "--") {
            argvCmd.assign(args.begin() + static_cast<std::ptrdiff_t>(i + 1), args.end());
            break;
        }
        const auto parsedCommon = parseCommonRequestFlag(args, i, common);
        if (parsedCommon == FlagParse::Error) {
            return 2;
        }
        if (parsedCommon == FlagParse::Matched) {
            continue;
        }
        if (arg == "--workdir" && i + 1 < args.size()) {
            workdir = args[++i];
        } else if (arg == "--kind" && i + 1 < args.size()) {
            kind = args[++i];
        } else if (arg == "--label" && i + 1 < args.size()) {
            label = args[++i];
        } else if (arg == "--dirty") {
            dirty = true;
        } else if (arg == "--clean") {
            dirty = false;
        } else if (arg == "--no-wait") {
            noWait = true;
        } else if (arg == "--memory-mib" && i + 1 < args.size()) {
            const auto parsed = parseId(args[++i]);
            if (!parsed || *parsed == 0 || *parsed > 1'048'576) {
                std::cerr << "--memory-mib expects a positive number up to 1048576\n";
                return 2;
            }
            memoryMib = static_cast<std::int64_t>(*parsed);
        } else if (arg == "--cache" && i + 1 < args.size()) {
            cacheName = args[++i];
            if (!validCacheName(cacheName)) {
                std::cerr << "--cache expects 1..64 characters from a-z, A-Z, 0-9, '.', '_' and '-', starting with a "
                             "letter or digit\n";
                return 2;
            }
        } else if (arg == "--cmd" && i + 1 < args.size()) {
            shellCmd = args[++i];
        } else if (!arg.empty() && arg.front() == '-') {
            std::cerr << "Unexpected argument " << arg << '\n';
            return 2;
        } else {
            argvCmd.assign(args.begin() + static_cast<std::ptrdiff_t>(i), args.end());
            break;
        }
    }
    if ((shellCmd.has_value() && !argvCmd.empty()) || (!shellCmd.has_value() && argvCmd.empty())) {
        std::cerr << "Usage: SDScheduler run [--workdir <dir>] [--kind check|tests|build|vm|format] [--label <name>]\n"
                     "                       [--dirty | --clean] [--local-only] [--memory-mib <n>] [--cache <name>]\n"
                     "                       [--env K=V ...] [--queue <name>] [--priority <n[,n...]>]\n"
                     "                       [--replace-key <key>] [--asset name=path[@base] ...] [--no-wait]\n"
                     "                       (--cmd <shell-command> | -- <command> [args...])\n";
        return 2;
    }
    if (!common.exportPaths.empty() && common.exportDir.empty()) {
        std::cerr << "--export requires --export-dir <directory>\n";
        return 2;
    }
    const std::string execCommand = shellCmd ? *shellCmd : joinCommand(argvCmd);
    nlohmann::json message{{"command", "run"}, {"workdir", absolutePath(workdir)}, {"exec", execCommand},
                           {"kind", kind}, {"label", label}, {"dirty", dirty}};
    applyCommonRequestFlags(message, common, true);
    if (memoryMib) {
        message["memory_mib"] = *memoryMib;
    }
    if (!cacheName.empty()) {
        message["cache"] = cacheName;
    }
    const auto reply = sendRpcOrFail(config, message);
    if (!reply) {
        return 1;
    }
    const auto id = reply->at("id").get<std::uint64_t>();
    const auto state = reply->at("state").get<std::string>();
    std::cout << "Request " << id << " (" << label << "): queue "
              << reply->at("queue").get<std::string>() << ", priority "
              << formatPriorityJson(reply->at("priority")) << ", " << state;
    if (reply->contains("position")) {
        std::cout << " (position " << reply->at("position").get<std::size_t>() << ')';
    }
    std::cout << '\n' << std::flush;
    if (noWait) {
        return 0;
    }
    return waitCommand(config, {"wait", std::to_string(id), "-f"});
}

void printOverallStatus(const nlohmann::json& status)
{
    const auto& active = status.at("active");
    std::cout << "Active requests: " << active.size() << " of " << status.at("slots").get<std::size_t>();
    if (status.at("draining").get<bool>()) {
        std::cout << " (draining: no new requests or jobs)";
    }
    std::cout << '\n';
    for (const auto& [queueName, summary] : status.at("queues").items()) {
        std::cout << "  Queue " << queueName << ": " << summary.at("active").get<int>() << " active, "
                  << summary.at("waiting").get<int>() << " waiting, " << std::fixed << std::setprecision(1)
                  << summary.at("cpu").get<double>() << " cores in use\n";
    }
    for (const auto& request : active) {
        std::cout << "  Request " << request.at("id").get<std::uint64_t>()
                  << "  queue " << request.at("queue").get<std::string>() << "  priority "
                  << formatPriorityJson(request.at("priority")) << "  " << request.at("worktree").get<std::string>()
                  << "  commit " << request.at("commit").get<std::string>().substr(0, 10) << ", active for "
                  << formatSeconds(request.at("seconds").get<double>());
        if (const auto home = request.value("home", std::string{}); !home.empty()) {
            std::cout << ", runs on " << (home == "local" ? std::string("this PC") : home);
        }
        if (request.at("cancelling").get<bool>()) {
            std::cout << ", cancelling";
        }
        std::cout << "\n    jobs:";
        const char* separator = " ";
        for (const auto& [state, count] : request.at("jobs").items()) {
            std::cout << separator << count.get<std::size_t>() << ' ' << state;
            separator = ", ";
        }
        if (const auto extra = request.value("extra_builds", std::size_t{0}); extra > 0) {
            std::cout << ", plus " << extra << " extra build" << (extra == 1 ? "" : "s") << " running";
        }
        std::cout << '\n';
    }
    const auto& waiting = status.at("waiting");
    std::cout << "Waiting requests: " << waiting.size() << '\n';
    for (const auto& request : waiting) {
        std::cout << "  Request " << request.at("id").get<std::uint64_t>()
                  << "  queue " << request.at("queue").get<std::string>() << "  priority "
                  << formatPriorityJson(request.at("priority")) << "  " << request.at("worktree").get<std::string>()
                  << "  " << request.at("jobs").get<std::size_t>()
                  << " jobs, waiting for " << formatSeconds(request.at("seconds").get<double>()) << '\n';
    }
    const auto& runs = status.at("runs");
    std::cout << "Running jobs: " << runs.size() << '\n';
    for (const auto& run : runs) {
        const auto runner = run.value("runner", std::string("local"));
        std::cout << "  [" << run.at("request").get<std::uint64_t>() << "] " << run.at("job").get<std::string>()
                  << (!run.value("extra", false) ? "" : run.value("on_luck", false) ? " (built again on luck)" :
                                                                                       " (built again)")
                  << (runner == "local" ? std::string() : "  on " + runner) << "  running "
                  << formatSeconds(run.at("seconds").get<double>());
        if (run.contains("remaining")) {
            const auto remaining = run.at("remaining").get<double>();
            std::cout << (remaining >= 0 ? ", expected end in " : ", expected end passed ")
                      << formatSeconds(remaining) << (remaining >= 0 ? "" : " ago");
        } else {
            std::cout << ", no history to expect its end";
        }
        if (run.contains("cpu")) {
            std::cout << "  CPU " << std::fixed << std::setprecision(1) << run.at("cpu").get<double>() << " cores";
        }
        if (run.contains("ram")) {
            std::cout << "  RAM " << formatBytes(run.at("ram").get<double>()) << "  swap "
                      << formatBytes(run.at("swap").get<double>());
        }
        std::cout << '\n';
    }
    for (const auto& machine : status.at("machines")) {
        const auto name = machine.at("runner").get<std::string>();
        const auto label = name == "local" ? std::string("this PC") : name;
        const auto state = machine.value("state", std::string("online"));
        const auto reason = machine.value("reason", std::string{});
        const auto loginUrl = machine.value("login_url", std::string{});
        if (state != "online" && !machine.contains("free")) {
            std::cout << "Machine " << label << ": " << state;
            if (!reason.empty()) {
                std::cout << " (" << reason << ')';
            }
            std::cout << '\n';
            if (!loginUrl.empty()) {
                std::cout << "  Tailscale login URL: " << loginUrl << '\n';
            }
            continue;
        }
        if (!machine.contains("free")) {
            std::cout << "No recent resource sample of " << label << '\n';
            continue;
        }
        const auto& free = machine.at("free");
        std::cout << "Free on " << label;
        if (state != "online") {
            std::cout << " [" << state << ']';
        }
        std::cout << ": CPU " << std::fixed << std::setprecision(1)
                  << free.at("cpu").get<double>() << " of " << free.at("cpuCount").get<int>() << " cores, RAM "
                  << formatBytes(free.at("ram").get<double>()) << ", swap " << formatBytes(free.at("swap").get<double>());
        if (machine.contains("vm_jobs")) {
            std::cout << "  [";
            if (const auto arch = machine.value("arch", std::string{}); !arch.empty()) {
                std::cout << arch << ", ";
            }
            if (const auto profile = machine.value("host_profile", std::string{}); !profile.empty()) {
                std::cout << profile << ", ";
            }
            std::cout << "VM: " << (machine.at("vm_jobs").get<bool>() ? "yes" : "no") << ']';
        }
        std::cout << '\n';
        if (!reason.empty()) {
            std::cout << "  Note: " << reason << '\n';
        }
        if (!loginUrl.empty()) {
            std::cout << "  Tailscale login URL: " << loginUrl << '\n';
        }
        for (const auto& [path, bytes] : free.at("disks").items()) {
            std::cout << "  " << path << ": " << formatBytes(bytes.get<double>()) << " free\n";
        }
    }
}

void printRequestStatus(const nlohmann::json& status)
{
    std::cout << "Request " << status.at("id").get<std::uint64_t>() << ": " << status.at("state").get<std::string>()
              << ", queue " << status.at("queue").get<std::string>() << ", priority "
              << formatPriorityJson(status.at("priority")) << "\n  "
              << status.at("worktree").get<std::string>() << ", commit "
              << status.at("commit").get<std::string>() << " against " << status.at("base").get<std::string>()
              << '\n';
    if (status.contains("replacedBy")) {
        std::cout << "  Replaced by request " << status.at("replacedBy").get<std::uint64_t>() << '\n';
    }
    if (status.contains("reason")) {
        std::cout << "  " << status.at("reason").get<std::string>() << '\n';
    }
    if (status.contains("exported") && !status.at("exported").empty()) {
        std::cout << "  Exported to " << status.value("export_dir", std::string{}) << ':';
        for (const auto& rel : status.at("exported")) {
            std::cout << ' ' << rel.get<std::string>();
        }
        std::cout << '\n';
    }
    for (const auto& job : status.at("jobs")) {
        std::cout << "  " << std::left << std::setw(10) << job.at("state").get<std::string>() << ' '
                  << job.at("id").get<std::string>();
        if (job.contains("log")) {
            const auto runner = job.value("runner", std::string("local"));
            std::cout << "  " << (runner == "local" ? std::string() : runner + ":") << job.at("log").get<std::string>();
        }
        if (job.contains("local_log")) {
            std::cout << "  (local: " << job.at("local_log").get<std::string>() << ')';
        }
        if (job.contains("vm_artifacts")) {
            std::cout << "  [vm-artifacts: " << job.at("vm_artifacts").get<std::string>() << ']';
        }
        std::cout << '\n';
    }
}

int statusCommand(const Config& config, const std::vector<std::string>& args)
{
    bool asJson = false;
    std::optional<std::uint64_t> id;
    for (std::size_t i = 1; i < args.size(); ++i) {
        if (args[i] == "--json") {
            asJson = true;
        } else if (!id) {
            id = parseId(args[i]);
            if (!id) {
                std::cerr << "Usage: SDScheduler status [<id>] [--json]\n";
                return 2;
            }
        } else {
            std::cerr << "Usage: SDScheduler status [<id>] [--json]\n";
            return 2;
        }
    }
    nlohmann::json message{{"command", "status"}};
    if (id) {
        message["id"] = *id;
    }
    const auto reply = sendRpcOrFail(config, message);
    if (!reply) {
        return 1;
    }
    if (asJson) {
        std::cout << reply->dump(2) << '\n';
        return 0;
    }
    if (message.contains("id")) {
        printRequestStatus(*reply);
    } else {
        printOverallStatus(*reply);
    }
    return 0;
}

int cancelCommand(const Config& config, const std::vector<std::string>& args)
{
    const auto id = args.size() == 2 ? parseId(args[1]) : std::nullopt;
    if (!id) {
        std::cerr << "Usage: SDScheduler cancel <id>\n";
        return 2;
    }
    const auto reply = sendRpcOrFail(config, {{"command", "cancel"}, {"id", *id}});
    if (!reply) {
        return 1;
    }
    std::cout << "Request " << *id << ' ' << reply->at("state").get<std::string>() << '\n';
    return 0;
}

int drainCommand(const Config& config, const std::vector<std::string>& args)
{
    std::optional<std::string> runner;
    if (args.size() == 3 && args[1] == "--runner" && !args[2].empty()) {
        runner = args[2];
    } else if (args.size() != 1) {
        std::cerr << "Usage: SDScheduler drain [--runner <alias>]\n";
        return 2;
    }
    nlohmann::json message{{"command", "drain"}};
    if (runner) {
        message["runner"] = *runner;
    }
    const auto reply = sendRpcOrFail(config, message);
    if (!reply) {
        return 1;
    }
    if (runner) {
        const auto state = reply->value("state", std::string("disabled"));
        const auto activeCount = reply->value("running", std::size_t{0});
        if (state == "draining") {
            std::cout << "Runner " << *runner << " is draining: takes no new jobs and disables once its "
                      << activeCount << " running job(s) finish.\n";
        } else {
            std::cout << "Runner " << *runner << " is now " << state << ".\n";
        }
        return 0;
    }
    std::cout << "SDScheduler takes no new requests and starts no new jobs. It stops once its "
              << reply->at("running").get<std::size_t>() << " running jobs have ended.\n";
    return 0;
}

int resumeCommand(const Config& config, const std::vector<std::string>& args)
{
    std::optional<std::string> runner;
    if (args.size() == 3 && args[1] == "--runner" && !args[2].empty()) {
        runner = args[2];
    } else if (args.size() == 2 && !args[1].empty() && args[1].front() != '-') {
        runner = args[1];
    } else {
        std::cerr << "Usage: SDScheduler resume [--runner] <alias>\n";
        return 2;
    }
    const auto reply = sendRpcOrFail(config, {{"command", "resume"}, {"runner", *runner}});
    if (!reply) {
        return 1;
    }
    std::cout << "Runner " << *runner << " state: " << reply->value("state", std::string("offline")) << ".\n";
    return 0;
}

int reloadCommand(const Config& config, const std::vector<std::string>& args)
{
    if (args.size() != 1) {
        std::cerr << "Usage: SDScheduler reload\n";
        return 2;
    }
    const auto reply = sendRpcOrFail(config, {{"command", "reload"}});
    if (!reply) {
        return 1;
    }
    std::cout << "Reloaded configuration: local CPU target " << reply->value("local_cpu_percent", 0.0) << "%, "
              << reply->value("servers", std::size_t{0}) << " configured remote server(s).\n";
    for (const auto& warning : reply->value("warnings", nlohmann::json::array())) {
        std::cerr << "Warning: " << warning.get<std::string>() << '\n';
    }
    return 0;
}

int logCommand(const Config& config, const std::vector<std::string>& args)
{
    std::vector<std::string> operands;
    bool follow = false;
    for (std::size_t i = 1; i < args.size(); ++i) {
        if (args[i] == "-f") {
            follow = true;
        } else {
            operands.push_back(args[i]);
        }
    }
    const auto id = operands.size() == 2 ? parseId(operands[0]) : std::nullopt;
    if (!id) {
        std::cerr << "Usage: SDScheduler log <id> <job> [-f]\n";
        return 2;
    }
    const auto& jobId = operands[1];
    std::string runner = "local";
    std::string localLogPath;
    const auto lookUp = [&]() -> std::optional<std::pair<std::string, std::string>> {
        const auto reply = sendRpcOrFail(config, {{"command", "status"}, {"id", *id}});
        if (!reply) {
            return std::nullopt;
        }
        for (const auto& job : reply->at("jobs")) {
            if (job.at("id").get<std::string>() == jobId) {
                runner = job.value("runner", std::string("local"));
                localLogPath = job.value("local_log", std::string{});
                return std::pair{job.at("state").get<std::string>(), job.value("log", std::string{})};
            }
        }
        std::cerr << "Request " << *id << " has no job " << jobId << '\n';
        return std::nullopt;
    };
    auto job = lookUp();
    if (!job) {
        return 1;
    }
    if (job->second.empty()) {
        std::cerr << "Job " << jobId << " of request " << *id << " has not started (" << job->first << ")\n";
        return 1;
    }
    std::string localFile = job->second;
    bool useLocalMirror = false;
    if (runner != "local" && !follow && !localLogPath.empty()) {
        std::error_code ec;
        if (std::filesystem::is_regular_file(localLogPath, ec) && !ec) {
            localFile = localLogPath;
            useLocalMirror = true;
        }
    }
    if (runner != "local" && !useLocalMirror) {
        // A log on another machine is read over a connection of this command's own, from where it stopped last time;
        // the service's connections are only the service's.
        std::size_t offset = 0;
        const auto path = job->second;
        const auto fetch = [&] {
            const auto read = runLocal({"ssh", "-T", "-o", "BatchMode=yes", "-o", "ForwardAgent=no", "-o",
                                        "LogLevel=ERROR", "-o", "ConnectTimeout=5", "--", runner,
                                        joinCommand({"tail", "-c", "+" + std::to_string(offset + 1), path})});
            if (read.status != 0) {
                throw std::runtime_error("Could not read the log on " + runner + ": " + read.said());
            }
            offset += read.text.size();
            std::cout << read.text << std::flush;
        };
        fetch();
        while (follow && job->first == "running") {
            // sleep: exempt remote runner log is polled over SSH because no push channel exists
            poll(nullptr, 0, 1000);
            job = lookUp();
            if (!job) {
                return 1;
            }
            fetch();
        }
        return 0;
    }
    const FileDescriptor log(open(localFile.c_str(), O_RDONLY | O_CLOEXEC));
    if (log.get() < 0) {
        throw std::system_error(errno, std::generic_category(), "Cannot open " + localFile);
    }
    const auto copy = [&] {
        std::array<char, 65536> buffer;
        while (true) {
            const auto count = read(log.get(), buffer.data(), buffer.size());
            if (count < 0 && errno == EINTR) {
                continue;
            }
            if (count <= 0) {
                break;
            }
            std::cout.write(buffer.data(), count);
        }
        std::cout << std::flush;
    };
    if (!follow) {
        copy();
        return 0;
    }
    // Follows the log while the run lasts: new output shows as it is written, and the run's end is asked of the
    // service at most once a second so rapid log writes never flood the daemon with status RPCs.
    const FileDescriptor changes(inotify_init1(IN_CLOEXEC | IN_NONBLOCK));
    if (changes.get() < 0 || inotify_add_watch(changes.get(), job->second.c_str(), IN_MODIFY) < 0) {
        throw std::system_error(errno, std::generic_category(), "Cannot watch " + job->second);
    }
    auto lastCheck = Clock::now();
    while (true) {
        copy();
        if (job->first != "running") {
            return 0;
        }
        const auto elapsed = Clock::now() - lastCheck;
        const auto remainingMs = std::max<std::int64_t>(
            1, std::chrono::duration_cast<std::chrono::milliseconds>(std::chrono::seconds(1) - elapsed).count());
        pollfd waiting{changes.get(), POLLIN, 0};
        if (poll(&waiting, 1, static_cast<int>(remainingMs)) > 0) {
            std::array<char, 4096> events;
            while (read(changes.get(), events.data(), events.size()) > 0) {
            }
        }
        if (Clock::now() - lastCheck >= std::chrono::seconds(1)) {
            lastCheck = Clock::now();
            const auto prevLog = job->second;
            job = lookUp();
            if (!job) {
                return 1;
            }
            if (!job->second.empty() && job->second != prevLog && runner == "local") {
                // Re-queued onto a new local log path; copy the rest of the old file and continue cleanly.
                copy();
                return logCommand(config, args);
            }
        }
    }
}

int historyCommand(const Config& config, const std::vector<std::string>& args)
{
    bool asJson = false;
    std::string jobId;
    for (std::size_t i = 1; i < args.size(); ++i) {
        if (args[i] == "--json") {
            asJson = true;
        } else if (jobId.empty()) {
            jobId = args[i];
        } else {
            jobId.clear();
            break;
        }
    }
    if (jobId.empty() || jobId.find('/') != std::string::npos || jobId == "." || jobId == "..") {
        std::cerr << "Usage: SDScheduler history <job> [--json]\n";
        return 2;
    }
    std::vector<std::filesystem::path> runners;
    if (std::filesystem::is_directory(config.historyPath)) {
        for (const auto& entry : std::filesystem::directory_iterator(config.historyPath)) {
            if (entry.is_directory()) {
                runners.push_back(entry.path());
            }
        }
    }
    std::sort(runners.begin(), runners.end());
    bool found = false;
    auto runnersJson = nlohmann::json::array();
    for (const auto& runner : runners) {
        const auto file = runner / (jobId + ".csv");
        if (!std::filesystem::exists(file)) {
            continue;
        }
        std::vector<TestRun> runs;
        loadHistoryFile(file, runs);
        found = true;
        double durationSum = 0;
        double durationMax = 0;
        std::size_t durations = 0;
        double cpuSum = 0;
        std::size_t cpus = 0;
        std::int64_t ramPeak = 0;
        std::int64_t diskPeak = 0;
        std::size_t failures = 0;
        const TestRun* lastFailure = nullptr;
        auto runsJson = nlohmann::json::array();
        for (const auto& run : runs) {
            if (run.duration_seconds) {
                durationSum += *run.duration_seconds;
                durationMax = std::max(durationMax, *run.duration_seconds);
                ++durations;
            }
            if (run.cpu_avg) {
                cpuSum += *run.cpu_avg;
                ++cpus;
            }
            ramPeak = std::max(ramPeak, run.ram_peak.value_or(0));
            diskPeak = std::max(diskPeak, run.disk_peak.value_or(0));
            if (run.exit_status && *run.exit_status != 0) {
                ++failures;
                lastFailure = &run;
            }
            if (asJson) {
                nlohmann::json item = nlohmann::json::object();
                if (run.timestamp_ms) {
                    item["timestamp_ms"] = *run.timestamp_ms;
                }
                if (run.exit_status) {
                    item["exit_status"] = *run.exit_status;
                }
                if (run.duration_seconds) {
                    item["duration_seconds"] = *run.duration_seconds;
                }
                if (run.cpu_avg) {
                    item["cpu_avg"] = *run.cpu_avg;
                }
                if (run.ram_peak) {
                    item["ram_peak_bytes"] = *run.ram_peak;
                }
                if (run.ram_avg) {
                    item["ram_avg_bytes"] = *run.ram_avg;
                }
                if (run.disk_peak) {
                    item["disk_peak_bytes"] = *run.disk_peak;
                }
                runsJson.push_back(std::move(item));
            }
        }
        if (asJson) {
            nlohmann::json summary{{"count", runs.size()}, {"failures", failures},
                                   {"peak_ram_bytes", ramPeak}, {"peak_disk_bytes", diskPeak}};
            if (durations > 0) {
                summary["avg_duration_seconds"] = durationSum / static_cast<double>(durations);
                summary["max_duration_seconds"] = durationMax;
            }
            if (cpus > 0) {
                summary["avg_cpu_cores"] = cpuSum / static_cast<double>(cpus);
            }
            runnersJson.push_back({{"runner", runner.filename().string()},
                                   {"summary", std::move(summary)},
                                   {"runs", std::move(runsJson)}});
            continue;
        }
        std::cout << jobId << " on " << runner.filename().string() << ": " << runs.size() << " runs\n";
        if (runs.empty()) {
            continue;
        }
        constexpr std::size_t shown = 10;
        std::cout << "  Last runs:\n";
        for (auto run = runs.size() > shown ? runs.end() - shown : runs.begin(); run != runs.end(); ++run) {
            std::cout << "    " << (run->timestamp_ms ? formatTime(*run->timestamp_ms) : "unknown time       ")
                      << "  exit " << (run->exit_status ? std::to_string(*run->exit_status) : "?") << "  "
                      << (run->duration_seconds ? formatSeconds(*run->duration_seconds) : "?");
            if (run->cpu_avg) {
                std::cout << ", CPU " << std::fixed << std::setprecision(1) << *run->cpu_avg << " cores";
            }
            if (run->ram_peak) {
                std::cout << ", RAM peak " << formatBytes(static_cast<double>(*run->ram_peak));
            }
            if (run->disk_peak) {
                std::cout << ", disk " << formatBytes(static_cast<double>(*run->disk_peak));
            }
            std::cout << '\n';
        }
        if (durations) {
            std::cout << "  Duration: " << formatSeconds(durationSum / static_cast<double>(durations))
                      << " on average, " << formatSeconds(durationMax) << " at most\n";
        }
        if (cpus) {
            std::cout << "  CPU: " << std::fixed << std::setprecision(1) << cpuSum / static_cast<double>(cpus)
                      << " cores on average\n";
        }
        std::cout << "  Peaks: RAM " << formatBytes(static_cast<double>(ramPeak)) << ", disk "
                  << formatBytes(static_cast<double>(diskPeak)) << '\n';
        std::cout << "  Failed: " << failures << " of " << runs.size() << " (" << std::fixed << std::setprecision(1)
                  << 100.0 * static_cast<double>(failures) / static_cast<double>(runs.size()) << " %)";
        if (lastFailure) {
            std::cout << ", last on "
                      << (lastFailure->timestamp_ms ? formatTime(*lastFailure->timestamp_ms) : "an unknown date")
                      << " with exit " << *lastFailure->exit_status;
        }
        std::cout << '\n';
    }
    if (!found) {
        if (asJson) {
            std::cout << nlohmann::json{{"job", jobId}, {"runners", nlohmann::json::array()}}.dump(2) << '\n';
        } else {
            std::cerr << "No history for job " << jobId << '\n';
        }
        return 1;
    }
    if (asJson) {
        std::cout << nlohmann::json{{"job", jobId}, {"runners", std::move(runnersJson)}}.dump(2) << '\n';
    }
    return 0;
}

int prioritizeCommand(const Config& config, const std::vector<std::string>& args)
{
    const auto usage = [] {
        std::cerr << "Usage: SDScheduler prioritize <id> --top\n"
                     "       SDScheduler prioritize <id> [--priority <n[,n...]>] [--queue <name>]\n"
                     "       SDScheduler prioritize <id>=<priority> [<id>=<priority> ...]\n";
        return 2;
    };
    nlohmann::json message{{"command", "prioritize"}};
    if (args.size() == 3 && args[2] == "--top") {
        const auto id = parseId(args[1]);
        if (!id) {
            return usage();
        }
        message["top"] = *id;
    } else if (args.size() >= 3 && parseId(args[1]).has_value() && args[2].rfind("--", 0) == 0) {
        const auto id = parseId(args[1]);
        message["id"] = *id;
        bool hasField = false;
        for (std::size_t i = 2; i < args.size(); ++i) {
            if (args[i] == "--priority" && i + 1 < args.size()) {
                const auto parsed = parsePriorityKey(args[++i]);
                if (!parsed) {
                    return usage();
                }
                message["priority"] = priorityKeyToJson(*parsed);
                hasField = true;
            } else if (args[i] == "--queue" && i + 1 < args.size()) {
                message["queue"] = args[++i];
                hasField = true;
            } else {
                return usage();
            }
        }
        if (!hasField) {
            return usage();
        }
    } else if (args.size() >= 2) {
        auto priorities = nlohmann::json::object();
        for (std::size_t i = 1; i < args.size(); ++i) {
            const auto equals = args[i].find('=');
            const auto id = equals == std::string::npos ? std::nullopt : parseId(args[i].substr(0, equals));
            const auto priority =
                equals == std::string::npos ? std::nullopt : parsePriorityKey(args[i].substr(equals + 1));
            if (!id || !priority) {
                return usage();
            }
            priorities[std::to_string(*id)] = priorityKeyToJson(*priority);
        }
        message["priorities"] = std::move(priorities);
    } else {
        return usage();
    }
    const auto reply = sendRpcOrFail(config, message);
    if (!reply) {
        return 1;
    }
    for (const auto& change : reply->at("changed")) {
        std::cout << "Request " << change.at("id").get<std::uint64_t>()
                  << ": queue " << change.value("queue", std::string("main"))
                  << ", priority " << formatPriorityJson(change.at("priority")) << '\n';
    }
    for (const auto& skip : reply->at("skipped")) {
        std::cout << "Request " << skip.at("id").get<std::uint64_t>() << " already ended ("
                  << skip.at("state").get<std::string>() << "); skipped\n";
    }
    return 0;
}

int whyWaitingCommand(const Config& config, const std::vector<std::string>& args)
{
    bool asJson = false;
    std::string jobId;
    for (std::size_t i = 1; i < args.size(); ++i) {
        if (args[i] == "--json") {
            asJson = true;
        } else if (jobId.empty()) {
            jobId = args[i];
        } else {
            jobId.clear();
            break;
        }
    }
    if (jobId.empty()) {
        std::cerr << "Usage: SDScheduler why-waiting <job> [--json]\n";
        return 2;
    }
    const auto reply = sendRpcOrFail(config, {{"command", "why-waiting"}, {"job", jobId}});
    if (!reply) {
        return 1;
    }
    if (asJson) {
        std::cout << reply->dump(2) << '\n';
        return 0;
    }
    for (const auto& reason : reply->at("reasons")) {
        std::cout << "Request " << reason.at("request").get<std::uint64_t>();
        if (reason.contains("queue")) {
            std::cout << " (queue " << reason.at("queue").get<std::string>() << ", which uses " << std::fixed
                      << std::setprecision(1) << reason.at("queueCpu").get<double>() << " cores now)";
        }
        if (reason.contains("machines") && reason.at("machines").size() > 1) {
            std::cout << ":\n";
            for (const auto& machine : reason.at("machines")) {
                std::cout << "  " << machine.at("runner").get<std::string>();
                if (machine.value("home", false)) {
                    std::cout << " (home)";
                }
                std::cout << ": [" << machine.value("code", std::string("unknown")) << "] "
                          << machine.at("reason").get<std::string>();
                if (machine.contains("seconds")) {
                    std::cout << " (decided " << formatSeconds(machine.at("seconds").get<double>()) << " ago)";
                }
                std::cout << '\n';
            }
            continue;
        }
        std::cout << ": ";
        if (reason.contains("machines") && reason.at("machines").size() == 1) {
            const auto& machine = reason.at("machines").front();
            if (machine.at("runner").get<std::string>() != "local") {
                std::cout << machine.at("runner").get<std::string>() << ": ";
            }
        }
        if (reason.contains("code")) {
            std::cout << '[' << reason.at("code").get<std::string>() << "] ";
        }
        std::cout << reason.at("reason").get<std::string>();
        if (reason.contains("seconds")) {
            std::cout << " (decided " << formatSeconds(reason.at("seconds").get<double>()) << " ago)";
        }
        std::cout << '\n';
    }
    return 0;
}

int fetchArtifactsCommand(const Config& config, const std::vector<std::string>& args)
{
    std::vector<std::string> operands;
    std::optional<std::string> dest;
    for (std::size_t i = 1; i < args.size(); ++i) {
        if (args[i] == "--dest" && i + 1 < args.size()) {
            dest = absolutePath(args[++i]);
        } else if (!args[i].empty() && args[i].front() != '-') {
            operands.push_back(args[i]);
        } else {
            operands.clear();
            break;
        }
    }
    const auto id = operands.size() == 2 ? parseId(operands[0]) : std::nullopt;
    if (!id || operands[1].empty()) {
        std::cerr << "Usage: SDScheduler fetch-artifacts <id> <job> [--dest <dir>]\n";
        return 2;
    }
    nlohmann::json message{{"command", "fetch-artifacts"}, {"id", *id}, {"job", operands[1]}};
    if (dest) {
        message["dest"] = *dest;
    }
    const auto reply = sendRpcOrFail(config, message);
    if (!reply) {
        return 1;
    }
    std::cout << "Fetched VM artifacts of " << operands[1] << " (request " << *id << ") to "
              << reply->at("path").get<std::string>() << '\n';
    // Every fetch is bounded: name what stayed on the runner, as the gate's own fetch does.
    const auto omittedFiles = reply->value("omitted_files", std::uint64_t{0});
    if (omittedFiles > 0) {
        std::string names;
        std::uint64_t named = 0;
        for (const auto& item : reply->value("omitted", nlohmann::json::array())) {
            if (named == 8) {
                break;
            }
            if (item.is_object()) {
                names += (named == 0 ? "" : ", ") + item.value("path", std::string{});
                ++named;
            }
        }
        auto runner = reply->value("runner", std::string{});
        std::cout << "Left " << omittedFiles << " larger file(s), " << reply->value("omitted_bytes", std::uint64_t{0})
                  << " bytes, on " << (runner.empty() ? "local" : runner) << ": " << names;
        if (omittedFiles > named) {
            std::cout << " and " << (omittedFiles - named) << " more";
        }
        std::cout << '\n';
    }
    return 0;
}

void printUsage()
{
    std::cerr << "Usage:\n"
                 "  SDScheduler [options] --service\n"
                 "  SDScheduler [options] config [--json]\n"
                 "  SDScheduler [options] submit [--dry] [--all] [--dirty] [--jobs <id,...>] [--only <prefix,...>] [--focus <prefix,...>]\n"
                 "                               [--repeat <n>] [--ignore-proofs] [--no-proof] [--contention-seed <u64>]\n"
                 "                               [--env K=V ...] [--local-only] [--export <target|.artifacts[/path]> ...] [--export-dir <dir>]\n"
                 "                               <worktree> [--base <commit>] [--queue <name>]\n"
                 "                               [--priority <n[,n...]>] [--replace-key <key> | --no-replace]\n"
                 "                               [--asset name=path[@base] ...]\n"
                 "      Queues the Test Jobs of a worktree and its asset repositories and prints the request's ID.\n"
                 "      Queues (default main) share the CPU fairly; within a queue higher lexicographic priority tuples\n"
                 "      run first (default [0], missing trailing elements pad with 0). A request for a worktree whose\n"
                 "      request still waits takes that one's place, and its priority unless it names its own.\n"
                 "      With --all: selects and runs every job in the repository regardless of --base or proofs\n"
                 "      (--base may be omitted).\n"
                 "      With --dirty: includes uncommitted and untracked files (disables proof reuse/recording & history).\n"
                 "      With --ignore-proofs: runs every selected job even when an existing proof covers it.\n"
                 "      With --dry: lists the jobs it would queue with their expected demand; needs no service.\n"
                 "      With --local-only, and always with --export: every job runs on this machine, never on a\n"
                 "      gate runner server, because exported outputs are installed or run here.\n"
                 "  SDScheduler [options] plan <worktree> [--base <commit>] [--failed <id,...>] [--dirty]\n"
                 "                             [--ignore-proofs] [--all] [--environments] [--asset name=path[@base] ...]\n"
                 "                             [--key-jobs <id,...>] [--head-tree <tree>] [--asset-tree name=tree]\n"
                 "                             [--skip-unreadable-apps]\n"
                 "      Prints, as JSON, the jobs a gate of the worktree would find pending against --base (none:\n"
                 "      a canonical checkout) with why each is pending, from the shared proof store; needs no\n"
                 "      service. --failed names the jobs to run first; --environments adds each job's environment.\n"
                 "      --key-jobs keys named jobs, of --head-tree/--asset-tree in place of HEAD when given;\n"
                 "      --skip-unreadable-apps leaves out, and names, an asset repository app whose jobs cannot be read.\n"
                 "  SDScheduler [options] flake-plan <worktree> [--base <commit>] [--failed <id,...>]\n"
                 "                                   [--asset name=path[@base] ...]\n"
                 "      Prints, as JSON, the flake proofs the worktree's HEAD owes against --base, each with its\n"
                 "      record and standing, and the lint checks to run first; needs no service.\n"
                 "  SDScheduler [options] dry-submit < message.json\n"
                 "      Prints, as JSON, what a submit message would queue (jobs, keys, flake targets and, for a\n"
                 "      pending-mode submit, its plan), selected as the service selects; queues nothing.\n"
                 "  SDScheduler [options] proofs status|flake-status|record-job|record-flake-pass|fail-flake|\n"
                 "                              acceptance|accept-repository|first-build|record-first-build|\n"
                 "                              sign-off-flake|sign-off-flake-run\n"
                 "                              < document.json\n"
                 "      Reads or records proofs in the shared proof store as the service does, without it.\n"
                 "  SDScheduler [options] run [--workdir <dir>] [--kind check|tests|build|vm|format] [--label <name>]\n"
                 "                            [--dirty | --clean] [--local-only] [--memory-mib <n>] [--cache <name>]\n"
                 "                            [--env K=V ...] [--export <target|.artifacts[/path]> ...] [--export-dir <dir>]\n"
                 "                            [--queue <name>] [--priority <n[,n...]>]\n"
                 "                            [--replace-key <key>] [--asset name=path[@base] ...] [--no-wait]\n"
                 "                            (--cmd <shell-command> | -- <command> [args...])\n"
                 "      Runs an ad-hoc command inside the scheduler's sandbox (locally or on a remote runner) and follows it.\n"
                 "  SDScheduler [options] wait <id> [-f]\n"
                 "      Waits for the request's verdict; with -f it shows what happens to the request meanwhile:\n"
                 "      jobs starting, passing, failing (with their log) or blocked.\n"
                 "      Exit status: 0 passed, 1 failed, 2 cancelled,\n"
                 "      3 replaced by a newer request for the same worktree, 4 unknown request or no service.\n"
                 "  SDScheduler [options] status [<id>] [--json]\n"
                 "      Without an ID: active and waiting requests, running jobs and free resources.\n"
                 "      With an ID: every job of that request with its state and log.\n"
                 "  SDScheduler [options] prioritize <id> --top | <id> [--priority <n[,n...]>] [--queue <c>] | <id>=<n[,n...]> ...\n"
                 "      Sets requests' priorities: --top puts one above all others of its queue. Running jobs are not stopped; work\n"
                 "      not started yet is ordered anew, and a request that now ranks before an active one starts\n"
                 "      at once, even if that makes more than max-active-requests active requests.\n"
                 "  SDScheduler [options] why-waiting <job> [--json]\n"
                 "      Why the job has not started, as the last launch decision found, in each request it waits in.\n"
                 "  SDScheduler [options] fetch-artifacts <id> <job> [--dest <dir>]\n"
                 "      Copies preserved failed VM artifacts of a job (local or remote) to a local directory.\n"
                 "  SDScheduler [options] cancel <id>\n"
                 "      Cancels a request; an active one ends once its running jobs have been stopped.\n"
                 "  SDScheduler [options] drain [--runner <alias>]\n"
                 "      Without --runner: takes no new requests, starts no new jobs and stops once running jobs end.\n"
                 "      With --runner <alias>: drains and disables a single remote runner without stopping the service.\n"
                 "  SDScheduler [options] resume [--runner] <alias>\n"
                 "      Re-enables a manually drained remote runner and triggers immediate re-discovery.\n"
                 "  SDScheduler [options] reload\n"
                 "      Reloads config.json, gate-runner-servers.json and mutator-settings.json live.\n"
                 "  SDScheduler [options] log <id> <job> [-f]\n"
                 "      Prints the log of a job's run; with -f it follows the log until the run ends.\n"
                 "  SDScheduler [options] history <job> [--json]\n"
                 "      The job's recorded runs: the last ones, averages, peaks and failures.\n"
                 "\n"
                 "Global options (accepted before or after the command):\n"
                 "  --config <path>            Standalone JSON config (default: $XDG_CONFIG_HOME/sdscheduler/config.json if present)\n"
                 "  --no-config                Ignore implicit config, mutator-settings and servers-config files\n"
                 "  --repo <path>              Use repository-scoped SeedDesk defaults (<common-git-dir>/seeddesk/...)\n"
                 "  --socket <path>            Unix socket path (env: SDSCHEDULER_SOCKET)\n"
                 "  --runtime-dir <dir>        Runtime directory for socket, lock and SSH control sockets\n"
                 "  --state-dir <dir>          State directory for proofs, history, caches and default workspaces\n"
                 "  --proof-store <path>       Proof store file path (env: SDSCHEDULER_PROOF_STORE)\n"
                 "  --servers-config <path>    SeedDesk gate-runner-servers.json file\n"
                 "  --mutator-settings <path>  SeedDesk mutator-settings.json file\n"
                 "  --local-disk <dir>         Override local workspace disk (repeatable)\n"
                 "  --local-cpu-percent <n>    Override local CPU target percentage (10..100)\n"
                 "  --history-dir <dir>        Override history directory\n"
                 "  --vm-cache <dir>           Override local VM cache directory\n"
                 "  --failed-vm-artifacts <d>  Override local failed VM artifacts directory\n"
                 "  --vm-overlays-dir <dir>    Override local /dev/shm VM overlay directory\n"
                 "  --max-active-requests <n>  Override how many requests are active at once (default 3); a machine\n"
                 "                            no active request can start anything on admits more, up to twice that\n"
                 "  --run-time-limit <sec>     Override per-run time limit in seconds (default 3600)\n";
}

}

int main(int argc, char** argv)
{
    try {
        const std::vector<std::string> rawArgs(argv + 1, argv + argc);
        auto [options, args] = extractGlobalOptions(rawArgs);
        if (args.empty() || args[0] == "--help" || args[0] == "-h") {
            printUsage();
            return args.empty() ? 2 : 0;
        }
        const auto config = loadConfig(options);
        // The repositories whose trees SDScheduler runs Git on: its own, the Asset Repositories store's clones,
        // and those a test or the manual chaos soak names.
        setTrustedRepositories(config.commonGitDir, trustedGitDirsForTestsFromEnvironment());
        if (args.size() == 1 && args[0] == "--service") {
            return runService(config, options);
        }
        if (args[0] == "config") {
            return configCommand(config, args);
        }
        if (args[0] == "submit") {
            return submitCommand(config, args);
        }
        if (args[0] == "plan") {
            return planCommand(config, args);
        }
        if (args[0] == "flake-plan") {
            return flakePlanCommand(config, args);
        }
        if (args[0] == "dry-submit" && args.size() == 1) {
            return drySubmitCommand(config);
        }
        if (args[0] == "proofs") {
            return proofsCommand(config, args);
        }
        if (args[0] == "run") {
            return runCommand(config, args);
        }
        if (args[0] == "wait") {
            return waitCommand(config, args);
        }
        if (args[0] == "status") {
            return statusCommand(config, args);
        }
        if (args[0] == "cancel") {
            return cancelCommand(config, args);
        }
        if (args[0] == "drain") {
            return drainCommand(config, args);
        }
        if (args[0] == "resume") {
            return resumeCommand(config, args);
        }
        if (args[0] == "reload") {
            return reloadCommand(config, args);
        }
        if (args[0] == "log") {
            return logCommand(config, args);
        }
        if (args[0] == "history") {
            return historyCommand(config, args);
        }
        if (args[0] == "why-waiting") {
            return whyWaitingCommand(config, args);
        }
        if (args[0] == "fetch-artifacts") {
            return fetchArtifactsCommand(config, args);
        }
        if (args[0] == "prioritize") {
            return prioritizeCommand(config, args);
        }
        printUsage();
        return 2;
    } catch (const UsageError& error) {
        std::cerr << error.what() << '\n';
        return 2;
    } catch (const std::exception& error) {
        std::cerr << error.what() << '\n';
        return 1;
    }
}
