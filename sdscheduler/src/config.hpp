#pragma once

#include "src/common.hpp"

#include <chrono>
#include <cstddef>
#include <cstdint>
#include <filesystem>
#include <functional>
#include <optional>
#include <sys/types.h>
#include <string>
#include <string_view>
#include <utility>
#include <vector>

struct CliOptions
{
    std::optional<std::filesystem::path> configPath;
    bool noConfig = false;
    std::optional<std::filesystem::path> repoPath;
    std::optional<std::filesystem::path> runtimeDir;
    std::optional<std::filesystem::path> socketPath;
    std::optional<std::filesystem::path> adminSocketPath;
    std::optional<std::filesystem::path> stateDir;
    std::optional<std::filesystem::path> proofStore;
    std::optional<std::filesystem::path> sharedProofDir;
    std::optional<std::filesystem::path> historyDir;
    std::optional<std::filesystem::path> extraBuildsLog;
    std::optional<std::filesystem::path> serversConfig;
    std::optional<std::filesystem::path> mutatorSettings;
    std::vector<std::filesystem::path> localDisks;
    std::optional<std::filesystem::path> vmCache;
    std::optional<std::filesystem::path> failedVmArtifacts;
    std::optional<std::filesystem::path> vmOverlaysDir;
    std::optional<float> localCpuPercent;
    std::optional<std::size_t> maxActiveRequests;
    std::optional<std::chrono::seconds> runTimeLimit;
};

struct MutatorSettingsLoaded
{
    bool found = false;
    std::optional<float> cpuTargetPercent;
    std::vector<VerifiedStorageBase> storageBases;
};

struct StandaloneConfigData
{
    std::optional<std::filesystem::path> stateDir;
    std::optional<std::filesystem::path> runtimeDir;
    std::optional<std::filesystem::path> socketPath;
    std::optional<std::filesystem::path> adminSocketPath;
    std::optional<std::filesystem::path> proofStore;
    std::optional<std::filesystem::path> sharedProofDir;
    std::optional<std::filesystem::path> historyDir;
    std::optional<std::filesystem::path> extraBuildsLog;
    std::optional<std::filesystem::path> vmOverlaysDir;
    std::optional<std::filesystem::path> serversConfig;
    std::optional<std::filesystem::path> mutatorSettings;
    std::optional<std::size_t> maxActiveRequests;
    std::optional<std::chrono::seconds> runTimeLimit;
    std::optional<std::int64_t> jobMemoryLimitBytes;
    std::optional<bool> idleSlicePriority;
    std::optional<std::chrono::seconds> rediscoveryInterval;
    std::optional<std::size_t> maxRetainedLogDirs;
    std::optional<std::chrono::hours> retainedLogMaxAge;
    std::optional<std::uint64_t> retainedLogMaxBytes;
    std::optional<std::size_t> maxRetainedVmArtifacts;
    std::optional<std::chrono::hours> retainedVmArtifactMaxAge;
    std::optional<std::size_t> maxRetainedRequests;
    bool hasLocalDisks = false;
    std::vector<std::string> localDisks;
    std::optional<float> localCpuPercent;
    std::optional<std::string> localVmCache;
    std::optional<std::string> localFailedVmArtifacts;
    bool hasServers = false;
    std::vector<RunnerSettings> servers;
};

std::filesystem::path accountHome();
std::filesystem::path xdgDirectory(const char* envName, const std::filesystem::path& fallbackRelative);
std::filesystem::path defaultRuntimeDir();
std::optional<std::size_t> parsePositiveSize(const std::string& text);
std::optional<float> parseCpuPercent(const std::string& text);
std::string validatePlainAbsolutePath(const std::string& raw, const std::string& label, bool strictNormalized = false);
bool validServerAlias(const std::string& alias);
std::optional<std::string> readOwnedRegularFile(const std::filesystem::path& path, std::size_t maxBytes,
                                                const std::string& label);
std::optional<std::string> backgroundWorkRefusalReason(const std::optional<std::filesystem::path>& statusPath,
                                                       const std::string& jobDescription);
std::filesystem::path resolveCommonGitDir(const std::filesystem::path& repo);
std::vector<RunnerSettings> loadServersConfigFile(const std::filesystem::path& path, bool required);
bool groupIsPrivateToAccount(gid_t gid, uid_t uid);
bool aclGrantsNamedWrite(std::string_view acl, gid_t gid, uid_t uid);
bool accessAclGrantsNamedWrite(const std::filesystem::path& path, gid_t gid, uid_t uid);
std::optional<std::string> storageBasePermissionProblem(uid_t ownerUid, mode_t mode, uid_t accountUid,
                                                        const std::function<bool()>& groupIsPrivate);
std::optional<std::string> verifyStorageBaseMarker(const std::filesystem::path& base,
                                                   const std::filesystem::path& storageDir, std::uint64_t expectedDev,
                                                   std::uint64_t expectedIno);
MutatorSettingsLoaded loadMutatorSettingsFile(const std::filesystem::path& path,
                                              const std::optional<std::filesystem::path>& knownCommonGitDir,
                                              bool required, std::vector<std::string>& warnings);
StandaloneConfigData loadStandaloneConfigFile(const std::filesystem::path& path);
std::pair<CliOptions, std::vector<std::string>> extractGlobalOptions(const std::vector<std::string>& rawArgs);
Config loadConfig(CliOptions options);
int configCommand(const Config& config, const std::vector<std::string>& args);
