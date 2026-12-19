#include "src/config.hpp"
#include "src/host.hpp"
#include "third-party/nlohmann/json.hpp"

#include <algorithm>
#include <array>
#include <cerrno>
#include <charconv>
#include <cmath>
#include <cstdlib>
#include <cstring>
#include <fcntl.h>
#include <grp.h>
#include <iomanip>
#include <iostream>
#include <memory>
#include <mutex>
#include <pwd.h>
#include <set>
#include <stdexcept>
#include <string_view>
#include <sys/stat.h>
#include <sys/xattr.h>
#include <unistd.h>

namespace {

void checkAllowedKeys(const nlohmann::json& object, const std::set<std::string_view>& allowed, const std::string& where)
{
    for (const auto& [key, value] : object.items()) {
        static_cast<void>(value);
        if (allowed.count(key) == 0) {
            throw std::runtime_error("Unknown configuration key '" + key + "' in " + where);
        }
    }
}

std::optional<std::string> readOptionalPlainPath(const nlohmann::json& obj, const char* key, const std::string& label,
                                                 const std::string& pathContext, const std::string& where)
{
    const auto it = obj.find(key);
    if (it == obj.end() || it->is_null()) {
        return std::nullopt;
    }
    if (!it->is_string()) {
        throw std::runtime_error("Expected string or null for " + label + " in " + where);
    }
    return validatePlainAbsolutePath(it->get<std::string>(), pathContext);
}

std::optional<float> readOptionalCpuPercent(const nlohmann::json& obj, const char* key, const std::string& label,
                                            const std::string& where)
{
    const auto it = obj.find(key);
    if (it == obj.end() || it->is_null()) {
        return std::nullopt;
    }
    if (!it->is_number()) {
        throw std::runtime_error("Expected number for " + label + " in " + where);
    }
    const double cpu = it->get<double>();
    if (!std::isfinite(cpu) || cpu < 10.0 || cpu > 100.0) {
        throw std::runtime_error(label + " must be between 10 and 100 in " + where);
    }
    return static_cast<float>(cpu);
}

std::optional<std::int64_t> readOptionalPositiveInt(const nlohmann::json& obj, const char* key,
                                                    const std::string& label, const std::string& where,
                                                    std::optional<std::int64_t> maxValue = std::nullopt)
{
    const auto it = obj.find(key);
    if (it == obj.end() || it->is_null()) {
        return std::nullopt;
    }
    if (!it->is_number_integer()) {
        throw std::runtime_error("Expected positive integer for " + label + " in " + where);
    }
    const auto value = it->get<std::int64_t>();
    if (maxValue) {
        if (value <= 0 || value > *maxValue) {
            throw std::runtime_error(label + " must be between 1 and " + std::to_string(*maxValue) + " in " + where);
        }
    } else if (value <= 0) {
        throw std::runtime_error(label + " must be at least 1 in " + where);
    }
    return value;
}

RunnerSettings parseServerEntry(const nlohmann::json& entry, const std::string& where, float defaultCpuPercent,
                                bool allowExtraPaths, bool strictKeys)
{
    if (!entry.is_object()) {
        throw std::runtime_error("Expected a JSON object for server entry in " + where);
    }
    if (strictKeys) {
        static const std::set<std::string_view> allowed{
            "alias", "directory", "enabled", "cpu_target_percent", "disks", "vm_cache", "failed_vm_artifacts",
            "repositories"};
        checkAllowedKeys(entry, allowed, where);
    }
    if (!entry.contains("alias") || !entry.at("alias").is_string()) {
        throw std::runtime_error("Server entry is missing string field 'alias' in " + where);
    }
    RunnerSettings settings;
    settings.address = entry.at("alias").get<std::string>();
    if (!validServerAlias(settings.address)) {
        throw std::runtime_error("Invalid server alias '" + settings.address + "' in " + where);
    }
    const auto fieldLabel = [&](const char* key) {
        return std::string("'") + key + "' of server '" + settings.address + "'";
    };
    if (auto dir = readOptionalPlainPath(entry, "directory", fieldLabel("directory"),
                                         "directory of server " + settings.address, where)) {
        settings.remoteDirectory = std::move(*dir);
    }
    if (entry.contains("enabled") && !entry.at("enabled").is_null()) {
        if (!entry.at("enabled").is_boolean()) {
            throw std::runtime_error("Expected boolean for " + fieldLabel("enabled") + " in " + where);
        }
        settings.enabled = entry.at("enabled").get<bool>();
    }
    settings.targetCpuPercentage =
        readOptionalCpuPercent(entry, "cpu_target_percent", fieldLabel("cpu_target_percent"), where)
            .value_or(defaultCpuPercent);
    if (allowExtraPaths) {
        if (entry.contains("disks") && !entry.at("disks").is_null()) {
            if (!entry.at("disks").is_array()) {
                throw std::runtime_error("Expected array for " + fieldLabel("disks") + " in " + where);
            }
            for (const auto& item : entry.at("disks")) {
                if (!item.is_string()) {
                    throw std::runtime_error("Expected string path in " + fieldLabel("disks") + " in " + where);
                }
                settings.disks.push_back(
                    validatePlainAbsolutePath(item.get<std::string>(), "disk of server " + settings.address));
            }
        }
        const auto optionalPath = [&](const char* key, std::string& target) {
            if (auto resolved = readOptionalPlainPath(entry, key, fieldLabel(key),
                                                      std::string(key) + " of server " + settings.address, where)) {
                target = std::move(*resolved);
            }
        };
        optionalPath("vm_cache", settings.vmCache);
        optionalPath("failed_vm_artifacts", settings.failedVmArtifacts);
        optionalPath("repositories", settings.repositories);
    }
    return settings;
}

std::vector<RunnerSettings> parseServersArray(const nlohmann::json& serversArray, const std::string& where,
                                              float defaultCpuPercent, bool allowExtraPaths, bool strictKeys)
{
    constexpr std::size_t maxServers = 32;
    if (serversArray.size() > maxServers) {
        throw std::runtime_error("Too many servers in " + where + " (at most 32)");
    }
    std::vector<RunnerSettings> servers;
    std::set<std::string> seen;
    for (const auto& entry : serversArray) {
        auto parsed = parseServerEntry(entry, where, defaultCpuPercent, allowExtraPaths, strictKeys);
        if (!seen.insert(parsed.address).second) {
            throw std::runtime_error("Duplicate server alias '" + parsed.address + "' in " + where);
        }
        servers.push_back(std::move(parsed));
    }
    return servers;
}

}

std::filesystem::path accountHome()
{
    if (const char* envHome = std::getenv("HOME"); envHome != nullptr && envHome[0] == '/') {
        return std::filesystem::path(envHome);
    }
    if (const passwd* pw = getpwuid(getuid()); pw != nullptr && pw->pw_dir != nullptr && pw->pw_dir[0] == '/') {
        return std::filesystem::path(pw->pw_dir);
    }
    throw std::runtime_error("Could not determine the account home directory");
}

std::filesystem::path xdgDirectory(const char* envName, const std::filesystem::path& fallbackRelative)
{
    if (const char* value = std::getenv(envName); value != nullptr && value[0] == '/') {
        return std::filesystem::path(value);
    }
    return accountHome() / fallbackRelative;
}

std::filesystem::path defaultRuntimeDir()
{
    return std::filesystem::path("/run/user/" + std::to_string(getuid())) / "sdscheduler";
}

std::optional<std::size_t> parsePositiveSize(const std::string& text)
{
    if (text.empty() || text.size() > 19 || text.find_first_not_of("0123456789") != std::string::npos) {
        return std::nullopt;
    }
    std::size_t value = 0;
    const auto [end, error] = std::from_chars(text.data(), text.data() + text.size(), value);
    if (error != std::errc{} || end != text.data() + text.size() || value == 0) {
        return std::nullopt;
    }
    return value;
}

std::optional<float> parseCpuPercent(const std::string& text)
{
    if (text.empty() || text.find_first_of(" \t\r\n") != std::string::npos) {
        return std::nullopt;
    }
    char* end = nullptr;
    errno = 0;
    const double value = std::strtod(text.c_str(), &end);
    if (errno != 0 || end != text.c_str() + text.size() || !std::isfinite(value) || value < 10.0 || value > 100.0) {
        return std::nullopt;
    }
    return static_cast<float>(value);
}

std::string validatePlainAbsolutePath(const std::string& raw, const std::string& label, bool strictNormalized)
{
    constexpr std::size_t maxPathBytes = 4096;
    if (raw.empty() || raw.size() > maxPathBytes) {
        throw std::runtime_error(label + " must be a non-empty path up to 4096 bytes");
    }
    if (raw.front() != '/') {
        throw std::runtime_error(label + " must be an absolute path: " + raw);
    }
    for (const unsigned char ch : raw) {
        if (ch == '\0' || ch == ':' || ch < 32 || (ch >= 127 && ch < 160)) {
            throw std::runtime_error(label + " contains disallowed characters: " + raw);
        }
    }
    std::string trimmed = raw;
    if (!strictNormalized) {
        while (trimmed.size() > 1 && trimmed.back() == '/') {
            trimmed.pop_back();
        }
    }
    if (trimmed.size() == 1) {
        throw std::runtime_error(label + " must not be '/': " + raw);
    }
    std::size_t pos = 1;
    while (pos <= trimmed.size()) {
        const auto slash = trimmed.find('/', pos);
        const auto part = trimmed.substr(pos, slash == std::string::npos ? std::string::npos : slash - pos);
        if (part.empty() || part == "." || part == "..") {
            throw std::runtime_error(label + " must be a plain normalized absolute path: " + raw);
        }
        if (slash == std::string::npos) {
            break;
        }
        pos = slash + 1;
    }
    if (strictNormalized && trimmed != raw) {
        throw std::runtime_error(label + " must be a plain normalized absolute path: " + raw);
    }
    return trimmed;
}

bool validServerAlias(const std::string& alias)
{
    if (alias.empty() || alias.size() > 255 || alias == "local" || alias.find("..") != std::string::npos) {
        return false;
    }
    const auto isAlnum = [](char ch) {
        return (ch >= 'a' && ch <= 'z') || (ch >= 'A' && ch <= 'Z') || (ch >= '0' && ch <= '9');
    };
    if (!isAlnum(alias.front())) {
        return false;
    }
    return std::all_of(alias.begin() + 1, alias.end(), [&](char ch) {
        return isAlnum(ch) || ch == '_' || ch == '.' || ch == '@' || ch == '-';
    });
}

// Reads a regular file owned by this account without following symlinks and within `maxBytes`.
// Returns std::nullopt when the file does not exist; throws on unreadable, oversized or untrusted files.
std::optional<std::string> readOwnedRegularFile(const std::filesystem::path& path, std::size_t maxBytes,
                                                const std::string& label)
{
    const int fd = open(path.c_str(), O_RDONLY | O_CLOEXEC | O_NOFOLLOW | O_NONBLOCK);
    if (fd < 0) {
        if (errno == ENOENT) {
            return std::nullopt;
        }
        throw std::runtime_error("Cannot open " + label + " " + path.string() + ": " + std::strerror(errno));
    }
    const FileDescriptor file(fd);
    struct stat info{};
    if (fstat(file.get(), &info) != 0) {
        throw std::runtime_error("Cannot inspect " + label + " " + path.string() + ": " + std::strerror(errno));
    }
    if (!S_ISREG(info.st_mode) || info.st_uid != geteuid()) {
        throw std::runtime_error(label + " " + path.string() + " is not a regular file owned by this account");
    }
    if (info.st_size < 0 || static_cast<std::size_t>(info.st_size) > maxBytes) {
        throw std::runtime_error(label + " " + path.string() + " exceeds the maximum allowed size");
    }
    std::string contents;
    std::array<char, 8192> buffer;
    while (true) {
        const auto count = read(file.get(), buffer.data(), buffer.size());
        if (count < 0 && errno == EINTR) {
            continue;
        }
        if (count < 0) {
            throw std::runtime_error("Cannot read " + label + " " + path.string() + ": " + std::strerror(errno));
        }
        if (count == 0) {
            break;
        }
        if (contents.size() + static_cast<std::size_t>(count) > maxBytes) {
            throw std::runtime_error(label + " " + path.string() + " exceeds the maximum allowed size");
        }
        contents.append(buffer.data(), static_cast<std::size_t>(count));
    }
    return contents;
}

std::optional<std::string> backgroundWorkRefusalReason(const std::optional<std::filesystem::path>& statusPath,
                                                       const std::string& jobDescription)
{
    if (!statusPath || statusPath->empty()) {
        return std::nullopt;
    }
    try {
        constexpr std::size_t maxStatusBytes = 4096;
        const auto raw = readOwnedRegularFile(*statusPath, maxStatusBytes, "background-work status");
        if (!raw) {
            return std::nullopt;
        }
        const auto doc = nlohmann::json::parse(*raw);
        if (!doc.is_object() || !doc.contains("schema") || !doc["schema"].is_number_integer() ||
            doc["schema"].get<int>() != 1 || !doc.contains("available") || !doc["available"].is_boolean()) {
            return "Cannot start " + jobDescription +
                   ": SeedDesk could not verify background work protection status (unexpected status document in " +
                   statusPath->string() +
                   "). Heavy builds and gates are paused until background work protection is restored.";
        }
        if (doc["available"].get<bool>()) {
            return std::nullopt;
        }
        std::string reason = "The background-work control group could not be validated.";
        if (doc.contains("reason") && doc["reason"].is_string()) {
            std::string normalized;
            bool previousSpace = true;
            for (const unsigned char ch : doc["reason"].get<std::string>()) {
                if (ch < 0x20 || ch == 0x7f || ch == ' ' || ch == '\t' || ch == '\r' || ch == '\n') {
                    if (!previousSpace) {
                        normalized.push_back(' ');
                        previousSpace = true;
                    }
                } else {
                    normalized.push_back(static_cast<char>(ch));
                    previousSpace = false;
                }
            }
            while (!normalized.empty() && normalized.back() == ' ') {
                normalized.pop_back();
            }
            if (!normalized.empty()) {
                reason = std::move(normalized);
            }
        }
        return "Cannot start " + jobDescription + ": background work protection is unavailable (" + reason +
               "). Heavy builds and gates are paused so they cannot starve the desktop. "
               "Use Retry in the desktop warning notice once background work protection is restored.";
    } catch (const std::exception& error) {
        return "Cannot start " + jobDescription + ": SeedDesk could not verify background work protection status (" +
               error.what() + "). Heavy builds and gates are paused until background work protection is restored.";
    }
}

std::filesystem::path resolveCommonGitDir(const std::filesystem::path& repo)
{
    // SDScheduler's own configured checkout, which its starter names; Git still reads no system or global file.
    const auto environment = checkoutGitEnvironment();
    const auto output = runLocal({"git", "-C", repo.string(), "rev-parse", "--path-format=absolute", "--git-common-dir"},
                                 {}, -1, &environment);
    if (output.status != 0) {
        throw std::runtime_error("Could not resolve Git common directory for " + repo.string() + ": " + output.said());
    }
    auto text = output.text;
    while (!text.empty() && (text.back() == '\n' || text.back() == '\r')) {
        text.pop_back();
    }
    if (text.empty() || text.front() != '/') {
        throw std::runtime_error("Git returned an invalid common directory for " + repo.string());
    }
    return std::filesystem::weakly_canonical(std::filesystem::path(text));
}

std::vector<RunnerSettings> loadServersConfigFile(const std::filesystem::path& path, bool required)
{
    constexpr std::size_t maxServersBytes = 256 * 1024;
    const auto contents = readOwnedRegularFile(path, maxServersBytes, "servers configuration");
    if (!contents) {
        if (required) {
            throw std::runtime_error("Servers configuration file not found: " + path.string());
        }
        return {};
    }
    nlohmann::json document;
    try {
        document = nlohmann::json::parse(*contents);
    } catch (const nlohmann::json::exception& error) {
        throw std::runtime_error("Invalid JSON in " + path.string() + ": " + error.what());
    }
    if (!document.is_object() || document.value("schema", 0) != 1) {
        throw std::runtime_error("Expected a schema 1 JSON object in " + path.string());
    }
    if (!document.contains("servers")) {
        return {};
    }
    if (!document.at("servers").is_array()) {
        throw std::runtime_error("Expected 'servers' array in " + path.string());
    }
    return parseServersArray(document.at("servers"), path.string(), 100.0f, false, false);
}

bool groupIsPrivateToAccount(gid_t gid, uid_t uid)
{
    std::vector<char> buffer(16384);
    struct passwd account{};
    struct passwd* found = nullptr;
    while (getpwuid_r(uid, &account, buffer.data(), buffer.size(), &found) == ERANGE && buffer.size() < (1u << 20)) {
        buffer.resize(buffer.size() * 2);
    }
    if (found == nullptr || account.pw_gid != gid || account.pw_name == nullptr) {
        return false;
    }
    const std::string name = account.pw_name;

    std::vector<char> groupBuffer(16384);
    struct group entry{};
    struct group* group = nullptr;
    while (getgrgid_r(gid, &entry, groupBuffer.data(), groupBuffer.size(), &group) == ERANGE &&
           groupBuffer.size() < (1u << 20)) {
        groupBuffer.resize(groupBuffer.size() * 2);
    }
    if (group == nullptr) {
        return false;
    }
    for (char** member = group->gr_mem; member != nullptr && *member != nullptr; ++member) {
        if (name != *member) {
            return false;
        }
    }

    // The account database is walked through one process-wide cursor.
    static std::mutex walkMutex;
    const std::lock_guard walkLock(walkMutex);
    setpwent();
    bool alone = true;
    std::vector<char> walkBuffer(16384);
    for (;;) {
        struct passwd other{};
        struct passwd* next = nullptr;
        const int status = getpwent_r(&other, walkBuffer.data(), walkBuffer.size(), &next);
        if (status == ERANGE && walkBuffer.size() < (1u << 20)) {
            walkBuffer.resize(walkBuffer.size() * 2);
            continue;
        }
        if (status == ENOENT || (status == 0 && next == nullptr)) {
            break;
        }
        if (status != 0) {
            alone = false;
            break;
        }
        if (next->pw_gid == gid && next->pw_uid != uid) {
            alone = false;
            break;
        }
    }
    endpwent();
    return alone;
}

// Whether an access control list in the kernel's encoding (linux/posix_acl_xattr.h: a little-endian version, then
// entries of tag, permissions and account or group number) names an account other than uid or a group other than gid
// with write. Anything that cannot be understood counts as naming one.
bool aclGrantsNamedWrite(std::string_view acl, gid_t gid, uid_t uid)
{
    constexpr std::size_t headerBytes = 4;
    constexpr std::size_t entryBytes = 8;
    constexpr std::uint32_t version = 2;
    constexpr std::uint32_t aclUser = 0x02;
    constexpr std::uint32_t aclGroup = 0x08;
    constexpr std::uint32_t aclWrite = 0x02;
    const auto number = [&](std::size_t offset, std::size_t bytes) {
        std::uint32_t value = 0;
        for (std::size_t index = 0; index < bytes; ++index) {
            value |= static_cast<std::uint32_t>(static_cast<unsigned char>(acl[offset + index])) << (8 * index);
        }
        return value;
    };
    if (acl.size() < headerBytes || (acl.size() - headerBytes) % entryBytes != 0 || number(0, 4) != version) {
        return true;
    }
    for (std::size_t offset = headerBytes; offset < acl.size(); offset += entryBytes) {
        const auto tag = number(offset, 2);
        const auto permissions = number(offset + 2, 2);
        const auto id = number(offset + 4, 4);
        const bool namesAnother = (tag == aclUser && id != uid) || (tag == aclGroup && id != gid);
        if (namesAnother && (permissions & aclWrite) != 0) {
            return true;
        }
    }
    return false;
}

// Whether the access control list at path names another account or group with write. A list that cannot be read
// counts as naming one; a folder without a list names none.
bool accessAclGrantsNamedWrite(const std::filesystem::path& path, gid_t gid, uid_t uid)
{
    constexpr auto name = "system.posix_acl_access";
    constexpr std::size_t maxAclBytes = 64 * 1024;
    const auto absent = [] { return errno == ENODATA || errno == EOPNOTSUPP; };
    const auto size = lgetxattr(path.c_str(), name, nullptr, 0);
    if (size < 0) {
        return !absent();
    }
    if (static_cast<std::size_t>(size) > maxAclBytes) {
        return true;
    }
    std::string acl(static_cast<std::size_t>(size), '\0');
    const auto length = lgetxattr(path.c_str(), name, acl.data(), acl.size());
    if (length < 0) {
        return !absent();
    }
    acl.resize(std::min(acl.size(), static_cast<std::size_t>(length)));
    return aclGrantsNamedWrite(acl, gid, uid);
}

// Write-permission policy for a worktree storage base (must match Mutator and merge manager):
// root-owned must be root-writable only.
// Account-owned forbids world-write and allows group-write only when sticky or when the group is
// the account's private group (Ubuntu/Mint default umask) with no other ACL writer.
std::optional<std::string> storageBasePermissionProblem(uid_t ownerUid, mode_t mode, uid_t accountUid,
                                                        const std::function<bool()>& groupIsPrivate)
{
    constexpr auto fix = " Under Settings, Worktree storage, remove it or choose another folder.";
    if (ownerUid == accountUid) {
        if ((mode & S_IWOTH) != 0) {
            return std::string("everyone can write to it; run chmod o-w on it.") + fix;
        }
        if ((mode & S_IWGRP) != 0 && (mode & S_ISVTX) == 0 && !groupIsPrivate()) {
            return std::string("other accounts can write to it through its group or its access control list; run "
                               "chmod g-w or chmod +t on it.") +
                fix;
        }
        return std::nullopt;
    }
    if (ownerUid == 0) {
        if ((mode & (S_IWGRP | S_IWOTH)) != 0) {
            return std::string("it belongs to root but others can write to it; run chmod go-w on it.") + fix;
        }
        return std::nullopt;
    }
    return std::string("it belongs to another account.") + fix;
}

// Verifies a storage base directory matches SeedDesk's `.seeddesk-storage-v1` repository marker
// (scripts/cache_maintenance.py reads it too), without creating anything on unmounted paths.
std::optional<std::string> verifyStorageBaseMarker(const std::filesystem::path& base,
                                                   const std::filesystem::path& storageDir, std::uint64_t expectedDev,
                                                   std::uint64_t expectedIno)
{
    constexpr std::size_t maxMarkerBytes = 512;
    const std::unique_ptr<char, decltype(&std::free)> resolvedBase(realpath(base.c_str(), nullptr), &std::free);
    if (!resolvedBase || base.string() != resolvedBase.get()) {
        return "its path is missing or leads somewhere else";
    }
    struct stat baseInfo{};
    if (lstat(base.c_str(), &baseInfo) != 0 || !S_ISDIR(baseInfo.st_mode)) {
        return "its path is missing or leads somewhere else";
    }
    if (auto problem = storageBasePermissionProblem(baseInfo.st_uid, baseInfo.st_mode, geteuid(), [&] {
            return !accessAclGrantsNamedWrite(base, baseInfo.st_gid, geteuid()) &&
                groupIsPrivateToAccount(baseInfo.st_gid, geteuid());
        })) {
        return problem;
    }
    const int dirFd = open(storageDir.c_str(), O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC);
    if (dirFd < 0) {
        return errno == ENOENT ? "it is missing or its disk is not mounted" : "it cannot be opened";
    }
    const FileDescriptor dir(dirFd);
    struct stat opened{};
    struct stat named{};
    if (fstat(dir.get(), &opened) != 0 || lstat(storageDir.c_str(), &named) != 0 || opened.st_uid != geteuid() ||
        !S_ISDIR(named.st_mode) || opened.st_dev != named.st_dev || opened.st_ino != named.st_ino) {
        return "it is not a private directory of this account";
    }
    const int markerFd = openat(dir.get(), ".seeddesk-storage-v1", O_RDONLY | O_CLOEXEC | O_NOFOLLOW | O_NONBLOCK);
    if (markerFd < 0) {
        return errno == ENOENT ? "the Mutator has not set it up for this repository"
                               : "its repository mark cannot be read";
    }
    const FileDescriptor marker(markerFd);
    struct stat markInfo{};
    if (fstat(marker.get(), &markInfo) != 0 || !S_ISREG(markInfo.st_mode) || markInfo.st_uid != geteuid() ||
        markInfo.st_nlink != 1 || markInfo.st_size <= 0 || static_cast<std::size_t>(markInfo.st_size) > maxMarkerBytes) {
        return "its repository mark is not a private file of this account";
    }
    std::string contents(static_cast<std::size_t>(markInfo.st_size), '\0');
    std::size_t offset = 0;
    while (offset < contents.size()) {
        const auto count = read(marker.get(), contents.data() + offset, contents.size() - offset);
        if (count < 0 && errno == EINTR) {
            continue;
        }
        if (count <= 0) {
            return "its repository mark cannot be read";
        }
        offset += static_cast<std::size_t>(count);
    }
    try {
        const auto document = nlohmann::json::parse(contents);
        if (!document.is_object() || document.value("schema", 0) != 1 || !document.contains("git_device") ||
            !document.contains("git_inode") || !document.at("git_device").is_number_unsigned() ||
            !document.at("git_inode").is_number_unsigned()) {
            return "its repository mark is damaged";
        }
        if (document.at("git_device").get<std::uint64_t>() != expectedDev ||
            document.at("git_inode").get<std::uint64_t>() != expectedIno) {
            return "it is set up for another repository";
        }
    } catch (const nlohmann::json::exception&) {
        return "its repository mark is damaged";
    }
    return std::nullopt;
}

MutatorSettingsLoaded loadMutatorSettingsFile(const std::filesystem::path& path,
                                              const std::optional<std::filesystem::path>& knownCommonGitDir,
                                              bool required, std::vector<std::string>& warnings)
{
    constexpr std::size_t maxSettingsBytes = 64 * 1024;
    constexpr std::size_t maxBases = 16;
    MutatorSettingsLoaded result;
    std::optional<std::string> contents;
    try {
        contents = readOwnedRegularFile(path, maxSettingsBytes, "Mutator settings");
    } catch (const std::exception& error) {
        if (required) {
            throw;
        }
        warnings.push_back(error.what());
        return result;
    }
    if (!contents) {
        if (required) {
            throw std::runtime_error("Mutator settings file not found: " + path.string());
        }
        return result;
    }
    nlohmann::json document;
    try {
        document = nlohmann::json::parse(*contents);
    } catch (const nlohmann::json::exception& error) {
        if (required) {
            throw std::runtime_error("Invalid JSON in " + path.string() + ": " + error.what());
        }
        warnings.push_back("Ignoring unreadable Mutator settings " + path.string() + ": " + error.what());
        return result;
    }
    if (!document.is_object() || document.value("schema", 0) != 1) {
        const auto message = "Expected a schema 1 JSON object in " + path.string();
        if (required) {
            throw std::runtime_error(message);
        }
        warnings.push_back("Ignoring " + message);
        return result;
    }
    result.found = true;
    if (document.contains("cpu_target_percent") && !document.at("cpu_target_percent").is_null()) {
        if (document.at("cpu_target_percent").is_number()) {
            const double cpu = document.at("cpu_target_percent").get<double>();
            if (std::isfinite(cpu) && cpu >= 10.0 && cpu <= 100.0) {
                result.cpuTargetPercent = static_cast<float>(cpu);
            } else {
                warnings.push_back("Ignoring out-of-range cpu_target_percent in " + path.string());
            }
        } else {
            warnings.push_back("Ignoring non-numeric cpu_target_percent in " + path.string());
        }
    }
    if (document.contains("worktree_storage_bases") && document.at("worktree_storage_bases").is_array() &&
        !document.at("worktree_storage_bases").empty()) {
        std::optional<std::filesystem::path> common = knownCommonGitDir;
        if (!common && path.parent_path().filename() == "seeddesk" &&
            path.parent_path().parent_path().filename() == ".git") {
            common = path.parent_path().parent_path();
        }
        if (!common || common->filename() != ".git" || common->parent_path().filename().empty()) {
            warnings.push_back("Skipped worktree_storage_bases in " + path.string() +
                               ": pass --repo to verify repository storage markers");
            return result;
        }
        struct stat commonInfo{};
        if (lstat(common->c_str(), &commonInfo) != 0) {
            warnings.push_back("Skipped worktree_storage_bases in " + path.string() +
                               ": could not stat Git directory " + common->string());
            return result;
        }
        const auto repoName = common->parent_path().filename();
        std::set<std::string> seen;
        std::size_t index = 0;
        for (const auto& entry : document.at("worktree_storage_bases")) {
            if (index++ >= maxBases) {
                warnings.push_back("Skipped extra worktree_storage_bases entry beyond the limit of 16 in " +
                                   path.string());
                continue;
            }
            if (!entry.is_string()) {
                warnings.push_back("Skipped non-string worktree_storage_bases entry in " + path.string());
                continue;
            }
            const auto raw = entry.get<std::string>();
            std::string validated;
            try {
                validated = validatePlainAbsolutePath(raw, "worktree_storage_bases entry", true);
            } catch (const std::exception& error) {
                warnings.push_back(std::string("Skipped storage base: ") + error.what());
                continue;
            }
            if (!seen.insert(validated).second) {
                warnings.push_back("Skipped duplicate storage base " + validated);
                continue;
            }
            const std::filesystem::path base(validated);
            const auto storageDir = base / ".seeddesk-mutator-worktrees" / repoName;
            if (const auto problem = verifyStorageBaseMarker(
                    base, storageDir, static_cast<std::uint64_t>(commonInfo.st_dev),
                    static_cast<std::uint64_t>(commonInfo.st_ino))) {
                warnings.push_back("Skipped storage base " + validated + ": " + *problem);
                continue;
            }
            result.storageBases.push_back(
                {storageDir, storageDir / ".seeddesk-private" / "sdscheduler" / "workspaces"});
        }
    }
    return result;
}

StandaloneConfigData loadStandaloneConfigFile(const std::filesystem::path& path)
{
    constexpr std::size_t maxConfigBytes = 256 * 1024;
    const auto contents = readOwnedRegularFile(path, maxConfigBytes, "configuration file");
    if (!contents) {
        throw std::runtime_error("Configuration file not found: " + path.string());
    }
    nlohmann::json document;
    try {
        document = nlohmann::json::parse(*contents);
    } catch (const nlohmann::json::exception& error) {
        throw std::runtime_error("Invalid JSON in " + path.string() + ": " + error.what());
    }
    if (!document.is_object()) {
        throw std::runtime_error("Expected a JSON object in " + path.string());
    }
    static const std::set<std::string_view> allowedTop{
        "schema", "state_dir", "runtime_dir", "socket", "proof_store", "history_dir", "extra_builds_log",
        "vm_overlays_dir", "servers_config", "mutator_settings", "max_active_requests", "run_time_limit_seconds",
        "job_memory_limit_mib", "idle_slice_priority", "rediscovery_interval_seconds", "retention", "local", "servers"};
    checkAllowedKeys(document, allowedTop, path.string());
    if (document.value("schema", 0) != 1) {
        throw std::runtime_error("Expected \"schema\": 1 in " + path.string());
    }
    StandaloneConfigData data;
    const auto where = path.string();
    const auto optPath = [&](const char* key, std::optional<std::filesystem::path>& target) {
        if (auto resolved = readOptionalPlainPath(document, key, std::string("'") + key + "'", key, where)) {
            target = std::move(*resolved);
        }
    };
    optPath("state_dir", data.stateDir);
    optPath("runtime_dir", data.runtimeDir);
    optPath("socket", data.socketPath);
    optPath("admin_socket", data.adminSocketPath);
    optPath("proof_store", data.proofStore);
    optPath("shared_proof_dir", data.sharedProofDir);
    optPath("history_dir", data.historyDir);
    optPath("extra_builds_log", data.extraBuildsLog);
    optPath("vm_overlays_dir", data.vmOverlaysDir);
    optPath("servers_config", data.serversConfig);
    optPath("mutator_settings", data.mutatorSettings);
    if (const auto value = readOptionalPositiveInt(document, "max_active_requests", "'max_active_requests'", where)) {
        data.maxActiveRequests = static_cast<std::size_t>(*value);
    }
    if (const auto value =
            readOptionalPositiveInt(document, "run_time_limit_seconds", "'run_time_limit_seconds'", where)) {
        data.runTimeLimit = std::chrono::seconds{*value};
    }
    if (const auto value = readOptionalPositiveInt(document, "job_memory_limit_mib", "'job_memory_limit_mib'", where,
                                                   1'048'576)) {
        data.jobMemoryLimitBytes = (*value) * mib;
    }
    if (document.contains("idle_slice_priority") && !document.at("idle_slice_priority").is_null()) {
        if (!document.at("idle_slice_priority").is_boolean()) {
            throw std::runtime_error("Expected boolean for 'idle_slice_priority' in " + where);
        }
        data.idleSlicePriority = document.at("idle_slice_priority").get<bool>();
    }
    if (const auto value = readOptionalPositiveInt(document, "rediscovery_interval_seconds",
                                                   "'rediscovery_interval_seconds'", where, 86400)) {
        data.rediscoveryInterval = std::chrono::seconds{*value};
    }
    if (document.contains("retention") && !document.at("retention").is_null()) {
        const auto& retention = document.at("retention");
        if (!retention.is_object()) {
            throw std::runtime_error("Expected JSON object for 'retention' in " + where);
        }
        static const std::set<std::string_view> allowedRetention{
            "max_log_dirs", "log_max_age_days", "log_max_mib", "max_failed_vm_artifacts",
            "failed_vm_artifacts_max_age_days", "max_retained_requests"};
        checkAllowedKeys(retention, allowedRetention, where + " (retention)");
        const auto optPosInt = [&](const char* key) {
            return readOptionalPositiveInt(retention, key, std::string("'retention.") + key + "'", where);
        };
        if (const auto value = optPosInt("max_log_dirs")) {
            data.maxRetainedLogDirs = static_cast<std::size_t>(*value);
        }
        if (const auto value = optPosInt("log_max_age_days")) {
            data.retainedLogMaxAge = std::chrono::hours{static_cast<long long>(*value) * 24};
        }
        if (const auto value = optPosInt("log_max_mib")) {
            data.retainedLogMaxBytes = static_cast<std::uint64_t>(*value) * static_cast<std::uint64_t>(mib);
        }
        if (const auto value = optPosInt("max_failed_vm_artifacts")) {
            data.maxRetainedVmArtifacts = static_cast<std::size_t>(*value);
        }
        if (const auto value = optPosInt("failed_vm_artifacts_max_age_days")) {
            data.retainedVmArtifactMaxAge = std::chrono::hours{static_cast<long long>(*value) * 24};
        }
        if (const auto value = optPosInt("max_retained_requests")) {
            data.maxRetainedRequests = static_cast<std::size_t>(*value);
        }
    }
    if (document.contains("local") && !document.at("local").is_null()) {
        const auto& local = document.at("local");
        if (!local.is_object()) {
            throw std::runtime_error("Expected JSON object for 'local' in " + where);
        }
        static const std::set<std::string_view> allowedLocal{
            "disks", "cpu_target_percent", "vm_cache", "failed_vm_artifacts"};
        checkAllowedKeys(local, allowedLocal, where + " (local)");
        if (local.contains("disks") && !local.at("disks").is_null()) {
            if (!local.at("disks").is_array()) {
                throw std::runtime_error("Expected array for 'local.disks' in " + where);
            }
            data.hasLocalDisks = true;
            for (const auto& disk : local.at("disks")) {
                if (!disk.is_string()) {
                    throw std::runtime_error("Expected string path in 'local.disks' in " + where);
                }
                data.localDisks.push_back(validatePlainAbsolutePath(disk.get<std::string>(), "local.disks entry"));
            }
        }
        if (const auto cpu = readOptionalCpuPercent(local, "cpu_target_percent", "'local.cpu_target_percent'", where)) {
            data.localCpuPercent = *cpu;
        }
        if (auto resolved = readOptionalPlainPath(local, "vm_cache", "'local.vm_cache'", "local.vm_cache", where)) {
            data.localVmCache = std::move(*resolved);
        }
        if (auto resolved = readOptionalPlainPath(local, "failed_vm_artifacts", "'local.failed_vm_artifacts'",
                                                  "local.failed_vm_artifacts", where)) {
            data.localFailedVmArtifacts = std::move(*resolved);
        }
    }
    if (document.contains("servers") && !document.at("servers").is_null()) {
        if (!document.at("servers").is_array()) {
            throw std::runtime_error("Expected array for 'servers' in " + where);
        }
        data.hasServers = true;
        data.servers = parseServersArray(document.at("servers"), where, 90.0f, true, true);
    }
    return data;
}

std::pair<CliOptions, std::vector<std::string>> extractGlobalOptions(const std::vector<std::string>& rawArgs)
{
    CliOptions options;
    std::vector<std::string> remaining;
    bool literalOnly = false;
    for (std::size_t i = 0; i < rawArgs.size(); ++i) {
        const auto& arg = rawArgs[i];
        if (literalOnly) {
            remaining.push_back(arg);
            continue;
        }
        if (arg == "--") {
            literalOnly = true;
            if (!remaining.empty() && remaining.front() == "run") {
                remaining.push_back(arg);
            }
            continue;
        }
        if (arg == "--no-config") {
            options.noConfig = true;
            continue;
        }
        auto splitFlag = [&](std::string_view name) -> std::optional<std::string> {
            if (arg == name) {
                if (i + 1 >= rawArgs.size()) {
                    throw UsageError(std::string("Missing value for ") + std::string(name));
                }
                return rawArgs[++i];
            }
            if (arg.size() > name.size() && arg.compare(0, name.size(), name) == 0 && arg[name.size()] == '=') {
                return arg.substr(name.size() + 1);
            }
            return std::nullopt;
        };
        const auto takePath = [&](std::string_view name, std::optional<std::filesystem::path>& target) {
            if (const auto value = splitFlag(name)) {
                if (value->empty()) {
                    throw UsageError(std::string(name) + " must not be empty");
                }
                target = std::filesystem::path(absolutePath(*value));
                return true;
            }
            return false;
        };
        if (takePath("--config", options.configPath) || takePath("--repo", options.repoPath) ||
            takePath("--runtime-dir", options.runtimeDir) || takePath("--socket", options.socketPath) ||
            takePath("--admin-socket", options.adminSocketPath) ||
            takePath("--state-dir", options.stateDir) || takePath("--proof-store", options.proofStore) ||
            takePath("--shared-proof-dir", options.sharedProofDir) ||
            takePath("--history-dir", options.historyDir) || takePath("--extra-builds-log", options.extraBuildsLog) ||
            takePath("--servers-config", options.serversConfig) ||
            takePath("--mutator-settings", options.mutatorSettings) || takePath("--vm-cache", options.vmCache) ||
            takePath("--failed-vm-artifacts", options.failedVmArtifacts) ||
            takePath("--vm-overlays-dir", options.vmOverlaysDir)) {
            continue;
        }
        if (const auto disk = splitFlag("--local-disk")) {
            if (disk->empty()) {
                throw UsageError("--local-disk must not be empty");
            }
            options.localDisks.push_back(std::filesystem::path(absolutePath(*disk)));
            continue;
        }
        if (const auto cpu = splitFlag("--local-cpu-percent")) {
            const auto parsed = parseCpuPercent(*cpu);
            if (!parsed) {
                throw UsageError("--local-cpu-percent must be a number between 10 and 100");
            }
            options.localCpuPercent = *parsed;
            continue;
        }
        if (const auto slots = splitFlag("--max-active-requests")) {
            const auto parsed = parsePositiveSize(*slots);
            if (!parsed) {
                throw UsageError("--max-active-requests must be a positive integer");
            }
            options.maxActiveRequests = *parsed;
            continue;
        }
        if (const auto limit = splitFlag("--run-time-limit")) {
            const auto parsed = parsePositiveSize(*limit);
            if (!parsed) {
                throw UsageError("--run-time-limit must be a positive number of seconds");
            }
            options.runTimeLimit = std::chrono::seconds{static_cast<long long>(*parsed)};
            continue;
        }
        remaining.push_back(arg);
    }
    return {std::move(options), std::move(remaining)};
}

Config loadConfig(CliOptions options)
{
    const auto envPath = [](const char* name) -> std::optional<std::filesystem::path> {
        if (const char* value = std::getenv(name); value != nullptr && value[0] != '\0') {
            return std::filesystem::path(absolutePath(value));
        }
        return std::nullopt;
    };
    if (!options.configPath && !options.noConfig) {
        options.configPath = envPath("SDSCHEDULER_CONFIG");
    }
    if (!options.socketPath) {
        options.socketPath = envPath("SDSCHEDULER_SOCKET");
    }
    if (!options.adminSocketPath) {
        options.adminSocketPath = envPath("SDSCHEDULER_ADMIN_SOCKET");
    }
    if (!options.stateDir) {
        options.stateDir = envPath("SDSCHEDULER_STATE_DIR");
    }
    if (!options.proofStore) {
        options.proofStore = envPath("SDSCHEDULER_PROOF_STORE");
    }
    if (!options.sharedProofDir) {
        options.sharedProofDir = envPath("SDSCHEDULER_SHARED_PROOF_DIR");
    }

    Config config;
    config.local.address = "local";
    config.local.targetCpuPercentage = 80.0f;
    if (const auto statusPath = envPath("SEEDDESK_BACKGROUND_WORK_STATUS_PATH")) {
        config.backgroundWorkStatusPath = *statusPath;
    } else if (const auto xdgRuntime = envPath("XDG_RUNTIME_DIR")) {
        config.backgroundWorkStatusPath = *xdgRuntime / "seeddesk" / "background-work-status-v1.json";
    }

    if (options.repoPath) {
        config.repoRoot = *options.repoPath;
        config.commonGitDir = resolveCommonGitDir(*options.repoPath);
    }

    // Standalone config: loaded when explicitly requested, or implicitly outside --repo mode when present.
    StandaloneConfigData fileData;
    if (options.configPath) {
        config.configFile = *options.configPath;
        fileData = loadStandaloneConfigFile(*options.configPath);
    } else if (!options.noConfig && !options.repoPath) {
        const auto defaultConfig = xdgDirectory("XDG_CONFIG_HOME", ".config") / "sdscheduler" / "config.json";
        std::error_code error;
        if (std::filesystem::exists(defaultConfig, error) && !error) {
            config.configFile = defaultConfig;
            fileData = loadStandaloneConfigFile(defaultConfig);
        }
    }

    if (options.stateDir) {
        config.stateDir = *options.stateDir;
    } else if (fileData.stateDir) {
        config.stateDir = *fileData.stateDir;
    } else if (config.commonGitDir) {
        config.stateDir = *config.commonGitDir / "seeddesk" / "sdscheduler";
    } else {
        config.stateDir = xdgDirectory("XDG_STATE_HOME", ".local/state") / "sdscheduler";
    }

    config.proofPath = options.proofStore ? *options.proofStore
                                          : (fileData.proofStore ? *fileData.proofStore : config.stateDir / "proofs.txt");
    if (options.sharedProofDir) {
        config.sharedProofDir = *options.sharedProofDir;
    } else if (fileData.sharedProofDir) {
        config.sharedProofDir = *fileData.sharedProofDir;
    } else if (config.commonGitDir) {
        config.sharedProofDir = *config.commonGitDir / "seeddesk" / "proofs";
    } else {
        config.sharedProofDir = config.stateDir / "proofs";
    }
    config.historyPath = options.historyDir ? *options.historyDir
                                            : (fileData.historyDir ? *fileData.historyDir : config.stateDir / "history");
    config.extraBuildsPath = options.extraBuildsLog
        ? *options.extraBuildsLog
        : (fileData.extraBuildsLog ? *fileData.extraBuildsLog : config.stateDir / "extra-builds.csv");
    config.fallbackLocalDisk = config.stateDir / "workspaces";

    const auto defaultRun = defaultRuntimeDir();
    const bool explicitRuntime = options.runtimeDir.has_value() || fileData.runtimeDir.has_value();
    config.runtimeDir = options.runtimeDir ? *options.runtimeDir : (fileData.runtimeDir ? *fileData.runtimeDir : defaultRun);
    if (options.socketPath) {
        config.socketPath = *options.socketPath;
    } else if (fileData.socketPath) {
        config.socketPath = *fileData.socketPath;
    } else if (config.commonGitDir && !explicitRuntime) {
        config.socketPath = config.stateDir / "socket";
    } else {
        config.socketPath = config.runtimeDir / "socket";
    }
    if (options.adminSocketPath) {
        config.adminSocketPath = *options.adminSocketPath;
    } else if (fileData.adminSocketPath) {
        config.adminSocketPath = *fileData.adminSocketPath;
    } else {
        config.adminSocketPath = config.socketPath.parent_path() / "admin" / "sdscheduler-admin.sock";
    }
    if (config.socketPath == config.stateDir / "socket") {
        config.sandboxSocketPath = config.stateDir / "sandbox" / "socket";
    }
    if (config.socketPath == config.runtimeDir / "socket") {
        config.lockPath = config.runtimeDir / "lock";
    } else if (config.socketPath.filename() == "socket") {
        config.lockPath = config.socketPath.parent_path() / "lock";
    } else {
        config.lockPath = std::filesystem::path(config.socketPath.string() + ".lock");
    }
    if (explicitRuntime) {
        config.sshControlDir = config.runtimeDir;
    } else if (config.socketPath == defaultRun / "socket") {
        config.sshControlDir = defaultRun;
    } else {
        config.sshControlDir = defaultRun / ("i-" + shortHash(config.socketPath.string()).substr(0, 8));
    }

    // Leave vmOverlaysDir empty unless explicitly overridden so each runner creates an unpredictable
    // private /dev/shm/sds-vm-overlays-<uid>-<random> directory instead of depending on a fixed name.
    if (options.vmOverlaysDir) {
        config.vmOverlaysDir = *options.vmOverlaysDir;
    } else if (fileData.vmOverlaysDir) {
        config.vmOverlaysDir = *fileData.vmOverlaysDir;
    }

    if (options.maxActiveRequests) {
        config.maxActiveRequests = *options.maxActiveRequests;
    } else if (fileData.maxActiveRequests) {
        config.maxActiveRequests = *fileData.maxActiveRequests;
    }
    if (options.runTimeLimit) {
        config.runTimeLimit = *options.runTimeLimit;
    } else if (fileData.runTimeLimit) {
        config.runTimeLimit = *fileData.runTimeLimit;
    }
    if (fileData.jobMemoryLimitBytes) {
        config.jobMemoryLimitBytes = *fileData.jobMemoryLimitBytes;
    }
    if (fileData.idleSlicePriority) {
        config.idleSlicePriority = *fileData.idleSlicePriority;
    }
    if (fileData.rediscoveryInterval) {
        config.rediscoveryInterval = *fileData.rediscoveryInterval;
    }
    if (fileData.maxRetainedLogDirs) {
        config.maxRetainedLogDirs = *fileData.maxRetainedLogDirs;
    }
    if (fileData.retainedLogMaxAge) {
        config.retainedLogMaxAge = *fileData.retainedLogMaxAge;
    }
    if (fileData.retainedLogMaxBytes) {
        config.retainedLogMaxBytes = *fileData.retainedLogMaxBytes;
    }
    if (fileData.maxRetainedVmArtifacts) {
        config.maxRetainedVmArtifacts = *fileData.maxRetainedVmArtifacts;
    }
    if (fileData.retainedVmArtifactMaxAge) {
        config.retainedVmArtifactMaxAge = *fileData.retainedVmArtifactMaxAge;
    }
    if (fileData.maxRetainedRequests) {
        config.maxRetainedRequests = *fileData.maxRetainedRequests;
    }

    // SeedDesk mutator-settings.json (CLI > config.json > implicit --repo default unless --no-config).
    MutatorSettingsLoaded mutatorLoaded;
    bool explicitMutatorCli = false;
    if (options.mutatorSettings) {
        explicitMutatorCli = true;
        config.mutatorSettingsFile = *options.mutatorSettings;
        mutatorLoaded = loadMutatorSettingsFile(*options.mutatorSettings, config.commonGitDir, true, config.warnings);
    } else if (fileData.mutatorSettings) {
        config.mutatorSettingsFile = *fileData.mutatorSettings;
        mutatorLoaded = loadMutatorSettingsFile(*fileData.mutatorSettings, config.commonGitDir, true, config.warnings);
    } else if (config.commonGitDir && !options.noConfig) {
        const auto candidate = *config.commonGitDir / "seeddesk" / "mutator-settings.json";
        mutatorLoaded = loadMutatorSettingsFile(candidate, config.commonGitDir, false, config.warnings);
        if (mutatorLoaded.found) {
            config.mutatorSettingsFile = candidate;
        }
    }
    config.verifiedStorageBases = std::move(mutatorLoaded.storageBases);

    if (options.localCpuPercent) {
        config.local.targetCpuPercentage = *options.localCpuPercent;
    } else if (explicitMutatorCli && mutatorLoaded.cpuTargetPercent) {
        config.local.targetCpuPercentage = *mutatorLoaded.cpuTargetPercent;
    } else if (fileData.localCpuPercent) {
        config.local.targetCpuPercentage = *fileData.localCpuPercent;
    } else if (mutatorLoaded.cpuTargetPercent) {
        config.local.targetCpuPercentage = *mutatorLoaded.cpuTargetPercent;
    }

    if (!options.localDisks.empty()) {
        for (const auto& disk : options.localDisks) {
            config.local.disks.push_back(disk.string());
        }
    } else if (fileData.hasLocalDisks) {
        config.local.disks = fileData.localDisks;
        if (explicitMutatorCli) {
            for (const auto& base : config.verifiedStorageBases) {
                config.local.disks.push_back(base.workspacesDir.string());
            }
        }
    } else {
        config.local.disks.push_back(config.fallbackLocalDisk.string());
        for (const auto& base : config.verifiedStorageBases) {
            config.local.disks.push_back(base.workspacesDir.string());
        }
    }

    // A Git repository's guest images are beside its main checkout's harness,
    // where the Mutator's VM labs and the flake hunt look for them too.
    const auto ownVmCache = config.commonGitDir && config.commonGitDir->filename() == ".git"
        ? config.commonGitDir->parent_path() / "tests" / "vm" / "cache"
        : config.stateDir / "vm-cache";
    config.local.vmCache = options.vmCache
        ? options.vmCache->string()
        : (fileData.localVmCache ? *fileData.localVmCache : ownVmCache.string());
    config.local.failedVmArtifacts = options.failedVmArtifacts
        ? options.failedVmArtifacts->string()
        : (fileData.localFailedVmArtifacts ? *fileData.localFailedVmArtifacts
                                           : (config.stateDir / "failed-vm-artifacts").string());

    // Remote servers (CLI --servers-config > config.json servers_config + servers > implicit --repo gate-runner-servers.json).
    if (options.serversConfig) {
        config.serversConfigFile = *options.serversConfig;
        config.servers = loadServersConfigFile(*options.serversConfig, true);
    } else {
        if (fileData.serversConfig) {
            config.serversConfigFile = *fileData.serversConfig;
            config.servers = loadServersConfigFile(*fileData.serversConfig, true);
        } else if (config.commonGitDir && !options.noConfig && !fileData.hasServers) {
            const auto candidate = xdgDirectory("XDG_CONFIG_HOME", ".config") / "seeddesk" / "gate-runner-servers.json";
            std::error_code error;
            if (std::filesystem::exists(candidate, error) && !error) {
                config.serversConfigFile = candidate;
                config.servers = loadServersConfigFile(candidate, false);
            }
        }
        if (fileData.hasServers) {
            for (const auto& entry : fileData.servers) {
                const auto existing = std::find_if(config.servers.begin(), config.servers.end(), [&](const auto& item) {
                    return item.address == entry.address;
                });
                if (existing != config.servers.end()) {
                    *existing = entry;
                } else {
                    config.servers.push_back(entry);
                }
            }
        }
    }

    return config;
}

int configCommand(const Config& config, const std::vector<std::string>& args)
{
    bool asJson = false;
    if (args.size() == 2 && args[1] == "--json") {
        asJson = true;
    } else if (args.size() != 1) {
        std::cerr << "Usage: SDScheduler config [--json]\n";
        return 2;
    }
    if (asJson) {
        using Json = nlohmann::json;
        const auto optStr = [](const std::optional<std::filesystem::path>& value) -> Json {
            return value ? Json(value->string()) : Json(nullptr);
        };
        auto servers = Json::array();
        for (const auto& server : config.servers) {
            Json item{{"alias", server.address},
                      {"enabled", server.enabled},
                      {"cpu_target_percent", server.targetCpuPercentage},
                      {"directory", server.remoteDirectory ? Json(*server.remoteDirectory) : Json(nullptr)}};
            if (!server.disks.empty()) {
                item["disks"] = server.disks;
            }
            if (!server.vmCache.empty()) {
                item["vm_cache"] = server.vmCache;
            }
            if (!server.failedVmArtifacts.empty()) {
                item["failed_vm_artifacts"] = server.failedVmArtifacts;
            }
            if (!server.repositories.empty()) {
                item["repositories"] = server.repositories;
            }
            servers.push_back(std::move(item));
        }
        Json output{
            {"config_file", optStr(config.configFile)},
            {"repo_root", optStr(config.repoRoot)},
            {"common_git_dir", optStr(config.commonGitDir)},
            {"servers_config", optStr(config.serversConfigFile)},
            {"mutator_settings", optStr(config.mutatorSettingsFile)},
            {"runtime_dir", config.runtimeDir.string()},
            {"socket", config.socketPath.string()},
            {"admin_socket", config.adminSocketPath.string()},
            {"sandbox_socket",
             config.sandboxSocketPath.empty() ? Json(nullptr) : Json(config.sandboxSocketPath.string())},
            {"lock", config.lockPath.string()},
            {"ssh_control_dir", config.sshControlDir.string()},
            {"state_dir", config.stateDir.string()},
            {"proof_store", config.proofPath.string()},
            {"shared_proof_dir", config.sharedProofDir.string()},
            {"history_dir", config.historyPath.string()},
            {"extra_builds_log", config.extraBuildsPath.string()},
            {"vm_overlays_dir", config.vmOverlaysDir.empty() ? Json(nullptr) : Json(config.vmOverlaysDir.string())},
            {"max_active_requests", config.maxActiveRequests},
            {"run_time_limit_seconds", config.runTimeLimit.count()},
            {"job_memory_limit_mib", config.jobMemoryLimitBytes / mib},
            {"idle_slice_priority", config.idleSlicePriority},
            {"rediscovery_interval_seconds", config.rediscoveryInterval.count()},
            {"retention",
             {{"max_log_dirs", config.maxRetainedLogDirs},
              {"log_max_age_days", config.retainedLogMaxAge.count() / 24},
              {"log_max_mib", config.retainedLogMaxBytes / static_cast<std::uint64_t>(mib)},
              {"max_failed_vm_artifacts", config.maxRetainedVmArtifacts},
              {"failed_vm_artifacts_max_age_days", config.retainedVmArtifactMaxAge.count() / 24},
              {"max_retained_requests", config.maxRetainedRequests}}},
            {"local",
             {{"disks", config.local.disks},
              {"cpu_target_percent", config.local.targetCpuPercentage},
              {"vm_cache", config.local.vmCache},
              {"failed_vm_artifacts", config.local.failedVmArtifacts}}},
            {"servers", std::move(servers)},
            {"warnings", config.warnings},
        };
        std::cout << output.dump(2) << '\n';
        return 0;
    }

    const auto showOpt = [](const char* label, const std::optional<std::filesystem::path>& value) {
        std::cout << label << (value ? value->string() : "(none)") << '\n';
    };
    showOpt("Config file:        ", config.configFile);
    showOpt("Repository:         ", config.repoRoot);
    showOpt("Common Git dir:     ", config.commonGitDir);
    showOpt("Servers config:     ", config.serversConfigFile);
    showOpt("Mutator settings:   ", config.mutatorSettingsFile);
    std::cout << "Socket:             " << config.socketPath.string() << '\n'
              << "Admin socket:       " << config.adminSocketPath.string() << '\n'
              << "Sandbox socket:     "
              << (config.sandboxSocketPath.empty() ? "(none)" : config.sandboxSocketPath.string()) << '\n'
              << "Lock:               " << config.lockPath.string() << '\n'
              << "SSH control dir:    " << config.sshControlDir.string() << '\n'
              << "State dir:          " << config.stateDir.string() << '\n'
              << "Proof store:        " << config.proofPath.string() << '\n'
              << "Shared proof dir:   " << config.sharedProofDir.string() << '\n'
              << "History dir:        " << config.historyPath.string() << '\n'
              << "Extra builds log:   " << config.extraBuildsPath.string() << '\n'
              << "VM overlays dir:    "
              << (config.vmOverlaysDir.empty() ? "(auto: /dev/shm/sds-vm-overlays-<uid>-<random>)"
                                               : config.vmOverlaysDir.string())
              << '\n'
              << "Max active reqs:    " << config.maxActiveRequests << '\n'
              << "Run time limit:     " << formatLimit(config.runTimeLimit) << '\n'
              << "Job memory limit:   " << formatBytes(static_cast<double>(config.jobMemoryLimitBytes)) << '\n'
              << "Idle slice prio:    " << (config.idleSlicePriority ? "yes (CPUWeight=1, IOWeight=10)" : "no") << '\n'
              << "Retention:          " << config.maxRetainedLogDirs << " log dirs ("
              << (config.retainedLogMaxAge.count() / 24) << " d, "
              << (config.retainedLogMaxBytes / static_cast<std::uint64_t>(mib)) << " MiB), "
              << config.maxRetainedVmArtifacts << " VM artifacts ("
              << (config.retainedVmArtifactMaxAge.count() / 24) << " d), "
              << config.maxRetainedRequests << " requests\n"
              << "Local runner:\n"
              << "  CPU target:       " << std::fixed << std::setprecision(1) << config.local.targetCpuPercentage
              << " %\n"
              << "  VM cache:         " << config.local.vmCache << '\n'
              << "  Failed VM arts:   " << config.local.failedVmArtifacts << '\n'
              << "  Disks:\n";
    for (const auto& disk : config.local.disks) {
        std::cout << "    " << disk << '\n';
    }
    std::cout << "Remote servers (" << config.servers.size() << "):\n";
    for (const auto& server : config.servers) {
        std::cout << "  " << server.address << (server.enabled ? " (enabled" : " (disabled") << ", CPU target "
                  << std::fixed << std::setprecision(1) << server.targetCpuPercentage << " %, directory "
                  << (server.remoteDirectory ? *server.remoteDirectory : "$HOME/sdscheduler") << ")\n";
    }
    if (!config.warnings.empty()) {
        std::cout << "Warnings:\n";
        for (const auto& warning : config.warnings) {
            std::cout << "  " << warning << '\n';
        }
    }
    return 0;
}
