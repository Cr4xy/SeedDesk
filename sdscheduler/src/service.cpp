#include "src/service.hpp"
#include "src/config.hpp"
#include "src/selection.hpp"
#include "src/storage.hpp"

#include <algorithm>
#include <array>
#include <cerrno>
#include <charconv>
#include <cmath>
#include <csignal>
#include <cstddef>
#include <cstdlib>
#include <cstring>
#include <fcntl.h>
#include <fstream>
#include <iomanip>
#include <iostream>
#include <limits>
#include <locale>
#if defined(__GLIBC__)
#include <malloc.h>
#endif
#include <poll.h>
#include <sstream>
#include <stdexcept>
#include <sys/eventfd.h>
#include <sys/file.h>
#include <sys/inotify.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <system_error>
#include <unistd.h>
#include <unordered_map>
#include <unordered_set>


#ifndef SO_PEERPIDFD
// Linux 6.5's pidfd of a socket's peer, where the system headers predate it.
#define SO_PEERPIDFD 77
#endif
namespace {

constexpr const char* noExportWorkspaceError =
    "No execution workspace available to export requested artifacts (build outputs come only from this machine)";

bool hasJsonValue(const nlohmann::json& obj, const char* key)
{
    const auto it = obj.find(key);
    return it != obj.end() && !it->is_null();
}

template<typename T>
void readOptionalJson(const nlohmann::json& obj, const char* key, T& out)
{
    if (const auto it = obj.find(key); it != obj.end() && !it->is_null()) {
        out = it->get<T>();
    }
}

template<typename T>
void readOptionalJson(const nlohmann::json& obj, const char* key, std::optional<T>& out)
{
    if (const auto it = obj.find(key); it != obj.end() && !it->is_null()) {
        out = it->get<T>();
    }
}

std::optional<std::string> checkOptionalBool(const nlohmann::json& obj, const char* key, bool* out = nullptr)
{
    if (const auto it = obj.find(key); it != obj.end() && !it->is_null()) {
        if (!it->is_boolean()) {
            return std::string("Field '") + key + "' must be a boolean";
        }
        if (out != nullptr) {
            *out = it->get<bool>();
        }
    }
    return std::nullopt;
}

std::optional<std::string> checkOptionalPriorityField(const nlohmann::json& obj, const char* key)
{
    if (const auto it = obj.find(key); it != obj.end() && !it->is_null()) {
        if (!parsePriorityKeyJson(*it)) {
            return std::string("Field '") + key +
                "' must be a 64-bit integer or an array of up to 32 64-bit integers";
        }
    }
    return std::nullopt;
}

template<typename Validator>
std::optional<std::string> readValidatedString(const nlohmann::json& obj, const char* key, Validator&& valid,
                                               const char* invalidMsg, std::string& out)
{
    if (const auto it = obj.find(key); it != obj.end() && !it->is_null()) {
        if (!it->is_string()) {
            return std::string("Field '") + key + "' must be a string";
        }
        out = it->get<std::string>();
        if (!valid(out)) {
            return std::string(invalidMsg);
        }
    }
    return std::nullopt;
}

std::size_t parseReadLogMaxBytes(const nlohmann::json& message)
{
    constexpr std::size_t defaultMaxBytes = 256 * 1024;
    constexpr std::size_t hardMaxBytes = 512 * 1024;
    if (hasJsonValue(message, "max_bytes")) {
        return std::clamp<std::size_t>(message.at("max_bytes").get<std::size_t>(), 1024, hardMaxBytes);
    }
    return defaultMaxBytes;
}

std::filesystem::path resolveFetchDestination(const std::filesystem::path& stateDir, const nlohmann::json& message,
                                              std::uint64_t id, const std::string& jobId)
{
    if (hasJsonValue(message, "dest")) {
        return validatePlainAbsolutePath(message.at("dest").get<std::string>(), "dest");
    }
    // The state folder may be configured through a path that holds a link. It is SDScheduler's own folder, so it is
    // resolved once here and then walked like any other destination, which refuses a link on the way.
    return std::filesystem::weakly_canonical(stateDir) / "fetched-artifacts" /
        ("req-" + std::to_string(id) + "-" + sanitizeFilenameToken(jobId));
}

bool isCancellationStopError(std::string_view error) noexcept
{
    return error == "Unit stopped on cancellation" || error == "cancelled before start";
}

void clearJobRunArtifacts(RequestJob& job)
{
    job.localLog.clear();
    job.localLogTruncated = false;
    job.failureLogTail.clear();
    job.vmArtifacts.clear();
    job.vmArtifactFiles.clear();
    job.exitStatus = -1;
    job.error.clear();
    job.stoppedOnCancellation = false;
}

void attachRequestIdentityFields(nlohmann::json& obj, const Request& request)
{
    if (!request.attemptId.empty()) {
        obj["attempt_id"] = request.attemptId;
    }
    if (!request.requestKind.empty()) {
        obj["request_kind"] = request.requestKind;
    }
    if (!request.chatId.empty()) {
        obj["chat_id"] = request.chatId;
    }
}

void attachWaitReasonDetails(nlohmann::json& obj, const WaitReason& wr)
{
    if (!wr.blockerJob.empty()) {
        obj["blocker_job"] = wr.blockerJob;
    }
    if (!wr.targetRunner.empty()) {
        obj["target_runner"] = wr.targetRunner;
    }
}

struct ParsedExportFields
{
    std::vector<std::string> exportPaths;
    std::vector<std::string> exportResults;
    std::vector<std::string> exportExcludes;
    std::string exportDir;
    bool exportEvidenceOnly = false;
};

std::string stripTrailingSlashes(std::string path)
{
    while (path.size() > 1 && path.back() == '/') {
        path.pop_back();
    }
    return path;
}

// Resolves the worktree an ad-hoc `run` request belongs to, matching `makeAdHocRequest`, so `export_dir` is
// checked before any directory snapshot or dirty overlay work starts.
std::string resolveAdHocWorktreeForExport(const std::string& rawWorkdir)
{
    if (rawWorkdir.empty() || rawWorkdir.find('\0') != std::string::npos) {
        throw std::runtime_error("Ad-hoc run requires a valid working directory");
    }
    const auto workdirPath = std::filesystem::weakly_canonical(std::filesystem::path(absolutePath(rawWorkdir)));
    std::error_code ec;
    if (!std::filesystem::is_directory(workdirPath, ec) || ec) {
        throw std::runtime_error("Working directory does not exist: " + workdirPath.string());
    }
    if (const auto runTree = adHocRunTree(workdirPath)) {
        return runTree->root.string();
    }
    return workdirPath.string();
}

std::optional<std::string> parseExportFields(const nlohmann::json& message, const std::string& worktree,
                                             ParsedExportFields& out)
{
    std::vector<std::string> paths;
    readOptionalJson(message, "export_paths", paths);
    for (const auto& p : paths) {
        if (!validExportPath(p)) {
            return "An export path is target, .artifacts or a path below one of them, not " + p;
        }
    }
    std::vector<std::string> results;
    readOptionalJson(message, "export_results", results);
    for (const auto& p : results) {
        // A result is something the request's commands wrote: it lives below `.artifacts/`, never the checkout's
        // own sources or the build outputs an ordinary export brings.
        if (!validRelativeSubpath(p) || p.rfind(".artifacts/", 0) != 0) {
            return "A result export path is a folder below .artifacts/, not " + p;
        }
    }
    if (paths.empty() && hasJsonValue(message, "export_exclude")) {
        return std::string("export_exclude needs export_paths");
    }
    if (paths.empty() && results.empty()) {
        return std::nullopt;
    }
    if (!hasJsonValue(message, "export_dir") || !message["export_dir"].is_string()) {
        return std::string("export_dir must be a non-empty absolute path when export_paths or export_results is set");
    }
    const auto dest = message.at("export_dir").get<std::string>();
    if (dest.empty() || dest.front() != '/' || dest.find('\0') != std::string::npos) {
        return std::string("export_dir must be a non-empty absolute path when export_paths or export_results is set");
    }
    std::string resolvedDest;
    try {
        resolvedDest = resolveExportDirWithinWorktree(dest, worktree);
    } catch (const std::exception& error) {
        return std::string(error.what());
    }
    bool rawEvidenceOnly = false;
    if (const auto err = checkOptionalBool(message, "export_evidence_only", &rawEvidenceOnly)) {
        return err;
    }
    const bool evidenceOnly = !paths.empty() && rawEvidenceOnly;
    std::vector<std::string> excludes;
    if (hasJsonValue(message, "export_exclude")) {
        if (!evidenceOnly) {
            return std::string("export_exclude applies to an export_evidence_only export alone");
        }
        excludes = message.at("export_exclude").get<std::vector<std::string>>();
        for (const auto& p : excludes) {
            if (!validRelativeSubpath(p)) {
                return "Invalid export exclusion: " + p;
            }
        }
    }
    out.exportPaths = std::move(paths);
    out.exportResults = std::move(results);
    out.exportExcludes = std::move(excludes);
    out.exportDir = std::move(resolvedDest);
    out.exportEvidenceOnly = evidenceOnly;
    return std::nullopt;
}

void applyExportFields(Request& request, ParsedExportFields&& fields)
{
    request.exportPaths = std::move(fields.exportPaths);
    request.exportResults = std::move(fields.exportResults);
    request.exportExcludes = std::move(fields.exportExcludes);
    request.exportDir = std::move(fields.exportDir);
    request.exportEvidenceOnly = fields.exportEvidenceOnly;
}

void attachJobTelemetry(nlohmann::json& obj, const RequestJob& job);

// The queue a message names in "queue", or else in the field of a client from before the rename
// (`kLegacyQueueField`); nullptr when it names none.
const nlohmann::json* namedQueue(const nlohmann::json& message)
{
    for (const char* field : {"queue", kLegacyQueueField}) {
        const auto it = message.find(field);
        if (it != message.end() && !it->is_null()) {
            return &*it;
        }
    }
    return nullptr;
}

std::string submittedQueue(const nlohmann::json& message)
{
    const auto* named = namedQueue(message);
    if (named == nullptr) {
        return "main";
    }
    return named->is_string() ? named->get<std::string>() : std::string();
}

std::optional<std::string> parseRequestIdentityFields(const nlohmann::json& message, RequestIdentityFields& out)
{
    if (auto err = readValidatedString(message, "attempt_id", validAttemptId,
                                       "Field 'attempt_id' must be at most 128 printable ASCII characters",
                                       out.attemptId)) {
        return err;
    }
    if (auto err = readValidatedString(message, "request_kind", validRequestKind,
                                       "Field 'request_kind' must be 1..64 lowercase ASCII identifier characters",
                                       out.requestKind)) {
        return err;
    }
    return readValidatedString(message, "chat_id", validChatId,
                               "Field 'chat_id' must be a 32-character lowercase hex chat identity", out.chatId);
}

void applyRequestIdentityFields(Request& request, RequestIdentityFields&& identity)
{
    request.attemptId = std::move(identity.attemptId);
    request.requestKind = std::move(identity.requestKind);
    request.chatId = std::move(identity.chatId);
}

int waitCodePriority(std::string_view code) noexcept
{
    if (code == "preparing_workspace") return 0;
    if (code == "dependency") return 1;
    if (code == "workspace_lock") return 2;
    if (code == "cpu_and_memory") return 3;
    if (code == "cpu_and_memory_reserved") return 4;
    if (code == "cpu") return 5;
    if (code == "memory") return 6;
    if (code == "memory_reserved") return 7;
    if (code == "disk") return 8;
    if (code == "exclusive") return 9;
    if (code == "backfill") return 10;
    if (code == "queue_fairness") return 11;
    if (code == "home") return 12;
    if (code == "probe") return 13;
    if (code == "not_examined") return 14;
    if (code == "only_on") return 15;
    if (code == "build_group") return 16;
    if (code == "capability") return 17;
    if (code == "capacity_memory") return 18;
    return 19;
}

bool isReadOnlyLoopCommand(const Command& command) noexcept
{
    if (!command.message.is_object()) {
        return false;
    }
    const auto it = command.message.find("command");
    if (it == command.message.end() || !it->is_string()) {
        return false;
    }
    const auto& name = it->get_ref<const std::string&>();
    return name == "status" || name == "why-waiting" || name == "read-log" ||
        name == "fetch-artifacts" || name == "wait" || name == "subscribe" || name == "attempt-status";
}

std::string computeSelfBinarySha256() noexcept
{
    try {
        std::ifstream input("/proc/self/exe", std::ios::binary);
        if (!input) {
            return {};
        }
        std::ostringstream buffer;
        buffer << input.rdbuf();
        if (!input.eof() && input.fail()) {
            return {};
        }
        const auto bytes = buffer.str();
        return bytes.empty() ? std::string{} : sha256Hex(bytes);
    } catch (...) {
        return {};
    }
}

// Per-(address, bareRepoPath) mutex shared between pushCommits() and forgetCommits() to prevent concurrent
// bare-repo creation / packed-refs.lock / gc races on the same remote repository.
std::shared_ptr<std::mutex> remoteRepoMutex(const std::string& address, const std::string& repoPath)
{
    static std::mutex registryMutex;
    static std::map<std::pair<std::string, std::string>, std::weak_ptr<std::mutex>> registry;
    const auto key = std::make_pair(address, repoPath);
    const std::lock_guard lock(registryMutex);
    auto& entry = registry[key];
    auto m = entry.lock();
    if (!m) {
        m = std::make_shared<std::mutex>();
        entry = m;
    }
    return m;
}

std::optional<std::uint64_t> readLogOffset(const nlohmann::json& message)
{
    if (!hasJsonValue(message, "offset")) {
        return std::nullopt;
    }
    const auto& offset = message["offset"];
    if (!offset.is_number_integer() || (!offset.is_number_unsigned() && offset.get<std::int64_t>() < 0)) {
        throw std::invalid_argument("Field 'offset' must be a non-negative integer");
    }
    return message.at("offset").get<std::uint64_t>();
}

std::optional<std::string> acceptRepositoryRefusal(const nlohmann::json& message)
{
    for (const char* field : {"seeddesk", "repository", "commit"}) {
        if (!message.contains(field) || !message[field].is_string()) {
            return std::string("Field '") + field + "' must be a string";
        }
    }
    if (const auto refusal = ProofStore::acceptanceRefusal(message["seeddesk"].get<std::string>(),
                                                            message["repository"].get<std::string>(),
                                                            message["commit"].get<std::string>())) {
        return refusal;
    }
    if (!message.contains("apps") || !message["apps"].is_array()) {
        return std::string("Field 'apps' must be a JSON array of app names");
    }
    for (const auto& app : message["apps"]) {
        if (!app.is_string() || app.get<std::string>().empty()) {
            return std::string("Field 'apps' must be a JSON array of app names");
        }
    }
    return std::nullopt;
}

}

bool validAttemptId(const std::string& value)
{
    if (value.size() > 128) {
        return false;
    }
    return std::all_of(value.begin(), value.end(), [](unsigned char ch) {
        return ch >= 0x20 && ch <= 0x7e;
    });
}

bool validRequestKind(const std::string& value)
{
    if (value.empty() || value.size() > 64) {
        return false;
    }
    return std::all_of(value.begin(), value.end(), [](unsigned char ch) {
        return (ch >= 'a' && ch <= 'z') || (ch >= '0' && ch <= '9') || ch == '_' || ch == '-' || ch == '.';
    });
}

bool validChatId(const std::string& value)
{
    if (value.size() != 32) {
        return false;
    }
    return std::all_of(value.begin(), value.end(), [](unsigned char ch) {
        return (ch >= '0' && ch <= '9') || (ch >= 'a' && ch <= 'f');
    });
}

// A `fetch-artifacts` request's bound: what it asks for, at most the ceiling, and the ceiling when it asks for none.
std::uint64_t fetchMaxBytes(const nlohmann::json& message)
{
    std::optional<std::uint64_t> maxBytes;
    readOptionalJson(message, "max_bytes", maxBytes);
    return std::min(maxBytes.value_or(fetchCeilingBytes), fetchCeilingBytes);
}

std::string resolveExportDirWithinWorktree(const std::string& rawExportDir, const std::string& rawWorktree)
{
    if (rawExportDir.empty() || rawExportDir.front() != '/' || rawExportDir.find('\0') != std::string::npos) {
        throw std::runtime_error("export_dir must be a non-empty absolute path");
    }
    const std::string normalizedDest = validatePlainAbsolutePath(rawExportDir, "export_dir");
    if (rawWorktree.empty() || rawWorktree.find('\0') != std::string::npos) {
        throw std::runtime_error("Request worktree must be a valid directory path");
    }
    const auto rawWorktreeAbs = std::filesystem::path(absolutePath(rawWorktree));
    std::error_code ec;
    const auto canonicalWorktree = std::filesystem::canonical(rawWorktreeAbs, ec);
    if (ec || !std::filesystem::is_directory(canonicalWorktree, ec) || ec) {
        throw std::runtime_error("Request worktree does not exist or is not a directory: " + rawWorktree);
    }
    const std::filesystem::path normalizedRawWorktree(stripTrailingSlashes(rawWorktreeAbs.lexically_normal().string()));
    const std::filesystem::path destPath(normalizedDest);
    std::filesystem::path rel;
    if (isWithin(destPath, canonicalWorktree)) {
        if (destPath != canonicalWorktree) {
            rel = destPath.lexically_relative(canonicalWorktree);
        }
    } else if (normalizedRawWorktree != canonicalWorktree && isWithin(destPath, normalizedRawWorktree)) {
        if (destPath != normalizedRawWorktree) {
            rel = destPath.lexically_relative(normalizedRawWorktree);
        }
    } else {
        throw std::runtime_error("export_dir must be inside the request worktree (" + canonicalWorktree.string() +
                                 "): " + rawExportDir);
    }

    std::filesystem::path current = canonicalWorktree;
    bool missing = false;
    for (const auto& part : rel) {
        const auto name = part.string();
        if (name.empty() || name == ".") {
            continue;
        }
        if (name == "..") {
            throw std::runtime_error("export_dir must not escape the request worktree: " + rawExportDir);
        }
        current /= part;
        if (missing) {
            continue;
        }
        struct stat st{};
        if (lstat(current.c_str(), &st) != 0) {
            if (errno == ENOENT) {
                missing = true;
                continue;
            }
            throw std::runtime_error("Cannot inspect export_dir component " + current.string() + ": " +
                                     std::strerror(errno));
        }
        if (S_ISLNK(st.st_mode)) {
            throw std::runtime_error("export_dir must not contain a symbolic link: " + current.string());
        }
        if (!S_ISDIR(st.st_mode)) {
            throw std::runtime_error("export_dir path component is not a directory: " + current.string());
        }
    }
    return current.string();
}

SocketAddress::SocketAddress(const std::filesystem::path& path)
{
    address.sun_family = AF_UNIX;
    std::string text = path.string();
    if (text.empty() || text.find('\0') != std::string::npos) {
        throw std::runtime_error("The socket path is empty or holds a zero byte: " + text);
    }
    if (text.size() >= sizeof(address.sun_path)) {
        const auto parent = path.parent_path();
        const auto name = path.filename().string();
        if (name.empty()) {
            throw std::runtime_error("The socket path names no file: " + text);
        }
        folder = open(parent.empty() ? "." : parent.c_str(), O_PATH | O_DIRECTORY | O_CLOEXEC);
        if (folder < 0) {
            throw std::system_error(errno, std::generic_category(), "Cannot open the socket's folder " +
                                                                        parent.string());
        }
        text = "/proc/self/fd/" + std::to_string(folder) + "/" + name;
        if (text.size() >= sizeof(address.sun_path)) {
            close(folder);
            throw std::runtime_error("The socket name is too long for a socket address: " + name);
        }
    }
    std::memcpy(address.sun_path, text.c_str(), text.size() + 1);
    length = static_cast<socklen_t>(offsetof(sockaddr_un, sun_path) + text.size() + 1);
}

SocketAddress::~SocketAddress()
{
    if (folder >= 0) {
        close(folder);
    }
}

int bindUnixSocket(int fd, const std::filesystem::path& path)
{
    const SocketAddress address(path);
    return bind(fd, address.get(), address.size());
}

int connectUnixSocket(int fd, const std::filesystem::path& path)
{
    const SocketAddress address(path);
    return connect(fd, address.get(), address.size());
}

int bindUnixListenSocket(const std::filesystem::path& path, const char* removePrefix, const char* listenPrefix,
                         const std::filesystem::path& secondName)
{
    const SocketAddress address(path);
    if (unlink(path.c_str()) != 0 && errno != ENOENT) {
        throw std::system_error(errno, std::generic_category(), std::string(removePrefix) + path.string());
    }
    const int fd = socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0);
    if (fd < 0 || bind(fd, address.get(), address.size()) != 0 || chmod(path.c_str(), 0600) != 0) {
        const int err = errno;
        if (fd >= 0) {
            close(fd);
        }
        throw std::system_error(err, std::generic_category(), std::string(listenPrefix) + path.string());
    }
    if (!secondName.empty()) {
        std::error_code ec;
        const auto parent = secondName.parent_path();
        if (!parent.empty()) {
            std::filesystem::create_directories(parent, ec);
            if (!ec) {
                const auto st = std::filesystem::symlink_status(parent, ec);
                if (!ec && !std::filesystem::is_directory(st)) {
                    ec = std::make_error_code(std::errc::not_a_directory);
                }
            }
        }
        if (ec) {
            std::cerr << "Cannot create sandbox socket folder " << parent.string() << ": " << ec.message() << '\n';
        } else if (!parent.empty() && chmod(parent.c_str(), 0700) != 0) {
            std::cerr << "Cannot set 0700 permissions on sandbox socket folder " << parent.string() << ": "
                      << std::strerror(errno) << '\n';
        } else if (unlink(secondName.c_str()) != 0 && errno != ENOENT) {
            std::cerr << "Cannot remove the old sandbox socket " << secondName.string() << ": "
                      << std::strerror(errno) << '\n';
        } else if (link(path.c_str(), secondName.c_str()) != 0) {
            std::cerr << "Cannot link sandbox socket " << secondName.string() << " to " << path.string() << ": "
                      << std::strerror(errno) << '\n';
        }
    }
    if (listen(fd, 64) != 0) {
        const int err = errno;
        close(fd);
        throw std::system_error(err, std::generic_category(), std::string(listenPrefix) + path.string());
    }
    return fd;
}

bool verifyPeerUid(int fd, uid_t expectedUid)
{
    ucred cred{};
    socklen_t len = sizeof(cred);
    if (getsockopt(fd, SOL_SOCKET, SO_PEERCRED, &cred, &len) != 0 || len != sizeof(cred)) {
        return false;
    }
    return cred.uid == expectedUid;
}

bool sendRawLine(int fd, std::string_view rest, const std::function<bool()>& shouldAbort,
                 std::chrono::milliseconds stallLimit)
{
    auto stalledSince = Clock::now();
    while (!rest.empty()) {
        if (shouldAbort && shouldAbort()) {
            return false;
        }
        const auto sent = send(fd, rest.data(), rest.size(), MSG_NOSIGNAL | MSG_DONTWAIT);
        if (sent > 0) {
            rest.remove_prefix(static_cast<std::size_t>(sent));
            stalledSince = Clock::now();
            continue;
        }
        if (sent < 0 && errno == EINTR) {
            continue;
        }
        if (sent < 0 && errno != EAGAIN && errno != EWOULDBLOCK) {
            return false;
        }
        const auto now = Clock::now();
        const auto elapsed = std::chrono::duration_cast<std::chrono::milliseconds>(now - stalledSince);
        if (elapsed >= stallLimit) {
            return false;
        }
        const auto remaining = stallLimit - elapsed;
        const int waitMs = static_cast<int>(std::min<std::chrono::milliseconds::rep>(remaining.count(), 200));
        pollfd pfd{fd, POLLOUT, 0};
        const int ready = poll(&pfd, 1, std::max(waitMs, 1));
        if (ready < 0) {
            if (errno == EINTR) {
                continue;
            }
            return false;
        }
        if (ready > 0 && ((pfd.revents & (POLLERR | POLLNVAL)) != 0 ||
                          ((pfd.revents & POLLHUP) != 0 && (pfd.revents & POLLOUT) == 0))) {
            return false;
        }
    }
    return true;
}

// Writes one message as one line without letting a transient client stall kill a live wait stream,
// while still aborting promptly on daemon shutdown, peer disconnect, or a prolonged unresponsive stall.
bool sendLine(int fd, const nlohmann::json& message, const std::function<bool()>& shouldAbort,
              std::chrono::milliseconds stallLimit)
{
    const auto text = message.dump(-1, ' ', false, nlohmann::json::error_handler_t::replace) + '\n';
    return sendRawLine(fd, text, shouldAbort, stallLimit);
}

bool sendLine(int fd, const nlohmann::json& message)
{
    return sendLine(fd, message, {}, std::chrono::seconds(30));
}

std::optional<std::string> receiveLine(int fd, std::string& buffer)
{
    while (true) {
        if (const auto newline = buffer.find('\n'); newline != std::string::npos) {
            if (newline > maxIpcLineBytes) {
                return std::nullopt;
            }
            auto line = buffer.substr(0, newline);
            buffer.erase(0, newline + 1);
            return line;
        }
        if (buffer.size() > maxIpcLineBytes) {
            return std::nullopt;
        }
        std::array<char, 65536> chunk;
        const auto count = recv(fd, chunk.data(), chunk.size(), 0);
        if (count < 0 && errno == EINTR) {
            continue;
        }
        if (count <= 0) {
            return std::nullopt;
        }
        buffer.append(chunk.data(), static_cast<std::size_t>(count));
    }
}

// Tells systemd that the service takes requests now, when it runs as a notify unit. The service takes the socket's
// address out of its environment at its start, so that none of its child processes reports in its name.
void notifyReady(const std::string& socketPath)
{
    if (socketPath.empty()) {
        return;
    }
    const char* path = socketPath.c_str();
    sockaddr_un address{};
    address.sun_family = AF_UNIX;
    const std::string_view text = path;
    if (text.size() >= sizeof(address.sun_path)) {
        std::cerr << "NOTIFY_SOCKET is too long; systemd is not told that SDScheduler is ready\n";
        return;
    }
    std::memcpy(address.sun_path, text.data(), text.size());
    if (text.front() == '@') {
        address.sun_path[0] = '\0';
    }
    const auto length = static_cast<socklen_t>(offsetof(sockaddr_un, sun_path) + text.size());
    const int fd = socket(AF_UNIX, SOCK_DGRAM | SOCK_CLOEXEC, 0);
    constexpr std::string_view ready = "READY=1";
    if (fd < 0 || sendto(fd, ready.data(), ready.size(), MSG_NOSIGNAL, reinterpret_cast<const sockaddr*>(&address),
                         length) < 0) {
        std::cerr << "Could not tell systemd that SDScheduler is ready: " << std::strerror(errno) << '\n';
    }
    if (fd >= 0) {
        close(fd);
    }
}

nlohmann::json errorReply(const std::string& message)
{
    return {{"done", true}, {"error", sanitizeUtf8ForJson(message)}};
}

std::optional<PriorityKey> parsePriorityKeyJson(const nlohmann::json& value)
{
    const auto parseInt64 = [](const nlohmann::json& item) -> std::optional<std::int64_t> {
        if (item.is_boolean() || !item.is_number_integer()) {
            return std::nullopt;
        }
        if (item.is_number_unsigned()) {
            const auto raw = item.get<std::uint64_t>();
            if (raw > static_cast<std::uint64_t>(std::numeric_limits<std::int64_t>::max())) {
                return std::nullopt;
            }
            return static_cast<std::int64_t>(raw);
        }
        return item.get<std::int64_t>();
    };
    if (const auto single = parseInt64(value)) {
        return PriorityKey(*single);
    }
    if (!value.is_array() || value.size() > PriorityKey::kMaxDepth) {
        return std::nullopt;
    }
    if (value.empty()) {
        return PriorityKey{};
    }
    std::vector<std::int64_t> parts;
    parts.reserve(value.size());
    for (const auto& elem : value) {
        const auto parsed = parseInt64(elem);
        if (!parsed) {
            return std::nullopt;
        }
        parts.push_back(*parsed);
    }
    return PriorityKey(std::move(parts));
}

nlohmann::json priorityKeyToJson(const PriorityKey& key)
{
    auto arr = nlohmann::json::array();
    if (key.values.empty()) {
        arr.push_back(std::int64_t{0});
    } else {
        for (const auto v : key.values) {
            arr.push_back(v);
        }
    }
    return arr;
}

void Follower::push(nlohmann::json line)
{
    {
        const std::lock_guard lock(mutex);
        if (closed) {
            return;
        }
        lines.push_back(std::move(line));
    }
    changed.notify_one();
}

nlohmann::json Follower::next()
{
    std::unique_lock lock(mutex);
    changed.wait(lock, [this] { return !lines.empty() || closed; });
    if (lines.empty()) {
        return {{"done", true}};
    }
    auto line = std::move(lines.front());
    lines.pop_front();
    return line;
}

void Follower::close() noexcept
{
    {
        const std::lock_guard lock(mutex);
        closed = true;
        lines.clear();
    }
    changed.notify_all();
}

bool Follower::isClosed() const noexcept
{
    const std::lock_guard lock(mutex);
    return closed;
}

StatusSubscriber::StatusSubscriber()
    : notifyFd(eventfd(0, EFD_CLOEXEC | EFD_NONBLOCK))
{
}

StatusSubscriber::~StatusSubscriber()
{
    if (notifyFd >= 0) {
        ::close(notifyFd);
        notifyFd = -1;
    }
}

void StatusSubscriber::publish(std::shared_ptr<const std::string> payload, std::uint64_t revision)
{
    {
        const std::lock_guard lock(mutex);
        if (closed) {
            return;
        }
        latestPayload = std::move(payload);
        latestRevision = revision;
    }
    if (notifyFd >= 0) {
        const std::uint64_t one = 1;
        const auto ignored = write(notifyFd, &one, sizeof(one));
        static_cast<void>(ignored);
    }
}

std::optional<std::shared_ptr<const std::string>> StatusSubscriber::take(std::uint64_t& lastSentRevision)
{
    const std::lock_guard lock(mutex);
    if (!latestPayload || latestRevision == lastSentRevision) {
        return std::nullopt;
    }
    lastSentRevision = latestRevision;
    return latestPayload;
}

void StatusSubscriber::close() noexcept
{
    {
        const std::lock_guard lock(mutex);
        closed = true;
        latestPayload.reset();
    }
    if (notifyFd >= 0) {
        const std::uint64_t one = 1;
        const auto ignored = write(notifyFd, &one, sizeof(one));
        static_cast<void>(ignored);
    }
}

bool StatusSubscriber::isClosed() const noexcept
{
    const std::lock_guard lock(mutex);
    return closed;
}

BackgroundTaskQueue::BackgroundTaskQueue(std::string errorLabel, bool clearOnStop,
                                         std::function<void()> onTaskFinished)
    : errorLabel(std::move(errorLabel)), clearOnStop(clearOnStop), onTaskFinished(std::move(onTaskFinished))
{
}

BackgroundTaskQueue::~BackgroundTaskQueue()
{
    stop();
}

void BackgroundTaskQueue::enqueue(std::function<void()> task)
{
    if (!task) {
        return;
    }
    {
        const std::lock_guard lock(mutex);
        if (stopping) {
            return;
        }
        if (!worker.joinable()) {
            worker = std::thread([this] {
                while (true) {
                    std::function<void()> work;
                    {
                        std::unique_lock qlock(mutex);
                        cv.wait(qlock, [this] { return stopping || !queue.empty(); });
                        if (queue.empty()) {
                            return;
                        }
                        work = std::move(queue.front());
                        queue.pop_front();
                    }
                    try {
                        work();
                    } catch (const std::exception& error) {
                        std::cerr << errorLabel << ": " << error.what() << '\n';
                    } catch (...) {
                    }
                    work = {};
                    if (onTaskFinished) {
                        onTaskFinished();
                    }
                    {
                        const std::lock_guard qlock(mutex);
                        ++completed;
                    }
                    doneCv.notify_all();
                }
            });
        }
        ++enqueued;
        queue.push_back(std::move(task));
    }
    cv.notify_one();
}

void BackgroundTaskQueue::waitForFlush() const
{
    std::unique_lock lock(mutex);
    const std::uint64_t target = enqueued;
    doneCv.wait(lock, [this, target] { return completed >= target; });
}

void BackgroundTaskQueue::stop() noexcept
{
    {
        const std::lock_guard lock(mutex);
        stopping = true;
        if (clearOnStop) {
            completed += queue.size();
            queue.clear();
        }
    }
    cv.notify_all();
    if (worker.joinable()) {
        worker.join();
    }
    doneCv.notify_all();
}

void Command::answer(nlohmann::json value)
{
    if (follower) {
        follower->push(std::move(value));
    } else {
        reply.set_value(std::move(value));
    }
}

ConfigWatcher::ConfigWatcher(std::vector<std::filesystem::path> files, std::function<void()> onChange)
    : onChange(std::move(onChange))
{
    std::map<std::filesystem::path, std::set<std::string>> dirToFiles;
    for (const auto& file : files) {
        if (file.empty()) {
            continue;
        }
        const auto parent = file.parent_path();
        const auto name = file.filename().string();
        if (parent.empty() || name.empty()) {
            continue;
        }
        std::error_code ec;
        if (!std::filesystem::is_directory(parent, ec) || ec) {
            continue;
        }
        dirToFiles[parent].insert(name);
    }
    if (dirToFiles.empty()) {
        return;
    }
    inotifyFd = inotify_init1(IN_CLOEXEC | IN_NONBLOCK);
    if (inotifyFd < 0) {
        return;
    }
    stopFd = eventfd(0, EFD_CLOEXEC | EFD_NONBLOCK);
    if (stopFd < 0) {
        close(inotifyFd);
        inotifyFd = -1;
        return;
    }
    constexpr std::uint32_t mask =
        IN_CLOSE_WRITE | IN_MOVED_TO | IN_CREATE | IN_DELETE | IN_ATTRIB | IN_MODIFY;
    for (auto& [dir, names] : dirToFiles) {
        const int wd = inotify_add_watch(inotifyFd, dir.c_str(), mask);
        if (wd >= 0) {
            watchedNames[wd].insert(names.begin(), names.end());
        }
    }
    if (watchedNames.empty()) {
        close(stopFd);
        close(inotifyFd);
        stopFd = -1;
        inotifyFd = -1;
        return;
    }
    worker = std::thread([this] { loop(); });
}

ConfigWatcher::~ConfigWatcher()
{
    if (stopFd >= 0) {
        const std::uint64_t one = 1;
        const auto ignored = write(stopFd, &one, sizeof(one));
        static_cast<void>(ignored);
    }
    if (worker.joinable()) {
        worker.join();
    }
    if (stopFd >= 0) {
        close(stopFd);
    }
    if (inotifyFd >= 0) {
        close(inotifyFd);
    }
}

void ConfigWatcher::loop()
{
    bool dirty = false;
    Clock::time_point fireAt{};
    while (true) {
        int timeoutMs = -1;
        if (dirty) {
            const auto now = Clock::now();
            if (now >= fireAt) {
                dirty = false;
                if (onChange) {
                    try {
                        onChange();
                    } catch (const std::exception&) {
                    }
                }
                continue;
            }
            const auto remaining = std::chrono::duration_cast<std::chrono::milliseconds>(fireAt - now).count();
            timeoutMs = static_cast<int>(std::max<std::int64_t>(1, remaining));
        }
        pollfd fds[2]{{stopFd, POLLIN, 0}, {inotifyFd, POLLIN, 0}};
        const int ready = poll(fds, 2, timeoutMs);
        if (ready < 0) {
            if (errno == EINTR) {
                continue;
            }
            break;
        }
        if (fds[0].revents & POLLIN) {
            break;
        }
        if (fds[1].revents & POLLIN) {
            alignas(inotify_event) char buf[4096];
            while (true) {
                const auto count = read(inotifyFd, buf, sizeof(buf));
                if (count <= 0) {
                    break;
                }
                for (ssize_t offset = 0; offset < count;) {
                    const auto* ev = reinterpret_cast<const inotify_event*>(buf + offset);
                    offset += static_cast<ssize_t>(sizeof(inotify_event) + ev->len);
                    if (ev->mask & (IN_Q_OVERFLOW | IN_IGNORED)) {
                        dirty = true;
                        fireAt = Clock::now() + std::chrono::milliseconds(50);
                        continue;
                    }
                    const auto found = watchedNames.find(ev->wd);
                    if (found == watchedNames.end() || ev->len == 0) {
                        continue;
                    }
                    const std::string name(ev->name);
                    if (found->second.count(name) != 0) {
                        dirty = true;
                        fireAt = Clock::now() + std::chrono::milliseconds(50);
                    }
                }
            }
        }
    }
}

std::vector<std::filesystem::path> watchedConfigPaths(const Config& config, const CliOptions& options)
{
    std::vector<std::filesystem::path> paths;
    const auto add = [&](const std::filesystem::path& path) {
        if (!path.empty()) {
            paths.push_back(path);
        }
    };
    if (config.configFile) {
        add(*config.configFile);
    } else if (options.configPath) {
        add(*options.configPath);
    } else if (!options.noConfig) {
        add(xdgDirectory("XDG_CONFIG_HOME", ".config") / "sdscheduler" / "config.json");
    }

    if (config.serversConfigFile) {
        add(*config.serversConfigFile);
    } else if (options.serversConfig) {
        add(*options.serversConfig);
    } else if (!options.noConfig) {
        add(xdgDirectory("XDG_CONFIG_HOME", ".config") / "seeddesk" / "gate-runner-servers.json");
    }

    if (config.mutatorSettingsFile) {
        add(*config.mutatorSettingsFile);
    } else if (options.mutatorSettings) {
        add(*options.mutatorSettings);
    } else if (!options.noConfig && config.commonGitDir) {
        add(*config.commonGitDir / "seeddesk" / "mutator-settings.json");
    }
    return paths;
}

Service::Service(Config config, std::map<std::string, RunnerSettings>& runnerConfigs, Scheduler& scheduler,
                 std::map<std::string, std::unique_ptr<CpuSlice>>& slices,
                 std::shared_ptr<ExecutionWakeup> wakeup,
                 std::optional<CliOptions> reloadOptions,
                 std::string slicePrefix,
                 std::map<std::string, RunnerControlState> initialControls,
                 bool enableAutoDiscovery)
    : config(std::move(config)), runnerConfigs(runnerConfigs), scheduler(scheduler), slices(slices),
      wakeup(std::move(wakeup)), reloadOptions(std::move(reloadOptions)), slicePrefix(std::move(slicePrefix)),
      ownerTag(workspaceOwnerTag(this->config.socketPath.empty() ? this->config.stateDir : this->config.socketPath)),
      selfBinarySha256(computeSelfBinarySha256()),
      enableAutoDiscovery(enableAutoDiscovery), proofStore(this->config.sharedProofDir),
      flakeProofs(flakeProofPath(this->config.proofPath)),
      nextId(loadNextRequestId(this->config.stateDir)),
      runnerControls(std::move(initialControls)),
      persistenceTasks("Background persistence failed", /*clearOnStop=*/false, [this] { noteHeapTrimNeeded(); }),
      cleanupTasks("Background cleanup failed", /*clearOnStop=*/true, [this] { noteHeapTrimNeeded(); })
{
    if (const auto& store = this->scheduler.history()) {
        store->setDefaultJobMemoryLimit(this->config.jobMemoryLimitBytes);
    }
    runnerControls.try_emplace("local", RunnerControlState{RunnerState::Online, false, true, {}, {}, {}, {}});
    for (const auto& server : this->config.servers) {
        configuredServers[server.address] = server;
        if (runnerControls.count(server.address) == 0) {
            RunnerControlState ctrl;
            ctrl.configured = true;
            if (!server.enabled) {
                ctrl.state = RunnerState::Disabled;
                ctrl.statusMessage = "disabled in configuration";
            } else if (this->scheduler.hasRunner(server.address)) {
                ctrl.state = RunnerState::Online;
            } else {
                ctrl.state = RunnerState::Offline;
                ctrl.nextProbeAt = Clock::now() + this->config.rediscoveryInterval;
            }
            runnerControls.emplace(server.address, std::move(ctrl));
        }
    }
    for (const auto& addr : this->scheduler.runnerAddresses()) {
        runnerControls.try_emplace(addr, RunnerControlState{RunnerState::Online, false, true, {}, {}, {}, {}});
    }
    serverUpdatesNoticePath = accountHome() / ".local" / "state" / "seeddesk" / "server-package-updates.json";
    if (this->enableAutoDiscovery) {
        startServerUpdateScanner();
    }
}

Service::~Service()
{
    // Only reached with runs left when the loop ended by an exception; their threads end with their units.
    stopRuns();
    stopAsyncWorkers();
    cleanupTasks.stop();
    persistenceTasks.stop();
    stopHeapTrimWorker();
}

void Service::stopAsyncWorkers() noexcept
{
    closeAllSubscribers();
    stopAllStopSlots();
    stopServerUpdateScanner();
    compilerStores.reset();
    joinAndClearThreads(discoveryThreads);
    joinAndClearThreads(workspacePrepThreads);
    joinAndClearThreads(exportThreads);
    joinAndClearThreads(teardownThreads);
}

void Service::requestConfigReload(std::optional<Config> preloaded)
{
    {
        const std::lock_guard lock(wakeup->mutex);
        if (closed) {
            return;
        }
        reloadRequested = true;
        if (preloaded) {
            pendingReloadConfig = std::move(preloaded);
        }
    }
    wakeup->changed.notify_one();
}

std::vector<AssetRepository> parseAssetsField(const nlohmann::json& message)
{
    std::vector<AssetRepository> assets;
    for (const auto& asset : message.value("assets", nlohmann::json::array())) {
        AssetRepository entry{asset.at("name").get<std::string>(), asset.at("checkout").get<std::string>(),
                              std::nullopt};
        readOptionalJson(asset, "base", entry.base);
        readOptionalJson(asset, "commit", entry.commit);
        if (entry.commit) {
            const auto& commit = *entry.commit;
            if ((commit.size() != 40 && commit.size() != 64) ||
                commit.find_first_not_of("0123456789abcdef") != std::string::npos) {
                throw std::runtime_error("Asset repository " + entry.name + ": commit " + commit +
                                         " is not a full object name");
            }
        }
        assets.push_back(std::move(entry));
    }
    return assets;
}

std::optional<std::string> parseSubmitSelection(const nlohmann::json& message, SelectionOptions& selOpts)
{
    selOpts.ignoreProofs = message.value("ignore_proofs", false);
    selOpts.selectAll = message.value("all", false);
    selOpts.recordProofs = message.value("record_proofs", true);
    selOpts.dirty = message.value("dirty", false);
    selOpts.skipUnreadableAssetApps = message.value("skip_unreadable_apps", false);
    if (hasJsonValue(message, "mode")) {
        if (!message["mode"].is_string()) {
            return std::optional<std::string>("Field 'mode' must be a string");
        }
        const auto mode = message.at("mode").get<std::string>();
        if (mode == "pending") {
            selOpts.selectAll = false;
        } else if (mode == "all") {
            selOpts.selectAll = true;
        } else if (mode != "explicit") {
            return std::optional<std::string>("Unknown submit mode '" + mode + "'; expected pending, all or explicit");
        }
    }
    readOptionalJson(message, "jobs", selOpts.explicitJobs);
    if (hasJsonValue(message, "failed")) {
        if (!message["failed"].is_array()) {
            return std::optional<std::string>("Field 'failed' must be a JSON array of job ids");
        }
        selOpts.failed = message.at("failed").get<std::vector<std::string>>();
    }
    if (hasJsonValue(message, "job_specs")) {
        if (!message["job_specs"].is_array()) {
            return std::optional<std::string>("Expected 'job_specs' to be a JSON array");
        }
        for (const auto& rawSpec : message["job_specs"]) {
            JobSpec spec;
            spec.jobId = rawSpec.at("job").get<std::string>();
            spec.occurrenceId = rawSpec.at("occurrence").get<std::string>();
            readOptionalJson(rawSpec, "only", spec.onlyTests);
            readOptionalJson(rawSpec, "focus", spec.focusTests);
            readOptionalJson(rawSpec, "contention_seed", spec.contentionSeed);
            readOptionalJson(rawSpec, "env", spec.extraEnv);
            readOptionalJson(rawSpec, "pass", spec.passOrder);
            readOptionalJson(rawSpec, "after_occurrences", spec.afterOccurrences);
            if (hasJsonValue(rawSpec, "flake_targets")) {
                if (!rawSpec["flake_targets"].is_array()) {
                    return std::optional<std::string>("Expected 'flake_targets' to be a JSON array");
                }
                for (const auto& rawFt : rawSpec["flake_targets"]) {
                    FlakeTargetSpec ft;
                    ft.path = rawFt.at("path").get<std::string>();
                    ft.run = rawFt.value("run", 1);
                    // How many runs make a proof is SDScheduler's own number, never the
                    // caller's: a `required` field is ignored, and a run outside the
                    // schedule is refused.
                    if (ft.path.empty() || ft.run < 1 || ft.run > ProofStore::flakeRequiredRuns) {
                        return std::optional<std::string>("Invalid flake_targets entry in job_specs");
                    }
                    readOptionalJson(rawFt, "profile", ft.profile);
                    readOptionalJson(rawFt, "seed", ft.seed);
                    spec.flakeTargets.push_back(std::move(ft));
                }
            }
            selOpts.jobSpecs.push_back(std::move(spec));
        }
    }
    readOptionalJson(message, "only", selOpts.onlyTests);
    readOptionalJson(message, "focus", selOpts.focusTests);
    if (hasJsonValue(message, "repeat")) {
        selOpts.repeat = message.at("repeat").get<std::size_t>();
        if (selOpts.repeat == 0 || selOpts.repeat > 1000) {
            return std::optional<std::string>("repeat must be between 1 and 1000");
        }
    }
    readOptionalJson(message, "contention_seed", selOpts.contentionSeed);
    readOptionalJson(message, "env", selOpts.extraEnv);
    if (const auto err = checkOptionalBool(message, "accept_known_advisories", &selOpts.acceptKnownAdvisories)) {
        return err;
    }
    return checkOptionalBool(message, "accept_unreadable_audits", &selOpts.acceptUnreadableAudits);
}

std::optional<std::string> acceptKnownAdvisoriesRefusal(const SelectionOptions& selOpts, const std::string& attemptId,
                                                        const std::string& requestKind, const std::string& chatId,
                                                        const std::vector<std::string>& exportPaths,
                                                        bool exportEvidenceOnly)
{
    if (!selOpts.acceptKnownAdvisories && !selOpts.acceptUnreadableAudits) {
        return std::nullopt;
    }
    const std::string refusal = selOpts.acceptKnownAdvisories
        ? "Only a person's runtime build may continue past a known security advisory: "
        : "Only a person's runtime build may accept a crate only an unreadable audit set might vouch for: ";
    if (!attemptId.empty() || !requestKind.empty() || !chatId.empty()) {
        return refusal + "a gate attempt, request kind or chat never does";
    }
    if (selOpts.explicitJobs.empty() || selOpts.selectAll || !selOpts.jobSpecs.empty()) {
        return refusal + "it names its jobs explicitly";
    }
    if (selOpts.recordProofs) {
        return refusal + "it records no proof";
    }
    if (!selOpts.onlyTests.empty() || !selOpts.focusTests.empty() || selOpts.repeat != 1 ||
        selOpts.contentionSeed || !selOpts.extraEnv.empty() || !selOpts.failed.empty()) {
        return refusal + "it has no narrowing, repetition, seed or extra environment";
    }
    if (exportPaths.empty() || exportEvidenceOnly) {
        return refusal + "its outputs are exported to this PC, where they are installed";
    }
    return std::nullopt;
}

// Answers a client's message. Runs on the client's connection thread; a wait that follows its request sends
// its progress lines through send before the final answer. Nothing comes back when the client went away.
nlohmann::json Service::answer(const nlohmann::json& message,
                               const std::function<bool(const nlohmann::json&)>& send,
                               bool isAdmin, std::optional<CallerFolder> callerFolder,
                               std::optional<RequestIdentityFields> callerIdentity)
{
    if (!message.is_object() || !message.contains("command") || !message["command"].is_string()) {
        return errorReply("Expected a JSON object with a string 'command' field");
    }
    try {
    const auto name = message.at("command").get<std::string>();
    if (name == "proof-status" || name == "flake-status" ||
        name == "repository-acceptance" || name == "first-build") {
        return handleReadOnlyProofQuery(name, message);
    }
    if (name == "plan") {
        return handlePlanQuery(message);
    }
    if (name == "flake-plan") {
        return handleFlakePlanQuery(message);
    }
    if (name == "sign-off-flake" || name == "sign-off-flake-run" || name == "accept-repository" ||
        name == "record-first-build") {
        if (!isAdmin) {
            return errorReply("Command '" + name + "' requires the host-only admin socket");
        }
        if (name == "record-first-build" && !proofStore.configured()) {
            return errorReply("Proof store is not configured");
        }
    }
    auto command = std::make_shared<Command>();
    command->message = message;
    command->isAdmin = isAdmin;
    command->callerFolder = std::move(callerFolder);
    const auto requirePositiveId = [](const nlohmann::json& obj, const char* key) {
        const auto& val = obj.at(key);
        if (!(val.is_number_unsigned() || (val.is_number_integer() && val.get<std::int64_t>() >= 0))) {
            throw std::invalid_argument(std::string("Field '") + key + "' must be a non-negative integer");
        }
        return val.get<std::uint64_t>();
    };
    if (name == "submit") {
        if (hasJsonValue(message, "diagnostic_inputs")) {
            return errorReply("diagnostic_inputs is only supported for ad-hoc run requests");
        }
        if (const auto refusal =
                backgroundWorkRefusalReason(config.backgroundWorkStatusPath, "scheduled test or build job")) {
            return errorReply(*refusal);
        }
        if (const auto err = checkOptionalPriorityField(message, "priority")) {
            return errorReply(*err);
        }
        auto assets = parseAssetsField(message);
        const auto queueName = submittedQueue(message);
        if (!validQueueName(queueName)) {
            return errorReply("A queue name has 1 to 64 characters from a-z, 0-9, '.', '_' and '-', starting "
                              "with a letter or digit");
        }
        SelectionOptions selOpts;
        if (const auto refusal = parseSubmitSelection(message, selOpts)) {
            return errorReply(*refusal);
        }
        selOpts.vmCache = config.local.vmCache;
        const auto worktree = message.at("worktree").get<std::string>();
        const bool standardGate = !selOpts.selectAll && !selOpts.dirty && selOpts.explicitJobs.empty() &&
            selOpts.jobSpecs.empty() && selOpts.onlyTests.empty() && selOpts.focusTests.empty() &&
            selOpts.repeat == 1 && selOpts.recordProofs;
        std::string replaceKey;
        if (message.contains("replace_key")) {
            readOptionalJson(message, "replace_key", replaceKey);
        } else if (message.value("replaceable", standardGate)) {
            replaceKey = "gate:" + worktree;
        }
        RequestIdentityFields identity;
        if (const auto err = parseRequestIdentityFields(message, identity)) {
            return errorReply(*err);
        }
        if (const auto err = checkOptionalPriorityField(message, "early_occurrences_over")) {
            return errorReply(*err);
        }
        if (const auto err = checkOptionalBool(message, "local_only")) {
            return errorReply(*err);
        }
        ParsedExportFields exportFields;
        if (const auto refusal = parseExportFields(message, worktree, exportFields)) {
            return errorReply(*refusal);
        }
        if (const auto refusal = acceptKnownAdvisoriesRefusal(
                selOpts, identity.attemptId, identity.requestKind, identity.chatId, exportFields.exportPaths,
                exportFields.exportEvidenceOnly)) {
            return errorReply(*refusal);
        }
        // A pending-mode submit answers with the plan of what it queued: one selection decides and explains.
        const bool reportPlan = (message.contains("mode") && message["mode"].is_string() &&
                                 message["mode"].get<std::string>() == "pending") ||
            (message.contains("report_plan") && message["report_plan"].is_boolean() &&
             message["report_plan"].get<bool>());
        std::optional<PlanSummary> plan;
        if (reportPlan) {
            plan.emplace();
        }
        const HeapTrimScope heapTrimScope{this};
        command->request = std::make_shared<Request>(makeRequest(
            0, worktree, message.value("base", std::string{}),
            std::move(assets), proofSnapshot(), selOpts, plan ? &*plan : nullptr));
        if (plan) {
            command->request->planJson = planSummaryToJson(*plan, message.value("environments", false)).dump(-1, ' ', true);
        }
        command->request->queueName = queueName;
        command->request->replaceKey = std::move(replaceKey);
        if (callerIdentity) {
            identity.chatId = callerIdentity->chatId;
            identity.requestKind = callerIdentity->requestKind;
            if (!identity.attemptId.empty()) {
                identity.attemptId = callerIdentity->attemptId;
            }
        }
        applyRequestIdentityFields(*command->request, std::move(identity));
        command->request->stopOnFailure = message.value("stop_on_failure", false);
        command->request->stopSiblingsOnFailure = message.value("stop_siblings_on_failure", false);
        if (hasJsonValue(message, "early_occurrences_over")) {
            command->request->earlyStartFloor = parsePriorityKeyJson(message["early_occurrences_over"]);
        }
        if (!hooks.simulated) {
            if (const auto localCaps = scheduler.capabilitiesPtr("local");
                localCaps && localCaps->probed && !localCaps->packageBackend.empty()) {
                const auto stamp = localPackageDbStamp(localCaps->packageBackend);
                if (!stamp.empty() && stamp != localCaps->packageDbStamp) {
                    try {
                        auto pkgs = probeAllRunnerPackages(Host("local"), localCaps->packageBackend);
                        if (!pkgs.empty()) {
                            command->refreshedLocalPackages.emplace(stamp, std::move(pkgs));
                        }
                    } catch (const std::exception&) {
                    }
                }
            }
        }
        applyExportFields(*command->request, std::move(exportFields));
        command->request->exportFolder = command->callerFolder;
    } else if (name == "run") {
        if (const auto refusal =
                backgroundWorkRefusalReason(config.backgroundWorkStatusPath, "ad-hoc build or test job")) {
            return errorReply(*refusal);
        }
        if (const auto err = checkOptionalPriorityField(message, "priority")) {
            return errorReply(*err);
        }
        const auto queueName = submittedQueue(message);
        if (!validQueueName(queueName)) {
            return errorReply("A queue name has 1 to 64 characters from a-z, 0-9, '.', '_' and '-', starting "
                              "with a letter or digit");
        }
        AdHocRunOptions opts;
        opts.workdir = message.at("workdir").get<std::string>();
        opts.command = message.at("exec").get<std::string>();
        opts.kind = message.value("kind", std::string("check"));
        opts.label = message.value("label", std::string("adhoc"));
        if (hasJsonValue(message, "history_key")) {
            if (!message["history_key"].is_string()) {
                return errorReply("Field 'history_key' must be a string");
            }
            opts.historyKey = message["history_key"].get<std::string>();
            if (!opts.historyKey.empty() && !validCacheName(opts.historyKey)) {
                return errorReply("Invalid ad-hoc history_key '" + opts.historyKey + "'");
            }
        }
        opts.dirty = message.value("dirty", true);
        opts.localOnly = message.value("local_only", false);
        if (hasJsonValue(message, "memory_mib")) {
            const auto mb = message.at("memory_mib").get<std::int64_t>();
            if (mb <= 0 || mb > 1'048'576) {
                return errorReply("memory_mib must be between 1 and 1048576");
            }
            opts.memoryLimitBytes = mb * mib;
        }
        if (hasJsonValue(message, "time_limit_seconds")) {
            if (!message["time_limit_seconds"].is_number_integer()) {
                return errorReply("Field 'time_limit_seconds' must be an integer");
            }
            const auto sec = message.at("time_limit_seconds").get<std::int64_t>();
            if (sec < 1 || sec > 24 * 3600) {
                return errorReply("time_limit_seconds must be between 1 and 86400");
            }
            opts.timeLimitSeconds = sec;
        }
        opts.cacheName = message.value("cache", std::string{});
        readOptionalJson(message, "env", opts.extraEnv);
        if (hasJsonValue(message, "diagnostic_inputs")) {
            opts.diagnosticInputs =
                std::make_shared<DiagnosticInputPackage>(parseDiagnosticInputPackage(message.at("diagnostic_inputs")));
        }
        opts.assetRepositories = parseAssetsField(message);
        readOptionalJson(message, "commit", opts.commit);
        if (opts.commit) {
            const auto& commit = *opts.commit;
            if ((commit.size() != 40 && commit.size() != 64) ||
                commit.find_first_not_of("0123456789abcdef") != std::string::npos) {
                return errorReply("Field 'commit' must be a full object name, not " + commit);
            }
            if (message.value("dirty", false)) {
                return errorReply("A run of a commit carries no uncommitted changes: it cannot be dirty");
            }
            opts.dirty = false;
        }
        std::string replaceKey;
        readOptionalJson(message, "replace_key", replaceKey);
        RequestIdentityFields identity;
        if (const auto err = parseRequestIdentityFields(message, identity)) {
            return errorReply(*err);
        }
        ParsedExportFields exportFields;
        if (const auto refusal = parseExportFields(message, resolveAdHocWorktreeForExport(opts.workdir), exportFields)) {
            return errorReply(*refusal);
        }
        const HeapTrimScope heapTrimScope{this};
        command->request = std::make_shared<Request>(makeAdHocRequest(0, opts));
        command->request->queueName = queueName;
        command->request->replaceKey = std::move(replaceKey);
        if (callerIdentity) {
            identity.chatId = callerIdentity->chatId;
            identity.requestKind = callerIdentity->requestKind;
            if (!identity.attemptId.empty()) {
                identity.attemptId = callerIdentity->attemptId;
            }
        }
        applyRequestIdentityFields(*command->request, std::move(identity));
        applyExportFields(*command->request, std::move(exportFields));
        command->request->exportFolder = command->callerFolder;
    } else if (name == "fetch-artifacts") {
        static_cast<void>(requirePositiveId(message, "id"));
        static_cast<void>(message.at("job").get<std::string>());
        if (hasJsonValue(message, "max_bytes")) {
            static_cast<void>(requirePositiveId(message, "max_bytes"));
        }
        if (hasJsonValue(message, "dest")) {
            static_cast<void>(validatePlainAbsolutePath(message.at("dest").get<std::string>(), "dest"));
        }
    } else if (name == "wait" || name == "cancel") {
        static_cast<void>(requirePositiveId(message, "id"));
        if (name == "wait") {
            bool follow = false;
            if (const auto err = checkOptionalBool(message, "follow", &follow)) {
                return errorReply(*err);
            }
            if (follow) {
                command->follower = std::make_shared<Follower>();
            }
        }
        if (name == "cancel") {
            if (const auto err = checkOptionalBool(message, "wait")) {
                return errorReply(*err);
            }
        }
    } else if (name == "status") {
        if (hasJsonValue(message, "id")) {
            static_cast<void>(requirePositiveId(message, "id"));
        } else if (hasJsonValue(message, "attempt_id")) {
            std::string attempt;
            if (const auto err = readValidatedString(
                    message, "attempt_id",
                    [](const std::string& s) { return !s.empty() && validAttemptId(s); },
                    "Field 'attempt_id' must be 1..128 printable ASCII characters", attempt)) {
                return errorReply(*err);
            }
        }
    } else if (name == "attempt-status") {
        if (!hasJsonValue(message, "attempt_id") || !message.at("attempt_id").is_string() ||
            message.at("attempt_id").get<std::string>().empty() ||
            !validAttemptId(message.at("attempt_id").get<std::string>())) {
            return errorReply("Field 'attempt_id' must be 1..128 printable ASCII characters");
        }
    } else if (name == "job-stats") {
        std::uint64_t sinceRev = 0;
        if (hasJsonValue(message, "since_history_revision")) {
            sinceRev = requirePositiveId(message, "since_history_revision");
        }
        if (const auto& store = scheduler.history()) {
            noteHeapTrimNeeded();
            return store->jobStatsJson(sinceRev);
        }
        return {{"done", true}, {"unchanged", false}, {"history_revision", 0}, {"jobs", nlohmann::json::object()}};
    } else if (name == "history") {
        if (!message.contains("job") || !message["job"].is_string()) {
            return errorReply("Field 'job' must be a string");
        }
        const auto jobId = message.at("job").get<std::string>();
        if (jobId.empty() || jobId.find('/') != std::string::npos || jobId.find('\0') != std::string::npos) {
            return errorReply("Invalid job ID '" + jobId + "'");
        }
        if (const auto& store = scheduler.history()) {
            return store->jobHistoryJson(jobId);
        }
        return {{"done", true}, {"job", jobId}, {"history_revision", 0}, {"rows", nlohmann::json::array()}};
    } else if (name == "why-waiting") {
        static_cast<void>(message.at("job").get<std::string>());
    } else if (name == "prioritize") {
        if (message.contains("top")) {
            static_cast<void>(requirePositiveId(message, "top"));
        } else if (message.contains("updates")) {
            if (!message.at("updates").is_array()) {
                return errorReply("Expected 'updates' to be a JSON array");
            }
        } else if (message.contains("id")) {
            static_cast<void>(requirePositiveId(message, "id"));
        } else {
            if (!message.contains("priorities") || !message.at("priorities").is_object()) {
                return errorReply("Expected 'priorities' to be a JSON object");
            }
            for (const auto& [k, v] : message.at("priorities").items()) {
                static_cast<void>(k);
                if (!parsePriorityKeyJson(v)) {
                    return errorReply("Request priority must be a 64-bit integer or an array of up to 32 64-bit integers");
                }
            }
        }
    } else if (name == "drain") {
        if (hasJsonValue(message, "runner")) {
            static_cast<void>(message.at("runner").get<std::string>());
        }
    } else if (name == "resume") {
        static_cast<void>(message.at("runner").get<std::string>());
    } else if (name == "stop-jobs") {
        static_cast<void>(requirePositiveId(message, "id"));
        if (const auto err = checkOptionalBool(message, "stop_admission")) {
            return errorReply(*err);
        }
        if (const auto err = checkOptionalBool(message, "kill_running")) {
            return errorReply(*err);
        }
        if (hasJsonValue(message, "jobs")) {
            static_cast<void>(message.at("jobs").get<std::vector<std::string>>());
        }
    } else if (name == "read-log") {
        static_cast<void>(requirePositiveId(message, "id"));
        static_cast<void>(message.at("job").get<std::string>());
        if (hasJsonValue(message, "max_bytes")) {
            static_cast<void>(requirePositiveId(message, "max_bytes"));
        }
        if (hasJsonValue(message, "offset") &&
            !(message["offset"].is_number_unsigned() ||
              (message["offset"].is_number_integer() && message["offset"].get<std::int64_t>() >= 0))) {
            return errorReply("Field 'offset' must be a non-negative integer");
        }
    } else if (name == "recent-requests") {
        if (hasJsonValue(message, "limit")) {
            static_cast<void>(requirePositiveId(message, "limit"));
        }
        if (hasJsonValue(message, "chat_id") && !message["chat_id"].is_string()) {
            return errorReply("Field 'chat_id' must be a string");
        }
    } else if (name == "sign-off-flake" || name == "sign-off-flake-run") {
        if (!ProofStore::isHexKey(message.at("key").get<std::string>())) {
            return errorReply("Invalid flake sign-off parameters");
        }
    } else if (name == "accept-repository") {
        if (const auto refusal = acceptRepositoryRefusal(message)) {
            return errorReply(*refusal);
        }
    } else if (name == "record-first-build") {
        const auto seeddesk = message.at("seeddesk").get<std::string>();
        const auto repository = message.at("repository").get<std::string>();
        const auto commit = message.at("commit").get<std::string>();
        const bool wrote = proofStore.recordFirstBuild(seeddesk, repository, commit);
        return {{"done", true}, {"recorded", wrote},
                {"key", ProofStore::repositoryBuildKey(repository, commit)}};
    } else if (name == "reload") {
        if (!reloadOptions) {
            return errorReply("Live config reload is not configured for this service instance");
        }
        try {
            command->preloadedConfig = loadConfig(*reloadOptions);
        } catch (const std::exception& error) {
            std::cerr << "Config reload failed (keeping previous configuration): " << error.what() << '\n';
            return errorReply(std::string("Config reload failed (kept previous configuration): ") + error.what());
        }
    } else {
        return errorReply("Unknown command " + name);
    }
    auto reply = command->reply.get_future();
    if (!post(command)) {
        return errorReply("SDScheduler is stopping and takes no new commands");
    }
    if (command->follower) {
        while (true) {
            auto line = command->follower->next();
            if (line.value("done", false)) {
                return executePhase2(command, std::move(line));
            }
            if (!send(line)) {
                command->follower->close();
                return nullptr;
            }
        }
    }
    return executePhase2(command, reply.get());
    } catch (const nlohmann::json::exception& error) {
        return errorReply(std::string("Invalid request payload: ") + error.what());
    } catch (const std::exception& error) {
        return errorReply(error.what());
    }
}

void Service::publishStatusToSubscribers(bool force)
{
    if (!force && subscriberCount.load(std::memory_order_relaxed) == 0) {
        return;
    }
    std::vector<std::shared_ptr<StatusSubscriber>> activeSubs;
    {
        const std::lock_guard lock(subscribersMutex);
        subscribers.erase(
            std::remove_if(subscribers.begin(), subscribers.end(),
                           [](const std::shared_ptr<StatusSubscriber>& sub) { return !sub || sub->isClosed(); }),
            subscribers.end());
        subscriberCount.store(subscribers.size(), std::memory_order_relaxed);
        if (subscribers.empty()) {
            return;
        }
        activeSubs = subscribers;
    }
    const auto status = overallStatus();
    auto payload = std::make_shared<const std::string>(
        status.dump(-1, ' ', false, nlohmann::json::error_handler_t::replace) + '\n');
    const auto rev = statusRevision;
    lastSubscriberPublish = currentNow();
    for (const auto& sub : activeSubs) {
        sub->publish(payload, rev);
    }
}

void Service::removeSubscriber(const std::shared_ptr<StatusSubscriber>& sub) noexcept
{
    const std::lock_guard lock(subscribersMutex);
    subscribers.erase(std::remove(subscribers.begin(), subscribers.end(), sub), subscribers.end());
    subscriberCount.store(subscribers.size(), std::memory_order_relaxed);
}

void Service::closeAllSubscribers() noexcept
{
    std::vector<std::shared_ptr<StatusSubscriber>> toClose;
    {
        const std::lock_guard lock(subscribersMutex);
        toClose.swap(subscribers);
        subscriberCount.store(0, std::memory_order_relaxed);
    }
    for (const auto& sub : toClose) {
        if (sub) {
            sub->close();
        }
    }
}

void Service::serveSubscribe(int fd, const std::function<bool()>& shouldAbort)
{
    auto sub = std::make_shared<StatusSubscriber>();
    if (sub->fd() < 0) {
        sendLine(fd, errorReply("Could not create subscriber notification handle"), shouldAbort,
                 std::chrono::seconds(5));
        return;
    }
    auto command = std::make_shared<Command>();
    command->message = {{"command", "subscribe"}};
    command->subscriber = sub;
    auto regFuture = command->reply.get_future();
    if (!post(command)) {
        sendLine(fd, errorReply("SDScheduler is stopping and takes no new commands"), shouldAbort,
                 std::chrono::seconds(5));
        return;
    }
    const auto regReply = regFuture.get();
    if (regReply.contains("error")) {
        sendLine(fd, regReply, shouldAbort, std::chrono::seconds(5));
        return;
    }

    std::uint64_t lastSentRev = 0;
    constexpr auto subscriberStallLimit = std::chrono::seconds(5);
    while (true) {
        if (auto payload = sub->take(lastSentRev); payload && *payload) {
            if (!sendRawLine(fd, **payload, shouldAbort, subscriberStallLimit)) {
                break;
            }
        }
        if (sub->isClosed() || (shouldAbort && shouldAbort())) {
            break;
        }
        pollfd pfds[2]{{fd, POLLRDHUP | POLLIN, 0}, {sub->fd(), POLLIN, 0}};
        const int ready = poll(pfds, 2, 500);
        if (ready < 0) {
            if (errno == EINTR) {
                continue;
            }
            break;
        }
        if (ready == 0) {
            continue;
        }
        if ((pfds[0].revents & (POLLRDHUP | POLLERR | POLLHUP | POLLNVAL)) != 0) {
            break;
        }
        if ((pfds[0].revents & POLLIN) != 0) {
            char peek = 0;
            const auto got = recv(fd, &peek, 1, MSG_PEEK | MSG_DONTWAIT);
            if (got == 0 || (got < 0 && errno != EAGAIN && errno != EWOULDBLOCK && errno != EINTR)) {
                break;
            }
        }
        if ((pfds[1].revents & POLLIN) != 0) {
            std::uint64_t counter = 0;
            while (read(sub->fd(), &counter, sizeof(counter)) > 0) {
            }
        }
    }
    sub->close();
    removeSubscriber(sub);
}

void Service::serveAttempt(int fd, const nlohmann::json& opening, std::string& buffer,
                           const std::function<bool()>& shouldAbort,
                           std::optional<RequestIdentityFields> callerIdentity)
{
    constexpr auto replyStallLimit = std::chrono::seconds(5);
    AttemptEvent open;
    open.kind = AttemptEvent::Kind::Open;
    if (const auto refusal = parseAttemptOpening(opening, open.identity, open.report)) {
        sendLine(fd, errorReply(*refusal), shouldAbort, replyStallLimit);
        return;
    }
    if (callerIdentity) {
        if (callerIdentity->attemptId.empty() || open.identity.attemptId != callerIdentity->attemptId) {
            sendLine(fd,
                     errorReply("This sandbox was not started for attempt " + open.identity.attemptId +
                                ", so SDScheduler does not open it"),
                     shouldAbort, replyStallLimit);
            return;
        }
        open.identity.chatId = callerIdentity->chatId;
        open.identity.requestKind = callerIdentity->requestKind;
    }
    const auto holder = nextAttemptHolder.fetch_add(1, std::memory_order_relaxed);
    open.holder = holder;
    const auto attemptId = open.identity.attemptId;
    const auto deliver = [this](AttemptEvent event) {
        auto command = std::make_shared<Command>();
        command->message = {{"command", "attempt"}};
        command->attemptEvent = std::move(event);
        auto reply = command->reply.get_future();
        if (!post(command)) {
            return nlohmann::json(errorReply("SDScheduler is stopping and takes no new commands"));
        }
        return reply.get();
    };
    const auto opened = deliver(std::move(open));
    if (opened.contains("error")) {
        sendLine(fd, opened, shouldAbort, replyStallLimit);
        return;
    }
    // The holder's reports follow, one whole report per line, until it closes the connection. A malformed report
    // ends the connection with its refusal; what the holder reported before stands.
    if (sendLine(fd, opened, shouldAbort, replyStallLimit)) {
        while (!(shouldAbort && shouldAbort())) {
            const auto line = receiveLine(fd, buffer);
            if (!line) {
                break;
            }
            AttemptEvent report;
            report.kind = AttemptEvent::Kind::Report;
            report.holder = holder;
            report.identity.attemptId = attemptId;
            std::optional<std::string> refusal;
            try {
                refusal = parseAttemptReport(nlohmann::json::parse(*line), report.report);
            } catch (const nlohmann::json::exception& error) {
                refusal = std::string("An attempt report is a JSON object: ") + error.what();
            }
            if (refusal) {
                sendLine(fd, errorReply(*refusal), shouldAbort, replyStallLimit);
                break;
            }
            if (deliver(std::move(report)).contains("error")) {
                break;
            }
        }
    }
    AttemptEvent release;
    release.kind = AttemptEvent::Kind::Release;
    release.holder = holder;
    release.identity.attemptId = attemptId;
    deliver(std::move(release));
}

void Service::handleAttemptEvent(const std::shared_ptr<Command>& command)
{
    const auto& event = *command->attemptEvent;
    const auto now = std::chrono::system_clock::now();
    const auto& attemptId = event.identity.attemptId;
    if (event.kind == AttemptEvent::Kind::Open) {
        auto [found, inserted] = attempts.try_emplace(attemptId);
        auto& attempt = found->second;
        // An attempt opened again (its holder re-executed itself, or SDScheduler restarted under it) keeps the start
        // its first opening named: the attempt is the same one.
        const auto nowUnixMs = std::chrono::duration_cast<std::chrono::milliseconds>(now.time_since_epoch()).count();
        const auto started = (!inserted && attempt.identity.startedUnixMs > 0) ? attempt.identity.startedUnixMs
            : (event.identity.startedUnixMs > 0 ? event.identity.startedUnixMs : nowUnixMs);
        attempt.identity = event.identity;
        attempt.identity.startedUnixMs = started;
        attempt.report = event.report;
        attempt.holder = event.holder;
        attempt.updatedAt = now;
        attempt.sequence = ++attemptChanges;
        attempt.link = event.report.outcome.empty() ? AttemptLink::Live : AttemptLink::Ended;
        forgetOldestUnheldAttempts();
        command->answer({{"done", true}, {"attempt_id", attemptId}, {"started_unix_ms", started}});
        return;
    }
    const auto found = attempts.find(attemptId);
    // Only the attempt's latest holder speaks for it: an earlier connection that a reopening took over is ignored.
    if (found == attempts.end() || found->second.holder != event.holder) {
        command->answer({{"done", true}, {"ignored", true}});
        return;
    }
    auto& attempt = found->second;
    if (event.kind == AttemptEvent::Kind::Report) {
        attempt.report = event.report;
        attempt.updatedAt = now;
        attempt.sequence = ++attemptChanges;
        if (!event.report.outcome.empty()) {
            attempt.link = AttemptLink::Ended;
        }
    } else if (attempt.link == AttemptLink::Live) {
        attempt.link = AttemptLink::Detached;
        attempt.updatedAt = now;
        attempt.sequence = ++attemptChanges;
    }
    forgetOldestUnheldAttempts();
    command->answer({{"done", true}});
}

void Service::noteAttemptRequestEnded(const Request& request)
{
    if (request.attemptId.empty()) {
        return;
    }
    const auto found = attempts.find(request.attemptId);
    if (found == attempts.end()) {
        return;
    }
    auto& ended = found->second.endedRequests;
    ended[request.id] = countsOfJobs(request.jobs);
    while (ended.size() > kMaxAttemptEndedRequests) {
        ended.erase(ended.begin());
    }
}

void Service::forgetOldestUnheldAttempts()
{
    std::vector<std::pair<std::uint64_t, std::string>> unheld;
    for (const auto& [attemptId, attempt] : attempts) {
        if (attempt.link != AttemptLink::Live) {
            unheld.emplace_back(attempt.sequence, attemptId);
        }
    }
    if (unheld.size() <= kMaxUnheldAttempts) {
        return;
    }
    std::sort(unheld.begin(), unheld.end());
    for (std::size_t index = 0; index < unheld.size() - kMaxUnheldAttempts; ++index) {
        attempts.erase(unheld[index].second);
    }
}

std::optional<AttemptRequestView> Service::attemptRequestView(
    const Attempt& attempt, const std::map<std::uint64_t, AttemptRequestView>& liveViews) const
{
    const auto& attemptId = attempt.identity.attemptId;
    // The holder alone says which request it follows: before it names one (planning, or a gate with nothing to
    // run), no request of the attempt speaks for it.
    const auto followed = attempt.report.requestId;
    if (!followed) {
        return std::nullopt;
    }
    // A request of another attempt is never this one's to show, even when its report names it.
    const auto found = requests.find(*followed);
    if (found != requests.end() && found->second && found->second->attemptId != attemptId) {
        return std::nullopt;
    }
    if (const auto live = liveViews.find(*followed); live != liveViews.end()) {
        return live->second;
    }
    if (const auto ended = attempt.endedRequests.find(*followed); ended != attempt.endedRequests.end()) {
        AttemptRequestView view;
        view.id = *followed;
        view.counts = ended->second;
        return view;
    }
    if (found != requests.end() && found->second) {
        const auto& request = *found->second;
        AttemptRequestView view;
        view.id = request.id;
        view.counts = countsOfJobs(request.jobs);
        view.waiting = request.state == RequestState::Waiting;
        view.active = request.state == RequestState::Active;
        view.phase = view.waiting ? "queued" : "running";
        return view;
    }
    return std::nullopt;
}

Attempt Service::implicitAttempt(const Request& request)
{
    Attempt attempt;
    attempt.identity.attemptId = request.attemptId;
    attempt.identity.requestKind = request.requestKind;
    attempt.identity.chatId = request.chatId;
    attempt.identity.worktree = request.worktree;
    attempt.identity.startedUnixMs =
        std::chrono::duration_cast<std::chrono::milliseconds>(request.submittedAt.time_since_epoch()).count();
    attempt.report.requestId = request.id;
    if (ended(request)) {
        attempt.report.outcome = toString(request.state);
    }
    attempt.link = ended(request) ? AttemptLink::Ended : AttemptLink::Live;
    attempt.updatedAt = request.endedAt.value_or(request.submittedAt);
    return attempt;
}

nlohmann::json Service::attemptStatus(const std::string& attemptId) const
{
    // A running attempt reads exactly as the overall status shows it.
    auto overall = overallStatus();
    for (auto& entry : overall["attempts"]) {
        if (entry.value("attempt_id", std::string()) == attemptId) {
            return {{"done", true}, {"attempt", std::move(entry)}};
        }
    }
    if (const auto found = attempts.find(attemptId); found != attempts.end()) {
        return {{"done", true}, {"attempt", attemptToJson(found->second, attemptRequestView(found->second, {}))}};
    }
    // Nobody opened it: its newest request still in memory stands for it.
    for (auto it = requests.rbegin(); it != requests.rend(); ++it) {
        if (it->second && it->second->attemptId == attemptId) {
            const auto attempt = implicitAttempt(*it->second);
            return {{"done", true}, {"attempt", attemptToJson(attempt, attemptRequestView(attempt, {}))}};
        }
    }
    auto refusal = errorReply("There is no attempt " + attemptId);
    refusal["unknown"] = true;
    return refusal;
}

// Runs until SIGINT, SIGTERM or SIGHUP, then ends every request as cancelled.
bool Service::stepOnce()
{
    const auto interrupted = [] { return executionInterrupted.load(std::memory_order_relaxed); };
    std::deque<RunResult> finished;
    std::deque<std::shared_ptr<Command>> commands;
    bool doReload = false;
    std::optional<Config> preloadedReload;
    {
        const std::lock_guard lock(wakeup->mutex);
        finished.swap(results);
        commands.swap(inbox);
        doReload = reloadRequested;
        reloadRequested = false;
        preloadedReload = std::move(pendingReloadConfig);
        pendingReloadConfig.reset();
    }
    const auto prevRunningSize = running.size();
    const auto prevActiveSize = active.size();
    const auto prevWaitingSize = waiting.size();
    const auto prevHistoryRev = scheduler.historyRevision();
    bool hasMutatingCommand = false;
    bool subRegistered = false;
    for (const auto& cmd : commands) {
        if (!cmd) {
            continue;
        }
        if (cmd->subscriber) {
            subRegistered = true;
        }
        if (!isReadOnlyLoopCommand(*cmd)) {
            hasMutatingCommand = true;
        }
    }
    for (auto& result : finished) {
        collect(result);
    }
    const bool hadTeardowns = processTeardowns();
    const bool hadDiscoveries = processDiscoveries();
    const bool hadWorkspacePreps = processWorkspacePreps();
    const bool hadExportOutcomes = processExportOutcomes();
    const bool hadAsync = hadTeardowns || hadDiscoveries || hadWorkspacePreps || hadExportOutcomes;
    if (doReload && !cancelling && !draining) {
        static_cast<void>(reloadConfig(std::move(preloadedReload)));
    }
    for (const auto& command : commands) {
        try {
            handle(command);
        } catch (const std::exception& error) {
            std::cerr << "Command handling failed: " << error.what() << '\n';
            try {
                command->answer(errorReply(std::string("Invalid request payload: ") + error.what()));
            } catch (const std::exception&) {
            }
        }
    }
    const bool readOnlyWake = finished.empty() && !doReload && !hadAsync && !commands.empty() &&
        !hasMutatingCommand && !cancelling && !draining && !(interrupted() && !hooks.simulated);
    if (readOnlyWake) {
        maybeScheduleHeapTrim();
        return true;
    }
    const bool hadEvents = !finished.empty() || hasMutatingCommand || doReload || hadAsync;
    finishDrainedRunners();
    if (!cancelling && !draining) {
        checkRunnerHealth();
        maybeLaunchDiscoveries();
    }
    if (interrupted() && !cancelling && !hooks.simulated) {
        std::cerr << "Stopping SDScheduler\n";
        cancelling = true;
        const std::lock_guard lock(wakeup->mutex);
        closed = true;
    }
    {
        const auto now = currentNow();
        const auto dueStop = [&](const RunningJob& job) {
            return (cancelling || job.stopping || job.request->cancelRequested) &&
                (job.lastStopAt == Clock::time_point{} || now - job.lastStopAt >= std::chrono::seconds(1));
        };
        stopRuns(dueStop);
        for (auto& [rid, job] : running) {
            static_cast<void>(rid);
            if (dueStop(job)) {
                job.stopping = true;
                job.lastStopAt = now;
            }
        }
    }
    if (cancelling) {
        if (running.empty()) {
            return false;
        }
    } else if (draining) {
        endFinishedRequests();
        if (running.empty() && exportThreads.empty()) {
            const std::lock_guard lock(wakeup->mutex);
            closed = true;
            return false;
        }
    } else {
        // Re-check activate() immediately after planning drains a queue (proofs/blocked/tail
        // stragglers) so waiting requests feed idle cores without waiting for the next poll. Answer
        // submits after activation but before plan() starts jobs so wait -f catches early job
        // events.
        do {
            do {
                endFinishedRequests();
            } while (activate());
            replyToSubmits();
            plan();
        } while (std::any_of(active.begin(), active.end(), [this](const ActiveRequest& entry) {
            return !entry.request->exporting && entry.request->queue.empty() && !hasRuns(*entry.request);
        }) || activate());
    }
    replyToSubmits();
    const bool stateChanged = hadEvents || running.size() != prevRunningSize || active.size() != prevActiveSize ||
        waiting.size() != prevWaitingSize || scheduler.historyRevision() != prevHistoryRev;
    const bool heartbeatDue = (!running.empty() || !active.empty()) &&
        subscriberCount.load(std::memory_order_relaxed) > 0 &&
        (lastSubscriberPublish == Clock::time_point{} ||
         currentNow() - lastSubscriberPublish >= std::chrono::milliseconds(1500));
    if (stateChanged || heartbeatDue || subRegistered) {
        if (stateChanged || heartbeatDue) {
            ++statusRevision;
        }
        publishStatusToSubscribers(subRegistered);
    }
    maybeScheduleHeapTrim();
    if (!hooks.simulated) {
        std::cout << std::flush;
    }
    return true;
}

Clock::time_point Service::currentNow() const
{
    return hooks.now ? hooks.now() : Clock::now();
}

void Service::setHooksForTest(ServiceHooks testHooks)
{
    hooks = std::move(testHooks);
}

bool Service::stepForTest()
{
    return stepOnce();
}

nlohmann::json Service::submitPreparedForTest(std::shared_ptr<Request> request, nlohmann::json message)
{
    auto command = std::make_shared<Command>();
    if (!message.is_object()) {
        message = nlohmann::json::object();
    }
    message["command"] = "submit";
    command->message = std::move(message);
    command->request = std::move(request);
    auto replyFuture = command->reply.get_future();
    enqueue(command);
    replyToSubmits();
    return replyFuture.get();
}

nlohmann::json Service::commandForTest(const nlohmann::json& message, bool isAdmin)
{
    if (!message.is_object() || !message.contains("command") || !message["command"].is_string()) {
        return errorReply("Expected command object");
    }
    try {
    const auto name = message.at("command").get<std::string>();
    if (name == "proof-status" || name == "flake-status" ||
        name == "repository-acceptance" || name == "first-build") {
        return handleReadOnlyProofQuery(name, message);
    }
    if (name == "plan") {
        return handlePlanQuery(message);
    }
    if (name == "flake-plan") {
        return handleFlakePlanQuery(message);
    }
    if (name == "sign-off-flake" || name == "sign-off-flake-run" || name == "accept-repository" ||
        name == "record-first-build") {
        if (!isAdmin) {
            return errorReply("Command '" + name + "' requires the host-only admin socket");
        }
        if (name == "record-first-build" && !proofStore.configured()) {
            return errorReply("Proof store is not configured");
        }
        if (name == "accept-repository") {
            if (const auto refusal = acceptRepositoryRefusal(message)) {
                return errorReply(*refusal);
            }
        }
        if (name == "record-first-build") {
            const auto seeddesk = message.at("seeddesk").get<std::string>();
            const auto repository = message.at("repository").get<std::string>();
            const auto commit = message.at("commit").get<std::string>();
            const bool wrote = proofStore.recordFirstBuild(seeddesk, repository, commit);
            return {{"done", true}, {"recorded", wrote},
                    {"key", ProofStore::repositoryBuildKey(repository, commit)}};
        }
    }
    if (name == "job-stats") {
        std::uint64_t sinceRev = 0;
        readOptionalJson(message, "since_history_revision", sinceRev);
        if (const auto& store = scheduler.history()) {
            noteHeapTrimNeeded();
            return store->jobStatsJson(sinceRev);
        }
        return {{"done", true}, {"unchanged", false}, {"history_revision", 0}, {"jobs", nlohmann::json::object()}};
    }
    if (name == "history") {
        const auto jobId = message.at("job").get<std::string>();
        if (const auto& store = scheduler.history()) {
            return store->jobHistoryJson(jobId);
        }
        return {{"done", true}, {"job", jobId}, {"history_revision", 0}, {"rows", nlohmann::json::array()}};
    }
    if (name != "status" && name != "why-waiting" && name != "cancel" && name != "prioritize" &&
        name != "drain" && name != "resume" && name != "stop-jobs" && name != "read-log" &&
        name != "recent-requests" && name != "reload" && name != "fetch-artifacts" &&
        name != "sign-off-flake" && name != "sign-off-flake-run" && name != "accept-repository" &&
        name != "attempt-status") {
        return errorReply("Unknown command " + name);
    }
    auto command = std::make_shared<Command>();
    command->message = message;
    command->isAdmin = isAdmin;
    auto replyFuture = command->reply.get_future();
    if (!post(command)) {
        return errorReply("SDScheduler is stopping and takes no new commands");
    }
    stepOnce();
    if (replyFuture.wait_for(std::chrono::seconds(0)) != std::future_status::ready) {
        return {{"done", true}, {"async_waiting", true}};
    }
    return executePhase2(command, replyFuture.get());
    } catch (const std::exception& error) {
        return errorReply(error.what());
    }
}

nlohmann::json Service::attemptEventForTest(AttemptEvent event)
{
    auto command = std::make_shared<Command>();
    command->message = {{"command", "attempt"}};
    command->attemptEvent = std::move(event);
    auto replyFuture = command->reply.get_future();
    if (!post(command)) {
        return errorReply("SDScheduler is stopping and takes no new commands");
    }
    stepOnce();
    if (replyFuture.wait_for(std::chrono::seconds(0)) != std::future_status::ready) {
        return {{"done", true}, {"async_waiting", true}};
    }
    return replyFuture.get();
}

void Service::completeRunForTest(RunResult result)
{
    const std::lock_guard lock(wakeup->mutex);
    results.push_back(std::move(result));
}

ServiceTestSnapshot Service::snapshotForTest() const
{
    ServiceTestSnapshot snap;
    snap.endedCount = endedOrder.size();
    snap.draining = draining;
    snap.cancelling = cancelling;
    for (const auto& entry : active) {
        const auto& req = *entry.request;
        std::size_t runningCount = 0;
        for (const auto& [rid, rjob] : running) {
            static_cast<void>(rid);
            if (rjob.request->id == req.id) {
                ++runningCount;
            }
        }
        ServiceTestSnapshot::ActiveInfo info;
        info.id = req.id;
        info.priority = req.priority;
        info.queueName = req.queueName;
        info.queued = req.queue.size();
        info.running = runningCount;
        info.home = req.home;
        info.cancelling = req.cancelRequested;
        info.excludedRunners = req.excludedRunners;
        info.queuedItems.reserve(req.queue.size());
        for (const auto& item : req.queue) {
            ServiceTestSnapshot::QueuedInfo qi;
            qi.occId = item.effectiveId();
            qi.jobId = item.testCaseId;
            qi.onlyOn = item.onlyOn;
            for (const auto& [rAddr, wr] : item.waitReasons) {
                qi.waitCodes.emplace(rAddr, wr.code);
            }
            info.queuedItems.push_back(std::move(qi));
        }
        snap.active.push_back(std::move(info));
    }
    for (const auto& req : waiting) {
        snap.waiting.push_back({req->id, req->priority, req->queueName});
    }
    for (const auto& [rid, rjob] : running) {
        snap.running.push_back({rid, rjob.request->id, rjob.decision.runnerId, rjob.decision.run.jobId,
                                rjob.decision.effectiveId(), rjob.decision.run.jobKey,
                                rjob.decision.run.exclusive, rjob.decision.extra, rjob.stopping,
                                rjob.decision.run.workspaceLock, rjob.decision.run});
    }
    return snap;
}

void Service::addSimulatedRunnerForTest(std::string address, RunnerSettings settings,
                                        std::unique_ptr<RunnerSampler> sampler, std::unique_ptr<CpuSlice> slice)
{
    runnerConfigs[address] = settings;
    configuredServers[address] = settings;
    scheduler.addOrUpdateRunner(std::move(sampler));
    scheduler.reapplyHostRequirements();
    slices[address] = std::move(slice);
    runnerControls[address] = {RunnerState::Online, false, true, {}, {}, Clock::now(), {}};
    onRunnerCameOnline(address);
}

void Service::run(const std::function<void()>& ending)
{
    const auto interrupted = [] { return executionInterrupted.load(std::memory_order_relaxed); };
    while (stepOnce()) {

        const bool queued = std::any_of(active.begin(), active.end(),
                                        [](const ActiveRequest& entry) { return !entry.request->queue.empty(); });
        const bool hasStoppingRuns = std::any_of(running.begin(), running.end(), [](const auto& entry) {
            return entry.second.stopping || entry.second.request->cancelRequested;
        });
        auto interval = std::chrono::duration_cast<Clock::duration>(
            (cancelling || hasStoppingRuns) ? std::chrono::seconds(1) : std::chrono::seconds(10));
        if (!running.empty() && subscriberCount.load(std::memory_order_relaxed) > 0) {
            const auto heartbeat = std::chrono::duration_cast<Clock::duration>(std::chrono::milliseconds(1500));
            if (heartbeat < interval) {
                interval = heartbeat;
            }
        }
        if (queued && nextQueueDrainCheckAt && !cancelling && !draining) {
            const auto now = Clock::now();
            if (*nextQueueDrainCheckAt <= now) {
                interval = Clock::duration::zero();
            } else {
                const auto until = *nextQueueDrainCheckAt - now;
                if (until < interval) {
                    interval = until;
                }
            }
        }
        if (enableAutoDiscovery && !cancelling && !draining) {
            const auto now = Clock::now();
            for (const auto& [addr, srv] : configuredServers) {
                if (!srv.enabled || discoveryThreads.count(addr) != 0 ||
                    runningJobsOn(addr) > 0 || scheduler.hasRunner(addr) || slices.count(addr) != 0) {
                    continue;
                }
                const auto ctrlIt = runnerControls.find(addr);
                if (ctrlIt == runnerControls.end() || ctrlIt->second.manualDrain) {
                    continue;
                }
                if (ctrlIt->second.state != RunnerState::Offline &&
                    ctrlIt->second.state != RunnerState::NeedsLogin) {
                    continue;
                }
                if (ctrlIt->second.nextProbeAt <= now) {
                    interval = Clock::duration::zero();
                    break;
                }
                const auto until = ctrlIt->second.nextProbeAt - now;
                if (until < interval) {
                    interval = until;
                }
            }
        }
        std::unique_lock lock(wakeup->mutex);
        wakeup->changed.wait_for(lock, interval, [&] {
            return !results.empty() || !inbox.empty() || !discoveries.empty() || !workspacePreps.empty() ||
                !exportOutcomes.empty() || !finishedTeardowns.empty() ||
                reloadRequested || (!cancelling && interrupted()) ||
                (queued && std::any_of(cpuWaits.begin(), cpuWaits.end(), [&](auto& entry) {
                    return entry.second.sampler && entry.second.canStart(plannedRuns[entry.first]);
                }));
        });
    }

    if (ending) {
        ending();
    }
    stopAsyncWorkers();

    if (!cancelling) {
        // Draining: what finished keeps its verdict; only what still had work is cancelled.
        processExportOutcomes();
        endFinishedRequests();
    }
    for (auto& entry : active) {
        endRequest(entry.request, RequestState::Cancelled);
    }
    active.clear();
    for (auto& request : waiting) {
        endRequest(request, RequestState::Cancelled);
    }
    waiting.clear();
    cleanupTasks.stop();
    persistenceTasks.stop();
    stopHeapTrimWorker();
    replyToSubmits();
    std::deque<std::shared_ptr<Command>> commands;
    {
        const std::lock_guard lock(wakeup->mutex);
        closed = true;
        commands.swap(inbox);
    }
    for (const auto& command : commands) {
        command->answer(errorReply("SDScheduler stopped"));
    }
    std::cout << "SDScheduler stopped\n" << std::flush;
}

// Answers every command still open after the loop ended by an exception, so no client waits for ever.
void Service::fail(const std::string& message) noexcept
{
    closeAllSubscribers();
    std::deque<std::shared_ptr<Command>> commands;
    {
        const std::lock_guard lock(wakeup->mutex);
        closed = true;
        commands.swap(inbox);
    }
    for (const auto& [id, list] : waiters) {
        commands.insert(commands.end(), list.begin(), list.end());
    }
    waiters.clear();
    commands.insert(commands.end(), submitted.begin(), submitted.end());
    submitted.clear();
    for (const auto& command : commands) {
        try {
            command->answer(errorReply(message));
        } catch (const std::exception&) {
            // Already answered.
        }
    }
}

const RunnerSettings& Service::settingsOf(const std::string& address) const
{
    const auto found = runnerConfigs.find(address);
    if (found == runnerConfigs.end()) {
        throw std::runtime_error("Unknown runner " + address);
    }
    return found->second;
}

bool Service::isRunnerAcceptingWork(const std::string& address) const
{
    if (address == "local") {
        return true;
    }
    const auto found = runnerControls.find(address);
    return found == runnerControls.end() || found->second.state == RunnerState::Online;
}

std::size_t Service::runningJobsOn(const std::string& address) const
{
    return static_cast<std::size_t>(std::count_if(running.begin(), running.end(), [&](const auto& entry) {
        return entry.second.decision.runnerId == address;
    }));
}

void Service::teardownRunner(const std::string& address, RunnerState targetState, std::string message,
                             std::string loginUrl, bool eraseIfUnconfigured)
{
    if (address == "local") {
        return;
    }
    // Detach active workspaces BEFORE closing SSH so graceful drains reuse the existing
    // ControlMaster instead of spawning leaked masters. For unreachable runners
    // (Offline/NeedsLogin), skip blocking remote rm -rf and let startup sweep reclaim data/.
    const bool unreachable = (targetState == RunnerState::Offline || targetState == RunnerState::NeedsLogin);
    for (auto& entry : active) {
        if (unreachable) {
            if (const auto wsIt = entry.request->workspaces.find(address);
                wsIt != entry.request->workspaces.end() && wsIt->second) {
                wsIt->second->skipRemoteCleanup = true;
            }
        }
        leaveRunner(*entry.request, address, /*exclude=*/false, /*permanent=*/false);
        if (!entry.request->cancelRequested && !entry.request->stopAdmission) {
            requeueMissingBuilds(*entry.request);
        }
    }
    std::unique_ptr<CpuSlice> detachedSlice;
    if (const auto sliceIt = slices.find(address); sliceIt != slices.end()) {
        detachedSlice = std::move(sliceIt->second);
        slices.erase(sliceIt);
    }
    if (detachedSlice && unreachable) {
        detachedSlice->setSkipRemoteStop(true);
    }
    auto detachedSampler = scheduler.detachRunner(address);
    if (compilerStores) {
        compilerStores->forget(address);
    }
    cpuWaits.erase(address);
    lastFinishedAt.erase(address);
    runnerDrainOwner.erase(address);
    if (!hooks.simulated) {
        // Disallow keeping persistent ControlMasters for this runner so any late background cleanup closes its
        // transient SSH connection immediately upon release() rather than leaking a persistent master.
        SshConnections::instance().setPersistentAllowed(address, false);
        auto oldThreadIt = teardownThreads.find(address);
        std::shared_ptr<std::thread> previousTeardown;
        if (oldThreadIt != teardownThreads.end()) {
            previousTeardown = std::make_shared<std::thread>(std::move(oldThreadIt->second));
            teardownThreads.erase(oldThreadIt);
        }
        auto wk = wakeup;
        teardownThreads[address] = std::thread(
            [this, address, slice = std::move(detachedSlice), sampler = std::move(detachedSampler),
             previousTeardown = std::move(previousTeardown), wk = std::move(wk)]() mutable {
                if (previousTeardown && previousTeardown->joinable()) {
                    previousTeardown->join();
                }
                slice.reset();
                sampler.reset();
                SshConnections::instance().closeMachine(address);
                {
                    const std::lock_guard lock(wk->mutex);
                    finishedTeardowns.push_back(address);
                }
                wk->changed.notify_one();
            });
    } else {
        detachedSlice.reset();
        detachedSampler.reset();
    }
    if (hooks.onRunnerTeardown) {
        hooks.onRunnerTeardown(address, targetState);
    }
    if (eraseIfUnconfigured && configuredServers.count(address) == 0) {
        runnerControls.erase(address);
        runnerConfigs.erase(address);
        notifyServerUpdateScanner();
        return;
    }
    auto& ctrl = runnerControls[address];
    ctrl.state = targetState;
    ctrl.statusMessage = std::move(message);
    ctrl.loginUrl = std::move(loginUrl);
    ctrl.lastProbeAt = Clock::now();
    if (targetState == RunnerState::Offline || targetState == RunnerState::NeedsLogin) {
        ctrl.nextProbeAt = ctrl.lastProbeAt + config.rediscoveryInterval;
    } else {
        ctrl.nextProbeAt = Clock::time_point{};
    }
    notifyServerUpdateScanner();
}

bool Service::processTeardowns()
{
    std::deque<std::string> done;
    {
        const std::lock_guard lock(wakeup->mutex);
        done.swap(finishedTeardowns);
    }
    for (const auto& addr : done) {
        if (const auto it = teardownThreads.find(addr); it != teardownThreads.end()) {
            if (it->second.joinable()) {
                it->second.join();
            }
            teardownThreads.erase(it);
        }
    }
    return !done.empty();
}

void Service::finishDrainedRunners()
{
    std::vector<std::string> toFinish;
    for (const auto& [addr, ctrl] : runnerControls) {
        if (addr != "local" && ctrl.state == RunnerState::Draining && runningJobsOn(addr) == 0) {
            toFinish.push_back(addr);
        }
    }
    for (const auto& addr : toFinish) {
        const bool unconfigured = configuredServers.count(addr) == 0;
        const std::string reason = runnerControls[addr].manualDrain
            ? std::string("disabled (manual)")
            : (unconfigured ? std::string{} : std::string("disabled in configuration"));
        teardownRunner(addr, RunnerState::Disabled, reason, {}, unconfigured);
        std::cout << "Runner " << addr << (unconfigured ? " drained and removed\n" : " drained and disabled\n");
    }
}

nlohmann::json Service::drainRunner(const std::string& address)
{
    if (address == "local") {
        return errorReply("Cannot drain 'local'; use 'drain' without --runner to drain the whole service");
    }
    if (runnerControls.count(address) == 0 && configuredServers.count(address) == 0 && !scheduler.hasRunner(address)) {
        return errorReply("Unknown runner " + address);
    }
    auto& ctrl = runnerControls[address];
    ctrl.manualDrain = true;
    const auto activeCount = runningJobsOn(address);
    if (activeCount > 0) {
        ctrl.state = RunnerState::Draining;
        ctrl.statusMessage = "draining (manual)";
        ctrl.loginUrl.clear();
        clearGroupPinsForRunner(address);
        std::cout << "Draining runner " << address << " (" << activeCount << " running job(s))\n";
    } else {
        teardownRunner(address, RunnerState::Disabled, "disabled (manual)", {}, false);
        runnerControls[address].manualDrain = true;
        std::cout << "Disabled runner " << address << '\n';
    }
    return {{"done", true}, {"runner", address}, {"state", toString(runnerControls[address].state)},
            {"running", activeCount}};
}

nlohmann::json Service::resumeRunner(const std::string& address)
{
    if (address == "local") {
        return {{"done", true}, {"runner", "local"}, {"state", "online"}};
    }
    const auto cfgIt = configuredServers.find(address);
    const auto ctrlIt = runnerControls.find(address);
    if (cfgIt == configuredServers.end()) {
        if (ctrlIt == runnerControls.end()) {
            return errorReply("Unknown runner " + address);
        }
        return errorReply("Runner " + address +
                          " was removed from configuration; add it back to config or gate-runner-servers.json first");
    }
    auto& ctrl = runnerControls[address];
    ctrl.manualDrain = false;
    if (!cfgIt->second.enabled) {
        return errorReply("Runner " + address +
                          " is disabled in configuration; enable it in config or gate-runner-servers.json first");
    }
    if (ctrl.state == RunnerState::Draining && scheduler.hasRunner(address)) {
        ctrl.state = RunnerState::Online;
        ctrl.statusMessage.clear();
        ctrl.loginUrl.clear();
        std::cout << "Resumed runner " << address << '\n';
    } else if (ctrl.state != RunnerState::Online) {
        ctrl.state = RunnerState::Offline;
        ctrl.statusMessage = "reconnecting";
        ctrl.loginUrl.clear();
        ctrl.nextProbeAt = Clock::now();
        std::cout << "Resuming runner " << address << " (scheduled immediate re-discovery)\n";
    }
    return {{"done", true}, {"runner", address}, {"state", toString(ctrl.state)}};
}

nlohmann::json Service::reloadConfig(std::optional<Config> preloaded)
{
    Config updated;
    if (preloaded) {
        updated = std::move(*preloaded);
    } else {
        if (!reloadOptions) {
            return errorReply("Live config reload is not configured for this service instance");
        }
        try {
            updated = loadConfig(*reloadOptions);
        } catch (const std::exception& error) {
            std::cerr << "Config reload failed (keeping previous configuration): " << error.what() << '\n';
            return errorReply(std::string("Config reload failed (kept previous configuration): ") + error.what());
        }
    }
    for (const auto& warning : updated.warnings) {
        std::cerr << "Config reload warning: " << warning << '\n';
    }

    config.maxActiveRequests = updated.maxActiveRequests;
    config.runTimeLimit = updated.runTimeLimit;
    config.jobMemoryLimitBytes = updated.jobMemoryLimitBytes;
    if (const auto& store = scheduler.history()) {
        store->setDefaultJobMemoryLimit(config.jobMemoryLimitBytes);
    }
    config.idleSlicePriority = updated.idleSlicePriority;
    config.rediscoveryInterval = updated.rediscoveryInterval;
    config.maxRetainedLogDirs = updated.maxRetainedLogDirs;
    config.retainedLogMaxAge = updated.retainedLogMaxAge;
    config.retainedLogMaxBytes = updated.retainedLogMaxBytes;
    config.maxRetainedVmArtifacts = updated.maxRetainedVmArtifacts;
    config.retainedVmArtifactMaxAge = updated.retainedVmArtifactMaxAge;
    config.maxRetainedRequests = updated.maxRetainedRequests;
    config.verifiedStorageBases = updated.verifiedStorageBases;
    config.servers = updated.servers;
    config.local.targetCpuPercentage = updated.local.targetCpuPercentage;

    std::vector<std::string> updatedLocalDisks;
    {
        std::set<std::string> seen;
        for (const auto& disk : updated.local.disks) {
            std::error_code ec;
            if (std::filesystem::is_directory(disk, ec) && !ec && seen.insert(disk).second) {
                updatedLocalDisks.push_back(disk);
            }
        }
    }
    if (auto localCfg = runnerConfigs.find("local"); localCfg != runnerConfigs.end()) {
        localCfg->second.targetCpuPercentage = updated.local.targetCpuPercentage;
        if (!updatedLocalDisks.empty() && updatedLocalDisks != localCfg->second.disks) {
            localCfg->second.disks = updatedLocalDisks;
            config.local.disks = updatedLocalDisks;
            scheduler.updateRunnerDisks("local", updatedLocalDisks);
        }
    }
    scheduler.updateRunnerTargetCpu("local", updated.local.targetCpuPercentage);
    syncSliceQuota("local", updated.local.targetCpuPercentage);

    std::map<std::string, RunnerSettings> nextServers;
    for (const auto& server : updated.servers) {
        nextServers[server.address] = server;
    }

    std::vector<std::string> removedServers;
    for (const auto& [addr, prev] : configuredServers) {
        static_cast<void>(prev);
        if (nextServers.count(addr) == 0) {
            removedServers.push_back(addr);
        }
    }
    const auto previousServers = configuredServers;
    configuredServers = std::move(nextServers);

    for (const auto& addr : removedServers) {
        auto& ctrl = runnerControls[addr];
        ctrl.configured = false;
        if (runningJobsOn(addr) > 0) {
            ctrl.state = RunnerState::Draining;
            ctrl.statusMessage = "removed from configuration";
            ctrl.loginUrl.clear();
            clearGroupPinsForRunner(addr);
        } else {
            teardownRunner(addr, RunnerState::Disabled, {}, {}, true);
        }
    }

    for (const auto& [addr, srv] : configuredServers) {
        auto& ctrl = runnerControls[addr];
        ctrl.configured = true;
        if (!srv.enabled) {
            if (ctrl.state == RunnerState::Online || ctrl.state == RunnerState::Draining) {
                if (runningJobsOn(addr) > 0) {
                    ctrl.state = RunnerState::Draining;
                    ctrl.statusMessage = "disabled in configuration";
                    ctrl.loginUrl.clear();
                    clearGroupPinsForRunner(addr);
                } else {
                    teardownRunner(addr, RunnerState::Disabled, "disabled in configuration", {}, false);
                }
            } else {
                ctrl.state = RunnerState::Disabled;
                ctrl.statusMessage = "disabled in configuration";
                ctrl.loginUrl.clear();
                ctrl.nextProbeAt = Clock::time_point{};
            }
            continue;
        }
        const bool canLiveKeepOnline =
            (ctrl.state == RunnerState::Online || (ctrl.state == RunnerState::Draining && !ctrl.manualDrain)) &&
            scheduler.hasRunner(addr) && slices.count(addr) != 0;
        if (canLiveKeepOnline) {
            ctrl.state = RunnerState::Online;
            ctrl.statusMessage.clear();
            ctrl.loginUrl.clear();
            if (auto cfgIt = runnerConfigs.find(addr); cfgIt != runnerConfigs.end()) {
                cfgIt->second.targetCpuPercentage = srv.targetCpuPercentage;
            }
            scheduler.updateRunnerTargetCpu(addr, srv.targetCpuPercentage);
            syncSliceQuota(addr, srv.targetCpuPercentage);
        } else if (!ctrl.manualDrain) {
            const bool newlyAdded = previousServers.count(addr) == 0;
            if ((newlyAdded || ctrl.state == RunnerState::Disabled) &&
                runningJobsOn(addr) == 0 && !scheduler.hasRunner(addr) && slices.count(addr) == 0) {
                ctrl.state = RunnerState::Offline;
                ctrl.statusMessage = "connecting";
                ctrl.loginUrl.clear();
                ctrl.nextProbeAt = Clock::now();
            } else if (ctrl.state == RunnerState::Offline || ctrl.state == RunnerState::NeedsLogin) {
                ctrl.nextProbeAt = Clock::now();
            }
        }
    }

    notifyServerUpdateScanner();
    std::cout << "Reloaded configuration: local CPU target " << config.local.targetCpuPercentage << "%, "
              << configuredServers.size() << " remote server(s)\n";
    return {{"done", true}, {"local_cpu_percent", config.local.targetCpuPercentage},
            {"servers", configuredServers.size()}, {"warnings", updated.warnings}};
}

void Service::syncSliceQuota(const std::string& runner, float targetCpuPercentage,
                             const AvailableResources* preSampled)
{
    const auto sliceIt = slices.find(runner);
    if (sliceIt == slices.end() || !sliceIt->second) {
        return;
    }
    std::optional<AvailableResources> ownedSample;
    const AvailableResources* sample = preSampled;
    if (sample == nullptr) {
        ownedSample = scheduler.resources(runner);
        sample = ownedSample ? &*ownedSample : nullptr;
    }
    if (sample == nullptr || sample->cpuCount <= 0) {
        return;
    }
    const double desired = sample->cpuCount * (targetCpuPercentage / 100.0);
    if (desired > 0.0 && std::abs(desired - sliceIt->second->cores()) > 0.05) {
        sliceIt->second->requestQuotaUpdate(desired);
    }
}

void Service::checkRunnerHealth()
{
    std::vector<std::string> addresses;
    for (const auto& [addr, ctrl] : runnerControls) {
        static_cast<void>(ctrl);
        if (addr != "local") {
            addresses.push_back(addr);
        }
    }
    for (const auto& addr : addresses) {
        const auto ctrlIt = runnerControls.find(addr);
        if (ctrlIt == runnerControls.end()) {
            continue;
        }
        const auto state = ctrlIt->second.state;
        if ((state == RunnerState::Offline || state == RunnerState::NeedsLogin) &&
            scheduler.hasRunner(addr) && runningJobsOn(addr) == 0) {
            teardownRunner(addr, state, ctrlIt->second.statusMessage, ctrlIt->second.loginUrl, false);
            continue;
        }
        if (state != RunnerState::Online || !scheduler.hasRunner(addr) || runningJobsOn(addr) > 0) {
            continue;
        }
        const auto sampleErr = scheduler.latestSampleError(addr);
        if (!sampleErr) {
            continue;
        }
        try {
            std::rethrow_exception(sampleErr);
        } catch (const ConnectionLost& lost) {
            const auto newState = (lost.failureKind == SshFailureKind::TailscaleNeedsLogin)
                ? RunnerState::NeedsLogin
                : RunnerState::Offline;
            std::cerr << addr << ": connection lost while idle (" << toString(newState) << "): " << lost.what() << '\n';
            teardownRunner(addr, newState, lost.what(), lost.loginUrl, false);
        } catch (const std::exception&) {
            // Transient probe error that is not an SSH connection loss; let sampler retry.
        }
    }
}

bool Service::processDiscoveries()
{
    std::deque<DiscoveryOutcome> ready;
    {
        const std::lock_guard lock(wakeup->mutex);
        ready.swap(discoveries);
    }
    for (auto& outcome : ready) {
        if (const auto threadIt = discoveryThreads.find(outcome.address); threadIt != discoveryThreads.end()) {
            if (threadIt->second.joinable()) {
                threadIt->second.join();
            }
            discoveryThreads.erase(threadIt);
        }
        const auto srvIt = configuredServers.find(outcome.address);
        const auto ctrlIt = runnerControls.find(outcome.address);
        if (cancelling || draining || srvIt == configuredServers.end() || !srvIt->second.enabled ||
            (ctrlIt != runnerControls.end() && ctrlIt->second.manualDrain) ||
            teardownThreads.count(outcome.address) != 0 ||
            runningJobsOn(outcome.address) > 0 || scheduler.hasRunner(outcome.address) ||
            slices.count(outcome.address) != 0) {
            continue;
        }
        auto& ctrl = runnerControls[outcome.address];
        if (outcome.reachable && outcome.sampler && outcome.slice) {
            if (!hooks.simulated) {
                SshConnections::instance().setPersistentAllowed(outcome.address, true);
            }
            outcome.resolvedSettings.targetCpuPercentage = srvIt->second.targetCpuPercentage;
            outcome.sampler->updateTargetCpuPercentage(srvIt->second.targetCpuPercentage);
            runnerConfigs[outcome.address] = outcome.resolvedSettings;
            const double sliceCores = outcome.slice->cores();
            slices[outcome.address] = std::move(outcome.slice);
            scheduler.addOrUpdateRunner(std::move(outcome.sampler));
            scheduler.reapplyHostRequirements();
            ctrl.state = RunnerState::Online;
            ctrl.statusMessage.clear();
            ctrl.loginUrl.clear();
            ctrl.lastProbeAt = Clock::now();
            ctrl.nextProbeAt = Clock::time_point{};
            onRunnerCameOnline(outcome.address);
            notifyServerUpdateScanner(outcome.address);
            std::cout << outcome.address << ": came online (CPU limit " << sliceCores << " cores)\n";
        } else {
            const auto newState = (outcome.failureKind == SshFailureKind::TailscaleNeedsLogin)
                ? RunnerState::NeedsLogin
                : RunnerState::Offline;
            if (ctrl.state != newState || ctrl.statusMessage != outcome.message) {
                std::cerr << outcome.address << " is " << toString(newState) << ": " << outcome.message << '\n';
            }
            ctrl.state = newState;
            ctrl.statusMessage = outcome.message;
            ctrl.loginUrl = outcome.loginUrl;
            ctrl.lastProbeAt = Clock::now();
            ctrl.nextProbeAt = ctrl.lastProbeAt + config.rediscoveryInterval;
        }
    }
    return !ready.empty();
}

void Service::maybeLaunchDiscoveries()
{
    if (!enableAutoDiscovery || cancelling || draining) {
        return;
    }
    const auto now = Clock::now();
    for (const auto& [addr, srv] : configuredServers) {
        if (!srv.enabled || discoveryThreads.count(addr) != 0 || teardownThreads.count(addr) != 0 ||
            runningJobsOn(addr) > 0 || scheduler.hasRunner(addr) || slices.count(addr) != 0) {
            continue;
        }
        auto& ctrl = runnerControls[addr];
        if (ctrl.manualDrain) {
            continue;
        }
        if (ctrl.state != RunnerState::Offline && ctrl.state != RunnerState::NeedsLogin) {
            continue;
        }
        if (now < ctrl.nextProbeAt) {
            continue;
        }
        ctrl.lastProbeAt = now;
        const std::string prefix = remoteSlicePrefix(slicePrefix, ownerTag);
        const bool idlePrio = config.idleSlicePriority;
        const RunnerSettings srvCopy = srv;
        const auto logPolicy = config.logRetentionPolicy();
        const auto artifactPolicy = config.vmArtifactRetentionPolicy();
        const std::string tagCopy = ownerTag;
        auto wk = wakeup;
        discoveryThreads[addr] = std::thread([this, srvCopy, prefix, idlePrio, logPolicy, artifactPolicy, tagCopy,
                                              wk = std::move(wk)] {
            DiscoveryOutcome out;
            out.address = srvCopy.address;
            try {
                auto [resolved, sampler] = probeRemoteServer(srvCopy);
                const auto sample = sampler->waitForFirstSample();
                const auto& resources = sample.getResources();
                const double cores = std::max(0.1, resources.cpuCount * (resolved.targetCpuPercentage / 100.0));
                auto slice = std::make_unique<CpuSlice>(Host(resolved.address), cores, prefix, idlePrio);
                sampler->monitorCpuCgroup(slice->cgroup(), wk);
                const Host host(resolved.address);
                sweepHostWorkspaces(host, resolved.disks, {}, logPolicy, true, tagCopy);
                pruneHostArtifacts(host, resolved.failedVmArtifacts, artifactPolicy);
                sweepHostVmOverlays(host, "");
                out.resolvedSettings = std::move(resolved);
                out.sampler = std::move(sampler);
                out.slice = std::move(slice);
                out.reachable = true;
            } catch (const ConnectionLost& error) {
                out.failureKind = error.failureKind;
                out.message = error.what();
                out.loginUrl = error.loginUrl;
            } catch (const std::exception& error) {
                out.message = error.what();
            }
            {
                const std::lock_guard lock(wk->mutex);
                discoveries.push_back(std::move(out));
            }
            wk->changed.notify_one();
        });
    }
}

bool configureServiceAllocator(const char* arenaMaxEnv) noexcept
{
#if defined(__GLIBC__) && defined(M_ARENA_MAX)
    constexpr int kDefaultServiceArenaMax = 4;
    if (arenaMaxEnv != nullptr && arenaMaxEnv[0] != '\0') {
        return false;
    }
    return ::mallopt(M_ARENA_MAX, kDefaultServiceArenaMax) != 0;
#else
    static_cast<void>(arenaMaxEnv);
    return false;
#endif
}

bool configureServiceAllocator() noexcept
{
    return configureServiceAllocator(std::getenv("MALLOC_ARENA_MAX"));
}

void trimProcessHeap() noexcept
{
#if defined(__GLIBC__)
    static_cast<void>(::malloc_trim(0));
#endif
}

void Service::noteHeapTrimNeeded() const noexcept
{
    heapTrimNeeded.store(true, std::memory_order_release);
}

void Service::maybeScheduleHeapTrim()
{
    if (cancelling || draining) {
        return;
    }
    const auto now = currentNow();
    const bool idle = active.empty() && waiting.empty() && running.empty() &&
        exportThreads.empty() && workspacePrepThreads.empty();
    if (idle) {
        if (!heapTrimIdleSince) {
            heapTrimIdleSince = now;
        }
    } else {
        heapTrimIdleSince.reset();
    }
    if (!heapTrimNeeded.load(std::memory_order_acquire)) {
        heapTrimDirtySince.reset();
        return;
    }
    if (heapTrimInFlight.load(std::memory_order_acquire)) {
        return;
    }
    if (!heapTrimDirtySince) {
        heapTrimDirtySince = now;
    }
    const bool busyDue = (now - *heapTrimDirtySince >= kHeapTrimBusyInterval) &&
        (lastHeapTrimAt == Clock::time_point{} || now - lastHeapTrimAt >= kHeapTrimBusyInterval);
    const bool idleDue = idle && heapTrimIdleSince &&
        (now - *heapTrimIdleSince >= kHeapTrimIdleDelay) &&
        (now - *heapTrimDirtySince >= kHeapTrimIdleDelay) &&
        (lastHeapTrimAt == Clock::time_point{} || now - lastHeapTrimAt >= kHeapTrimIdleDelay);
    if (!busyDue && !idleDue) {
        return;
    }
    lastHeapTrimAt = now;
    heapTrimDirtySince.reset();
    if (hooks.simulated) {
        heapTrimNeeded.store(false, std::memory_order_release);
        if (hooks.trimHeap) {
            hooks.trimHeap();
        }
        return;
    }
    heapTrimInFlight.store(true, std::memory_order_release);
    {
        const std::lock_guard lock(heapTrimMutex);
        if (heapTrimStopping) {
            heapTrimInFlight.store(false, std::memory_order_release);
            return;
        }
        heapTrimRequested = true;
        if (!heapTrimWorker.joinable()) {
            heapTrimWorker = std::thread([this] { heapTrimLoop(); });
        }
    }
    heapTrimCv.notify_one();
}

void Service::heapTrimLoop()
{
    while (true) {
        {
            std::unique_lock lock(heapTrimMutex);
            heapTrimCv.wait(lock, [this] { return heapTrimStopping || heapTrimRequested; });
            if (heapTrimStopping) {
                heapTrimRequested = false;
                heapTrimInFlight.store(false, std::memory_order_release);
                heapTrimDoneCv.notify_all();
                return;
            }
            heapTrimRequested = false;
        }
        // Clear the dirty flag before trimming so heavy work completing concurrently schedules a follow-up trim.
        heapTrimNeeded.store(false, std::memory_order_release);
        try {
            if (hooks.trimHeap) {
                hooks.trimHeap();
            } else {
                trimProcessHeap();
            }
        } catch (const std::exception& error) {
            std::cerr << "Background heap trim failed: " << error.what() << '\n';
        } catch (...) {
        }
        {
            const std::lock_guard lock(heapTrimMutex);
            heapTrimInFlight.store(false, std::memory_order_release);
        }
        heapTrimDoneCv.notify_all();
    }
}

void Service::waitForHeapTrimForTest() const
{
    std::unique_lock lock(heapTrimMutex);
    heapTrimDoneCv.wait(lock, [this] {
        return !heapTrimRequested && !heapTrimInFlight.load(std::memory_order_acquire);
    });
}

void Service::stopHeapTrimWorker() noexcept
{
    {
        const std::lock_guard lock(heapTrimMutex);
        heapTrimStopping = true;
        heapTrimRequested = false;
    }
    heapTrimCv.notify_all();
    if (heapTrimWorker.joinable()) {
        heapTrimWorker.join();
    }
    {
        const std::lock_guard lock(heapTrimMutex);
        heapTrimInFlight.store(false, std::memory_order_release);
    }
    heapTrimDoneCv.notify_all();
}

void Service::stopAllStopSlots() noexcept
{
    const bool dropPending = running.empty();
    for (auto& [runner, slot] : stopSlots) {
        static_cast<void>(runner);
        if (!slot) {
            continue;
        }
        {
            const std::lock_guard lock(slot->mutex);
            slot->stopping = true;
            if (dropPending) {
                slot->pendingUnits.clear();
            }
        }
        slot->cv.notify_all();
        if (slot->worker.joinable()) {
            slot->worker.join();
        }
    }
    stopSlots.clear();
}

void Service::startServerUpdateScanner()
{
    notifyServerUpdateScanner();
    if (updateScannerThread.joinable()) {
        return;
    }
    updateScannerThread = std::thread([this] { serverUpdateScannerLoop(); });
}

void Service::stopServerUpdateScanner() noexcept
{
    {
        const std::lock_guard lock(updateScannerMutex);
        updateScannerStopping = true;
    }
    updateScannerCv.notify_all();
    if (updateScannerThread.joinable()) {
        updateScannerThread.join();
    }
}

void Service::notifyServerUpdateScanner(const std::string& priorityAlias)
{
    if (!enableAutoDiscovery) {
        return;
    }
    std::vector<std::string> enabled;
    std::set<std::string> configured;
    for (const auto& [addr, srv] : configuredServers) {
        configured.insert(addr);
        const auto ctrlIt = runnerControls.find(addr);
        const bool isOnline = ctrlIt != runnerControls.end() && ctrlIt->second.state == RunnerState::Online;
        if (srv.enabled && (isOnline || addr == priorityAlias)) {
            enabled.push_back(addr);
        }
    }
    {
        const std::lock_guard lock(updateScannerMutex);
        updateScannerEnabledServers = std::move(enabled);
        updateScannerConfiguredServers = std::move(configured);
        updateScannerDirty = true;
        if (!priorityAlias.empty()) {
            updateScannerPriorityAliases.insert(priorityAlias);
        }
    }
    updateScannerCv.notify_one();
}

void Service::serverUpdateScannerLoop()
{
    constexpr auto periodicInterval = std::chrono::minutes(15);
    constexpr auto rescanPollInterval = std::chrono::seconds(3);
    const auto noticePath = serverUpdatesNoticePath;
    const auto noticeDir = noticePath.parent_path();
    std::map<std::string, ServerUpdateRecord> known = loadServerUpdatesNotice(noticePath);
    std::map<std::string, Clock::time_point> lastScannedAt;
    bool writtenAtLeastOnce = false;

    while (true) {
        std::vector<std::string> enabled;
        std::set<std::string> configured;
        std::set<std::string> priority;
        bool configDirty = false;
        {
            std::unique_lock lock(updateScannerMutex);
            if (updateScannerStopping) {
                return;
            }
            enabled = updateScannerEnabledServers;
            configured = updateScannerConfiguredServers;
            priority.swap(updateScannerPriorityAliases);
            configDirty = updateScannerDirty;
            updateScannerDirty = false;
        }

        // Check for immediate rescan trigger files written by SeedTerm after upgrading a server.
        const auto triggered = consumeServerUpdateRescanTriggers(noticeDir);
        priority.insert(triggered.begin(), triggered.end());

        bool changed = false;
        for (auto it = known.begin(); it != known.end();) {
            if (configured.count(it->first) == 0) {
                lastScannedAt.erase(it->first);
                it = known.erase(it);
                changed = true;
            } else {
                ++it;
            }
        }
        if (configDirty && !writtenAtLeastOnce && !known.empty()) {
            changed = true;
        }

        const auto now = Clock::now();
        for (const auto& alias : enabled) {
            {
                const std::lock_guard lock(updateScannerMutex);
                if (updateScannerStopping) {
                    return;
                }
            }
            const bool forced = priority.count(alias) != 0;
            const auto lastIt = lastScannedAt.find(alias);
            const bool due = forced || lastIt == lastScannedAt.end() || (now - lastIt->second) >= periodicInterval;
            if (!due) {
                continue;
            }
            // Only probe servers that currently have an active runner or are explicitly triggered;
            // still record lastScannedAt so unreachable hosts don't spin every 3 s.
            lastScannedAt[alias] = Clock::now();
            try {
                if (auto rec = probeRemoteServerUpdates(Host(alias))) {
                    const auto prev = known.find(alias);
                    if (prev == known.end() || prev->second.backend != rec->backend ||
                        prev->second.updates != rec->updates || prev->second.identity != rec->identity ||
                        prev->second.packageNames != rec->packageNames || prev->second.packages != rec->packages) {
                        known[alias] = std::move(*rec);
                        changed = true;
                    } else if (!writtenAtLeastOnce) {
                        changed = true;
                    }
                }
            } catch (const std::exception&) {
                // Keep last known answer for temporarily unreachable servers.
            }
        }

        if (changed || (configDirty && configured.empty() && std::filesystem::exists(noticePath))) {
            std::vector<ServerUpdateRecord> ordered;
            ordered.reserve(known.size());
            for (const auto& alias : configured) {
                if (const auto it = known.find(alias); it != known.end()) {
                    ordered.push_back(it->second);
                }
            }
            try {
                writeServerUpdatesNoticeAtomically(noticePath, ordered);
                writtenAtLeastOnce = true;
            } catch (const std::exception& error) {
                std::cerr << "Could not write server package update notice: " << error.what() << '\n';
            }
        }

        std::unique_lock lock(updateScannerMutex);
        updateScannerCv.wait_for(lock, rescanPollInterval, [this] {
            return updateScannerStopping || updateScannerDirty || !updateScannerPriorityAliases.empty();
        });
        if (updateScannerStopping) {
            return;
        }
    }
}

bool Service::hasWorkspacePrepFor(std::uint64_t requestId) const
{
    return std::any_of(workspacePrepThreads.begin(), workspacePrepThreads.end(),
                       [requestId](const auto& kv) { return kv.first.first == requestId; }) ||
        std::any_of(simulatedWorkspacePrepsForTest.begin(), simulatedWorkspacePrepsForTest.end(),
                    [requestId](const auto& key) { return key.first == requestId; });
}

std::vector<std::string> Service::preparingRunnersFor(std::uint64_t requestId) const
{
    std::vector<std::string> runners;
    for (const auto& [key, thread] : workspacePrepThreads) {
        static_cast<void>(thread);
        if (key.first == requestId) {
            runners.push_back(key.second);
        }
    }
    for (const auto& key : simulatedWorkspacePrepsForTest) {
        if (key.first == requestId &&
            std::find(runners.begin(), runners.end(), key.second) == runners.end()) {
            runners.push_back(key.second);
        }
    }
    return runners;
}

void Service::simulateWorkspacePrepPendingForTest(std::uint64_t requestId, std::string runner)
{
    simulatedWorkspacePrepsForTest.emplace(requestId, std::move(runner));
}

void Service::finishSimulatedWorkspacePrepForTest(std::uint64_t requestId, std::string runner)
{
    simulatedWorkspacePrepsForTest.erase({requestId, runner});
}

// Nothing else collects a server's compiler store, and without collection it fills the server's disk: each
// workspace's store is kept collected from the first one on (`CompilerStoreCollection`).
void Service::rememberCompilerStore(const Workspace& workspace)
{
    if (hooks.simulated || !workspace.compilerStoreSite) {
        return;
    }
    if (!compilerStores) {
        compilerStores = std::make_unique<CompilerStoreCollection>();
        compilerStores->startThread();
    }
    compilerStores->remember(*compilerStoreSiteOf(workspace, runnerConfigs));
}

std::optional<CompilerStoreSite> compilerStoreSiteOf(const Workspace& workspace,
                                                     const std::map<std::string, RunnerSettings>& runnerConfigs)
{
    if (!workspace.compilerStoreSite) {
        return std::nullopt;
    }
    auto site = *workspace.compilerStoreSite;
    if (const auto found = runnerConfigs.find(workspace.host.name()); found != runnerConfigs.end()) {
        site.workspaceFolders.insert(site.workspaceFolders.end(), found->second.disks.begin(),
                                     found->second.disks.end());
    }
    return site;
}

bool Service::processWorkspacePreps()
{
    std::deque<WorkspacePrepResult> ready;
    {
        const std::lock_guard lock(wakeup->mutex);
        ready.swap(workspacePreps);
    }
    for (auto& prep : ready) {
        const auto key = std::make_pair(prep.requestId, prep.runner);
        if (const auto threadIt = workspacePrepThreads.find(key); threadIt != workspacePrepThreads.end()) {
            if (threadIt->second.joinable()) {
                threadIt->second.join();
            }
            workspacePrepThreads.erase(threadIt);
        }
        const auto activeIt = std::find_if(active.begin(), active.end(), [&](const ActiveRequest& e) {
            return e.request->id == prep.requestId;
        });
        const bool discard = activeIt == active.end() || activeIt->request->cancelRequested ||
            cancelling || draining || slices.count(prep.runner) == 0 || !isRunnerAcceptingWork(prep.runner) ||
            activeIt->request->excludedRunners.count(prep.runner) != 0;
        if (discard) {
            if (prep.workspace) {
                auto ws = std::move(prep.workspace);
                if (prep.runner != "local" && slices.count(prep.runner) == 0) {
                    ws->skipRemoteCleanup = true;
                }
                cleanupTasks.enqueue([ws = std::move(ws)]() mutable { ws.reset(); });
            }
            continue;
        }
        auto& entry = *activeIt;
        auto& request = *entry.request;
        if (prep.workspace) {
            if (prep.pushMs + prep.prepareMs >= 500.0) {
                std::cout << "[SDScheduler] workspace prep req=" << prep.requestId << " runner=" << prep.runner
                          << " push_ms=" << static_cast<long long>(std::llround(prep.pushMs))
                          << " prepare_ms=" << static_cast<long long>(std::llround(prep.prepareMs)) << '\n'
                          << std::flush;
            }
            rememberCompilerStore(*prep.workspace);
            if (request.workspaces.count(prep.runner) == 0) {
                request.workspaces.emplace(prep.runner, prep.workspace);
                entry.disks[prep.runner] = prep.disk;
                report(request, "Execution logs in " + (prep.runner == "local" ? std::string() : prep.runner + ":") +
                                    prep.workspace->logs().string());
            } else {
                auto ws = std::move(prep.workspace);
                cleanupTasks.enqueue([ws = std::move(ws)]() mutable { ws.reset(); });
            }
        } else {
            handleWorkspacePrepFailure(request, prep.runner, prep.helping, prep.error, usableRunners());
        }
    }
    return !ready.empty();
}

void Service::handleWorkspacePrepFailure(Request& request, const std::string& runner, bool helping,
                                         const std::string& error, const std::set<std::string>& usable)
{
    const bool hasFallback = !request.home && std::any_of(
        usable.begin(), usable.end(), [&](const std::string& alt) {
            return alt != runner && request.excludedRunners.count(alt) == 0 &&
                std::any_of(request.queue.begin(), request.queue.end(), [&](const QueueItem& item) {
                    return canRunnerExecuteItem(request, alt, item);
                });
        });
    if (runner == "local" && !helping && !hasFallback) {
        request.error = error;
        report(request, "Could not prepare the request: " + request.error, true);
        dropQueuedJobs(request, [](const QueueItem&) { return true; },
                       "could not prepare local workspace: " + request.error, true);
        ++request.failed;
    } else {
        report(request, "Does not use " + runner + ": " + error, true);
        leaveRunner(request, runner, /*exclude=*/true, /*permanent=*/true);
    }
}

bool Service::exportsAtEnd(const Request& request, RequestState state) const
{
    if (request.exportDir.empty() || (request.exportPaths.empty() && request.exportResults.empty())) {
        return false;
    }
    if (state == RequestState::Passed) {
        return true;
    }
    // A failure or cancellation is what evidence is read for, and a result (a recording) is brought back however its
    // commands ended: a failed one shows where it stopped.
    return (request.exportEvidenceOnly || !request.exportResults.empty()) && !cancelling &&
        (state == RequestState::Failed || state == RequestState::Cancelled);
}

Service::ExportPlan Service::exportPlanFor(const Request& request, RequestState endState)
{
    ExportPlan plan;
    plan.paths = request.exportPaths;
    plan.excludes = request.exportExcludes;
    plan.results = request.exportResults;
    plan.worktree = request.worktree;
    plan.exportDir = request.exportDir;
    plan.exportFolder = request.exportFolder;
    plan.evidence = request.exportEvidenceOnly;
    plan.endState = endState;
    return plan;
}

Service::ExportOutcome Service::exportRequestPaths(const ExportCandidates& candidates, const ExportPlan& plan,
                                                   const FreeBytesAt& freeBytesAt)
{
    ExportOutcome out;
    out.endState = plan.endState;
    out.evidence = plan.evidence;
    const bool passed = plan.endState == RequestState::Passed;
    const auto noteError = [&](const std::string& error) {
        out.error += (out.error.empty() ? "" : "; ") + error;
    };
    if (candidates.empty()) {
        // What a request that never ran anywhere would have brought back is simply absent.
        if (passed) {
            out.error = noExportWorkspaceError;
        }
        return out;
    }
    std::string exportDir = plan.exportDir;
    if (!plan.worktree.empty()) {
        try {
            exportDir = resolveExportDirWithinWorktree(plan.exportDir, plan.worktree);
        } catch (const std::exception& error) {
            out.error = error.what();
            return out;
        }
    }
    const auto* caller = plan.exportFolder && plan.exportFolder->restricted ? &*plan.exportFolder : nullptr;
    if (!plan.evidence && passed) {
        for (const auto& rel : plan.paths) {
            std::string lastErr;
            bool ok = false;
            for (std::size_t idx = 0; idx < candidates.size(); ++idx) {
                const auto& [runner, ws] = candidates[idx];
                try {
                    auto done = exportWorkspacePaths(Host(runner), ws->data(), {rel}, exportDir, caller);
                    // If exporting a top-level directory (`target` or `.artifacts`) yielded an empty folder
                    // and another runner workspace exists, try the next runner before settling for empty.
                    std::error_code emptyEc;
                    const auto destPath = std::filesystem::path(exportDir) / rel;
                    if (idx + 1 < candidates.size() && (rel == "target" || rel == ".artifacts") &&
                        std::filesystem::is_directory(destPath, emptyEc) &&
                        std::filesystem::is_empty(destPath, emptyEc)) {
                        continue;
                    }
                    out.exportedPaths.insert(out.exportedPaths.end(), done.begin(), done.end());
                    ok = true;
                    break;
                } catch (const std::exception& error) {
                    lastErr = error.what();
                }
            }
            if (!ok) {
                noteError("Could not export '" + rel + "': " + lastErr);
                break;
            }
        }
    }
    if (plan.evidence) {
        // Evidence: each path from the first workspace that holds files there, the smallest files first within the
        // bound, added to what the destination already holds. The results come whole below, never as evidence.
        auto excludes = plan.excludes;
        excludes.insert(excludes.end(), plan.results.begin(), plan.results.end());
        std::vector<EvidenceFile> listed;
        std::map<std::string, std::size_t> sourceOf;
        std::map<std::string, std::string> exportPathOf;
        std::map<std::size_t, std::set<std::string>> pathsFrom;
        for (const auto& rel : plan.paths) {
            std::string lastErr;
            for (std::size_t idx = 0; idx < candidates.size(); ++idx) {
                const auto& [runner, ws] = candidates[idx];
                try {
                    auto files = listEvidenceFiles(Host(runner), ws->data(), rel);
                    if (files.empty()) {
                        continue;
                    }
                    for (auto& file : files) {
                        if (sourceOf.emplace(file.path, idx).second) {
                            exportPathOf.emplace(file.path, rel);
                            listed.push_back(std::move(file));
                        }
                    }
                    pathsFrom[idx].insert(rel);
                    lastErr.clear();
                    break;
                } catch (const std::exception& error) {
                    lastErr = error.what();
                }
            }
            if (!lastErr.empty() && out.error.empty()) {
                out.error = "Could not export '" + rel + "': " + lastErr;
            }
        }
        auto selection = selectEvidenceFiles(std::move(listed), excludes, evidenceExportMaxBytes);
        // One copy per runner and export path: each is staged and merged in that export path's own folder.
        std::map<std::size_t, std::map<std::string, std::vector<EvidenceFile>>> bySource;
        for (auto& file : selection.selected) {
            const auto& rel = exportPathOf.at(file.path);
            bySource[sourceOf.at(file.path)][rel].push_back(std::move(file));
        }
        for (const auto& [idx, byPath] : bySource) {
            const auto& [runner, ws] = candidates[idx];
            std::vector<EvidenceFile> files;
            for (const auto& [rel, group] : byPath) {
                try {
                    copyEvidenceFiles(Host(runner), ws->data(), group, exportDir, rel, caller);
                } catch (const std::exception& error) {
                    if (out.error.empty()) {
                        out.error = std::string("Could not export evidence: ") + error.what();
                    }
                    continue;
                }
                files.insert(files.end(), group.begin(), group.end());
            }
            if (files.empty()) {
                continue;
            }
            out.evidenceFiles += files.size();
            for (const auto& file : files) {
                out.evidenceBytes += file.size;
            }
            if (out.evidenceRunner.empty()) {
                out.evidenceRunner = runner;
            }
            const auto& from = pathsFrom[idx];
            for (const auto& rel : plan.paths) {
                const bool holdsFile = std::any_of(files.begin(), files.end(), [&](const EvidenceFile& file) {
                    return file.path == rel || file.path.rfind(rel + "/", 0) == 0;
                });
                if (from.count(rel) != 0 && holdsFile &&
                    std::find(out.exportedPaths.begin(), out.exportedPaths.end(), rel) == out.exportedPaths.end()) {
                    out.exportedPaths.push_back(rel);
                }
            }
        }
        out.omitted = std::move(selection.omitted);
        out.omittedBytes = selection.omittedBytes;
        if (out.evidenceRunner.empty() && !out.omitted.empty()) {
            out.evidenceRunner = candidates[sourceOf.at(out.omitted.front().path)].first;
        }
    }
    // Results: each whole, from the first workspace holding files there, once the destination has room for it. A
    // request that ended before writing one has nothing to bring back; a pass that wrote none is an error.
    for (const auto& rel : plan.results) {
        std::string lastErr;
        bool found = false;
        for (std::size_t idx = 0; idx < candidates.size() && !found; ++idx) {
            const auto& [runner, ws] = candidates[idx];
            try {
                const auto files = listEvidenceFiles(Host(runner), ws->data(), rel);
                if (files.empty()) {
                    continue;
                }
                found = true;
                lastErr.clear();
                std::uint64_t bytes = 0;
                for (const auto& file : files) {
                    bytes += file.size;
                }
                const auto destination = std::filesystem::path(exportDir) / rel;
                const auto available = freeBytesAt ? freeBytesAt(destination) : availableBytesAt(destination);
                if (available && *available < bytes) {
                    noteError("'" + rel + "' needs " + formatBytes(static_cast<double>(bytes)) + "; only " +
                              formatBytes(static_cast<double>(*available)) + " is free on " + exportDir +
                              ", so it was not brought back from the workspace on " + runner +
                              ", which is now removed");
                    break;
                }
                exportWorkspacePaths(Host(runner), ws->data(), {rel}, exportDir, caller);
                out.exportedPaths.push_back(rel);
                out.results.push_back(rel);
                out.resultBytes += bytes;
            } catch (const std::exception& error) {
                lastErr = error.what();
                found = false;
            }
        }
        if (!lastErr.empty()) {
            noteError("Could not export '" + rel + "': " + lastErr);
        } else if (!found && passed) {
            noteError("Could not export '" + rel + "': the request's commands wrote nothing there");
        }
    }
    return out;
}

RequestState Service::settleExport(Request& request, ExportOutcome&& outcome)
{
    request.exportedPaths = std::move(outcome.exportedPaths);
    const auto ordinary = request.exportedPaths.size() - outcome.results.size();
    if (outcome.evidence) {
        if (outcome.evidenceFiles != 0) {
            report(request, "Exported " + std::to_string(ordinary) + " artifact path(s) to " + request.exportDir +
                                ": " + std::to_string(outcome.evidenceFiles) + " file(s), " +
                                formatBytes(outcome.evidenceBytes) + ", from " + outcome.evidenceRunner);
        }
        if (!outcome.omitted.empty()) {
            std::string names;
            constexpr std::size_t namedAtMost = 8;
            for (std::size_t i = 0; i < outcome.omitted.size() && i < namedAtMost; ++i) {
                names += (i == 0 ? "" : ", ") + outcome.omitted[i].path + " (" +
                    formatBytes(outcome.omitted[i].size) + ")";
            }
            if (outcome.omitted.size() > namedAtMost) {
                names += " and " + std::to_string(outcome.omitted.size() - namedAtMost) + " more";
            }
            report(request, "Did not bring back " + std::to_string(outcome.omitted.size()) + " evidence file(s), " +
                                formatBytes(outcome.omittedBytes) + ", beyond the " +
                                formatBytes(evidenceExportMaxBytes) + " an evidence export brings back; they are " +
                                "removed with the workspace on " + outcome.evidenceRunner + ": " + names,
                   true);
        }
    } else if (ordinary != 0 && outcome.error.empty()) {
        report(request, "Exported " + std::to_string(ordinary) + " artifact path(s) to " + request.exportDir);
    }
    if (!outcome.results.empty()) {
        std::string names;
        for (const auto& result : outcome.results) {
            names += (names.empty() ? "" : ", ") + result;
        }
        report(request, "Brought back " + names + " whole to " + request.exportDir + ": " +
                            formatBytes(static_cast<double>(outcome.resultBytes)));
    }
    if (outcome.endState != RequestState::Passed) {
        // The request already failed or was cancelled; what it could not bring back changes nothing about that.
        if (!outcome.error.empty()) {
            report(request, outcome.error, true);
        }
        return request.cancelRequested ? RequestState::Cancelled : outcome.endState;
    }
    if (request.cancelRequested || cancelling) {
        return RequestState::Cancelled;
    }
    if (!outcome.error.empty()) {
        request.error = std::move(outcome.error);
        report(request, request.error, true);
        return RequestState::Failed;
    }
    return RequestState::Passed;
}

void Service::launchExportAsync(const std::shared_ptr<Request>& request, RequestState endState)
{
    // Build outputs and results come only from this machine's workspace; evidence-only exports may come from a
    // server.
    ExportCandidates candidates;
    for (const auto& runner : exportSourceRunners(*request)) {
        candidates.emplace_back(runner, request->workspaces.at(runner));
    }
    const auto requestId = request->id;
    auto plan = exportPlanFor(*request, endState);
    auto freeBytesAt = hooks.freeBytesAt;
    auto wk = wakeup;
    exportThreads[requestId] = std::thread([this, requestId, candidates = std::move(candidates), plan = std::move(plan),
                                            freeBytesAt = std::move(freeBytesAt), wk = std::move(wk)]() mutable {
        ExportOutcome out;
        try {
            out = exportRequestPaths(candidates, plan, freeBytesAt);
        } catch (const std::exception& error) {
            out.endState = plan.endState;
            out.evidence = plan.evidence;
            out.error = std::string("Could not export: ") + error.what();
        }
        out.requestId = requestId;
        // Drop workspace references while the request still holds its own so cleanup stays on cleanupWorker.
        candidates.clear();
        {
            const std::lock_guard lock(wk->mutex);
            exportOutcomes.push_back(std::move(out));
        }
        wk->changed.notify_one();
    });
}

bool Service::processExportOutcomes()
{
    std::deque<ExportOutcome> ready;
    {
        const std::lock_guard lock(wakeup->mutex);
        ready.swap(exportOutcomes);
    }
    for (auto& outcome : ready) {
        if (const auto threadIt = exportThreads.find(outcome.requestId); threadIt != exportThreads.end()) {
            if (threadIt->second.joinable()) {
                threadIt->second.join();
            }
            exportThreads.erase(threadIt);
        }
        const auto activeIt = std::find_if(active.begin(), active.end(), [&](const ActiveRequest& e) {
            return e.request->id == outcome.requestId;
        });
        if (activeIt == active.end()) {
            continue;
        }
        auto req = activeIt->request;
        req->exporting = false;
        endRequest(req, settleExport(*req, std::move(outcome)));
        active.erase(activeIt);
    }
    return !ready.empty();
}

std::optional<nlohmann::json> Service::lookupEndedRecord(std::uint64_t id) const
{
    persistenceTasks.waitForFlush();
    return loadEndedRequestRecord(config.stateDir, id);
}

nlohmann::json Service::executePhase2(const std::shared_ptr<Command>& command, nlohmann::json reply) const
{
    if (!command) {
        return reply;
    }
    if (command->needEndedDiskLookup) {
        noteHeapTrimNeeded();
        const auto name = command->message.at("command").get<std::string>();
        if (name == "status" && hasJsonValue(command->message, "attempt_id")) {
            persistenceTasks.waitForFlush();
            const auto attemptId = command->message.at("attempt_id").get<std::string>();
            if (const auto record = loadEndedRequestRecordByAttemptId(config.stateDir, attemptId)) {
                return *record;
            }
            return errorReply("There is no request with attempt_id " + attemptId);
        }
        const auto id = command->message.at("id").get<std::uint64_t>();
        const auto record = lookupEndedRecord(id);
        if (name == "wait") {
            if (record) {
                return verdictFromStatusRecord(*record);
            }
            auto err = errorReply("There is no request " + std::to_string(id));
            err["unknown"] = true;
            return err;
        }
        if (name == "status") {
            if (record) {
                return *record;
            }
            return errorReply("There is no request " + std::to_string(id));
        }
        if (name == "cancel") {
            if (record) {
                return errorReply("Request " + std::to_string(id) + " already ended: " +
                                  record->value("state", std::string("unknown")));
            }
            return errorReply("There is no request " + std::to_string(id));
        }
        if (name == "fetch-artifacts") {
            if (!record) {
                return errorReply("There is no request " + std::to_string(id));
            }
            const auto jobId = command->message.at("job").get<std::string>();
            bool matched = false;
            std::string runner;
            std::string vmArtifacts;
            for (const auto& entry : record->value("jobs", nlohmann::json::array())) {
                if (entry.value("id", std::string{}) == jobId) {
                    matched = true;
                    runner = entry.value("runner", std::string("local"));
                    vmArtifacts = entry.value("vm_artifacts", std::string{});
                    break;
                }
            }
            if (!matched) {
                return errorReply("Request " + std::to_string(id) + " has no job " + jobId);
            }
            if (vmArtifacts.empty()) {
                return errorReply("Job " + jobId + " of request " + std::to_string(id) +
                                  " has no preserved VM artifacts");
            }
            auto dest = resolveFetchDestination(config.stateDir, command->message, id, jobId);
            return fetchArtifactsReply({id, jobId, runner, vmArtifacts, std::move(dest),
                                        fetchMaxBytes(command->message), command->callerFolder});
        }
        if (name == "read-log") {
            if (!record) {
                return errorReply("There is no request " + std::to_string(id));
            }
            const auto jobId = command->message.at("job").get<std::string>();
            const auto maxBytes = parseReadLogMaxBytes(command->message);
            bool matched = false;
            ReadLogPlan plan{id, jobId, "local", {}, false, {}, {}, maxBytes, readLogOffset(command->message)};
            for (const auto& entry : record->value("jobs", nlohmann::json::array())) {
                if (entry.value("id", std::string{}) == jobId) {
                    matched = true;
                    const auto localLog = entry.value("local_log", std::string{});
                    const auto runner = entry.value("runner", std::string("local"));
                    const auto log = entry.value("log", std::string{});
                    plan.runner = runner.empty() ? std::string("local") : runner;
                    if (!localLog.empty()) {
                        plan.readablePath = localLog;
                        plan.localLogTruncated = entry.value("local_log_truncated", false);
                    } else if (plan.runner == "local" && !log.empty()) {
                        plan.readablePath = log;
                    }
                    if (plan.runner != "local" && !log.empty()) {
                        plan.remoteLog = log;
                    }
                    plan.fallbackTail = entry.value("log_tail", std::string{});
                    break;
                }
            }
            if (!matched) {
                return errorReply("Request " + std::to_string(id) + " has no job " + jobId);
            }
            return readJobLogOffLoop(plan);
        }
    }
    if (command->fetchPlan) {
        return fetchArtifactsReply(*command->fetchPlan);
    }
    if (command->readLogPlan) {
        noteHeapTrimNeeded();
        return readJobLogOffLoop(*command->readLogPlan);
    }
    if (!command->statusAugments.empty() && reply.is_object() && reply.contains("jobs") &&
        reply["jobs"].is_array()) {
        auto& jobs = reply["jobs"];
        for (const auto& aug : command->statusAugments) {
            if (aug.jobIndex >= jobs.size()) {
                continue;
            }
            auto& entry = jobs[aug.jobIndex];
            if (!aug.logPath.empty()) {
                struct stat st{};
                if (stat(aug.logPath.c_str(), &st) == 0 && S_ISREG(st.st_mode)) {
                    entry["log_bytes"] = static_cast<std::int64_t>(st.st_size);
                    entry["log_mtime"] = static_cast<std::int64_t>(st.st_mtime);
                }
            }
            if (aug.live && !aug.eventsPath.empty()) {
                auto snap = updateLiveEventsTelemetry(*aug.live, aug.eventsPath);
                if (!snap.kinds.empty()) {
                    entry["progress_kinds"] = std::move(snap.kinds);
                }
                if (!snap.unfinished.empty()) {
                    entry["progress_unfinished"] = std::move(snap.unfinished);
                }
                if (snap.failedChecks > 0) {
                    entry["failed_checks"] = snap.failedChecks;
                }
            }
        }
        std::size_t totalFailedChecks = 0;
        for (const auto& entry : jobs) {
            totalFailedChecks += entry.value("failed_checks", std::size_t{0});
        }
        reply["failed_checks"] = totalFailedChecks;
    }
    return reply;
}

void Service::evictEndedRequests()
{
    if (config.maxRetainedRequests == 0) {
        return;
    }
    bool evicted = false;
    while (endedOrder.size() > config.maxRetainedRequests) {
        const auto candidate = endedOrder.front();
        const bool pendingSubmit = std::any_of(submitted.begin(), submitted.end(), [&](const auto& cmd) {
            return cmd->request && cmd->request->id == candidate;
        });
        if (pendingSubmit || waiters.count(candidate) != 0) {
            break;
        }
        endedOrder.pop_front();
        if (const auto found = requests.find(candidate); found != requests.end() && ended(*found->second)) {
            requests.erase(found);
            evicted = true;
        }
    }
    if (evicted) {
        noteHeapTrimNeeded();
    }
}

void Service::report(const Request& request, const std::string& text, bool problem)
{
    reportEvent(request, text, nlohmann::json::object(), problem);
}

void Service::reportEvent(const Request& request, const std::string& text, nlohmann::json event, bool problem)
{
    (problem ? std::cerr : std::cout) << '[' << request.id << "] " << text << '\n';
    if (const auto found = followers.find(request.id); found != followers.end()) {
        auto& list = found->second;
        list.erase(std::remove_if(list.begin(), list.end(),
                                  [](const std::shared_ptr<Follower>& f) { return !f || f->isClosed(); }),
                   list.end());
        event["line"] = text;
        for (const auto& follower : list) {
            follower->push(event);
        }
    }
}

std::size_t Service::dropQueuedJobs(Request& request, const std::function<bool(const QueueItem&)>& matches,
                                    const std::string& reason, bool markBlocked)
{
    std::size_t dropped = 0;
    request.queue.erase(std::remove_if(request.queue.begin(), request.queue.end(), [&](const QueueItem& item) {
        if (!matches(item)) {
            return false;
        }
        if (!item.onlyOn) {
            const auto& occId = item.effectiveId();
            if (const auto jobIt = request.jobs.find(occId); jobIt != request.jobs.end()) {
                if (markBlocked) {
                    jobIt->second.state = JobState::Blocked;
                    ++request.blocked;
                    request.unsuccessful.emplace(item.jobKey, occId);
                } else {
                    jobIt->second.state = JobState::Proven;
                    // Mark settled under "" so downstream after_occurrences (DependencyRequirement::Success)
                    // unblock without falsely claiming LocalBuildOutput on any runner.
                    request.completed[""].insert(item.jobKey);
                }
            }
            reportEvent(request, "Blocked " + occId + ": " + reason,
                        {{"event", "job_blocked"},
                         {"job", occId},
                         {"base_job", item.testCaseId},
                         {"reason", reason},
                         {"settled", !markBlocked}},
                        markBlocked);
            ++dropped;
        }
        return true;
    }), request.queue.end());
    return dropped;
}

nlohmann::json Service::stopJobs(const nlohmann::json& message)
{
    const auto id = message.at("id").get<std::uint64_t>();
    const auto found = requests.find(id);
    if (found == requests.end() || ended(*found->second)) {
        return {{"done", true}, {"id", id}, {"already_ended", true}, {"stopped_queued", 0}};
    }
    auto& request = *found->second;
    bool stopAdmission = false;
    readOptionalJson(message, "stop_admission", stopAdmission);
    bool killRunning = true;
    readOptionalJson(message, "kill_running", killRunning);
    std::unordered_set<std::string> targets;
    if (hasJsonValue(message, "jobs")) {
        for (const auto& jobId : message.at("jobs").get<std::vector<std::string>>()) {
            targets.insert(jobId);
        }
    }
    std::size_t dropped = 0;
    if (stopAdmission) {
        request.stopAdmission = true;
        dropped += dropQueuedJobs(request, [](const QueueItem&) { return true; },
                                  "stopped by client request", true);
    } else if (!targets.empty()) {
        dropped += dropQueuedJobs(
            request,
            [&](const QueueItem& item) {
                return targets.count(item.effectiveId()) != 0 || targets.count(item.testCaseId) != 0;
            },
            "stopped as already settled",
            false);
    }
    if (killRunning && !targets.empty()) {
        const auto matchRunning = [&](const RunningJob& job) {
            return job.request->id == id &&
                (targets.count(job.decision.effectiveId()) != 0 || targets.count(job.decision.run.jobId) != 0);
        };
        const auto now = currentNow();
        for (auto& [rid, job] : running) {
            static_cast<void>(rid);
            if (matchRunning(job)) {
                job.stopping = true;
                if (!stopAdmission && !job.decision.extra) {
                    job.settledStop = true;
                }
                job.lastStopAt = now;
            }
        }
        stopRuns(matchRunning);
    }
    return {{"done", true}, {"id", id}, {"stopped_queued", dropped}};
}

Proofs Service::proofSnapshot() const
{
    const std::lock_guard lock(proofsMutex);
    return scheduler.getProofs();
}

bool Service::holdsProof(const std::string& key) const
{
    const auto parsed = parseJobKey(key);
    const std::lock_guard lock(proofsMutex);
    return parsed && scheduler.getProofs().count(*parsed) != 0;
}

void Service::recordProofLine(const std::string& key)
{
    const auto parsed = parseJobKey(key);
    if (!parsed) {
        throw std::invalid_argument("Invalid proof key: " + key);
    }
    const std::lock_guard lock(proofsMutex);
    scheduler.recordProof(config.proofPath.string(), *parsed);
}

std::optional<std::size_t> Service::recordFlakePass(const std::string& key, std::uint64_t startSequence)
{
    const std::lock_guard lock(flakeFailuresMutex);
    if (const auto failed = flakeFailedAfterStarts.find(key);
        failed != flakeFailedAfterStarts.end() && startSequence <= failed->second) {
        return std::nullopt;
    }
    return flakeProofs.append(key, 1, static_cast<std::size_t>(ProofStore::flakeRequiredRuns)).held;
}

void Service::recordFlakeFailure(const std::string& key)
{
    const std::lock_guard lock(flakeFailuresMutex);
    flakeFailedAfterStarts[key] = runStarts;
    flakeProofs.removeAll(key);
}

bool Service::post(const std::shared_ptr<Command>& command)
{
    {
        const std::lock_guard lock(wakeup->mutex);
        if (closed) {
            return false;
        }
        inbox.push_back(command);
    }
    wakeup->changed.notify_one();
    return true;
}

nlohmann::json Service::verdict(const Request& request)
{
    nlohmann::json reply{{"done", true}, {"id", request.id}, {"state", toString(request.state)}};
    if (request.replacedBy) {
        reply["replacedBy"] = request.replacedBy;
    }
    if (!request.error.empty()) {
        reply["reason"] = request.error;
    }
    return reply;
}

bool Service::validQueueName(const std::string& name)
{
    return validLowerIdentifier(name);
}

std::map<std::string, AvailableResources> Service::samples() const
{
    std::map<std::string, AvailableResources> result;
    for (const auto& address : scheduler.runnerAddresses()) {
        if (auto sample = scheduler.resources(address)) {
            result.emplace(address, std::move(*sample));
        }
    }
    return result;
}

double Service::measuredRunCores(const std::string& runId, const RunningJob& job,
                                 const std::map<std::string, AvailableResources>& sampled)
{
    std::optional<double> measured;
    if (const auto sample = sampled.find(job.decision.runnerId); sample != sampled.end()) {
        if (const auto run = sample->second.countedUsage.find(runId); run != sample->second.countedUsage.end()) {
            measured = run->second.cpu;
        }
    }
    return std::max(job.decision.run.estimate.cpu_floor, measured.value_or(job.decision.run.estimate.cpu_avg));
}

// Advances fair-share virtual core-seconds accounting across contending queues.
// Idle queues are removed immediately so past idle periods cannot be hoarded; when at most one
// queue is active, the virtual clock resets to 0.
void Service::accountQueueUsage(const std::map<std::string, AvailableResources>& sampled)
{
    const auto now = currentNow();
    double dt = 0.0;
    if (lastQueueAccountAt) {
        dt = std::max(0.0, std::chrono::duration<double>(now - *lastQueueAccountAt).count());
    }
    lastQueueAccountAt = now;

    const auto advanceFairClock = [&](std::map<std::string, double>& vruntime, double& vclock,
                                      const std::set<std::string>& present,
                                      const std::map<std::string, double>& cpuByQueue, double totalCpu,
                                      double maxDeviation) {
        for (auto it = vruntime.begin(); it != vruntime.end();) {
            if (present.count(it->first) == 0) {
                it = vruntime.erase(it);
            } else {
                ++it;
            }
        }
        if (present.size() <= 1) {
            vruntime.clear();
            vclock = 0.0;
            return;
        }
        for (const auto& queueName : present) {
            vruntime.try_emplace(queueName, vclock);
        }
        if (dt > 0.0 && totalCpu > 0.0) {
            vclock += (totalCpu / static_cast<double>(present.size())) * dt;
            for (const auto& [queueName, c] : cpuByQueue) {
                vruntime[queueName] += c * dt;
            }
        }
        double minVal = vclock;
        for (auto& [queueName, vr] : vruntime) {
            static_cast<void>(queueName);
            vr = std::clamp(vr, vclock - maxDeviation, vclock + maxDeviation);
            minVal = std::min(minVal, vr);
        }
        if (minVal != 0.0) {
            vclock -= minVal;
            for (auto& [queueName, vr] : vruntime) {
                static_cast<void>(queueName);
                vr -= minVal;
            }
        }
    };

    std::set<std::string> presentQueues;
    for (const auto& entry : active) {
        presentQueues.insert(entry.request->queueName);
    }
    for (const auto& req : waiting) {
        presentQueues.insert(req->queueName);
    }
    for (const auto& [rid, rjob] : running) {
        static_cast<void>(rid);
        presentQueues.insert(rjob.request->queueName);
    }
    std::map<std::string, double> clusterCpuByQueue;
    double clusterTotalCpu = 0.0;
    if (presentQueues.size() > 1 && dt > 0.0) {
        for (const auto& queueName : presentQueues) {
            const double c = queueCpu(queueName, sampled);
            clusterCpuByQueue[queueName] = c;
            clusterTotalCpu += c;
        }
    }
    double clusterCores = 0.0;
    for (const auto& [addr, slice] : slices) {
        static_cast<void>(addr);
        if (slice) {
            clusterCores += std::max(0.0, slice->cores());
        }
    }
    advanceFairClock(queueVRuntime, fairVClock, presentQueues, clusterCpuByQueue, clusterTotalCpu,
                     std::max(3600.0, 120.0 * clusterCores));

    // Per-runner queue accounting: starvation-freedom fallback for runner-bound requests whose
    // queue is concurrently busy on another runner.
    std::set<std::string> knownRunners;
    for (const auto& addr : scheduler.runnerAddresses()) {
        knownRunners.insert(addr);
    }
    for (const auto& [rid, rjob] : running) {
        static_cast<void>(rid);
        knownRunners.insert(rjob.decision.runnerId);
    }
    for (auto it = runnerQueueVRuntime.begin(); it != runnerQueueVRuntime.end();) {
        if (knownRunners.count(it->first) == 0) {
            runnerFairVClock.erase(it->first);
            it = runnerQueueVRuntime.erase(it);
        } else {
            ++it;
        }
    }
    for (const auto& runner : knownRunners) {
        std::set<std::string> runnerQueues;
        std::map<std::string, double> runnerCpuByQueue;
        double runnerTotalCpu = 0.0;
        for (const auto& [rid, rjob] : running) {
            if (rjob.decision.runnerId != runner) {
                continue;
            }
            runnerQueues.insert(rjob.request->queueName);
            const double cores = measuredRunCores(rid, rjob, sampled);
            runnerCpuByQueue[rjob.request->queueName] += cores;
            runnerTotalCpu += cores;
        }
        for (const auto& entry : active) {
            const auto& req = *entry.request;
            if (req.queue.empty() || req.excludedRunners.count(runner) != 0) {
                continue;
            }
            if ((req.home && *req.home == runner) ||
                std::any_of(req.queue.begin(), req.queue.end(), [&](const QueueItem& item) {
                    if (item.onlyOn && *item.onlyOn != runner) {
                        return false;
                    }
                    return canRunnerExecuteItem(req, runner, item);
                })) {
                runnerQueues.insert(req.queueName);
            }
        }
        advanceFairClock(runnerQueueVRuntime[runner], runnerFairVClock[runner], runnerQueues, runnerCpuByQueue,
                         runnerTotalCpu, 3600.0);
    }
}

// The CPU a queue's running jobs use now on all machines together, in cores: what the last resource sample of
// each run's machine measured for it, or its estimate until it was measured, as the planner counts it too.
double Service::queueCpu(const std::string& queueName, const std::map<std::string, AvailableResources>& sampled) const
{
    double cores = 0;
    for (const auto& [id, job] : running) {
        if (job.request->queueName != queueName) {
            continue;
        }
        cores += measuredRunCores(id, job, sampled);
    }
    return cores;
}

double Service::queueFairScore(const std::string& queueName, double liveCpu) const
{
    const auto it = queueVRuntime.find(queueName);
    const double vr = (it != queueVRuntime.end()) ? it->second : fairVClock;
    return vr + liveCpu;
}

double Service::queueSpentDisplay(const std::string& queueName) const
{
    if (queueVRuntime.size() <= 1) {
        return 0.0;
    }
    double minVr = std::numeric_limits<double>::infinity();
    for (const auto& [name, vr] : queueVRuntime) {
        static_cast<void>(name);
        minVr = std::min(minVr, vr);
    }
    const auto it = queueVRuntime.find(queueName);
    if (it == queueVRuntime.end() || !std::isfinite(minVr)) {
        return 0.0;
    }
    return std::max(0.0, it->second - minVr);
}

// Whether left goes before right: higher lexicographic priority tuple first (0-padded),
// then earlier submission, then lower ID.
bool Service::ranksBefore(const Request& left, const Request& right)
{
    const int cmp = left.priority.compare(right.priority);
    if (cmp != 0) {
        return cmp > 0;
    }
    if (left.submittedAt != right.submittedAt) {
        return left.submittedAt < right.submittedAt;
    }
    return left.id < right.id;
}

void Service::sortByRank()
{
    const auto before = [](const auto& left, const auto& right) { return ranksBefore(*left, *right); };
    std::stable_sort(waiting.begin(), waiting.end(), before);
    std::stable_sort(active.begin(), active.end(),
                     [](const ActiveRequest& left, const ActiveRequest& right) {
                         return ranksBefore(*left.request, *right.request);
                     });
}

bool Service::ended(const Request& request)
{
    return request.state != RequestState::Waiting && request.state != RequestState::Active;
}

void Service::handle(const std::shared_ptr<Command>& command)
{
    if (command->attemptEvent) {
        handleAttemptEvent(command);
        return;
    }
    const auto name = command->message.at("command").get<std::string>();
    if (name == "submit" || name == "run") {
        const std::string jobDescription =
            (name == "submit") ? "scheduled test or build job" : "ad-hoc build or test job";
        if (const auto refusal = backgroundWorkRefusalReason(config.backgroundWorkStatusPath, jobDescription)) {
            command->answer(errorReply(*refusal));
            return;
        }
        if (command->refreshedLocalPackages) {
            if (auto localCaps = scheduler.capabilities("local"); localCaps && localCaps->probed) {
                localCaps->packageDbStamp = std::move(command->refreshedLocalPackages->first);
                localCaps->installedPackages = std::move(command->refreshedLocalPackages->second);
                scheduler.updateRunnerCapabilities("local", std::move(*localCaps));
            }
        }
        enqueue(command);
    } else if (name == "wait") {
        const auto id = command->message.at("id").get<std::uint64_t>();
        const auto found = requests.find(id);
        if (found == requests.end()) {
            command->needEndedDiskLookup = true;
            command->answer({{"done", true}});
        } else if (ended(*found->second)) {
            command->answer(verdict(*found->second));
        } else {
            waiters[id].push_back(command);
            if (command->follower) {
                const auto& request = *found->second;
                std::map<std::string, std::size_t> counts;
                for (const auto& [jobId, job] : request.jobs) {
                    ++counts[toString(job.state)];
                }
                std::string summary = "Request " + std::to_string(id) + " is " + toString(request.state) + ":";
                const char* separator = " ";
                for (const auto& [state, count] : counts) {
                    summary += separator + std::to_string(count) + ' ' + state;
                    separator = ", ";
                }
                command->follower->push({{"line", summary}});
                // Replay structured state events for jobs that already transitioned before this follower attached
                // so fast starts/completions between `submit` and `wait -f` are never missed.
                for (const auto& [jobId, job] : request.jobs) {
                    const auto selIt = request.selected.find(jobId);
                    const std::string baseJob = (selIt != request.selected.end()) ? selIt->second.testCaseId : jobId;
                    if (job.state == JobState::Running) {
                        command->follower->push({{"event", "job_started"},
                                                 {"job", jobId},
                                                 {"base_job", baseJob},
                                                 {"runner", job.runner},
                                                 {"extra", false},
                                                 {"replay", true},
                                                 {"line", "Running " + jobId + " on " + job.runner}});
                    } else if (job.state == JobState::Passed || job.state == JobState::Failed) {
                        nlohmann::json ev{{"event", "job_finished"},
                                          {"job", jobId},
                                          {"base_job", baseJob},
                                          {"state", toString(job.state)},
                                          {"exit", job.exitStatus},
                                          {"runner", job.runner},
                                          {"log", job.log.string()},
                                          {"local_log", job.localLog.string()},
                                          {"replay", true},
                                          {"line", std::string(job.state == JobState::Passed ? "Finished " : "Failed ") +
                                                       jobId + " (exit " + std::to_string(job.exitStatus) + ")"}};
                        if (!job.localLog.empty() && job.localLogTruncated) {
                            ev["local_log_truncated"] = true;
                        }
                        if (!job.error.empty()) {
                            ev["error"] = job.error;
                        }
                        if (!job.vmArtifacts.empty()) {
                            ev["vm_artifacts"] = job.vmArtifacts;
                        }
                        if (!job.failureLogTail.empty()) {
                            ev["log_tail"] = job.failureLogTail;
                        }
                        if (job.failedChecks > 0) {
                            ev["failed_checks"] = job.failedChecks;
                        }
                        attachJobTelemetry(ev, job);
                        command->follower->push(std::move(ev));
                    } else if (job.state == JobState::Blocked || job.state == JobState::Proven) {
                        const bool settled = (job.state == JobState::Proven);
                        command->follower->push({{"event", "job_blocked"},
                                                 {"job", jobId},
                                                 {"base_job", baseJob},
                                                 {"reason", settled ? "already settled" : "blocked"},
                                                 {"settled", settled},
                                                 {"replay", true},
                                                 {"line", std::string(settled ? "Settled " : "Blocked ") + jobId}});
                    }
                }
                followers[id].push_back(command->follower);
            }
        }
    } else if (name == "subscribe") {
        if (command->subscriber) {
            {
                const std::lock_guard lock(subscribersMutex);
                subscribers.push_back(command->subscriber);
                subscriberCount.store(subscribers.size(), std::memory_order_relaxed);
            }
            publishStatusToSubscribers(true);
        }
        command->answer({{"done", true}});
    } else if (name == "status") {
        if (hasJsonValue(command->message, "id")) {
            const auto id = command->message.at("id").get<std::uint64_t>();
            const auto found = requests.find(id);
            if (found != requests.end()) {
                command->answer(requestStatus(*found->second, &command->statusAugments));
            } else {
                command->needEndedDiskLookup = true;
                command->answer({{"done", true}});
            }
        } else if (hasJsonValue(command->message, "attempt_id")) {
            const auto attemptId = command->message.at("attempt_id").get<std::string>();
            std::shared_ptr<Request> matched;
            for (auto it = requests.rbegin(); it != requests.rend(); ++it) {
                if (it->second && it->second->attemptId == attemptId) {
                    matched = it->second;
                    break;
                }
            }
            if (matched) {
                command->answer(requestStatus(*matched, &command->statusAugments));
            } else {
                command->needEndedDiskLookup = true;
                command->answer({{"done", true}});
            }
        } else {
            command->answer(overallStatus());
        }
    } else if (name == "attempt-status") {
        command->answer(attemptStatus(command->message.at("attempt_id").get<std::string>()));
    } else if (name == "cancel") {
        bool wait = true;
        readOptionalJson(command->message, "wait", wait);
        cancel(command, command->message.at("id").get<std::uint64_t>(), wait);
    } else if (name == "why-waiting") {
        command->answer(whyWaiting(command->message.at("job").get<std::string>()));
    } else if (name == "fetch-artifacts") {
        command->answer(fetchArtifactsPlan(command));
    } else if (name == "prioritize") {
        command->answer(prioritize(command->message));
    } else if (name == "drain") {
        if (hasJsonValue(command->message, "runner")) {
            command->answer(drainRunner(command->message.at("runner").get<std::string>()));
        } else {
            if (!draining) {
                draining = true;
                std::cout << "Draining: no new requests or runs; stopping once " << running.size()
                          << " running jobs have ended\n";
            }
            command->answer({{"done", true}, {"running", running.size()}});
        }
    } else if (name == "resume") {
        command->answer(resumeRunner(command->message.at("runner").get<std::string>()));
    } else if (name == "stop-jobs") {
        command->answer(stopJobs(command->message));
    } else if (name == "read-log") {
        command->answer(readLogPlan(command));
    } else if (name == "recent-requests") {
        command->answer(recentRequests(command->message));
    } else if (name == "sign-off-flake" || name == "sign-off-flake-run") {
        if (!command->isAdmin) {
            command->answer(errorReply("Command '" + name + "' requires the host-only admin socket"));
        } else {
            command->answer(handleAdminFlakeSignOff(command->message, name == "sign-off-flake-run"));
        }
    } else if (name == "accept-repository") {
        if (!command->isAdmin) {
            command->answer(errorReply("Command '" + name + "' requires the host-only admin socket"));
        } else {
            command->answer(handleAdminAcceptRepository(command->message));
        }
    } else if (name == "reload") {
        command->answer(reloadConfig(std::move(command->preloadedConfig)));
    }
}

void Service::cancel(const std::shared_ptr<Command>& command, std::uint64_t id, bool wait)
{
    const auto found = requests.find(id);
    if (found == requests.end()) {
        command->needEndedDiskLookup = true;
        command->answer({{"done", true}});
        return;
    }
    const auto request = found->second;
    if (ended(*request)) {
        command->answer(errorReply("Request " + std::to_string(id) + " already ended: " +
                                            toString(request->state)));
        return;
    }
    if (const auto position = std::find(waiting.begin(), waiting.end(), request); position != waiting.end()) {
        waiting.erase(position);
        endRequest(request, RequestState::Cancelled);
        command->answer(verdict(*request));
        return;
    }
    // Active: it ends as cancelled once its stopped runs have reported back.
    if (!request->cancelRequested) {
        report(*request, "Cancelling");
        request->cancelRequested = true;
        request->queue.clear();
    }
    const auto now = currentNow();
    for (auto& [rid, job] : running) {
        static_cast<void>(rid);
        if (job.request->id == id) {
            job.stopping = true;
            job.lastStopAt = now;
            if (job.cancelFlag) {
                job.cancelFlag->store(true, std::memory_order_relaxed);
            }
        }
    }
    stopRuns([id](const RunningJob& job) { return job.request->id == id; });
    if (wait) {
        waiters[id].push_back(command);
    } else {
        command->answer({{"done", true}, {"id", id}, {"state", "cancelling"}, {"cancelling", true}});
    }
}

double Service::secondsSince(std::chrono::system_clock::time_point then)
{
    return std::chrono::duration<double>(std::chrono::system_clock::now() - then).count();
}

nlohmann::json Service::overallStatus() const
{
    using Json = nlohmann::json;
    constexpr std::size_t maxListedQueuedJobs = 1024;
    const auto now = currentNow();
    const auto nowUnixMs = std::chrono::duration_cast<std::chrono::milliseconds>(
                               std::chrono::system_clock::now().time_since_epoch())
                               .count();
    const auto sampled = samples();
    Json reply{{"done", true},
               {"protocol_version", 1},
               {"revision", statusRevision},
               {"history_revision", scheduler.historyRevision()},
               {"features", Json::array({"job_specs", "stop_jobs", "job_events", "read_log", "read_log_range",
                                         "job_stats", "history", "subscribe", "wait_reasons", "attempt_status",
                                         "proof_store_owner", "admin_socket", "job_telemetry", "server_plan",
                                         "binary_identity", "recent_requests", "local_exports", "priority_tuples",
                                         // Protocol capability: full selection/keying/proof plans
                                         // (explained reasons, run order, unkeyed/named keys,
                                         // pending-mode plans, flake plans, and each clean run's
                                         // key and env).
                                         "selection_authority_v1",
                                         // `plan` keys named jobs of a tree in place of HEAD (`head_tree`,
                                         // `asset_trees`), such as a trial merge's.
                                         "selection_authority_v2",
                                         // An `export_evidence_only` export happens however the request ends, adds
                                         // to its destination rather than replacing it, is bounded in size and
                                         // honours `export_exclude`.
                                         "evidence_exports_v2",
                                         // `export_results`: whole results, however the request ends, beside an
                                         // evidence export of the same request, once their destination has room.
                                         "result_exports_v1",
                                         // An `assets` entry may name a `commit` of its checkout, a clone: the
                                         // repository is read at that commit, never as a working tree. Gates send
                                         // their pinned repositories this way.
                                         "pinned_asset_commits_v1",
                                         // A `run` may name a `commit` of its working folder's repository: the job
                                         // runs that commit, with its Git data, never the working tree.
                                         "run_commit_v1",
                                         // `attempts`: every running gate attempt's whole progress, held by its
                                         // `attempt` connection; `attempt-status` answers one, ended or not.
                                         "attempt_progress_v1",
                                         // An ad-hoc `run` accepts explicit read-only `diagnostic_inputs` (schema 1),
                                         // stages and verifies them on the chosen local or remote runner, mounts them
                                         // read-only at `/tmp/seeddesk-diagnostic-inputs` with a private disk-backed
                                         // writable `/tmp/seeddesk-diagnostic-scratch`, exports both env vars,
                                         // verifies them inside the sandbox before execution, and cleans up afterwards.
                                         "diagnostic_inputs_v1",
                                         // An ad-hoc `run` accepts an optional `history_key` (namespaced as
                                         // `adhoc:<key>` in HistoryStore), and `status` reports each running job's
                                         // `kind` and `history_key` plus `queued_job_kinds` for ad-hoc queued jobs.
                                         "adhoc_history_v1"})},
               {"slots", config.maxActiveRequests},
               {"draining", draining}};
    if (!selfBinarySha256.empty()) {
        reply["binary_sha256"] = selfBinarySha256;
    }
    auto activeList = Json::array();
    std::map<std::uint64_t, AttemptRequestView> liveViews;
    std::vector<const Request*> ranked;
    for (const auto& entry : active) {
        ranked.push_back(entry.request.get());
    }
    std::stable_sort(ranked.begin(), ranked.end(),
                     [](const Request* left, const Request* right) { return ranksBefore(*left, *right); });
    for (const auto* activeRequest : ranked) {
        const auto& request = *activeRequest;
        Json counts = Json::object();
        for (const auto& [id, job] : request.jobs) {
            counts[toString(job.state)] = counts.value(toString(job.state), 0) + 1;
        }
        // Runs of jobs that passed already, built again on another machine; they are in no job's state.
        std::size_t extraBuilds = 0;
        std::size_t runningForRequest = 0;
        double maxRunningRem = 0.0;
        double totalWorkCpuSec = 0.0;
        bool allEstimated = true;
        std::unordered_map<JobKey, double, JobKeyHash> runningRemByKey;
        for (const auto& [rid, rjob] : running) {
            static_cast<void>(rid);
            if (rjob.request.get() != activeRequest) {
                continue;
            }
            if (rjob.decision.extra) {
                ++extraBuilds;
                continue;
            }
            ++runningForRequest;
            if (rjob.decision.run.expectedEnd) {
                const double rem = std::max(0.0, std::chrono::duration<double>(*rjob.decision.run.expectedEnd - now).count());
                maxRunningRem = std::max(maxRunningRem, rem);
                totalWorkCpuSec += rem * std::max(0.25, rjob.decision.run.estimate.cpu_avg);
                auto& prev = runningRemByKey[rjob.decision.run.jobKey];
                prev = std::max(prev, rem);
            } else {
                allEstimated = false;
            }
        }
        auto queuedJobs = Json::array();
        Json queuedJobKinds = Json::object();
        Json waitReasonsObj = Json::object();
        std::vector<const QueueItem*> nonExtraQueue;
        for (const auto& item : request.queue) {
            if (item.onlyOn) {
                continue;
            }
            nonExtraQueue.push_back(&item);
            if (queuedJobs.size() < maxListedQueuedJobs) {
                const auto& jobKeyId = item.effectiveId();
                queuedJobs.push_back(jobKeyId);
                if (request.adHoc) {
                    if (const auto tcIt = request.testCases.find(item.testCaseId);
                        tcIt != request.testCases.end() && !tcIt->second.kind.empty()) {
                        queuedJobKinds[jobKeyId] = tcIt->second.kind;
                    }
                }
                if (!item.waitReasons.empty()) {
                    const WaitReason* primary = nullptr;
                    if (request.home) {
                        if (const auto hIt = item.waitReasons.find(*request.home);
                            hIt != item.waitReasons.end() && waitCodePriority(hIt->second.code) < 15) {
                            primary = &hIt->second;
                        }
                    }
                    if (!primary) {
                        for (const auto& [rAddr, wr] : item.waitReasons) {
                            static_cast<void>(rAddr);
                            if (!primary || waitCodePriority(wr.code) < waitCodePriority(primary->code)) {
                                primary = &wr;
                            }
                        }
                    }
                    Json wrJson{{"code", primary && !primary->code.empty() ? primary->code : std::string("unknown")}};
                    if (primary) {
                        attachWaitReasonDetails(wrJson, *primary);
                    }
                    auto machineArr = Json::array();
                    for (const auto& [rAddr, wr] : item.waitReasons) {
                        if (wr.code.empty()) {
                            continue;
                        }
                        Json mObj{{"runner", rAddr}, {"code", wr.code}};
                        attachWaitReasonDetails(mObj, wr);
                        machineArr.push_back(std::move(mObj));
                    }
                    if (!machineArr.empty()) {
                        wrJson["machines"] = std::move(machineArr);
                    }
                    waitReasonsObj[jobKeyId] = std::move(wrJson);
                }
            }
        }
        const auto prepRunners = preparingRunnersFor(request.id);
        const char* phase = request.exporting
            ? "exporting"
            : ((!prepRunners.empty() && runningForRequest == 0)
                   ? "preparing_workspace"
                   : (runningForRequest > 0 ? "running" : "queued"));

        // Cluster-aware remaining time estimate for this request:
        // max(longest running tail, longest queued dependency chain, total remaining CPU-seconds / online cluster cores).
        double criticalPath = maxRunningRem;
        if (allEstimated && !nonExtraQueue.empty()) {
            const auto lookupEstimate = [&](const std::string& jobId) -> std::optional<RunEstimate> {
                const auto adHocTc = [&]() -> const TestCase* {
                    if (!request.adHoc) {
                        return nullptr;
                    }
                    const auto it = request.testCases.find(jobId);
                    return (it != request.testCases.end() && it->second.adHoc) ? &it->second : nullptr;
                }();
                const auto estimateOn = [&](const std::string& addr) -> std::optional<RunEstimate> {
                    if (adHocTc) {
                        return scheduler.expectedAdHocEstimate(*adHocTc, addr);
                    }
                    return scheduler.expectedEstimate(jobId, addr);
                };
                if (request.home) {
                    if (auto est = estimateOn(*request.home)) {
                        return est;
                    }
                }
                if (auto est = estimateOn("local")) {
                    return est;
                }
                for (const auto& addr : scheduler.runnerAddresses()) {
                    if (auto est = estimateOn(addr)) {
                        return est;
                    }
                }
                return std::nullopt;
            };
            std::unordered_map<JobKey, double, JobKeyHash> finishByKey = runningRemByKey;
            for (const auto* item : nonExtraQueue) {
                const auto est = lookupEstimate(item->testCaseId);
                if (!est || !std::isfinite(est->duration_seconds) || est->duration_seconds < 0.0) {
                    allEstimated = false;
                    break;
                }
                double depReady = 0.0;
                for (const auto& dep : item->dependencies) {
                    if (const auto depIt = finishByKey.find(dep.jobKey); depIt != finishByKey.end()) {
                        depReady = std::max(depReady, depIt->second);
                    }
                }
                const double itemFinish = depReady + est->duration_seconds;
                auto& recorded = finishByKey[item->jobKey];
                recorded = std::max(recorded, itemFinish);
                criticalPath = std::max(criticalPath, itemFinish);
                totalWorkCpuSec += est->duration_seconds * std::max(0.25, est->cpu_avg);
            }
        }
        double clusterCores = 0.0;
        for (const auto& [addr, slice] : slices) {
            if (slice && isRunnerAcceptingWork(addr) && request.excludedRunners.count(addr) == 0) {
                clusterCores += std::max(0.0, slice->cores());
            }
        }
        if (clusterCores < 1.0) {
            clusterCores = 1.0;
        }
        std::size_t failedChecksTotal = 0;
        for (const auto& [jid, rjob] : request.jobs) {
            static_cast<void>(jid);
            if (rjob.state == JobState::Running && !rjob.runId.empty()) {
                if (const auto runIt = running.find(rjob.runId); runIt != running.end() && runIt->second.live) {
                    failedChecksTotal += runIt->second.live->failedChecksCount.load(std::memory_order_relaxed);
                }
            } else {
                failedChecksTotal += rjob.failedChecks;
            }
        }
        Json activeEntry{{"id", request.id}, {"worktree", request.worktree}, {"base", request.base},
                         {"extra_builds", extraBuilds},
                         {"commit", request.checkouts.empty() ? "" : request.checkouts.front().head},
                         {"seconds", request.activatedAt ? secondsSince(*request.activatedAt) : 0.0},
                         {"jobs", std::move(counts)}, {"queued_jobs", std::move(queuedJobs)},
                         {"phase", phase}, {"preparing_runners", prepRunners},
                         {"cancelling", request.cancelRequested},
                         {"home", request.home.value_or("")},
                         {"priority", priorityKeyToJson(request.priority)}, {"queue", request.queueName}};
        if (!queuedJobKinds.empty()) {
            activeEntry["queued_job_kinds"] = std::move(queuedJobKinds);
        }
        if (failedChecksTotal > 0) {
            activeEntry["failed_checks"] = failedChecksTotal;
        }
        if (!waitReasonsObj.empty()) {
            activeEntry["wait_reasons"] = std::move(waitReasonsObj);
        }
        attachRequestIdentityFields(activeEntry, request);
        AttemptRequestView view;
        view.id = request.id;
        view.active = true;
        view.counts = countsOfJobs(request.jobs);
        view.phase = phase;
        view.preparingWorkspace = !prepRunners.empty();
        view.failedChecks = failedChecksTotal;
        if (allEstimated && (runningForRequest > 0 || !nonExtraQueue.empty())) {
            const double remainingSeconds = std::max(criticalPath, totalWorkCpuSec / clusterCores);
            activeEntry["remaining_seconds"] = remainingSeconds;
            activeEntry["eta_unix_ms"] = nowUnixMs + static_cast<std::int64_t>(std::llround(remainingSeconds * 1000.0));
            view.etaUnixMs = activeEntry["eta_unix_ms"].get<std::int64_t>();
        }
        for (const auto& [rid, rjob] : running) {
            static_cast<void>(rid);
            if (rjob.request.get() == activeRequest && !rjob.decision.extra && rjob.decision.passOrder > 0) {
                const auto pass = static_cast<std::uint32_t>(std::min<std::uint64_t>(rjob.decision.passOrder, 1000));
                view.pass = std::max(view.pass.value_or(0), pass);
            }
        }
        if (!request.attemptId.empty()) {
            liveViews[request.id] = std::move(view);
        }
        activeList.push_back(std::move(activeEntry));
    }
    reply["active"] = std::move(activeList);
    auto waitingList = Json::array();
    for (const auto& request : waiting) {
        auto queuedJobs = Json::array();
        Json queuedJobKinds = Json::object();
        for (const auto& item : request->queue) {
            if (item.onlyOn) {
                continue;
            }
            if (queuedJobs.size() < maxListedQueuedJobs) {
                const auto& jobKeyId = item.effectiveId();
                queuedJobs.push_back(jobKeyId);
                if (request->adHoc) {
                    if (const auto tcIt = request->testCases.find(item.testCaseId);
                        tcIt != request->testCases.end() && !tcIt->second.kind.empty()) {
                        queuedJobKinds[jobKeyId] = tcIt->second.kind;
                    }
                }
            }
        }
        Json waitingEntry{{"id", request->id}, {"worktree", request->worktree},
                          {"jobs", request->jobs.size()}, {"queued_jobs", std::move(queuedJobs)},
                          {"seconds", secondsSince(request->submittedAt)},
                          {"priority", priorityKeyToJson(request->priority)}, {"queue", request->queueName}};
        if (!queuedJobKinds.empty()) {
            waitingEntry["queued_job_kinds"] = std::move(queuedJobKinds);
        }
        attachRequestIdentityFields(waitingEntry, *request);
        waitingList.push_back(std::move(waitingEntry));
    }
    reply["waiting"] = std::move(waitingList);
    for (const auto& request : waiting) {
        if (!request->attemptId.empty()) {
            AttemptRequestView view;
            view.id = request->id;
            view.waiting = true;
            view.counts = countsOfJobs(request->jobs);
            view.phase = "queued";
            liveViews[request->id] = std::move(view);
        }
    }
    // Every attempt someone holds, and those released or ended a little while ago: a display that last saw one
    // running learns how it stood at its end.
    auto attemptList = Json::array();
    const auto wallNow = std::chrono::system_clock::now();
    for (const auto& [attemptId, attempt] : attempts) {
        static_cast<void>(attemptId);
        const auto unheldFor = wallNow - attempt.updatedAt;
        if (attempt.link == AttemptLink::Live ||
            (attempt.link == AttemptLink::Detached && unheldFor < std::chrono::minutes(10)) ||
            (attempt.link == AttemptLink::Ended && unheldFor < std::chrono::minutes(1))) {
            attemptList.push_back(attemptToJson(attempt, attemptRequestView(attempt, liveViews)));
        }
    }
    // A request that names an attempt nobody opened (a focused diagnostic, a gate from before attempts) is shown as
    // an attempt of its own: every display reads every running attempt from this one list.
    std::set<std::string> implicitShown;
    const auto showImplicit = [&](const Request& request) {
        if (request.attemptId.empty() || attempts.count(request.attemptId) > 0 ||
            !implicitShown.insert(request.attemptId).second) {
            return;
        }
        const auto attempt = implicitAttempt(request);
        attemptList.push_back(attemptToJson(attempt, attemptRequestView(attempt, liveViews)));
    };
    // The newest request of an attempt stands for it.
    std::vector<const Request*> liveRequests;
    for (const auto& entry : active) {
        liveRequests.push_back(entry.request.get());
    }
    for (const auto& request : waiting) {
        liveRequests.push_back(request.get());
    }
    std::sort(liveRequests.begin(), liveRequests.end(),
              [](const Request* left, const Request* right) { return left->id > right->id; });
    for (const auto* request : liveRequests) {
        showImplicit(*request);
    }
    reply["attempts"] = std::move(attemptList);
    Json queues = Json::object();
    const auto queueEntry = [&](const std::string& queueName) -> Json& {
        auto& entry = queues[queueName];
        if (entry.is_null()) {
            entry = {{"active", 0},
                     {"waiting", 0},
                     {"cpu", queueCpu(queueName, sampled)},
                     {"spent_core_seconds", queueSpentDisplay(queueName)}};
        }
        return entry;
    };
    for (const auto& entry : active) {
        auto& summary = queueEntry(entry.request->queueName);
        summary["active"] = summary["active"].get<int>() + 1;
    }
    for (const auto& request : waiting) {
        auto& summary = queueEntry(request->queueName);
        summary["waiting"] = summary["waiting"].get<int>() + 1;
    }
    reply["queues"] = std::move(queues);

    auto runs = Json::array();
    for (const auto& [id, job] : running) {
        Json run{{"request", job.request->id}, {"job", job.decision.effectiveId()}, {"run", id},
                 {"runner", job.decision.runnerId}, {"extra", job.decision.extra},
                 {"on_luck", job.decision.speculative},
                 {"seconds", std::chrono::duration<double>(now - job.startedAt).count()}};
        if (!job.decision.occurrenceId.empty()) {
            run["base_job"] = job.decision.run.jobId;
        }
        if (!job.decision.historyKey.empty()) {
            run["history_key"] = job.decision.historyKey;
        }
        if (const auto tcIt = job.request->testCases.find(job.decision.run.jobId);
            tcIt != job.request->testCases.end() && !tcIt->second.kind.empty()) {
            run["kind"] = tcIt->second.kind;
        }
        if (job.decision.passOrder > 0) {
            run["pass"] = job.decision.passOrder;
        }
        if (job.decision.early) {
            run["early"] = true;
        }
        if (job.decision.run.expectedEnd) {
            run["remaining"] = std::chrono::duration<double>(*job.decision.run.expectedEnd - now).count();
        }
        if (const auto sample = sampled.find(job.decision.runnerId); sample != sampled.end()) {
            const auto& usage = sample->second.countedUsage;
            if (const auto measured = usage.find(id); measured != usage.end()) {
                if (measured->second.cpu) {
                    run["cpu"] = *measured->second.cpu;
                }
                run["ram"] = measured->second.ram;
                run["swap"] = measured->second.swap;
            }
        }
        runs.push_back(std::move(run));
    }
    reply["runs"] = std::move(runs);
    auto machines = Json::array();
    std::vector<std::string> machineOrder;
    std::set<std::string> seenMachines;
    const auto addMachine = [&](const std::string& addr) {
        if (seenMachines.insert(addr).second) {
            machineOrder.push_back(addr);
        }
    };
    addMachine("local");
    for (const auto& server : config.servers) {
        addMachine(server.address);
    }
    for (const auto& addr : scheduler.runnerAddresses()) {
        addMachine(addr);
    }
    for (const auto& [addr, ctrl] : runnerControls) {
        static_cast<void>(ctrl);
        addMachine(addr);
    }
    for (const auto& address : machineOrder) {
        Json machine{{"runner", address}, {"running", runningJobsOn(address)}};
        if (const auto slice = slices.find(address); slice != slices.end() && slice->second) {
            machine["slice_io_weight_at_start"] = slice->second->ioWeightStatus();
        }
        if (const auto ctrlIt = runnerControls.find(address); ctrlIt != runnerControls.end()) {
            machine["state"] = toString(ctrlIt->second.state);
            if (!ctrlIt->second.statusMessage.empty()) {
                machine["reason"] = ctrlIt->second.statusMessage;
            }
            if (!ctrlIt->second.loginUrl.empty()) {
                machine["login_url"] = ctrlIt->second.loginUrl;
            }
        } else {
            machine["state"] = toString(RunnerState::Online);
        }
        if (const auto caps = scheduler.capabilitiesPtr(address); caps && caps->probed) {
            machine["arch"] = caps->architecture;
            if (!caps->hostProfile.empty()) {
                machine["host_profile"] = caps->hostProfile;
            }
            if (!caps->packageBackend.empty()) {
                machine["backend"] = caps->packageBackend;
            }
            machine["vm_jobs"] = caps->vmJobsAllowed;
            if (!caps->vmJobsAllowed && !caps->vmReason.empty()) {
                machine["vm_reason"] = caps->vmReason;
            }
        }
        if (const auto sample = sampled.find(address); sample != sampled.end()) {
            const auto& resources = sample->second;
            Json disks = Json::object();
            Json diskTotals = Json::object();
            for (const auto& [path, space] : resources.disk) {
                disks[path] = space.freeBytes;
                if (space.totalBytes > 0) {
                    diskTotals[path] = space.totalBytes;
                }
            }
            double cpuLimitVal = static_cast<double>(resources.cpuCount);
            if (const auto sliceIt = slices.find(address); sliceIt != slices.end() && sliceIt->second) {
                cpuLimitVal = sliceIt->second->cores();
            } else if (const auto cfgIt = runnerConfigs.find(address); cfgIt != runnerConfigs.end()) {
                cpuLimitVal = resources.cpuCount * (cfgIt->second.targetCpuPercentage / 100.0);
            }
            machine["free"] = {{"cpu", resources.cpu}, {"cpuCount", resources.cpuCount},
                               {"cpuLimit", cpuLimitVal}, {"ram", resources.ram},
                               {"ramTotal", resources.ramTotal}, {"swap", resources.swap},
                               {"disks", std::move(disks)}, {"diskTotal", std::move(diskTotals)}};
        }
        machines.push_back(std::move(machine));
    }
    reply["machines"] = std::move(machines);
    return reply;
}

// Reprioritizes requests or moves one to "top": unknown IDs refuse the whole command, while
// already-ended requests are skipped with a note (may have just finished). Running jobs are never
// preempted; only unstarted work is reordered for the next pass.
nlohmann::json Service::prioritize(const nlohmann::json& message)
{
    struct StandingUpdate
    {
        std::uint64_t id = 0;
        std::optional<PriorityKey> priority;
        std::optional<std::string> queueName;
    };
    std::map<std::uint64_t, std::optional<nlohmann::json>> endedRecordCache;
    const auto cachedEndedRecord = [&](std::uint64_t id) -> const std::optional<nlohmann::json>& {
        const auto [it, inserted] = endedRecordCache.try_emplace(id, std::nullopt);
        if (inserted) {
            it->second = lookupEndedRecord(id);
        }
        return it->second;
    };
    const auto validateKnownId = [&](std::uint64_t id, const std::string& label) -> std::optional<std::string> {
        if (id == 0 || id >= nextId || (requests.count(id) == 0 && !cachedEndedRecord(id))) {
            return "There never was a request " + label + " in this run of SDScheduler";
        }
        return std::nullopt;
    };

    std::vector<StandingUpdate> changes;
    auto skipped = nlohmann::json::array();
    if (message.contains("top")) {
        const auto id = message.at("top").get<std::uint64_t>();
        const auto found = requests.find(id);
        if (found == requests.end()) {
            if (const auto& record = cachedEndedRecord(id)) {
                skipped.push_back({{"id", id}, {"state", record->value("state", std::string("unknown"))}});
                return {{"done", true}, {"changed", nlohmann::json::array()}, {"skipped", std::move(skipped)}};
            }
            return errorReply("There never was a request " + std::to_string(id) + " in this run of SDScheduler");
        }
        if (ended(*found->second)) {
            skipped.push_back({{"id", id}, {"state", toString(found->second->state)}});
            return {{"done", true}, {"changed", nlohmann::json::array()}, {"skipped", std::move(skipped)}};
        }
        std::optional<PriorityKey> highest;
        const auto& queueName = found->second->queueName;
        const auto consider = [&](const Request& request) {
            if (request.id != id && request.queueName == queueName) {
                if (!highest || request.priority > *highest) {
                    highest = request.priority;
                }
            }
        };
        for (const auto& entry : active) {
            consider(*entry.request);
        }
        for (const auto& request : waiting) {
            consider(*request);
        }
        const auto& own = found->second->priority;
        if (highest && *highest >= own) {
            if (highest->at(0) == std::numeric_limits<std::int64_t>::max()) {
                return errorReply("Another request already has the highest possible priority; set the priorities "
                                  "explicitly instead");
            }
            changes.push_back({id, PriorityKey(highest->at(0) + 1), std::nullopt});
        } else {
            changes.push_back({id, own, std::nullopt});
        }
    } else if (message.contains("updates") || message.contains("id")) {
        nlohmann::json items = message.contains("updates") ? message.at("updates") : nlohmann::json::array({message});
        for (const auto& item : items) {
            if (!item.is_object() || !item.contains("id") ||
                !(item["id"].is_number_unsigned() ||
                  (item["id"].is_number_integer() && item["id"].get<std::int64_t>() > 0))) {
                return errorReply("Each standing update requires a positive request 'id'");
            }
            StandingUpdate upd;
            upd.id = item.at("id").get<std::uint64_t>();
            if (const auto err = validateKnownId(upd.id, std::to_string(upd.id))) {
                return errorReply(*err);
            }
            if (hasJsonValue(item, "priority")) {
                upd.priority = parsePriorityKeyJson(item["priority"]);
                if (!upd.priority) {
                    return errorReply("Request priority must be a 64-bit integer or an array of up to 32 64-bit integers");
                }
            }
            if (const auto* named = namedQueue(item)) {
                if (!named->is_string() || !validQueueName(named->get<std::string>())) {
                    return errorReply("Invalid queue name in prioritize update");
                }
                upd.queueName = named->get<std::string>();
            }
            if (!upd.priority && !upd.queueName) {
                return errorReply("Standing update for request " + std::to_string(upd.id) +
                                  " must specify at least one of priority or queue");
            }
            changes.push_back(std::move(upd));
        }
    } else {
        for (const auto& [text, rawPrio] : message.at("priorities").items()) {
            std::uint64_t id = 0;
            const auto [end, error] = std::from_chars(text.data(), text.data() + text.size(), id);
            if (error != std::errc{} || end != text.data() + text.size()) {
                return errorReply("There never was a request " + text + " in this run of SDScheduler");
            }
            if (const auto err = validateKnownId(id, text)) {
                return errorReply(*err);
            }
            const auto parsed = parsePriorityKeyJson(rawPrio);
            if (!parsed) {
                return errorReply("Request priority must be a 64-bit integer or an array of up to 32 64-bit integers");
            }
            changes.push_back({id, *parsed, std::nullopt});
        }
    }
    auto changed = nlohmann::json::array();
    for (const auto& upd : changes) {
        const auto found = requests.find(upd.id);
        if (found == requests.end()) {
            const auto& record = cachedEndedRecord(upd.id);
            skipped.push_back({{"id", upd.id},
                               {"state", record ? record->value("state", std::string("unknown")) : "unknown"}});
            continue;
        }
        auto& request = *found->second;
        if (ended(request)) {
            skipped.push_back({{"id", upd.id}, {"state", toString(request.state)}});
            continue;
        }
        if (upd.priority) {
            request.priority = *upd.priority;
        }
        if (upd.queueName) {
            request.queueName = *upd.queueName;
        }
        report(request, "Standing updated: queue " + request.queueName + ", priority " +
                            formatPriorityKey(request.priority));
        changed.push_back({{"id", upd.id}, {"queue", request.queueName},
                           {"priority", priorityKeyToJson(request.priority)}});
    }
    sortByRank();
    return {{"done", true}, {"changed", std::move(changed)}, {"skipped", std::move(skipped)}};
}

// Reads why the job waits from the last launch decision on each machine; it works nothing out itself.
nlohmann::json Service::whyWaiting(const std::string& jobId) const
{
    auto reasons = nlohmann::json::array();
    const auto sampled = samples();
    const auto allRunners = scheduler.runnerAddresses();
    for (const auto& entry : active) {
        const auto& request = *entry.request;
        for (const auto& item : request.queue) {
            if (item.testCaseId != jobId && item.effectiveId() != jobId) {
                continue;
            }
            auto machines = nlohmann::json::array();
            const auto addMachine = [&](const std::string& runner) {
                const auto found = item.waitReasons.find(runner);
                if (found == item.waitReasons.end() || found->second.reason.empty()) {
                    return;
                }
                nlohmann::json machineEntry{{"runner", runner},
                                            {"home", request.home && *request.home == runner},
                                            {"code", found->second.code.empty() ? std::string("unknown") : found->second.code},
                                            {"reason", found->second.reason},
                                            {"seconds", secondsSince(found->second.at)}};
                attachWaitReasonDetails(machineEntry, found->second);
                machines.push_back(std::move(machineEntry));
            };
            if (request.home) {
                addMachine(*request.home);
            }
            for (const auto& runner : allRunners) {
                if (!request.home || runner != *request.home) {
                    addMachine(runner);
                }
            }
            for (const auto& waitEntry : item.waitReasons) {
                const auto& runner = waitEntry.first;
                if ((!request.home || runner != *request.home) &&
                    std::find(allRunners.begin(), allRunners.end(), runner) == allRunners.end()) {
                    addMachine(runner);
                }
            }
            nlohmann::json reason{{"request", request.id},
                                  {"queue", request.queueName},
                                  {"queueCpu", queueCpu(request.queueName, sampled)}};
            if (request.home) {
                reason["home"] = *request.home;
            }
            if (!machines.empty()) {
                reason["code"] = machines.front().at("code");
                reason["reason"] = machines.front().at("reason");
                reason["seconds"] = machines.front().at("seconds");
                reason["machines"] = std::move(machines);
            } else {
                reason["code"] = "not_planned";
                reason["reason"] = "not planned yet";
            }
            reasons.push_back(std::move(reason));
        }
    }
    for (std::size_t position = 0; position < waiting.size(); ++position) {
        const auto& request = *waiting[position];
        if (request.jobs.count(jobId)) {
            reasons.push_back({{"request", request.id},
                               {"code", "slot"},
                               {"reason", "its request waits for a free slot, position " +
                                              std::to_string(position + 1) + " of " +
                                              std::to_string(waiting.size())}});
        }
    }
    if (reasons.empty()) {
        return errorReply("No request waits to run " + jobId);
    }
    return {{"done", true}, {"reasons", std::move(reasons)}};
}

nlohmann::json fetchArtifactsReply(const FetchArtifactsPlan& plan)
{
    const Host host(plan.runner.empty() ? std::string("local") : plan.runner);
    nlohmann::json reply{{"done", true}, {"id", plan.id}, {"job", plan.jobId}, {"runner", plan.runner},
                         {"source", plan.vmArtifacts}, {"path", plan.dest.string()}};
    try {
        const auto* caller = plan.destFolder && plan.destFolder->restricted ? &*plan.destFolder : nullptr;
        const auto selection = fetchEvidenceDirectoryFromHost(host, plan.vmArtifacts, plan.dest, plan.maxBytes, caller);
        reply["files"] = selection.selected.size();
        reply["bytes"] = selection.selectedBytes;
        reply["omitted_bytes"] = selection.omittedBytes;
        auto omitted = nlohmann::json::array();
        constexpr std::size_t namedAtMost = 64;
        for (std::size_t i = 0; i < selection.omitted.size() && i < namedAtMost; ++i) {
            omitted.push_back({{"path", selection.omitted[i].path}, {"size", selection.omitted[i].size}});
        }
        reply["omitted"] = std::move(omitted);
        reply["omitted_files"] = selection.omitted.size();
    } catch (const std::exception& error) {
        return errorReply(error.what());
    }
    return reply;
}

nlohmann::json Service::fetchArtifactsPlan(const std::shared_ptr<Command>& command) const
{
    const auto& message = command->message;
    const auto id = message.at("id").get<std::uint64_t>();
    const auto jobId = message.at("job").get<std::string>();

    const auto found = requests.find(id);
    if (found == requests.end()) {
        command->needEndedDiskLookup = true;
        return {{"done", true}};
    }
    const auto jobIt = found->second->jobs.find(jobId);
    if (jobIt == found->second->jobs.end()) {
        return errorReply("Request " + std::to_string(id) + " has no job " + jobId);
    }
    const auto& runner = jobIt->second.runner;
    const auto& vmArtifacts = jobIt->second.vmArtifacts;
    if (vmArtifacts.empty()) {
        return errorReply("Job " + jobId + " of request " + std::to_string(id) + " has no preserved VM artifacts");
    }
    auto dest = resolveFetchDestination(config.stateDir, message, id, jobId);
    command->fetchPlan =
        FetchArtifactsPlan{id, jobId, runner, vmArtifacts, std::move(dest), fetchMaxBytes(message), command->callerFolder};
    return {{"done", true}};
}

namespace {

nlohmann::json serializeIoUsage(const IoUsage& io)
{
    nlohmann::json doc = nlohmann::json::object();
    if (io.readBytes) {
        doc["read_bytes"] = *io.readBytes;
    }
    if (io.writtenBytes) {
        doc["written_bytes"] = *io.writtenBytes;
    }
    if (io.readOperations) {
        doc["read_operations"] = *io.readOperations;
    }
    if (io.writeOperations) {
        doc["write_operations"] = *io.writeOperations;
    }
    if (io.ioSomeMs) {
        doc["io_some_ms"] = *io.ioSomeMs;
    }
    if (io.ioFullMs) {
        doc["io_full_ms"] = *io.ioFullMs;
    }
    return doc;
}

nlohmann::json serializeCheckTelemetry(const CheckTelemetry& t)
{
    nlohmann::json doc = nlohmann::json::object();
    doc["executed"] = t.executed;
    doc["skipped"] = t.skipped;
    doc["unidentified"] = t.unidentified;
    auto failures = nlohmann::json::array();
    for (const auto& f : t.failures) {
        nlohmann::json item{
            {"check", f.check},
            {"outcome", f.outcome},
            {"lane", f.lane},
            {"offset_seconds", f.offsetSeconds},
        };
        if (f.repetition) {
            item["repetition"] = *f.repetition;
        } else {
            item["repetition"] = nullptr;
        }
        failures.push_back(std::move(item));
    }
    doc["failures"] = std::move(failures);
    doc["failures_dropped"] = t.failuresDropped;
    doc["failed_steps"] = t.failedSteps;
    auto durations = nlohmann::json::object();
    for (const auto& [check, dur] : t.durations) {
        durations[check] = nlohmann::json::array({std::round(dur.first * 1000.0) / 1000.0, dur.second});
    }
    doc["durations"] = std::move(durations);
    return doc;
}

void attachJobTelemetry(nlohmann::json& obj, const RequestJob& job)
{
    if (job.ramPeakBytes) {
        obj["ram_peak_bytes"] = *job.ramPeakBytes;
    }
    if (job.cpuAvg) {
        obj["cpu_avg"] = *job.cpuAvg;
    }
    if (job.diskPeakBytes) {
        obj["disk_peak_bytes"] = *job.diskPeakBytes;
    }
    if (!job.ioUsage.empty()) {
        obj["io"] = serializeIoUsage(job.ioUsage);
    }
    if (!job.vmRunsJson.empty()) {
        auto arr = nlohmann::json::array();
        for (const auto& raw : job.vmRunsJson) {
            try {
                arr.push_back(nlohmann::json::parse(raw));
            } catch (const nlohmann::json::exception&) {
            }
        }
        if (!arr.empty()) {
            obj["vm_runs"] = std::move(arr);
        }
    }
    if (job.vmRunsDropped > 0) {
        obj["vm_runs_dropped"] = job.vmRunsDropped;
    }
    if (!job.checkTelemetry.empty()) {
        obj["checks"] = serializeCheckTelemetry(job.checkTelemetry);
    }
}

}

nlohmann::json Service::requestStatus(const Request& request,
                                      std::vector<LiveStatusAugment>* augments) const
{
    auto reply = verdict(request);
    reply["protocol_version"] = 1;
    reply["priority"] = priorityKeyToJson(request.priority);
    reply["queue"] = request.queueName;
    if (!request.replaceKey.empty()) {
        reply["replace_key"] = request.replaceKey;
    }
    attachRequestIdentityFields(reply, request);
    if (request.adHoc) {
        reply["ad_hoc"] = true;
    }
    if (request.dirty) {
        reply["dirty"] = true;
    }
    if (!request.cacheName.empty()) {
        reply["cache"] = request.cacheName;
    }
    if (!request.exportDir.empty()) {
        reply["export_dir"] = request.exportDir;
    }
    if (!request.exportResults.empty()) {
        reply["export_results"] = request.exportResults;
    }
    if (!request.exportedPaths.empty()) {
        reply["exported"] = request.exportedPaths;
    }
    if (!request.diagnosticInputsManifestSha256.empty()) {
        reply["diagnostic_inputs_manifest_sha256"] = request.diagnosticInputsManifestSha256;
    }
    reply["worktree"] = request.worktree;
    reply["base"] = request.base;
    reply["commit"] = request.checkouts.empty() ? "" : request.checkouts.front().head;
    auto jobs = nlohmann::json::array();
    std::size_t totalFailedChecks = 0;
    for (const auto& [id, job] : request.jobs) {
        nlohmann::json entry{{"id", id}, {"state", toString(job.state)}, {"runner", job.runner}};
        if (!job.historyKey.empty()) {
            entry["history_key"] = job.historyKey;
        }
        if (!job.runId.empty()) {
            entry["run_id"] = job.runId;
        }
        if (!job.log.empty()) {
            entry["log"] = job.log.string();
        }
        if (!job.localLog.empty()) {
            entry["local_log"] = job.localLog.string();
            if (job.localLogTruncated) {
                entry["local_log_truncated"] = true;
            }
        }
        if (!job.failureLogTail.empty()) {
            entry["log_tail"] = job.failureLogTail;
        }
        if (!job.vmArtifacts.empty()) {
            entry["vm_artifacts"] = job.vmArtifacts;
        }
        if (!job.vmArtifactFiles.empty()) {
            entry["vm_artifact_files"] = job.vmArtifactFiles;
        }
        if (job.exitStatus >= 0) {
            entry["exit"] = job.exitStatus;
        }
        if (!job.error.empty()) {
            entry["error"] = job.error;
        }
        if (job.stoppedOnCancellation) {
            entry["stopped_on_cancellation"] = true;
        }
        std::size_t jobFailed = job.failedChecks;
        if (job.state == JobState::Running) {
            std::shared_ptr<RunLiveTelemetry> live;
            if (!job.runId.empty()) {
                if (const auto runIt = running.find(job.runId); runIt != running.end() && runIt->second.live) {
                    live = runIt->second.live;
                    jobFailed = std::max(jobFailed, live->failedChecksCount.load(std::memory_order_relaxed));
                    const auto cpuUsec = live->cpuUsec.load(std::memory_order_relaxed);
                    if (cpuUsec > 0) {
                        entry["cpu_seconds"] = static_cast<double>(cpuUsec) / 1'000'000.0;
                    }
                    if (job.runner != "local") {
                        const auto bytes = live->logBytes.load(std::memory_order_relaxed);
                        const auto mtime = live->logMtime.load(std::memory_order_relaxed);
                        if (bytes >= 0) {
                            entry["log_bytes"] = bytes;
                            entry["log_mtime"] = mtime;
                        }
                    }
                }
            }
            if (augments != nullptr && job.runner == "local") {
                LiveStatusAugment aug;
                aug.jobIndex = jobs.size();
                aug.logPath = job.log;
                if (live && !job.runId.empty()) {
                    if (const auto wsIt = request.workspaces.find("local"); wsIt != request.workspaces.end()) {
                        aug.eventsPath = wsIt->second->data() / "runs" / job.runId / "control" / "progress" /
                            "events.jsonl";
                        aug.live = std::move(live);
                    }
                }
                if (!aug.logPath.empty() || !aug.eventsPath.empty()) {
                    augments->push_back(std::move(aug));
                }
            }
        }
        if (jobFailed > 0) {
            entry["failed_checks"] = jobFailed;
            totalFailedChecks += jobFailed;
        }
        if (job.state == JobState::Passed || job.state == JobState::Failed) {
            attachJobTelemetry(entry, job);
        }
        jobs.push_back(std::move(entry));
    }
    reply["failed_checks"] = totalFailedChecks;
    reply["jobs"] = std::move(jobs);
    return reply;
}

namespace {

bool writePrivateLogAtomic(const std::filesystem::path& target, std::string_view content)
{
    if (content.empty()) {
        return false;
    }
    std::error_code ec;
    std::filesystem::create_directories(target.parent_path(), ec);
    if (ec) {
        return false;
    }
    const auto tmp = target.parent_path() / ("." + target.filename().string() + ".tmp." + leaseToken());
    const int fd = open(tmp.c_str(), O_WRONLY | O_CREAT | O_EXCL | O_CLOEXEC, 0600);
    if (fd < 0) {
        return false;
    }
    bool ok = true;
    {
        const FileDescriptor out(fd);
        std::string_view rem = content;
        while (!rem.empty()) {
            const auto written = write(out.get(), rem.data(), rem.size());
            if (written < 0 && errno == EINTR) {
                continue;
            }
            if (written <= 0) {
                ok = false;
                break;
            }
            rem.remove_prefix(static_cast<std::size_t>(written));
        }
    }
    if (!ok || rename(tmp.c_str(), target.c_str()) != 0) {
        std::filesystem::remove(tmp, ec);
        return false;
    }
    return true;
}

std::filesystem::path remoteLogMirrorPath(const std::filesystem::path& stateDir, std::uint64_t requestId,
                                          const std::string& occId, const std::string& runId)
{
    const std::string suffix = runId.empty() ? std::string{} : ("-" + shortHash(runId));
    return stateDir / "remote-logs" /
        ("req-" + std::to_string(requestId) + "-" + sanitizeFilenameToken(occId) + suffix + ".log");
}

}

nlohmann::json Service::readJobLogOffLoop(const ReadLogPlan& plan) const
{
    if (plan.offset) {
        return readJobLogRangeOffLoop(plan);
    }
    std::string text;
    bool truncated = false;
    bool available = false;
    std::string unavailableReason;

    if (!plan.readablePath.empty()) {
        struct stat st{};
        if (stat(plan.readablePath.c_str(), &st) == 0 && S_ISREG(st.st_mode)) {
            if (st.st_size > 0) {
                auto [readText, readTrunc] = readLogTailText(plan.readablePath, plan.maxBytes);
                if (!readText.empty()) {
                    text = std::move(readText);
                    truncated = readTrunc || plan.localLogTruncated;
                    available = true;
                }
            } else if (plan.fallbackTail.empty() && plan.remoteLog.empty()) {
                available = true;
            }
        }
    }

    if (!available && !plan.runner.empty() && plan.runner != "local" && !plan.remoteLog.empty()) {
        try {
            if (hooks.fetchRemoteLog) {
                if (auto fetched = hooks.fetchRemoteLog(plan.runner, plan.remoteLog)) {
                    available = true;
                    if (fetched->size() > plan.maxBytes) {
                        text = tailTextFromString(*fetched, plan.maxBytes);
                        truncated = true;
                    } else {
                        text = std::move(*fetched);
                    }
                }
            } else if (!hooks.simulated) {
                const auto fetched = runOn(
                    Host(plan.runner),
                    {"sh", "-c", "[ -r \"$0\" ] && tail -c \"$1\" -- \"$0\" 2>/dev/null",
                     plan.remoteLog, std::to_string(plan.maxBytes + 1)},
                    {}, 15);
                if (fetched.status == 0) {
                    available = true;
                    if (fetched.text.size() > plan.maxBytes) {
                        text = tailTextFromString(fetched.text, plan.maxBytes);
                        truncated = true;
                    } else {
                        text = fetched.text;
                    }
                } else {
                    unavailableReason = "remote log could not be read from " + plan.runner;
                }
            }
        } catch (const std::exception& error) {
            unavailableReason = error.what();
        }
    }

    if ((!available || text.empty()) && !plan.fallbackTail.empty()) {
        constexpr std::size_t maxStoredFailureTail = 128 * 1024;
        if (plan.fallbackTail.size() > plan.maxBytes) {
            text = tailTextFromString(plan.fallbackTail, plan.maxBytes);
            truncated = true;
        } else {
            text = plan.fallbackTail;
            truncated = truncated || (plan.fallbackTail.size() >= maxStoredFailureTail - 64);
        }
        available = true;
        unavailableReason.clear();
    }

    nlohmann::json reply{{"done", true},
                         {"id", plan.id},
                         {"job", plan.jobId},
                         {"text", std::move(text)},
                         {"truncated", truncated},
                         {"available", available}};
    if (!available) {
        if (unavailableReason.empty()) {
            unavailableReason = "job log is unavailable or has been pruned";
        }
        reply["unavailable_reason"] = std::move(unavailableReason);
    }
    return reply;
}

// Reads a window of a job's complete log (for clients needing the full log, e.g. focused failure
// evidence). Never falls back to the stored failure tail: replies either with part of the complete
// log or that it is unavailable.
nlohmann::json Service::readJobLogRangeOffLoop(const ReadLogPlan& plan) const
{
    const auto offset = *plan.offset;
    std::optional<LogRange> range;
    std::string unavailableReason;
    if (!plan.readablePath.empty() && !plan.localLogTruncated) {
        range = readLogRange(plan.readablePath, offset, plan.maxBytes);
    }
    if (!range && !plan.runner.empty() && plan.runner != "local" && !plan.remoteLog.empty()) {
        try {
            if (hooks.fetchRemoteLog) {
                if (auto fetched = hooks.fetchRemoteLog(plan.runner, plan.remoteLog)) {
                    range = logRangeFromString(*fetched, offset, plan.maxBytes);
                }
            } else if (!hooks.simulated) {
                const auto fetched = runOn(
                    Host(plan.runner),
                    {"sh", "-c",
                     "[ -r \"$0\" ] || exit 1; wc -c < \"$0\" && tail -c +\"$1\" -- \"$0\" | head -c \"$2\"",
                     plan.remoteLog, std::to_string(offset + 1), std::to_string(plan.maxBytes)},
                    {}, 15);
                const auto newline = fetched.text.find('\n');
                if (fetched.status == 0 && newline != std::string::npos) {
                    range = logRangeFromWindow(fetched.text.substr(newline + 1), offset,
                                               std::stoull(fetched.text.substr(0, newline)));
                } else {
                    unavailableReason = "remote log could not be read from " + plan.runner;
                }
            }
        } catch (const std::exception& error) {
            unavailableReason = error.what();
        }
    }
    nlohmann::json reply{{"done", true}, {"id", plan.id}, {"job", plan.jobId}, {"offset", offset}};
    if (!range) {
        reply["available"] = false;
        reply["text"] = "";
        if (plan.localLogTruncated) {
            reply["unavailable_reason"] = "the complete log on " + plan.runner +
                " is unavailable; only the trailing 16 MiB local copy remains";
        } else {
            reply["unavailable_reason"] = unavailableReason.empty()
                ? "the complete job log is unavailable or has been pruned; only its tail may remain"
                : unavailableReason;
        }
        return reply;
    }
    reply["available"] = true;
    reply["offset"] = range->offset;
    reply["next_offset"] = range->nextOffset;
    reply["size"] = range->size;
    reply["text"] = std::move(range->text);
    return reply;
}

nlohmann::json Service::readLogPlan(const std::shared_ptr<Command>& command) const
{
    const auto& message = command->message;
    const auto id = message.at("id").get<std::uint64_t>();
    const auto jobId = message.at("job").get<std::string>();
    const auto maxBytes = parseReadLogMaxBytes(message);

    const auto found = requests.find(id);
    if (found == requests.end()) {
        command->needEndedDiskLookup = true;
        return {{"done", true}};
    }
    const auto jobIt = found->second->jobs.find(jobId);
    if (jobIt == found->second->jobs.end()) {
        return errorReply("Request " + std::to_string(id) + " has no job " + jobId);
    }
    const std::string runner = jobIt->second.runner.empty() ? std::string("local") : jobIt->second.runner;
    std::filesystem::path readablePath;
    bool localLogTruncated = false;
    if (!jobIt->second.localLog.empty()) {
        readablePath = jobIt->second.localLog;
        localLogTruncated = jobIt->second.localLogTruncated;
    } else if (runner == "local" && !jobIt->second.log.empty()) {
        readablePath = jobIt->second.log;
    }
    std::string remoteLog;
    if (runner != "local" && !jobIt->second.log.empty()) {
        remoteLog = jobIt->second.log.string();
    }
    command->readLogPlan = ReadLogPlan{id, jobId, runner, std::move(readablePath), localLogTruncated,
                                       std::move(remoteLog), jobIt->second.failureLogTail, maxBytes,
                                       readLogOffset(message)};
    return {{"done", true}};
}

nlohmann::json Service::recentRequests(const nlohmann::json& message) const
{
    std::size_t limit = 32;
    if (hasJsonValue(message, "limit")) {
        limit = std::clamp<std::size_t>(message.at("limit").get<std::size_t>(), 1, 128);
    }
    const std::string filter = message.value("chat_id", std::string{});
    auto list = nlohmann::json::array();
    for (auto it = requests.rbegin(); it != requests.rend() && list.size() < limit; ++it) {
        const auto& req = *it->second;
        if (!filter.empty() && req.chatId != filter) {
            continue;
        }
        nlohmann::json item{{"id", req.id},
                            {"state", toString(req.state)},
                            {"worktree", req.worktree}};
        if (!req.attemptId.empty()) {
            item["attempt_id"] = req.attemptId;
        }
        if (!req.chatId.empty()) {
            item["chat_id"] = req.chatId;
        }
        list.push_back(std::move(item));
    }
    return {{"done", true}, {"requests", std::move(list)}};
}

void Service::enqueue(const std::shared_ptr<Command>& command)
{
    if (cancelling || draining) {
        command->answer(errorReply("SDScheduler is stopping and takes no new requests"));
        return;
    }
    auto request = command->request;
    // What this machine installs or runs is built here: a request exporting build outputs, or one asking to stay
    // local, never places a job on a gate runner server.
    const auto localOnlyField = command->message.find("local_only");
    if (requestMustStayLocal(*request, localOnlyField != command->message.end() && localOnlyField->is_boolean() &&
                                           localOnlyField->get<bool>())) {
        pinRequestToLocal(*request);
    }
    request->id = nextId++;
    try {
        saveNextRequestId(config.stateDir, nextId);
    } catch (const std::exception& error) {
        std::cerr << "Could not persist next request ID: " << error.what() << '\n';
    }
    request->state = RequestState::Waiting;
    const bool ownPriority = hasJsonValue(command->message, "priority");
    if (ownPriority) {
        if (const auto parsed = parsePriorityKeyJson(command->message.at("priority"))) {
            request->priority = *parsed;
        }
    }
    requests.emplace(request->id, request);
    std::cout << '[' << request->id << "] Request for " << request->worktree << " against " << request->base
              << ": " << request->jobs.size() << " jobs, queue " << request->queueName << ", priority "
              << formatPriorityKey(request->priority) << ", selected in "
              << request->selectionMilliseconds << " ms\n";
    if (!request->replaceKey.empty()) {
        const auto same = std::find_if(waiting.begin(), waiting.end(), [&](const auto& other) {
            return !other->replaceKey.empty() && other->replaceKey == request->replaceKey;
        });
        if (same != waiting.end()) {
            const auto replaced = *same;
            waiting.erase(same);
            request->submittedAt = replaced->submittedAt;
            if (!ownPriority) {
                request->priority = replaced->priority;
            }
            replaced->replacedBy = request->id;
            request->replacedId = replaced->id;
            report(*request, "Takes the place of waiting request " + std::to_string(replaced->id) + ", priority " +
                                 formatPriorityKey(request->priority));
            endRequest(replaced, RequestState::Replaced);
        }
    }
    waiting.insert(std::upper_bound(waiting.begin(), waiting.end(), request,
                                    [](const auto& left, const auto& right) { return ranksBefore(*left, *right); }),
                   request);
    submitted.push_back(command);
}

// Answers each submit once activation has placed its request.
void Service::replyToSubmits()
{
    for (const auto& command : submitted) {
        auto& request = *command->request;
        nlohmann::json reply{{"done", true}, {"id", request.id}, {"jobs", request.jobs.size()},
                             {"state", toString(request.state)},
                             {"priority", priorityKeyToJson(request.priority)}, {"queue", request.queueName}};
        if (request.state == RequestState::Waiting) {
            const auto position = std::find(waiting.begin(), waiting.end(), command->request) - waiting.begin();
            reply["position"] = position + 1;
        }
        if (request.replacedId != 0) {
            reply["replaced"] = request.replacedId;
        }
        if (!request.error.empty()) {
            reply["reason"] = request.error;
        }
        if (!request.planJson.empty()) {
            reply["plan"] = nlohmann::json::parse(request.planJson);
            request.planJson.clear();
            request.planJson.shrink_to_fit();
        }
        command->answer(std::move(reply));
    }
    submitted.clear();
    evictEndedRequests();
}

void Service::endRequest(const std::shared_ptr<Request>& request, RequestState state)
{
    if (hooks.simulated && !request->exporting && exportsAtEnd(*request, state)) {
        ExportCandidates candidates;
        for (const auto& runner : exportSourceRunners(*request)) {
            candidates.emplace_back(runner, request->workspaces.at(runner));
        }
        state = settleExport(*request, exportRequestPaths(candidates, exportPlanFor(*request, state),
                                                          hooks.freeBytesAt));
    }
    request->state = state;
    request->endedAt = std::chrono::system_clock::now();
    noteAttemptRequestEnded(*request);
    std::set<std::string> touchedRunners;
    std::map<std::string, std::string> touchedOverlayDirs;
    std::vector<std::shared_ptr<Workspace>> detachedWorkspaces;
    std::vector<RunnerSettings> forgetTargets;
    for (auto& [runner, workspace] : request->workspaces) {
        touchedRunners.insert(runner);
        if (workspace && !workspace->vmOverlays.empty()) {
            touchedOverlayDirs[runner] = workspace->vmOverlays;
        }
        if (runner != "local" && !hooks.simulated) {
            const auto ctrlIt = runnerControls.find(runner);
            const bool unreachable = ctrlIt != runnerControls.end() &&
                (ctrlIt->second.state == RunnerState::Offline || ctrlIt->second.state == RunnerState::NeedsLogin);
            if (!unreachable) {
                if (const auto cfgIt = runnerConfigs.find(runner); cfgIt != runnerConfigs.end()) {
                    forgetTargets.push_back(cfgIt->second);
                }
            }
        }
        if (workspace) {
            detachedWorkspaces.push_back(std::move(workspace));
        }
    }
    const bool hadVmJobs = std::any_of(request->testCases.begin(), request->testCases.end(),
                                       [](const auto& kv) { return kv.second.kind == "vm"; });
    const auto requestId = request->id;
    const auto checkoutsCopy = request->checkouts;
    request->workspaces.clear();
    request->dirtyOverlays = Request::emptyDirtyOverlays;
    request->diagnosticInputs.reset();
    request->queue.clear();
    request->testCases.clear();
    request->selected.clear();
    request->selectedByKeyCache = {};
    request->completed.clear();
    request->unsuccessful.clear();
    request->extraBuilt.clear();
    request->groupMachines.clear();
    request->hostRequirementsJson.reset();
    request->stoppedSiblingBaseJobs.clear();
    request->lostRunsOnRunner.clear();
    noteHeapTrimNeeded();
    auto endedSnapshot = requestStatus(*request);
    if (hooks.simulated) {
        try {
            saveEndedRequestRecord(config.stateDir, request->id, endedSnapshot, config.maxRetainedRequests);
        } catch (const std::exception& error) {
            std::cerr << "Could not persist verdict of request " << request->id << ": " << error.what() << '\n';
        }
    } else {
        const auto stateDir = config.stateDir;
        const auto reqId = request->id;
        const auto maxRetained = config.maxRetainedRequests;
        persistenceTasks.enqueue([stateDir, reqId, snapshot = std::move(endedSnapshot), maxRetained]() {
            try {
                saveEndedRequestRecord(stateDir, reqId, snapshot, maxRetained);
            } catch (const std::exception& error) {
                std::cerr << "Could not persist verdict of request " << reqId << ": " << error.what() << '\n';
            }
        });
    }
    report(*request, std::string("Request ") + toString(state));
    if (const auto found = waiters.find(request->id); found != waiters.end()) {
        for (const auto& command : found->second) {
            command->answer(verdict(*request));
        }
        waiters.erase(found);
    }
    followers.erase(request->id);
    endedOrder.push_back(request->id);
    evictEndedRequests();

    if (!hooks.simulated && (!detachedWorkspaces.empty() || !touchedRunners.empty())) {
        struct SweepTarget
        {
            std::string runner;
            std::vector<std::string> disks;
            std::set<std::string> activeRoots;
            std::string vmOverlaysDir;
        };
        std::vector<SweepTarget> sweepTargets;
        for (const auto& runner : touchedRunners) {
            if (runner != "local" && !slices.count(runner)) {
                continue;
            }
            const auto settingsIt = runnerConfigs.find(runner);
            if (settingsIt == runnerConfigs.end()) {
                continue;
            }
            std::set<std::string> activeRoots;
            for (const auto& entry : active) {
                if (entry.request.get() == request.get()) {
                    continue;
                }
                if (const auto ws = entry.request->workspaces.find(runner); ws != entry.request->workspaces.end()) {
                    activeRoots.insert(ws->second->root.string());
                }
            }
            std::string overlayDir;
            if (const auto ovIt = touchedOverlayDirs.find(runner); ovIt != touchedOverlayDirs.end()) {
                overlayDir = ovIt->second;
            } else if (runner == "local") {
                overlayDir = config.vmOverlaysDir.string();
            }
            sweepTargets.push_back({runner, settingsIt->second.disks, std::move(activeRoots), std::move(overlayDir)});
        }
        const auto logPolicy = config.logRetentionPolicy();
        const auto stateDirCopy = config.stateDir;
        const auto tagCopy = ownerTag;
        cleanupTasks.enqueue([this, requestId, checkoutsCopy = std::move(checkoutsCopy),
                        forgetTargets = std::move(forgetTargets),
                        detachedWorkspaces = std::move(detachedWorkspaces),
                        sweepTargets = std::move(sweepTargets), hadVmJobs, logPolicy, stateDirCopy,
                        tagCopy]() mutable {
            for (const auto& settings : forgetTargets) {
                forgetCommits(requestId, checkoutsCopy, settings);
            }
            // Destroy workspaces off the main loop so SSH `rm -rf` never stalls IPC or scheduling.
            detachedWorkspaces.clear();
            for (const auto& target : sweepTargets) {
                const Host runnerHost(target.runner);
                sweepHostWorkspaces(runnerHost, target.disks, target.activeRoots, logPolicy, false, tagCopy);
                if (hadVmJobs && !target.vmOverlaysDir.empty()) {
                    sweepHostVmOverlays(runnerHost, target.vmOverlaysDir, false);
                }
            }
            const RetentionPolicy mirrorPolicy{512, std::chrono::hours{24 * 7}, 512ULL * 1024ULL * 1024ULL};
            pruneLocalLogFiles(stateDirCopy / "remote-logs", mirrorPolicy);
            pruneLocalArtifactDirs(stateDirCopy / "fetched-artifacts", mirrorPolicy);
        });
    }
}

bool Service::hasRuns(const Request& request) const
{
    return std::any_of(running.begin(), running.end(),
                       [&](const auto& entry) { return entry.second.request->id == request.id; });
}

void Service::endFinishedRequests()
{
    for (auto entry = active.begin(); entry != active.end();) {
        auto& request = *entry->request;
        if (!request.queue.empty() || hasRuns(request) || request.exporting) {
            ++entry;
            continue;
        }
        report(request, "Execution finished: " + std::to_string(request.succeeded) + " passed, " +
                            std::to_string(request.failed) + " failed, " + std::to_string(request.blocked) +
                            " blocked");
        // From its first decision to run to now; a wait before that is told apart.
        const auto now = std::chrono::system_clock::now();
        const auto started = request.activatedAt.value_or(request.submittedAt);
        std::string took = "Execution of this request took " +
            formatSeconds(std::chrono::duration<double>(now - started).count());
        if (const auto waited = std::chrono::duration<double>(started - request.submittedAt).count();
            waited >= 1) {
            took += ", after it waited " + formatSeconds(waited) + " to start";
        }
        report(request, took);
        const bool failed = request.failed || request.blocked || request.proofWriteFailed ||
            request.historyWriteFailed;
        const auto finalState = request.cancelRequested ? RequestState::Cancelled :
                                failed ? RequestState::Failed : RequestState::Passed;
        if (exportsAtEnd(request, finalState) && !hooks.simulated) {
            request.exporting = true;
            launchExportAsync(entry->request, finalState);
            ++entry;
            continue;
        }
        accountQueueUsage(samples());
        endRequest(entry->request, finalState);
        entry = active.erase(entry);
    }
}

std::set<JobKey> Service::inFlightProofKeys() const
{
    std::set<JobKey> keys;
    for (const auto& [runId, rjob] : running) {
        static_cast<void>(runId);
        if (!rjob.stopping && !rjob.decision.extra && rjob.decision.recordProof &&
            rjob.decision.onlyTests.empty() && rjob.decision.focusTests.empty()) {
            keys.insert(rjob.decision.run.jobKey);
        }
    }
    return keys;
}

std::set<std::string> Service::usableRunners() const
{
    std::set<std::string> runners;
    for (const auto& [runner, slice] : slices) {
        if (slice && isRunnerAcceptingWork(runner)) {
            runners.insert(runner);
        }
    }
    return runners;
}

bool hasActivationSlot(std::size_t activeCount, std::size_t activeWithQueued, std::size_t maxActiveRequests) noexcept
{
    if (maxActiveRequests == 0) {
        return false;
    }
    const std::size_t maxTotalActive =
        maxActiveRequests > std::numeric_limits<std::size_t>::max() / 2
            ? std::numeric_limits<std::size_t>::max()
            : maxActiveRequests * 2;
    return activeWithQueued < maxActiveRequests && activeCount < maxTotalActive;
}

// Allows early starts only when no request at or above its floor in any queue has unstarted work
// (ignoring lower requests and onlyOn rebuilds). Once such a request arrives, no new early starts
// happen, while already-started ones continue.
bool Service::allowEarlyStarts()
{
    const auto hasUnstartedJob = [](const Request& request) {
        return std::any_of(request.queue.begin(), request.queue.end(),
                           [](const QueueItem& item) { return !item.onlyOn; });
    };
    bool allowedMore = false;
    for (auto& entry : active) {
        auto& request = *entry.request;
        if (!request.earlyStartFloor) {
            continue;
        }
        const auto holdsBack = [&](const Request& other) {
            return other.id != request.id && other.priority >= *request.earlyStartFloor && hasUnstartedJob(other);
        };
        const bool allowed =
            std::none_of(waiting.begin(), waiting.end(), [&](const auto& other) { return holdsBack(*other); }) &&
            std::none_of(active.begin(), active.end(),
                         [&](const ActiveRequest& other) { return holdsBack(*other.request); });
        for (auto& item : request.queue) {
            allowedMore = allowedMore || (allowed && !item.mayStartEarly);
            item.mayStartEarly = allowed;
        }
    }
    return allowedMore;
}

// Activates waiting requests within maxActiveRequests (or up to 2 * maxActiveRequests when active
// requests only have running tail stragglers, or when an online runner sits idle and no active
// request can use it), or when outranking an active request. Never stops running jobs; returns true
// if one activated.
bool Service::activate()
{
    allowEarlyStarts();
    bool activated = false;
    while (true) {
        if (waiting.empty()) {
            break;
        }
        // Pick the highest-ranked waiting request per distinct queue (`waiting` is sorted by `ranksBefore`).
        std::vector<std::shared_ptr<Request>> candidates;
        std::set<std::string> queues;
        for (const auto& request : waiting) {
            if (queues.insert(request->queueName).second) {
                candidates.push_back(request);
            }
        }
        if (candidates.empty()) {
            break;
        }
        const auto sampled = samples();
        const auto pickFair = [&](const std::vector<std::shared_ptr<Request>>& pool) {
            return *std::min_element(pool.begin(), pool.end(), [&](const auto& left, const auto& right) {
                const double leftScore = queueFairScore(left->queueName, queueCpu(left->queueName, sampled));
                const double rightScore = queueFairScore(right->queueName, queueCpu(right->queueName, sampled));
                if (std::abs(leftScore - rightScore) > 1e-9) {
                    return leftScore < rightScore;
                }
                return ranksBefore(*left, *right);
            });
        };

        // Beyond maxActiveRequests: an outranking same-queue request activates while <
        // maxActiveRequests queued active requests rank ahead of it in that queue, and a queue with
        // no active request activates while < maxActiveRequests distinct queues hold queued work
        // (preventing one queue's backlog from locking out others).
        std::shared_ptr<Request> request;
        std::set<std::string> activeQueuedQueues;
        for (const auto& entry : active) {
            if (!entry.request->queue.empty()) {
                activeQueuedQueues.insert(entry.request->queueName);
            }
        }
        std::vector<std::shared_ptr<Request>> bypassCandidates;
        for (const auto& candidate : candidates) {
            bool queueActive = false;
            bool outranksOwnQueue = false;
            std::size_t activeRankedBeforeInOwnQueueQueued = 0;
            for (const auto& entry : active) {
                if (entry.request->queueName != candidate->queueName) {
                    continue;
                }
                queueActive = true;
                if (!entry.request->queue.empty() && ranksBefore(*entry.request, *candidate)) {
                    ++activeRankedBeforeInOwnQueueQueued;
                }
                if (ranksBefore(*candidate, *entry.request)) {
                    outranksOwnQueue = true;
                }
            }
            const bool ownQueueOutrankUnderCap =
                outranksOwnQueue && activeRankedBeforeInOwnQueueQueued < config.maxActiveRequests;
            const bool newQueueUnderCap =
                !queueActive && activeQueuedQueues.size() < config.maxActiveRequests;
            if (ownQueueOutrankUnderCap || newQueueUnderCap) {
                bypassCandidates.push_back(candidate);
            }
        }
        if (!bypassCandidates.empty()) {
            request = pickFair(bypassCandidates);
        }
        // Within maxActiveRequests: the queue with the lowest fair-share score gets the free slot.
        // Active requests whose queue has already drained (only running tail stragglers left) no longer need
        // a queue slot, so waiting work can start feeding idle cores up to 2 * maxActiveRequests total.
        const std::size_t activeWithQueued = static_cast<std::size_t>(std::count_if(
            active.begin(), active.end(),
            [](const auto& entry) { return !entry.request->queue.empty(); }));
        if (!request && hasActivationSlot(active.size(), activeWithQueued, config.maxActiveRequests)) {
            request = pickFair(candidates);
        }
        // Avoids leaving an online runner mostly idle behind pinned/tail-blocked active requests if
        // a waiting request has ready work for it (up to 2 * maxActiveRequests non-outranked active
        // requests). A runner is unserved unless the planner's StartRules would start a job there;
        // activation only exposes the request to measured room checks.
        const std::size_t maxTotalActive = config.maxActiveRequests == 0
            ? 0
            : (config.maxActiveRequests > std::numeric_limits<std::size_t>::max() / 2
                   ? std::numeric_limits<std::size_t>::max()
                   : config.maxActiveRequests * 2);
        if (!request && maxTotalActive > 0) {
            const auto inFlight = inFlightProofKeys();
            const auto accepting = usableRunners();
            const auto canStartOn = [&](const Request& req, const StartRules& rules, const std::string& addr) {
                if (req.excludedRunners.count(addr) != 0) {
                    return false;
                }
                return std::any_of(req.queue.begin(), req.queue.end(), [&](const QueueItem& item) {
                    return rules.mayStart(item, addr, &inFlight) && canRunnerExecuteItem(req, addr, item);
                });
            };
            const auto rulesFor = [&](const Request& req) {
                return StartRules(scheduler, req.queue, req.completed, &req.testCases, &accepting,
                                  req.hostRequirementsHash);
            };
            std::vector<StartRules> activeRules;
            activeRules.reserve(active.size());
            for (const auto& entry : active) {
                activeRules.push_back(rulesFor(*entry.request));
            }
            std::vector<std::string> unservedIdleRunners;
            for (const auto& addr : scheduler.runnerAddresses()) {
                const auto sliceIt = slices.find(addr);
                if (sliceIt == slices.end() || !isRunnerAcceptingWork(addr)) {
                    continue;
                }
                const auto sIt = sampled.find(addr);
                if (sIt == sampled.end() || sIt->second.cpu < 0.5) {
                    continue;
                }
                const std::size_t runningHere = runningJobsOn(addr);
                const double cpuLimit = sliceIt->second->cores();
                double unmeasuredCpu = 0.0;
                double floorDeficit = 0.0;
                for (const auto& [runId, rjob] : running) {
                    if (rjob.decision.runnerId != addr) {
                        continue;
                    }
                    const auto& est = rjob.decision.run.estimate;
                    const auto measuredIt = sIt->second.countedUsage.find(runId);
                    if (measuredIt == sIt->second.countedUsage.end() || !measuredIt->second.cpu) {
                        unmeasuredCpu += std::max(est.cpu_floor, est.cpu_avg);
                    } else if (est.cpu_floor > *measuredIt->second.cpu) {
                        floorDeficit += est.cpu_floor - *measuredIt->second.cpu;
                    }
                }
                const double effectiveFreeCpu =
                    std::max(0.0, static_cast<double>(sIt->second.cpu) - unmeasuredCpu - floorDeficit);
                const bool runnerHasAmpleSpare = runningHere == 0 ||
                    (cpuLimit >= 8.0 && effectiveFreeCpu >= std::max(4.0, cpuLimit * 0.5));
                if (!runnerHasAmpleSpare) {
                    continue;
                }
                bool anyActiveCanRunHere = false;
                for (std::size_t index = 0; index < active.size() && !anyActiveCanRunHere; ++index) {
                    anyActiveCanRunHere = canStartOn(*active[index].request, activeRules[index], addr);
                }
                if (!anyActiveCanRunHere) {
                    unservedIdleRunners.push_back(addr);
                }
            }
            if (!unservedIdleRunners.empty()) {
                // Per queue, the highest-ranked waiting request that can start something on an unserved runner:
                // a start there delays no higher waiting request, since none of them could use that runner
                // (the Overtaking rule of GATE_RESOURCE_SCHEDULING.md).
                std::vector<std::shared_ptr<Request>> feedable;
                std::set<std::string> fedQueues;
                for (const auto& candidate : waiting) {
                    if (fedQueues.count(candidate->queueName) != 0) {
                        continue;
                    }
                    const std::size_t nonOutrankedActive = static_cast<std::size_t>(std::count_if(
                        active.begin(), active.end(), [&](const ActiveRequest& entry) {
                            return !(entry.request->queueName == candidate->queueName &&
                                     ranksBefore(*candidate, *entry.request));
                        }));
                    if (nonOutrankedActive >= maxTotalActive) {
                        continue;
                    }
                    const auto rules = rulesFor(*candidate);
                    if (std::any_of(unservedIdleRunners.begin(), unservedIdleRunners.end(),
                                    [&](const std::string& addr) { return canStartOn(*candidate, rules, addr); })) {
                        feedable.push_back(candidate);
                        fedQueues.insert(candidate->queueName);
                    }
                }
                if (!feedable.empty()) {
                    request = pickFair(feedable);
                }
            }
        }
        if (!request) {
            break;
        }
        accountQueueUsage(sampled);
        waiting.erase(std::find(waiting.begin(), waiting.end(), request));
        request->state = RequestState::Active;
        request->activatedAt = std::chrono::system_clock::now();
        activated = true;
        ActiveRequest entry{request, {}, {}};
        if (!request->queue.empty()) {
            try {
                loadRequestJobs(scheduler, *request);
                if (request->hostRequirementsJson) {
                    request->hostRequirementsHash = scheduler.applyHostRequirements(*request->hostRequirementsJson);
                }
                scheduler.prioritizeQueue(request->queue);
                std::cout << '[' << request->id << "] Queue for " << request->worktree << " ("
                          << request->queue.size() << ")\n";
                for (const auto& item : request->queue) {
                    std::cout << "  " << item.testCaseId << ' ' << formatJobKey(item.jobKey) << '\n';
                }
                if (const auto localDisk = scheduler.selectExecutionDisk("local")) {
                    entry.localDisk = *localDisk;
                }
            } catch (const std::exception& error) {
                request->error = error.what();
                report(*request, "Could not prepare the request: " + request->error, true);
                endRequest(request, RequestState::Failed);
                continue;
            }
        }
        active.push_back(std::move(entry));
    }
    return activated;
}

void Service::collect(RunResult& result)
{
    noteHeapTrimNeeded();
    accountQueueUsage(samples());
    const auto entry = running.find(result.runId);
    if (result.started || result.lost) {
        lastFinishedAt[entry->second.decision.runnerId] = currentNow();
    }
    if (result.lost) {
        const auto runner = entry->second.decision.runnerId;
        requeueLost(entry->second, result.error);
        running.erase(entry);
        if (runner != "local" && configuredServers.count(runner) != 0) {
            const auto newState = (result.failureKind == SshFailureKind::TailscaleNeedsLogin)
                ? RunnerState::NeedsLogin
                : RunnerState::Offline;
            const auto ctrlIt = runnerControls.find(runner);
            const bool keepDraining = ctrlIt != runnerControls.end() &&
                ctrlIt->second.state == RunnerState::Draining &&
                (ctrlIt->second.manualDrain || !ctrlIt->second.configured || !configuredServers[runner].enabled);
            if (keepDraining) {
                if (runningJobsOn(runner) == 0) {
                    finishDrainedRunners();
                }
            } else if (runningJobsOn(runner) == 0) {
                teardownRunner(runner, newState, result.error, result.loginUrl, false);
            } else {
                auto& ctrl = runnerControls[runner];
                ctrl.state = newState;
                ctrl.statusMessage = result.error;
                ctrl.loginUrl = result.loginUrl;
                ctrl.lastProbeAt = Clock::now();
                ctrl.nextProbeAt = ctrl.lastProbeAt + config.rediscoveryInterval;
            }
        }
        return;
    }
    const auto& decision = entry->second.decision;
    const auto& occId = decision.effectiveId();
    auto& request = *entry->second.request;
    auto& job = request.jobs.at(occId);
    const bool intentionallyStopped = entry->second.stopping || request.cancelRequested;
    if (result.started && !intentionallyStopped && decision.recordHistory && decision.onlyTests.empty() &&
        decision.focusTests.empty()) {
        TestRun history = result.history;
        history.dirty = decision.dirtyRun;
        const auto definition = request.testCases.find(decision.run.jobId);
        const auto ceiling = definition == request.testCases.end()
            ? config.jobMemoryLimitBytes
            : effectiveJobMemoryLimit(definition->second, config.jobMemoryLimitBytes);
        const std::string& historyJobId = decision.historyId();
        if (exceedsJobMemoryCeiling(history, ceiling)) {
            report(request, "Not recording " + historyJobId + "'s memory peak of " +
                                formatBytes(static_cast<double>(*history.ram_peak)) + " (" +
                                std::to_string(*history.ram_peak) + " bytes): it lies above the job's " +
                                formatBytes(static_cast<double>(ceiling)) +
                                " memory ceiling, so the run swapped and cannot size the job",
                   true);
            history.ram_peak.reset();
            history.ram_avg.reset();
        }
        try {
            scheduler.recordRun(historyJobId, decision.runnerId, history);
            appendJobHistory(config.historyPath, decision.runnerId, historyJobId, history);
        } catch (const std::exception& error) {
            request.historyWriteFailed = true;
            report(request, "Could not save history for " + occId + ": " + error.what(), true);
        }
        std::string missing;
        if (!result.history.cpu_avg) {
            missing += " cpu_avg_cores";
        }
        if (!result.history.ram_peak) {
            missing += " ram_peak_bytes";
        }
        if (!result.history.ram_avg) {
            missing += " ram_avg_bytes";
        }
        if (!result.history.disk_peak) {
            missing += " disk_peak_bytes";
        }
        if (!missing.empty()) {
            report(request, "Unavailable measurements for " + occId + ':' + missing, true);
        }
    }
    const bool passed = result.started && result.exitStatus == 0 && result.error.empty();
    if (decision.extra) {
        // It does not change the verdict: the same job passed on another machine already.
        const bool stopped = entry->second.stopping;
        recordExtraBuild(request, passed ? "built" : stopped ? "stopped" : "failed", decision.run.jobId,
                         decision.runnerId, decision.speculative, std::nullopt, std::nullopt, result.seconds);
        if (passed) {
            request.completed[decision.runnerId].insert(decision.run.jobKey);
            request.extraBuilt[decision.runnerId].insert(decision.run.jobKey);
            report(request, "Built " + decision.run.jobId + " again on " + decision.runnerId);
        } else if (stopped) {
            report(request, "Stopped " + decision.run.jobId + " again on " + decision.runnerId +
                                ", which nothing needs any more");
        } else {
            const auto why = ": " + (result.error.empty() ? "exit " + std::to_string(result.exitStatus) : result.error);
            report(request, "Could not build " + decision.run.jobId + " again on " + decision.runnerId + why + "; " +
                                decision.runnerId + " does not help this request any more",
                   true);
            leaveRunner(request, decision.runnerId, /*exclude=*/true, /*permanent=*/true);
        }
        running.erase(entry);
        return;
    }
    const bool left = request.excludedRunners.count(decision.runnerId) != 0;
    const bool supersededRun = (!job.runId.empty() && job.runId != decision.run.id) ||
        (left && (job.state != JobState::Running ||
                  std::any_of(request.queue.begin(), request.queue.end(), [&](const QueueItem& item) {
                      return !item.onlyOn && item.effectiveId() == occId;
                  })));
    if (supersededRun) {
        // A newer run has taken over (or is queued) after the request left this runner; ignore stale verdict.
        if (passed && !left) {
            request.completed[decision.runnerId].insert(decision.run.jobKey);
        }
        report(request, "Finished stale run of " + occId + " on " + decision.runnerId +
               "; another run gives the verdict");
        running.erase(entry);
        return;
    }
    if (!passed && entry->second.settledStop) {
        // Intentionally stopped by `stop-jobs` as already settled: settle cleanly without failing the request
        // and unblock any downstream `after_occurrences` (DependencyRequirement::Success).
        request.completed[""].insert(decision.run.jobKey);
        job.state = JobState::Proven;
        job.exitStatus = result.exitStatus;
        job.error.clear();
        job.stoppedOnCancellation = false;
        reportEvent(request, "Stopped " + occId + ": stopped as already settled",
                    {{"event", "job_blocked"},
                     {"job", occId},
                     {"base_job", decision.run.jobId},
                     {"reason", "stopped as already settled"},
                     {"settled", true}},
                    false);
        running.erase(entry);
        return;
    }
    if (result.started) {
        const auto& extraBuilt = request.extraBuilt[decision.runnerId];
        const auto& dependencies = request.selected.at(occId).dependencies;
        if (std::any_of(dependencies.begin(), dependencies.end(), [&](const QueueDependency& dependency) {
                return dependency.requirement == DependencyRequirement::LocalBuildOutput &&
                    extraBuilt.count(dependency.jobKey) != 0;
            })) {
            recordExtraBuild(request, "used", occId, decision.runnerId, false, std::nullopt,
                             std::nullopt, result.seconds);
        }
    }
    if (!result.keptVmArtifacts.empty()) {
        job.vmArtifacts = std::move(result.keptVmArtifacts);
        job.vmArtifactFiles = std::move(result.keptVmArtifactFiles);
    }
    job.failedChecks = result.failedChecks;
    job.ramPeakBytes = result.history.ram_peak;
    job.cpuAvg = result.history.cpu_avg;
    job.diskPeakBytes = result.history.disk_peak;
    job.ioUsage = result.io;
    job.vmRunsJson = std::move(result.vmRunsJson);
    job.vmRunsDropped = result.vmRunsDropped;
    job.checkTelemetry = std::move(result.checkTelemetry);
    if (passed) {
        request.completed[decision.runnerId].insert(decision.run.jobKey);
        if (const auto buildIt = request.testCases.find(decision.run.jobId);
            buildIt != request.testCases.end() && buildIt->second.kind == "build") {
            noteRecentBuildRunner(decision.run.jobKey, decision.runnerId);
        }
        ++request.succeeded;
        job.state = JobState::Passed;
        job.exitStatus = 0;
        job.error.clear();
        job.stoppedOnCancellation = false;
        if (decision.recordProof && decision.onlyTests.empty() && decision.focusTests.empty()) {
            try {
                const std::lock_guard lock(proofsMutex);
                scheduler.recordProof(config.proofPath.string(), decision.run.jobKey);
            } catch (const std::exception& error) {
                request.proofWriteFailed = true;
                report(request, "Could not save proof for " + occId + ": " + error.what(), true);
            }
        }
        std::size_t flakeRecorded = 0;
        std::size_t flakeEstablished = 0;
        if (!decision.flakeTargets.empty() && !decision.dirtyRun) {
            for (const auto& ft : decision.flakeTargets) {
                try {
                    if (const auto held = recordFlakePass(ft.key, entry->second.startSequence)) {
                        ++flakeRecorded;
                        if (*held >= static_cast<std::size_t>(ProofStore::flakeRequiredRuns)) {
                            ++flakeEstablished;
                        }
                    }
                } catch (const std::exception& error) {
                    request.proofWriteFailed = true;
                    report(request, "Could not record flake pass for " + ft.path + ": " + error.what(), true);
                }
            }
        }
        std::ostringstream line;
        line.imbue(std::locale::classic());
        line << std::fixed << std::setprecision(3) << "Finished " << occId << " (exit 0, " << result.seconds << " s)";
        nlohmann::json passEv{{"event", "job_finished"},
                              {"job", occId},
                              {"base_job", decision.run.jobId},
                              {"state", "passed"},
                              {"exit", 0},
                              {"seconds", result.seconds},
                              {"runner", decision.runnerId},
                              {"log", job.log.string()},
                              {"local_log", job.localLog.string()}};
        if (flakeRecorded > 0) {
            passEv["flake_recorded"] = true;
            passEv["flake_established"] = flakeEstablished;
        }
        attachJobTelemetry(passEv, job);
        reportEvent(request, line.str(), std::move(passEv));
    } else {
        request.unsuccessful.emplace(decision.run.jobKey, occId);
        ++request.failed;
        job.state = JobState::Failed;
        job.exitStatus = result.exitStatus;
        job.error = result.error;
        job.stoppedOnCancellation =
            intentionallyStopped && isCancellationStopError(result.error) && job.failedChecks == 0;
        if (!result.localLog.empty()) {
            job.localLog = std::move(result.localLog);
            job.localLogTruncated = result.localLogTruncated;
        } else if (decision.runnerId != "local" && !job.log.empty() && hooks.fetchRemoteLog) {
            try {
                if (auto fetchedText = hooks.fetchRemoteLog(decision.runnerId, job.log.string());
                    fetchedText && !fetchedText->empty()) {
                    constexpr std::size_t maxRemoteLogMirrorBytes = 16 * 1024 * 1024;
                    std::string_view mirrorText = *fetchedText;
                    bool mirrorTruncated = false;
                    if (mirrorText.size() > maxRemoteLogMirrorBytes) {
                        mirrorText.remove_prefix(mirrorText.size() - maxRemoteLogMirrorBytes);
                        mirrorTruncated = true;
                    }
                    const auto localPath = remoteLogMirrorPath(config.stateDir, request.id, occId, decision.run.id);
                    if (writePrivateLogAtomic(localPath, mirrorText)) {
                        job.localLog = localPath;
                        job.localLogTruncated = mirrorTruncated;
                    }
                }
            } catch (const std::exception&) {
            }
        }
        if (!result.failureLogTail.empty()) {
            job.failureLogTail = std::move(result.failureLogTail);
        } else {
            const auto readableLog = !job.localLog.empty()
                ? job.localLog
                : (job.runner == "local" ? job.log : std::filesystem::path{});
            if (!readableLog.empty()) {
                job.failureLogTail = readLogTailText(readableLog, 128 * 1024).first;
            }
        }
        if (job.failureLogTail.empty() && !result.error.empty()) {
            job.failureLogTail = result.error + "\n";
        }
        std::ostringstream line;
        line.imbue(std::locale::classic());
        line << std::fixed << std::setprecision(3) << (result.started ? "Failed " : "Could not start ") << occId
             << " (exit " << result.exitStatus << ", " << result.seconds << " s)";
        if (!result.error.empty()) {
            line << ": " << result.error;
        }
        line << ". See " << (job.runner == "local" ? std::string() : job.runner + ":") << job.log.string();
        if (!job.localLog.empty()) {
            line << " (local copy: " << job.localLog.string() << ')';
        }
        if (!job.vmArtifacts.empty()) {
            line << " (VM artifacts: " << (job.runner == "local" ? std::string() : job.runner + ":")
                 << job.vmArtifacts << ')';
        }
        bool flakeCleared = false;
        if (!decision.flakeTargets.empty() && !decision.dirtyRun && result.exitStatus != 78 && !intentionallyStopped) {
            for (const auto& ft : decision.flakeTargets) {
                try {
                    recordFlakeFailure(ft.key);
                    flakeCleared = true;
                } catch (const std::exception& error) {
                    request.proofWriteFailed = true;
                    report(request, "Could not clear flake passes for " + ft.path + ": " + error.what(), true);
                }
            }
        }
        nlohmann::json failEv{{"event", "job_finished"},
                              {"job", occId},
                              {"base_job", decision.run.jobId},
                              {"state", "failed"},
                              {"exit", result.exitStatus},
                              {"seconds", result.seconds},
                              {"runner", decision.runnerId},
                              {"log", job.log.string()},
                              {"local_log", job.localLog.string()},
                              {"log_tail", job.failureLogTail}};
        if (!job.localLog.empty() && job.localLogTruncated) {
            failEv["local_log_truncated"] = true;
        }
        if (!job.error.empty()) {
            failEv["error"] = job.error;
        }
        if (!job.vmArtifacts.empty()) {
            failEv["vm_artifacts"] = job.vmArtifacts;
        }
        if (!job.vmArtifactFiles.empty()) {
            failEv["vm_artifact_files"] = job.vmArtifactFiles;
        }
        if (job.failedChecks > 0) {
            failEv["failed_checks"] = job.failedChecks;
        }
        if (flakeCleared) {
            failEv["flake_cleared"] = true;
        }
        attachJobTelemetry(failEv, job);
        reportEvent(request, line.str(), std::move(failEv), true);
        if (request.stopOnFailure) {
            request.stopAdmission = true;
            dropQueuedJobs(request, [](const QueueItem&) { return true; },
                           "stopped after failure of " + occId, true);
        } else if (request.stopSiblingsOnFailure) {
            const auto failedBase = decision.run.jobId;
            request.stoppedSiblingBaseJobs.insert(failedBase);
            dropQueuedJobs(request,
                           [&](const QueueItem& item) { return !item.onlyOn && item.testCaseId == failedBase; },
                           "stopped after failure of " + occId, true);
        }
    }
    running.erase(entry);
    if (left && !request.cancelRequested && !request.stopAdmission) {
        requeueMissingBuilds(request);
    }
}

// A run lost with its machine's connection counts as not having run: its job goes back into the queue, the request
// leaves that machine for good, and builds whose outputs stayed there and that queued jobs still need are queued
// again too, to be built where the request goes next.
void Service::requeueLost(const RunningJob& run, const std::string& why)
{
    auto& request = *run.request;
    const auto& runner = run.decision.runnerId;
    // An extra build is not built again: it was only for that machine.
    const auto& occId = run.decision.effectiveId();
    const bool requestStopping = request.cancelRequested || request.stopAdmission;
    const bool siblingStopped = !run.decision.extra && request.stopSiblingsOnFailure &&
        request.stoppedSiblingBaseJobs.count(run.decision.run.jobId) != 0;
    const bool suppressRequeue = requestStopping || siblingStopped;
    reportEvent(request,
                "Lost " + occId + " on " + runner + " (" + why + ")" +
                    (run.decision.extra || suppressRequeue ? "" : "; it will run again"),
                {{"event", "job_lost"},
                 {"job", occId},
                 {"base_job", run.decision.run.jobId},
                 {"runner", runner},
                 {"extra", run.decision.extra},
                 {"requeued", !run.decision.extra && !suppressRequeue},
                 {"reason", why}},
                true);
    // Count distinct loss episodes per runner rather than individual parallel runs lost in the same
    // disconnect, so a single SSH drop while 3+ jobs are in flight does not permanently ban the server.
    const bool newLossEpisode = (request.excludedRunners.count(runner) == 0);
    const auto losses = newLossEpisode ? ++request.lostRunsOnRunner[runner] : request.lostRunsOnRunner[runner];
    constexpr std::size_t maxTransientLossRetries = 3;
    leaveRunner(request, runner, /*exclude=*/true, /*permanent=*/losses >= maxTransientLossRetries);
    if (run.decision.extra) {
        recordExtraBuild(request, "lost", run.decision.run.jobId, runner, run.decision.speculative, std::nullopt,
                         std::nullopt, std::chrono::duration<double>(currentNow() - run.startedAt).count());
    }
    if (suppressRequeue) {
        if (!run.decision.extra) {
            if (const auto jobIt = request.jobs.find(occId); jobIt != request.jobs.end()) {
                jobIt->second.state = JobState::Blocked;
                if (!request.cancelRequested) {
                    ++request.blocked;
                    request.unsuccessful.emplace(run.decision.run.jobKey, occId);
                }
            }
            if (!request.cancelRequested) {
                const auto reason = "lost on " + runner +
                    (siblingStopped ? " after sibling failure (" : " after admission was stopped (") + why + ")";
                reportEvent(request, "Blocked " + occId + ": " + reason,
                            {{"event", "job_blocked"},
                             {"job", occId},
                             {"base_job", run.decision.run.jobId},
                             {"reason", reason},
                             {"settled", false}},
                            true);
            }
        }
        if (requestStopping) {
            return;
        }
    }
    // What succeeded there stays recorded: it still satisfies jobs that only need it to have succeeded. Its build
    // outputs are never used again, since the request does not go back to that machine.
    if (!run.decision.extra && !suppressRequeue) {
        requeue(request, occId);
    }
    requeueMissingBuilds(request, run.decision.run.id);
    scheduler.prioritizeQueue(request.queue);
}

// Detaches a runner from a request: clears home/group pins and extra builds, drops its workspace,
// and moves its completed keys to "" (preserving DependencyRequirement::Success while invalidating
// LocalBuildOutput since its workspace is gone/swept). When exclude is true, bars the runner until
// reconnect (or forever if permanent).
void Service::leaveRunner(Request& request, const std::string& runner, bool exclude, bool permanent)
{
    if (exclude) {
        request.excludedRunners.insert(runner);
        if (permanent) {
            request.permanentlyExcludedRunners.insert(runner);
        }
    }
    if (request.home == runner) {
        request.home.reset();
    }
    request.queue.erase(std::remove_if(request.queue.begin(), request.queue.end(),
                                       [&](const QueueItem& item) { return item.onlyOn == runner; }),
                        request.queue.end());
    if (const auto compIt = request.completed.find(runner); compIt != request.completed.end()) {
        auto& detached = request.completed[""];
        detached.insert(compIt->second.begin(), compIt->second.end());
        request.completed.erase(compIt);
    }
    request.extraBuilt.erase(runner);
    for (auto group = request.groupMachines.begin(); group != request.groupMachines.end();) {
        if (group->second != runner) {
            ++group;
            continue;
        }
        for (auto& item : request.queue) {
            if (item.buildGroup == group->first) {
                item.groupOn.reset();
            }
        }
        group = request.groupMachines.erase(group);
    }
    for (auto& entry : active) {
        if (entry.request.get() == &request) {
            entry.disks.erase(runner);
        }
    }
    if (const auto wsIt = request.workspaces.find(runner); wsIt != request.workspaces.end()) {
        auto ws = std::move(wsIt->second);
        request.workspaces.erase(wsIt);
        if (ws && !hooks.simulated && !ws->simulated && !(ws->skipRemoteCleanup && runner != "local")) {
            cleanupTasks.enqueue([ws = std::move(ws)]() mutable { ws.reset(); });
        }
    }
}

void Service::onRunnerCameOnline(const std::string& address)
{
    for (auto& entry : active) {
        auto& request = *entry.request;
        if (request.permanentlyExcludedRunners.count(address) == 0) {
            request.excludedRunners.erase(address);
        }
        // Any build outputs recorded earlier on this runner were wiped by startup sweep on reconnect;
        // preserve Success status under "" while clearing LocalBuildOutput affinity for `address`.
        if (const auto compIt = request.completed.find(address); compIt != request.completed.end()) {
            auto& detached = request.completed[""];
            detached.insert(compIt->second.begin(), compIt->second.end());
            request.completed.erase(compIt);
        }
    }
}

bool Service::hasRunsOn(const Request& request, const std::string& runner) const
{
    return std::any_of(running.begin(), running.end(), [&](const auto& entry) {
        return entry.second.request->id == request.id && entry.second.decision.runnerId == runner;
    });
}

std::int64_t Service::maxQueuedDiskPeakForRunner(const Request& request, const std::string& runner) const
{
    std::int64_t maxDisk = 0;
    for (const auto& item : request.queue) {
        if (item.onlyOn && *item.onlyOn != runner) {
            continue;
        }
        if (const auto peak = scheduler.expectedDiskPeak(item.testCaseId, runner)) {
            maxDisk = std::max(maxDisk, *peak);
        }
    }
    return maxDisk;
}

void Service::clearGroupPinsForRunner(const std::string& runner)
{
    for (auto& entry : active) {
        auto& request = *entry.request;
        for (auto group = request.groupMachines.begin(); group != request.groupMachines.end();) {
            if (group->second != runner) {
                ++group;
                continue;
            }
            for (auto& item : request.queue) {
                if (item.buildGroup == group->first && item.groupOn == runner) {
                    item.groupOn.reset();
                }
            }
            group = request.groupMachines.erase(group);
        }
    }
}

bool Service::canRunnerExecuteItem(const Request& request, const std::string& runner, const QueueItem& item,
                                   const LocalExecutionDisk* pinnedDisk) const
{
    if (request.excludedRunners.count(runner) != 0 || slices.count(runner) == 0 || !isRunnerAcceptingWork(runner)) {
        return false;
    }
    std::optional<LocalExecutionDisk> pinnedOpt;
    if (pinnedDisk) {
        pinnedOpt = *pinnedDisk;
    }
    const auto completedIt = request.completed.find(runner);
    const auto hasCompleted = [&](const JobKey& key) {
        return completedIt != request.completed.end() && completedIt->second.count(key) != 0;
    };
    const auto completedAnywhere = [&](const JobKey& key) {
        return std::any_of(request.completed.begin(), request.completed.end(),
                           [&](const auto& entry) { return entry.second.count(key) != 0; });
    };
    const auto selectedWith = [&](const JobKey& key) -> const QueueItem* {
        return request.findSelectedByKey(key);
    };
    std::unordered_set<JobKey, JobKeyHash> visited;
    std::deque<const QueueItem*> worklist;
    worklist.push_back(&item);
    visited.insert(item.jobKey);
    while (!worklist.empty()) {
        const auto* current = worklist.front();
        worklist.pop_front();
        if (const auto tcIt = request.testCases.find(current->testCaseId); tcIt != request.testCases.end()) {
            if (!scheduler.runnerEligibilityBlocker(runner, tcIt->second, request.hostRequirementsHash).empty()) {
                return false;
            }
            if (!tcIt->second.adHoc &&
                !scheduler.runnerCapacityBlocker(runner, current->testCaseId, pinnedOpt).empty()) {
                return false;
            }
        }
        for (const auto& dep : current->dependencies) {
            if (dep.requirement == DependencyRequirement::LocalBuildOutput) {
                if (hasCompleted(dep.jobKey)) {
                    continue;
                }
                if (request.unsuccessful.count(dep.jobKey) != 0) {
                    return false;
                }
                if (!visited.insert(dep.jobKey).second) {
                    continue;
                }
                if (const auto* depItem = selectedWith(dep.jobKey)) {
                    worklist.push_back(depItem);
                }
            } else if (dep.requirement == DependencyRequirement::Success) {
                if (!completedAnywhere(dep.jobKey) && request.unsuccessful.count(dep.jobKey) != 0) {
                    return false;
                }
            } else if (dep.requirement == DependencyRequirement::ProofOrSuccess) {
                if (!completedAnywhere(dep.jobKey) && scheduler.getProofs().count(dep.jobKey) == 0 &&
                    request.unsuccessful.count(dep.jobKey) != 0) {
                    return false;
                }
            }
        }
    }
    return true;
}

bool Service::hasOtherEligibleRunner(const Request& request, const std::string& machine, const QueueItem& item) const
{
    for (const auto& address : scheduler.runnerAddresses()) {
        if (address == machine || slices.count(address) == 0 || !isRunnerAcceptingWork(address)) {
            continue;
        }
        if (canRunnerExecuteItem(request, address, item)) {
            return true;
        }
    }
    return false;
}

void Service::requeue(Request& request, const std::string& id, const std::string& ignoredRun)
{
    const bool queued = std::any_of(request.queue.begin(), request.queue.end(),
                                    [&](const QueueItem& item) { return !item.onlyOn && item.effectiveId() == id; });
    const bool runs = std::any_of(running.begin(), running.end(), [&](const auto& entry) {
        return entry.second.request.get() == &request && !entry.second.decision.extra &&
            entry.second.decision.effectiveId() == id && entry.first != ignoredRun &&
            request.excludedRunners.count(entry.second.decision.runnerId) == 0;
    });
    if (queued || runs) {
        return;
    }
    auto& job = request.jobs.at(id);
    if (job.state == JobState::Passed && request.succeeded > 0) {
        --request.succeeded;
    }
    job.state = JobState::Waiting;
    job.runId.clear();
    clearJobRunArtifacts(job);
    auto item = request.selected.at(id);
    if (const auto placed = request.groupMachines.find(item.buildGroup);
        placed != request.groupMachines.end() && canRunnerExecuteItem(request, placed->second, item)) {
        item.groupOn = placed->second;
    }
    request.queue.push_back(std::move(item));
}

// Queues again each build whose output a queued job needs, when no machine the request may still use has that
// output or is building it: it may have been built only on a machine the request has left, even after it left.
void Service::requeueMissingBuilds(Request& request, const std::string& ignoredRun)
{
    const auto available = [&](const JobKey& jobKey) {
        for (const auto& [runner, keys] : request.completed) {
            if (!runner.empty() && request.excludedRunners.count(runner) == 0 && keys.count(jobKey) != 0) {
                return true;
            }
        }
        if (std::any_of(request.queue.begin(), request.queue.end(),
                        [&](const QueueItem& item) { return item.jobKey == jobKey; })) {
            return true;
        }
        return std::any_of(running.begin(), running.end(), [&](const auto& entry) {
            return entry.second.request.get() == &request && entry.first != ignoredRun &&
                entry.second.decision.run.jobKey == jobKey &&
                request.excludedRunners.count(entry.second.decision.runnerId) == 0;
        });
    };
    const auto queueSize = request.queue.size();
    for (std::size_t i = 0; i < request.queue.size(); ++i) {
        // Copied: requeue appends to the queue, which moves its items.
        const auto dependencies = request.queue[i].dependencies;
        for (const auto& dependency : dependencies) {
            if (dependency.requirement != DependencyRequirement::LocalBuildOutput ||
                request.unsuccessful.count(dependency.jobKey) != 0 ||
                available(dependency.jobKey)) {
                continue;
            }
            for (const auto& [id, item] : request.selected) {
                if (item.jobKey == dependency.jobKey &&
                    !(request.stopSiblingsOnFailure &&
                      request.stoppedSiblingBaseJobs.count(item.testCaseId) != 0)) {
                    requeue(request, id, ignoredRun);
                }
            }
        }
    }
    if (request.queue.size() != queueSize) {
        scheduler.prioritizeQueue(request.queue);
    }
}

// Brings the request's commits to a machine: into a bare repository per checkout there, under refs of the request.
// Checks all repositories in one batched SSH call with atomic bare initialization and per-repo locking, updating refs
// directly when the commit already exists, and runs bounded-parallel `git push` only for repositories missing it.
std::vector<std::string> Service::pushCommits(std::uint64_t requestId,
                                              const std::vector<ExecutionCheckout>& checkouts,
                                              const RunnerSettings& settings, const std::string& ownerTag)
{
    const Host host(settings.address);
    std::vector<std::string> sources;
    sources.reserve(checkouts.size());
    std::vector<std::string> refs;
    refs.reserve(checkouts.size());
    if (checkouts.empty()) {
        return sources;
    }

    constexpr auto checkScript = R"sh(
set -eu
idx=0
while [ "$#" -ge 3 ]; do
    repo=$1
    head=$2
    ref=$3
    shift 3
    if [ ! -d "$repo" ]; then
        parent=$(dirname "$repo")
        mkdir -p -- "$parent"
        tmp=$(mktemp -d "$parent/.sds-init.XXXXXX")
        git init --bare -q "$tmp"
        git --git-dir="$tmp" config receive.autogc false
        git --git-dir="$tmp" config core.packedRefsTimeout 10000
        mv -T -n "$tmp" "$repo" 2>/dev/null || :
        if [ -d "$tmp" ]; then
            rm -rf -- "$tmp"
        fi
    fi
    if git --git-dir="$repo" cat-file -e "${head}^{commit}" 2>/dev/null; then
        git --git-dir="$repo" -c core.packedRefsTimeout=10000 update-ref "$ref" "$head"
        printf 'HAVE %d\n' "$idx"
    else
        printf 'NEED %d\n' "$idx"
    fi
    idx=$((idx + 1))
done
)sh";

    std::vector<std::string> checkCmd{"sh", "-c", checkScript, "sds-check-commits"};
    for (const auto& checkout : checkouts) {
        const auto name = checkout.name.empty() ? std::string("seeddesk") : checkout.name;
        const auto repository = remoteBareRepoPath(settings.repositories, checkout.name);
        const auto reference = remoteGitRef(ownerTag, requestId, name);
        sources.push_back(repository);
        refs.push_back(reference);
        checkCmd.push_back(repository);
        checkCmd.push_back(checkout.head);
        checkCmd.push_back(reference);
    }

    // Bare repo creation uses atomic mktemp + mv -T -n, and each request writes its own unique ref
    // with core.packedRefsTimeout=10000, so the check phase does not need to hold per-repo push mutexes.
    const auto checked = runOn(host, checkCmd, {}, 60);
    if (checked.status != 0) {
        throw std::runtime_error("Could not prepare repositories on " + settings.address + ": " + checked.said());
    }
    const std::string checkOut = checked.text;

    std::vector<bool> have(checkouts.size(), false);
    std::istringstream lines(checkOut);
    for (std::string line; std::getline(lines, line);) {
        std::istringstream fields(line);
        std::string status;
        std::size_t idx = 0;
        if (fields >> status >> idx && idx < have.size() && status == "HAVE") {
            have[idx] = true;
        }
    }

    std::vector<std::size_t> missing;
    for (std::size_t i = 0; i < checkouts.size(); ++i) {
        if (!have[i]) {
            missing.push_back(i);
        }
    }
    const auto pushOne = [&](std::size_t idx) {
        const auto& checkout = checkouts[idx];
        const auto& repository = sources[idx];
        const auto& reference = refs[idx];
        const auto repoLock = remoteRepoMutex(settings.address, repository);
        const std::lock_guard guard(*repoLock);
        const auto tree = PlannedTree::open(checkout.path);
        const auto pushed = overConnection(settings.address, [&](const std::vector<std::string>& options) {
            TreeGitOptions push;
            push.settings = {"protocol.ssh.allow=always", "push.gpgSign=false"};
            push.environment = {"GIT_SSH_COMMAND=" + joinCommand(options)};
            push.wrapper = {"timeout", "--kill-after=5", "120"};
            return runTreeGit(treeGit(tree,
                                      {"push", "--quiet", "--no-verify", "ssh://" + settings.address + repository,
                                       "+" + checkout.head + ":" + reference},
                                      push));
        });
        if (pushed.status != 0) {
            throw std::runtime_error("Could not bring commit " + checkout.head + " to " + settings.address + ": " +
                                     withoutNewline(pushed.errors));
        }
    };

    if (missing.size() <= 1) {
        for (const auto idx : missing) {
            pushOne(idx);
        }
    } else {
        constexpr std::size_t maxParallelPushes = 4;
        const std::size_t workerCount = std::min(maxParallelPushes, missing.size());
        std::atomic<std::size_t> nextIndex{0};
        std::mutex errMutex;
        std::exception_ptr firstError;
        std::vector<std::thread> workers;
        workers.reserve(workerCount);
        for (std::size_t w = 0; w < workerCount; ++w) {
            workers.emplace_back([&] {
                while (true) {
                    const auto pos = nextIndex.fetch_add(1, std::memory_order_relaxed);
                    if (pos >= missing.size()) {
                        return;
                    }
                    {
                        const std::lock_guard lock(errMutex);
                        if (firstError) {
                            return;
                        }
                    }
                    try {
                        pushOne(missing[pos]);
                    } catch (...) {
                        const std::lock_guard lock(errMutex);
                        if (!firstError) {
                            firstError = std::current_exception();
                        }
                        return;
                    }
                }
            });
        }
        for (auto& worker : workers) {
            if (worker.joinable()) {
                worker.join();
            }
        }
        if (firstError) {
            std::rethrow_exception(firstError);
        }
    }
    return sources;
}

// Drops the request's refs on a machine when it ends in one batched SSH call; periodically runs git gc --auto
// outside any per-repo push mutex so cleanup never head-of-line blocks incoming pushes.
void Service::forgetCommits(std::uint64_t requestId, const std::vector<ExecutionCheckout>& checkouts,
                            const RunnerSettings& settings) noexcept
{
    constexpr std::uint64_t gcEveryNRequests = 16;
    if (checkouts.empty()) {
        return;
    }
    try {
        const Host host(settings.address);
        constexpr auto dropRefsScript = R"sh(
while [ "$#" -ge 2 ]; do
    repo=$1
    ref=$2
    shift 2
    git --git-dir="$repo" -c core.packedRefsTimeout=10000 update-ref -d "$ref" 2>/dev/null || :
done
)sh";
        std::vector<std::string> dropCmd{"sh", "-c", dropRefsScript, "sds-forget-commits"};
        std::vector<std::string> gcRepos;
        for (const auto& checkout : checkouts) {
            const auto name = checkout.name.empty() ? std::string("seeddesk") : checkout.name;
            const auto repository = remoteBareRepoPath(settings.repositories, checkout.name);
            std::uint64_t count = 0;
            {
                const std::lock_guard gcLock(remoteGcMutex);
                count = ++remoteGcCounters[settings.address + ":" + repository];
            }
            dropCmd.push_back(repository);
            dropCmd.push_back(remoteGitRef(ownerTag, requestId, name));
            if (count % gcEveryNRequests == 0) {
                gcRepos.push_back(repository);
            }
        }
        runOn(host, dropCmd, {}, 30);
        if (!gcRepos.empty()) {
            constexpr auto gcScript = R"sh(
for repo in "$@"; do
    git --git-dir="$repo" -c core.packedRefsTimeout=10000 gc --auto --quiet 2>/dev/null || :
done
)sh";
            std::vector<std::string> gcCmd{"sh", "-c", gcScript, "sds-gc-commits"};
            gcCmd.insert(gcCmd.end(), gcRepos.begin(), gcRepos.end());
            runOn(host, gcCmd, {}, 30);
        }
    } catch (const std::exception& error) {
        std::cerr << "Could not drop the commits of request " << requestId << " on " << settings.address << ": "
                  << error.what() << '\n';
    }
}

std::shared_ptr<Workspace> Service::createWorkspaceOn(
    std::uint64_t requestId, const std::string& runner, const LocalExecutionDisk& disk,
    const RunnerSettings& settings, const std::vector<ExecutionCheckout>& checkouts,
    const DirtyOverlays& dirtyOverlays, bool adHocOrDirty, const std::string& cacheName,
    const std::filesystem::path& stateDir, const std::string& vmOverlaysDir, const std::string& ownerTag,
    double* pushMs, double* prepareMs)
{
    std::vector<std::string> sources;
    const auto tPushStart = Clock::now();
    if (runner == "local") {
        for (const auto& checkout : checkouts) {
            sources.push_back(PlannedTree::open(checkout.path).commonDir);
        }
    } else {
        sources = pushCommits(requestId, checkouts, settings, ownerTag);
    }
    const auto tPrepStart = Clock::now();
    if (pushMs != nullptr) {
        *pushMs = std::chrono::duration<double, std::milli>(tPrepStart - tPushStart).count();
    }
    std::string persistentCacheHostDir;
    if (!cacheName.empty()) {
        if (runner == "local") {
            persistentCacheHostDir = (stateDir / "caches" / cacheName).string();
        } else {
            const auto remoteBase = std::filesystem::path(settings.vmCache).parent_path();
            persistentCacheHostDir = (remoteBase / "caches" / cacheName).string();
        }
    }
    auto workspace = std::make_shared<Workspace>(Host(runner), disk.path, checkouts, sources,
                                                 settings.vmCache, settings.failedVmArtifacts,
                                                 vmOverlaysDir, dirtyOverlays, adHocOrDirty,
                                                 persistentCacheHostDir, cacheName, ownerTag,
                                                 settings.disks);
    if (prepareMs != nullptr) {
        *prepareMs = std::chrono::duration<double, std::milli>(Clock::now() - tPrepStart).count();
    }
    return workspace;
}

std::shared_ptr<Workspace> Service::workspaceOn(ActiveRequest& entry, const std::string& runner,
                                                const LocalExecutionDisk& disk)
{
    auto& request = *entry.request;
    if (const auto found = request.workspaces.find(runner); found != request.workspaces.end()) {
        return found->second;
    }
    const auto& settings = settingsOf(runner);
    std::shared_ptr<Workspace> workspace;
    if (hooks.prepareWorkspace) {
        workspace = hooks.prepareWorkspace(request, runner, disk);
    } else {
        workspace = createWorkspaceOn(request.id, runner, disk, settings, request.checkouts, *request.dirtyOverlays,
                                      request.adHoc || request.dirty, request.cacheName, config.stateDir,
                                      config.vmOverlaysDir.string(), ownerTag);
        rememberCompilerStore(*workspace);
    }
    request.workspaces.emplace(runner, workspace);
    entry.disks[runner] = disk;
    report(request, "Execution logs in " + (runner == "local" ? std::string() : runner + ":") +
                        workspace->logs().string());
    return workspace;
}

void Service::launchWorkspacePrepAsync(const Request& request, const std::string& runner,
                                       const LocalExecutionDisk& disk, bool helping)
{
    const auto key = std::make_pair(request.id, runner);
    if (workspacePrepThreads.count(key) != 0) {
        return;
    }
    const auto settings = settingsOf(runner);
    const auto requestId = request.id;
    const auto checkouts = request.checkouts;
    const bool adHocOrDirty = request.adHoc || request.dirty;
    const auto cacheName = request.cacheName;
    const auto stateDir = config.stateDir;
    const auto vmOverlaysDir = config.vmOverlaysDir.string();
    const auto tagCopy = ownerTag;
    auto wk = wakeup;
    workspacePrepThreads[key] = std::thread(
        [this, requestId, runner, disk, helping, settings, checkouts = std::move(checkouts),
         dirtyOverlays = request.dirtyOverlays, adHocOrDirty, cacheName, stateDir, vmOverlaysDir, tagCopy,
         wk = std::move(wk)] {
            WorkspacePrepResult out;
            out.requestId = requestId;
            out.runner = runner;
            out.disk = disk;
            out.helping = helping;
            try {
                out.workspace = createWorkspaceOn(requestId, runner, disk, settings, checkouts, *dirtyOverlays,
                                                  adHocOrDirty, cacheName, stateDir, vmOverlaysDir, tagCopy,
                                                  &out.pushMs, &out.prepareMs);
            } catch (const std::exception& error) {
                out.error = error.what();
            } catch (...) {
                out.error = "Unknown error preparing workspace on " + runner;
            }
            {
                const std::lock_guard lock(wk->mutex);
                workspacePreps.push_back(std::move(out));
            }
            wk->changed.notify_one();
        });
}

bool Service::isRunnerEligibleFor(const Request& request, const std::string& runner) const
{
    return slices.count(runner) != 0 && isRunnerAcceptingWork(runner) &&
        request.excludedRunners.count(runner) == 0;
}

std::optional<LocalExecutionDisk> Service::selectDiskForRunner(const ActiveRequest& entry,
                                                               const std::string& runner,
                                                               const ActiveRunsByRunner& activeRuns) const
{
    if (const auto known = entry.disks.find(runner); known != entry.disks.end()) {
        return known->second;
    }
    const auto activeIt = activeRuns.find(runner);
    static const std::vector<Run> emptyRuns;
    return scheduler.selectExecutionDisk(runner, activeIt == activeRuns.end() ? emptyRuns : activeIt->second,
                                         maxQueuedDiskPeakForRunner(*entry.request, runner));
}

bool Service::anyRunnerHasAllLocalDeps(const Request& request, const QueueItem& item,
                                       const std::vector<std::string>& allRunners) const
{
    return std::any_of(allRunners.begin(), allRunners.end(), [&](const std::string& r) {
        if (!isRunnerEligibleFor(request, r) || !canRunnerExecuteItem(request, r, item)) {
            return false;
        }
        const auto compIt = request.completed.find(r);
        if (compIt == request.completed.end()) {
            return false;
        }
        return std::all_of(item.dependencies.begin(), item.dependencies.end(), [&](const QueueDependency& dep) {
            return dep.requirement != DependencyRequirement::LocalBuildOutput ||
                compIt->second.count(dep.jobKey) != 0;
        });
    });
}

void Service::noteRecentBuildRunner(const JobKey& key, const std::string& runner)
{
    if (runner.empty()) {
        return;
    }
    const auto [it, inserted] = recentBuildRunners.emplace(key, runner);
    if (!inserted) {
        it->second = runner;
        return;
    }
    recentBuildRunnerOrder.push_back(key);
    while (recentBuildRunnerOrder.size() > kMaxRecentBuildRunners) {
        recentBuildRunners.erase(recentBuildRunnerOrder.front());
        recentBuildRunnerOrder.pop_front();
    }
}

std::vector<std::string> Service::orderedHomelessRunners(const Request& request) const
{
    std::vector<std::string> runners;
    for (const auto& address : scheduler.runnerAddresses()) {
        if (address != "local") {
            runners.push_back(address);
        }
    }
    runners.push_back("local");
    if (recentBuildRunners.empty()) {
        return runners;
    }

    std::map<std::string, std::size_t> warmCount;
    std::map<std::string, double> warmSeconds;
    double totalBuildSeconds = 0.0;
    for (const auto& item : request.queue) {
        if (item.onlyOn) {
            continue;
        }
        const auto tcIt = request.testCases.find(item.testCaseId);
        if (tcIt == request.testCases.end() || tcIt->second.kind != "build") {
            continue;
        }
        const double est = scheduler.expectedDuration(item.testCaseId, "local").value_or(10.0);
        totalBuildSeconds += est;
        const auto warmIt = recentBuildRunners.find(item.jobKey);
        if (warmIt == recentBuildRunners.end()) {
            continue;
        }
        const auto& warmRunner = warmIt->second;
        if (!isRunnerEligibleFor(request, warmRunner) || !canRunnerExecuteItem(request, warmRunner, item)) {
            continue;
        }
        warmCount[warmRunner] += 1;
        warmSeconds[warmRunner] += scheduler.expectedDuration(item.testCaseId, warmRunner).value_or(est);
    }
    if (warmCount.empty()) {
        return runners;
    }

    // Prefer runners that already hold warm build/checked-test caches for this exact request's build JobKeys.
    // Keep remote-first placement unless `local`'s warm build hits cover at least half of the request's queued
    // build work (avoiding pulling a large mostly-cold request off remote runners onto `local`).
    const bool localWarmEnough =
        warmCount["local"] > 0 && warmSeconds["local"] * 2.0 >= totalBuildSeconds;
    const auto keyOf = [&](const std::string& r) {
        const bool isLocal = (r == "local");
        const double sec = warmSeconds.count(r) ? warmSeconds.at(r) : 0.0;
        const std::size_t cnt = warmCount.count(r) ? warmCount.at(r) : 0;
        const double effectiveSec = (isLocal && !localWarmEnough) ? 0.0 : sec;
        const std::size_t effectiveCnt = (isLocal && !localWarmEnough) ? 0 : cnt;
        return std::tuple<double, std::size_t, int>{
            -effectiveSec, std::numeric_limits<std::size_t>::max() - effectiveCnt, isLocal ? 1 : 0};
    };
    std::stable_sort(runners.begin(), runners.end(), [&](const std::string& a, const std::string& b) {
        return keyOf(a) < keyOf(b);
    });
    return runners;
}

void Service::plan()
{
    ActiveRunsByRunner activeRuns;
    for (const auto& [id, job] : running) {
        activeRuns[job.decision.runnerId].push_back(job.decision.run);
    }
    cpuWaits.clear();
    std::set<std::string> exclusiveStartedOn;
    dropUnneededExtraBuilds();
    sortByRank();
    allowEarlyStarts();
    const auto usableRunners = this->usableRunners();
    for (auto& entry : active) {
        auto& request = *entry.request;
        auto& queue = request.queue;
        // Prune already-proven items directly before blocker checks or workspace dry-probes so a concurrent
        // request proving all remaining queued jobs never deadlocks waiting for a workspace to be created,
        // while keeping any proven prerequisite still required for LocalBuildOutput or Success by an unproven dependent.
        const auto requiredForDependents = requiredKeysForUnprovenDependents(queue, scheduler.getProofs());
        queue.erase(std::remove_if(queue.begin(), queue.end(), [&](const QueueItem& item) {
            if (!item.onlyOn && item.allowProofReuse && item.onlyTests.empty() && item.focusTests.empty() &&
                requiredForDependents.count(item.jobKey) == 0 &&
                scheduler.getProofs().count(item.jobKey) != 0) {
                if (const auto jobIt = request.jobs.find(item.effectiveId()); jobIt != request.jobs.end()) {
                    jobIt->second.state = JobState::Proven;
                }
                return true;
            }
            return false;
        }), queue.end());
        // The queue is topological, so a blocker also reaches its downstream jobs in this pass.
        queue.erase(std::remove_if(queue.begin(), queue.end(), [&](const QueueItem& item) {
            const bool allowBypass = requiredForDependents.count(item.jobKey) == 0;
            auto reason = scheduler.placementBlocker(item, usableRunners, request.excludedRunners,
                                                     &request.testCases, &entry.disks, allowBypass,
                                                     request.hostRequirementsHash);
            for (const auto& dependency : item.dependencies) {
                if (const auto failure = request.unsuccessful.find(dependency.jobKey);
                    failure != request.unsuccessful.end()) {
                    reason = "prerequisite " + failure->second + " did not succeed";
                    break;
                }
            }
            if (reason.empty() && !item.onlyOn && !usableRunners.empty()) {
                const bool proven = allowBypass && item.allowProofReuse && item.onlyTests.empty() &&
                    item.focusTests.empty() && scheduler.getProofs().count(item.jobKey) != 0;
                if (!proven) {
                    const bool anyCanExecute = std::any_of(
                        usableRunners.begin(), usableRunners.end(),
                        [&](const std::string& runner) {
                            const auto diskIt = entry.disks.find(runner);
                            const LocalExecutionDisk* pinned = (diskIt != entry.disks.end()) ? &diskIt->second : nullptr;
                            return canRunnerExecuteItem(request, runner, item, pinned);
                        });
                    if (!anyCanExecute) {
                        // Prefer naming a failed transitive prerequisite when one prevents rebuilding
                        // a missing LocalBuildOutput ancestor (e.g. a stop-jobs-settled intermediate build).
                        std::string failedPrereq;
                        std::unordered_set<JobKey, JobKeyHash> seen;
                        std::deque<const QueueItem*> chain{&item};
                        seen.insert(item.jobKey);
                        const auto completedOnAnyUsable = [&](const JobKey& key) {
                            return std::any_of(usableRunners.begin(), usableRunners.end(), [&](const std::string& r) {
                                if (request.excludedRunners.count(r) != 0) {
                                    return false;
                                }
                                const auto compIt = request.completed.find(r);
                                return compIt != request.completed.end() && compIt->second.count(key) != 0;
                            });
                        };
                        while (!chain.empty() && failedPrereq.empty()) {
                            const auto* cur = chain.front();
                            chain.pop_front();
                            for (const auto& dep : cur->dependencies) {
                                if (dep.requirement == DependencyRequirement::LocalBuildOutput &&
                                    completedOnAnyUsable(dep.jobKey)) {
                                    continue;
                                }
                                if (const auto failure = request.unsuccessful.find(dep.jobKey);
                                    failure != request.unsuccessful.end()) {
                                    failedPrereq = failure->second;
                                    break;
                                }
                                if (dep.requirement == DependencyRequirement::LocalBuildOutput &&
                                    seen.insert(dep.jobKey).second) {
                                    if (const auto* selItem = request.findSelectedByKey(dep.jobKey)) {
                                        chain.push_back(selItem);
                                    }
                                }
                            }
                        }
                        if (!failedPrereq.empty()) {
                            reason = "prerequisite " + failedPrereq + " did not succeed";
                        } else {
                            reason = "no available runner can run this job together with its missing "
                                     "LocalBuildOutput prerequisites";
                        }
                    }
                }
            }
            if (reason.empty()) {
                return false;
            }
            // A stranded extra build (item.onlyOn) belongs to a build that already passed elsewhere; drop it
            // silently without overwriting the passed build's state or failing the request.
            if (item.onlyOn) {
                return true;
            }
            request.unsuccessful.emplace(item.jobKey, item.effectiveId());
            ++request.blocked;
            request.jobs.at(item.effectiveId()).state = JobState::Blocked;
            reportEvent(request, "Blocked " + item.effectiveId() + ": " + reason,
                        {{"event", "job_blocked"},
                         {"job", item.effectiveId()},
                         {"base_job", item.testCaseId},
                         {"reason", reason},
                         {"settled", false}},
                        true);
            return true;
        }), queue.end());
        for (auto& item : queue) {
            item.waitReasons.clear();
        }
    }
    // Re-check unneeded extra builds after proof pruning and blocker removal so an extra build whose
    // sole waiting dependent was just pruned or blocked is dropped immediately rather than launched.
    dropUnneededExtraBuilds();
    queueRequiredExtraBuilds(activeRuns);

    // Fair-share scheduling across queues: tracks virtual core-seconds while >=2 queues contend
    // (reset when idle), picks one start at a time for the lowest (vruntime + live_cpu) queue
    // (higher priority tuples first within a queue), and requires proportional drain credit before
    // a contending queue claims a backfill drain reservation.
    const auto sampled = samples();
    accountQueueUsage(sampled);
    nextQueueDrainCheckAt.reset();
    // Keep each slice's CPU quota aligned with its effective CPU count (e.g. when Dedicated Cores changes
    // cpuset.cpus.effective at runtime).
    for (auto& [runner, slice] : slices) {
        static_cast<void>(slice);
        const auto sampleIt = sampled.find(runner);
        const auto cfgIt = runnerConfigs.find(runner);
        if (sampleIt != sampled.end() && cfgIt != runnerConfigs.end()) {
            syncSliceQuota(runner, cfgIt->second.targetCpuPercentage, &sampleIt->second);
        }
    }
    // Each machine's own reservation: a large job waiting for room on one machine does not hold back another.
    std::map<std::string, std::optional<BackfillReservation>> reservations;
    // Machines where a home or required-on-runner job is waiting for CPU or memory in this pass.
    std::set<std::string> homeWaitingForResources;
    const auto lastFinishedFor = [&](const std::string& runner) -> std::optional<Clock::time_point> {
        const auto found = lastFinishedAt.find(runner);
        return found == lastFinishedAt.end() ? std::nullopt : std::optional<Clock::time_point>(found->second);
    };
    const auto recordCpuWait = [&](const std::string& runner, const CpuWait& wait) {
        if (!wait.sampler) {
            return;
        }
        cpuWaits[runner].merge(wait);
    };
    std::size_t starts = 0;
    const auto decisionStart = Clock::now();

    const auto itemNeedsNonHomeRunner = [&](const Request& request, const std::string& runner,
                                            const QueueItem& item) -> bool {
        if (!request.home || *request.home == runner) {
            return false;
        }
        if (item.onlyOn) {
            return *item.onlyOn == runner;
        }
        if (!canRunnerExecuteItem(request, runner, item)) {
            return false;
        }
        if (!canRunnerExecuteItem(request, *request.home, item)) {
            return true;
        }
        // A job whose LocalBuildOutput dependencies all completed on `runner` and are missing on
        // `*request.home` can currently execute only on `runner`. Treat it as required there so
        // higher-ranked requests with a remote home reserve and drain `runner` instead of starving.
        const auto runnerDoneIt = request.completed.find(runner);
        if (runnerDoneIt == request.completed.end()) {
            return false;
        }
        const auto homeDoneIt = request.completed.find(*request.home);
        bool hasLocalDepMissingOnHome = false;
        for (const auto& dep : item.dependencies) {
            if (dep.requirement != DependencyRequirement::LocalBuildOutput) {
                continue;
            }
            if (runnerDoneIt->second.count(dep.jobKey) == 0) {
                return false;
            }
            if (homeDoneIt == request.completed.end() || homeDoneIt->second.count(dep.jobKey) == 0) {
                hasLocalDepMissingOnHome = true;
            }
        }
        return hasLocalDepMissingOnHome;
    };

    const auto otherQueueCoresOnRunner = [&](const std::string& runner, const std::string& ownQueue) -> double {
        double cores = 0.0;
        for (const auto& [rid, rjob] : running) {
            if (rjob.decision.runnerId != runner || rjob.request->queueName == ownQueue) {
                continue;
            }
            cores += measuredRunCores(rid, rjob, sampled);
        }
        return cores;
    };

    const auto otherQueueWantsRunner = [&](const std::string& runner, const std::string& ownQueue) -> bool {
        for (const auto& entry : active) {
            const auto& other = *entry.request;
            if (other.queueName == ownQueue || other.queue.empty() || other.excludedRunners.count(runner) != 0) {
                continue;
            }
            if (std::any_of(other.queue.begin(), other.queue.end(), [&](const QueueItem& item) {
                    if (item.onlyOn && *item.onlyOn != runner) {
                        return false;
                    }
                    return canRunnerExecuteItem(other, runner, item);
                })) {
                return true;
            }
        }
        return false;
    };

    const auto canQueueDrainRunner = [&](const Request& req, const std::string& runner,
                                         const std::optional<BackfillReservation>& candidateRes) -> bool {
        if (queueVRuntime.size() <= 1) {
            return true;
        }
        if (const auto ownerIt = runnerDrainOwner.find(runner);
            ownerIt != runnerDrainOwner.end() && ownerIt->second.requestId == req.id) {
            return true;
        }
        const double otherCores = otherQueueCoresOnRunner(runner, req.queueName);
        const double clusterCredit = [&]() {
            const auto it = queueVRuntime.find(req.queueName);
            return it != queueVRuntime.end() ? (fairVClock - it->second) : 0.0;
        }();
        if (otherCores <= 1e-6) {
            if (!otherQueueWantsRunner(runner, req.queueName) || clusterCredit >= -1e-6) {
                return true;
            }
        }
        const auto now = currentNow();
        double drainSeconds = 10.0;
        if (candidateRes) {
            const double raw = std::chrono::duration<double>(candidateRes->start - now).count();
            drainSeconds = raw > 0.0 ? std::min(raw, 60.0) : 10.0;
        }
        const double effectiveOtherCores =
            otherCores > 1e-6 ? otherCores : std::max(1.0, queueCpu(req.queueName, sampled));
        const double requiredCredit = 0.5 * drainSeconds * effectiveOtherCores;
        if (clusterCredit + 1e-6 >= requiredCredit) {
            return true;
        }
        const bool boundToRunner = (req.home && *req.home == runner) ||
            std::any_of(req.queue.begin(), req.queue.end(), [&](const QueueItem& item) {
                return itemNeedsNonHomeRunner(req, runner, item);
            });
        if (boundToRunner) {
            if (const auto rMapIt = runnerQueueVRuntime.find(runner); rMapIt != runnerQueueVRuntime.end()) {
                if (const auto cIt = rMapIt->second.find(req.queueName); cIt != rMapIt->second.end()) {
                    const double rVClock = runnerFairVClock.count(runner) ? runnerFairVClock.at(runner) : 0.0;
                    const double runnerCredit = rVClock - cIt->second;
                    if (runnerCredit + 1e-6 >= 2.0 * requiredCredit) {
                        return true;
                    }
                }
            }
        }
        double totalClusterCpu = 0.0;
        for (const auto& [c, vr] : queueVRuntime) {
            static_cast<void>(vr);
            totalClusterCpu += queueCpu(c, sampled);
        }
        const double ownClusterCpu = queueCpu(req.queueName, sampled);
        const double clusterRate =
            (totalClusterCpu / static_cast<double>(queueVRuntime.size())) - ownClusterCpu;
        double waitSec = std::numeric_limits<double>::infinity();
        if (clusterRate > 1e-6) {
            waitSec = std::min(waitSec, std::max(0.25, (requiredCredit - clusterCredit) / clusterRate));
        }
        if (boundToRunner && otherCores > 1e-6) {
            const auto rMapIt = runnerQueueVRuntime.find(runner);
            const std::size_t rCount =
                (rMapIt != runnerQueueVRuntime.end() && !rMapIt->second.empty()) ? rMapIt->second.size() : 2;
            const double rVClock = runnerFairVClock.count(runner) ? runnerFairVClock.at(runner) : 0.0;
            const double runnerCredit = (rMapIt != runnerQueueVRuntime.end() && rMapIt->second.count(req.queueName))
                ? (rVClock - rMapIt->second.at(req.queueName))
                : 0.0;
            const double runnerRate = otherCores / static_cast<double>(rCount);
            if (runnerRate > 1e-6) {
                waitSec = std::min(waitSec, std::max(0.25, (2.0 * requiredCredit - runnerCredit) / runnerRate));
            }
        }
        if (std::isfinite(waitSec)) {
            const auto wakeAt = now + std::chrono::duration_cast<Clock::duration>(
                                          std::chrono::duration<double>(std::min(waitSec, 60.0)));
            if (!nextQueueDrainCheckAt || wakeAt < *nextQueueDrainCheckAt) {
                nextQueueDrainCheckAt = wakeAt;
            }
        }
        return false;
    };

    const auto markQueueFairnessWait = [](std::deque<QueueItem>& queue, const std::string& runner) {
        const auto decidedAt = std::chrono::system_clock::now();
        for (auto& item : queue) {
            const auto it = item.waitReasons.find(runner);
            if (it == item.waitReasons.end()) {
                continue;
            }
            const auto& code = it->second.code;
            if (code == "cpu" || code == "memory" || code == "memory_reserved" || code == "cpu_and_memory" ||
                code == "cpu_and_memory_reserved" || code == "disk" || code == "exclusive") {
                it->second = {
                    "saving queue fairness credit before draining " + runner, decidedAt, "queue_fairness", {}, runner};
            }
        }
    };

    // Used to avoid launching duplicate proof-reusable non-build jobs while another request (or a detached
    // pre-merge tail) is already computing the exact same proof.
    auto inFlightProofKeys = this->inFlightProofKeys();

    // Active request currently preparing a workspace on a runner with an open slot, preventing
    // lower-ranked requests in its queue (or queues further ahead in fair share) from snatching the slot.
    std::map<std::string, std::uint64_t> runnerPrepOwner;

    const auto pass = [&](bool helping) {
        std::map<std::string, double> queueUse;
        std::map<std::string, const Request*> queueTopRequest;
        for (const auto& entry : active) {
            queueUse.emplace(entry.request->queueName, queueCpu(entry.request->queueName, sampled));
            if (!entry.request->queue.empty()) {
                queueTopRequest.try_emplace(entry.request->queueName, entry.request.get());
            }
        }
        const auto liveUseFor = [&](const std::string& queueName) -> double {
            const auto it = queueUse.find(queueName);
            return it != queueUse.end() ? it->second : 0.0;
        };
        const auto scoreFor = [&](const std::string& queueName) -> double {
            return queueFairScore(queueName, liveUseFor(queueName));
        };
        const auto outranksForPrep = [&](const Request& left, const Request& right) -> bool {
            if (left.queueName == right.queueName) {
                return ranksBefore(left, right);
            }
            const double leftScore = scoreFor(left.queueName);
            const double rightScore = scoreFor(right.queueName);
            if (std::abs(leftScore - rightScore) > 1e-9) {
                return leftScore < rightScore;
            }
            return ranksBefore(left, right);
        };
        const auto before = starts;

        const auto tryStartOne = [&](ActiveRequest& entry, const std::string& runner) -> bool {
            auto& request = *entry.request;
            if (!isRunnerEligibleFor(request, runner)) {
                return false;
            }
            auto& queue = request.queue;
            const auto setQueueWaitReason = [&](std::string reason, std::string code, std::string target = {}) {
                const auto decidedAt = std::chrono::system_clock::now();
                for (auto& item : queue) {
                    item.waitReasons[runner] = {reason, decidedAt, code, {}, target};
                }
            };
            if (const auto prepOwnerIt = runnerPrepOwner.find(runner);
                prepOwnerIt != runnerPrepOwner.end() && prepOwnerIt->second != request.id) {
                const auto ownerReqIt = requests.find(prepOwnerIt->second);
                if (ownerReqIt != requests.end() && outranksForPrep(*ownerReqIt->second, request)) {
                    setQueueWaitReason("held while a higher-priority request prepares its workspace on " + runner,
                                       "preparing_workspace", runner);
                    return false;
                }
            }
            const bool requiredNonHome = request.home && *request.home != runner &&
                std::any_of(queue.begin(), queue.end(), [&](const QueueItem& item) {
                    return itemNeedsNonHomeRunner(request, runner, item);
                });
            // When a home job waits for CPU/memory on an otherwise unreserved runner, do not let another
            // request's helping jobs jump ahead of it (nor overwrite a required non-home runner's own wait).
            if (helping && !requiredNonHome && homeWaitingForResources.count(runner) && !reservations[runner]) {
                setQueueWaitReason("held for a home job waiting for CPU or memory on " + runner, "home");
                return false;
            }
            const auto disk = selectDiskForRunner(entry, runner, activeRuns);
            if (!disk) {
                return false;
            }
            const bool requiredOnRunner = !request.home || requiredNonHome;
            const bool soleHomeCandidate = !request.home &&
                std::any_of(queue.begin(), queue.end(), [&](const QueueItem& item) {
                    return canRunnerExecuteItem(request, runner, item) &&
                        !hasOtherEligibleRunner(request, runner, item);
                });
            const auto protectRunnerDuringPrep = [&]() {
                if (!helping || requiredOnRunner) {
                    const bool protectRunner = (request.home && *request.home == runner) || soleHomeCandidate ||
                        requiredNonHome || !request.home;
                    if (protectRunner) {
                        homeWaitingForResources.insert(runner);
                        const auto existing = runnerPrepOwner.find(runner);
                        bool takeOwnership = (existing == runnerPrepOwner.end());
                        if (!takeOwnership && existing->second != request.id) {
                            const auto curIt = requests.find(existing->second);
                            takeOwnership = (curIt == requests.end() || outranksForPrep(request, *curIt->second));
                        }
                        if (takeOwnership) {
                            runnerPrepOwner[runner] = request.id;
                        }
                    }
                }
            };
            const auto lastFinished = lastFinishedFor(runner);
            if (request.workspaces.count(runner) == 0) {
                const bool useAsyncPrep = !hooks.simulated && !hooks.prepareWorkspace;
                const bool prepInFlight = workspacePrepThreads.count({request.id, runner}) != 0 ||
                    simulatedWorkspacePrepsForTest.count({request.id, runner}) != 0;
                if (prepInFlight) {
                    // Distinguish active slot-ready prep (protect runner so lower-ranked requests cannot snatch
                    // the open slot) from background pre-warming while runner is still busy (keep normal backfill).
                    auto probe = queue;
                    auto probeReservation = reservations[runner];
                    CpuWait probeWait;
                    bool probeWaiting = false;
                    if (!scheduler.determineLaunchTargets(probe, request.completed, activeRuns, disk->filesystem,
                                                          runner, &probeWait, &probeReservation, 1, &probeWaiting,
                                                          lastFinished, currentNow(), request.id, &request.testCases,
                                                          &usableRunners, request.hostRequirementsHash,
                                                          &inFlightProofKeys)
                             .empty()) {
                        protectRunnerDuringPrep();
                    } else {
                        recordCpuWait(runner, probeWait);
                        if (!helping || requiredOnRunner) {
                            const bool protectRunner = (request.home && *request.home == runner) ||
                                soleHomeCandidate || requiredNonHome;
                            if (protectRunner && canQueueDrainRunner(request, runner, probeReservation)) {
                                if (probeWaiting) {
                                    homeWaitingForResources.insert(runner);
                                }
                                if (probeReservation && !reservations[runner]) {
                                    reservations[runner] = probeReservation;
                                }
                            }
                        }
                    }
                    setQueueWaitReason("preparing workspace on " + runner, "preparing_workspace", runner);
                    return false;
                }
                if (useAsyncPrep || !simulatedWorkspacePrepsForTest.empty()) {
                    // Preserve remote-first home selection: do not kick off a lower-preference runner while
                    // this homeless request already has a preferred runner's workspace preparing.
                    if (!request.home && hasWorkspacePrepFor(request.id)) {
                        const auto prepRunners = preparingRunnersFor(request.id);
                        const std::string target = prepRunners.empty() ? runner : prepRunners.front();
                        setQueueWaitReason("preparing workspace on " + target, "preparing_workspace", target);
                        return false;
                    }
                }
                auto probe = queue;
                auto probeReservation = reservations[runner];
                CpuWait probeWait;
                bool probeWaiting = false;
                const bool protectRunnerDry = (request.home && *request.home == runner) || soleHomeCandidate ||
                    requiredNonHome;
                bool dryEmpty = scheduler.determineLaunchTargets(
                    probe, request.completed, activeRuns, disk->filesystem, runner, &probeWait, &probeReservation, 1,
                    &probeWaiting, lastFinished, currentNow(), request.id, &request.testCases, &usableRunners,
                    request.hostRequirementsHash, &inFlightProofKeys).empty();
                bool deferredByFairness = false;
                if (dryEmpty && !reservations[runner] && probeReservation && (!helping || requiredOnRunner) &&
                    protectRunnerDry && !canQueueDrainRunner(request, runner, probeReservation)) {
                    // Queue lacks drain credit on `runner`: do not let this request's own large job block
                    // smaller jobs in its queue via an ungranted reservation (or leak a phantom `backfill` code).
                    probe = queue;
                    CpuWait retryWait;
                    bool retryWaiting = false;
                    dryEmpty = scheduler.determineLaunchTargets(
                        probe, request.completed, activeRuns, disk->filesystem, runner, &retryWait, nullptr, 1,
                        &retryWaiting, lastFinished, currentNow(), request.id, &request.testCases, &usableRunners,
                        request.hostRequirementsHash, &inFlightProofKeys, /*allowNewReservation=*/false).empty();
                    probeWait.merge(retryWait);
                    probeWaiting = probeWaiting || retryWaiting;
                    deferredByFairness = dryEmpty;
                }
                if (dryEmpty) {
                    recordCpuWait(runner, probeWait);
                    if (!deferredByFairness && (!helping || requiredOnRunner)) {
                        const bool canDrain = !protectRunnerDry || canQueueDrainRunner(request, runner, probeReservation);
                        if (probeWaiting) {
                            if (protectRunnerDry && canDrain) {
                                homeWaitingForResources.insert(runner);
                                // Pre-warm the workspace in the background while waiting for resources on our
                                // target/home/drain runner — only when that runner actually has active pool work.
                                const auto runnerRunsIt = activeRuns.find(runner);
                                const bool runnerBusyWithPoolWork =
                                    (runnerRunsIt != activeRuns.end() && !runnerRunsIt->second.empty());
                                const auto drainIt = runnerDrainOwner.find(runner);
                                const bool ownedDrain =
                                    (drainIt != runnerDrainOwner.end() && drainIt->second.requestId == request.id);
                                if (useAsyncPrep && runnerBusyWithPoolWork && (protectRunnerDry || ownedDrain)) {
                                    launchWorkspacePrepAsync(request, runner, *disk, helping);
                                }
                            } else if (protectRunnerDry && !canDrain) {
                                deferredByFairness = true;
                            }
                        }
                        if (probeReservation && !reservations[runner] && protectRunnerDry && canDrain) {
                            reservations[runner] = probeReservation;
                        }
                    }
                    for (std::size_t p = 0, q = 0; p < probe.size() && q < queue.size(); ++q) {
                        if (queue[q].jobKey == probe[p].jobKey && queue[q].onlyOn == probe[p].onlyOn) {
                            if (const auto found = probe[p].waitReasons.find(runner);
                                found != probe[p].waitReasons.end()) {
                                queue[q].waitReasons[runner] = found->second;
                            }
                            ++p;
                        }
                    }
                    if (deferredByFairness) {
                        markQueueFairnessWait(queue, runner);
                    }
                    return false;
                }
                if (useAsyncPrep) {
                    protectRunnerDuringPrep();
                    launchWorkspacePrepAsync(request, runner, *disk, helping);
                    setQueueWaitReason("preparing workspace on " + runner, "preparing_workspace", runner);
                    return false;
                }
                try {
                    workspaceOn(entry, runner, *disk);
                } catch (const std::exception& error) {
                    handleWorkspacePrepFailure(request, runner, helping, error.what(), usableRunners);
                    return false;
                }
            }
            std::unordered_set<std::string> leftQueue;
            for (const auto& item : queue) {
                leftQueue.insert(item.effectiveId());
            }
            CpuWait requestWait;
            bool requestWaitingForResources = false;
            const bool protectRunner = (request.home && *request.home == runner) || soleHomeCandidate ||
                requiredNonHome;
            auto candidateReservation = reservations[runner];
            auto decisions = scheduler.determineLaunchTargets(queue, request.completed, activeRuns,
                                                              disk->filesystem, runner, &requestWait,
                                                              &candidateReservation, 1,
                                                              &requestWaitingForResources, lastFinished,
                                                              currentNow(), request.id, &request.testCases,
                                                              &usableRunners, request.hostRequirementsHash,
                                                              &inFlightProofKeys);
            bool canDrainThisRunner = true;
            if ((!helping || requiredOnRunner) && protectRunner) {
                canDrainThisRunner = canQueueDrainRunner(request, runner, candidateReservation);
            }
            if (decisions.empty() && !reservations[runner] && candidateReservation && (!helping || requiredOnRunner) &&
                protectRunner && !canDrainThisRunner) {
                CpuWait retryWait;
                bool retryWaiting = false;
                decisions = scheduler.determineLaunchTargets(
                    queue, request.completed, activeRuns, disk->filesystem, runner, &retryWait, nullptr, 1,
                    &retryWaiting, lastFinished, currentNow(), request.id, &request.testCases, &usableRunners,
                    request.hostRequirementsHash, &inFlightProofKeys, /*allowNewReservation=*/false);
                requestWait.merge(retryWait);
                requestWaitingForResources = requestWaitingForResources || retryWaiting;
            }
            // What left the queue without a decision to start it was proven by an existing proof.
            for (const auto& item : queue) {
                leftQueue.erase(item.effectiveId());
            }
            for (const auto& decision : decisions) {
                leftQueue.erase(decision.effectiveId());
            }
            for (const auto& id : leftQueue) {
                request.jobs.at(id).state = JobState::Proven;
            }
            recordCpuWait(runner, requestWait);
            if ((!helping || requiredOnRunner) && protectRunner) {
                if (canDrainThisRunner) {
                    if (candidateReservation && !reservations[runner]) {
                        reservations[runner] = candidateReservation;
                    }
                    if (requestWaitingForResources) {
                        homeWaitingForResources.insert(runner);
                    }
                } else if (decisions.empty() && requestWaitingForResources) {
                    markQueueFairnessWait(queue, runner);
                }
            }
            if (decisions.empty()) {
                return false;
            }
            if (!request.home) {
                request.home = runner;
                report(request, "Runs on " + runner);
            }
            auto& decision = decisions.front();
            if (decision.run.exclusive) {
                exclusiveStartedOn.insert(decision.runnerId);
            }
            queueUse[request.queueName] += decision.run.estimate.cpu_avg;
            activeRuns[decision.runnerId].push_back(decision.run);
            if (!decision.extra && decision.recordProof && decision.onlyTests.empty() &&
                decision.focusTests.empty()) {
                inFlightProofKeys.insert(decision.run.jobKey);
            }
            start(entry.request, std::move(decision), queue.size());
            ++starts;
            return true;
        };

        // Prevents starvation of stalled requests (e.g. full-machine or exclusive no-history jobs)
        // with cross-queue fairness: prunes stale drain owners, lets an existing owner (or
        // higher-ranked same-queue request) claim the drained runner first, and otherwise assigns
        // drain ownership in (scoreFor, ranksBefore) order when the queue has sufficient drain
        // credit.
        if (!helping) {
            const auto earliestActiveEndFor = [&](const std::string& runner, Clock::time_point now) -> Clock::time_point {
                const auto it = activeRuns.find(runner);
                if (it == activeRuns.end() || it->second.empty()) {
                    return now;
                }
                Clock::time_point minEnd = Clock::time_point::max();
                for (const auto& run : it->second) {
                    if (!run.expectedEnd) {
                        return now;
                    }
                    const auto eff = std::max(now, *run.expectedEnd);
                    if (eff < minEnd) {
                        minEnd = eff;
                    }
                }
                return minEnd == Clock::time_point::max() ? now : minEnd;
            };
            const auto applyMonotonicDrainReservation = [&](const std::string& runner, std::uint64_t ownerId,
                                                            BackfillReservation& res) {
                const auto now = currentNow();
                const auto existing = runnerDrainOwner.find(runner);
                if (existing != runnerDrainOwner.end() && existing->second.requestId == ownerId &&
                    existing->second.hasDeadline) {
                    if (res.start < existing->second.reservedUntil) {
                        existing->second.reservedUntil = res.start;
                    }
                    const auto deadline = existing->second.reservedUntil;
                    if (deadline <= now || res.start > deadline) {
                        const auto minEnd = earliestActiveEndFor(runner, now);
                        const auto targetStart = (deadline <= now) ? minEnd : std::max(minEnd, deadline);
                        if (targetStart < res.start) {
                            res.start = targetStart;
                        }
                        // The owner's monotonic deadline was reached or a newer/bursting run pushed the forecast
                        // past it: enforce strict drain beyond `res.start` (zero spare) while still permitting
                        // short jobs finishing strictly before `minEnd` (preserving work conservation).
                        res.spareCpu = 0.0;
                        res.spareRam = 0;
                        res.sparePeak = 0;
                    }
                } else {
                    runnerDrainOwner[runner] = {ownerId, res.start, true};
                }
            };
            for (auto it = runnerDrainOwner.begin(); it != runnerDrainOwner.end();) {
                const auto& runner = it->first;
                const auto ownerId = it->second.requestId;
                const auto activeIt = std::find_if(active.begin(), active.end(), [&](const ActiveRequest& e) {
                    return e.request->id == ownerId;
                });
                if (activeIt == active.end() || slices.count(runner) == 0 || !isRunnerAcceptingWork(runner) ||
                    activeIt->request->queue.empty() || hasRunsOn(*activeIt->request, runner) ||
                    activeIt->request->excludedRunners.count(runner) != 0) {
                    it = runnerDrainOwner.erase(it);
                } else {
                    ++it;
                }
            }
            std::vector<ActiveRequest*> drainOrder;
            drainOrder.reserve(active.size());
            for (auto& entry : active) {
                if (!entry.request->queue.empty()) {
                    drainOrder.push_back(&entry);
                }
            }
            std::stable_sort(drainOrder.begin(), drainOrder.end(),
                             [&](const ActiveRequest* left, const ActiveRequest* right) {
                                 return outranksForPrep(*left->request, *right->request);
                             });
            for (auto* entryPtr : drainOrder) {
                auto& entry = *entryPtr;
                const auto& req = *entry.request;
                if (req.queue.empty()) {
                    continue;
                }
                std::vector<std::string> reserveTargets;
                const auto addTarget = [&](const std::string& addr) {
                    if (std::find(reserveTargets.begin(), reserveTargets.end(), addr) == reserveTargets.end()) {
                        reserveTargets.push_back(addr);
                    }
                };
                if (req.home) {
                    if (!hasRunsOn(req, *req.home)) {
                        addTarget(*req.home);
                    }
                    // Also include non-home runners that are strictly required for capability/localOnly
                    // or dependency-pinned queued items so a request with remote home is never starved on
                    // local for its localOnly/VM or helper-built jobs.
                    for (const auto& address : scheduler.runnerAddresses()) {
                        if (address == *req.home || hasRunsOn(req, address)) {
                            continue;
                        }
                        const bool neededHere = std::any_of(req.queue.begin(), req.queue.end(), [&](const QueueItem& item) {
                            return itemNeedsNonHomeRunner(req, address, item);
                        });
                        if (neededHere) {
                            addTarget(address);
                        }
                    }
                } else {
                    for (const auto& address : orderedHomelessRunners(req)) {
                        if (!hasRunsOn(req, address)) {
                            addTarget(address);
                        }
                    }
                }
                // For a homeless request, pick at most ONE best runner to reserve/drain (preferring one it already
                // owns, else earliest backfill start) so one exclusive job never drains an entire multi-runner fleet.
                struct PendingDrainChoice
                {
                    std::string runner;
                    BackfillReservation reservation;
                    bool probeWaiting = false;
                    bool alreadyOwned = false;
                };
                std::optional<PendingDrainChoice> bestHomeless;
                bool claimedHomeless = false;
                for (const auto& runner : reserveTargets) {
                    const bool alreadyReserved = reservations[runner].has_value();
                    if ((alreadyReserved && req.home) || !isRunnerEligibleFor(req, runner)) {
                        continue;
                    }
                    const auto ownerIt = runnerDrainOwner.find(runner);
                    bool canClaimDrained = false;
                    if (!alreadyReserved && ownerIt != runnerDrainOwner.end()) {
                        if (ownerIt->second.requestId == req.id) {
                            canClaimDrained = true;
                        } else if (const auto curIt = requests.find(ownerIt->second.requestId);
                                   curIt != requests.end() && curIt->second->queueName == req.queueName &&
                                   ranksBefore(req, *curIt->second)) {
                            canClaimDrained = true;
                        }
                    }
                    if (canClaimDrained) {
                        if (tryStartOne(entry, runner)) {
                            runnerDrainOwner.erase(runner);
                            claimedHomeless = true;
                            break;
                        }
                        if (reservations[runner]) {
                            applyMonotonicDrainReservation(runner, req.id, *reservations[runner]);
                            if (!req.home) {
                                claimedHomeless = true;
                                break;
                            }
                            continue;
                        }
                    }
                    const auto disk = selectDiskForRunner(entry, runner, activeRuns);
                    if (!disk) {
                        continue;
                    }
                    auto probe = req.queue;
                    auto probeReservation = reservations[runner];
                    CpuWait ignoredWait;
                    bool probeWaiting = false;
                    const auto decs = scheduler.determineLaunchTargets(
                        probe, req.completed, activeRuns, disk->filesystem, runner, &ignoredWait,
                        &probeReservation, 1, &probeWaiting, lastFinishedFor(runner), currentNow(), req.id,
                        &req.testCases, &usableRunners, req.hostRequirementsHash);
                    if (!decs.empty()) {
                        if (!req.home) {
                            // Homeless request can start immediately on `runner` (even via backfill inside an
                            // existing reservation); do not plant a phantom drain reservation on another runner.
                            bestHomeless.reset();
                            claimedHomeless = true;
                            break;
                        }
                        continue;
                    }
                    if (alreadyReserved) {
                        continue;
                    }
                    if (probeReservation) {
                        const bool alreadyOwned =
                            (ownerIt != runnerDrainOwner.end() && ownerIt->second.requestId == req.id);
                        if (!alreadyOwned && ownerIt != runnerDrainOwner.end()) {
                            const auto curIt = requests.find(ownerIt->second.requestId);
                            if (curIt != requests.end() &&
                                (curIt->second->queueName != req.queueName || !ranksBefore(req, *curIt->second))) {
                                continue;
                            }
                        }
                        if (!canQueueDrainRunner(req, runner, probeReservation)) {
                            continue;
                        }
                        if (!req.home) {
                            const bool better = !bestHomeless ||
                                (alreadyOwned && !bestHomeless->alreadyOwned) ||
                                (alreadyOwned == bestHomeless->alreadyOwned &&
                                 probeReservation->start < bestHomeless->reservation.start);
                            if (better) {
                                bestHomeless = PendingDrainChoice{runner, *probeReservation, probeWaiting, alreadyOwned};
                            }
                        } else {
                            reservations[runner] = probeReservation;
                            applyMonotonicDrainReservation(runner, req.id, *reservations[runner]);
                            if (probeWaiting) {
                                homeWaitingForResources.insert(runner);
                            }
                        }
                    }
                }
                if (!req.home && !claimedHomeless && bestHomeless) {
                    const auto& runner = bestHomeless->runner;
                    reservations[runner] = bestHomeless->reservation;
                    applyMonotonicDrainReservation(runner, req.id, *reservations[runner]);
                    if (bestHomeless->probeWaiting) {
                        homeWaitingForResources.insert(runner);
                    }
                }
            }
        }
        std::set<std::uint64_t> exhausted;
        std::set<std::string> exhaustedQueues;
        while (true) {
            std::optional<std::string> queueName;
            for (const auto& [name, use] : queueUse) {
                static_cast<void>(use);
                if (exhaustedQueues.count(name) != 0) {
                    continue;
                }
                if (!queueName) {
                    queueName = name;
                    continue;
                }
                const double curScore = scoreFor(name);
                const double bestScore = scoreFor(*queueName);
                if (curScore + 1e-9 < bestScore) {
                    queueName = name;
                } else if (std::abs(curScore - bestScore) <= 1e-9) {
                    const auto curTop = queueTopRequest.find(name);
                    const auto bestTop = queueTopRequest.find(*queueName);
                    if (curTop != queueTopRequest.end() &&
                        (bestTop == queueTopRequest.end() || ranksBefore(*curTop->second, *bestTop->second))) {
                        queueName = name;
                    }
                }
            }
            if (!queueName) {
                break;
            }
            bool started = false;
            for (auto& entry : active) {
                auto& request = *entry.request;
                if (request.queueName != *queueName || exhausted.count(request.id) || request.queue.empty()) {
                    continue;
                }
                // A request runs on its home machine. One without a home may start on any usable machine, the
                // others before this PC, and the machine of its first start becomes its home. Helping, a request
                // with a home may start on the other machines.
                std::vector<std::string> candidates;
                if (helping) {
                    if (request.home) {
                        for (const auto& address : scheduler.runnerAddresses()) {
                            if (address != *request.home &&
                                !std::any_of(request.queue.begin(), request.queue.end(), [&](const QueueItem& item) {
                                    return itemNeedsNonHomeRunner(request, address, item);
                                })) {
                                candidates.push_back(address);
                            }
                        }
                    }
                } else if (request.home) {
                    candidates.push_back(*request.home);
                    for (const auto& address : scheduler.runnerAddresses()) {
                        if (address != *request.home &&
                            std::any_of(request.queue.begin(), request.queue.end(), [&](const QueueItem& item) {
                                return itemNeedsNonHomeRunner(request, address, item);
                            })) {
                            candidates.push_back(address);
                        }
                    }
                } else {
                    candidates = orderedHomelessRunners(request);
                }
                for (const auto& runner : candidates) {
                    if (tryStartOne(entry, runner)) {
                        started = true;
                        break;
                    }
                    if (request.queue.empty()) {
                        break;
                    }
                }
                if (started) {
                    break;
                }
                exhausted.insert(request.id);
            }
            if (!started) {
                exhaustedQueues.insert(*queueName);
            }
        }
        return starts - before;
    };
    while (true) {
        reservations.clear();
        homeWaitingForResources.clear();
        pass(false);
        const std::size_t helperStarts = pass(true);
        // A pass that started the last unstarted job of another request may have freed early starts.
        if (helperStarts == 0 && !allowEarlyStarts()) {
            break;
        }
    }
    // Stages 3 and 4: a machine that still has room builds again a build that ran on another machine, so that it
    // can run the jobs waiting for its outputs.
    std::set<std::string> stalledExtraMachines;
    while (queueExtraBuild(activeRuns, reservations, homeWaitingForResources, stalledExtraMachines)) {
        const std::size_t extraStarts = pass(false) + pass(true);
        if (extraStarts == 0) {
            // Find any machine holding an unstarted extra build and skip it on the next iteration so other
            // machines can still queue their extra builds instead of aborting cluster-wide.
            bool addedSkip = false;
            for (const auto& entry : active) {
                for (const auto& item : entry.request->queue) {
                    if (item.onlyOn && stalledExtraMachines.insert(*item.onlyOn).second) {
                        addedSkip = true;
                    }
                }
            }
            if (!addedSkip) {
                break;
            }
        }
    }
    const std::chrono::duration<double, std::milli> elapsed = Clock::now() - decisionStart;
    if (!active.empty()) {
        std::cout << "Planned " << starts << " starts in " << elapsed.count() << " ms\n";
    }
    for (const auto& runner : exclusiveStartedOn) {
        cpuWaits.erase(runner);
    }
    plannedRuns = std::move(activeRuns);
}

void Service::recordExtraBuild(const Request& request, std::string_view event, const std::string& job,
                               const std::string& machine, bool onLuck, std::optional<double> waiting,
                               std::optional<double> worth, std::optional<double> duration)
{
    std::ostringstream row;
    row.imbue(std::locale::classic());
    row << std::fixed << std::setprecision(3)
        << std::chrono::duration_cast<std::chrono::milliseconds>(
               std::chrono::system_clock::now().time_since_epoch()).count()
        << ',' << request.id << ',' << event << ',' << job << ',' << machine << ',' << (onLuck ? 1 : 0);
    for (const auto& value : {waiting, worth, duration}) {
        row << ',';
        if (value) {
            row << *value;
        }
    }
    auto rowText = row.str();
    if (hooks.simulated) {
        try {
            appendRecord(config.extraBuildsPath.string(), rowText, extraBuildsHeader);
        } catch (const std::exception& error) {
            report(request, "Could not record the extra build of " + job + ": " + error.what(), true);
        }
    } else {
        const auto path = config.extraBuildsPath.string();
        persistenceTasks.enqueue([path, rowText = std::move(rowText), job]() {
            try {
                appendRecord(path, rowText, extraBuildsHeader);
            } catch (const std::exception& error) {
                std::cerr << "Could not record the extra build of " << job << ": " << error.what() << '\n';
            }
        });
    }
}

// Extra builds that no waiting job needs any more leave the queue; a running one is stopped when its request has
// nothing else left to do, so that it does not hold up the request's end. Neither changes the verdict.
void Service::dropUnneededExtraBuilds()
{
    for (auto& entry : active) {
        auto& request = *entry.request;
        auto& queue = request.queue;
        std::map<std::string, JobKeys> neededByMachine;
        const auto neededOn = [&](const std::string& machine) -> const JobKeys& {
            if (const auto cached = neededByMachine.find(machine); cached != neededByMachine.end()) {
                return cached->second;
            }
            auto& needed = neededByMachine[machine];
            const auto compIt = request.completed.find(machine);
            const auto hasBuilt = [&](const JobKey& key) {
                return compIt != request.completed.end() && compIt->second.count(key) != 0;
            };
            std::deque<const QueueItem*> worklist;
            JobKeys visited;
            for (const auto& item : queue) {
                if (item.onlyOn) {
                    continue;
                }
                worklist.push_back(&item);
                visited.insert(item.jobKey);
            }
            while (!worklist.empty()) {
                const auto* current = worklist.front();
                worklist.pop_front();
                for (const auto& dep : current->dependencies) {
                    if (dep.requirement != DependencyRequirement::LocalBuildOutput || hasBuilt(dep.jobKey)) {
                        continue;
                    }
                    needed.insert(dep.jobKey);
                    if (visited.insert(dep.jobKey).second) {
                        if (const auto* depItem = request.findSelectedByKey(dep.jobKey)) {
                            worklist.push_back(depItem);
                        }
                    }
                }
            }
            return needed;
        };
        queue.erase(std::remove_if(queue.begin(), queue.end(), [&](const QueueItem& item) {
            if (!item.onlyOn) {
                return false;
            }
            return neededOn(*item.onlyOn).count(item.jobKey) == 0;
        }), queue.end());
    }
    const auto idle = [&](const RunningJob& job) {
        const auto& request = *job.request;
        return job.decision.extra && !job.stopping &&
            std::all_of(request.queue.begin(), request.queue.end(),
                        [](const QueueItem& item) { return item.onlyOn.has_value(); }) &&
            std::none_of(running.begin(), running.end(), [&](const auto& other) {
                return other.second.request.get() == &request && !other.second.decision.extra;
            });
    };
    stopRuns(idle);
    const auto now = currentNow();
    for (auto& [id, job] : running) {
        static_cast<void>(id);
        if (idle(job)) {
            job.stopping = true;
            job.lastStopAt = now;
        }
    }
}

// Enqueues mandatory extra builds before planning so jobs with stranded/split LocalBuildOutput
// prerequisites participate in intra-queue priority, fairness, and drain reservations instead of
// starving behind lower-priority or newer jobs.
void Service::queueRequiredExtraBuilds(const ActiveRunsByRunner& activeRuns)
{
    const auto allRunners = scheduler.runnerAddresses();
    for (auto& entry : active) {
        auto& request = *entry.request;
        if (request.cancelRequested || request.stopAdmission) {
            continue;
        }
        std::vector<QueueItem> toPrepend;
        std::set<std::string> queuedExtraMachines;
        for (const auto& q : request.queue) {
            if (q.onlyOn) {
                queuedExtraMachines.insert(*q.onlyOn);
            }
        }
        for (const auto& item : request.queue) {
            if (item.onlyOn) {
                continue;
            }
            bool hasLocalDep = false;
            bool allLocalDepsDoneSomewhere = true;
            for (const auto& dep : item.dependencies) {
                if (dep.requirement != DependencyRequirement::LocalBuildOutput) {
                    continue;
                }
                hasLocalDep = true;
                const bool doneSomewhere = std::any_of(
                    request.completed.begin(), request.completed.end(),
                    [&](const auto& doneEntry) { return doneEntry.second.count(dep.jobKey) != 0; });
                if (!doneSomewhere) {
                    allLocalDepsDoneSomewhere = false;
                    break;
                }
            }
            if (!hasLocalDep || !allLocalDepsDoneSomewhere || anyRunnerHasAllLocalDeps(request, item, allRunners)) {
                continue;
            }
            bool alreadyInProgress = false;
            std::optional<std::string> bestRunner;
            std::size_t bestCompletedDeps = 0;
            bool bestIsHome = false;
            bool bestIsRemote = false;
            std::optional<QueueItem> bestBuild;
            for (const auto& machine : allRunners) {
                if (!isRunnerEligibleFor(request, machine)) {
                    continue;
                }
                const auto disk = selectDiskForRunner(entry, machine, activeRuns);
                if (!disk || !canRunnerExecuteItem(request, machine, item, &*disk)) {
                    continue;
                }
                const auto compIt = request.completed.find(machine);
                std::size_t completedDeps = 0;
                std::optional<QueueItem> candidateBuild;
                for (const auto& dep : item.dependencies) {
                    if (dep.requirement != DependencyRequirement::LocalBuildOutput) {
                        continue;
                    }
                    if (compIt != request.completed.end() && compIt->second.count(dep.jobKey) != 0) {
                        ++completedDeps;
                        continue;
                    }
                    JobKeys missingChain;
                    {
                        std::deque<JobKey> chainWork{dep.jobKey};
                        missingChain.insert(dep.jobKey);
                        while (!chainWork.empty()) {
                            const auto curKey = chainWork.front();
                            chainWork.pop_front();
                            const auto* curItem = request.findSelectedByKey(curKey);
                            if (!curItem) {
                                continue;
                            }
                            for (const auto& subDep : curItem->dependencies) {
                                if (subDep.requirement != DependencyRequirement::LocalBuildOutput) {
                                    continue;
                                }
                                if (compIt != request.completed.end() && compIt->second.count(subDep.jobKey) != 0) {
                                    continue;
                                }
                                if (missingChain.insert(subDep.jobKey).second) {
                                    chainWork.push_back(subDep.jobKey);
                                }
                            }
                        }
                    }
                    const bool depRunningHere = std::any_of(running.begin(), running.end(), [&](const auto& rEntry) {
                        return rEntry.second.request.get() == &request &&
                            rEntry.second.decision.runnerId == machine &&
                            missingChain.count(rEntry.second.decision.run.jobKey) != 0;
                    });
                    const bool depQueuedHere = std::any_of(request.queue.begin(), request.queue.end(), [&](const QueueItem& q) {
                        return q.onlyOn == machine && missingChain.count(q.jobKey) != 0;
                    });
                    if (depRunningHere || depQueuedHere) {
                        alreadyInProgress = true;
                        break;
                    }
                    if (!candidateBuild && queuedExtraMachines.count(machine) == 0) {
                        candidateBuild = extraBuildFor(request, machine, dep.jobKey);
                    }
                }
                if (alreadyInProgress) {
                    break;
                }
                if (!candidateBuild) {
                    continue;
                }
                const bool isHome = request.home && *request.home == machine;
                const bool isRemote = (machine != "local");
                const bool better = !bestRunner ||
                    completedDeps > bestCompletedDeps ||
                    (completedDeps == bestCompletedDeps && isHome && !bestIsHome) ||
                    (completedDeps == bestCompletedDeps && isHome == bestIsHome && isRemote && !bestIsRemote);
                if (better) {
                    bestRunner = machine;
                    bestCompletedDeps = completedDeps;
                    bestIsHome = isHome;
                    bestIsRemote = isRemote;
                    bestBuild = std::move(candidateBuild);
                }
            }
            if (alreadyInProgress || !bestRunner || !bestBuild) {
                continue;
            }
            bestBuild->onlyOn = *bestRunner;
            bestBuild->allowProofReuse = false;
            bestBuild->recordProof = false;
            const auto& durationRunner = request.home ? *request.home : *bestRunner;
            const double waitingSec = scheduler.expectedDuration(item.testCaseId, durationRunner).value_or(0.0);
            std::ostringstream line;
            line << std::fixed << std::setprecision(0) << "Queues " << bestBuild->testCaseId << " again for "
                 << *bestRunner << ": " << waitingSec << " s of waiting work behind it, required on " << *bestRunner;
            report(request, line.str());
            recordExtraBuild(request, "queued", bestBuild->testCaseId, *bestRunner, false, waitingSec, std::nullopt,
                             std::nullopt);
            queuedExtraMachines.insert(*bestRunner);
            toPrepend.push_back(std::move(*bestBuild));
        }
        for (auto it = toPrepend.rbegin(); it != toPrepend.rend(); ++it) {
            request.queue.push_front(std::move(*it));
        }
    }
}

// Queues one extra build (stages 3-4) for a machine with room, picking the missing prerequisite
// whose waiting work on the request's home minus its local rebuild duration yields the highest
// positive worth. If none has positive worth, queues the highest-waiting-work candidate
// speculatively unless the machine already has one.
bool Service::queueExtraBuild(const ActiveRunsByRunner& activeRuns,
                              std::map<std::string, std::optional<BackfillReservation>>& reservations,
                              const std::set<std::string>& homeWaitingForResources,
                              const std::set<std::string>& skippedMachines)
{
    struct Candidate
    {
        ActiveRequest* entry;
        QueueItem item;
        double waiting;
        double worth;
        std::string filesystem;
        bool required;
        bool allowOnLuck;
    };
    std::map<std::string, double> liveByQueue;
    for (const auto& [rid, rjob] : running) {
        static_cast<void>(rid);
        liveByQueue[rjob.request->queueName] += std::max(rjob.decision.run.estimate.cpu_floor, rjob.decision.run.estimate.cpu_avg);
    }
    const auto scoreForQueue = [&](const std::string& queueName) {
        const auto it = liveByQueue.find(queueName);
        return queueFairScore(queueName, it != liveByQueue.end() ? it->second : 0.0);
    };
    const auto allRunners = scheduler.runnerAddresses();
    for (const auto& machine : allRunners) {
        if (slices.count(machine) == 0 || !isRunnerAcceptingWork(machine) || skippedMachines.count(machine) != 0) {
            continue;
        }
        std::vector<Candidate> candidates;
        bool onLuck = std::any_of(running.begin(), running.end(), [&](const auto& entry) {
            return entry.second.decision.speculative && entry.second.decision.runnerId == machine;
        });
        for (auto& entry : active) {
            auto& request = *entry.request;
            onLuck = onLuck || std::any_of(request.queue.begin(), request.queue.end(), [&](const QueueItem& item) {
                return item.speculative && item.onlyOn == machine;
            });
            // One extra build waiting to start per request and machine. A request whose previous home dropped
            // (!request.home) may still have LocalBuildOutput prerequisites stranded across surviving runners,
            // so allow it here for required rebuilds.
            if (request.excludedRunners.count(machine) ||
                request.cancelRequested || request.stopAdmission ||
                std::any_of(request.queue.begin(), request.queue.end(),
                            [&](const QueueItem& item) { return item.onlyOn == machine; })) {
                continue;
            }
            const auto disk = selectDiskForRunner(entry, machine, activeRuns);
            if (!disk) {
                continue;
            }
            const auto& built = request.completed[machine];
            std::unordered_map<JobKey, double, JobKeyHash> waiting;
            std::unordered_map<JobKey, double, JobKeyHash> minOtherMissingRebuild;
            std::unordered_set<JobKey, JobKeyHash> allowOnLuckKeys;
            std::unordered_set<JobKey, JobKeyHash> requiredKeys;
            for (const auto& item : request.queue) {
                if (item.onlyOn || !canRunnerExecuteItem(request, machine, item, &*disk)) {
                    continue;
                }
                const auto& durationRunner = request.home ? *request.home : machine;
                const auto duration = scheduler.expectedDuration(item.testCaseId, durationRunner).value_or(0.0);
                // If all LocalBuildOutput prerequisites of item passed somewhere but no single
                // usable runner holds them all (e.g. split across runners after a loss/capability
                // mismatch), an extra build is mandatory even without local duration history.
                bool hasLocalDep = false;
                bool allLocalDepsDoneSomewhere = true;
                std::vector<JobKey> missingLocalDeps;
                for (const auto& dependency : item.dependencies) {
                    if (dependency.requirement != DependencyRequirement::LocalBuildOutput) {
                        continue;
                    }
                    hasLocalDep = true;
                    if (built.count(dependency.jobKey) == 0) {
                        missingLocalDeps.push_back(dependency.jobKey);
                    }
                    const bool doneSomewhere = std::any_of(
                        request.completed.begin(), request.completed.end(),
                        [&](const auto& doneEntry) { return doneEntry.second.count(dependency.jobKey) != 0; });
                    if (!doneSomewhere) {
                        allLocalDepsDoneSomewhere = false;
                    }
                }
                if (missingLocalDeps.empty()) {
                    continue;
                }
                const bool strandedAcrossRunners = hasLocalDep && allLocalDepsDoneSomewhere &&
                    !anyRunnerHasAllLocalDeps(request, item, allRunners);
                const bool mustRunHere = !hasOtherEligibleRunner(request, machine, item) || strandedAcrossRunners;
                // When a fan-in job (e.g. build-runtime) needs multiple missing LocalBuildOutput
                // builds on machine, include all sibling rebuild costs so speculative extra builds
                // do not chase short fan-in jobs whose home already holds their inputs.
                double totalMissingRebuild = 0.0;
                bool allMissingRebuildKnown = true;
                std::unordered_map<JobKey, double, JobKeyHash> missingRebuildDur;
                if (missingLocalDeps.size() > 1 && !mustRunHere) {
                    for (const auto& depKey : missingLocalDeps) {
                        const auto* sel = request.findSelectedByKey(depKey);
                        const auto est = sel ? scheduler.expectedDuration(sel->testCaseId, machine) : std::nullopt;
                        if (!est) {
                            allMissingRebuildKnown = false;
                        } else {
                            missingRebuildDur[depKey] = *est;
                            totalMissingRebuild += *est;
                        }
                    }
                }
                for (const auto& depKey : missingLocalDeps) {
                    waiting[depKey] += duration;
                    if (mustRunHere) {
                        requiredKeys.insert(depKey);
                        allowOnLuckKeys.insert(depKey);
                        minOtherMissingRebuild[depKey] = 0.0;
                    } else if (missingLocalDeps.size() == 1) {
                        allowOnLuckKeys.insert(depKey);
                        minOtherMissingRebuild[depKey] = 0.0;
                    } else {
                        const double selfEst =
                            missingRebuildDur.count(depKey) ? missingRebuildDur[depKey] : 0.0;
                        const double otherCost =
                            allMissingRebuildKnown ? std::max(0.0, totalMissingRebuild - selfEst)
                                                   : std::numeric_limits<double>::infinity();
                        const auto cur = minOtherMissingRebuild.find(depKey);
                        if (cur == minOtherMissingRebuild.end() || otherCost < cur->second) {
                            minOtherMissingRebuild[depKey] = otherCost;
                        }
                    }
                }
            }
            for (const auto& [key, work] : waiting) {
                const bool required = requiredKeys.count(key) != 0;
                if (!required && homeWaitingForResources.count(machine) && !reservations[machine]) {
                    continue;
                }
                if (!request.home && !required) {
                    continue;
                }
                auto build = extraBuildFor(request, machine, key);
                if (!build) {
                    continue;
                }
                // A build without history here would have to run alone on an idle machine; that is not help,
                // unless no other usable runner can execute the waiting job that needs its output.
                const auto rebuild = scheduler.expectedDuration(build->testCaseId, machine);
                if (!rebuild && !required) {
                    continue;
                }
                const double otherCost = required ? 0.0
                    : (minOtherMissingRebuild.count(key) ? minOtherMissingRebuild[key] : 0.0);
                const double worth = std::isinf(otherCost) ? -1.0 : (work - rebuild.value_or(0.0) - otherCost);
                build->onlyOn = machine;
                build->allowProofReuse = false;
                build->recordProof = false;
                candidates.push_back(
                    {&entry, std::move(*build), work, worth, disk->filesystem, required,
                     required || allowOnLuckKeys.count(key) != 0});
            }
        }
        const auto startsNow = [&](const Candidate& candidate, std::optional<BackfillReservation>* outRes = nullptr,
                                   CpuWait* outWait = nullptr) {
            std::deque<QueueItem> probe{candidate.item};
            auto reservation = reservations[machine];
            CpuWait probeWait;
            const bool ok = !scheduler.determineLaunchTargets(
                                probe, candidate.entry->request->completed, activeRuns, candidate.filesystem, machine,
                                &probeWait, &reservation, 1, nullptr, std::nullopt, currentNow(),
                                candidate.entry->request->id, &candidate.entry->request->testCases, nullptr,
                                candidate.entry->request->hostRequirementsHash)
                                 .empty();
            if (!ok) {
                if (outRes && reservation) {
                    *outRes = reservation;
                }
                if (outWait && probeWait.sampler) {
                    *outWait = probeWait;
                }
            }
            return ok;
        };
        std::sort(candidates.begin(), candidates.end(), [&](const Candidate& left, const Candidate& right) {
            if (left.required != right.required) {
                return left.required > right.required;
            }
            if (left.required && left.entry->request->id != right.entry->request->id) {
                if (left.entry->request->queueName != right.entry->request->queueName) {
                    const double ls = scoreForQueue(left.entry->request->queueName);
                    const double rs = scoreForQueue(right.entry->request->queueName);
                    if (std::abs(ls - rs) > 1e-9) {
                        return ls < rs;
                    }
                }
                return ranksBefore(*left.entry->request, *right.entry->request);
            }
            return left.worth > right.worth;
        });
        auto chosen = std::find_if(candidates.begin(), candidates.end(), [&](const Candidate& candidate) {
            std::optional<BackfillReservation> reqRes;
            CpuWait reqWait;
            if ((candidate.required || candidate.worth > 0) &&
                startsNow(candidate, candidate.required ? &reqRes : nullptr, candidate.required ? &reqWait : nullptr)) {
                return true;
            }
            if (candidate.required) {
                if (reqRes && !reservations[machine]) {
                    reservations[machine] = reqRes;
                }
                if (reqWait.sampler) {
                    cpuWaits[machine].merge(reqWait);
                }
            }
            return false;
        });
        if (chosen == candidates.end() && !onLuck && !reservations[machine] &&
            homeWaitingForResources.count(machine) == 0) {
            std::sort(candidates.begin(), candidates.end(), [](const Candidate& left, const Candidate& right) {
                return left.waiting > right.waiting;
            });
            chosen = std::find_if(candidates.begin(), candidates.end(),
                                  [&](const Candidate& c) { return c.allowOnLuck && startsNow(c); });
            if (chosen != candidates.end()) {
                chosen->item.speculative = true;
            }
        }
        if (chosen == candidates.end()) {
            continue;
        }
        auto& request = *chosen->entry->request;
        std::ostringstream line;
        line << std::fixed << std::setprecision(0) << "Queues " << chosen->item.testCaseId << " again for "
             << machine << ": " << chosen->waiting << " s of waiting work behind it"
             << (chosen->required ? ", required on " + machine :
                 chosen->item.speculative ? ", built there on luck" :
                                            ", worth " + std::to_string(std::lround(chosen->worth)) + " s");
        report(request, line.str());
        recordExtraBuild(request, "queued", chosen->item.testCaseId, machine, chosen->item.speculative,
                         chosen->waiting,
                         chosen->item.speculative ? std::nullopt : std::optional<double>(chosen->worth),
                         std::nullopt);
        // Its own build outputs are all on that machine, so it goes first.
        request.queue.push_front(std::move(chosen->item));
        return true;
    }
    return false;
}

// Finds a ready extra build on machine for key or recursively the first missing passed
// LocalBuildOutput prerequisite not already running/queued there. Searching all missing branches
// lets independent leaf prerequisites (e.g. build-runtime's 19 components) launch in parallel on an
// idle helper.
std::optional<QueueItem> findReadyExtraBuild(const Request& request, const std::string& machine, const JobKey& key,
                                             const JobKeys& runningOnMachine, const JobKeys& queuedOnMachine)
{
    static const JobKeys noBuilt;
    const auto builtIt = request.completed.find(machine);
    const auto& built = builtIt == request.completed.end() ? noBuilt : builtIt->second;
    const auto selectedWith = [&](const JobKey& jobKey) -> const QueueItem* {
        return request.findSelectedByKey(jobKey);
    };
    JobKeys normalQueued;
    for (const auto& item : request.queue) {
        if (!item.onlyOn) {
            normalQueued.insert(item.jobKey);
        }
    }
    const auto completedAnywhere = [&](const JobKey& jobKey) {
        return std::any_of(request.completed.begin(), request.completed.end(),
                           [&](const auto& entry) { return entry.second.count(jobKey) != 0; });
    };
    JobKeys checkedFeasible;
    const std::function<bool(const JobKey&)> feasible = [&](const JobKey& targetKey) -> bool {
        if (built.count(targetKey) != 0 || !checkedFeasible.insert(targetKey).second) {
            return true;
        }
        if (request.unsuccessful.count(targetKey) != 0) {
            return false;
        }
        const auto* build = selectedWith(targetKey);
        if (!build) {
            return false;
        }
        for (const auto& dep : build->dependencies) {
            if (dep.requirement == DependencyRequirement::LocalBuildOutput) {
                if (built.count(dep.jobKey) == 0 && !feasible(dep.jobKey)) {
                    return false;
                }
            } else if (dep.requirement == DependencyRequirement::Success &&
                       !completedAnywhere(dep.jobKey) && request.unsuccessful.count(dep.jobKey) != 0) {
                return false;
            }
        }
        return true;
    };
    if (!feasible(key)) {
        return std::nullopt;
    }
    JobKeys visited;
    const std::function<std::optional<QueueItem>(const JobKey&)> search =
        [&](const JobKey& targetKey) -> std::optional<QueueItem> {
        if (!visited.insert(targetKey).second || built.count(targetKey) != 0 ||
            runningOnMachine.count(targetKey) != 0 || queuedOnMachine.count(targetKey) != 0 ||
            normalQueued.count(targetKey) != 0) {
            return std::nullopt;
        }
        const auto* build = selectedWith(targetKey);
        if (!build) {
            return std::nullopt;
        }
        if (!completedAnywhere(build->jobKey)) {
            return std::nullopt;
        }
        bool hasMissingDep = false;
        for (const auto& dependency : build->dependencies) {
            if (dependency.requirement == DependencyRequirement::LocalBuildOutput &&
                built.count(dependency.jobKey) == 0) {
                hasMissingDep = true;
                if (auto ready = search(dependency.jobKey)) {
                    return ready;
                }
            }
        }
        if (hasMissingDep) {
            return std::nullopt;
        }
        return *build;
    };
    return search(key);
}

std::optional<QueueItem> Service::extraBuildFor(Request& request, const std::string& machine, const JobKey& key)
{
    JobKeys runningOnMachine;
    for (const auto& [runId, job] : running) {
        static_cast<void>(runId);
        if (job.request.get() == &request && job.decision.runnerId == machine) {
            runningOnMachine.insert(job.decision.run.jobKey);
        }
    }
    JobKeys queuedOnMachine;
    for (const auto& item : request.queue) {
        if (item.onlyOn == machine) {
            queuedOnMachine.insert(item.jobKey);
        }
    }
    return findReadyExtraBuild(request, machine, key, runningOnMachine, queuedOnMachine);
}

void Service::start(const std::shared_ptr<Request>& request, Decision decision, std::size_t queued)
{
    auto& job = running.try_emplace(decision.run.id).first->second;
    job.decision = std::move(decision);
    job.request = request;
    job.startedAt = currentNow();
    job.startSequence = ++runStarts;
    const auto& runner = job.decision.runnerId;
    auto workspace = request->workspaces.at(runner);
    const auto* slice = slices.at(runner).get();
    // An extra build leaves the job as it is: it passed already.
    const auto& occId = job.decision.effectiveId();
    if (!job.decision.extra) {
        auto& requestJob = request->jobs.at(occId);
        requestJob.state = JobState::Running;
        requestJob.runId = job.decision.run.id;
        requestJob.runner = runner;
        requestJob.log = workspace->logs() / (job.decision.run.id + ".log");
        clearJobRunArtifacts(requestJob);
        // The first build of a group to start places the group on this machine for every build in that group
        // that this machine can actually run (including its transitive LocalBuildOutput dependencies).
        const auto group = request->selected.at(occId).buildGroup;
        if (group != 0 && request->groupMachines.emplace(group, runner).second) {
            for (auto& item : request->queue) {
                if (item.buildGroup == group && canRunnerExecuteItem(*request, runner, item)) {
                    item.groupOn = runner;
                }
            }
        }
    }
    // Copies, because the scheduler's history and the request's workspace change while the run goes on: the
    // definition is the request's own, the history (which sizes the run's scratch space) the scheduler's.
    auto testCase = request->testCases.at(job.decision.run.jobId);
    if (testCase.adHoc && !testCase.historyKey.empty() && scheduler.history()) {
        testCase.pastRuns = scheduler.history()->copyJobRuns(testCase.historyKey);
    } else {
        testCase.pastRuns = scheduler.getTestCases().at(job.decision.run.jobId).pastRuns;
    }
    try {
        if (hooks.startRun) {
            hooks.startRun(*request, job.decision, testCase);
        } else {
            const auto runTimeLimit = testCase.timeLimitSeconds > 0
                ? std::chrono::seconds(testCase.timeLimitSeconds)
                : config.runTimeLimit;
            const auto vmArtifactRetention = config.vmArtifactRetentionPolicy();
            const auto jobMemoryLimit = config.jobMemoryLimitBytes;
            const auto stateDir = config.stateDir;
            const auto requestId = request->id;
            const auto occIdCopy = occId;
            const bool isExtra = job.decision.extra;
            const auto cancelFlag = job.cancelFlag;
            const auto liveTelemetry = job.live;
            job.worker = std::thread([this, &job, slice, testCase = std::move(testCase),
                                      workspace = std::move(workspace), runTimeLimit, vmArtifactRetention,
                                      jobMemoryLimit, stateDir, requestId, occIdCopy, isExtra, cancelFlag,
                                      liveTelemetry] {
                const auto runner = job.decision.runnerId;
                const auto runId = job.decision.run.id;
                auto result = executeRun(job.decision, testCase, *workspace, *slice, runTimeLimit,
                                         [this, runner, runId]() -> std::optional<RunUsage> {
                    const auto sample = scheduler.resources(runner);
                    if (!sample) {
                        return std::nullopt;
                    }
                    const auto found = sample->countedUsage.find(runId);
                    return found == sample->countedUsage.end() ? std::nullopt : std::optional<RunUsage>(found->second);
                }, vmArtifactRetention, jobMemoryLimit, cancelFlag, liveTelemetry);
                if (!isExtra && result.failedRemoteLog.has_value() && !result.failedRemoteLog->empty()) {
                    try {
                        const auto localPath = remoteLogMirrorPath(stateDir, requestId, occIdCopy, runId);
                        if (writePrivateLogAtomic(localPath, *result.failedRemoteLog)) {
                            result.localLog = localPath;
                        }
                    } catch (const std::exception&) {
                    }
                    result.failedRemoteLog.reset();
                }
                {
                    const std::lock_guard lock(wakeup->mutex);
                    results.push_back(std::move(result));
                }
                wakeup->changed.notify_one();
            });
        }
        const auto what = job.decision.extra ?
            std::string(job.decision.speculative ? "Building on luck " : "Building again ") +
                job.decision.run.jobId + " for the jobs waiting for it on " + runner :
            "Starting " + occId + " on " + runner;
        nlohmann::json startedEvent{{"event", "job_started"},
                                    {"job", occId},
                                    {"base_job", job.decision.run.jobId},
                                    {"runner", runner},
                                    {"extra", job.decision.extra}};
        if (job.decision.early) {
            startedEvent["early"] = true;
        }
        reportEvent(*request, what + (job.decision.early ? " early, as nothing else is queued" : "") + " (" +
                                  job.decision.run.disk + ", " + job.decision.run.systemdName + "), " +
                                  std::to_string(queued) + " still queued",
                    std::move(startedEvent));
    } catch (const std::system_error& error) {
        const std::lock_guard lock(wakeup->mutex);
        results.push_back({job.decision.run.id, 1, false, 0, error.what()});
    }
}

void Service::stopRuns(const std::function<bool(const RunningJob&)>& matches) noexcept
{
    for (auto& [id, job] : running) {
        static_cast<void>(id);
        if ((!matches || matches(job)) && job.cancelFlag) {
            job.cancelFlag->store(true, std::memory_order_relaxed);
        }
    }
    if (hooks.stopRun) {
        std::vector<std::pair<std::string, std::string>> toStop;
        for (const auto& [id, job] : running) {
            if (!matches || matches(job)) {
                toStop.emplace_back(job.decision.runnerId, id);
            }
        }
        for (const auto& [runner, runId] : toStop) {
            try {
                hooks.stopRun(runner, runId);
            } catch (const std::exception&) {
            }
        }
        return;
    }
    if (hooks.simulated) {
        return;
    }
    std::map<std::string, std::vector<std::string>> units;
    for (const auto& [id, job] : running) {
        if (!matches || matches(job)) {
            units[job.decision.runnerId].push_back(job.decision.run.systemdName);
        }
    }
    for (const auto& [runner, names] : units) {
        auto& slotPtr = stopSlots[runner];
        if (!slotPtr) {
            slotPtr = std::make_unique<StopSlot>();
        }
        auto* slot = slotPtr.get();
        {
            const std::lock_guard lock(slot->mutex);
            if (slot->stopping) {
                continue;
            }
            for (const auto& name : names) {
                slot->pendingUnits.insert(name);
            }
            if (!slot->worker.joinable()) {
                slot->worker = std::thread([runner, slot] {
                    while (true) {
                        std::vector<std::string> batch;
                        {
                            std::unique_lock qlock(slot->mutex);
                            slot->cv.wait(qlock, [slot] { return slot->stopping || !slot->pendingUnits.empty(); });
                            if (slot->stopping && slot->pendingUnits.empty()) {
                                return;
                            }
                            batch.assign(slot->pendingUnits.begin(), slot->pendingUnits.end());
                            slot->pendingUnits.clear();
                        }
                        if (batch.empty()) {
                            continue;
                        }
                        try {
                            std::vector<std::string> stop{"systemctl", "--user", "--no-block", "stop"};
                            stop.insert(stop.end(), batch.begin(), batch.end());
                            const auto stopped = runOn(Host(runner), Host::userSystemd(stop), {}, 10);
                            if (stopped.status != 0) {
                                std::cerr << "Could not stop the running jobs on " << runner << ": "
                                          << stopped.said() << '\n';
                            }
                        } catch (const std::exception& error) {
                            std::cerr << "Could not stop the running jobs on " << runner << ": "
                                      << error.what() << '\n';
                        } catch (...) {
                        }
                    }
                });
            }
        }
        slot->cv.notify_one();
    }
}

nlohmann::json Service::handleReadOnlyProofQuery(const std::string& name, const nlohmann::json& message) const
{
    const auto byKey = [&](const char* field, const auto& answerOne) -> nlohmann::json {
        if (hasJsonValue(message, "keys")) {
            if (!message["keys"].is_array()) {
                return errorReply("Field 'keys' must be a JSON array");
            }
            auto out = nlohmann::json::object();
            for (const auto& entry : message["keys"]) {
                const auto key = entry.get<std::string>();
                if (!ProofStore::isHexKey(key)) {
                    return errorReply("Invalid proof key: " + key);
                }
                out[key] = answerOne(key);
            }
            return {{"done", true}, {field, std::move(out)}};
        }
        const auto key = message.at("key").get<std::string>();
        if (!ProofStore::isHexKey(key)) {
            return errorReply("Invalid proof key: " + key);
        }
        return {{"done", true}, {"key", key}, {field, answerOne(key)}};
    };
    if (name == "proof-status") {
        return byKey("proven", [&](const std::string& key) { return holdsProof(key); });
    }
    if (name == "flake-status") {
        // The passing runs held of each flake key; `ProofStore::flakeRequiredRuns` of them prove it.
        return byKey("passes", [&](const std::string& key) { return flakeProofs.count(key); });
    }
    if (name == "repository-acceptance") {
        const auto seeddesk = message.at("seeddesk").get<std::string>();
        const auto repository = message.at("repository").get<std::string>();
        const auto commit = message.at("commit").get<std::string>();
        if (const auto refusal = ProofStore::acceptanceRefusal(seeddesk, repository, commit)) {
            return errorReply(*refusal);
        }
        auto accepted = nlohmann::json::array();
        for (const auto& app : message.value("apps", nlohmann::json::array())) {
            const auto named = app.get<std::string>();
            if (holdsProof(ProofStore::acceptanceKey(seeddesk, repository, commit, named))) {
                accepted.push_back(named);
            }
        }
        return {{"done", true}, {"accepted_apps", std::move(accepted)}};
    }
    if (name == "first-build") {
        const auto repository = message.at("repository").get<std::string>();
        const auto commit = message.at("commit").get<std::string>();
        auto rec = proofStore.readFirstBuild(repository, commit);
        return {{"done", true}, {"recorded", rec.has_value()},
                {"record", rec ? std::move(*rec) : nlohmann::json(nullptr)}};
    }
    return errorReply("Unknown proof query " + name);
}

nlohmann::json Service::handleAdminAcceptRepository(const nlohmann::json& message)
{
    const auto seeddesk = message.at("seeddesk").get<std::string>();
    const auto repository = message.at("repository").get<std::string>();
    const auto commit = message.at("commit").get<std::string>();
    std::size_t recorded = 0;
    for (const auto& app : message.at("apps")) {
        const auto key = ProofStore::acceptanceKey(seeddesk, repository, commit, app.get<std::string>());
        if (!holdsProof(key)) {
            recordProofLine(key);
            ++recorded;
        }
    }
    return {{"done", true}, {"recorded", recorded}};
}

nlohmann::json planSummaryToJson(const PlanSummary& summary, bool withEnvironments)
{
    auto pendingArr = nlohmann::json::array();
    for (const auto& item : summary.pending) {
        auto reasons = nlohmann::json::array();
        for (const auto& reason : item.reasons) {
            nlohmann::json document{{"kind", reason.kind}};
            if (!reason.subject.empty()) {
                document["subject"] = reason.subject;
            }
            if (!reason.group.empty()) {
                document["group"] = reason.group;
            }
            if (!reason.change.empty()) {
                document["change"] = reason.change;
            }
            reasons.push_back(std::move(document));
        }
        nlohmann::json entry{
            {"id", item.id},
            {"kind", item.kind},
            {"key", item.unkeyed ? nlohmann::json(nullptr) : nlohmann::json(item.key)},
            {"command", item.command},
            {"description", item.description},
            {"depends_on", item.dependsOn},
            {"skip_hashing", item.skipHashing},
            {"must_run", item.mustRun},
            {"local_only", item.localOnly},
            {"reasons", std::move(reasons)},
            {"unkeyed", item.unkeyed},
            {"failed_before", item.failedBefore},
        };
        if (!item.hostCondition.empty()) {
            entry["host_condition"] = item.hostCondition;
        }
        if (withEnvironments && !item.environmentJson.empty()) {
            entry["environment"] = nlohmann::json::parse(item.environmentJson);
        }
        pendingArr.push_back(std::move(entry));
    }
    auto checkouts = nlohmann::json::array();
    for (const auto& checkout : summary.checkouts) {
        nlohmann::json entry{{"path", checkout.path}, {"head", checkout.head}, {"dirty", checkout.dirty}};
        if (!checkout.name.empty()) {
            entry["name"] = checkout.name;
        }
        entry["base"] = checkout.base ? nlohmann::json(*checkout.base) : nlohmann::json(nullptr);
        checkouts.push_back(std::move(entry));
    }
    return {
        {"done", true},
        {"head", summary.head},
        {"base", summary.base.empty() ? nlohmann::json(nullptr) : nlohmann::json(summary.base)},
        {"selection_ms", summary.selectionMilliseconds},
        {"pending", std::move(pendingArr)},
        {"proven", summary.proven},
        {"keys", summary.keys},
        {"host_conditions", summary.hostConditions},
        {"unkeyed", summary.unkeyed},
        {"dirty_repositories", summary.dirtyRepositories},
        {"unreadable_apps", summary.unreadableApps},
        {"toolchains", {{"head", summary.headToolchain}, {"base", summary.baseToolchain}}},
        {"checkouts", std::move(checkouts)},
        {"named_keys", summary.namedKeys},
        {"named_environments", [&] {
             auto documents = nlohmann::json::object();
             for (const auto& [id, document] : summary.namedEnvironments) {
                 documents[id] = nlohmann::json::parse(document);
             }
             return documents;
         }()},
    };
}

SelectionOptions planQueryOptions(const nlohmann::json& message)
{
    SelectionOptions opts;
    opts.ignoreProofs = message.value("ignore_proofs", false);
    opts.selectAll = message.value("all", false);
    opts.dirty = message.value("dirty", false);
    opts.skipCleanCheck = message.value("skip_clean_check", false);
    opts.skipUnreadableAssetApps = message.value("skip_unreadable_apps", false);
    if (hasJsonValue(message, "failed")) {
        if (!message["failed"].is_array()) {
            throw std::invalid_argument("Field 'failed' must be a JSON array of job ids");
        }
        opts.failed = message.at("failed").get<std::vector<std::string>>();
    }
    if (hasJsonValue(message, "key_jobs")) {
        if (!message["key_jobs"].is_array()) {
            throw std::invalid_argument("Field 'key_jobs' must be a JSON array of job ids");
        }
        opts.keyJobs = message.at("key_jobs").get<std::vector<std::string>>();
    }
    readOptionalJson(message, "head_tree", opts.headTree);
    readOptionalJson(message, "asset_trees", opts.assetTrees);
    return opts;
}

nlohmann::json Service::handlePlanQuery(const nlohmann::json& message) const
{
    const HeapTrimScope heapTrimScope{this};
    const auto worktree = message.at("worktree").get<std::string>();
    const auto base = message.value("base", std::string{});
    const auto assets = parseAssetsField(message);
    auto opts = planQueryOptions(message);
    opts.vmCache = config.local.vmCache;
    const auto summary = planPendingJobs(base, worktree, assets, proofSnapshot(), opts);
    return planSummaryToJson(summary, message.value("environments", false));
}

nlohmann::json Service::handleFlakePlanQuery(const nlohmann::json& message) const
{
    const HeapTrimScope heapTrimScope{this};
    const auto worktree = message.at("worktree").get<std::string>();
    const auto base = message.value("base", std::string{});
    const auto assets = parseAssetsField(message);
    FlakePlanOptions options;
    if (hasJsonValue(message, "repairs")) {
        // The merge manager's declaration as its gate received it, the document or its JSON text.
        const auto& raw = message["repairs"];
        try {
            options.repairs = raw.is_string() ? nlohmann::json::parse(raw.get<std::string>()) : raw;
        } catch (const nlohmann::json::exception& error) {
            return errorReply(std::string("the merge manager's repair declaration cannot be used: ") + error.what());
        }
    }
    options.gateBase = message.value("gate_base", std::string{});
    readOptionalJson(message, "failed", options.failed);
    options.vmCache = config.local.vmCache;
    return flakePlanToJson(planFlakeGate(base, worktree, assets, options, proofSnapshot()), &flakeProofs);
}

nlohmann::json flakePlanToJson(const FlakePlanSummary& summary, const ProofLines* flakes)
{
    // The caller never chooses how many runs a proof takes.
    constexpr int requiredRuns = ProofStore::flakeRequiredRuns;
    auto entriesArr = nlohmann::json::array();
    for (const auto& item : summary.entries) {
        int passed = 0;
        if (flakes != nullptr) {
            try {
                passed = static_cast<int>(std::min<std::size_t>(flakes->count(item.key), requiredRuns));
            } catch (const std::exception&) {
            }
        }
        const bool established = passed >= requiredRuns;
        // Any passing runs count: the runs still owed take the numbers after those held.
        std::vector<int> unsettled;
        for (int run = passed + 1; run <= requiredRuns; ++run) {
            unsettled.push_back(run);
        }
        entriesArr.push_back({
            {"job", item.job},
            {"kind", item.kind},
            {"path", item.path},
            {"blob", item.blob},
            {"key", item.key},
            {"environment", nlohmann::json::parse(item.environmentJson)},
            {"established", established},
            {"needed_runs", unsettled},
            {"unsettled_runs", unsettled},
            {"standing", {{"standing", established ? "repeated" : "outstanding"}}},
            {"passed", passed},
        });
    }
    auto reply = nlohmann::json{
        {"done", true},
        {"head", summary.head},
        {"base", summary.base.empty() ? nlohmann::json(nullptr) : nlohmann::json(summary.base)},
        {"selection_ms", summary.selectionMilliseconds},
        {"required_runs", requiredRuns},
        {"changed_flagged_files", summary.changedFlaggedFiles},
        {"repairs", summary.repairs},
        {"lint_jobs", summary.lintJobs},
        {"entries", std::move(entriesArr)},
    };
    if (!summary.lintJobs.empty()) {
        reply["lint_plan"] = planSummaryToJson(summary.lintPlan, false);
    }
    return reply;
}

nlohmann::json Service::handleAdminFlakeSignOff(const nlohmann::json& message, bool oneRunOnly)
{
    const auto key = message.at("key").get<std::string>();
    if (!ProofStore::isHexKey(key)) {
        return errorReply("Invalid flake sign-off parameters");
    }
    constexpr auto required = static_cast<std::size_t>(ProofStore::flakeRequiredRuns);
    // A person's sign-off of the whole proof writes the passing runs it lacks; of one run, one passing run.
    const auto appended = flakeProofs.append(key, oneRunOnly ? 1 : required, required);
    const bool changed = appended.added > 0;

    std::map<std::string, std::size_t> heldCache;
    const auto held = [&](const std::string& flakeKey) {
        const auto [it, inserted] = heldCache.try_emplace(flakeKey, 0);
        if (inserted) {
            try {
                it->second = flakeProofs.count(flakeKey);
            } catch (const std::exception&) {
            }
        }
        return it->second;
    };
    // A run is settled once its key holds as many passing runs as its number, as the flake plan numbers them.
    const auto targetSettled = [&](const FlakeTarget& ft) -> bool {
        return held(ft.key) >= static_cast<std::size_t>(std::max(ft.run, 1));
    };
    const auto targetsFullySettledByKey = [&](const std::vector<FlakeTarget>& targets) -> bool {
        if (targets.empty()) {
            return false;
        }
        bool touchesKey = false;
        for (const auto& ft : targets) {
            if (ft.key == key) {
                touchesKey = true;
            }
            if (!targetSettled(ft)) {
                return false;
            }
        }
        return touchesKey;
    };

    std::size_t stoppedQueued = 0;
    const auto reason = oneRunOnly ? std::string("run signed off") : std::string("signed off");
    for (auto& entry : active) {
        if (!entry.request || ended(*entry.request)) {
            continue;
        }
        stoppedQueued += dropQueuedJobs(
            *entry.request,
            [&](const QueueItem& item) { return targetsFullySettledByKey(item.flakeTargets); },
            reason,
            false);
    }
    for (auto& req : waiting) {
        if (!req || ended(*req)) {
            continue;
        }
        stoppedQueued += dropQueuedJobs(
            *req,
            [&](const QueueItem& item) { return targetsFullySettledByKey(item.flakeTargets); },
            reason,
            false);
    }

    std::size_t stoppedRunning = 0;
    const auto matchRunning = [&](const RunningJob& rjob) {
        return !rjob.decision.extra && targetsFullySettledByKey(rjob.decision.flakeTargets);
    };
    const auto now = currentNow();
    for (auto& [rid, rjob] : running) {
        static_cast<void>(rid);
        if (matchRunning(rjob)) {
            rjob.stopping = true;
            rjob.settledStop = true;
            rjob.lastStopAt = now;
            ++stoppedRunning;
        }
    }
    if (stoppedRunning > 0) {
        stopRuns(matchRunning);
    }

    return {{"done", true},
            {"key", key},
            {"signed_off", changed},
            {"passes", appended.held},
            {"stopped_queued", stoppedQueued},
            {"stopped_running", stoppedRunning}};
}

bool Connections::add(int fd)
{
    const std::lock_guard lock(mutex);
    if (closing) {
        return false;
    }
    fds.insert(fd);
    return true;
}

void Connections::remove(int fd)
{
    const std::lock_guard lock(mutex);
    fds.erase(fd);
    idle.notify_all();
}

bool Connections::isForceClosing() const noexcept
{
    const std::lock_guard lock(mutex);
    return forceClose;
}

// Stops reading from every client and waits until each connection has sent its answer. If a stalled client
// stops reading (e.g. SIGSTOPped), shut down writes too after a short grace window so daemon shutdown never hangs.
void Connections::closeAll()
{
    std::unique_lock lock(mutex);
    closing = true;
    for (const auto fd : fds) {
        shutdown(fd, SHUT_RD);
    }
    if (!idle.wait_for(lock, std::chrono::seconds(2), [this] { return fds.empty(); })) {
        forceClose = true;
        for (const auto fd : fds) {
            shutdown(fd, SHUT_RDWR);
        }
        idle.wait(lock, [this] { return fds.empty(); });
    }
}

std::optional<CallerFolder> callerCheckFor(const nlohmann::json& message, const PeerProcess& caller)
{
    if (!message.is_object() || !message.contains("command") || !message["command"].is_string()) {
        return std::nullopt;
    }
    const auto name = message["command"].get<std::string>();
    const char* field = nullptr;
    auto need = CallerFolderNeed::Folder;
    if (name == "submit" || name == "run") {
        field = "export_dir";
    } else if (name == "fetch-artifacts") {
        field = "dest";
        need = CallerFolderNeed::NearestFolder;
    }
    if (field == nullptr || !message.contains(field) || !message[field].is_string()) {
        return std::nullopt;
    }
    const std::filesystem::path path(message[field].get<std::string>());
    // A relative path is refused by the request's own checks before anything is written.
    if (!path.is_absolute()) {
        return std::nullopt;
    }
    if (caller.pidfd < 0) {
        throw std::runtime_error("SDScheduler cannot tell which program asks (the kernel offers no SO_PEERPIDFD), so "
                                 "it writes into no folder that program names");
    }
    try {
        return callerFolderFor(caller.pid, caller.pidfd, path, need);
    } catch (const std::exception& error) {
        throw std::runtime_error(std::string(field) + " " + error.what());
    }
}

void serveConnection(int fd, Service& service, Connections& connections, bool isAdmin, PeerProcess caller)
{
    const auto abortSend = [&connections] { return connections.isForceClosing(); };
    nlohmann::json reply;
    try {
        std::string buffer;
        if (const auto line = receiveLine(fd, buffer)) {
            const auto parsed = nlohmann::json::parse(*line);
            const std::string commandName =
                (parsed.is_object() && parsed.contains("command") && parsed["command"].is_string())
                ? parsed["command"].get<std::string>()
                : std::string{};
            if (commandName == "subscribe") {
                service.serveSubscribe(fd, abortSend);
            } else if (commandName == "attempt") {
                auto callerIdentity = callerIdentityFor(caller);
                service.serveAttempt(fd, parsed, buffer, abortSend, std::move(callerIdentity));
            } else {
                // Judged here, on the connection's own thread while the asking program waits for the reply, never
                // on the service's loop.
                auto callerFolder = callerCheckFor(parsed, caller);
                std::optional<RequestIdentityFields> callerIdentity;
                if (commandName == "submit" || commandName == "run") {
                    callerIdentity = callerIdentityFor(caller);
                }
                reply = service.answer(parsed, [fd, &abortSend](const nlohmann::json& progress) {
                    return sendLine(fd, progress, abortSend);
                }, isAdmin, std::move(callerFolder), std::move(callerIdentity));
            }
        }
    } catch (const std::exception& error) {
        reply = errorReply(error.what());
    } catch (...) {
        reply = errorReply("Unexpected internal error handling request");
    }
    if (!reply.is_null()) {
        try {
            sendLine(fd, reply, abortSend);
        } catch (const std::exception&) {
        } catch (...) {
        }
    }
    connections.remove(fd);
    close(fd);
    if (caller.pidfd >= 0) {
        close(caller.pidfd);
    }
}

Acceptor::Acceptor(int listening, Service& service, Connections& connections, bool isAdmin,
                   std::function<void(int)> onRefusalForTest)
    : listening(listening), isAdmin(isAdmin), onRefusalForTest(std::move(onRefusalForTest)),
      stopping(eventfd(0, EFD_CLOEXEC | EFD_NONBLOCK))
{
    if (stopping.get() < 0) {
        throw std::system_error(errno, std::generic_category(), "Cannot create acceptor stop eventfd");
    }
    thread = std::thread([this, &service, &connections] { accept(service, connections); });
}

Acceptor::~Acceptor()
{
    if (stopping.get() >= 0) {
        const std::uint64_t one = 1;
        while (::write(stopping.get(), &one, sizeof one) < 0 && errno == EINTR) {
        }
    }
    shutdown(listening, SHUT_RDWR);
    if (thread.joinable()) {
        thread.join();
    }
}

void Acceptor::accept(Service& service, Connections& connections)
{
    bool reportedRefusal = false;
    while (true) {
        const int fd = accept4(listening, nullptr, nullptr, SOCK_CLOEXEC);
        if (fd < 0) {
            const int err = errno;
            if (err == EINTR || err == ECONNABORTED) {
                continue;
            }
            if (err == EMFILE || err == ENFILE || err == ENOBUFS || err == ENOMEM) {
                if (!reportedRefusal) {
                    std::cerr << "SDScheduler cannot take new connections for now: " << std::strerror(err)
                              << "; it tries again.\n";
                    reportedRefusal = true;
                }
                if (onRefusalForTest) {
                    onRefusalForTest(err);
                }
                pollfd stopFd{stopping.get(), POLLIN, 0};
                while (true) {
                    const int ready = ::poll(&stopFd, 1, 100);
                    if (ready < 0 && errno == EINTR) {
                        continue;
                    }
                    if (ready > 0) {
                        return;
                    }
                    break;
                }
                continue;
            }
            if (err != EINVAL) {
                std::cerr << "SDScheduler no longer accepts connections: " << std::strerror(err) << '\n';
            }
            return;
        }
        reportedRefusal = false;
        if (!verifyPeerUid(fd, geteuid())) {
            std::cerr << "Rejected Unix socket connection from mismatched peer UID\n";
            sendLine(fd, errorReply("Connection refused: peer UID does not match service account"), {},
                     std::chrono::seconds(2));
            close(fd);
            continue;
        }
        // The asking program, for judging a folder it names in its own view. Without SO_PEERPIDFD (before Linux 6.5)
        // it stays unknown, and a request that names a folder to write into is refused.
        PeerProcess caller;
        ucred credentials{};
        socklen_t credentialsSize = sizeof credentials;
        if (getsockopt(fd, SOL_SOCKET, SO_PEERCRED, &credentials, &credentialsSize) == 0) {
            caller.pid = credentials.pid;
        }
        int pidfd = -1;
        socklen_t pidfdSize = sizeof pidfd;
        if (caller.pid > 0 && getsockopt(fd, SOL_SOCKET, SO_PEERPIDFD, &pidfd, &pidfdSize) == 0 && pidfd >= 0) {
            caller.pidfd = pidfd;
        }
        if (!connections.add(fd)) {
            close(fd);
            if (caller.pidfd >= 0) {
                close(caller.pidfd);
            }
            continue;
        }
        try {
            std::thread(serveConnection, fd, std::ref(service), std::ref(connections), isAdmin, caller).detach();
        } catch (const std::system_error& error) {
            std::cerr << "Could not serve a connection: " << error.what() << '\n';
            connections.remove(fd);
            close(fd);
            if (caller.pidfd >= 0) {
                close(caller.pidfd);
            }
        }
    }
}

int runService(const Config& config, const CliOptions& cliOptions)
{
    configureServiceAllocator();
    std::string notifySocket;
    if (const char* value = std::getenv("NOTIFY_SOCKET")) {
        notifySocket = value;
        unsetenv("NOTIFY_SOCKET");
    }
    std::signal(SIGPIPE, SIG_IGN);
    const ExecutionSignals signals;

    for (const auto& warning : config.warnings) {
        std::cerr << "Config warning: " << warning << '\n';
    }

    std::filesystem::create_directories(config.stateDir);
    std::filesystem::create_directories(config.historyPath);
    if (const auto parent = config.socketPath.parent_path(); !parent.empty()) {
        std::filesystem::create_directories(parent);
    }
    if (const auto parent = config.lockPath.parent_path(); !parent.empty()) {
        std::filesystem::create_directories(parent);
    }
    std::filesystem::create_directories(config.sshControlDir);
    std::filesystem::permissions(config.sshControlDir, std::filesystem::perms::owner_all);

    const FileDescriptor lock(open(config.lockPath.c_str(), O_RDWR | O_CREAT | O_CLOEXEC | O_NOFOLLOW, 0600));
    if (lock.get() < 0) {
        throw std::system_error(errno, std::generic_category(), "Cannot open " + config.lockPath.string());
    }
    if (flock(lock.get(), LOCK_EX | LOCK_NB) != 0) {
        if (errno == EWOULDBLOCK) {
            std::cerr << "SDScheduler is already running (" << config.lockPath.string() << ")\n";
            return 1;
        }
        throw std::system_error(errno, std::generic_category(), "Cannot lock " + config.lockPath.string());
    }

    const FileDescriptor listening(bindUnixListenSocket(
        config.socketPath, "Cannot remove the old socket ", "Cannot listen on ", config.sandboxSocketPath));

    std::optional<FileDescriptor> adminListening;
    if (!config.adminSocketPath.empty()) {
        if (const auto adminParent = config.adminSocketPath.parent_path(); !adminParent.empty()) {
            std::filesystem::create_directories(adminParent);
            if (chmod(adminParent.c_str(), 0700) != 0) {
                throw std::system_error(errno, std::generic_category(),
                                        "Cannot set 0700 permissions on " + adminParent.string());
            }
        }
        adminListening.emplace(bindUnixListenSocket(config.adminSocketPath, "Cannot remove the old admin socket ",
                                                    "Cannot listen on admin socket "));
    }

    auto& sshConnections = SshConnections::instance();
    sshConnections.setControlDirectory(config.sshControlDir);
    for (const auto& server : config.servers) {
        if (server.enabled) {
            sshConnections.closeLeftovers(server.address);
        }
    }
    // Closes the service's SSH connections however it ends; declared before the slices, so that it runs after they
    // are stopped over those connections.
    struct ClosesConnections
    {
        ~ClosesConnections() { SshConnections::instance().closeAll(); }
    } closesConnections;
    auto startup = tryRunners(config);
    auto resolvedSettings = std::move(startup.resolved);
    auto initialProofs = loadProofs(config.proofPath.string());
    auto scheduler = tryScheduler(std::move(startup.runners), std::move(initialProofs), config.historyPath);
    const auto wakeup = std::make_shared<ExecutionWakeup>();
    const auto slicePrefix = config.socketPath == defaultRuntimeDir() / "socket"
        ? std::string("sdsjobs")
        : "sdsjobsi" + shortHash(config.socketPath.string()).substr(0, 8) + "p";

    std::map<std::string, RunnerControlState> initialControls;
    initialControls["local"] = {RunnerState::Online, false, true, {}, {}, {}, {}};
    const auto startupNow = Clock::now();
    for (const auto& server : config.servers) {
        if (!server.enabled) {
            initialControls[server.address] = {RunnerState::Disabled, false, true, "disabled in configuration", {}, {}, {}};
        } else if (const auto failIt = startup.failures.find(server.address); failIt != startup.failures.end()) {
            const auto st = (failIt->second.failureKind == SshFailureKind::TailscaleNeedsLogin)
                ? RunnerState::NeedsLogin
                : RunnerState::Offline;
            initialControls[server.address] = {st, false, true, failIt->second.message, failIt->second.loginUrl,
                                               startupNow, startupNow + config.rediscoveryInterval};
        }
    }

    // A machine whose slice cannot be made starts offline and is retried by periodic re-discovery; local must succeed.
    const auto startupOwnerTag = workspaceOwnerTag(config.socketPath.empty() ? config.stateDir : config.socketPath);
    std::map<std::string, std::unique_ptr<CpuSlice>> slices;
    std::vector<std::string> failedSlices;
    for (const auto& runnerAddress : scheduler.runnerAddresses()) {
        try {
            const auto effectiveSlicePrefix = (runnerAddress == "local")
                ? slicePrefix
                : remoteSlicePrefix(slicePrefix, startupOwnerTag);
            auto slice = std::make_unique<CpuSlice>(Host(runnerAddress), scheduler.cpuLimit(runnerAddress),
                                                    effectiveSlicePrefix, config.idleSlicePriority);
            scheduler.monitorCpuCgroup(runnerAddress, slice->cgroup(), wakeup);
            std::cout << runnerAddress << ": CPU limit " << slice->cores() << " cores (" << slice->name() << ")\n";
            slices.emplace(runnerAddress, std::move(slice));
            initialControls[runnerAddress] = {RunnerState::Online, false, true, {}, {}, startupNow, {}};
        } catch (const ConnectionLost& error) {
            if (runnerAddress == "local") {
                throw;
            }
            std::cerr << runnerAddress << " is not used: " << error.what() << '\n';
            const auto st = (error.failureKind == SshFailureKind::TailscaleNeedsLogin)
                ? RunnerState::NeedsLogin
                : RunnerState::Offline;
            initialControls[runnerAddress] = {st, false, true, error.what(), error.loginUrl,
                                              startupNow, startupNow + config.rediscoveryInterval};
            failedSlices.push_back(runnerAddress);
        } catch (const std::exception& error) {
            if (runnerAddress == "local") {
                throw;
            }
            std::cerr << runnerAddress << " is not used: " << error.what() << '\n';
            initialControls[runnerAddress] = {RunnerState::Offline, false, true, error.what(), {},
                                              startupNow, startupNow + config.rediscoveryInterval};
            failedSlices.push_back(runnerAddress);
        }
    }
    for (const auto& addr : failedSlices) {
        scheduler.removeRunner(addr);
        SshConnections::instance().closeMachine(addr);
    }

    // Reclaim orphaned execution data left by any crashed service and enforce log/VM-artifact retention.
    for (const auto& [runnerAddress, settings] : resolvedSettings) {
        if (slices.count(runnerAddress) == 0) {
            continue;
        }
        const Host host(runnerAddress);
        const auto swept = sweepHostWorkspaces(host, settings.disks, {}, config.logRetentionPolicy(), true,
                                               startupOwnerTag);
        const auto prunedArtifacts = pruneHostArtifacts(host, settings.failedVmArtifacts,
                                                        config.vmArtifactRetentionPolicy());
        const auto sweptOverlays = sweepHostVmOverlays(host, runnerAddress == "local" ? config.vmOverlaysDir.string() : "");
        if (swept.orphanedDataRemoved > 0 || swept.dirsPruned > 0 || prunedArtifacts.dirsPruned > 0 ||
            sweptOverlays.dirsPruned > 0) {
            std::cout << runnerAddress << ": startup cleanup removed " << swept.orphanedDataRemoved
                      << " orphaned workspace data dir(s), pruned " << swept.dirsPruned << " old log dir(s), "
                      << prunedArtifacts.dirsPruned << " old VM artifact dir(s) and " << sweptOverlays.dirsPruned
                      << " stale VM overlay dir(s) (" << formatBytes(static_cast<double>(sweptOverlays.bytesReclaimed))
                      << ")\n";
        }
    }

    std::exception_ptr failure;
    {
        Service service(config, resolvedSettings, scheduler, slices, wakeup, cliOptions, slicePrefix,
                        std::move(initialControls), true);
        Connections connections;
        {
            const ConfigWatcher configWatcher(watchedConfigPaths(config, cliOptions), [&service, cliOptions] {
                try {
                    service.requestConfigReload(loadConfig(cliOptions));
                } catch (const std::exception& error) {
                    std::cerr << "Config reload failed (keeping previous configuration): " << error.what() << '\n';
                }
            });
            const Acceptor acceptor(listening.get(), service, connections, false);
            std::unique_ptr<Acceptor> adminAcceptor;
            if (adminListening && adminListening->get() >= 0) {
                adminAcceptor = std::make_unique<Acceptor>(adminListening->get(), service, connections, true);
            }
            notifyReady(notifySocket);
            std::cout << "SDScheduler is ready on " << config.socketPath.string();
            if (!config.adminSocketPath.empty()) {
                std::cout << " (admin: " << config.adminSocketPath.string() << ')';
            }
            std::cout << '\n' << std::flush;
            try {
                service.run([] { executionInterrupted.store(true, std::memory_order_relaxed); });
            } catch (...) {
                executionInterrupted.store(true, std::memory_order_relaxed);
                failure = std::current_exception();
                service.fail("SDScheduler stopped after an error");
            }
        }
        connections.closeAll();
    }
    unlink(config.socketPath.c_str());
    if (!config.sandboxSocketPath.empty()) {
        unlink(config.sandboxSocketPath.c_str());
    }
    if (!config.adminSocketPath.empty()) {
        unlink(config.adminSocketPath.c_str());
    }
    if (failure) {
        std::rethrow_exception(failure);
    }
    return 0;
}

// Sends one message to the service and returns its final answer; nothing when the service is not running.
// Lines before the final answer, which a followed wait sends, go to progress.
std::optional<nlohmann::json> ask(const Config& config, const nlohmann::json& message,
                                  const std::function<void(const nlohmann::json&)>& progress)
{
    const SocketAddress address(config.socketPath);
    const FileDescriptor connection(socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0));
    if (connection.get() < 0) {
        throw std::system_error(errno, std::generic_category(), "Cannot create a socket");
    }
    if (connect(connection.get(), address.get(), address.size()) != 0) {
        if (errno == ENOENT || errno == ECONNREFUSED) {
            return std::nullopt;
        }
        throw std::system_error(errno, std::generic_category(), "Cannot reach SDScheduler");
    }
    if (!sendLine(connection.get(), message)) {
        throw std::runtime_error("SDScheduler closed the connection");
    }
    std::string buffer;
    while (const auto line = receiveLine(connection.get(), buffer)) {
        auto reply = nlohmann::json::parse(*line);
        if (reply.value("done", false)) {
            return reply;
        }
        if (progress) {
            progress(reply);
        }
    }
    throw std::runtime_error("SDScheduler ended the connection without an answer");
}

std::string notRunningMessage(const Config& config)
{
    return "SDScheduler is not running (socket " + config.socketPath.string() + ").";
}
