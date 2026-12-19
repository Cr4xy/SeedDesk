#pragma once

#include "src/common.hpp"

#include <atomic>
#include <chrono>
#include <condition_variable>
#include <csignal>
#include <cstdint>
#include <filesystem>
#include <functional>
#include <map>
#include <memory>
#include <mutex>
#include <optional>
#include <poll.h>
#include <set>
#include <stdexcept>
#include <string>
#include <string_view>
#include <thread>
#include <vector>

enum class CommandEndedBy
{
    Itself,
    TimeLimit,
    ServiceStopping,
    NoFileDescriptor,
};

struct CommandOutput
{
    int status = 1;
    std::string text;
    std::string errors;
    CommandEndedBy endedBy = CommandEndedBy::Itself;

    // What it said last, errors first.
    std::string said() const;
};

// Waits on descriptors while enforcing an optional wall-clock time limit and `executionInterrupted` on a child
// running in its own process group (`spawnPiped` / `spawnWithFds`). Must be destroyed (or finished) before the
// caller reaps `pid`, so `kill(-pid, SIGKILL)` never reaches a reused process number.
class LimitedWait
{
public:
    LimitedWait() = default;
    LimitedWait(pid_t pid, std::optional<std::chrono::milliseconds> limit) noexcept;
    ~LimitedWait();

    LimitedWait(const LimitedWait&) = delete;
    LimitedWait& operator=(const LimitedWait&) = delete;

    int pidFd() const noexcept { return pidfd; }
    CommandEndedBy endedBy() const noexcept { return ended; }
    int wait(pollfd* fds, nfds_t count);

private:
    void endGroup(CommandEndedBy reason) noexcept;

    pid_t pid = -1;
    int pidfd = -1;
    std::optional<Clock::time_point> deadline;
    CommandEndedBy ended = CommandEndedBy::Itself;
};

std::string lastLine(const std::string& text);
std::string withoutNewline(std::string text);
int runLocalProcess(std::vector<std::string> arguments, const std::filesystem::path& log);
// With `heldFolder` (a descriptor) the command finds that folder as its descriptor 3. With `environment`, the
// command gets exactly those `NAME=value` entries as its environment instead of SDScheduler's. With `limit`, the
// command's process group is ended if the limit passes or `executionInterrupted` is set.
CommandOutput runLocal(const std::vector<std::string>& arguments, const std::string& input = {}, int heldFolder = -1,
                       const std::vector<std::string>* environment = nullptr,
                       std::optional<std::chrono::milliseconds> limit = {});

// Git directories are read by SDScheduler itself and never discovered by Git, so nothing in a tree
// controls repo, config, or hooks. Only the configured SeedDesk repo, Asset Repositories store
// clones, and their linked worktrees are opened.
struct PlannedTree
{
    // The work tree, with every link resolved; empty for a repository SDScheduler made itself without one.
    std::string worktree;
    // The repository's common Git directory, and the tree's own Git directory: the same folder for a repository's
    // own work tree, `<common>/worktrees/<leaf>` for a linked worktree.
    std::string commonDir;
    std::string gitDir;
    dev_t device = 0;
    ino_t inode = 0;

    // Opens the tree at `path`: its `.git` is read without following links, and must be the configured
    // repository's or a store clone's own Git directory, or a linked worktree's pointer into one of those whose
    // private directory points back at this tree. Refuses anything else, naming `path`.
    static PlannedTree open(const std::string& path);
    static std::optional<PlannedTree> tryOpen(const std::string& path, std::string* why = nullptr);
    // A repository SDScheduler made itself and alone writes, such as a planning probe's object staging or a
    // runner's bare repository: `gitDir` names it.
    static PlannedTree own(std::string gitDir);
};

// The repositories SDScheduler opens trees of (`PlannedTree::open`): the common Git directory of the repository it
// was started on, and `forTests`, the common Git directories a test names. Set once when the program starts.
void setTrustedRepositories(const std::optional<std::filesystem::path>& configuredCommonGitDir,
                            const std::vector<std::string>& forTests);
void trustGitDirectoryForTests(const std::filesystem::path& commonGitDir);
// `SDSCHEDULER_TRUSTED_GIT_DIRS_FOR_TESTS`, colon-separated common Git directories: tests and the manual chaos soak
// name the repositories they made with it. SeedDesk never sets it.
std::vector<std::string> trustedGitDirsForTestsFromEnvironment();
// Where the Asset Repositories store keeps its clones, one `<name>/.git` each. The same path is
// `STORE_UNDER_HOME` in crates/seeddesk-asset-repositories/src/locations.rs.
std::filesystem::path assetRepositoryStore();

// Whether a repository's `config` text switches on per-worktree configuration (`extensions.worktreeConfig`), read as
// Git reads the repository format: that one file, its includes not followed, the last definition winning.
bool repositoryConfigEnablesWorktreeConfig(const std::string& config);

enum class GitPlace
{
    // The common Git directory, without a work tree: objects, and every shared name such as a branch.
    Repository,
    // The tree's own Git directory, without a work tree: its `HEAD`.
    OwnDirectory,
    // The tree's own Git directory and its work tree: status.
    WorkTree,
};

struct TreeGitOptions
{
    GitPlace place = GitPlace::Repository;
    // Commands that write leave out `GIT_OPTIONAL_LOCKS=0`.
    bool writes = false;
    // Settings beside the fixed ones, as `name=value` (for example the one transport a command needs).
    std::vector<std::string> settings{};
    // Environment entries beside the fixed ones, `NAME=value`.
    std::vector<std::string> environment{};
    // A command that runs Git, such as `timeout`, put before it.
    std::vector<std::string> wrapper{};
};

// Maximum time a Git command on a requested tree may run before SDScheduler ends it. Must stay below the
// 120-second answer timeout of clients and the Mutator build broker so callers receive the error reply.
inline constexpr std::chrono::milliseconds treeGitLimit = std::chrono::seconds(90);
inline constexpr std::chrono::milliseconds workspacePreparationLimit = std::chrono::minutes(10);

class ScopedTreeGitLimitForTest
{
public:
    explicit ScopedTreeGitLimitForTest(std::chrono::milliseconds limit);
    ~ScopedTreeGitLimitForTest();

    ScopedTreeGitLimitForTest(const ScopedTreeGitLimitForTest&) = delete;
    ScopedTreeGitLimitForTest& operator=(const ScopedTreeGitLimitForTest&) = delete;

private:
    std::chrono::milliseconds previous;
};

class ScopedWorkspacePreparationLimitForTest
{
public:
    explicit ScopedWorkspacePreparationLimitForTest(std::chrono::milliseconds limit);
    ~ScopedWorkspacePreparationLimitForTest();

    ScopedWorkspacePreparationLimitForTest(const ScopedWorkspacePreparationLimitForTest&) = delete;
    ScopedWorkspacePreparationLimitForTest& operator=(const ScopedWorkspacePreparationLimitForTest&) = delete;

private:
    std::chrono::milliseconds previous;
};

struct TreeGitCommand
{
    std::vector<std::string> arguments;
    std::vector<std::string> environment;
    std::optional<std::chrono::milliseconds> limit{};
    std::string treeName{};
};

// Every requested tree Git command runs through here: sets GIT_DIR and GIT_COMMON_DIR (and
// GIT_WORK_TREE for WorkTree), strips inherited GIT_* and SSH_ASKPASS, disables system/global
// config, and neutralizes program-spawning keys via GIT_CONFIG_* so child git processes inherit
// them.
TreeGitCommand treeGit(const PlannedTree& tree, std::vector<std::string> arguments, const TreeGitOptions& options = {});
void throwIfTreeGitEnded(CommandEndedBy endedBy, const std::string& treeName);
CommandOutput runTreeGit(const TreeGitCommand& command, const std::string& input = {});
// The environment of `treeGit` without naming a repository, for the Git that finds SDScheduler's own configured
// checkout's common directory when it starts (`resolveCommonGitDir`).
std::vector<std::string> checkoutGitEnvironment();
// The fixed settings and variables of `treeGit` as shell `export` lines, for the job workspace's preparation, with
// every inherited `GIT_*` variable and `SSH_ASKPASS` unset first.
std::string treeGitShellEnvironment();

enum class SshFailureKind
{
    Other,
    TailscaleNeedsLogin,
    AuthenticationFailed,
    HostKeyFailed,
    Unreachable,
};

struct SshDiagnosis
{
    SshFailureKind kind = SshFailureKind::Other;
    std::string message;
    std::string loginUrl;
};

SshDiagnosis classifySshError(std::string_view stderrText, std::string_view alias = {});

// SSH itself failed to reach the machine (its own exit status 255), as opposed to the command failing there.
struct ConnectionLost : std::runtime_error
{
    SshFailureKind failureKind = SshFailureKind::Other;
    std::string loginUrl;

    explicit ConnectionLost(const std::string& message, SshFailureKind kind = SshFailureKind::Other,
                            std::string url = {})
        : std::runtime_error(message), failureKind(kind), loginUrl(std::move(url))
    {
    }
};

// Manages multiplexed SSH connections; MaxSessions refusal marks a connection full until an active
// command ends and retries on another (no limit is assumed since places are held before open and
// after close). The last command closes its connection unless it is the machine's only open one
// (kept for the 1s resource probe); systemd or next-start cleanup reaps leftovers.
class SshConnections
{
public:
    static SshConnections& instance();

    void setControlDirectory(std::filesystem::path directory);
    std::string controlPath(const std::string& address, std::uint64_t connection) const;
    std::vector<std::string> sshBase(const std::string& address, std::uint64_t connection) const;
    std::vector<std::string> sshOptions(const std::string& address, std::uint64_t connection) const;
    std::uint64_t acquire(const std::string& address);
    void release(const std::string& address, std::uint64_t id) noexcept;
    bool refused(const std::string& address, std::uint64_t id);
    void failed(const std::string& address, std::uint64_t id);
    void closeMachine(const std::string& address) noexcept;
    void closeAll() noexcept;
    void closeLeftovers(const std::string& address) const noexcept;
    void setPersistentAllowed(const std::string& address, bool allowed) noexcept;
    bool isPersistentAllowedForTest(const std::string& address) const noexcept;

private:
    struct Connection
    {
        bool open = false;
        std::size_t users = 0;
        // sshd refused a command on it since the last of its commands ended.
        bool full = false;
        // True once at least two commands overlapped on this connection, so a racing MaxSessions refusal
        // after peers already released still triggers one retry instead of a false ConnectionLost.
        bool sawMultipleUsers = false;
    };

    // One attempt to open a connection to a machine, which the commands that wait for it share. Both fields change only
    // under the lock.
    struct Opening
    {
        bool done = false;
        std::exception_ptr error;
    };

    mutable std::mutex mutex;
    std::filesystem::path controlDir;
    std::condition_variable opened;
    std::map<std::string, std::map<std::uint64_t, Connection>> machines;
    std::map<std::string, std::uint64_t> machineEpoch;
    // Machines currently torn down or disabled: transient SSH calls close immediately when users drop to 0
    // rather than leaving an idle ControlMaster open after teardown.
    std::set<std::string> nonPersistentMachines;
    std::map<std::string, std::shared_ptr<Opening>> openings;
    std::uint64_t nextId = 0;

    void open(const std::string& address, std::uint64_t id) const;
    void close(const std::string& address, std::uint64_t id, std::filesystem::path ctlDir) const noexcept;
};

CommandOutput overConnection(const std::string& address,
                             const std::function<CommandOutput(const std::vector<std::string>&)>& attempt);

// A machine that runs work: this PC ("local"), or another machine reached over SSH. Decisions are all made here;
// another machine only executes the commands it is sent.
class Host
{
public:
    explicit Host(std::string address) : address(std::move(address)) {}

    const std::string& name() const { return address; }
    bool isLocal() const { return address == "local"; }

    // The arguments that run systemctl, busctl or systemd-run for the account's own user manager on a machine.
    static std::vector<std::string> userSystemd(const std::vector<std::string>& arguments);

private:
    std::string address;
};

CommandOutput runOn(const Host& host, const std::vector<std::string>& command, const std::string& input = {},
                    int timeLimit = 0, std::optional<std::chrono::milliseconds> limit = {});
std::string requireCommandSucceeded(const Host& host, CommandOutput output, const std::string& what);
std::string checkedOn(const Host& host, const std::vector<std::string>& arguments, const std::string& what,
                      const std::string& input = {});
std::string probeOutput(const std::string& address, const std::vector<std::string>& arguments, int timeLimit);
RunnerCapabilities parseRunnerCapabilitiesOutput(std::string_view text);
RunnerCapabilities probeRunnerCapabilities(const Host& host);
// Throws unless the account's login shell, through which sshd runs every command, hands sh-quoted text on unchanged.
void requireShellRunsCommandsAsWritten(const Host& host);
std::map<std::string, std::string> probeRunnerPackages(const Host& host, std::string_view backend,
                                                       const std::vector<std::string>& packages);
std::map<std::string, std::string> probeAllRunnerPackages(const Host& host, std::string_view backend);
std::string localPackageDbStamp(std::string_view backend);
std::string sanitizeUtf8ForJson(std::string_view input);
std::string tailTextFromString(std::string_view full, std::size_t maxBytes);
std::pair<std::string, bool> readLogTailText(const std::filesystem::path& path, std::size_t maxBytes);

// One window of a job log from offset up to maxBytes. Unless at EOF, the window ends after its last
// newline (when present) so consecutive windows never split a line or character and nextOffset
// starts the next.
struct LogRange
{
    std::string text;
    std::uint64_t offset = 0;
    std::uint64_t nextOffset = 0;
    std::uint64_t size = 0;
};
LogRange logRangeFromWindow(std::string raw, std::uint64_t offset, std::uint64_t size);
LogRange logRangeFromString(std::string_view full, std::uint64_t offset, std::size_t maxBytes);
std::optional<LogRange> readLogRange(const std::filesystem::path& path, std::uint64_t offset, std::size_t maxBytes);
bool isWithin(const std::filesystem::path& path, const std::filesystem::path& ancestor);
// One entry of a folder a run's preparation listed on its machine: its path, its `find -printf %y` type and, for a
// link, its target.
struct HostRootEntry
{
    std::string path;
    char type = 0;
    std::string target;
};
// A job's root, built for each run from that run's own listing of `/` and of each folder above a kept path.
std::vector<std::string> jobRootMounts(const std::vector<HostRootEntry>& listing, const std::string& hostName);
// SeedDesk's root-installed program that may create user namespaces where AppArmor restricts them (Ubuntu):
// `USER_NAMESPACE_EXEC` of `src/locations.conf`.
inline constexpr std::string_view userNamespaceEntry = "/usr/lib/seeddesk/userns/seeddesk-userns-exec";
// What every bubblewrap SDScheduler starts is prefixed with. It becomes `userNamespaceEntry` followed by the command
// where that is a file this account may execute, and the command itself otherwise, as `namespace_command` in
// `crates/seeddesk-core/src/sandbox.rs` does. The machine that runs the command decides, so it holds on servers too.
// It only execs: process, descriptors, arguments and exit status stay the command's.
std::vector<std::string> userNamespacePrefix();
// The compiler-store pass's root: `/usr`, `/etc` and the `/bin`, `/sbin` and `/lib*` links, read-only. It lists
// nothing of the host.
std::vector<std::string> systemFoldersRoot();
// The planning probe's root: empty except for what a job sees of the host (`keptHostPaths`), read-only, without
// listing the host. `/` belongs to the sandbox, so code that needs a root-owned `/` uses `jobRootMounts`.
std::vector<std::string> keptHostFoldersRoot();
// The devices passed into every job's sandbox where its machine has them. Each job, and the capability probes
// that judge what a job will find, are told them in SEEDDESK_JOB_SANDBOX_DEVICES, separated by colons.
const std::vector<std::string>& jobSandboxDevices();
std::string jobSandboxDevicesText();
void clearRunnerHostFactsCache(const std::string& address);
std::string ensureAutoVmOverlaysDir(const Host& host, const std::string& uid);
std::string workspacePrepareScript();
// Extracts the workspace root directory from a `ROOT\t<path>` line printed by `workspacePrepareScript()`.
std::optional<std::string> workspacePrepareRootFromOutput(std::string_view output);

// One per-disk part of a named persistent cache (`cacheName`), kept beside that disk's `workspaces` folder
// (under `<parent>/cache-parts/<name>`, or `<disk>/cache-parts/<name>` when a custom disk path does not end in
// `workspaces`) and bind-mounted into the sandbox under a stable path derived from the normalized base path.
struct PersistentCachePart
{
    std::string id;
    std::string diskPath;
    std::string parentDir;
    std::string hostDir;
    std::string sandboxDir;
    bool chosen = false;
};

std::string persistentCacheDiskBase(std::string_view diskPath);
std::string persistentCachePartId(std::string_view diskPath);
std::vector<PersistentCachePart> persistentCachePartsFor(const std::vector<std::string>& disks,
                                                         const std::string& chosenDisk,
                                                         const std::string& cacheName);
std::vector<PersistentCachePart> parsePreparedCacheParts(std::string_view batchOutput,
                                                         const std::vector<PersistentCachePart>& requestedParts);
std::vector<std::string> persistentCacheMounts(const std::string& persistentCacheHostDir,
                                               const std::string& persistentCacheName,
                                               const std::vector<PersistentCachePart>& requestedParts,
                                               const std::vector<PersistentCachePart>& preparedParts,
                                               const std::string& hostName);
std::string capabilityProbeScript();
std::string remoteServerUpdateProbeScript();

struct ServerUpdateRecord
{
    std::string alias;
    std::string backend;
    std::size_t updates = 0;
    std::size_t packageNames = 0;
    std::vector<std::string> packages;
    std::string identity;
};

std::optional<ServerUpdateRecord> parseServerUpdateProbeOutput(const std::string& alias, std::string_view output);
std::optional<ServerUpdateRecord> probeRemoteServerUpdates(const Host& host);
std::map<std::string, ServerUpdateRecord> loadServerUpdatesNotice(const std::filesystem::path& noticePath);
void writeServerUpdatesNoticeAtomically(const std::filesystem::path& noticePath,
                                        const std::vector<ServerUpdateRecord>& records);
std::set<std::string> consumeServerUpdateRescanTriggers(const std::filesystem::path& noticeDir);
DirtyOverlay captureDirtyOverlay(const std::string& checkoutPath);
DirtyOverlay captureDirectorySnapshot(const std::string& directoryPath);
// The overlay commands' sandbox: `command` run in bubblewrap in a root of the system folders alone, read-only,
// with only `snapshotDir` writable, so removing or unpacking a path that leads out of the checkout fails.
std::vector<std::string> overlaySandboxCommand(const std::string& snapshotDir,
                                               const std::vector<std::string>& command);
// Applies a checkout's uncommitted changes to its snapshot, inside `overlaySandboxCommand` unless `sandboxed` is
// false (tests on machines without nested sandboxes).
void applyDirtyOverlay(const Host& host, const std::string& snapshotDir, const DirtyOverlay& overlay,
                       bool sandboxed = true);
// Every folder a job's sandbox binds over inside the checkout, each after the folders above it.
std::vector<std::string> checkoutMountFolders(const std::vector<std::string>& appTargets);
// Refuses the snapshot unless each of `checkoutMountFolders(appTargets)` is a real folder, not a link.
void requireRealMountFolders(const Host& host, const std::string& snapshotDir,
                             const std::vector<std::string>& appTargets);

// Exports and fetches write only through O_PATH descriptors inside exportSandboxCommand, never by
// host path. Because the asking chat's agent can mutate checkout subdirectories at any moment, a
// held descriptor pins the verified folder and confines all writes.
class HeldFolder
{
public:
    HeldFolder() = default;
    HeldFolder(int fd, std::filesystem::path path) noexcept : descriptor(fd), where(std::move(path)) {}
    ~HeldFolder();
    HeldFolder(HeldFolder&& other) noexcept;
    HeldFolder& operator=(HeldFolder&& other) noexcept;
    HeldFolder(const HeldFolder&) = delete;
    HeldFolder& operator=(const HeldFolder&) = delete;

    int fd() const noexcept { return descriptor; }
    const std::filesystem::path& path() const noexcept { return where; }

private:
    int descriptor = -1;
    std::filesystem::path where;
};
// Walks exportDir / below from / component-by-component without symlinks (exportDir must be
// absolute, normalized, link-free), creating missing dirs with umask and failing on links/non-dirs
// with "a symbolic link or file stands in the export destination". For a restricted caller,
// exportDir must match the judged folder and all children must stay on the same mount.
HeldFolder openExportFolder(const std::filesystem::path& exportDir, const std::filesystem::path& below,
                            const CallerFolder* caller);
struct HeldPlace
{
    std::string path;
    dev_t device = 0;
    ino_t inode = 0;
};
// Wraps `command` in the tool sandbox's folder check (`held_places_check.sh`) for every entry in `places`: if any
// mounted path no longer matches its recorded identity, `command` never starts and the check exits with
// `heldFolderChangedStatus`.
std::vector<std::string> heldPlacesCheckCommand(const std::vector<HeldPlace>& places,
                                                const std::vector<std::string>& command);
// Export bubblewrap sandbox: read-only whole system dirs (never listing host /, which package
// managers mutate), private /tmp, /var/tmp, /run, and heldFd (fd 3) as the sole writable mount at
// folderPath. held_places_check.sh verifies folderPath matches heldFd before running (exiting
// heldFolderChangedStatus on mismatch) because bwrap mounts descriptors via kernel-named paths that
// can race.
std::vector<std::string> exportSandboxCommand(int heldFd, const std::filesystem::path& folderPath,
                                              const std::vector<std::string>& command);
inline constexpr int heldFolderChangedStatus = 77;
// Process-internal test seam for the bubblewrap executable of export sandboxes. Production always uses
// /usr/bin/bwrap and never runs an export unsandboxed.
class ScopedExportSandboxBinaryForTest
{
public:
    explicit ScopedExportSandboxBinaryForTest(std::string bwrapPath);
    ~ScopedExportSandboxBinaryForTest();
    ScopedExportSandboxBinaryForTest(const ScopedExportSandboxBinaryForTest&) = delete;
    ScopedExportSandboxBinaryForTest& operator=(const ScopedExportSandboxBinaryForTest&) = delete;

private:
    std::string previous;
};
// Where a test may act while an export or a fetch runs: the held folder's path and the staging folder's name in it.
enum class ExportStepForTest
{
    StagingMade,     // an export's staging folder exists, nothing is unpacked yet
    BeforePlacing,   // an export is unpacked and checked, nothing is placed yet
    FetchStagingMade // a fetch's staging folder exists, nothing is unpacked yet
};
using ExportHookForTest = std::function<void(ExportStepForTest, const std::filesystem::path& folder,
                                             const std::string& stagingName)>;
class ScopedExportHookForTest
{
public:
    explicit ScopedExportHookForTest(ExportHookForTest hook);
    ~ScopedExportHookForTest();
    ScopedExportHookForTest(const ScopedExportHookForTest&) = delete;
    ScopedExportHookForTest& operator=(const ScopedExportHookForTest&) = delete;
};

enum class CallerFolderNeed
{
    Folder,
    NearestFolder
};
// Judges path as seen by pid (pidfd-fenced; unrestricted if same mount namespace and root, else
// must exist without symlinks, be writable, and match SDScheduler's folder); every new writable
// request field must pass here and openExportFolder. Below that folder SDScheduler sees its own
// mounts (replacing entries drops caller mounts, so writes replace only at/below target and
// .artifacts per validExportPath), and Landlock/seccomp inside SDScheduler's namespace are
// invisible here.
CallerFolder callerFolderFor(pid_t pid, int pidfd, const std::filesystem::path& path, CallerFolderNeed need);
// Opens `path` below `callerRoot` as the caller sees it; tests drive it with a folder standing in for that root.
int openCallerFolder(int callerRoot, const std::filesystem::path& path, CallerFolderNeed need,
                     std::filesystem::path& found);

// Copies each of `exportPaths` (each accepted by `validExportPath`) from a workspace into `destDir`, replacing what
// stood at its place there.
std::vector<std::string> exportWorkspacePaths(const Host& host, const std::filesystem::path& workspaceDataDir,
                                              const std::vector<std::string>& exportPaths,
                                              const std::filesystem::path& destDir,
                                              const CallerFolder* caller = nullptr);

// Unlike build output exports, export_evidence_only runs on pass, fail, or cancel and merges into
// the destination without deleting prior evidence. Smallest files are copied first up to
// evidenceExportMaxBytes, and omitted files are named in the request log.
inline constexpr std::uint64_t evidenceExportMaxBytes = 1024ull * 1024 * 1024;
// One regular file below an export path, by its path relative to the export destination (`.artifacts/footage/x.png`).
struct EvidenceFile
{
    std::string path;
    std::uint64_t size = 0;
};
struct EvidenceSelection
{
    // Smallest first, within the bound.
    std::vector<EvidenceFile> selected;
    // Beyond the bound, largest first.
    std::vector<EvidenceFile> omitted;
    std::uint64_t selectedBytes = 0;
    std::uint64_t omittedBytes = 0;
};
// Drops files at or below an excluded path, then takes the smallest files until `budget`.
EvidenceSelection selectEvidenceFiles(std::vector<EvidenceFile> files, const std::vector<std::string>& excludes,
                                      std::uint64_t budget);
// The regular files below `exportPath` in a workspace, reached without following a symbolic link. A path the
// commands never wrote lists nothing.
std::vector<EvidenceFile> listEvidenceFiles(const Host& host, const std::filesystem::path& workspaceDataDir,
                                            const std::string& exportPath);
// Copies those files, all listed under the export path `exportPath`, from the workspace into `destDir`, replacing a
// file of the same name and keeping every other.
void copyEvidenceFiles(const Host& host, const std::filesystem::path& workspaceDataDir,
                       const std::vector<EvidenceFile>& files, const std::filesystem::path& destDir,
                       const std::string& exportPath, const CallerFolder* caller = nullptr);
// The bytes an unprivileged writer may still use on the file system holding `path`, measured at its nearest
// existing ancestor (a destination folder an export is about to create does not exist yet); nothing when even that
// cannot be read.
std::optional<std::uint64_t> availableBytesAt(const std::filesystem::path& path);
using FreeBytesAt = std::function<std::optional<std::uint64_t>(const std::filesystem::path&)>;
// Fetches smallest regular files from sourceDir on host up to budget into destDir (must be absent
// for sandboxed callers, else absent or empty), failing cleanly if sourceDir is a symlink, any
// staged file is unlisted/oversized, or the transfer exceeds listed sizes. Unpacks via destDir's
// held parent inside the export sandbox (caller is nullptr when unrestricted).
EvidenceSelection fetchEvidenceDirectoryFromHost(const Host& host, const std::string& sourceDir,
                                                 const std::filesystem::path& destDir, std::uint64_t budget,
                                                 const CallerFolder* caller = nullptr);
// Refuses a staged file below `staging` that `listed` does not name, or that is larger than listed. Links and special
// files are left to `validateExtractedTreeNoEscape`. Whatever stages fetched files keeps staged paths and sizes equal
// to the listed ones.
void requireStagedFilesAsListed(const Host& host, const std::filesystem::path& staging,
                                const std::vector<EvidenceFile>& listed);

struct KeptArtifacts
{
    std::string path;
    std::vector<std::string> files;
};
// Copies failed-run artifacts from non-symlink source on host into keptBase under vm-<stamp>-<run
// id> (or evidence-<stamp>-<run id> for sealed tests) and logs it. The path uses only SDScheduler's
// own values—never job/runner output, tested tree text, or job id.
KeptArtifacts keepFailedRunArtifacts(const Host& host, const std::string& source, const std::filesystem::path& keptBase,
                                     const std::string& stamp, const std::string& runId, const std::string& log,
                                     bool vmJob);

std::string workspaceOwnerTag(const std::filesystem::path& socketPath);
std::string remoteSlicePrefix(const std::string& localSlicePrefix, const std::string& ownerTag);
std::string remoteGitRef(const std::string& ownerTag, std::uint64_t requestId, const std::string& name);
std::string remoteBareRepoPath(const std::string& repositoriesDir, const std::string& checkoutName);
std::string escapeSystemdExecArg(std::string_view arg);
bool shouldExposeComponentStore(const TestCase& testCase, const Decision& decision) noexcept;
bool shouldExposeComponentStoreReadOnly(const TestCase& testCase, const Decision& decision) noexcept;
// How much of an unpacked tree is accepted. A tree this machine produced may hold symbolic links that stay
// inside it. A tree a remote runner sent may hold only directories and regular files with a single link.
enum class ExtractedTreeCheck
{
    LinksWithinTree,
    FilesAndDirectoriesOnly,
};
void validateExtractedTreeNoEscape(const std::filesystem::path& root,
                                   ExtractedTreeCheck check = ExtractedTreeCheck::LinksWithinTree);
ExtractedTreeCheck extractedTreeCheckFor(const Host& host) noexcept;

// Per-machine shared compiler cache (<Git common dir>/seeddesk/compiler-cache) discovered by
// workspace preparation; only SDScheduler (CompilerStoreCollection) collects it. revision is the
// checked-out commit whose scripts/cache_maintenance.py runs the pass.
struct CompilerStoreSite
{
    std::string host;
    std::string store;
    std::string revision;
    // Sorted list of every workspace parent folder on this machine (configured disks plus any disk
    // with an existing workspace), exposed read-only for data/target reference scanning
    // (hostTargetEnvironment). Omitting a disk makes live workspaces look gone so GC deletes
    // libraries running jobs still link.
    std::vector<std::string> workspaceFolders;
};

// The variable naming, in every job, the folder its checkout's `target/` is bound from, as the job's machine names
// it. A link a job makes into a shared compiler store is recorded by that name (`scripts/build_cache.py`), since the
// store's collector runs outside the job and cannot read `/mnt/sds/worktree`.
inline constexpr std::string_view hostTargetEnvironment = "SEEDDESK_HOST_TARGET_DIRECTORY";

// Binds workspace data/target at checkout target/ and sets hostTargetEnvironment to hostTarget
// (HOST_TARGET, symlinks resolved). Symlinks must be resolved because bubblewrap refuses the entire
// sandbox if a bind destination traverses a symlink.
std::vector<std::string> checkoutTargetMounts(const std::string& data, const std::string& hostTarget);

// The variable naming, in every job, the folder its run's app targets are bound from (`<run>/app-targets`, each
// app's at its `apps/<app>/target`), every symlink resolved, as the job's machine names it: what an app's own target
// links into a compiler store is recorded below it, as the checkout's target's is below `hostTargetEnvironment`.
inline constexpr std::string_view hostAppTargetsEnvironment = "SEEDDESK_HOST_APP_TARGETS_DIRECTORY";

// A run's fresh target for each of `apps`, `<job>/app-targets/<app>` bound at the app's `target/`, and
// `hostAppTargetsEnvironment` naming `<hostJob>/app-targets`, `hostJob` being `job` with every symlink resolved.
std::vector<std::string> runAppTargetMounts(const std::string& job, const std::string& hostJob,
                                            const std::vector<std::string>& apps);

struct Workspace;
// A run's folder in its workspace (`data/runs/<run>`), as `executeRun` makes it (`path`), and the same folder as its
// machine names it with every symlink resolved (`host`), below the workspace's resolved `data`
// (`Workspace::hostTarget`'s parent): what `runAppTargetMounts` names its app targets by.
struct RunFolder
{
    std::string path;
    std::string host;
};
RunFolder runFolderOf(const Workspace& workspace, const std::string& runId);
// Every bind of a run's sandbox below the checkout (`/mnt/sds/worktree`), in the order bubblewrap needs: target,
// .artifacts, .artifacts/failure-evidence, tests/vm/cache, tests/vm/artifacts, then each app's target.
// `checkoutMountFolders` names the same places and the folders above them; a test keeps the two in step.
std::vector<std::string> checkoutBinds(const Workspace& workspace, const RunFolder& run);

struct CompilerStoreInspection
{
    // The machine's clock, which the store's schedule was written by.
    double now = 0;
    bool present = false;
    // Its repository's own maintenance tick collects it (`seeddesk/maintenance/objects.json` beside it), with the
    // checkouts' links in view: SeedDesk's canonical repository on the machine that runs Merge Manager.
    bool collectedByCheckout = false;
    // Another pass holds `collection.lock`.
    bool busy = false;
    // `collection.json`, when there is one.
    std::optional<std::string> schedule;
    // The site's workspace folders as the machine resolves them, every symlink followed, and every workspace's
    // `data/target` and every running run's `data/runs/<run>/app-targets` in them, by those names.
    std::vector<std::string> folders;
    std::vector<std::string> targets;
    // The machine's clock, read before the site's workspace folders were last read (`collectCompilerStore`): a
    // workspace in a folder not among them was made since, so the pass keeps every reference recorded since then.
    double listedAt = 0;
};

enum class CompilerStoreCollectionOutcome
{
    Started,
    NotDue,
    Busy,
    CollectedByCheckout,
    NoStore,
    // Neither the revision nor the one pinned as the store's collector (`compilerStoreCollectorRef`) is in the
    // repository with a collector that knows `--workspaces-listed-at`, without which a pass that sees only listed
    // workspace targets could delete what a workspace made during it links.
    NoCollector,
};

std::string_view toString(CompilerStoreCollectionOutcome outcome) noexcept;
std::string_view compilerStoreInspectionScript() noexcept;
std::string_view compilerStoreStartScript() noexcept;
CompilerStoreInspection parseCompilerStoreInspection(std::string_view text);
// Whether a pass is due by the store's schedule (`collection.json`, written by `collect_server_store` in
// scripts/cache_maintenance.py): at its `due` time. A missing or unreadable schedule means now.
bool compilerStoreCollectionDue(const std::optional<std::string>& schedule, double now);
CompilerStoreCollectionOutcome decideCompilerStoreCollection(const CompilerStoreInspection& inspection);
// The pass's command line: the collector exported to `collector`, in a sandbox of its own in which only the store
// can be written and, of the workspaces, only the `data/target` folders `view` listed in its resolved workspace
// folders can be read, unless `sandboxed` is false (tests on machines without nested sandboxes).
std::vector<std::string> compilerStorePassCommand(const CompilerStoreSite& site, const std::string& collector,
                                                  const CompilerStoreInspection& view, bool sandboxed = true);

// A site's workspace folders as they are now, asked for once the machine's clock was read.
using CompilerStoreFolders = std::function<std::vector<std::string>()>;

struct CompilerStoreCollectionResult
{
    CompilerStoreCollectionOutcome outcome = CompilerStoreCollectionOutcome::NotDue;
    std::optional<long> pid;
    // The pinned revision whose collector ran, when the site's own revision has none that can.
    std::optional<std::string> fallbackRevision;
};

// The ref, in the store's repository, pinning the revision whose collector last started a pass over the store: a
// preparation on an older base runs that collector instead of none, and the ref keeps its commit from being
// garbage-collected once no request's ref holds it, also across a restart of the service.
inline constexpr std::string_view compilerStoreCollectorRef = "refs/seeddesk/compiler-cache-collector";

// Starts a detached objects pass when due and not busy, at lowest CPU and idle I/O priority outside
// every job slice (throws if unreachable or unstartable). Strictly reads the machine's clock before
// current workspace folders and workspace listings so new workspaces created afterward cannot have
// live references missed.
CompilerStoreCollectionResult collectCompilerStore(const CompilerStoreSite& site, bool sandboxed = true,
                                                   const CompilerStoreFolders& current = {});

// Tracks every compiler store across machines and runs a 1-minute tick (collectCompilerStore) so
// time-budgeted passes resume after 1 minute, finished passes wait an hour, and failures retry next
// minute. Holds no job slot or pool place.
class CompilerStoreCollection
{
public:
    using Starter = std::function<CompilerStoreCollectionResult(const CompilerStoreSite&, const CompilerStoreFolders&)>;

    explicit CompilerStoreCollection(Starter starter = [](const CompilerStoreSite& site,
                                                          const CompilerStoreFolders& current) {
        return collectCompilerStore(site, true, current);
    });
    ~CompilerStoreCollection();
    CompilerStoreCollection(const CompilerStoreCollection&) = delete;
    CompilerStoreCollection& operator=(const CompilerStoreCollection&) = delete;

    // The store a workspace preparation used, with the newest revision it checked out for it; the workspace
    // folders of every preparation that used it are kept together.
    void remember(CompilerStoreSite site);
    // The machine left the service: its stores wait for its next workspace.
    void forget(const std::string& host);
    std::vector<CompilerStoreSite> sites() const;
    std::map<std::string, std::string> tick();
    void startThread();

private:
    Starter starter;
    mutable std::mutex mutex;
    std::condition_variable changed;
    std::map<std::pair<std::string, std::string>, CompilerStoreSite> known;
    bool stopping = false;
    bool remembered = false;
    std::map<std::string, std::string> lastSaid;
    std::thread worker;

    void loop();
};

// A request's workspace on the machine that runs its jobs: its private clones, the folders SeedDesk's jobs write,
// and the mounts a run's sandbox needs there. Paths are those of that machine, which only runs the commands this
// program sends it. Its data is removed when it ends; its logs stay.
struct Workspace
{
    Host host;
    std::filesystem::path root;
    // Nothing here binds below the checkout (`/mnt/sds/worktree`): such a bind belongs in `checkoutBinds`, where the
    // folder check's test sees it.
    std::vector<std::string> sourceMounts;
    // The checkout's apps whose own target folder each run gets fresh.
    std::vector<std::string> appTargets;
    std::string rustupHome;
    // The account's shared cache folders on that machine (`shared-build-cache`, `dependency-records` below its
    // `.cache/seeddesk`) and its uid: each run makes them where missing and binds each only while it is a directory
    // of that account that nobody else can reach. Checked per run, never cached.
    std::vector<std::string> sharedCacheFolders;
    // Account's crates.io standing table (crate-standing/table under .cache/seeddesk,
    // seeddesk_core::sandbox::CRATE_STANDING_RELATIVE), bound read-only if present and skipped if
    // absent. Only processes outside every sandbox rebuild it; its rebuild lock and dump stay
    // beside it out of job reach.
    std::string crateStandingTable;
    std::string accountUid;
    // Shared host /dev/shm directory bound into VM sandboxes so concurrent guests coordinate RAM overlay capacity.
    std::string vmOverlays;
    // The host folder bound at the checkout's `tests/vm/cache` (`checkoutBinds`).
    std::string vmCacheDir;
    // Shared host component-outputs store (`SEEDDESK_COMPONENT_STORE`), bound into `build` jobs only.
    std::string componentStore;
    // Where the vm-artifacts folder of a failed VM job is kept; a passed run's is removed with it.
    std::filesystem::path failedVmArtifacts;
    std::optional<CompilerStoreSite> compilerStoreSite;
    // `data/target` with every symlink on its way resolved, as its machine names it (`checkoutTargetMounts`).
    std::string hostTarget;
    bool simulated = false;
    // Set when tearing down an unreachable runner so ~Workspace() skips blocking SSH `rm -rf`; startup sweep
    // reclaims orphaned `data/` when the runner reconnects.
    bool skipRemoteCleanup = false;

    Workspace(Host where, const std::string& parent, const std::vector<ExecutionCheckout>& checkouts,
              const std::vector<std::string>& sources, const std::string& vmCache, std::string keptVmArtifacts,
              std::string localVmOverlays = {},
              const DirtyOverlays& dirtyOverlays = {},
              bool adHocWorkspace = false,
              std::string persistentCacheHostDir = {},
              std::string persistentCacheName = {},
              std::string ownerTag = {},
              std::vector<std::string> persistentCacheDisks = {});
    static std::shared_ptr<Workspace> makeSimulatedForTest(std::string runner, std::filesystem::path fakeRoot);
    ~Workspace();

    Workspace(const Workspace&) = delete;
    Workspace& operator=(const Workspace&) = delete;

    std::filesystem::path data() const { return root / "data"; }
    std::filesystem::path logs() const { return root / "logs"; }
    std::filesystem::path leases() const { return data() / "leases"; }

private:
    struct SimulatedTag {};
    Workspace(SimulatedTag, std::string runner, std::filesystem::path fakeRoot);
    void removeData() noexcept;
    void prepare(const std::string& parent, const std::vector<ExecutionCheckout>& checkouts,
                 const std::vector<std::string>& sources, const std::string& vmCache,
                 const std::string& localVmOverlays, const DirtyOverlays& dirtyOverlays,
                 bool adHocWorkspace, const std::string& persistentCacheHostDir,
                 const std::string& persistentCacheName, const std::string& ownerTag,
                 const std::vector<std::string>& persistentCacheDisks);
};

// The one CPU limit that every run on one machine shares, whichever request it belongs to: a transient systemd slice
// with a CPU quota. It is stopped when this object ends.
class CpuSlice
{
public:
    CpuSlice(Host host, double cores, std::string slicePrefix = "sdsjobs", bool idlePriority = true);
    static std::unique_ptr<CpuSlice> makeManualForTest(double cores);
    ~CpuSlice();

    CpuSlice(const CpuSlice&) = delete;
    CpuSlice& operator=(const CpuSlice&) = delete;

    const std::string& name() const { return sliceName; }
    const std::string& cgroup() const { return cgroupPath; }
    // Kernel readback when the runner attached, not a claim about device support or throughput.
    const std::string& ioWeightStatus() const { return ioWeightReadback; }
    double cores() const { return cpuCores.load(std::memory_order_relaxed); }
    std::string workerCpus() const;
    bool updateQuota(double newCores);
    // Coalescing async quota update (runs off the event loop; stops & joins cleanly in ~CpuSlice).
    void requestQuotaUpdate(double newCores);
    void setSkipRemoteStop(bool value) noexcept { skipRemoteStop.store(value, std::memory_order_relaxed); }

private:
    Host host;
    std::string sliceName;
    std::string cgroupPath;
    std::string ioWeightReadback = "not_requested";
    std::atomic<double> cpuCores;
    bool idlePriority;
    std::atomic<bool> skipRemoteStop{false};
    std::mutex quotaOpMutex;
    Clock::time_point lastQuotaFailure{};
    std::mutex quotaWorkerMutex;
    std::condition_variable quotaWorkerCv;
    std::optional<double> pendingQuotaCores;
    bool quotaWorkerStopping = false;
    std::thread quotaWorker;

    explicit CpuSlice(double manualCores) : host("local"), cpuCores(manualCores), idlePriority(false) {}
    void start(double cores);
    void applyIdlePriority() noexcept;
    void stopQuotaWorker() noexcept;
    void stop() noexcept;
};

struct FinalUsageReport
{
    bool started = false;
    std::optional<int> commandStatus;
    std::optional<std::int64_t> cpuUsec;
    std::optional<std::int64_t> ramPeak;
    std::optional<std::int64_t> ramCurrent;
    std::optional<std::int64_t> disk;
    std::int64_t oomLocal = 0;
    std::int64_t oomKill = 0;
    std::optional<std::int64_t> memoryMax;
    IoUsage io{};

    bool oomCeilingReached() const noexcept { return oomLocal > 0 && oomKill > 0; }
};

FinalUsageReport parseFinalUsageReport(std::string_view reportText);

// Extract OOM-killed process descriptions (`comm (pid N)`) from kernel `oom-kill:` / `Killed process`
// lines whose cgroup matches `unitOrCgroupLeaf` as a complete path segment.
std::vector<std::string> parseOomKilledProcesses(std::string_view kernelLog, std::string_view unitOrCgroupLeaf);

// Identify the active build or execution step from unfinished `progress/events.jsonl` spans or, as a
// fallback, the most recent step marker in the job's log tail.
std::string inferActiveBuildStep(std::string_view eventsJsonl, std::string_view logTail);

std::string formatMemoryCeilingError(std::string_view jobId, std::int64_t ceilingBytes,
                                     const std::vector<std::string>& killedProcesses, std::string_view activeStep);

struct RunResult
{
    std::string runId;
    int exitStatus = 1;
    bool started = false;
    double seconds = 0;
    std::string error;
    TestRun history{};
    // The connection to the machine broke before the run reported: it counts as not having run.
    bool lost = false;
    // Number of checks finished with outcome "passed" or "failed" in progress/events.jsonl (for tests/vm jobs).
    std::optional<std::size_t> executedChecks = std::nullopt;
    std::size_t failedChecks = 0;
    SshFailureKind failureKind = SshFailureKind::Other;
    std::string loginUrl{};
    // Preserved failed-vm-artifacts (or sealed failure-evidence) path on the runner, when a failed job left artifacts.
    std::string keptVmArtifacts{};
    // Bounded list of relative file paths captured inside `keptVmArtifacts`.
    std::vector<std::string> keptVmArtifactFiles{};
    // Bounded failed remote log content (up to 16 MiB) fetched off-loop on job.worker.
    std::optional<std::string> failedRemoteLog{};
    // Local mirror path written off-loop on job.worker when a failed remote log was fetched.
    std::filesystem::path localLog{};
    // True when `failedRemoteLog`/`localLog` holds only the trailing 16 MiB of a larger remote log.
    bool localLogTruncated = false;
    // Bounded UTF-8-safe failure log tail (up to 128 KiB) extracted off-loop on job.worker.
    std::string failureLogTail{};
    // Cgroup disk I/O counters and PSI stalls read after the unit exited.
    IoUsage io{};
    // Normalized QEMU guest drive-write records read from `<run>/work/vm-runs.jsonl`.
    std::vector<std::string> vmRunsJson{};
    std::size_t vmRunsDropped = 0;
    // Summarized per-check execution/failure/duration telemetry read from `<run>/control/progress/events.jsonl`.
    CheckTelemetry checkTelemetry{};
};

struct VmRunsSummary
{
    std::vector<std::string> runsJson{};
    std::size_t dropped = 0;
};

VmRunsSummary parseVmRunsJsonl(std::string_view text, bool truncated = false);

struct CapabilityReceiptResult
{
    std::vector<CapabilitySkipRecord> skips{};
    std::string inconsistentError{};
};

CapabilityReceiptResult verifyCapabilityReceipts(std::string_view receiptLines, std::string_view reportKeyHex,
                                                 std::string_view capabilityContextJson);

struct ExecutedChecksSummary
{
    std::size_t startedChecks = 0;
    std::size_t executedChecks = 0;
    std::size_t failedChecks = 0;
    std::size_t skippedChecks = 0;
    std::size_t invalidLines = 0;
    CheckTelemetry telemetry{};
};

bool isExecutingKind(std::string_view kind) noexcept;
ExecutedChecksSummary countExecutedChecks(std::string_view eventsJsonl);
std::vector<std::string> buildCertificateBwrapArgs(const std::map<std::string, std::string>& env);
std::map<std::string, std::string> currentCertificateEnv();

struct RunLiveTelemetry
{
    std::atomic<std::int64_t> logBytes{-1};
    std::atomic<std::int64_t> logMtime{0};
    std::atomic<std::int64_t> cpuUsec{0};
    std::atomic<std::size_t> failedChecksCount{0};

    // Incremental parser state for local progress/events.jsonl (updated on connection threads, never on event loop).
    mutable std::mutex eventsMutex;
    std::uint64_t eventsOffset = 0;
    std::string eventsPartialLine;
    std::map<std::string, std::pair<std::string, std::string>> unfinishedEvents;
    std::vector<std::string> unfinishedOrder;
    std::set<std::string> failedEventKeys;
};

struct LiveEventsSnapshot
{
    std::vector<std::string> kinds;
    std::vector<std::string> unfinished;
    std::size_t failedChecks = 0;
};

LiveEventsSnapshot updateLiveEventsTelemetry(RunLiveTelemetry& live, const std::filesystem::path& eventsPath);

// Measures a run while it lasts: the memory the resource probe of its machine counts for it, to average it over the
// run, and the disk its private folders take, every few seconds.
class RunSampler
{
public:
    RunSampler(const Host& host, std::string job, std::function<std::optional<RunUsage>()> usage,
               std::string logPath = {}, std::shared_ptr<RunLiveTelemetry> live = nullptr);
    ~RunSampler();
    void stop();

    std::optional<std::int64_t> ramPeak;
    std::optional<std::int64_t> ramAverage;
    std::optional<std::int64_t> diskPeak;

private:
    const Host& host;
    std::string job;
    std::function<std::optional<RunUsage>()> usage;
    std::string logPath;
    std::shared_ptr<RunLiveTelemetry> live;
    std::mutex mutex;
    std::condition_variable changed;
    bool stopping = false;
    std::thread worker;

    void sample();
};

std::string_view finalUsageScriptSource() noexcept;
std::string_view jobCommandScriptSource() noexcept;
std::string_view runFinalReportScriptSource() noexcept;
std::string_view jobAbstractSocketScopeSource() noexcept;
std::string_view stageDiagnosticInputsScriptSource() noexcept;
std::string_view diagnosticInputsPreflightScriptSource() noexcept;
std::string serializeDiagnosticInputsWire(const DiagnosticInputPackage& package);
void stageDiagnosticInputs(const Host& host, const std::string& jobDir, const DiagnosticInputPackage& package);
std::vector<std::string> systemdRunUnitProperties(const CpuSlice& slice, const Decision& decision,
                                                  const TestCase& testCase, const Workspace& workspace,
                                                  const std::string& finalUsage, std::chrono::seconds runTimeLimit,
                                                  std::int64_t defaultJobMemoryLimit = defaultJobMemoryLimitBytes);

RunResult executeRun(const Decision& decision, const TestCase& testCase, const Workspace& workspace,
                     const CpuSlice& slice, std::chrono::seconds runTimeLimit,
                     std::function<std::optional<RunUsage>()> usage,
                     RetentionPolicy vmArtifactRetention = {64, std::chrono::hours{24 * 14}, 0},
                     std::int64_t defaultJobMemoryLimit = defaultJobMemoryLimitBytes,
                     std::shared_ptr<std::atomic<bool>> cancelFlag = nullptr,
                     std::shared_ptr<RunLiveTelemetry> live = nullptr);

SweepSummary sweepHostWorkspaces(const Host& host, const std::vector<std::string>& disks,
                                 const std::set<std::string>& activeRoots, const RetentionPolicy& logPolicy,
                                 bool sweepOrphanedData, const std::string& ownerTag = {}) noexcept;
SweepSummary pruneHostArtifacts(const Host& host, const std::string& artifactsDir,
                                const RetentionPolicy& policy) noexcept;
SweepSummary sweepHostVmOverlays(const Host& host, const std::string& vmOverlaysDir,
                                 bool sweepSiblingDefaultDirs = true) noexcept;

extern std::atomic<bool> executionInterrupted;

struct ExecutionSignals
{
    using Handler = void (*)(int);
    Handler previousInt;
    Handler previousTerm;
    Handler previousHup;

    ExecutionSignals();
    ~ExecutionSignals();
};

bool ensureVerifiedWorkspacesDir(const VerifiedStorageBase& base);
