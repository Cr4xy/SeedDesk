#include "src/selection.hpp"
#include "src/config.hpp"
#include "src/host.hpp"
#include "third-party/nlohmann/json.hpp"

#include <algorithm>
#include <array>
#include <cerrno>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <fcntl.h>
#include <filesystem>
#include <fnmatch.h>
#include <linux/openat2.h>
#include <fstream>
#include <functional>
#include <iterator>
#include <map>
#include <memory>
#include <mutex>
#include <numeric>
#include <optional>
#include <poll.h>
#include <pwd.h>
#include <random>
#include <set>
#include <signal.h>
#include <spawn.h>
#include <sstream>
#include <stdexcept>
#include <string>
#include <string_view>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>
#include <unordered_map>
#include <unordered_set>
#include <utility>
#include <vector>

namespace {

struct FileStamp
{
    bool exists = false;
    std::uint64_t dev = 0;
    std::uint64_t ino = 0;
    std::int64_t size = 0;
    std::int64_t mtimeSec = 0;
    std::int64_t mtimeNsec = 0;

    bool operator==(const FileStamp& other) const noexcept
    {
        return exists == other.exists && dev == other.dev && ino == other.ino && size == other.size &&
            mtimeSec == other.mtimeSec && mtimeNsec == other.mtimeNsec;
    }
};

FileStamp statStamp(const std::string& path) noexcept
{
    struct stat st{};
    if (path.empty() || stat(path.c_str(), &st) != 0) {
        return {};
    }
    return {true,
            static_cast<std::uint64_t>(st.st_dev),
            static_cast<std::uint64_t>(st.st_ino),
            static_cast<std::int64_t>(st.st_size),
            static_cast<std::int64_t>(st.st_mtim.tv_sec),
            static_cast<std::int64_t>(st.st_mtim.tv_nsec)};
}

FileStamp packageDbStamp(std::string_view backend) noexcept
{
    if (backend == "dpkg") {
        return statStamp("/var/lib/dpkg/status");
    }
    if (backend == "pacman") {
        return statStamp("/var/lib/pacman/local");
    }
    if (backend == "dnf") {
        const auto sysimage = statStamp("/usr/lib/sysimage/rpm/rpmdb.sqlite");
        if (sysimage.exists) {
            return sysimage;
        }
        const auto sqlite = statStamp("/var/lib/rpm/rpmdb.sqlite");
        return sqlite.exists ? sqlite : statStamp("/var/lib/rpm/Packages");
    }
    return {};
}

struct CachedPackagesEntry
{
    std::string backend;
    std::vector<std::string> sortedPackages;
    FileStamp dbStamp;
    std::map<std::string, std::string> versions;
};

struct CachedCompilerEntry
{
    std::string channel;
    bool pinned = false;
    std::vector<std::string> targets;
    std::string rustupHome;
    std::string pathEnv;
    FileStamp settingsStamp;
    FileStamp toolchainsStamp;
    std::vector<FileStamp> targetStamps;
    FileStamp sysRustcStamp;
    std::string identity;
};

struct CachedEnvProbeEntry
{
    std::string cacheKey;
    nlohmann::json response;
};

struct LocalEnvCache
{
    std::mutex mutex;
    std::vector<CachedPackagesEntry> packages;
    std::vector<CachedCompilerEntry> compilers;
    std::vector<CachedEnvProbeEntry> probes;
};

constexpr const char* kDefaultEnvProbeBwrapPath = "/usr/bin/bwrap";
constexpr const char* kDefaultBackgroundCgroupPath = "/sys/fs/cgroup/system.slice/seeddesk-background-work.service";

struct EnvProbeSandboxBinaryState
{
    std::mutex mutex;
    std::string bwrapPath = kDefaultEnvProbeBwrapPath;
};

EnvProbeSandboxBinaryState& envProbeSandboxBinaryState()
{
    static EnvProbeSandboxBinaryState state;
    return state;
}

std::string currentEnvProbeSandboxBinary()
{
    auto& state = envProbeSandboxBinaryState();
    const std::lock_guard lock(state.mutex);
    return state.bwrapPath;
}

struct DirtyOverlayReadHookState
{
    std::mutex mutex;
    DirtyOverlayReadHookForTest hook;
};

DirtyOverlayReadHookState& dirtyOverlayReadHookState()
{
    static DirtyOverlayReadHookState state;
    return state;
}

void invokeDirtyOverlayReadHookForTest(const std::filesystem::path& path)
{
    DirtyOverlayReadHookForTest hook;
    {
        auto& state = dirtyOverlayReadHookState();
        const std::lock_guard lock(state.mutex);
        hook = state.hook;
    }
    if (hook) {
        hook(path);
    }
}

std::string normalizeSandboxPath(const std::string& raw)
{
    if (raw.empty()) {
        return {};
    }
    auto text = std::filesystem::path(raw).lexically_normal().string();
    while (text.size() > 1 && text.back() == '/') {
        text.pop_back();
    }
    return text;
}

std::size_t sandboxPathDepth(const std::string& normalized)
{
    const std::filesystem::path p(normalized);
    return static_cast<std::size_t>(std::distance(p.begin(), p.end()));
}

bool isExistingNonSymlinkDirectory(const std::string& path) noexcept
{
    if (path.empty() || path.front() != '/') {
        return false;
    }
    struct stat st{};
    return lstat(path.c_str(), &st) == 0 && S_ISDIR(st.st_mode);
}

class ScopedFd
{
public:
    explicit ScopedFd(int value = -1) noexcept : fd(value) {}
    ~ScopedFd() { reset(); }

    ScopedFd(const ScopedFd&) = delete;
    ScopedFd& operator=(const ScopedFd&) = delete;
    ScopedFd(ScopedFd&& other) noexcept : fd(other.release()) {}
    ScopedFd& operator=(ScopedFd&& other) noexcept
    {
        if (this != &other) {
            reset(other.release());
        }
        return *this;
    }

    int get() const noexcept { return fd; }
    int release() noexcept { return std::exchange(fd, -1); }

    void reset(int next = -1) noexcept
    {
        if (fd >= 0) {
            ::close(fd);
        }
        fd = next;
    }

private:
    int fd = -1;
};

class ScopedSelectionTempDir
{
public:
    explicit ScopedSelectionTempDir(std::string dirPrefix = "sds-probe-objects")
        : prefix(std::move(dirPrefix))
    {}
    ~ScopedSelectionTempDir()
    {
        if (!root.empty()) {
            std::error_code ignored;
            std::filesystem::remove_all(root, ignored);
        }
    }

    ScopedSelectionTempDir(const ScopedSelectionTempDir&) = delete;
    ScopedSelectionTempDir& operator=(const ScopedSelectionTempDir&) = delete;

    const std::filesystem::path& ensure()
    {
        if (!root.empty()) {
            return root;
        }
        std::string tmpl = (std::filesystem::temp_directory_path() / (prefix + "-XXXXXX")).string();
        if (::mkdtemp(tmpl.data()) == nullptr) {
            const int err = errno;
            throw std::runtime_error("Could not create temporary directory (" + prefix + "): " +
                                     std::string(std::strerror(err)));
        }
        root = tmpl;
        return root;
    }

private:
    std::string prefix;
    std::filesystem::path root;
};

class ScopedSpawnedChild
{
public:
    ScopedSpawnedChild() = default;
    explicit ScopedSpawnedChild(pid_t childPid, std::optional<std::chrono::milliseconds> limit = {}) noexcept
        : pid(childPid), limiter(childPid, limit)
    {}
    ~ScopedSpawnedChild()
    {
        if (pid > 0) {
            ::kill(-pid, SIGKILL);
            ::kill(pid, SIGKILL);
            int status = 0;
            while (::waitpid(pid, &status, 0) < 0 && errno == EINTR) {
            }
            pid = -1;
        }
    }

    ScopedSpawnedChild(const ScopedSpawnedChild&) = delete;
    ScopedSpawnedChild& operator=(const ScopedSpawnedChild&) = delete;

    CommandEndedBy endedBy() const noexcept { return limiter.endedBy(); }

    int wait()
    {
        if (pid <= 0) {
            return 0;
        }
        if (limiter.pidFd() >= 0) {
            pollfd pfd{limiter.pidFd(), POLLIN, 0};
            while (true) {
                pfd.revents = 0;
                if (limiter.wait(&pfd, 1) < 0) {
                    break;
                }
                if (pfd.revents != 0) {
                    break;
                }
            }
        }
        const pid_t target = std::exchange(pid, -1);
        int status = 0;
        while (::waitpid(target, &status, 0) < 0) {
            if (errno != EINTR) {
                const int err = errno;
                throw std::runtime_error("Could not wait for Git staging subprocess: " +
                                         std::string(std::strerror(err)));
            }
        }
        if (WIFEXITED(status)) {
            return WEXITSTATUS(status);
        }
        if (WIFSIGNALED(status)) {
            return 128 + WTERMSIG(status);
        }
        return 1;
    }

private:
    pid_t pid = -1;
    LimitedWait limiter;
};

ScopedFd makeUnlinkedTempFd(const std::filesystem::path& directory, const char* prefix)
{
    std::string tmpl = (directory / (std::string(prefix) + "-XXXXXX")).string();
    const int rawFd = ::mkstemp(tmpl.data());
    if (rawFd < 0) {
        const int err = errno;
        throw std::runtime_error("Could not create temporary staging file: " + std::string(std::strerror(err)));
    }
    ::unlink(tmpl.c_str());
    ScopedFd fd(rawFd);
    if (::fcntl(fd.get(), F_SETFD, FD_CLOEXEC) != 0) {
        const int err = errno;
        throw std::runtime_error("Could not mark temporary staging file close-on-exec: " +
                                 std::string(std::strerror(err)));
    }
    return fd;
}

void writeAllFd(int fd, std::string_view data)
{
    std::size_t written = 0;
    while (written < data.size()) {
        const ssize_t n = ::write(fd, data.data() + written, data.size() - written);
        if (n < 0) {
            if (errno == EINTR) {
                continue;
            }
            const int err = errno;
            throw std::runtime_error("Could not write temporary staging input: " + std::string(std::strerror(err)));
        }
        written += static_cast<std::size_t>(n);
    }
    if (::lseek(fd, 0, SEEK_SET) < 0) {
        const int err = errno;
        throw std::runtime_error("Could not rewind temporary staging input: " + std::string(std::strerror(err)));
    }
}

std::string readBoundedFd(int fd, std::size_t maxBytes = 65536)
{
    if (::lseek(fd, 0, SEEK_SET) < 0) {
        return {};
    }
    std::string out;
    std::array<char, 4096> buffer{};
    while (out.size() < maxBytes) {
        const std::size_t want = std::min(buffer.size(), maxBytes - out.size());
        const ssize_t n = ::read(fd, buffer.data(), want);
        if (n < 0) {
            if (errno == EINTR) {
                continue;
            }
            break;
        }
        if (n == 0) {
            break;
        }
        out.append(buffer.data(), static_cast<std::size_t>(n));
    }
    return out;
}

ScopedSpawnedChild spawnWithFds(const std::vector<std::string>& args, int stdinFd, int stdoutFd, int stderrFd,
                                char* const* envp, std::optional<std::chrono::milliseconds> limit = {})
{
    posix_spawn_file_actions_t actions;
    if (const int err = posix_spawn_file_actions_init(&actions); err != 0) {
        throw std::runtime_error("posix_spawn_file_actions_init failed: " + std::string(std::strerror(err)));
    }
    const auto destroyActions = [](posix_spawn_file_actions_t* value) { posix_spawn_file_actions_destroy(value); };
    const std::unique_ptr<posix_spawn_file_actions_t, decltype(destroyActions)> scopedActions(&actions, destroyActions);
    if (const int err = posix_spawn_file_actions_adddup2(&actions, stdinFd, STDIN_FILENO); err != 0) {
        throw std::runtime_error("posix_spawn_file_actions_adddup2(stdin) failed: " + std::string(std::strerror(err)));
    }
    if (const int err = posix_spawn_file_actions_adddup2(&actions, stdoutFd, STDOUT_FILENO); err != 0) {
        throw std::runtime_error("posix_spawn_file_actions_adddup2(stdout) failed: " +
                                 std::string(std::strerror(err)));
    }
    if (const int err = posix_spawn_file_actions_adddup2(&actions, stderrFd, STDERR_FILENO); err != 0) {
        throw std::runtime_error("posix_spawn_file_actions_adddup2(stderr) failed: " +
                                 std::string(std::strerror(err)));
    }

    posix_spawnattr_t attributes;
    if (const int err = posix_spawnattr_init(&attributes); err != 0) {
        throw std::runtime_error("posix_spawnattr_init failed: " + std::string(std::strerror(err)));
    }
    const auto destroyAttributes = [](posix_spawnattr_t* value) { posix_spawnattr_destroy(value); };
    const std::unique_ptr<posix_spawnattr_t, decltype(destroyAttributes)> scopedAttributes(&attributes,
                                                                                           destroyAttributes);
    if (const int err = posix_spawnattr_setflags(&attributes, POSIX_SPAWN_SETPGROUP); err != 0) {
        throw std::runtime_error("posix_spawnattr_setflags failed: " + std::string(std::strerror(err)));
    }
    if (const int err = posix_spawnattr_setpgroup(&attributes, 0); err != 0) {
        throw std::runtime_error("posix_spawnattr_setpgroup failed: " + std::string(std::strerror(err)));
    }

    std::vector<char*> argv;
    argv.reserve(args.size() + 1);
    for (const auto& arg : args) {
        argv.push_back(const_cast<char*>(arg.c_str()));
    }
    argv.push_back(nullptr);

    pid_t pid = -1;
    if (const int err = ::posix_spawnp(&pid, argv.front(), &actions, &attributes, argv.data(), envp); err != 0) {
        throw std::runtime_error("Could not start " + args.front() + " for planning probe object staging: " +
                                 std::string(std::strerror(err)));
    }
    return ScopedSpawnedChild(pid, limit);
}

// Packs every Git object reachable from `refs` (without walking commit history) in `tree`'s repository into a fresh,
// self-contained bare repository at `stagingRepo` (with no `info/alternates`), returning `<stagingRepo>/objects`.
std::string stageImmutableGitObjects(const PlannedTree& tree, const std::vector<std::string>& refs,
                                     const std::filesystem::path& stagingRepo)
{
    const auto& checkout = tree.worktree;
    const auto fmtOut = runTreeGit(treeGit(tree, {"rev-parse", "--show-object-format"}));
    if (fmtOut.status != 0) {
        throw std::runtime_error("Could not read Git object format of " + checkout + ": " + fmtOut.said());
    }
    const std::string objectFormat = trimAscii(fmtOut.text);
    if (objectFormat != "sha1" && objectFormat != "sha256") {
        throw std::runtime_error("Unsupported Git object format '" + objectFormat + "' in " + checkout);
    }

    std::vector<std::string> oids;
    std::set<std::string> seenOids;
    for (const auto& ref : refs) {
        if (ref.empty() || ref.find('\0') != std::string::npos || ref.front() == '-') {
            throw std::runtime_error("Invalid Git revision '" + ref + "' in " + checkout);
        }
        const auto revOut = runTreeGit(treeGit(tree, {"rev-parse", "--verify", "--end-of-options", ref + "^{object}"}));
        if (revOut.status != 0) {
            throw std::runtime_error("Could not resolve Git object '" + ref + "' in " + checkout + ": " +
                                     revOut.said());
        }
        const std::string oid = trimAscii(revOut.text);
        if (!oid.empty() && seenOids.insert(oid).second) {
            oids.push_back(oid);
        }
    }

    const auto staging = PlannedTree::own(stagingRepo.string());
    const auto initOut = runTreeGit(treeGit(staging,
                                            {"init", "--quiet", "--template=", "--object-format=" + objectFormat},
                                            {GitPlace::Repository, true}));
    if (initOut.status != 0) {
        throw std::runtime_error("Could not initialize planning probe object staging repository: " + initOut.said());
    }
    if (oids.empty()) {
        return (stagingRepo / "objects").string();
    }

    std::vector<std::string> revListArgs{"rev-list", "--objects", "--no-walk", "--end-of-options"};
    revListArgs.insert(revListArgs.end(), oids.begin(), oids.end());
    const auto revListOut = runTreeGit(treeGit(tree, revListArgs));
    if (revListOut.status != 0) {
        throw std::runtime_error("Could not enumerate Git objects for planning probe in " + checkout + ": " +
                                 revListOut.said());
    }

    ScopedFd inputFd = makeUnlinkedTempFd(stagingRepo, "objects-in");
    writeAllFd(inputFd.get(), revListOut.text);
    ScopedFd packErrFd = makeUnlinkedTempFd(stagingRepo, "pack-err");
    ScopedFd indexErrFd = makeUnlinkedTempFd(stagingRepo, "index-err");
    ScopedFd devNullFd(::open("/dev/null", O_WRONLY | O_CLOEXEC));
    if (devNullFd.get() < 0) {
        const int err = errno;
        throw std::runtime_error("Could not open /dev/null for planning probe staging: " +
                                 std::string(std::strerror(err)));
    }

    int pipeFds[2] = {-1, -1};
    if (::pipe2(pipeFds, O_CLOEXEC) != 0) {
        const int err = errno;
        throw std::runtime_error("Could not create pipe for planning probe object staging: " +
                                 std::string(std::strerror(err)));
    }
    ScopedFd pipeRead(pipeFds[0]);
    ScopedFd pipeWrite(pipeFds[1]);

    const auto pack = treeGit(tree, {"pack-objects", "--stdout", "-q", "--window=0"});
    const auto index = treeGit(staging, {"index-pack", "--stdin"}, {GitPlace::Repository, true});
    const auto environmentOf = [](const TreeGitCommand& command) {
        std::vector<char*> envp;
        envp.reserve(command.environment.size() + 1);
        for (const auto& entry : command.environment) {
            envp.push_back(const_cast<char*>(entry.c_str()));
        }
        envp.push_back(nullptr);
        return envp;
    };
    auto packEnvironment = environmentOf(pack);
    auto indexEnvironment = environmentOf(index);

    auto packChild = spawnWithFds(pack.arguments, inputFd.get(), pipeWrite.get(), packErrFd.get(),
                                  packEnvironment.data(), pack.limit);
    auto indexChild = spawnWithFds(index.arguments, pipeRead.get(), devNullFd.get(), indexErrFd.get(),
                                   indexEnvironment.data(), index.limit);
    pipeRead.reset();
    pipeWrite.reset();
    inputFd.reset();
    devNullFd.reset();

    const int indexStatus = indexChild.wait();
    const int packStatus = packChild.wait();
    throwIfTreeGitEnded(packChild.endedBy(), pack.treeName);
    throwIfTreeGitEnded(indexChild.endedBy(), index.treeName);
    if (packStatus != 0) {
        const auto detail = lastLine(readBoundedFd(packErrFd.get()));
        throw std::runtime_error("Could not pack Git objects for planning probe in " + checkout +
                                 (detail.empty() ? (" (status " + std::to_string(packStatus) + ")") : (": " + detail)));
    }
    if (indexStatus != 0) {
        const auto detail = lastLine(readBoundedFd(indexErrFd.get()));
        throw std::runtime_error("Could not index staged Git objects for planning probe in " + checkout +
                                 (detail.empty() ? (" (status " + std::to_string(indexStatus) + ")") : (": " + detail)));
    }
    return (stagingRepo / "objects").string();
}

constexpr std::string_view kUndeclaredHostNeed = "declared by that tree, unknown to this checkout's profile";
constexpr std::string_view kUnavailableHostNeed =
    "declared by that tree, recorded as unavailable by this checkout's profile";

bool validProfileId(std::string_view id) noexcept
{
    if (id.empty()) {
        return false;
    }
    const auto isLowerOrDigit = [](char c) { return (c >= 'a' && c <= 'z') || (c >= '0' && c <= '9'); };
    if (!isLowerOrDigit(id.front())) {
        return false;
    }
    return id.find_first_not_of("abcdefghijklmnopqrstuvwxyz0123456789.-") == std::string_view::npos;
}

bool immutableRootOwner(uid_t owner, uid_t overflowUid, const std::string& uidMap)
{
    if (owner == 0) {
        return true;
    }
    if (owner != overflowUid || uidMap.empty()) {
        return false;
    }
    std::istringstream lines(uidMap);
    for (std::string row; std::getline(lines, row);) {
        std::istringstream fields(row);
        std::uint64_t inside = 0;
        std::uint64_t outside = 0;
        std::uint64_t count = 0;
        if (fields >> inside >> outside >> count) {
            if (inside <= overflowUid && overflowUid < inside + count) {
                return false;
            }
        }
    }
    return true;
}

// What the last entry of a root-owned path must be (`verifiedRootPath`).
enum class RootPathLeaf
{
    Directory,
    Executable,
};

// How this process sees root's files: the overflow uid stands for root inside a user namespace that maps no uid to it.
struct RootOwnership
{
    uid_t overflowUid = 65534;
    std::string uidMap;
};

RootOwnership currentRootOwnership()
{
    RootOwnership ownership;
    if (std::ifstream in("/proc/self/uid_map"); in) {
        std::ostringstream ss;
        ss << in.rdbuf();
        ownership.uidMap = ss.str();
    }
    if (std::ifstream in("/proc/sys/kernel/overflowuid"); in) {
        std::uint64_t val = 65534;
        if (in >> val) {
            ownership.overflowUid = static_cast<uid_t>(val);
        }
    }
    return ownership;
}

// Check symlinks before mode bits because Linux reports all symlinks as mode 0777.
bool verifiedRootPath(const std::string& path, RootPathLeaf leaf, const std::string& label,
                      const RootOwnership& ownership)
{
    const std::filesystem::path target(path);
    std::vector<std::filesystem::path> entries{"/"};
    for (const auto& part : target.relative_path()) {
        entries.push_back(entries.back() / part);
    }
    for (std::size_t i = 0; i < entries.size(); ++i) {
        const auto& entry = entries[i];
        const bool last = i + 1 == entries.size();
        const auto refuse = [&](const std::string& rule) {
            throw std::runtime_error(label + " " + path + " is refused: " + entry.string() + " " + rule);
        };
        struct stat st{};
        if (lstat(entry.c_str(), &st) != 0) {
            const int error = errno;
            if (error == ENOENT) {
                return false;
            }
            refuse(std::string("cannot be examined: ") + std::strerror(error));
        }
        if (S_ISLNK(st.st_mode)) {
            refuse("is a symbolic link; list the real location instead");
        }
        if (!immutableRootOwner(st.st_uid, ownership.overflowUid, ownership.uidMap)) {
            refuse("is not owned by root");
        }
        if ((st.st_mode & 0022) != 0) {
            refuse("is writable by group or other");
        }
        if (!last || leaf == RootPathLeaf::Directory) {
            if (!S_ISDIR(st.st_mode)) {
                refuse("is not a directory");
            }
        } else if (!S_ISREG(st.st_mode) || (st.st_mode & 0111) == 0) {
            refuse("is not an executable regular file");
        }
    }
    return true;
}

std::string trustedRustupHome()
{
    if (const char* mergeRoot = std::getenv("SEEDDESK_MERGE_TOOLCHAIN_ROOT");
        mergeRoot != nullptr && mergeRoot[0] != '\0') {
        return (std::filesystem::path(mergeRoot) / "rustup").string();
    }
    if (const passwd* pw = getpwuid(getuid()); pw != nullptr && pw->pw_dir != nullptr && pw->pw_dir[0] == '/') {
        return std::string(pw->pw_dir) + "/.rustup";
    }
    if (const char* rustupHomeEnv = std::getenv("RUSTUP_HOME"); rustupHomeEnv != nullptr && rustupHomeEnv[0] != '\0') {
        return std::string(rustupHomeEnv);
    }
    if (const char* homeEnv = std::getenv("HOME"); homeEnv != nullptr && homeEnv[0] != '\0') {
        return std::string(homeEnv) + "/.rustup";
    }
    return {};
}

// The targets a `rust-toolchain.toml` pins, sorted: their order changes no build. The list may span lines, and a
// list scripts/rust_toolchain.py refuses is refused here too.
std::vector<std::string> pinnedRustTargets(const std::string& document)
{
    const auto refuse = [] {
        throw std::runtime_error("Expected targets in rust-toolchain.toml to be a list of quoted Rust target names");
    };
    std::istringstream lines(document);
    std::optional<std::string> list;
    bool open = false;
    for (std::string line; std::getline(lines, line);) {
        // No target name holds a '#', so one always starts a comment here.
        line.resize(std::min(line.size(), line.find('#')));
        if (!open) {
            const auto equal = line.find('=');
            if (equal == std::string::npos || trimAscii(std::string_view(line).substr(0, equal)) != "targets") {
                continue;
            }
            if (list) {
                refuse();
            }
            list.emplace();
            line.erase(0, equal + 1);
        }
        *list += line + " ";
        open = line.find(']') == std::string::npos;
    }
    if (!list) {
        return {};
    }
    const auto value = trimAscii(*list);
    if (value.size() < 2 || value.front() != '[' || value.back() != ']') {
        refuse();
    }
    std::set<std::string> targets;
    std::istringstream names(value.substr(1, value.size() - 2));
    for (std::string name; std::getline(names, name, ',');) {
        name = trimAscii(name);
        if (name.empty() && names.eof()) {
            break;
        }
        if (name.size() < 3 || (name.front() != '"' && name.front() != '\'') || name.back() != name.front()) {
            refuse();
        }
        name = name.substr(1, name.size() - 2);
        // rustup takes "all" for every target there is.
        if (name.size() > 64 || name.front() == '-' || name.front() == '_' || name == "all" ||
            name.find_first_not_of("abcdefghijklmnopqrstuvwxyz0123456789_-") != std::string::npos ||
            !targets.insert(name).second) {
            refuse();
        }
    }
    return {targets.begin(), targets.end()};
}

// `rustup target add` and `remove` change only `lib/rustlib` inside a release's own toolchain directory, whose name
// ends in the host triple.
std::vector<FileStamp> rustlibStamps(const std::string& rustupHome, const std::string& channel)
{
    std::map<std::string, FileStamp> stamps;
    std::error_code error;
    for (std::filesystem::directory_iterator entry(rustupHome + "/toolchains", error), end; !error && entry != end;
         entry.increment(error)) {
        if (startsWith(entry->path().filename().string(), channel + "-")) {
            const auto rustlib = (entry->path() / "lib" / "rustlib").string();
            stamps.emplace(rustlib, statStamp(rustlib));
        }
    }
    std::vector<FileStamp> ordered;
    for (const auto& [path, stamp] : stamps) {
        ordered.push_back(stamp);
    }
    return ordered;
}

LocalEnvCache& localEnvCache()
{
    static LocalEnvCache cache;
    return cache;
}

bool parsePackageVersionLine(std::string_view line, std::string_view backend, std::string& name, std::string& version)
{
    if (backend == "dpkg") {
        const auto firstTab = line.find('\t');
        if (firstTab == std::string_view::npos) {
            return false;
        }
        const auto secondTab = line.find('\t', firstTab + 1);
        if (secondTab == std::string_view::npos) {
            return false;
        }
        const auto status = line.substr(secondTab + 1);
        version = std::string(line.substr(firstTab + 1, secondTab - firstTab - 1));
        if (!(startsWith(status, "ii") || startsWith(status, "hi")) || version.empty()) {
            return false;
        }
        name = std::string(line.substr(0, firstTab));
        return true;
    }
    if (backend == "pacman" || backend == "dnf") {
        const char delim = (backend == "pacman") ? ' ' : '\t';
        const auto sep = line.find(delim);
        if (sep == std::string_view::npos) {
            return false;
        }
        name = std::string(line.substr(0, sep));
        version = trimAscii(line.substr(sep + 1));
        return !version.empty();
    }
    return false;
}

}

std::map<std::string, std::string> parseOsRelease(std::string_view text)
{
    std::map<std::string, std::string> os;
    std::istringstream stream{std::string(text)};
    for (std::string line; std::getline(stream, line);) {
        const auto trimmed = trimAscii(line);
        if (trimmed.empty() || trimmed.front() == '#') {
            continue;
        }
        const auto equal = trimmed.find('=');
        if (equal == std::string::npos) {
            continue;
        }
        auto value = trimAscii(std::string_view(trimmed).substr(equal + 1));
        if (value.size() >= 2 && (value.front() == '"' || value.front() == '\'') && value.back() == value.front()) {
            value = value.substr(1, value.size() - 2);
        }
        os.emplace(trimmed.substr(0, equal), std::move(value));
    }
    return os;
}

HostProfileMatch matchHostProfile(const std::string& requirementsJson,
                                  const std::map<std::string, std::string>& osRelease)
{
    using Json = nlohmann::json;
    using Strings = std::vector<std::string>;
    HostProfileMatch match;
    const auto requirements = Json::parse(requirementsJson);
    if (!requirements.is_object()) {
        throw std::runtime_error("Expected a JSON object in config/host-requirements.json");
    }
    const auto getOs = [&](const std::string& key) -> std::string {
        const auto it = osRelease.find(key);
        return it == osRelease.end() ? std::string{} : it->second;
    };
    const auto matchesRule = [&](const Json& rule) {
        const auto id = getOs("ID");
        const auto versionId = getOs("VERSION_ID");
        const auto ubuntuCodename = getOs("UBUNTU_CODENAME");
        if (rule.at("id") != id ||
            (rule.contains("version_id") && rule["version_id"] != versionId) ||
            (rule.contains("version_id_prefix") &&
             rule["version_id_prefix"] != versionId.substr(0, versionId.find('.'))) ||
            (rule.contains("ubuntu_codename") && rule["ubuntu_codename"] != ubuntuCodename)) {
            return false;
        }
        if (!rule.contains("id_like")) {
            return true;
        }
        std::istringstream families(getOs("ID_LIKE"));
        return std::any_of(std::istream_iterator<std::string>(families), std::istream_iterator<std::string>(),
                           [&](const auto& family) { return rule["id_like"] == family; });
    };

    if (requirements.value("schema", 0) != 3) {
        throw std::runtime_error("config/host-requirements.json must declare schema 3");
    }
    Json profile = Json::object();
    const auto memberRule = [&](const Json& rule) {
        if (rule.at("id") != getOs("ID")) {
            return false;
        }
        if (!rule.contains("id_like")) {
            return true;
        }
        std::istringstream families(getOs("ID_LIKE"));
        return std::any_of(std::istream_iterator<std::string>(families), std::istream_iterator<std::string>(),
                           [&](const auto& family) { return rule["id_like"] == family; });
    };
    std::vector<std::pair<const Json*, const Json*>> familyMatches;
    std::unordered_set<std::string> allReleaseIds;
    for (const auto& candidate : requirements.at("profiles")) {
        for (const auto& rel : candidate.at("releases")) {
            allReleaseIds.insert(rel.at("id").get<std::string>());
        }
        if (candidate.contains("family") && candidate["family"].is_array()) {
            for (const auto& frule : candidate.at("family")) {
                if (memberRule(frule)) {
                    familyMatches.emplace_back(&candidate, &frule);
                }
            }
        }
    }
    if (familyMatches.size() == 1) {
        const Json& candidate = *familyMatches.front().first;
        const Json& familyRule = *familyMatches.front().second;
        for (const auto& releaseProfile : candidate.at("releases")) {
            const auto& rules = releaseProfile.at("matches");
            if (!std::any_of(rules.begin(), rules.end(), matchesRule)) {
                continue;
            }
            if (!match.profileId.empty()) {
                throw std::runtime_error("More than one host profile matches this machine");
            }
            profile = candidate;
            match.profileId = releaseProfile.at("id").get<std::string>();
            if (releaseProfile.contains("packages")) {
                profile["packages"].update(releaseProfile.at("packages"));
            }
        }
        if (match.profileId.empty()) {
            const auto releaseFrom = familyRule.value("release_from", std::string{});
            std::string value;
            if (releaseFrom == "version_id") {
                value = getOs("VERSION_ID");
            } else if (releaseFrom == "ubuntu_codename") {
                value = getOs("UBUNTU_CODENAME");
            }
            const auto synthesized = candidate.at("id").get<std::string>() + "-" + value;
            if (!value.empty() && validProfileId(synthesized) && allReleaseIds.count(synthesized) == 0) {
                profile = candidate;
                match.profileId = synthesized;
            }
        }
    } else if (familyMatches.empty()) {
        // Fallback for minimal schema-3 fixtures without family rules: match releases directly.
        for (const auto& candidate : requirements.at("profiles")) {
            for (const auto& releaseProfile : candidate.at("releases")) {
                const auto& rules = releaseProfile.at("matches");
                if (!std::any_of(rules.begin(), rules.end(), matchesRule)) {
                    continue;
                }
                if (!match.profileId.empty()) {
                    throw std::runtime_error("More than one host profile matches this machine");
                }
                profile = candidate;
                match.profileId = releaseProfile.at("id").get<std::string>();
                if (releaseProfile.contains("packages")) {
                    profile["packages"].update(releaseProfile.at("packages"));
                }
            }
        }
    }
    match.supported = !match.profileId.empty();

    match.backend = profile.value("backend", std::string("dpkg"));
    match.buildPackages = profile.value("test_environment", Strings{});
    const auto needs = profile.value("packages", Json::object());
    for (const auto& [need, entry] : needs.items()) {
        if (entry.contains("gap")) {
            match.needPackages.emplace(need, std::nullopt);
        } else if (entry.contains("not_applicable")) {
            match.needPackages.emplace(need, Strings{});
        } else {
            auto names = entry.value("alternatives", Strings{});
            names.insert(names.begin(), entry.at("name").get<std::string>());
            match.needPackages.emplace(need, std::move(names));
        }
    }
    return match;
}

bool validPackageName(std::string_view name, std::string_view backend)
{
    if (name.empty() || name.size() > 128) {
        return false;
    }
    const auto isLower = [](char c) { return c >= 'a' && c <= 'z'; };
    const auto isUpper = [](char c) { return c >= 'A' && c <= 'Z'; };
    const auto isDigit = [](char c) { return c >= '0' && c <= '9'; };
    if (backend == "dpkg") {
        if (!(isLower(name.front()) || isDigit(name.front()))) {
            return false;
        }
        return name.find_first_not_of("abcdefghijklmnopqrstuvwxyz0123456789.+-:") == std::string_view::npos;
    }
    if (backend == "pacman") {
        const char first = name.front();
        if (!(isLower(first) || isUpper(first) || isDigit(first) || first == '_' || first == '@' || first == '+')) {
            return false;
        }
        return name.find_first_not_of("abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789+._@-") ==
            std::string_view::npos;
    }
    if (backend == "dnf") {
        const char first = name.front();
        if (!(isLower(first) || isUpper(first) || isDigit(first) || first == '_')) {
            return false;
        }
        return name.find_first_not_of("abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789._+-") ==
            std::string_view::npos;
    }
    return false;
}

std::string upstreamPackageVersion(std::string_view version, std::string_view backend)
{
    // Debian [epoch:]upstream[-revision], Arch [epoch:]pkgver-pkgrel, rpm [epoch:]version-release:
    // every revision follows the last hyphen; preserve epoch and native versions without a hyphen.
    if (backend != "dpkg" && backend != "pacman" && backend != "dnf") {
        return std::string(version);
    }
    const auto hyphen = version.rfind('-');
    return std::string(hyphen == std::string_view::npos ? version : version.substr(0, hyphen));
}

std::vector<std::string> packageQueryCommand(std::string_view backend, const std::vector<std::string>& packages)
{
    for (const auto& name : packages) {
        if (!validPackageName(name, backend)) {
            throw std::runtime_error("Invalid " + std::string(backend) + " package name " + name);
        }
    }
    std::vector<std::string> command;
    if (backend == "dpkg") {
        command = {"env", "LC_ALL=C", "dpkg-query", "-W",
                   "-f=${Package}\t${Version}\t${db:Status-Abbrev}\n", "--"};
    } else if (backend == "pacman") {
        command = {"env", "LC_ALL=C", "pacman", "-Q", "--"};
    } else if (backend == "dnf") {
        command = {"env", "LC_ALL=C", "rpm", "-q",
                   "--queryformat=%{NAME}\t%|EPOCH?{%{EPOCH}:}:{}|%{VERSION}-%{RELEASE}\n", "--"};
    } else {
        throw std::runtime_error("Unsupported package backend: " + std::string(backend));
    }
    command.insert(command.end(), packages.begin(), packages.end());
    return command;
}

std::map<std::string, std::string> parsePackageVersionsOutput(std::string_view output, std::string_view backend,
                                                              const std::unordered_set<std::string>& wanted)
{
    std::map<std::string, std::string> versions;
    std::istringstream lines{std::string(output)};
    for (std::string line; std::getline(lines, line);) {
        std::string name, version;
        if (line.empty() || !parsePackageVersionLine(line, backend, name, version)) {
            continue;
        }
        if (wanted.count(name) != 0) {
            versions[name] = std::move(version);
        } else if (backend == "dpkg") {
            if (const auto colon = name.find(':'); colon != std::string::npos) {
                const auto base = name.substr(0, colon);
                if (wanted.count(base) != 0) {
                    versions[base] = std::move(version);
                }
            }
        }
    }
    return versions;
}

std::map<std::string, std::string> parseAllPackageVersionsOutput(std::string_view output, std::string_view backend)
{
    std::map<std::string, std::string> versions;
    std::istringstream lines{std::string(output)};
    for (std::string line; std::getline(lines, line);) {
        if (!line.empty() && line.back() == '\r') {
            line.pop_back();
        }
        std::string name, version;
        if (line.empty() || !parsePackageVersionLine(line, backend, name, version) || name.empty()) {
            continue;
        }
        versions[name] = version;
        if (backend == "dpkg") {
            if (const auto colon = name.find(':'); colon != std::string::npos) {
                const auto base = name.substr(0, colon);
                if (!base.empty()) {
                    versions.try_emplace(base, version);
                }
            }
        }
    }
    return versions;
}

bool isLocalOnlyDependencyJob(std::string_view jobId, std::string_view kind, std::string_view command)
{
    if (kind != "check") {
        return false;
    }
    return startsWith(jobId, "osv-") ||
        command.find("dependency_security.py") != std::string_view::npos ||
        command.find("SEEDDESK_CRATE_STANDING_SUPPLIED") != std::string_view::npos;
}

std::map<std::string, std::string> xserverResourcePaths()
{
    const auto ownership = currentRootOwnership();
    const auto pick = [&](const std::array<const char*, 3>& candidates) -> std::string {
        for (const char* candidate : candidates) {
            if (verifiedRootPath(candidate, RootPathLeaf::Directory, "The X font directory", ownership)) {
                return candidate;
            }
        }
        return candidates.front();
    };
    constexpr std::array<const char*, 3> fontDirs{
        "/usr/share/fonts/X11/misc", "/usr/share/fonts/misc", "/usr/share/X11/fonts/misc"
    };
    constexpr std::array<const char*, 3> encodingDirs{
        "/usr/share/fonts/X11/encodings", "/usr/share/fonts/encodings", "/usr/share/X11/fonts/encodings"
    };
    return {{"encodings", pick(encodingDirs)}, {"fonts", pick(fontDirs)}};
}

const std::vector<RustupCandidate>& systemRustupCandidates()
{
    // Must stay in sync with config/rustup-selector.json and root/config/rustup-selector.json
    // (enforced by test).
    static const std::vector<RustupCandidate> candidates{
        {"/usr/bin/rustup", ""},
        {"/usr/bin/rustup-init", "rustup"},
    };
    return candidates;
}

std::optional<std::vector<std::string>> resolveRustupCommandFrom(const std::vector<RustupCandidate>& candidates,
                                                                 const std::vector<std::string>& rustupArgs)
{
    const auto ownership = currentRootOwnership();
    for (const auto& candidate : candidates) {
        // Only absence moves on: a present candidate that fails the walk stops the selection.
        if (!verifiedRootPath(candidate.path, RootPathLeaf::Executable, "The system rustup", ownership)) {
            continue;
        }
        std::vector<std::string> command;
        if (!candidate.argv0.empty()) {
            command = {"/usr/bin/bash", "-p", "-c", "exec -a \"$0\" \"$@\"", candidate.argv0, candidate.path};
        } else {
            command = {candidate.path};
        }
        command.insert(command.end(), rustupArgs.begin(), rustupArgs.end());
        return command;
    }
    return std::nullopt;
}

std::optional<std::vector<std::string>> resolveRustupCommand(const std::vector<std::string>& rustupArgs,
                                                             const std::string& rustupForTests)
{
    if (!rustupForTests.empty()) {
        std::vector<std::string> command{rustupForTests};
        command.insert(command.end(), rustupArgs.begin(), rustupArgs.end());
        return command;
    }
    return resolveRustupCommandFrom(systemRustupCandidates(), rustupArgs);
}

std::string rustupForTestsFromEnvironment()
{
    const char* value = std::getenv("SDSCHEDULER_RUSTUP_FOR_TESTS");
    return value != nullptr ? std::string(value) : std::string{};
}

std::string computeFlakeKey(std::string_view jobIdentityJson, std::string_view verdictEnvJson,
                            std::string_view path, std::string_view blobOid)
{
    const nlohmann::json doc{
        {"schema", 2},
        {"flake", true},
        {"definition", nlohmann::json::parse(jobIdentityJson)},
        {"environment", nlohmann::json::parse(verdictEnvJson)},
        {"file", nlohmann::json::array({path, blobOid})},
    };
    return sha256Hex(doc.dump(-1, ' ', true));
}

std::vector<std::string> envProbeSandboxCommand(const EnvProbeSandboxSpec& spec)
{
    const std::string normWorktree = normalizeSandboxPath(spec.worktree.path);
    if (normWorktree.empty() || normWorktree.front() != '/') {
        throw std::runtime_error("Planning probe sandbox requires an absolute worktree path");
    }
    // Unshare the network namespace as well: every capability probe and guest planning-identity check is
    // strictly local (reading host files, local package databases, and the VM cache), and the loopback
    // networking probe creates its own private network namespace.
    auto command = userNamespacePrefix();
    command.insert(command.end(), {
        spec.bwrapPath.empty() ? std::string(kDefaultEnvProbeBwrapPath) : spec.bwrapPath,
        "--unshare-user",
        "--unshare-ipc",
        "--unshare-pid",
        "--unshare-uts",
        "--unshare-net",
        "--die-with-parent",
        "--new-session",
        "--clearenv",
    });
    const auto hostRoot = keptHostFoldersRoot();
    command.insert(command.end(), hostRoot.begin(), hostRoot.end());
    command.insert(command.end(), {"--dev", "/dev"});

    std::string devicesEnv;
    for (const auto& device : spec.devices) {
        if (device.empty()) {
            continue;
        }
        command.push_back("--dev-bind-try");
        command.push_back(device);
        command.push_back(device);
        if (!devicesEnv.empty()) {
            devicesEnv.push_back(':');
        }
        devicesEnv += device;
    }

    command.insert(command.end(), {
        "--proc", "/proc",
        "--tmpfs", "/run",
        "--tmpfs", "/tmp",
        "--tmpfs", "/var/tmp",
    });

    enum class MountKind : int
    {
        RoBind = 0,
        MaskDir = 1,
        MaskFile = 2,
        RoBindTry = 3,
        RoBindOverride = 4,
    };
    struct MountEntry
    {
        std::size_t depth = 0;
        MountKind kind = MountKind::RoBind;
        std::string source;
        std::string path;
    };
    std::vector<MountEntry> mounts;
    std::set<std::string> roBinds;
    const auto addRoBind = [&](const std::string& raw) {
        const auto norm = normalizeSandboxPath(raw);
        if (!norm.empty() && norm.front() == '/' && roBinds.insert(norm).second) {
            mounts.push_back({sandboxPathDepth(norm), MountKind::RoBind, norm, norm});
        }
    };
    std::vector<HeldPlace> checkedPlaces;
    addRoBind(normWorktree);
    checkedPlaces.push_back(HeldPlace{normWorktree, spec.worktree.device, spec.worktree.inode});
    addRoBind(spec.commonGitDir);
    for (const auto& dir : spec.extraGitDirs) {
        addRoBind(dir);
    }
    for (const auto& checkout : spec.assetCheckouts) {
        const auto norm = normalizeSandboxPath(checkout.path);
        if (!norm.empty() && norm.front() == '/') {
            addRoBind(norm);
            checkedPlaces.push_back(HeldPlace{norm, checkout.device, checkout.inode});
        }
    }
    for (const auto& commonDir : spec.assetCommonGitDirs) {
        addRoBind(commonDir);
    }

    std::set<std::string> maskDirs;
    for (const auto& dir : spec.maskedSeeddeskDirs) {
        const auto norm = normalizeSandboxPath(dir);
        if (!norm.empty() && norm.front() == '/' && maskDirs.insert(norm).second) {
            mounts.push_back({sandboxPathDepth(norm), MountKind::MaskDir, {}, norm});
        }
    }
    std::set<std::string> maskFiles;
    for (const auto& file : spec.maskedSeeddeskFiles) {
        const auto norm = normalizeSandboxPath(file);
        if (!norm.empty() && norm.front() == '/' && maskDirs.count(norm) == 0 && maskFiles.insert(norm).second) {
            mounts.push_back({sandboxPathDepth(norm), MountKind::MaskFile, "/dev/null", norm});
        }
    }

    const std::string normVmCache = normalizeSandboxPath(spec.vmCache);
    if (!normVmCache.empty() && normVmCache.front() == '/' && roBinds.count(normVmCache) == 0) {
        mounts.push_back({sandboxPathDepth(normVmCache), MountKind::RoBindTry, normVmCache, normVmCache});
    }

    static constexpr std::array<const char*, 11> kProtectedSystemRoots{
        "/bin", "/boot", "/dev", "/etc", "/lib", "/lib64", "/proc", "/sbin", "/sys", "/usr", "/var/lib",
    };
    std::map<std::string, std::string> overrideSources;
    for (const auto& [rawSource, rawDest] : spec.roBindOverrides) {
        const std::string normSource = normalizeSandboxPath(rawSource);
        const std::string normDest = normalizeSandboxPath(rawDest);
        if (normSource.empty() || normSource.front() != '/' || normDest.empty() || normDest.front() != '/') {
            throw std::runtime_error("Planning probe sandbox read-only override requires absolute paths");
        }
        const std::filesystem::path destPath(normDest);
        const bool protectedSystem = normDest == "/" ||
            std::any_of(kProtectedSystemRoots.begin(), kProtectedSystemRoots.end(),
                        [&](const char* root) { return isWithin(destPath, root); });
        const bool maskedRoot = normDest == "/home" || normDest == "/root" || normDest == "/run" ||
            normDest == "/tmp" || normDest == "/var/tmp";
        if (protectedSystem || maskedRoot) {
            throw std::runtime_error("Planning probe sandbox refuses read-only override targeting protected path: " +
                                     normDest);
        }
        for (const auto& masked : maskDirs) {
            if (isWithin(destPath, masked) || isWithin(masked, destPath)) {
                throw std::runtime_error("Planning probe sandbox refuses read-only override targeting masked path: " +
                                         normDest);
            }
        }
        for (const auto& masked : maskFiles) {
            if (isWithin(destPath, masked) || isWithin(masked, destPath)) {
                throw std::runtime_error("Planning probe sandbox refuses read-only override targeting masked path: " +
                                         normDest);
            }
        }
        for (const auto& bound : roBinds) {
            if (isWithin(bound, destPath)) {
                throw std::runtime_error("Planning probe sandbox refuses read-only override replacing bound root: " +
                                         normDest);
            }
        }
        if (!normVmCache.empty() && normVmCache.front() == '/' &&
            (isWithin(normVmCache, destPath) || isWithin(destPath, normVmCache))) {
            throw std::runtime_error("Planning probe sandbox refuses read-only override overlapping VM cache: " +
                                     normDest);
        }
        if (const auto [it, inserted] = overrideSources.emplace(normDest, normSource); !inserted) {
            if (it->second != normSource) {
                throw std::runtime_error("Planning probe sandbox received conflicting read-only overrides for " +
                                         normDest);
            }
            continue;
        }
        mounts.push_back({sandboxPathDepth(normDest), MountKind::RoBindOverride, normSource, normDest});
    }

    // Sort shallower paths first so ancestor binds precede child masks/overrides and masks precede
    // re-exposed children.
    std::sort(mounts.begin(), mounts.end(), [](const MountEntry& lhs, const MountEntry& rhs) {
        if (lhs.depth != rhs.depth) {
            return lhs.depth < rhs.depth;
        }
        if (lhs.kind != rhs.kind) {
            return static_cast<int>(lhs.kind) < static_cast<int>(rhs.kind);
        }
        return lhs.path < rhs.path;
    });
    for (const auto& entry : mounts) {
        switch (entry.kind) {
        case MountKind::RoBind:
            command.push_back("--ro-bind");
            command.push_back(entry.source);
            command.push_back(entry.path);
            break;
        case MountKind::MaskDir:
            command.push_back("--tmpfs");
            command.push_back(entry.path);
            break;
        case MountKind::MaskFile:
            command.push_back("--ro-bind");
            command.push_back(entry.source);
            command.push_back(entry.path);
            break;
        case MountKind::RoBindTry:
            command.push_back("--ro-bind-try");
            command.push_back(entry.source);
            command.push_back(entry.path);
            break;
        case MountKind::RoBindOverride:
            command.push_back("--ro-bind");
            command.push_back(entry.source);
            command.push_back(entry.path);
            break;
        }
    }

    std::set<std::string> seenCgroups;
    std::vector<std::string> cgroups;
    for (const auto& cg : spec.cgroupBinds) {
        const auto norm = normalizeSandboxPath(cg);
        if (!norm.empty() && norm.front() == '/' && seenCgroups.insert(norm).second) {
            cgroups.push_back(norm);
        }
    }
    std::sort(cgroups.begin(), cgroups.end(), [](const std::string& lhs, const std::string& rhs) {
        const auto ld = sandboxPathDepth(lhs);
        const auto rd = sandboxPathDepth(rhs);
        return ld != rd ? ld < rd : lhs < rhs;
    });
    for (const auto& cg : cgroups) {
        command.push_back("--bind");
        command.push_back(cg);
        command.push_back(cg);
    }

    command.insert(command.end(), {
        "--remount-ro", "/",
        "--setenv", "PATH", "/usr/local/bin:/usr/bin:/bin",
        "--setenv", "LC_ALL", "C.UTF-8",
        "--setenv", "SEEDDESK_JOB_SANDBOX_DEVICES", devicesEnv,
    });
    if (spec.workerCgroupEnv && !spec.workerCgroupEnv->empty()) {
        command.insert(command.end(), {"--setenv", "SEEDDESK_TEST_WORKER_CGROUP", *spec.workerCgroupEnv});
    }

    command.insert(command.end(), {"--chdir", normWorktree, "--"});
    const std::vector<std::string> innerCommand = !spec.probeCommand.empty()
        ? spec.probeCommand
        : std::vector<std::string>{"/usr/bin/python3", "-I", "-B", "scripts/sdscheduler_env_probe.py"};
    const auto checkedTail = heldPlacesCheckCommand(checkedPlaces, innerCommand);
    command.insert(command.end(), checkedTail.begin(), checkedTail.end());
    return command;
}

ScopedEnvProbeSandboxBinaryForTest::ScopedEnvProbeSandboxBinaryForTest(std::string bwrapPath)
{
    auto& state = envProbeSandboxBinaryState();
    const std::lock_guard lock(state.mutex);
    previous = std::move(state.bwrapPath);
    state.bwrapPath = std::move(bwrapPath);
}

ScopedEnvProbeSandboxBinaryForTest::~ScopedEnvProbeSandboxBinaryForTest()
{
    auto& state = envProbeSandboxBinaryState();
    const std::lock_guard lock(state.mutex);
    state.bwrapPath = std::move(previous);
}

ScopedDirtyOverlayReadHookForTest::ScopedDirtyOverlayReadHookForTest(DirtyOverlayReadHookForTest hook)
{
    auto& state = dirtyOverlayReadHookState();
    const std::lock_guard lock(state.mutex);
    previous = std::move(state.hook);
    state.hook = std::move(hook);
}

ScopedDirtyOverlayReadHookForTest::~ScopedDirtyOverlayReadHookForTest()
{
    auto& state = dirtyOverlayReadHookState();
    const std::lock_guard lock(state.mutex);
    state.hook = std::move(previous);
}

namespace {

std::vector<QueueItem> selectJobsImpl(const std::string& baseCommit, const std::string& path,
                                      const std::vector<AssetRepository>& assetRepositories,
                                      const Proofs& proofs, TestCases* selectedTestCases,
                                      std::vector<ExecutionCheckout>* selectedCheckouts,
                                      const SelectionOptions& selectionOptions,
                                      std::optional<std::string>* hostRequirementsOut,
                                      PlanSummary* planOut,
                                      FlakePlanSummary* flakePlanOut,
                                      const FlakeRepairFilter* flakeRepairsIn)
{
    const FlakeRepairFilter* const flakeRepairs = flakeRepairsIn != nullptr && *flakeRepairsIn ? flakeRepairsIn : nullptr;
    using Json = nlohmann::json;
    using Strings = std::vector<std::string>;
    using FileIdentity = std::array<std::string, 2>;
    constexpr auto definitionsFile = "TestJobDefinitions.json";
    constexpr auto requirementsFile = "config/host-requirements.json";
    constexpr auto capabilitiesFile = "config/test-capabilities.json";
    constexpr auto toolchainFile = "rust-toolchain.toml";

    const bool ignoreProofs = selectionOptions.ignoreProofs;
    const bool selectAll = selectionOptions.selectAll;
    const bool hasJobSpecs = !selectionOptions.jobSpecs.empty();
    const bool explicitMode = !selectionOptions.explicitJobs.empty() || hasJobSpecs;
    const bool dirtyMode = selectionOptions.dirty;
    const std::size_t repeatCount = selectionOptions.repeat == 0 ? 1 : selectionOptions.repeat;
    if (repeatCount > 1000) {
        throw std::runtime_error("Repeat count must be between 1 and 1000");
    }
    if (hasJobSpecs && (!selectionOptions.explicitJobs.empty() || repeatCount > 1)) {
        throw std::runtime_error("job_specs cannot be combined with explicit jobs or repeat > 1");
    }
    for (const auto& [envKey, envVal] : selectionOptions.extraEnv) {
        if (!validExtraEnvName(envKey) || envVal.find('\0') != std::string::npos) {
            throw std::runtime_error("Invalid or reserved environment variable name: " + envKey);
        }
    }
    for (const auto& spec : selectionOptions.jobSpecs) {
        if (spec.jobId.empty() || spec.occurrenceId.empty()) {
            throw std::runtime_error("Each job_specs entry requires non-empty job and occurrence");
        }
        for (const auto& [envKey, envVal] : spec.extraEnv) {
            if (!validExtraEnvName(envKey) || envVal.find('\0') != std::string::npos) {
                throw std::runtime_error("Invalid or reserved environment variable name: " + envKey);
            }
        }
    }

    const auto capture = [](const std::string& command, int maxAllowedExit = 0) {
        const auto close = [](FILE* pipe) { pclose(pipe); };
        std::unique_ptr<FILE, decltype(close)> pipe(popen(command.c_str(), "r"), close);
        if (!pipe) {
            throw std::runtime_error("Could not start " + command);
        }
        std::string output;
        std::array<char, 16384> buffer;
        while (const auto count = std::fread(buffer.data(), 1, buffer.size(), pipe.get())) {
            output.append(buffer.data(), count);
        }
        const bool readFailed = std::ferror(pipe.get());
        const int status = pclose(pipe.release());
        if (readFailed || status == -1 || !WIFEXITED(status) ||
            WEXITSTATUS(status) > maxAllowedExit) {
            throw std::runtime_error("Command failed while selecting Test Jobs: " + command);
        }
        return output;
    };
    const auto captureArgs = [](const std::vector<std::string>& args, const std::string& input = {},
                                int maxAllowedExit = 0) {
        const auto out = runLocal(args, input);
        if (out.status < 0 || out.status > maxAllowedExit) {
            throw std::runtime_error("Command failed while selecting Test Jobs: " + joinCommand(args));
        }
        return out.text;
    };

    // Each tree a request names, opened once: Git runs on it only through `treeGit`.
    std::map<std::string, PlannedTree> plannedTrees;
    const auto treeOf = [&](const std::string& checkout) -> const PlannedTree& {
        auto found = plannedTrees.find(checkout);
        if (found == plannedTrees.end()) {
            found = plannedTrees.emplace(checkout, PlannedTree::open(checkout)).first;
        }
        return found->second;
    };
    const auto gitIn = [&](const std::string& checkout, std::vector<std::string> arguments,
                           GitPlace place = GitPlace::Repository, const std::string& input = {}) {
        const auto command = treeGit(treeOf(checkout), std::move(arguments), {place});
        const auto out = runTreeGit(command, input);
        if (out.status != 0) {
            throw std::runtime_error("Command failed while selecting Test Jobs: " + joinCommand(command.arguments) +
                                     (out.errors.empty() ? std::string{} : ": " + lastLine(out.errors)));
        }
        return out.text;
    };
    // `HEAD` is the tree's own; every other name, a shared branch among them, is the repository's.
    const auto placeOf = [](const std::string& ref) {
        return ref.rfind("HEAD", 0) == 0 ? GitPlace::OwnDirectory : GitPlace::Repository;
    };
    const auto resolve = [&](const std::string& checkout, const std::string& ref) {
        if (ref.empty() || ref.find('\0') != std::string::npos) {
            throw std::runtime_error("Expected a Git commit in " + checkout);
        }
        const auto revision = gitIn(checkout, {"rev-parse", "--verify", "--end-of-options", ref + "^{commit}"},
                                    placeOf(ref));
        return revision.empty() ? std::string{} : revision.substr(0, revision.size() - 1);
    };
    // Ignore dirty files inside nested repos, but still treat moved submodule commits as unclean.
    const auto isClean = [&](const std::string& checkout) {
        return gitIn(checkout, {"status", "--porcelain=v1", "-z", "--untracked-files=normal",
                                "--ignore-submodules=dirty"},
                     GitPlace::WorkTree)
            .empty();
    };
    const auto requireClean = [&](const std::string& checkout) {
        if (!isClean(checkout)) {
            throw std::runtime_error("Commit the changes in " + checkout + " before selecting its Test Jobs");
        }
    };
    if (path.empty() || path.find('\0') != std::string::npos) {
        throw std::runtime_error("Expected a Git worktree path");
    }
    const auto head = resolve(path, "HEAD");
    // A gate of a checkout with no base (canonical) compares HEAD with nothing: every job whose key has no proof is
    // pending, and so is every check of what changes outside the repository.
    const bool noBase = baseCommit.empty() && !selectAll && !explicitMode;
    const auto base = (selectAll || explicitMode || noBase) && baseCommit.empty() ? head : resolve(path, baseCommit);
    if (!dirtyMode && !selectionOptions.skipCleanCheck) {
        requireClean(path);
    }

    const auto sha256 = [](std::string_view bytes) { return sha256Hex(bytes); };
    // Proofs hash the compact JSON representation with ASCII escaping.
    const auto digest = [&](const Json& document) {
        return sha256(document.dump(-1, ' ', true));
    };

    struct Tree {
        std::map<std::string, FileIdentity> files;
        std::map<std::string, std::string> documents;
    };
    const auto isTrackedDocument = [&](const std::string& filename) {
        const auto basename = filename.substr(filename.find_last_of('/') + 1);
        return basename == "tjm.json" || basename == definitionsFile || basename == "test-capabilities.json" ||
            filename == requirementsFile || filename == toolchainFile;
    };
    const auto eraseTreeMatching = [](Tree& tree, const auto& pred) {
        for (auto it = tree.files.begin(); it != tree.files.end();) {
            it = pred(it->first) ? tree.files.erase(it) : std::next(it);
        }
        for (auto it = tree.documents.begin(); it != tree.documents.end();) {
            it = pred(it->first) ? tree.documents.erase(it) : std::next(it);
        }
    };
    std::unordered_map<std::string, std::string> blobs;
    const auto readTree = [&](Tree& tree, const std::string& checkout, const std::string& revision,
                              const std::string& prefix = "") {
        std::istringstream entries(gitIn(checkout, {"ls-tree", "-r", "-z", "--full-tree", revision}));
        std::vector<std::pair<std::string, std::string>> documents;
        Strings missing;
        std::unordered_set<std::string> queued;
        for (std::string entry; std::getline(entries, entry, '\0');) {
            const auto tab = entry.find('\t');
            std::istringstream header(entry.substr(0, tab));
            std::string mode, type, oid;
            if (tab == std::string::npos || !(header >> mode >> type >> oid)) {
                throw std::runtime_error("Invalid Git tree entry in " + revision);
            }
            const auto filename = prefix + entry.substr(tab + 1);
            if (!tree.files.emplace(filename, FileIdentity{mode, oid}).second) {
                throw std::runtime_error("Duplicate Git path " + filename);
            }
            if (!isTrackedDocument(filename)) {
                continue;
            }
            if (type != "blob" || (mode != "100644" && mode != "100755")) {
                throw std::runtime_error("Expected a regular configuration file at " + filename);
            }
            documents.emplace_back(filename, oid);
            if (blobs.count(oid) == 0 && queued.insert(oid).second) {
                missing.push_back(oid);
            }
        }

        if (!missing.empty()) {
            std::string batchInput;
            batchInput.reserve(missing.size() * 42);
            for (const auto& oid : missing) {
                batchInput += oid;
                batchInput.push_back('\n');
            }
            const auto output = gitIn(checkout, {"cat-file", "--batch"}, GitPlace::Repository, batchInput);
            std::size_t pos = 0;
            for (const auto& wantedOid : missing) {
                const auto newline = output.find('\n', pos);
                std::istringstream header(output.substr(pos, newline - pos));
                std::string oid, type;
                std::size_t length;
                if (newline == std::string::npos || !(header >> oid >> type >> length) ||
                    oid != wantedOid || type != "blob" || length >= output.size() - newline - 1 ||
                    output[newline + 1 + length] != '\n') {
                    throw std::runtime_error("Invalid Git blob response for " + wantedOid);
                }
                blobs.emplace(oid, output.substr(newline + 1, length));
                pos = newline + 2 + length;
            }
        }
        for (const auto& [filename, oid] : documents) {
            tree.documents.emplace(filename, blobs.at(oid));
        }
    };

    const auto applyAssetShadowing = [&](Tree& tree) {
        // Must stay in sync with SeedDesk's CompositeTree rule (`scripts/test_job_model.py`):
        // top-level asset-repo dirs with `seeddesk-app.toml` define its apps.
        // Duplicate app IDs across asset repos are refused, and any built-in `apps/<id>/` app
        // offered by an asset repo is shadowed.
        std::map<std::string, std::string> offered; // appId -> repository name
        for (const auto& [filename, identity] : tree.files) {
            static_cast<void>(identity);
            if (!startsWith(filename, "app-repositories/") || !endsWith(filename, "/seeddesk-app.toml")) {
                continue;
            }
            const auto rest = std::string_view(filename).substr(std::string_view("app-repositories/").size());
            const auto repoSlash = rest.find('/');
            if (repoSlash == std::string_view::npos) {
                continue;
            }
            const auto repoName = std::string(rest.substr(0, repoSlash));
            const auto afterRepo = rest.substr(repoSlash + 1);
            const auto appSlash = afterRepo.find('/');
            if (appSlash == std::string_view::npos) {
                continue;
            }
            if (afterRepo.substr(appSlash + 1) != "seeddesk-app.toml") {
                continue;
            }
            const auto appId = std::string(afterRepo.substr(0, appSlash));
            if (appId.empty() || appId.front() == '.') {
                continue;
            }
            const auto [existing, inserted] = offered.emplace(appId, repoName);
            if (!inserted && existing->second != repoName) {
                throw std::runtime_error("Asset repositories " + existing->second + " and " + repoName +
                                         " both offer the app " + appId);
            }
        }
        std::unordered_set<std::string> shadowed;
        for (const auto& [appId, repoName] : offered) {
            static_cast<void>(repoName);
            if (tree.files.count("apps/" + appId + "/seeddesk-app.toml") != 0) {
                shadowed.insert(appId);
            }
        }
        if (shadowed.empty()) {
            return;
        }
        const auto isShadowed = [&](const std::string& filename) {
            if (!startsWith(filename, "apps/")) {
                return false;
            }
            const auto rest = std::string_view(filename).substr(5);
            const auto slash = rest.find('/');
            if (slash == std::string_view::npos) {
                return false;
            }
            return shadowed.count(std::string(rest.substr(0, slash))) != 0;
        };
        eraseTreeMatching(tree, isShadowed);
    };
    const auto dropRootAppRepositories = [&](Tree& tree) {
        eraseTreeMatching(tree, [](const std::string& filename) { return startsWith(filename, "app-repositories/"); });
    };

    const auto overlayDirtyTree = [&](Tree& tree, const std::string& checkout, const std::string& prefix = "") {
        const auto status = runTreeGit(treeGit(treeOf(checkout),
                                               {"status", "--porcelain=v1", "-z", "--untracked-files=all",
                                                "--ignore-submodules=dirty"},
                                               {GitPlace::WorkTree}));
        if (status.status != 0) {
            throw std::runtime_error("Could not inspect dirty state of " + checkout + ": " + status.said());
        }
        const auto isReservedMountPath = [](std::string_view p) {
            return p == "target" || p.rfind("target/", 0) == 0 ||
                p == ".artifacts" || p.rfind(".artifacts/", 0) == 0 ||
                p == "tests/vm/cache" || p.rfind("tests/vm/cache/", 0) == 0 ||
                p == "tests/vm/artifacts" || p.rfind("tests/vm/artifacts/", 0) == 0;
        };
        const std::string& raw = status.text;
        std::size_t pos = 0;
        while (pos < raw.size()) {
            const auto nul = raw.find('\0', pos);
            if (nul == std::string::npos || nul < pos + 4) {
                break;
            }
            const char x = raw[pos];
            const char y = raw[pos + 1];
            const std::string rel = raw.substr(pos + 3, nul - (pos + 3));
            pos = nul + 1;
            if (x == 'R' || x == 'C' || y == 'R' || y == 'C') {
                const auto nul2 = raw.find('\0', pos);
                if (nul2 == std::string::npos) {
                    break;
                }
                const std::string origRel = raw.substr(pos, nul2 - pos);
                pos = nul2 + 1;
                if ((x == 'R' || y == 'R') && validRelativeSubpath(origRel) && !isReservedMountPath(origRel)) {
                    tree.files.erase(prefix + origRel);
                    tree.documents.erase(prefix + origRel);
                }
            }
            if (!validRelativeSubpath(rel) || isReservedMountPath(rel)) {
                continue;
            }
            const std::string filename = prefix + rel;
            const auto fullPath = std::filesystem::path(checkout) / rel;
            struct stat st{};
            if (lstat(fullPath.c_str(), &st) != 0) {
                tree.files.erase(filename);
                tree.documents.erase(filename);
                continue;
            }
            if (S_ISLNK(st.st_mode)) {
                std::error_code ec;
                const auto linkTarget = std::filesystem::read_symlink(fullPath, ec).string();
                if (isTrackedDocument(filename)) {
                    throw std::runtime_error("Expected a regular configuration file at " + filename);
                }
                tree.files[filename] = FileIdentity{"120000", "dirty:" + sha256(linkTarget)};
                tree.documents.erase(filename);
            } else if (S_ISREG(st.st_mode)) {
                invokeDirtyOverlayReadHookForTest(fullPath);
                const ScopedFd fd(::open(fullPath.c_str(), O_RDONLY | O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC));
                if (fd.get() < 0) {
                    const int err = errno;
                    if (err == ELOOP || err == ENXIO) {
                        throw std::runtime_error(fullPath.string() + " changed while SDScheduler read it; ask again.");
                    }
                    throw std::runtime_error("Could not read dirty file " + fullPath.string() + ": " +
                                             std::string(std::strerror(err)));
                }
                struct stat openedSt{};
                if (::fstat(fd.get(), &openedSt) != 0) {
                    const int err = errno;
                    throw std::runtime_error("Could not read dirty file " + fullPath.string() + ": " +
                                             std::string(std::strerror(err)));
                }
                if (!S_ISREG(openedSt.st_mode)) {
                    throw std::runtime_error(fullPath.string() + " changed while SDScheduler read it; ask again.");
                }
                std::string bytes;
                std::array<char, 65536> buffer{};
                while (true) {
                    const ssize_t count = ::read(fd.get(), buffer.data(), buffer.size());
                    if (count < 0) {
                        if (errno == EINTR) {
                            continue;
                        }
                        const int err = errno;
                        throw std::runtime_error("Could not read dirty file " + fullPath.string() + ": " +
                                                 std::string(std::strerror(err)));
                    }
                    if (count == 0) {
                        break;
                    }
                    bytes.append(buffer.data(), static_cast<std::size_t>(count));
                }
                const std::string mode = (openedSt.st_mode & S_IXUSR) ? "100755" : "100644";
                tree.files[filename] = FileIdentity{mode, "dirty:" + sha256(bytes)};
                if (isTrackedDocument(filename)) {
                    tree.documents[filename] = bytes;
                }
            }
        }
    };

    const bool treeOverride = !selectionOptions.headTree.empty() || !selectionOptions.assetTrees.empty();
    if (treeOverride && (dirtyMode || hasJobSpecs || selectionOptions.keyJobs.empty())) {
        throw std::runtime_error("A tree in place of HEAD is read only to key named jobs of a committed tree");
    }
    const auto objectName = [&](const std::string& checkout, const std::string& name) {
        if (name.empty() || name.find('\0') != std::string::npos || name.front() == '-') {
            throw std::runtime_error("Expected a Git tree or commit in " + checkout);
        }
        const auto tree = gitIn(checkout, {"rev-parse", "--verify", "--end-of-options", name + "^{tree}"},
                                placeOf(name));
        return tree.empty() ? std::string{} : tree.substr(0, tree.size() - 1);
    };
    Tree current, previous;
    readTree(current, path, selectionOptions.headTree.empty() ? head : objectName(path, selectionOptions.headTree));
    if (dirtyMode) {
        overlayDirtyTree(current, path);
    }
    if (!assetRepositories.empty()) {
        dropRootAppRepositories(current);
    }
    const bool compareBase = !selectAll && !explicitMode;
    if (compareBase && !noBase) {
        if (base == head && !dirtyMode) {
            previous = current;
        } else {
            readTree(previous, path, base);
            if (!assetRepositories.empty()) {
                dropRootAppRepositories(previous);
            }
        }
    }
    std::vector<ExecutionCheckout> checkouts{{path, head, {}, base}};
    std::unordered_set<std::string> names;
    // Asset repositories read with their uncommitted changes, by the directory their files lie below.
    Strings dirtyRepositoryDirectories;
    for (const auto& [name, checkout, assetBase, pinnedCommit] : assetRepositories) {
        if (!validLowerIdentifier(name)) {
            throw std::runtime_error("Invalid asset repository name: names have 1 to 64 characters from a-z, 0-9, "
                                     "'.', '_' and '-', starting with a letter or digit");
        }
        if (!names.insert(name).second) {
            throw std::runtime_error("Asset repository " + name + " is given twice");
        }
        if (!std::filesystem::path(checkout).is_absolute() || checkout.find('\0') != std::string::npos) {
            throw std::runtime_error("The checkout of asset repository " + name + " must be an absolute path");
        }
        const auto prefix = "app-repositories/" + name + "/";
        // A repository given as a commit of its clone stands for that commit: it is read there, never as a working
        // tree, also in a dirty request.
        if (pinnedCommit) {
            const auto found = runTreeGit(treeGit(treeOf(checkout), {"rev-parse", "--verify", "--quiet",
                                                                     "--end-of-options", *pinnedCommit + "^{commit}"}));
            if (found.status != 0 || withoutNewline(found.text) != *pinnedCommit) {
                throw std::runtime_error("Asset repository " + name + ": commit " + *pinnedCommit + " is not in " +
                                         checkout + ".");
            }
        }
        const auto assetHead = pinnedCommit ? *pinnedCommit : resolve(checkout, "HEAD");
        // A repository with uncommitted changes is read as its working tree: no key of a job its files reach
        // describes a commit, so those jobs run without reading or writing a proof.
        const auto assetTree = selectionOptions.assetTrees.find(name);
        const bool assetDirty =
            !dirtyMode && !pinnedCommit && assetTree == selectionOptions.assetTrees.end() && !isClean(checkout);
        readTree(current, checkout,
                 assetTree == selectionOptions.assetTrees.end() ? assetHead : objectName(checkout, assetTree->second),
                 prefix);
        if ((dirtyMode && !pinnedCommit) || assetDirty) {
            overlayDirtyTree(current, checkout, prefix);
        }
        if (assetDirty) {
            dirtyRepositoryDirectories.push_back(prefix.substr(0, prefix.size() - 1));
        }
        if (assetBase) {
            if (*assetBase != assetHead && resolve(checkout, *assetBase) != *assetBase) {
                throw std::runtime_error("Expected an exact base commit for asset repository " + name);
            }
            if (compareBase && !noBase) {
                if (*assetBase == assetHead && (!dirtyMode || pinnedCommit) && !assetDirty &&
                    assetTree == selectionOptions.assetTrees.end()) {
                    for (auto it = current.files.lower_bound(prefix);
                         it != current.files.end() && startsWith(it->first, prefix); ++it) {
                        previous.files.emplace(it->first, it->second);
                    }
                    for (auto it = current.documents.lower_bound(prefix);
                         it != current.documents.end() && startsWith(it->first, prefix); ++it) {
                        previous.documents.emplace(it->first, it->second);
                    }
                } else {
                    readTree(previous, checkout, *assetBase, prefix);
                }
            }
        }
        checkouts.push_back({checkout, assetHead, name, assetBase, assetDirty, pinnedCommit.has_value()});
    }
    if (!assetRepositories.empty()) {
        applyAssetShadowing(current);
        if (compareBase) {
            applyAssetShadowing(previous);
        }
    }

    const auto readJson = [](const Tree& tree, const std::string& filename) {
        try {
            auto document = Json::parse(tree.documents.at(filename));
            if (document.is_object()) {
                return document;
            }
        } catch (const Json::exception& error) {
            throw std::runtime_error(filename + ": " + error.what());
        }
        throw std::runtime_error("Expected a JSON object in " + filename);
    };
    const auto expandText = [](std::string value, const std::map<std::string, std::string>& parameters) {
        for (const auto& [name, replacement] : parameters) {
            const auto placeholder = "{" + name + "}";
            for (auto pos = value.find(placeholder); pos != std::string::npos;
                 pos = value.find(placeholder, pos + replacement.size())) {
                value.replace(pos, placeholder.size(), replacement);
            }
        }
        return value;
    };
    const auto expandTemplateEntry = [&](const Json& entry, const std::map<std::string, std::string>& values) {
        auto job = entry;
        for (auto& [field, value] : job.items()) {
            if (value.is_string()) {
                value = expandText(value.get<std::string>(), values);
            } else if (value.is_array()) {
                for (auto& item : value) {
                    if (item.is_string()) {
                        item = expandText(item.get<std::string>(), values);
                    }
                }
            }
        }
        return job;
    };

    struct Job {
        Json definition;
        Json identity;
        Json dependencyKeys;
        Json environment;
        Json additionalInputs;
        Strings dependencies;
        std::map<std::string, FileIdentity> inputs;
        // How each input file names the job: "" for a direct name, a group name for each group it came through.
        std::map<std::string, Strings> ways;
        // The definitions file that declares the job.
        std::string source;
        // The asset repository directories with uncommitted changes that reach the job: no commit's key describes
        // it, so no proof is read or written for it.
        Strings unkeyedBy;
        std::string definitionKey;
        std::optional<JobKey> queueKey;
        Strings capabilityRequirements;
        std::string capabilityContextJson;
        std::string hostCondition;
        std::string environmentDocJson;
        bool reusable = false;
        // A check of live data (a skip_hashing check): its pass proves nothing later.
        bool liveData = false;
        // Must run now: a live-data check, or a build whose outputs a queued job needs.
        bool mustRun = false;
    };
    struct Jobs {
        std::map<std::string, Job> byId;
        Strings order;
        // Every tracked file its entry flags as test-only (`"flake": true`).
        std::set<std::string> flaggedFiles;
        // Asset repository apps whose jobs could not be read, each with why, when the request skips them.
        Strings unreadableApps;
    };

    const auto addWay = [](Strings& ways, const std::string& way) {
        if (std::find(ways.begin(), ways.end(), way) == ways.end()) {
            ways.push_back(way);
        }
    };
    const auto readJobs = [&](const Tree& tree) {
        const auto root = readJson(tree, definitionsFile);
        auto groups = root.value("groups", Json::object());
        const auto hubs = root.value("hub_files", Strings{});
        const auto slots = root.value("app_job_slots", Json::object());
        const auto& rootJobs = root.at("jobs");
        if (!rootJobs.is_array() || !groups.is_object() || !slots.is_object()) {
            throw std::runtime_error("Invalid job definitions, groups or app slots");
        }

        Jobs result;
        Strings appDefinitions, externalDefinitions;
        for (const auto& [filename, content] : tree.documents) {
            if (!endsWith(filename, "/TestJobDefinitions.json")) {
                continue;
            }
            if (startsWith(filename, "apps/")) {
                appDefinitions.push_back(filename);
            } else if (startsWith(filename, "app-repositories/")) {
                externalDefinitions.push_back(filename);
            }
        }
        appDefinitions.insert(appDefinitions.end(), externalDefinitions.begin(), externalDefinitions.end());

        std::map<std::string, std::vector<Json>> after;
        std::map<std::string, std::string> sourceOf;
        for (const auto& filename : appDefinitions) {
            const bool builtin = startsWith(filename, "apps/");
            const auto directory = filename.substr(0, filename.find_last_of('/'));
            const auto idOffset = builtin ? 5 : directory.find('/', 17) + 1;
            auto app = directory.substr(idOffset);
            if (idOffset == 0 || app.empty() || app.find('/') != std::string::npos) {
                continue;
            }
            std::vector<Json> appJobs;
            auto memberships = Json::object();
            const auto appSlotOf = [&](const std::string& id) -> std::optional<std::string> {
                for (const auto& [prefix, anchor] : slots.items()) {
                    if (id == prefix + app || startsWith(id, prefix + app + "-")) {
                        return anchor.get<std::string>();
                    }
                }
                return std::nullopt;
            };
            try {
                const auto document = readJson(tree, filename);
                if (document.contains("standard_jobs") && document.at("standard_jobs").value("kind", std::string{}) == "theme") {
                    const auto themeTemplate = root.value("asset_job_template", Json::array());
                    if (builtin || themeTemplate.empty()) {
                        throw std::runtime_error("Missing asset theme job template for " + filename);
                    }
                    // A theme package has exactly the template's job, whose command is SeedDesk's own
                    // checker: a theme-only repository runs no command it wrote.
                    if (document.contains("jobs") || document.contains("groups")) {
                        throw std::runtime_error("A theme package declares no jobs or groups of its own: " + filename);
                    }
                    const auto repository = directory.substr(17, idOffset - 18);
                    std::string slug;
                    for (const char character : app) {
                        if (character != '-' || (!slug.empty() && slug.back() != '-')) {
                            slug.push_back(character);
                        }
                    }
                    if (!slug.empty() && slug.back() == '-') {
                        slug.pop_back();
                    }
                    const auto key = slug + "-" + sha256(repository + '\0' + app).substr(0, 16);
                    const std::map<std::string, std::string> values{
                        {"asset", app}, {"asset_key", key}, {"directory", directory},
                        {"repository_key", sha256(repository).substr(0, 16)},
                    };
                    for (const auto& entry : themeTemplate) {
                        auto job = expandTemplateEntry(entry, values);
                        for (const auto& group : entry.value("groups", Strings{})) {
                            memberships[expandText(group, values)].push_back(job.at("id"));
                        }
                        appJobs.push_back(std::move(job));
                    }
                    app = key;
                } else if (document.contains("standard_jobs")) {
                    const auto& standard = document.at("standard_jobs");
                    const auto uses = standard.value("uses", Strings{});
                    std::string unitArguments, unitCommands;
                    for (const auto& invocation : standard.at("unit").get<Strings>()) {
                        std::istringstream words(invocation);
                        std::string flag, crate, extra;
                        if (words >> flag >> crate && flag == "-p" && !(words >> extra) &&
                            std::find(uses.begin(), uses.end(), crate) != uses.end()) {
                            continue;
                        }
                        unitArguments += " --invocation='" + invocation + "'";
                        if (!unitCommands.empty()) {
                            unitCommands += "; ";
                        }
                        unitCommands += "cargo test " + invocation;
                    }

                    const auto& appTemplate = root.at("app_job_template");
                    if (!appTemplate.is_array() || appTemplate.empty() || unitCommands.empty()) {
                        throw std::runtime_error("Invalid standard job template or unit invocations in " + filename);
                    }
                    for (const auto& entry : appTemplate) {
                        const auto each = entry.value("each", std::string("app"));
                        const auto instances = each == "app" ? Json::array({Json::object()}) : standard.at(each);
                        if ((each != "app" && each != "tests" && each != "formatted") || !instances.is_array()) {
                            throw std::runtime_error("Invalid app job template in " + filename);
                        }
                        for (const auto& instance : instances) {
                            const std::map<std::string, std::string> values{
                                {"app", app}, {"directory", directory},
                                {"unit_arguments", unitArguments}, {"unit_commands", unitCommands},
                                {"suffix", instance.value("suffix", std::string{})},
                                {"package", instance.value("package", std::string{})},
                                {"target", instance.value("target", std::string{})},
                            };
                            auto job = expandTemplateEntry(entry, values);
                            const auto id = job.at("id").get<std::string>();
                            const auto needs = standard.value(each == "tests" ? "test_host_needs" : "host_needs", Strings{});
                            if (!needs.empty() && (each == "tests" || id == "build-app-" + app ||
                                id == "build-rust-app-" + app || id == "check-production-app-" + app ||
                                id == "clippy-app-" + app)) {
                                job["host_needs"] = needs;
                            }
                            auto groupNames = entry.value("groups", Strings{});
                            if (builtin) {
                                const auto names = entry.value("builtin_groups", Strings{});
                                groupNames.insert(groupNames.end(), names.begin(), names.end());
                            }
                            for (const auto& group : groupNames) {
                                if (group.find("{uses}") == std::string::npos) {
                                    memberships[expandText(group, values)].push_back(id);
                                    continue;
                                }
                                for (const auto& used : uses) {
                                    const auto name = expandText(group, {{"uses", used}});
                                    if (groups.contains(name)) {
                                        memberships[name].push_back(id);
                                    }
                                }
                            }
                            appJobs.push_back(std::move(job));
                        }
                    }
                }
                const auto ownJobs = document.value("jobs", Json::array());
                if (!ownJobs.is_array()) {
                    throw std::runtime_error("Invalid app job list in " + filename);
                }
                appJobs.insert(appJobs.end(), ownJobs.begin(), ownJobs.end());
                const auto appGroups = document.value("groups", Json::object());
                for (const auto& [group, ids] : appGroups.items()) {
                    for (const auto& id : ids) {
                        auto& members = memberships[group];
                        if (std::find(members.begin(), members.end(), id) == members.end()) {
                            members.push_back(id);
                        }
                    }
                }
                // Nothing of the app joins the definitions until all of it can.
                for (const auto& [group, ids] : memberships.items()) {
                    if (!groups.contains(group)) {
                        throw std::runtime_error("Unknown group " + group + " joined in " + filename);
                    }
                }
                for (const auto& job : appJobs) {
                    if (!job.is_object() || !job.contains("id") || !job.at("id").is_string()) {
                        throw std::runtime_error("Expected a job object with an id in " + filename);
                    }
                    if (!appSlotOf(job.at("id").get<std::string>())) {
                        throw std::runtime_error("Missing app slot for " + job.at("id").get<std::string>());
                    }
                }
            } catch (const std::exception& error) {
                // An asset repository's app whose jobs cannot be read is left out only when the request says so
                // (the builder of the repository's other apps); every gate refuses it.
                if (builtin || !selectionOptions.skipUnreadableAssetApps) {
                    throw;
                }
                result.unreadableApps.push_back(filename + ": " + error.what());
                continue;
            }
            for (const auto& [group, ids] : memberships.items()) {
                auto& members = groups.at(group);
                for (const auto& id : ids) {
                    members.push_back(id);
                }
            }
            for (auto& job : appJobs) {
                const auto id = job.at("id").get<std::string>();
                sourceOf.emplace(id, filename);
                after[*appSlotOf(id)].push_back(std::move(job));
            }
        }

        Strings declarationOrder;
        const auto add = [&](const Json& definition) {
            const auto id = definition.at("id").get<std::string>();
            if (!definition.at("kind").is_string() || !definition.at("command").is_string()) {
                throw std::runtime_error("Expected a kind and command for Test Job " + id);
            }
            Job job;
            job.definition = definition;
            if (const auto declared = sourceOf.find(id); declared != sourceOf.end()) {
                job.source = declared->second;
            } else {
                job.source = definitionsFile;
            }
            for (const auto& name : definition.value("depends_on", Strings{})) {
                if (!startsWith(name, "@")) {
                    job.dependencies.push_back(name);
                    continue;
                }
                for (const auto& member : groups.at(name.substr(1)).get<Strings>()) {
                    if (std::find(job.dependencies.begin(), job.dependencies.end(), member) == job.dependencies.end()) {
                        job.dependencies.push_back(member);
                    }
                }
            }
            if (id.empty() || !result.byId.emplace(id, std::move(job)).second) {
                throw std::runtime_error("Empty or duplicate Test Job id " + id);
            }
            declarationOrder.push_back(id);
        };
        for (const auto& definition : rootJobs) {
            add(definition);
            const auto id = declarationOrder.back();
            const auto slot = after.find(id);
            if (slot != after.end()) {
                for (const auto& appJob : slot->second) {
                    add(appJob);
                }
                after.erase(slot);
            }
        }
        if (!after.empty() || result.byId.empty()) {
            throw std::runtime_error("Missing root jobs or slot anchors in TestJobDefinitions.json");
        }

        for (const auto& [filename, content] : tree.documents) {
            if (filename != "tjm.json" && !endsWith(filename, "/tjm.json")) {
                continue;
            }
            const auto mapping = readJson(tree, filename);
            const auto directory = filename.substr(0, filename.size() - std::string_view("tjm.json").size());
            for (const auto& [name, entry] : mapping.items()) {
                if (name.empty() || name == "." || name == ".." || name.find('/') != std::string::npos ||
                    name.find('\0') != std::string::npos) {
                    throw std::runtime_error("Invalid file name in " + filename);
                }
                const auto tracked = tree.files.find(directory + name);
                if (tracked == tree.files.end()) {
                    continue;
                }
                if (entry.value("flake", false)) {
                    result.flaggedFiles.insert(tracked->first);
                }
                for (const auto& target : entry.at("jobs").get<Strings>()) {
                    if (startsWith(target, "@")) {
                        const bool hub = std::any_of(hubs.begin(), hubs.end(), [&](const auto& pattern) {
                            return endsWith(pattern, "/") ? startsWith(tracked->first, pattern) : tracked->first == pattern;
                        });
                        if (!hub) {
                            continue;
                        }
                        const auto groupName = target.substr(1);
                        if (!groups.contains(groupName) || !groups[groupName].is_array()) {
                            continue;
                        }
                        for (const auto& id : groups.at(groupName).get<Strings>()) {
                            if (const auto jobIt = result.byId.find(id); jobIt != result.byId.end()) {
                                jobIt->second.inputs.insert(*tracked);
                                addWay(jobIt->second.ways[tracked->first], groupName);
                            }
                        }
                    } else if (const auto jobIt = result.byId.find(target); jobIt != result.byId.end()) {
                        jobIt->second.inputs.insert(*tracked);
                        addWay(jobIt->second.ways[tracked->first], "");
                    }
                }
            }
        }

        std::map<std::string, FileIdentity> themeInputs;
        // The ways of the last member naming a file stand for it, as a later entry replaces an earlier one.
        std::map<std::string, Strings> themeWays;
        for (const auto& id : groups.value("asset-theme-checks", Strings{})) {
            const auto& member = result.byId.at(id);
            themeInputs.insert(member.inputs.begin(), member.inputs.end());
            for (const auto& [file, memberWays] : member.ways) {
                themeWays[file] = memberWays;
            }
        }
        if (!themeInputs.empty()) {
            for (const auto& entry : root.value("asset_job_template", Json::array())) {
                for (const auto& name : entry.value("input_jobs", Strings{})) {
                    const auto members = startsWith(name, "@") ?
                        groups.at(name.substr(1)).get<Strings>() : Strings{name};
                    for (const auto& id : members) {
                        auto& job = result.byId.at(id);
                        if (job.definition.at("kind") == "tests") {
                            job.inputs.insert(themeInputs.begin(), themeInputs.end());
                            for (const auto& [file, candidateWays] : themeWays) {
                                auto& jobWays = job.ways[file];
                                for (const auto& way : candidateWays) {
                                    addWay(jobWays, way);
                                }
                                addWay(jobWays, "asset-theme-candidates");
                            }
                        }
                    }
                }
            }
        }

        std::unordered_set<std::string> visiting;
        const std::function<void(const std::string&)> visit = [&](const std::string& id) {
            auto& job = result.byId.at(id);
            if (!job.definitionKey.empty()) {
                return;
            }
            if (!visiting.insert(id).second) {
                throw std::runtime_error("Test Job dependency cycle at " + id);
            }
            Json dependencies = Json::array();
            for (const auto& dependency : job.dependencies) {
                visit(dependency);
                dependencies.push_back({dependency, result.byId.at(dependency).definitionKey});
            }
            if (job.definition.contains("checks_inputs_of") && !job.definition["checks_inputs_of"].is_null()) {
                const auto source = job.definition["checks_inputs_of"].get<std::string>();
                visit(source);
                const auto& checked = result.byId.at(source);
                job.inputs.insert(checked.inputs.begin(), checked.inputs.end());
                std::map<std::string, Strings> inherited = checked.ways;
                for (const auto& [file, ownWays] : job.ways) {
                    for (const auto& way : ownWays) {
                        addWay(inherited[file], way);
                    }
                }
                job.ways = std::move(inherited);
            }
            auto identity = Json{{"id", id}, {"kind", job.definition.at("kind")},
                                 {"command", job.definition.at("command")}};
            if (!job.dependencies.empty()) {
                identity["depends_on"] = job.dependencies;
            }
            if (job.definition.value("skip_hashing", false)) {
                identity["skip_hashing"] = true;
            }
            if (job.definition.contains("memory_mib") && !job.definition["memory_mib"].is_null()) {
                identity["memory_mib"] = job.definition["memory_mib"];
            }
            job.definitionKey = digest({{"schema", 1}, {"definition", identity}, {"dependencies", dependencies}});
            job.identity = std::move(identity);
            job.dependencyKeys = std::move(dependencies);
            visiting.erase(id);
            result.order.push_back(id);
        };
        for (const auto& id : declarationOrder) {
            visit(id);
        }
        return result;
    };

    const auto verifyCheckouts = [&] {
        for (const auto& checkout : checkouts) {
            // A repository given as a commit of its clone stands for that commit, whatever its clone holds now.
            if (checkout.pinnedCommit) {
                continue;
            }
            if (!dirtyMode && !selectionOptions.skipCleanCheck && !checkout.dirty) {
                requireClean(checkout.path);
            }
            if (resolve(checkout.path, "HEAD") != checkout.head) {
                throw std::runtime_error("HEAD of " + checkout.path + " changed during job selection");
            }
        }
    };
    if (hostRequirementsOut) {
        if (const auto req = current.documents.find(requirementsFile); req != current.documents.end()) {
            *hostRequirementsOut = req->second;
        } else {
            hostRequirementsOut->reset();
        }
    }
    auto jobs = readJobs(current);
    // Every job a dirty asset repository reaches: one it declares, or one a file below it names.
    if (!dirtyRepositoryDirectories.empty()) {
        const auto liesUnder = [&](const std::string& file, const std::string& directory) {
            return file == directory || startsWith(file, directory + "/");
        };
        for (auto& [id, job] : jobs.byId) {
            for (const auto& directory : dirtyRepositoryDirectories) {
                bool reaches = liesUnder(job.source, directory);
                for (auto it = job.inputs.begin(); !reaches && it != job.inputs.end(); ++it) {
                    reaches = liesUnder(it->first, directory);
                }
                if (reaches) {
                    job.unkeyedBy.push_back(directory);
                }
            }
        }
    }
    if (compareBase && !noBase && current.files == previous.files && selectionOptions.keyJobs.empty()) {
        verifyCheckouts();
        if (planOut) {
            planOut->head = head;
            planOut->base = base;
            planOut->checkouts = checkouts;
        }
        if (flakePlanOut) {
            flakePlanOut->head = head;
            flakePlanOut->base = base;
        }
        if (selectedTestCases) {
            selectedTestCases->clear();
        }
        if (selectedCheckouts) {
            *selectedCheckouts = std::move(checkouts);
        }
        return {};
    }
    auto baseJobs = (compareBase && previous.documents.count(definitionsFile)) ? readJobs(previous) : Jobs{};

    // Use the worktree's host profile for both revisions, like the old planner.
    // A tree without host requirements declares no keyed packages.
    HostProfileMatch hostProfile;
    if (current.documents.count(requirementsFile)) {
        std::ifstream release("/etc/os-release");
        if (!release) {
            release.open("/usr/lib/os-release");
        }
        std::ostringstream osText;
        osText << release.rdbuf();
        hostProfile = matchHostProfile(current.documents.at(requirementsFile), parseOsRelease(osText.str()));
    } else {
        hostProfile.supported = true;
        hostProfile.backend = "dpkg";
    }

    bool supportedProfile = hostProfile.supported;
    const auto& profileId = hostProfile.profileId;
    const auto& backend = hostProfile.backend;
    const auto& buildPackages = hostProfile.buildPackages;
    const auto packageNames = [&](const std::string& need) -> std::optional<Strings> {
        const auto entry = hostProfile.needPackages.find(need);
        if (entry == hostProfile.needPackages.end()) {
            return std::nullopt;
        }
        return entry->second;
    };

    std::unordered_set<std::string> wantedPackages(buildPackages.begin(), buildPackages.end());
    for (const auto* snapshot : {&jobs, &baseJobs}) {
        for (const auto& [id, job] : snapshot->byId) {
            for (const auto& need : job.definition.value("host_needs", Strings{})) {
                if (const auto names = packageNames(need)) {
                    wantedPackages.insert(names->begin(), names->end());
                }
            }
        }
    }
    std::map<std::string, std::string> versions;
    std::map<std::string, std::string> pacmanVirtualResolved;
    const auto dbStamp = packageDbStamp(backend);
    if (!wantedPackages.empty()) {
        if (backend == "dpkg" || backend == "pacman" || backend == "dnf") {
            Strings sortedPackages(wantedPackages.begin(), wantedPackages.end());
            std::sort(sortedPackages.begin(), sortedPackages.end());
            bool cacheHit = false;
            if (dbStamp.exists && backend != "pacman") {
                auto& cache = localEnvCache();
                const std::lock_guard lock(cache.mutex);
                for (const auto& entry : cache.packages) {
                    if (entry.backend == backend && entry.dbStamp == dbStamp &&
                        entry.sortedPackages == sortedPackages) {
                        versions = entry.versions;
                        cacheHit = true;
                        break;
                    }
                }
            }
            if (!cacheHit) {
                if (backend == "pacman") {
                    // Per-package query matches PacmanBackend.environment_versions so virtual targets
                    // attribute to their actual installed provider without relying on output ordering.
                    for (const auto& pkg : sortedPackages) {
                        const auto cmdArgs = packageQueryCommand(backend, {pkg});
                        const auto out = runLocal(cmdArgs);
                        if (out.status == 0) {
                            std::istringstream lines(out.text);
                            for (std::string line; std::getline(lines, line);) {
                                const auto space = line.find(' ');
                                if (space != std::string::npos) {
                                    const auto actualName = line.substr(0, space);
                                    const auto ver = trimAscii(std::string_view(line).substr(space + 1));
                                    if (!actualName.empty() && !ver.empty()) {
                                        versions[actualName] = ver;
                                        pacmanVirtualResolved[pkg] = actualName;
                                    }
                                }
                            }
                        }
                    }
                } else {
                    const auto cmdArgs = packageQueryCommand(backend, sortedPackages);
                    const int maxExit = backend == "dnf" ? 254 : 1;
                    const auto output = captureArgs(cmdArgs, {}, maxExit);
                    versions = parsePackageVersionsOutput(output, backend, wantedPackages);
                    if (dbStamp.exists) {
                        auto& cache = localEnvCache();
                        const std::lock_guard lock(cache.mutex);
                        if (cache.packages.size() >= 16) {
                            cache.packages.erase(cache.packages.begin());
                        }
                        cache.packages.push_back({backend, sortedPackages, dbStamp, versions});
                    }
                }
            }
        } else {
            supportedProfile = false;
        }
    }

    std::map<std::string, std::string> compilers;
    // The Rust release each tree pins (`stable` for a tree from before the pin), as a person reads it.
    std::map<const Tree*, std::string> toolchains;
    const auto compilerIdentity = [&](const Tree& tree, bool isHead) {
        std::string channel = "stable";
        bool pinned = false;
        std::vector<std::string> targets;
        if (const auto pin = tree.documents.find(toolchainFile); pin != tree.documents.end()) {
            std::istringstream lines(pin->second);
            std::string requiredChannel;
            for (std::string line; std::getline(lines, line);) {
                const auto equal = line.find('=');
                if (equal == std::string::npos || trimAscii(std::string_view(line).substr(0, equal)) != "channel") {
                    continue;
                }
                auto value = trimAscii(std::string_view(line).substr(equal + 1));
                if (value.size() < 3 || value.front() != '"' || value.back() != '"' || !requiredChannel.empty()) {
                    throw std::runtime_error("Expected one quoted Rust release in rust-toolchain.toml");
                }
                requiredChannel = value.substr(1, value.size() - 2);
            }
            if (requiredChannel.empty() || requiredChannel.find_first_not_of("0123456789.") != std::string::npos ||
                std::count(requiredChannel.begin(), requiredChannel.end(), '.') != 2) {
                throw std::runtime_error("Expected a pinned Rust release in rust-toolchain.toml");
            }
            channel = std::move(requiredChannel);
            pinned = true;
            targets = pinnedRustTargets(pin->second);
        }
        std::string targetNames;
        for (const auto& target : targets) {
            targetNames += (targetNames.empty() ? "" : ", ") + target;
        }
        // What a person and the per-plan memo tell two pins apart by; the release alone without pinned targets.
        const auto toolchain = targets.empty() ? channel : channel + " with " + targetNames;
        toolchains[&tree] = toolchain;
        if (const auto ready = compilers.find(toolchain); ready != compilers.end()) {
            return ready->second;
        }
        const std::string rustupHome = trustedRustupHome();
        const char* pathEnvRaw = std::getenv("PATH");
        const std::string pathEnv = pathEnvRaw ? std::string(pathEnvRaw) : std::string{};
        const auto settingsStamp = rustupHome.empty() ? FileStamp{} : statStamp(rustupHome + "/settings.toml");
        const auto toolchainsStamp = rustupHome.empty() ? FileStamp{} : statStamp(rustupHome + "/toolchains");
        const auto sysRustcStamp = statStamp("/usr/bin/rustc");
        const auto targetStamps =
            targets.empty() || rustupHome.empty() ? std::vector<FileStamp>{} : rustlibStamps(rustupHome, channel);
        // A stand-in's answer never serves a real probe, nor a real one a stand-in's.
        const bool standIn = !selectionOptions.rustupForTests.empty();
        if (!standIn && (toolchainsStamp.exists || sysRustcStamp.exists)) {
            auto& cache = localEnvCache();
            const std::lock_guard lock(cache.mutex);
            for (const auto& entry : cache.compilers) {
                if (entry.channel == channel && entry.pinned == pinned && entry.targets == targets &&
                    entry.rustupHome == rustupHome && entry.pathEnv == pathEnv && entry.settingsStamp == settingsStamp &&
                    entry.toolchainsStamp == toolchainsStamp && entry.targetStamps == targetStamps &&
                    entry.sysRustcStamp == sysRustcStamp) {
                    compilers.emplace(toolchain, entry.identity);
                    return entry.identity;
                }
            }
        }
        // Resolved here, outside the probe's `catch`, so a refused rustup fails the plan with its own message.
        const auto rustup = resolveRustupCommand({}, selectionOptions.rustupForTests);
        const auto rustupCommand = [&](const std::vector<std::string>& arguments) {
            auto command = *rustup;
            command.insert(command.end(), arguments.begin(), arguments.end());
            return command;
        };
        const auto runRustupShell = [&](const std::string& command) {
            std::string shellCmd = "cd / && RUSTUP_AUTO_INSTALL=0 ";
            if (!rustupHome.empty()) {
                shellCmd += "RUSTUP_HOME=" + shellQuote(rustupHome) + " ";
            }
            shellCmd += command + " 2>/dev/null";
            return capture(shellCmd);
        };
        const auto probeToolchain = [&](const std::string& name) {
            const auto out = trimAscii(runRustupShell(joinCommand(rustupCommand({"run", name, "rustc", "-vV"}))));
            if (out.find("commit-hash:") == std::string::npos) {
                throw std::runtime_error("Rust did not report its compiler commit");
            }
            return out;
        };
        if (!rustup && pinned) {
            if (isHead) {
                // Restart SeedDesk shows this sentence: name the repair.
                throw std::runtime_error(
                    "Could not read the Rust compiler identity for " + channel +
                    ": the system rustup is not installed at /usr/bin/rustup or /usr/bin/rustup-init. Repair: sudo "
                    "make run-fast, or install the distribution's rustup package.");
            }
            compilers.emplace(toolchain, "Rust " + channel + " is not installed");
            return compilers.at(toolchain);
        }
        std::string identity;
        try {
            if (!rustup) {
                throw std::runtime_error("No system rustup is installed");
            }
            identity = probeToolchain(channel);
        } catch (const std::runtime_error&) {
            if (!pinned) {
                // Synthetic/unpinned repositories without rust-toolchain.toml fall back to any installed rustc.
                try {
                    const auto direct = trimAscii(runRustupShell("rustc -vV"));
                    if (direct.find("commit-hash:") != std::string::npos) {
                        identity = direct;
                    }
                } catch (const std::runtime_error&) {
                }
                if (identity.empty() && rustup) {
                    try {
                        std::istringstream installed(runRustupShell(joinCommand(rustupCommand({"toolchain", "list"}))));
                        for (std::string line; std::getline(installed, line);) {
                            const auto token = trimAscii(std::string_view(line).substr(0, line.find_first_of(" \t")));
                            if (token.empty()) {
                                continue;
                            }
                            try {
                                identity = probeToolchain(token);
                                break;
                            } catch (const std::runtime_error&) {
                            }
                        }
                    } catch (const std::runtime_error&) {
                    }
                }
            }
            if (identity.empty()) {
                if (isHead) {
                    // Restart SeedDesk shows this sentence: name the repair.
                    throw std::runtime_error(
                        "Could not read the Rust compiler identity for " + channel + ": Rust " + channel +
                        ", the release rust-toolchain.toml pins, did not answer for this account. If it is not "
                        "installed, install it by running scripts/cargo.sh install-toolchain in the SeedDesk "
                        "checkout, as yourself and not with sudo; make run-fast also installs it.");
                }
                identity = "Rust " + channel + " is not installed";
            }
        }
        if (!targets.empty() && identity.find("commit-hash:") != std::string::npos) {
            std::set<std::string> installed;
            try {
                std::istringstream listed(runRustupShell(
                    joinCommand(rustupCommand({"target", "list", "--installed", "--toolchain", channel}))));
                for (std::string line; std::getline(listed, line);) {
                    installed.insert(trimAscii(line));
                }
            } catch (const std::runtime_error&) {
                // An unanswered list shows no target installed.
            }
            std::string missing;
            for (const auto& target : targets) {
                if (installed.count(target) == 0) {
                    missing += (missing.empty() ? "" : ", ") + target;
                }
            }
            if (missing.empty()) {
                identity += "\ntargets: " + targetNames;
            } else if (isHead) {
                // Restart SeedDesk shows this sentence: name the repair.
                throw std::runtime_error("Rust " + channel + " is missing " + missing +
                                         ", which rust-toolchain.toml pins, for this account. Install it by running "
                                         "scripts/cargo.sh install-toolchain in the SeedDesk checkout, as yourself "
                                         "and not with sudo; make run-fast also installs it.");
            } else {
                identity = "Rust " + channel + " is not installed with " + missing;
            }
        }
        if (!standIn && (toolchainsStamp.exists || sysRustcStamp.exists) &&
            identity.find("commit-hash:") != std::string::npos) {
            auto& cache = localEnvCache();
            const std::lock_guard lock(cache.mutex);
            if (cache.compilers.size() >= 16) {
                cache.compilers.erase(cache.compilers.begin());
            }
            cache.compilers.push_back(
                {channel, pinned, targets, rustupHome, pathEnv, settingsStamp, toolchainsStamp, targetStamps,
                 sysRustcStamp, identity});
        }
        compilers.emplace(toolchain, identity);
        return identity;
    };

    const auto options = [](const std::string& command) {
        Strings words;
        std::string word;
        char quote = '\0';
        bool escaped = false;
        for (const char character : command) {
            if (escaped) {
                word.push_back(character);
                escaped = false;
            } else if (character == '\\' && quote != '\'') {
                escaped = true;
            } else if (character == quote && quote) {
                quote = '\0';
            } else if (!quote && (character == '"' || character == '\'')) {
                quote = character;
            } else if (!quote && (character == ' ' || character == '\n' || character == '\t')) {
                if (!word.empty()) {
                    words.push_back(std::move(word));
                    word.clear();
                }
            } else {
                word.push_back(character);
            }
        }
        if (!word.empty()) {
            words.push_back(std::move(word));
        }
        std::map<std::string, Strings> result;
        for (std::size_t i = 0; i < words.size(); ++i) {
            if (words[i].compare(0, 2, "--") != 0) {
                continue;
            }
            const auto equal = words[i].find('=');
            if (equal != std::string::npos) {
                result[words[i].substr(0, equal)].push_back(words[i].substr(equal + 1));
            } else if (i + 1 < words.size()) {
                result[words[i]].push_back(words[i + 1]);
            }
        }
        return result;
    };

    const auto resolveCanonicalPath = [](const std::string& raw) -> std::string {
        std::error_code ec;
        const auto abs = std::filesystem::path(absolutePath(raw));
        const auto canonical = std::filesystem::weakly_canonical(abs, ec);
        return normalizeSandboxPath(ec ? abs.string() : canonical.string());
    };
    struct ResolvedGitDirs
    {
        std::string commonDir;
        std::string gitDir;
        std::string objectsDir;
    };
    // The Git directories `PlannedTree::open` read from the tree itself; Git is never asked where they are.
    const auto resolveGitDirs = [&](const std::string& checkout) -> ResolvedGitDirs {
        const auto& tree = treeOf(checkout);
        return {resolveCanonicalPath(tree.commonDir), resolveCanonicalPath(tree.gitDir),
                resolveCanonicalPath(tree.commonDir + "/objects")};
    };

    const auto probeScriptPath = std::filesystem::path(path) / "scripts" / "sdscheduler_env_probe.py";
    const bool hasEnvProbeScript = std::filesystem::is_regular_file(probeScriptPath);
    const auto probeScriptStamp = hasEnvProbeScript ? statStamp(probeScriptPath.string()) : FileStamp{};

    std::optional<Json> sharedVmImage;
    const auto runCachedEnvProbe = [&](const Tree& tree, const Jobs& snapshot, bool isHead,
                                       bool probeVmImage) -> std::optional<Json> {
        if (!hasEnvProbeScript) {
            return std::nullopt;
        }
        const bool hasVmJob = std::any_of(snapshot.byId.begin(), snapshot.byId.end(), [](const auto& pair) {
            return pair.second.definition.value("kind", std::string{}) == "vm";
        });
        const bool hasCapabilities = tree.documents.count(capabilitiesFile) != 0;
        if (!hasVmJob && !hasCapabilities) {
            return std::nullopt;
        }
        const auto bwrapPath = currentEnvProbeSandboxBinary();
        std::optional<std::string> workerCgroupEnv;
        if (const char* envVal = std::getenv("SEEDDESK_TEST_WORKER_CGROUP"); envVal != nullptr && envVal[0] != '\0') {
            workerCgroupEnv = std::string(envVal);
        }
        Json keyInputs = Json::array();
        for (const auto& [name, identity] : tree.files) {
            if (name == capabilitiesFile || endsWith(name, "/test-capabilities.json") ||
                name == requirementsFile || name == definitionsFile || endsWith(name, "/TestJobDefinitions.json") ||
                startsWith(name, "tests/vm/vm_acceptance/") || name == "scripts/test_capabilities.py" ||
                name == "scripts/test_capability_probes.py" ||
                name == "scripts/sdscheduler_env_probe.py" || name == "src/locations.conf") {
                keyInputs.push_back({name, identity[0], identity[1]});
            }
        }
        const auto& mainTree = treeOf(path);
        const std::string& resolvedWorktree = mainTree.worktree;
        const std::filesystem::path vmCacheDir = selectionOptions.vmCache.empty()
            ? (std::filesystem::path(resolvedWorktree) / "tests" / "vm" / "cache")
            : std::filesystem::path(normalizeSandboxPath(absolutePath(selectionOptions.vmCache)));
        const auto updatesPinStamp = (hasVmJob && probeVmImage)
            ? statStamp((vmCacheDir / "fedora-inputs" / "recorded-updates-index.json").string())
            : FileStamp{};
        const std::string cacheKey = sha256(Json{
            {"profile", profileId},
            {"backend", backend},
            {"db_sec", dbStamp.mtimeSec},
            {"db_size", dbStamp.size},
            {"script_sec", probeScriptStamp.mtimeSec},
            {"script_size", probeScriptStamp.size},
            {"has_vm", hasVmJob},
            {"probe_vm", probeVmImage},
            {"vm_cache", selectionOptions.vmCache},
            {"worker_cgroup", workerCgroupEnv.value_or("")},
            {"bwrap", bwrapPath},
            {"updates_pin_exists", updatesPinStamp.exists},
            {"updates_pin_ino", updatesPinStamp.ino},
            {"updates_pin_sec", updatesPinStamp.mtimeSec},
            {"updates_pin_nsec", updatesPinStamp.mtimeNsec},
            {"updates_pin_size", updatesPinStamp.size},
            {"dirty", isHead && dirtyMode},
            {"files", keyInputs},
            {"tree", isHead ? selectionOptions.headTree : std::string{}},
            {"asset_trees", isHead ? selectionOptions.assetTrees : std::map<std::string, std::string>{}},
        }.dump(-1, ' ', true));
        {
            auto& cache = localEnvCache();
            const std::lock_guard lock(cache.mutex);
            for (const auto& entry : cache.probes) {
                if (entry.cacheKey == cacheKey) {
                    return entry.response;
                }
            }
        }
        EnvProbeSandboxSpec sandboxSpec;
        sandboxSpec.bwrapPath = bwrapPath;
        sandboxSpec.worktree = HeldPlace{mainTree.worktree, mainTree.device, mainTree.inode};
        sandboxSpec.vmCache = normalizeSandboxPath(vmCacheDir.string());
        sandboxSpec.devices = jobSandboxDevices();
        sandboxSpec.workerCgroupEnv = workerCgroupEnv;
        sandboxSpec.probeCommand = {"/usr/bin/python3", "-I", "-B", "scripts/sdscheduler_env_probe.py"};

        std::set<std::string> seenCommonDirs;
        const auto recordSeeddeskMask = [&](const std::string& commonDir) {
            if (commonDir.empty() || !seenCommonDirs.insert(commonDir).second) {
                return;
            }
            const auto seeddeskPath = std::filesystem::path(commonDir) / "seeddesk";
            std::error_code sdEc;
            const auto st = std::filesystem::symlink_status(seeddeskPath, sdEc);
            if (!sdEc && std::filesystem::exists(st)) {
                if (std::filesystem::is_directory(st)) {
                    sandboxSpec.maskedSeeddeskDirs.push_back(seeddeskPath.string());
                } else {
                    sandboxSpec.maskedSeeddeskFiles.push_back(seeddeskPath.string());
                }
            }
        };

        const auto hasAlternatesEntry = [](const std::string& objectsDir) noexcept -> bool {
            if (objectsDir.empty()) {
                return false;
            }
            struct stat st{};
            const std::string altPath = (std::filesystem::path(objectsDir) / "info" / "alternates").string();
            return ::lstat(altPath.c_str(), &st) == 0;
        };

        struct ObjectStagingTarget
        {
            std::string checkout;
            std::vector<std::string> refs;
            bool needsStaging = false;
        };
        std::map<std::string, ObjectStagingTarget> stagingTargets;
        const auto registerObjectTarget = [&](const std::string& checkout, const ResolvedGitDirs& gitDirs,
                                              const std::string& ref) {
            if (gitDirs.commonDir.empty() || ref.empty()) {
                return;
            }
            const std::string commonObjects =
                normalizeSandboxPath((std::filesystem::path(gitDirs.commonDir) / "objects").string());
            struct stat commonObjSt{};
            const bool commonObjectsLstatOk = (::lstat(commonObjects.c_str(), &commonObjSt) == 0);
            const bool commonObjectsIsSymlink = commonObjectsLstatOk && S_ISLNK(commonObjSt.st_mode);
            const bool commonObjectsIsRealDir = commonObjectsLstatOk && S_ISDIR(commonObjSt.st_mode);
            const std::string resolvedCommonObjects = resolveCanonicalPath(commonObjects);

            const bool needsStaging = commonObjectsIsSymlink || !commonObjectsIsRealDir ||
                hasAlternatesEntry(commonObjects) ||
                (!gitDirs.objectsDir.empty() && gitDirs.objectsDir != commonObjects) ||
                (!gitDirs.objectsDir.empty() && hasAlternatesEntry(gitDirs.objectsDir)) ||
                (resolvedCommonObjects != commonObjects);

            std::string mountDest = commonObjects;
            if (commonObjectsIsSymlink) {
                if (!isExistingNonSymlinkDirectory(resolvedCommonObjects)) {
                    throw std::runtime_error("Planning probe checkout has an unreadable Git objects symlink: " +
                                             commonObjects);
                }
                mountDest = resolvedCommonObjects;
            } else if (!commonObjectsIsRealDir) {
                throw std::runtime_error("Planning probe checkout has no Git objects directory: " + commonObjects);
            }

            auto& target = stagingTargets[mountDest];
            if (target.checkout.empty()) {
                target.checkout = checkout;
            }
            if (std::find(target.refs.begin(), target.refs.end(), ref) == target.refs.end()) {
                target.refs.push_back(ref);
            }
            target.needsStaging = target.needsStaging || needsStaging;
        };

        const std::string mainCommit = isHead ? (selectionOptions.headTree.empty() ? head : selectionOptions.headTree)
                                              : base;
        const auto mainGitDirs = resolveGitDirs(path);
        sandboxSpec.commonGitDir = mainGitDirs.commonDir;
        recordSeeddeskMask(mainGitDirs.commonDir);
        if (!mainGitDirs.gitDir.empty() && mainGitDirs.gitDir != mainGitDirs.commonDir &&
            (mainGitDirs.commonDir.empty() || !isWithin(mainGitDirs.gitDir, mainGitDirs.commonDir)) &&
            !isWithin(mainGitDirs.gitDir, resolvedWorktree)) {
            sandboxSpec.extraGitDirs.push_back(mainGitDirs.gitDir);
        }
        registerObjectTarget(path, mainGitDirs, mainCommit);

        Json assetPayload = Json::array();
        for (std::size_t i = 1; i < checkouts.size(); ++i) {
            const auto& co = checkouts[i];
            // The tree read in place of a repository's commit (a trial merge's) is the one its harness describes.
            const auto inPlace = selectionOptions.assetTrees.find(co.name);
            const auto commitToUse = isHead
                ? (inPlace != selectionOptions.assetTrees.end() ? inPlace->second : co.head)
                : co.base.value_or(co.head);
            if (!isHead && !co.base) {
                continue;
            }
            const auto& assetTree = treeOf(co.path);
            const std::string& assetCheckout = assetTree.worktree;
            sandboxSpec.assetCheckouts.push_back(HeldPlace{assetTree.worktree, assetTree.device, assetTree.inode});
            const auto assetGitDirs = resolveGitDirs(co.path);
            if (!assetGitDirs.commonDir.empty()) {
                sandboxSpec.assetCommonGitDirs.push_back(assetGitDirs.commonDir);
                recordSeeddeskMask(assetGitDirs.commonDir);
            }
            if (!assetGitDirs.gitDir.empty() && assetGitDirs.gitDir != assetGitDirs.commonDir &&
                (assetGitDirs.commonDir.empty() || !isWithin(assetGitDirs.gitDir, assetGitDirs.commonDir)) &&
                !isWithin(assetGitDirs.gitDir, assetCheckout)) {
                sandboxSpec.extraGitDirs.push_back(assetGitDirs.gitDir);
            }
            registerObjectTarget(co.path, assetGitDirs, commitToUse);
            assetPayload.push_back({{"name", co.name}, {"checkout", assetCheckout}, {"commit", commitToUse}});
        }

        // Stage self-contained objects without info/alternates so bubblewrap neither exposes host
        // paths nor reads a mutable store.
        ScopedSelectionTempDir stagingDir("sds-probe-objects");
        std::size_t stagedIndex = 0;
        for (const auto& [mountDest, target] : stagingTargets) {
            if (!target.needsStaging) {
                continue;
            }
            const auto stagingRepo = stagingDir.ensure() / ("repo-" + std::to_string(stagedIndex++));
            const std::string stagedObjects = stageImmutableGitObjects(treeOf(target.checkout), target.refs, stagingRepo);
            sandboxSpec.roBindOverrides.emplace_back(stagedObjects, mountDest);
        }

        if (workerCgroupEnv) {
            const auto normCg = normalizeSandboxPath(*workerCgroupEnv);
            if (isExistingNonSymlinkDirectory(normCg)) {
                sandboxSpec.cgroupBinds.push_back(normCg);
            }
        } else if (isExistingNonSymlinkDirectory(kDefaultBackgroundCgroupPath)) {
            sandboxSpec.cgroupBinds.push_back(kDefaultBackgroundCgroupPath);
        }

        const Json requestDoc{
            {"root", resolvedWorktree},
            {"commit", mainCommit},
            {"dirty", isHead && dirtyMode},
            {"assets", std::move(assetPayload)},
            {"profile_id", profileId},
            {"needs_vm", hasVmJob},
            {"probe_vm_image", hasVmJob && probeVmImage},
            {"vm_cache", selectionOptions.vmCache},
            {"job_devices", jobSandboxDevices()},
        };

        if (::access(bwrapPath.c_str(), X_OK) != 0) {
            const int err = errno;
            throw std::runtime_error("Cannot start the planning probe sandbox (" + bwrapPath + "): " +
                                     std::strerror(err));
        }
        const auto sandboxCmd = envProbeSandboxCommand(sandboxSpec);
        CommandOutput ran;
        try {
            ran = runOn(Host("local"), sandboxCmd, requestDoc.dump(-1, ' ', true), 60);
        } catch (const std::exception& error) {
            throw std::runtime_error("Cannot start the planning probe sandbox (" + bwrapPath + "): " + error.what());
        }
        if (ran.status != 0) {
            const auto detail = ran.said();
            throw std::runtime_error("Planning probe sandbox failed (status " + std::to_string(ran.status) + ")" +
                                     (detail.empty() ? std::string{} : (": " + detail)));
        }
        if (ran.text.empty()) {
            const auto detail = ran.said();
            throw std::runtime_error("Planning probe sandbox returned no output" +
                                     (detail.empty() ? std::string{} : (": " + detail)));
        }
        try {
            auto parsed = Json::parse(ran.text);
            if (!parsed.is_object() || parsed.contains("error")) {
                return std::nullopt;
            }
            // Do not cache guest-unavailable replies: populating the VM cache does not change
            // sources or package DBs.
            const bool guestUnavailable = parsed.contains("vm_image") && parsed.at("vm_image").is_object() &&
                parsed.at("vm_image").contains("guest_unavailable");
            if (!guestUnavailable) {
                auto& cache = localEnvCache();
                const std::lock_guard lock(cache.mutex);
                if (cache.probes.size() >= 16) {
                    cache.probes.erase(cache.probes.begin());
                }
                cache.probes.push_back({cacheKey, parsed});
            }
            return parsed;
        } catch (const Json::exception&) {
            return std::nullopt;
        }
    };

    const auto readJobEnvironments = [&](const Tree& tree, Jobs& snapshot, bool isHead) {
        if (snapshot.byId.empty()) {
            return;
        }
        const auto rustc = compilerIdentity(tree, isHead);
        const auto envProbe = runCachedEnvProbe(tree, snapshot, isHead, isHead);
        if (isHead && envProbe && envProbe->contains("vm_image") && !envProbe->at("vm_image").is_null()) {
            sharedVmImage = envProbe->at("vm_image");
        }
        const bool hasBuildXserver = snapshot.byId.count("build-xserver") != 0;
        std::optional<std::map<std::string, std::string>> xserverRes;
        if (hasBuildXserver) {
            try {
                xserverRes = xserverResourcePaths();
            } catch (const std::exception&) {
            }
        }

        Json capabilityEntries = Json::array();
        Json appCapabilities = Json::array();
        if (tree.documents.count(capabilitiesFile)) {
            capabilityEntries = readJson(tree, capabilitiesFile).value("skips", Json::array());
            for (const auto& [name, content] : tree.documents) {
                if (name != capabilitiesFile && endsWith(name, "/test-capabilities.json")) {
                    appCapabilities.push_back({name, tree.files.at(name)[1]});
                }
            }
        }
        Json guestInputs = Json::array();
        if (!envProbe) {
            for (const auto& [name, identity] : tree.files) {
                if (startsWith(name, "tests/vm/vm_acceptance/") || name == capabilitiesFile ||
                    name == requirementsFile) {
                    guestInputs.push_back({name, identity[0], identity[1]});
                }
            }
        }
        for (auto& [id, job] : snapshot.byId) {
            const auto kind = job.definition.at("kind").get<std::string>();
            const bool build = kind == "build";
            const auto command = job.definition.at("command").get<std::string>();
            auto packages = Json::object();
            auto unresolved = Json::object();
            const auto addPackage = [&](const std::string& name) {
                std::string lookupName = name;
                if (backend == "pacman") {
                    if (const auto virt = pacmanVirtualResolved.find(name); virt != pacmanVirtualResolved.end()) {
                        lookupName = virt->second;
                    }
                }
                const auto version = versions.find(lookupName);
                if (version == versions.end()) {
                    packages[lookupName] = nullptr;
                } else {
                    packages[lookupName] = build ? version->second : upstreamPackageVersion(version->second, backend);
                }
            };
            if (build) {
                for (const auto& name : buildPackages) {
                    addPackage(name);
                }
            }
            for (const auto& need : job.definition.value("host_needs", Strings{})) {
                if (const auto names = packageNames(need)) {
                    for (const auto& name : *names) {
                        addPackage(name);
                    }
                } else {
                    unresolved[need] = hostProfile.needPackages.count(need)
                        ? std::string(kUnavailableHostNeed)
                        : std::string(kUndeclaredHostNeed);
                }
            }
            Json environment{{"host_packages", std::move(packages)}, {"rustc", rustc}};
            if (!build) {
                environment["host_profile"] = profileId;
            }
            if (!unresolved.empty()) {
                environment["unresolved_host_needs"] = unresolved;
            }
            if (build && id == "build-xserver" && xserverRes && !xserverRes->empty()) {
                environment["xserver_resources"] = *xserverRes;
            }

            Json additionalInputs = Json::object();
            if (kind == "vm") {
                if (envProbe) {
                    const auto& vmImg = (isHead && envProbe->contains("vm_image") && !envProbe->at("vm_image").is_null())
                        ? envProbe->at("vm_image")
                        : (sharedVmImage ? *sharedVmImage : Json(nullptr));
                    if (!vmImg.is_null()) {
                        environment["vm_image"] = vmImg;
                    } else {
                        additionalInputs["guest"] = guestInputs;
                    }
                } else {
                    additionalInputs["guest"] = guestInputs;
                }
            }
            if (build && id == "build-xserver" && !xserverRes) {
                additionalInputs["xserver"] = true;
            }

            if (envProbe && envProbe->contains("job_contexts") && envProbe->at("job_contexts").is_object() &&
                envProbe->at("job_contexts").contains(id)) {
                const auto& jobCtx = envProbe->at("job_contexts").at(id);
                if (jobCtx.is_object() && !jobCtx.empty()) {
                    environment["test_capabilities"] = jobCtx;
                    job.capabilityContextJson = jobCtx.dump(-1, ' ', true);
                    std::set<std::string> capSet;
                    if (jobCtx.contains("declaration") && jobCtx["declaration"].is_array()) {
                        for (const auto& entry : jobCtx["declaration"]) {
                            if (entry.is_object() && entry.contains("capability") && entry["capability"].is_string()) {
                                capSet.insert(entry["capability"].get<std::string>());
                            }
                        }
                    }
                    job.capabilityRequirements.assign(capSet.begin(), capSet.end());
                }
            }
            if (envProbe && envProbe->contains("host_conditions") && envProbe->at("host_conditions").is_object() &&
                envProbe->at("host_conditions").contains(id) && envProbe->at("host_conditions").at(id).is_string()) {
                job.hostCondition = envProbe->at("host_conditions").at(id).get<std::string>();
            }

            const bool pythonRunner = command.find("checkpoint_unittest.py") != std::string::npos;
            const bool rustRunner = command.find("test_job_rust.py") != std::string::npos;
            if (!envProbe && kind == "tests" && (pythonRunner || rustRunner) &&
                (!capabilityEntries.empty() || !appCapabilities.empty())) {
                auto args = options(command);
                auto selected = Json::array();
                const auto has = [&](const std::string& option, const std::string& value) {
                    const auto& values = args[option];
                    return std::find(values.begin(), values.end(), value) != values.end();
                };
                for (const auto& entry : capabilityEntries) {
                    if (entry.at("runner") == "rust" && rustRunner &&
                        has("--package", entry.at("package").get<std::string>()) &&
                        has("--target", entry.at("target").get<std::string>())) {
                        const auto test = entry.at("test").get<std::string>();
                        const auto containsTest = [&](const std::string& module) {
                            return test == module || startsWith(test, module + "::");
                        };
                        const auto& modules = args["--module"];
                        const auto& excluded = args["--except-module"];
                        if ((modules.empty() || std::any_of(modules.begin(), modules.end(), containsTest)) &&
                            !std::any_of(excluded.begin(), excluded.end(), containsTest)) {
                            selected.push_back(entry);
                        }
                    }
                    if (entry.at("runner") == "python" && pythonRunner) {
                        const auto module = entry.at("module").get<std::string>();
                        const auto filename = module.substr(module.find_last_of('.') + 1) + ".py";
                        auto& patterns = args["--pattern"];
                        if (patterns.empty()) {
                            patterns.push_back("test_*.py");
                        }
                        const bool matchesPattern = std::any_of(patterns.begin(), patterns.end(), [&](const auto& pattern) {
                            return fnmatch(pattern.c_str(), filename.c_str(), FNM_NOESCAPE) == 0;
                        });
                        const auto& starts = args["--start-directory"];
                        const auto sourceExists = [&](std::string directory) {
                            if (startsWith(directory, "$PWD/")) {
                                directory.erase(0, 5);
                            } else if (startsWith(directory, "${PWD}/")) {
                                directory.erase(0, 7);
                            }
                            directory = std::filesystem::path(directory).lexically_normal().generic_string();
                            if (directory != "." && !directory.empty() && !endsWith(directory, "/")) {
                                directory += '/';
                            } else if (directory == ".") {
                                directory.clear();
                            }
                            for (auto it = tree.files.lower_bound(directory);
                                 it != tree.files.end() && startsWith(it->first, directory); ++it) {
                                if (it->first.substr(it->first.find_last_of('/') + 1) == filename) {
                                    return true;
                                }
                            }
                            return false;
                        };
                        if (matchesPattern && (starts.empty() || std::any_of(starts.begin(), starts.end(), sourceExists))) {
                            selected.push_back(entry);
                        }
                    }
                }
                if (!selected.empty() || !appCapabilities.empty()) {
                    std::set<std::string> capSet;
                    for (const auto& entry : selected) {
                        if (entry.contains("capability") && entry["capability"].is_string()) {
                            capSet.insert(entry["capability"].get<std::string>());
                        }
                    }
                    job.capabilityRequirements.assign(capSet.begin(), capSet.end());
                    additionalInputs["capabilities"] = {selected, appCapabilities, tree.files.at(capabilitiesFile)[1]};
                }
            }

            job.reusable = supportedProfile && unresolved.empty();
            job.environmentDocJson = environment.dump(-1, ' ', true);
            job.environment = std::move(environment);
            job.additionalInputs = std::move(additionalInputs);
        }
    };
    readJobEnvironments(current, jobs, true);
    readJobEnvironments(previous, baseJobs, false);

    std::optional<JobKey> nonce;
    std::function<const JobKey&(Job&)> keyFor;
    // The document a job's key digests, over `environment` (the job's own, or one a proof recorded).
    const auto keyDocument = [&](Job& job, const Json& environment) {
        Json files = Json::array();
        for (const auto& [name, identity] : job.inputs) {
            files.push_back({name, identity[0], identity[1]});
        }
        Json depsForKey = job.dependencyKeys;
        Json key{{"schema", job.definition.at("kind") == "build" ? 1 : 2}, {"definition", job.identity},
                 {"environment", environment},
                 {"job_inputs", "git-mode-and-blob-v2"},
                 {"files", std::move(files)}, {"dependencies", std::move(depsForKey)}};
        if (!job.additionalInputs.empty()) {
            // sdscheduler-v1 keys are SDScheduler-only; guest archive package updates do not
            // re-trigger VM jobs.
            key["schema"] = "sdscheduler-v1";
            key["additional_inputs"] = job.additionalInputs;
        }
        return key;
    };
    keyFor = [&](Job& job) -> const JobKey& {
        if (job.queueKey) {
            return *job.queueKey;
        }
        auto key = keyDocument(job, job.environment);
        if (!job.reusable) {
            // Without a complete runtime identity, select the job by its Git
            // inputs but do not let an old verdict stand in for running it.
            if (!nonce) {
                std::random_device random;
                std::uniform_int_distribution<std::uint64_t> values;
                nonce = JobKey{values(random), values(random), values(random), values(random)};
            }
            key["schema"] = "sdscheduler-unproven-v1";
            key["additional_inputs"] = job.additionalInputs;
            key["invocation"] = *nonce;
        }
        job.queueKey = parseJobKey(digest(key)).value();
        return *job.queueKey;
    };
    const bool narrowed = !selectionOptions.onlyTests.empty() || !selectionOptions.focusTests.empty();
    const bool skipProofs = ignoreProofs || selectAll || narrowed || repeatCount > 1 || hasJobSpecs || dirtyMode;
    const auto hasProof = [&](Job& job) {
        return !skipProofs && !proofs.empty() && !job.mustRun && job.reusable && job.unkeyedBy.empty() &&
            proofs.count(keyFor(job)) != 0;
    };

    for (auto& [id, job] : jobs.byId) {
        job.liveData = job.definition.at("kind") != "build" && job.definition.value("skip_hashing", false);
        job.mustRun = job.liveData;
    }
    if (flakePlanOut) {
        verifyCheckouts();
        flakePlanOut->head = head;
        flakePlanOut->base = noBase ? std::string{} : base;
        if (noBase) {
            // A checkout with no base has no changed test file of its own to repeat.
            return {};
        }
        if (!dirtyRepositoryDirectories.empty()) {
            std::string named;
            for (const auto& directory : dirtyRepositoryDirectories) {
                named += (named.empty() ? "" : ", ") + directory;
            }
            throw std::runtime_error("the asset repository at " + named + " has uncommitted changes; a flake proof is "
                                     "kept for a committed file's content, so commit them first");
        }
        Strings changed;
        for (const auto& file : jobs.flaggedFiles) {
            const auto headFile = current.files.find(file);
            if (headFile == current.files.end()) {
                continue;
            }
            const auto baseFile = previous.files.find(file);
            if (baseFile != previous.files.end() && baseFile->second[1] == headFile->second[1]) {
                continue;
            }
            changed.push_back(file);
        }
        if (flakeRepairs != nullptr) {
            changed = (*flakeRepairs)(changed, current.files);
            flakePlanOut->repairs = true;
        }
        flakePlanOut->changedFlaggedFiles = changed;
        const std::unordered_set<std::string> wanted(changed.begin(), changed.end());
        // One proof per test job and changed flagged file naming it, in definition order, each job's files sorted.
        for (const auto& id : jobs.order) {
            auto& job = jobs.byId.at(id);
            const auto kind = job.definition.at("kind").get<std::string>();
            const bool lint = startsWith(id, "clippy-") || startsWith(id, "fmt-");
            bool names = false;
            for (const auto& [file, ways] : job.ways) {
                if (wanted.count(file) == 0) {
                    continue;
                }
                names = true;
                if (kind == "tests") {
                    const auto& blob = current.files.at(file)[1];
                    const auto identity = job.identity.dump(-1, ' ', true);
                    flakePlanOut->entries.push_back({id, kind, file, blob,
                                                     computeFlakeKey(identity, job.environmentDocJson, file, blob),
                                                     job.environmentDocJson, identity});
                }
            }
            if (lint && names) {
                flakePlanOut->lintSelected.push_back(id);
            }
        }
        // The lint checks and everything they depend on, keyed like any gate's jobs.
        std::vector<std::string> stack(flakePlanOut->lintSelected.begin(), flakePlanOut->lintSelected.end());
        std::set<std::string> scope(stack.begin(), stack.end());
        while (!stack.empty()) {
            const auto id = std::move(stack.back());
            stack.pop_back();
            for (const auto& dependencyId : jobs.byId.at(id).dependencies) {
                if (scope.insert(dependencyId).second) {
                    stack.push_back(dependencyId);
                }
            }
        }
        for (const auto& id : scope) {
            flakePlanOut->lintDependencies[id] = jobs.byId.at(id).dependencies;
        }
        return {};
    }

    std::unordered_set<std::string> pending;
    std::unordered_set<std::string> provenChanged;
    std::unordered_set<std::string> targetJobs;
    std::unordered_set<std::string> specJobIds;
    std::unordered_set<std::string> seenOccurrences;
    // Jobs pending on their own account, before the jobs they pull in.
    std::unordered_set<std::string> directPending;
    if (hasJobSpecs) {
        for (const auto& spec : selectionOptions.jobSpecs) {
            if (jobs.byId.count(spec.jobId) == 0) {
                throw std::runtime_error("Unknown Test Job ID: " + spec.jobId);
            }
            if (!seenOccurrences.insert(spec.occurrenceId).second) {
                throw std::runtime_error("Duplicate occurrence ID in job_specs: " + spec.occurrenceId);
            }
            jobs.byId.at(spec.jobId).mustRun = true;
            pending.insert(spec.jobId);
            targetJobs.insert(spec.jobId);
            specJobIds.insert(spec.jobId);
        }
        for (const auto& spec : selectionOptions.jobSpecs) {
            for (const auto& afterOcc : spec.afterOccurrences) {
                if (afterOcc == spec.occurrenceId || seenOccurrences.count(afterOcc) == 0) {
                    throw std::runtime_error("Invalid after_occurrences reference '" + afterOcc + "' in job_specs");
                }
            }
        }
    } else if (explicitMode) {
        for (const auto& requestedId : selectionOptions.explicitJobs) {
            if (jobs.byId.count(requestedId) == 0) {
                throw std::runtime_error("Unknown Test Job ID: " + requestedId);
            }
            // Explicitly named jobs always run (never skipped by prior proofs), while clean full single runs may
            // still record a passing proof into proofs.txt.
            jobs.byId.at(requestedId).mustRun = true;
            pending.insert(requestedId);
            targetJobs.insert(requestedId);
        }
    } else {
        for (auto& [id, job] : jobs.byId) {
            if (!selectionOptions.scope.empty() && selectionOptions.scope.count(id) == 0) {
                continue;
            }
            if (job.definition.value("built_when_needed", false)) {
                // Only a pending job that needs its outputs pulls it in, and the gate's hand-over asks for it.
                continue;
            }
            if (!job.unkeyedBy.empty()) {
                pending.insert(id);
                directPending.insert(id);
                if (job.definition.at("kind") != "build") {
                    targetJobs.insert(id);
                }
                continue;
            }
            const auto previousJob = baseJobs.byId.find(id);
            const bool changed = selectAll || previousJob == baseJobs.byId.end() ||
                job.definitionKey != previousJob->second.definitionKey ||
                job.environment != previousJob->second.environment ||
                job.additionalInputs != previousJob->second.additionalInputs ||
                job.inputs != previousJob->second.inputs;
            if (changed && !hasProof(job)) {
                pending.insert(id);
                directPending.insert(id);
                if (job.definition.at("kind") != "build") {
                    targetJobs.insert(id);
                }
            } else if (changed && planOut && !noBase) {
                provenChanged.insert(id);
            }
        }
    }
    std::unordered_set<std::string> dependedOn;
    for (auto id = jobs.order.rbegin(); id != jobs.order.rend(); ++id) {
        if (pending.count(*id) == 0) {
            continue;
        }
        for (const auto& dependencyId : jobs.byId.at(*id).dependencies) {
            dependedOn.insert(dependencyId);
            auto& dependency = jobs.byId.at(dependencyId);
            // A build required for its outputs must run even if its verdict is proven.
            dependency.mustRun |= dependency.definition.value("skip_hashing", false);
            if (pending.count(dependencyId) == 0 && !hasProof(dependency)) {
                pending.insert(dependencyId);
            }
        }
    }

    const auto repeatKeyFor = [&](const JobKey& baseKey, std::size_t pass) -> JobKey {
        const auto hex = sha256(formatJobKey(baseKey) + ":repeat:" + std::to_string(pass));
        return parseJobKey(hex).value();
    };
    const auto occKeyFor = [&](const JobKey& baseKey, const std::string& occurrence) -> JobKey {
        const auto hex = sha256(formatJobKey(baseKey) + ":occ:" + occurrence);
        return parseJobKey(hex).value();
    };
    const auto buildDepsFor = [&](Job& job) {
        std::vector<QueueDependency> deps;
        deps.reserve(job.dependencies.size());
        for (const auto& dependencyId : job.dependencies) {
            auto& dependency = jobs.byId.at(dependencyId);
            auto requirement = DependencyRequirement::Success;
            if (dependency.definition.at("kind") == "build" && dependency.definition.value("skip_hashing", false)) {
                requirement = DependencyRequirement::LocalBuildOutput;
            } else if (!skipProofs && dependency.reusable && !dependency.mustRun) {
                requirement = DependencyRequirement::ProofOrSuccess;
            }
            deps.push_back({keyFor(dependency), requirement});
        }
        return deps;
    };

    // Pending jobs run in definition order, except that the jobs which failed in this environment's previous gate
    // go first, with the pending jobs they depend on. That only reorders: it never adds, removes or skips a job.
    Strings runOrder;
    std::unordered_set<std::string> boosted;
    {
        for (const auto& failedId : selectionOptions.failed) {
            if (pending.count(failedId) == 0 || boosted.count(failedId) != 0) {
                continue;
            }
            boosted.insert(failedId);
            std::vector<std::string> stack{failedId};
            while (!stack.empty()) {
                const auto current = std::move(stack.back());
                stack.pop_back();
                for (const auto& dependencyId : jobs.byId.at(current).dependencies) {
                    if (pending.count(dependencyId) != 0 && boosted.insert(dependencyId).second) {
                        stack.push_back(dependencyId);
                    }
                }
            }
        }
        for (const auto& id : jobs.order) {
            if (pending.count(id) != 0 && boosted.count(id) != 0) {
                runOrder.push_back(id);
            }
        }
        for (const auto& id : jobs.order) {
            if (pending.count(id) != 0 && boosted.count(id) == 0) {
                runOrder.push_back(id);
            }
        }
    }

    std::vector<QueueItem> result;
    result.reserve(pending.size() * (repeatCount > 1 ? repeatCount : 1) + selectionOptions.jobSpecs.size());
    for (const auto& id : runOrder) {
        if (hasJobSpecs && specJobIds.count(id) != 0 && dependedOn.count(id) == 0) {
            continue;
        }
        if (hasJobSpecs && seenOccurrences.count(id) != 0) {
            throw std::runtime_error("Occurrence ID collides with prerequisite job ID: " + id);
        }
        auto& job = jobs.byId.at(id);
        const bool isTarget = targetJobs.count(id) != 0;
        const bool isBuild = job.definition.at("kind") == "build";
        const std::size_t passes = (!hasJobSpecs && isTarget && !isBuild) ? repeatCount : std::size_t{1};
        const bool applyNarrowing = !hasJobSpecs && isTarget && !isBuild && narrowed;
        const bool applyExtraEnv = !hasJobSpecs && isTarget && !isBuild && !selectionOptions.extraEnv.empty();
        const bool unkeyed = !job.unkeyedBy.empty();
        const bool allowReuse = !skipProofs && !dirtyMode && !applyExtraEnv && !(explicitMode && isTarget) &&
            job.reusable && !job.mustRun && !unkeyed;
        const bool allowRecord = !dirtyMode && !applyExtraEnv && selectionOptions.recordProofs && job.reusable &&
            !job.liveData && !applyNarrowing && passes == 1 && !unkeyed;
        const bool allowHistory = !applyNarrowing && !applyExtraEnv;
        auto deps = buildDepsFor(job);

        const auto realKey = keyFor(job);
        const bool neededByDependent = dependedOn.count(id) != 0;
        for (std::size_t pass = 1; pass <= passes; ++pass) {
            const JobKey itemKey = (passes > 1 && !(pass == 1 && neededByDependent))
                ? repeatKeyFor(realKey, pass)
                : realKey;
            QueueItem item{id, itemKey, allowReuse, allowRecord, deps};
            if (passes > 1) {
                item.occurrenceId = id + "#" + std::to_string(pass);
            }
            item.recordHistory = allowHistory;
            item.dirtyRun = dirtyMode || unkeyed;
            if (applyNarrowing) {
                item.onlyTests = selectionOptions.onlyTests;
                item.focusTests = selectionOptions.focusTests;
            }
            if (!hasJobSpecs && isTarget && !isBuild && selectionOptions.contentionSeed) {
                item.contentionSeed = deriveContentionSeed(*selectionOptions.contentionSeed, pass);
            }
            if (applyExtraEnv) {
                item.extraEnv = selectionOptions.extraEnv;
            }
            if (selectionOptions.acceptKnownAdvisories) {
                // Built past a known advisory: nothing it does may stand in for a gate's run.
                item.acceptKnownAdvisories = true;
                item.recordProof = false;
            }
            if (selectionOptions.acceptUnreadableAudits) {
                // Built with a crate nobody readable vouches for: likewise.
                item.acceptUnreadableAudits = true;
                item.recordProof = false;
            }
            result.push_back(std::move(item));
        }
    }
    if (hasJobSpecs) {
        std::unordered_map<std::string, JobKey> occKeys;
        occKeys.reserve(selectionOptions.jobSpecs.size());
        for (const auto& spec : selectionOptions.jobSpecs) {
            auto& job = jobs.byId.at(spec.jobId);
            occKeys.emplace(spec.occurrenceId, occKeyFor(keyFor(job), spec.occurrenceId));
        }
        for (const auto& spec : selectionOptions.jobSpecs) {
            auto& job = jobs.byId.at(spec.jobId);
            auto deps = buildDepsFor(job);
            for (const auto& afterOcc : spec.afterOccurrences) {
                deps.push_back({occKeys.at(afterOcc), DependencyRequirement::Success, /*ordersOccurrences=*/true});
            }
            QueueItem item{spec.jobId, occKeys.at(spec.occurrenceId), false, false, std::move(deps)};
            item.occurrenceId = spec.occurrenceId;
            item.passOrder = spec.passOrder;
            item.onlyTests = spec.onlyTests;
            item.focusTests = spec.focusTests;
            item.contentionSeed = spec.contentionSeed;
            item.extraEnv = selectionOptions.extraEnv;
            for (const auto& [k, v] : spec.extraEnv) {
                item.extraEnv[k] = v;
            }
            item.recordHistory = item.onlyTests.empty() && item.focusTests.empty();
            item.dirtyRun = dirtyMode;
            if (!dirtyMode && !spec.flakeTargets.empty() && job.reusable &&
                job.definition.at("kind").get<std::string>() != "build") {
                const auto identityStr = job.identity.dump(-1, ' ', true);
                for (const auto& ft : spec.flakeTargets) {
                    const auto fileIt = current.files.find(ft.path);
                    if (fileIt == current.files.end()) {
                        continue;
                    }
                    const auto& blobOid = fileIt->second[1];
                    const auto fkey = computeFlakeKey(identityStr, job.environmentDocJson, ft.path, blobOid);
                    item.flakeTargets.push_back({fkey, ft.path, blobOid, ft.run, ft.profile, ft.seed,
                                                 job.environmentDocJson});
                }
            }
            result.push_back(std::move(item));
        }
    }
    // Build groups: every job is joined with the builds whose outputs it needs where it runs, and a group is what
    // those joins connect. Only the builds in it get the group; a group is numbered after one of its members.
    std::unordered_map<JobKey, std::size_t, JobKeyHash> positions;
    for (std::size_t i = 0; i < result.size(); ++i) {
        positions.emplace(result[i].jobKey, i);
    }
    std::vector<std::size_t> parent(result.size());
    std::iota(parent.begin(), parent.end(), std::size_t{0});
    const auto root = [&](std::size_t index) {
        while (parent[index] != index) {
            parent[index] = parent[parent[index]];
            index = parent[index];
        }
        return index;
    };
    std::vector<bool> needed(result.size(), false);
    for (std::size_t i = 0; i < result.size(); ++i) {
        for (const auto& dependency : result[i].dependencies) {
            const auto build = positions.find(dependency.jobKey);
            if (dependency.requirement == DependencyRequirement::LocalBuildOutput && build != positions.end()) {
                needed[build->second] = true;
                parent[root(i)] = root(build->second);
            }
        }
    }
    for (std::size_t i = 0; i < result.size(); ++i) {
        result[i].buildGroup = needed[i] ? root(i) + 1 : 0;
    }
    verifyCheckouts();
    if (planOut) {
        planOut->head = head;
        planOut->base = noBase ? std::string{} : base;
        planOut->checkouts = checkouts;
        planOut->dirtyRepositories = dirtyRepositoryDirectories;
        planOut->unreadableApps = jobs.unreadableApps;
        if (const auto found = toolchains.find(&current); found != toolchains.end()) {
            planOut->headToolchain = found->second;
        }
        if (const auto found = toolchains.find(&previous); found != toolchains.end()) {
            planOut->baseToolchain = found->second;
        }
        std::unordered_map<std::string, std::size_t> position;
        for (std::size_t index = 0; index < jobs.order.size(); ++index) {
            position.emplace(jobs.order[index], index);
        }
        const std::string kOutsideWorld =
            "it checks what changes outside the repository (advisories, this host), so it runs every time";
        const auto changeReasons = [&](Job& job, const std::string& id) {
            std::vector<PendingReason> found;
            const auto previousJob = baseJobs.byId.find(id);
            if (previousJob == baseJobs.byId.end()) {
                found.push_back({"new"});
                return found;
            }
            auto& baseJob = previousJob->second;
            if (baseJob.identity != job.identity) {
                found.push_back({"definition"});
            }
            const auto headNeeds = job.definition.value("host_needs", Strings{});
            const auto baseNeeds = baseJob.definition.value("host_needs", Strings{});
            if (std::set<std::string>(headNeeds.begin(), headNeeds.end()) !=
                std::set<std::string>(baseNeeds.begin(), baseNeeds.end())) {
                std::string change;
                const auto append = [&](char sign, const std::string& need) {
                    if (!change.empty()) {
                        change += ", ";
                    }
                    change += sign;
                    change += need;
                };
                for (const auto& need : headNeeds) {
                    if (std::find(baseNeeds.begin(), baseNeeds.end(), need) == baseNeeds.end()) {
                        append('+', need);
                    }
                }
                for (const auto& need : baseNeeds) {
                    if (std::find(headNeeds.begin(), headNeeds.end(), need) == headNeeds.end()) {
                        append('-', need);
                    }
                }
                found.push_back({"host-needs", {}, {}, change});
            }
            if (job.environment.value("rustc", Json()) != baseJob.environment.value("rustc", Json())) {
                const auto named = [](const std::string& toolchain) { return toolchain.empty() ? "none" : toolchain; };
                found.push_back({"compiler", {}, {},
                                 std::string(named(planOut->baseToolchain)) + " to " + named(planOut->headToolchain)});
            }
            for (const auto& dependencyId : job.dependencies) {
                const auto& headKey = jobs.byId.at(dependencyId).definitionKey;
                const auto baseDependency = baseJobs.byId.find(dependencyId);
                if (baseDependency == baseJobs.byId.end() || baseDependency->second.definitionKey != headKey) {
                    found.push_back({"dependency", dependencyId});
                }
            }
            std::set<std::string> files;
            for (const auto& [name, identity] : job.inputs) {
                files.insert(name);
            }
            for (const auto& [name, identity] : baseJob.inputs) {
                files.insert(name);
            }
            for (const auto& name : files) {
                const auto headFile = job.inputs.find(name);
                const auto baseFile = baseJob.inputs.find(name);
                std::string change;
                Strings ways;
                if (headFile != job.inputs.end() && baseFile != baseJob.inputs.end()) {
                    if (headFile->second == baseFile->second) {
                        continue;
                    }
                    change = headFile->second[1] == baseFile->second[1] && headFile->second[0] != baseFile->second[0]
                        ? "executable permission changed" : "changed";
                    ways = job.ways[name];
                } else if (headFile != job.inputs.end()) {
                    change = previous.files.count(name) != 0 ? "now names it" : "was added";
                    ways = job.ways[name];
                } else {
                    change = current.files.count(name) != 0 ? "no longer names it" : "was deleted";
                    ways = baseJob.ways[name];
                }
                // A direct name first, then each group a file came through.
                std::sort(ways.begin(), ways.end());
                if (ways.empty()) {
                    ways.push_back({});
                }
                for (const auto& way : ways) {
                    found.push_back({"file", name, way, change});
                }
            }
            return found;
        };

        std::map<std::string, std::vector<PendingReason>> reasons;
        if (!hasJobSpecs && !explicitMode) {
            for (const auto& id : directPending) {
                auto& job = jobs.byId.at(id);
                auto& jobReasons = reasons[id];
                if (!job.unkeyedBy.empty()) {
                    for (const auto& directory : job.unkeyedBy) {
                        jobReasons.push_back(
                            {"file", directory, {}, "has uncommitted changes, which no commit's keys describe"});
                    }
                } else if (selectAll) {
                    jobReasons.push_back({"every-job"});
                } else if (noBase) {
                    jobReasons.push_back({"canonical", {}, {}, job.liveData ? kOutsideWorld : "no proof for this key"});
                } else {
                    jobReasons = changeReasons(job, id);
                }
            }
            // A pending job pulls in each dependency it reads that has no proof: a skip_hashing one always.
            for (auto it = jobs.order.rbegin(); it != jobs.order.rend(); ++it) {
                if (reasons.count(*it) == 0) {
                    continue;
                }
                for (const auto& dependencyId : jobs.byId.at(*it).dependencies) {
                    auto& dependency = jobs.byId.at(dependencyId);
                    if (dependency.definition.value("skip_hashing", false) || !hasProof(dependency)) {
                        reasons[dependencyId].push_back({"pulled", *it});
                    }
                }
            }
            for (auto& [id, jobReasons] : reasons) {
                std::stable_sort(jobReasons.begin(), jobReasons.end(), [&](const auto& left, const auto& right) {
                    const auto rank = [&](const PendingReason& reason) {
                        return reason.kind == "pulled"
                            ? std::make_pair(1, position.at(reason.subject))
                            : std::make_pair(0, std::size_t{0});
                    };
                    return rank(left) < rank(right);
                });
            }
        }

        for (const auto& id : selectionOptions.keyJobs) {
            const auto found = jobs.byId.find(id);
            if (found == jobs.byId.end()) {
                throw std::runtime_error("Unknown Test Job ID: " + id);
            }
            auto& job = found->second;
            if (job.reusable && job.unkeyedBy.empty()) {
                planOut->namedKeys[id] = formatJobKey(keyFor(job));
                planOut->namedEnvironments[id] = job.environmentDocJson;
            }
        }
        for (const auto& id : jobs.order) {
            auto& job = jobs.byId.at(id);
            if (provenChanged.count(id) != 0 && pending.count(id) == 0) {
                planOut->proven.push_back(id);
                planOut->keys[id] = formatJobKey(keyFor(job));
                if (!job.hostCondition.empty()) {
                    planOut->hostConditions[id] = job.hostCondition;
                }
            }
        }
        for (const auto& id : runOrder) {
            auto& job = jobs.byId.at(id);
            const auto kind = job.definition.at("kind").get<std::string>();
            const auto command = job.definition.at("command").get<std::string>();
            const bool unkeyed = !job.unkeyedBy.empty();
            const auto keyHex = formatJobKey(keyFor(job));
            if (unkeyed) {
                planOut->unkeyed.push_back(id);
            } else {
                planOut->keys[id] = keyHex;
            }
            if (!job.hostCondition.empty()) {
                planOut->hostConditions[id] = job.hostCondition;
            }
            PlannedJobInfo info{
                id,
                kind,
                unkeyed ? std::string{} : keyHex,
                command,
                job.definition.value("description", std::string{}),
                job.dependencies,
                false,
                job.definition.value("skip_hashing", false),
                job.mustRun,
                isLocalOnlyDependencyJob(id, kind, command),
                job.hostCondition,
            };
            if (const auto found = reasons.find(id); found != reasons.end()) {
                info.reasons = found->second;
            }
            info.unkeyed = unkeyed;
            info.environmentJson = job.environmentDocJson;
            info.failedBefore = std::find(selectionOptions.failed.begin(), selectionOptions.failed.end(), id) !=
                selectionOptions.failed.end();
            planOut->pending.push_back(std::move(info));
        }
    }
    if (selectedTestCases) {
        TestCases cases;
        for (const auto& item : result) {
            const auto& id = item.testCaseId;
            if (cases.count(id) != 0) {
                continue;
            }
            const auto& definition = jobs.byId.at(id).definition;
            const auto bytes = [&](const char* field) {
                const auto megabytes = definition.value(field, std::int64_t{0});
                if (megabytes < 0 || megabytes > 1'048'576) {
                    throw std::runtime_error("Test Job " + id + " has an invalid " + field);
                }
                return megabytes * mib;
            };
            const auto optionalBytes = [&](const char* field, bool allowZero) -> std::optional<std::int64_t> {
                if (!definition.contains(field) || definition[field].is_null()) {
                    return std::nullopt;
                }
                if (!definition[field].is_number_integer() || definition[field].is_boolean()) {
                    throw std::runtime_error("Test Job " + id + " has an invalid " + field);
                }
                const auto megabytes = definition[field].get<std::int64_t>();
                if ((allowZero ? megabytes < 0 : megabytes <= 0) || megabytes > 1'048'576) {
                    throw std::runtime_error("Test Job " + id + " has an invalid " + field);
                }
                return megabytes * mib;
            };
            const auto kind = definition.at("kind").get<std::string>();
            const auto command = definition.at("command").get<std::string>();
            TestCase tc;
            tc.id = id;
            tc.kind = kind;
            tc.command = command;
            tc.description = definition.value("description", std::string{});
            tc.privateScratch = bytes("private_scratch_mib");
            tc.privateScratchSize = bytes("private_scratch_size_mib");
            tc.memoryLimit = bytes("memory_mib");
            tc.estimatedRam = optionalBytes("estimated_ram_mib", false);
            tc.estimatedDisk = optionalBytes("estimated_disk_mib", true);
            tc.hostNeeds = definition.value("host_needs", Strings{});
            tc.capabilityRequirements = jobs.byId.at(id).capabilityRequirements;
            tc.capabilityContextJson = jobs.byId.at(id).capabilityContextJson;
            tc.hostCondition = jobs.byId.at(id).hostCondition;
            tc.environmentDocJson = jobs.byId.at(id).environmentDocJson;
            if (auto& keyed = jobs.byId.at(id); keyed.reusable && keyed.unkeyedBy.empty() && !dirtyMode) {
                tc.jobKeyHex = formatJobKey(keyFor(keyed));
            }
            tc.localOnly = isLocalOnlyDependencyJob(id, kind, command);
            tc.workspaceLock = cargoTargetLock(command);
            cases.emplace(id, std::move(tc));
        }
        *selectedTestCases = std::move(cases);
    }
    if (selectedCheckouts) {
        *selectedCheckouts = std::move(checkouts);
    }
    return result;
}

}

std::vector<QueueItem> getTestsToRun(const std::string& baseCommit, const std::string& path,
                                     const std::vector<AssetRepository>& assetRepositories,
                                     const Proofs& proofs, TestCases* selectedTestCases,
                                     std::vector<ExecutionCheckout>* selectedCheckouts,
                                     const SelectionOptions& options,
                                     std::optional<std::string>* hostRequirementsOut,
                                     PlanSummary* planOut)
{
    return selectJobsImpl(baseCommit, path, assetRepositories, proofs, selectedTestCases, selectedCheckouts,
                          options, hostRequirementsOut, planOut, nullptr, nullptr);
}

PlanSummary planPendingJobs(const std::string& baseCommit, const std::string& path,
                            const std::vector<AssetRepository>& assetRepositories,
                            const Proofs& proofs, const SelectionOptions& options)
{
    const auto start = Clock::now();
    PlanSummary summary;
    static_cast<void>(selectJobsImpl(baseCommit, path, assetRepositories, proofs, nullptr, nullptr,
                                     options, nullptr, &summary, nullptr, nullptr));
    summary.selectionMilliseconds = std::chrono::duration<double, std::milli>(Clock::now() - start).count();
    return summary;
}

namespace {

bool isExactObjectId(std::string_view value)
{
    return (value.size() == 40 || value.size() == 64) &&
        value.find_first_not_of("0123456789abcdef") == std::string_view::npos;
}

// The merge manager's repairs are read from its integration checkout's repository: every name here is an exact
// commit or HEAD.
bool gitSucceeds(const PlannedTree& tree, std::vector<std::string> arguments)
{
    return runTreeGit(treeGit(tree, std::move(arguments))).status == 0;
}

std::string gitText(const PlannedTree& tree, std::vector<std::string> arguments, GitPlace place = GitPlace::Repository)
{
    const auto command = treeGit(tree, std::move(arguments), {place});
    const auto out = runTreeGit(command);
    if (out.status != 0) {
        throw std::runtime_error(joinCommand(command.arguments) + ": " + out.said());
    }
    auto text = out.text;
    while (!text.empty() && (text.back() == '\n' || text.back() == '\r' || text.back() == ' ')) {
        text.pop_back();
    }
    return text;
}

std::map<std::string, std::string> commitBlobs(const PlannedTree& tree, const std::string& commit)
{
    std::map<std::string, std::string> files;
    const auto listing = gitText(tree, {"ls-tree", "-r", "-z", "--full-tree", commit});
    std::istringstream entries(listing);
    for (std::string entry; std::getline(entries, entry, '\0');) {
        const auto tab = entry.find('\t');
        std::istringstream header(entry.substr(0, tab));
        std::string mode, type, oid;
        if (tab != std::string::npos && (header >> mode >> type >> oid)) {
            files.emplace(entry.substr(tab + 1), oid);
        }
    }
    return files;
}

// Run remerge-diff in a disposable object store (with alternate) so real repo metadata stays
// untouched.
bool resolutionEdited(const PlannedTree& tree, const std::string& revision, const std::string& file)
{
    const auto objects = tree.commonDir + "/objects";
    ScopedSelectionTempDir temporary("seeddesk-remerge");
    const auto temporaryDir = temporary.ensure().string();
    const std::string alternates = nlohmann::json(objects).dump(-1, ' ', false);
    TreeGitOptions options;
    options.environment = {"GIT_OBJECT_DIRECTORY=" + temporaryDir,
                           "GIT_ALTERNATE_OBJECT_DIRECTORIES=" + alternates};
    const auto out = runTreeGit(treeGit(tree,
                                        {"show", "--format=", "--no-color", "--no-ext-diff", "--no-textconv",
                                         "--remerge-diff", "--unified=0", revision, "--", file},
                                        options));
    if (out.status != 0) {
        throw std::runtime_error("cannot read the merge manager's merge resolution: " + out.said());
    }
    return out.text.find_first_not_of(" \t\r\n") != std::string::npos;
}

// The merge manager's repairs of exactly `base`..`head`, validated; a declaration naming another range is refused.
std::vector<nlohmann::json> declaredRepairs(const PlannedTree& tree, const nlohmann::json& document,
                                            const std::string& gateBase, const std::string& base,
                                            const std::string& head)
{
    const auto refuse = [](const std::string& why) -> std::runtime_error {
        return std::runtime_error("the merge manager's repair declaration cannot be used: " + why);
    };
    const std::set<std::string> fields{"schema", "base", "head", "repairs"};
    std::set<std::string> present;
    if (document.is_object()) {
        for (const auto& [name, value] : document.items()) {
            present.insert(name);
        }
    }
    if (!document.is_object() || present != fields || !document.at("schema").is_number_integer() ||
        document.at("schema").get<std::int64_t>() != 1 || document.at("base") != base ||
        document.at("head") != head || gateBase != base || !document.at("repairs").is_array()) {
        throw refuse("the declaration does not name this exact integration range");
    }
    std::set<std::string> seen;
    std::vector<nlohmann::json> repairs;
    for (const auto& repair : document.at("repairs")) {
        std::set<std::string> keys;
        if (repair.is_object()) {
            for (const auto& [name, value] : repair.items()) {
                keys.insert(name);
            }
        }
        if (!repair.is_object() || keys != std::set<std::string>{"before", "after"} ||
            !repair.at("before").is_array() || repair.at("before").empty() || repair.at("before").size() > 2) {
            throw refuse("a repair must name its result and one or two input commits");
        }
        std::vector<nlohmann::json> oids(repair.at("before").begin(), repair.at("before").end());
        oids.push_back(repair.at("after"));
        for (const auto& oid : oids) {
            if (!oid.is_string() || !isExactObjectId(oid.get<std::string>())) {
                throw refuse("a repair does not name an exact existing commit");
            }
            const auto value = oid.get<std::string>();
            const auto resolved = runTreeGit(treeGit(tree, {"rev-parse", "--verify", "--quiet", value + "^{commit}"}));
            if (resolved.status != 0 || resolved.text.substr(0, resolved.text.find('\n')) != value) {
                throw refuse("a repair does not name an exact existing commit");
            }
        }
        const auto after = repair.at("after").get<std::string>();
        if (seen.count(after) != 0 || !gitSucceeds(tree, {"merge-base", "--is-ancestor", after, head}) ||
            gitSucceeds(tree, {"merge-base", "--is-ancestor", after, base})) {
            throw refuse("a repair is duplicated or outside this integration range");
        }
        seen.insert(after);
        repairs.push_back(repair);
    }
    return repairs;
}

}

FlakePlanSummary planFlakeGate(const std::string& baseCommit, const std::string& path,
                               const std::vector<AssetRepository>& assetRepositories,
                               const FlakePlanOptions& options, const Proofs& proofs)
{
    const auto start = Clock::now();
    FlakePlanSummary summary;
    SelectionOptions opts;
    // The Flake Gate keeps proofs for committed content: it reads HEAD as committed, beside any edit.
    opts.skipCleanCheck = true;
    opts.vmCache = options.vmCache;
    opts.rustupForTests = options.rustupForTests;
    FlakeRepairFilter repairs;
    if (options.repairs && !baseCommit.empty()) {
        repairs = [&](const std::vector<std::string>& changed,
                      const std::map<std::string, std::array<std::string, 2>>& headFiles) {
            const auto tree = PlannedTree::open(path);
            const auto head = gitText(tree, {"rev-parse", "--verify", "HEAD^{commit}"}, GitPlace::OwnDirectory);
            const auto base = gitText(tree, {"rev-parse", "--verify", baseCommit + "^{commit}"},
                                      baseCommit.rfind("HEAD", 0) == 0 ? GitPlace::OwnDirectory : GitPlace::Repository);
            std::set<std::string> authored;
            for (const auto& repair : declaredRepairs(tree, *options.repairs, options.gateBase, base, head)) {
                const auto after = repair.at("after").get<std::string>();
                const auto afterFiles = commitBlobs(tree, after);
                std::set<std::string> files;
                for (const auto& file : changed) {
                    const auto inAfter = afterFiles.find(file);
                    const auto inHead = headFiles.find(file);
                    if (inAfter != afterFiles.end() && inHead != headFiles.end() && inAfter->second == inHead->second[1]) {
                        files.insert(file);
                    }
                }
                for (const auto& before : repair.at("before")) {
                    const auto beforeFiles = commitBlobs(tree, before.get<std::string>());
                    for (auto it = files.begin(); it != files.end();) {
                        const auto inBefore = beforeFiles.find(*it);
                        if (inBefore != beforeFiles.end() && inBefore->second == afterFiles.at(*it)) {
                            it = files.erase(it);
                        } else {
                            ++it;
                        }
                    }
                }
                if (!files.empty()) {
                    std::istringstream parents(gitText(tree, {"show", "-s", "--format=%P", after}));
                    const std::vector<std::string> named{std::istream_iterator<std::string>(parents), {}};
                    if (named.size() == 2) {
                        for (auto it = files.begin(); it != files.end();) {
                            it = resolutionEdited(tree, after, *it) ? std::next(it) : files.erase(it);
                        }
                    }
                }
                authored.insert(files.begin(), files.end());
            }
            return std::vector<std::string>(authored.begin(), authored.end());
        };
    }
    static_cast<void>(selectJobsImpl(baseCommit, path, assetRepositories, proofs, nullptr, nullptr,
                                     opts, nullptr, nullptr, &summary, &repairs));
    if (!summary.lintSelected.empty()) {
        SelectionOptions lint;
        lint.skipCleanCheck = true;
        lint.failed = options.failed;
        lint.vmCache = options.vmCache;
        lint.rustupForTests = options.rustupForTests;
        for (const auto& [id, dependencies] : summary.lintDependencies) {
            lint.scope.insert(id);
        }
        summary.lintPlan = planPendingJobs(baseCommit, path, assetRepositories, proofs, lint);
        std::set<std::string> wanted;
        std::unordered_set<std::string> pendingIds;
        for (const auto& item : summary.lintPlan.pending) {
            pendingIds.insert(item.id);
        }
        std::vector<std::string> stack;
        for (const auto& id : summary.lintSelected) {
            if (pendingIds.count(id) != 0 && wanted.insert(id).second) {
                stack.push_back(id);
            }
        }
        while (!stack.empty()) {
            const auto id = std::move(stack.back());
            stack.pop_back();
            for (const auto& dependencyId : summary.lintDependencies.at(id)) {
                if (wanted.insert(dependencyId).second) {
                    stack.push_back(dependencyId);
                }
            }
        }
        auto& pending = summary.lintPlan.pending;
        pending.erase(std::remove_if(pending.begin(), pending.end(),
                                     [&](const PlannedJobInfo& item) { return wanted.count(item.id) == 0; }),
                      pending.end());
        for (const auto& item : pending) {
            summary.lintJobs.push_back(item.id);
        }
    }
    summary.selectionMilliseconds = std::chrono::duration<double, std::milli>(Clock::now() - start).count();
    return summary;
}

std::vector<QueueItem> getTestsToRun(const std::string& baseCommit, const std::string& path,
                                     const std::vector<AssetRepository>& assetRepositories,
                                     const Proofs& proofs, TestCases* selectedTestCases,
                                     std::vector<ExecutionCheckout>* selectedCheckouts,
                                     bool ignoreProofs, bool selectAll,
                                     std::optional<std::string>* hostRequirementsOut)
{
    SelectionOptions opts;
    opts.ignoreProofs = ignoreProofs;
    opts.selectAll = selectAll;
    return getTestsToRun(baseCommit, path, assetRepositories, proofs, selectedTestCases, selectedCheckouts,
                         opts, hostRequirementsOut);
}

Request makeRequest(std::uint64_t id, std::string worktree, std::string base,
                    std::vector<AssetRepository> assetRepositories, const Proofs& proofs,
                    const SelectionOptions& options, PlanSummary* planOut)
{
    Request request;
    request.id = id;
    request.worktree = std::move(worktree);
    request.base = std::move(base);
    request.assetRepositories = std::move(assetRepositories);
    request.submittedAt = std::chrono::system_clock::now();
    request.dirty = options.dirty;

    const auto start = Clock::now();
    auto items = getTestsToRun(request.base, request.worktree, request.assetRepositories, proofs,
                               &request.testCases, &request.checkouts, options,
                               &request.hostRequirementsJson, planOut);
    if (request.base.empty() && !request.checkouts.empty()) {
        request.base = request.checkouts.front().head;
    }
    DirtyOverlays overlays;
    for (const auto& checkout : request.checkouts) {
        // A dirty request carries every checkout's uncommitted changes; otherwise only an asset repository read
        // with its own carries them, and only the jobs it reaches run without a proof.
        if ((options.dirty && !checkout.pinnedCommit) || checkout.dirty) {
            overlays.emplace(checkout.name, captureDirtyOverlay(checkout.path));
        }
    }
    if (!overlays.empty()) {
        request.dirtyOverlays = std::make_shared<const DirtyOverlays>(std::move(overlays));
    }
    request.selectionMilliseconds = std::chrono::duration<double, std::milli>(Clock::now() - start).count();
    if (planOut) {
        planOut->selectionMilliseconds = request.selectionMilliseconds;
    }
    for (auto& item : items) {
        const auto occId = item.effectiveId();
        request.jobs.try_emplace(occId);
        request.selected.emplace(occId, item);
        request.queue.push_back(std::move(item));
    }
    return request;
}

Request makeRequest(std::uint64_t id, std::string worktree, std::string base,
                    std::vector<AssetRepository> assetRepositories, const Proofs& proofs,
                    bool ignoreProofs, bool selectAll)
{
    SelectionOptions opts;
    opts.ignoreProofs = ignoreProofs;
    opts.selectAll = selectAll;
    return makeRequest(id, std::move(worktree), std::move(base), std::move(assetRepositories), proofs, opts);
}

bool requestMustStayLocal(const Request& request, bool localOnlyRequested) noexcept
{
    // Build outputs are installed here, and a result is brought back whole: neither comes from a gate runner server.
    return localOnlyRequested || (!request.exportPaths.empty() && !request.exportEvidenceOnly) ||
        !request.exportResults.empty();
}

void pinRequestToLocal(Request& request)
{
    for (auto& [id, testCase] : request.testCases) {
        static_cast<void>(id);
        testCase.localOnly = true;
    }
}

std::vector<std::string> exportSourceRunners(const Request& request)
{
    std::vector<std::string> runners;
    const auto add = [&](const std::string& runner) {
        const auto workspace = request.workspaces.find(runner);
        if (workspace != request.workspaces.end() && workspace->second &&
            std::find(runners.begin(), runners.end(), runner) == runners.end()) {
            runners.push_back(runner);
        }
    };
    if (!request.exportEvidenceOnly || !request.exportResults.empty()) {
        add("local");
        return runners;
    }
    // Prefer runners where jobs completed so multi-runner requests do not export an empty dir from
    // home.
    const auto completedOn = [&](const std::string& runner) {
        const auto it = request.completed.find(runner);
        return it != request.completed.end() && !it->second.empty();
    };
    if (request.home && completedOn(*request.home)) {
        add(*request.home);
    }
    for (const auto& [runner, workspace] : request.workspaces) {
        static_cast<void>(workspace);
        if (completedOn(runner)) {
            add(runner);
        }
    }
    if (request.home) {
        add(*request.home);
    }
    for (const auto& [runner, workspace] : request.workspaces) {
        static_cast<void>(workspace);
        add(runner);
    }
    return runners;
}

std::optional<AdHocRunTree> adHocRunTree(const std::filesystem::path& workdir)
{
    // Walked by descriptor from the folder up, never through a link: the first `.git` entry found ends the walk.
    open_how how{};
    how.flags = O_PATH | O_DIRECTORY | O_CLOEXEC;
    how.resolve = RESOLVE_NO_SYMLINKS | RESOLVE_NO_MAGICLINKS;
    ScopedFd folder(static_cast<int>(syscall(SYS_openat2, AT_FDCWD, workdir.c_str(), &how, sizeof how)));
    if (folder.get() < 0) {
        return std::nullopt;
    }
    auto at = workdir;
    while (true) {
        struct stat entry{};
        if (::fstatat(folder.get(), ".git", &entry, AT_SYMLINK_NOFOLLOW) == 0) {
            break;
        }
        if (!at.has_relative_path()) {
            return std::nullopt;
        }
        ScopedFd parent(::openat(folder.get(), "..", O_PATH | O_DIRECTORY | O_CLOEXEC | O_NOFOLLOW));
        if (parent.get() < 0) {
            return std::nullopt;
        }
        folder = std::move(parent);
        at = at.parent_path();
    }
    struct stat found{};
    if (::fstat(folder.get(), &found) != 0) {
        return std::nullopt;
    }
    // A repository nobody trusts, such as one made inside a worktree, is run as plain files.
    auto tree = PlannedTree::tryOpen(at.string());
    if (!tree || tree->device != found.st_dev || tree->inode != found.st_ino) {
        return std::nullopt;
    }
    const auto head = runTreeGit(treeGit(*tree, {"rev-parse", "--verify", "HEAD^{commit}"}, {GitPlace::OwnDirectory}));
    if (head.status != 0) {
        return std::nullopt;
    }
    return AdHocRunTree{std::move(*tree), at, withoutNewline(head.text)};
}

DiagnosticInputPackage parseDiagnosticInputPackage(const nlohmann::json& doc)
{
    if (!doc.is_object() || doc.size() != 2 || !doc.contains("schema") || !doc.contains("files")) {
        throw std::runtime_error("Malformed diagnostic input package");
    }
    const auto& schema = doc.at("schema");
    if (!schema.is_number_integer() || schema.is_boolean() || schema.get<std::int64_t>() != 1) {
        throw std::runtime_error("Diagnostic inputs require a version 1 manifest with 1 to 16 files");
    }
    const auto& files = doc.at("files");
    if (!files.is_array() || files.empty() || files.size() > diagnosticInputsMaxFiles) {
        throw std::runtime_error("Diagnostic inputs require a version 1 manifest with 1 to 16 files");
    }

    const auto isAsciiAlnum = [](char c) noexcept {
        return (c >= 'A' && c <= 'Z') || (c >= 'a' && c <= 'z') || (c >= '0' && c <= '9');
    };
    const auto isLowerHex = [](char c) noexcept {
        return (c >= '0' && c <= '9') || (c >= 'a' && c <= 'f');
    };

    DiagnosticInputPackage package;
    package.schema = 1;
    package.files.reserve(files.size());
    std::set<std::string> names;
    std::uint64_t totalBytes = 0;

    for (const auto& item : files) {
        if (!item.is_object() || item.size() != 5 || !item.contains("name") || !item.contains("source") ||
            !item.contains("size_bytes") || !item.contains("sha256") || !item.contains("data_base64")) {
            throw std::runtime_error("Malformed diagnostic input file");
        }
        if (!item.at("name").is_string() || !item.at("source").is_string() || !item.at("sha256").is_string() ||
            !item.at("data_base64").is_string()) {
            throw std::runtime_error("Malformed diagnostic input file");
        }
        const auto& sizeVal = item.at("size_bytes");
        if (!sizeVal.is_number_integer() || sizeVal.is_boolean()) {
            throw std::runtime_error("Diagnostic input sizes and SHA256 hashes must be explicit and bounded");
        }
        std::uint64_t sizeBytes = 0;
        if (sizeVal.is_number_unsigned()) {
            sizeBytes = sizeVal.get<std::uint64_t>();
        } else {
            const auto signedSize = sizeVal.get<std::int64_t>();
            if (signedSize < 0) {
                throw std::runtime_error("Diagnostic input sizes and SHA256 hashes must be explicit and bounded");
            }
            sizeBytes = static_cast<std::uint64_t>(signedSize);
        }

        const auto name = item.at("name").get<std::string>();
        bool validName = !name.empty() && name.size() <= 128 && isAsciiAlnum(name.front()) && name != "manifest.json";
        for (const char c : name) {
            if (!(isAsciiAlnum(c) || c == '.' || c == '_' || c == '-')) {
                validName = false;
                break;
            }
        }
        if (!validName || !names.insert(name).second) {
            throw std::runtime_error(
                "Diagnostic input names must be unique flat filenames; manifest.json is reserved");
        }

        const auto source = item.at("source").get<std::string>();
        if (source.size() > 512 || !validRelativeSubpath(source)) {
            throw std::runtime_error("Diagnostic input sources must be paths below this chat's workspace");
        }

        const auto sha256 = item.at("sha256").get<std::string>();
        bool validSha = (sha256.size() == 64);
        for (const char c : sha256) {
            if (!isLowerHex(c)) {
                validSha = false;
                break;
            }
        }
        if (sizeBytes > diagnosticInputsMaxBytes || !validSha) {
            throw std::runtime_error("Diagnostic input sizes and SHA256 hashes must be explicit and bounded");
        }
        if (totalBytes + sizeBytes > diagnosticInputsMaxBytes) {
            throw std::runtime_error("Diagnostic inputs exceed the 8,000,000 byte aggregate limit");
        }
        totalBytes += sizeBytes;

        const auto& encoded = item.at("data_base64").get_ref<const std::string&>();
        std::string decoded;
        if (!decodeStrictBase64(encoded, static_cast<std::size_t>(sizeBytes), decoded)) {
            throw std::runtime_error("Diagnostic input base64 encoding does not match its manifest");
        }
        if (decoded.size() != sizeBytes || sha256Hex(decoded) != sha256) {
            throw std::runtime_error("Diagnostic input " + name + " does not match its size and SHA256");
        }
        package.files.push_back(DiagnosticInputFile{name, source, sizeBytes, sha256, std::move(decoded)});
    }

    nlohmann::json manifestFiles = nlohmann::json::array();
    for (const auto& file : package.files) {
        manifestFiles.push_back(nlohmann::json{
            {"name", file.name},
            {"source", file.source},
            {"size_bytes", file.sizeBytes},
            {"sha256", file.sha256},
        });
    }
    const nlohmann::json manifestDoc{{"schema", 1}, {"files", std::move(manifestFiles)}};
    package.manifestJson = manifestDoc.dump(-1, ' ', false);
    if (package.manifestJson.size() > diagnosticInputsManifestMaxBytes) {
        throw std::runtime_error("Diagnostic input manifest exceeds the 65,536 byte limit");
    }
    package.manifestSha256 = sha256Hex(package.manifestJson);
    return package;
}

Request makeAdHocRequest(std::uint64_t id, const AdHocRunOptions& options)
{
    if (options.workdir.empty() || options.workdir.find('\0') != std::string::npos) {
        throw std::runtime_error("Ad-hoc run requires a valid working directory");
    }
    const auto workdirPath = std::filesystem::weakly_canonical(std::filesystem::path(absolutePath(options.workdir)));
    std::error_code ec;
    if (!std::filesystem::is_directory(workdirPath, ec) || ec) {
        throw std::runtime_error("Working directory does not exist: " + workdirPath.string());
    }
    if (options.command.empty() || options.command.find('\0') != std::string::npos) {
        throw std::runtime_error("Ad-hoc run requires a non-empty command");
    }
    if (options.kind != "check" && options.kind != "tests" && options.kind != "build" && options.kind != "vm" &&
        options.kind != "format") {
        throw std::runtime_error("Invalid ad-hoc job kind '" + options.kind +
                                 "'; expected check, tests, build, vm or format");
    }
    if (!validCacheName(options.label)) {
        throw std::runtime_error("Invalid ad-hoc label '" + options.label + "'");
    }
    if (!options.historyKey.empty() && !validCacheName(options.historyKey)) {
        throw std::runtime_error("Invalid ad-hoc history_key '" + options.historyKey + "'");
    }
    if (!options.cacheName.empty() && !validCacheName(options.cacheName)) {
        throw std::runtime_error("Invalid cache name '" + options.cacheName + "'");
    }
    if (options.memoryLimitBytes < 0 || options.memoryLimitBytes > 1'048'576 * mib) {
        throw std::runtime_error("Invalid memory limit for ad-hoc run");
    }
    if (options.timeLimitSeconds < 0 || options.timeLimitSeconds > 24 * 3600) {
        throw std::runtime_error("Invalid time limit for ad-hoc run");
    }
    for (const auto& [envKey, envVal] : options.extraEnv) {
        if (!validExtraEnvName(envKey) || envVal.find('\0') != std::string::npos) {
            throw std::runtime_error("Invalid or reserved environment variable name: " + envKey);
        }
    }

    const auto start = Clock::now();
    Request request;
    request.id = id;
    request.submittedAt = std::chrono::system_clock::now();
    request.adHoc = true;
    request.cacheName = options.cacheName;
    request.assetRepositories = options.assetRepositories;
    request.diagnosticInputs = options.diagnosticInputs;
    if (options.diagnosticInputs) {
        request.diagnosticInputsManifestSha256 = options.diagnosticInputs->manifestSha256;
    }

    const auto readHostRequirementsIfPresent = [&](const std::filesystem::path& rootDir) {
        const auto reqPath = rootDir / "config" / "host-requirements.json";
        const ScopedFd fd(::open(reqPath.c_str(), O_RDONLY | O_NONBLOCK | O_CLOEXEC));
        struct stat st{};
        if (fd.get() < 0 || ::fstat(fd.get(), &st) != 0 || !S_ISREG(st.st_mode)) {
            return;
        }
        std::string bytes;
        std::array<char, 65536> buffer{};
        while (true) {
            const ssize_t count = ::read(fd.get(), buffer.data(), buffer.size());
            if (count < 0) {
                if (errno == EINTR) {
                    continue;
                }
                return;
            }
            if (count == 0) {
                break;
            }
            bytes.append(buffer.data(), static_cast<std::size_t>(count));
        }
        request.hostRequirementsJson = std::move(bytes);
    };

    std::string subdir;
    bool usedGit = false;
    DirtyOverlays overlays;
    if (const auto runTree = adHocRunTree(workdirPath)) {
        const auto& gitRoot = runTree->root;
        usedGit = true;
        const auto& head = runTree->head;
        if (workdirPath != gitRoot) {
            const auto rel = std::filesystem::relative(workdirPath, gitRoot, ec).generic_string();
            if (!ec && !rel.empty() && rel != ".") {
                if (!validRelativeSubpath(rel)) {
                    throw std::runtime_error("Working directory is not a clean subpath of its Git root: " + rel);
                }
                subdir = rel;
            }
        }
        request.worktree = gitRoot.string();
        if (options.commit) {
            // The commit, as the repository's own objects hold it; its working tree is never read.
            const auto found = runTreeGit(treeGit(runTree->tree, {"rev-parse", "--verify", "--quiet",
                                                                  "--end-of-options", *options.commit + "^{commit}"}));
            if (found.status != 0 || withoutNewline(found.text) != *options.commit) {
                throw std::runtime_error("Commit " + *options.commit + " is not in the repository of " +
                                         gitRoot.string() + ".");
            }
            request.base = *options.commit;
            request.checkouts.push_back({gitRoot.string(), *options.commit, {}, *options.commit, false, true});
            request.dirty = false;
        } else {
            request.base = head;
            request.checkouts.push_back({gitRoot.string(), head, {}, head});
            request.dirty = options.dirty;
            if (options.dirty) {
                overlays.emplace("", captureDirtyOverlay(gitRoot.string()));
            }
        }
        if (options.commit) {
            const auto requirements = runTreeGit(
                treeGit(runTree->tree, {"cat-file", "blob", *options.commit + ":config/host-requirements.json"}));
            if (requirements.status == 0) {
                request.hostRequirementsJson = requirements.text;
            }
        } else {
            readHostRequirementsIfPresent(gitRoot);
        }

        std::unordered_set<std::string> seenAssets;
        for (const auto& [name, checkout, assetBase, pinnedCommit] : options.assetRepositories) {
            if (!validLowerIdentifier(name)) {
                throw std::runtime_error("Invalid asset repository name: " + name);
            }
            if (!seenAssets.insert(name).second) {
                throw std::runtime_error("Asset repository " + name + " is given twice");
            }
            if (!std::filesystem::path(checkout).is_absolute() || checkout.find('\0') != std::string::npos) {
                throw std::runtime_error("The checkout of asset repository " + name + " must be an absolute path");
            }
            const auto assetTree = PlannedTree::open(checkout);
            // A repository given as a commit of its clone is that commit, never its working tree.
            const auto assetHeadRes = runTreeGit(
                pinnedCommit ? treeGit(assetTree, {"rev-parse", "--verify", "--quiet", "--end-of-options",
                                                   *pinnedCommit + "^{commit}"})
                             : treeGit(assetTree, {"rev-parse", "--verify", "HEAD^{commit}"},
                                       {GitPlace::OwnDirectory}));
            if (pinnedCommit && (assetHeadRes.status != 0 || withoutNewline(assetHeadRes.text) != *pinnedCommit)) {
                throw std::runtime_error("Asset repository " + name + ": commit " + *pinnedCommit + " is not in " +
                                         checkout + ".");
            }
            if (assetHeadRes.status != 0) {
                throw std::runtime_error("Could not resolve HEAD for asset repository " + name);
            }
            const auto assetHead = withoutNewline(assetHeadRes.text);
            request.checkouts.push_back({checkout, assetHead, name, assetBase, false, pinnedCommit.has_value()});
            if (options.dirty && !pinnedCommit) {
                overlays.emplace(name, captureDirtyOverlay(checkout));
            }
        }
    }
    if (!usedGit && options.commit) {
        throw std::runtime_error("A run of commit " + *options.commit + " needs a working folder in a repository " +
                                 "SDScheduler plans; " + workdirPath.string() + " is not in one.");
    }
    if (!usedGit) {
        request.worktree = workdirPath.string();
        request.base = "adhoc";
        request.dirty = true;
        overlays.emplace("", captureDirectorySnapshot(workdirPath.string()));
        readHostRequirementsIfPresent(workdirPath);
    }
    if (!overlays.empty()) {
        request.dirtyOverlays = std::make_shared<const DirtyOverlays>(std::move(overlays));
    }

    TestCase tc;
    tc.id = options.label;
    tc.kind = options.kind;
    tc.command = options.command;
    tc.description = "Ad-hoc command";
    tc.memoryLimit = options.memoryLimitBytes;
    tc.timeLimitSeconds = options.timeLimitSeconds;
    tc.localOnly = options.localOnly;
    tc.adHoc = true;
    if (!options.historyKey.empty()) {
        tc.historyKey = "adhoc:" + options.historyKey;
    }
    tc.subdir = subdir;
    tc.cacheName = options.cacheName;
    tc.diagnosticInputs = options.diagnosticInputs;

    std::string keyMaterial = "adhoc:";
    keyMaterial += request.worktree;
    keyMaterial.push_back('\0');
    keyMaterial += options.label;
    keyMaterial.push_back('\0');
    keyMaterial += options.command;
    keyMaterial.push_back('\0');
    keyMaterial += leaseToken();

    QueueItem item;
    item.testCaseId = options.label;
    item.jobKey = parseJobKey(sha256Hex(keyMaterial)).value();
    item.allowProofReuse = false;
    item.recordProof = false;
    item.recordHistory = !options.historyKey.empty();
    item.dirtyRun = request.dirty;
    item.extraEnv = options.extraEnv;

    request.selectionMilliseconds = std::chrono::duration<double, std::milli>(Clock::now() - start).count();
    request.jobs[options.label].historyKey = tc.historyKey;
    request.testCases.emplace(options.label, std::move(tc));
    request.selected.emplace(options.label, item);
    request.queue.push_back(std::move(item));
    return request;
}
