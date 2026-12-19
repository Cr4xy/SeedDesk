#pragma once

#include "src/common.hpp"
#include "third-party/nlohmann/json.hpp"

#include <chrono>
#include <cstddef>
#include <ctime>
#include <filesystem>
#include <mutex>
#include <optional>
#include <string>
#include <string_view>
#include <sys/types.h>
#include <unordered_map>
#include <vector>

// Single-writer proof file (64-hex key/line) for `proofs.txt` (1 line = proven) and
// `proofs_flake.txt` (up to `ProofStore::flakeRequiredRuns` lines; a failed run deletes all lines
// of its key).
// Mutations hold an exclusive file lock; removals and `trimAtLines` trims atomically
// rewrite-and-rename so lockless readers see before/after and writers re-lock the replacement.
class ProofLines
{
public:
    static constexpr std::size_t trimAtLines = 200000;
    static constexpr std::size_t keptAfterTrim = 100000;

    struct Appended
    {
        std::size_t added = 0;
        // Lines of the key the file holds after the change.
        std::size_t held = 0;
        bool trimmed = false;
    };

    explicit ProofLines(std::filesystem::path path, std::size_t trimAt = trimAtLines,
                        std::size_t keptAfter = keptAfterTrim);
    ProofLines(const ProofLines&) = delete;
    ProofLines& operator=(const ProofLines&) = delete;

    const std::filesystem::path& path() const noexcept { return file; }

    // Appends `times` lines of `key`. With `atMost`, the file never holds more than that many lines of it, and the
    // lines it holds already are counted first; without, nothing is read.
    Appended append(std::string_view key, std::size_t times = 1, std::optional<std::size_t> atMost = std::nullopt) const;
    std::size_t removeAll(std::string_view key) const;
    // How many lines of `key` the file holds. Read again only when the file changed since the last reading.
    std::size_t count(std::string_view key) const;
    std::vector<std::string> keys() const;

private:
    std::filesystem::path file;
    std::size_t trimAt;
    std::size_t keptAfter;

    struct Reading
    {
        bool present = false;
        dev_t device = 0;
        ino_t inode = 0;
        off_t size = 0;
        std::int64_t modifiedNs = 0;
        std::unordered_map<std::string, std::size_t> counts;
    };
    mutable std::mutex cacheMutex;
    mutable Reading cache;

    int lockFile() const;
    static std::vector<std::string> readLines(int fd);
    void rewrite(const std::vector<std::string>& lines) const;
};

std::filesystem::path flakeProofPath(const std::filesystem::path& proofPath);

// SDScheduler's proof keys and the records it keeps below the shared proof directory
// (`<common>/seeddesk/proofs/`): `repository-builds/<64-hex>.json`, each asset repository commit's first SeedDesk
// commit it was built against.
class ProofStore
{
public:
    static constexpr int schemaVersion = 1;
    static constexpr std::size_t maxProofBytes = 64 * 1024;
    static constexpr std::size_t maxRepositoryName = 128;
    // Must match scripts/gate_plan.py and Mutator; never overridden by caller requests.
    static constexpr int flakeRequiredRuns = 5;

    explicit ProofStore(std::filesystem::path directory = {});

    const std::filesystem::path& directory() const noexcept { return dir; }
    bool configured() const noexcept { return !dir.empty(); }

    static bool isHexKey(std::string_view key) noexcept;
    static bool isCommitOid(std::string_view commit) noexcept;
    static std::string acceptanceKey(std::string_view seeddesk, std::string_view repository, std::string_view commit,
                                     std::string_view app);
    static std::string repositoryBuildKey(std::string_view repository, std::string_view commit);
    static std::optional<std::string> acceptanceRefusal(std::string_view seeddesk, std::string_view repository,
                                                        std::string_view commit);

    bool recordFirstBuild(std::string_view seeddesk, std::string_view repository, std::string_view commit,
                          std::optional<std::time_t> timestamp = std::nullopt) const;
    std::optional<nlohmann::json> readFirstBuild(std::string_view repository, std::string_view commit) const;

private:
    std::filesystem::path dir;

    std::filesystem::path firstBuildPath(std::string_view repository, std::string_view commit) const;

    static void writeAtomically(const std::filesystem::path& finalPath, std::string_view key,
                                std::string_view bytes);
    static std::optional<nlohmann::json> readBoundedJson(const std::filesystem::path& path);
};
