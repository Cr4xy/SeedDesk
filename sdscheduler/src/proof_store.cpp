#include "src/proof_store.hpp"
#include "src/host.hpp"

#include <algorithm>
#include <cerrno>
#include <cstring>
#include <fcntl.h>
#include <stdexcept>
#include <sys/file.h>
#include <sys/stat.h>
#include <system_error>
#include <unistd.h>

namespace {

// A key line: 64 lowercase hex digits and its newline.
constexpr std::size_t keyLineBytes = 65;

std::time_t currentEpochSec()
{
    return std::chrono::system_clock::to_time_t(std::chrono::system_clock::now());
}

std::string canonicalAsciiJson(const nlohmann::json& doc)
{
    return doc.dump(-1, ' ', true);
}

std::string prettyJsonLine(const nlohmann::json& doc)
{
    return doc.dump(1, ' ', false) + "\n";
}

void writeAll(int fd, std::string_view bytes, const std::filesystem::path& path)
{
    std::size_t off = 0;
    while (off < bytes.size()) {
        const ssize_t n = write(fd, bytes.data() + off, bytes.size() - off);
        if (n < 0) {
            if (errno == EINTR) {
                continue;
            }
            throw std::system_error(errno, std::generic_category(), "Cannot write " + path.string());
        }
        off += static_cast<std::size_t>(n);
    }
}

std::string readAll(int fd, const std::filesystem::path& path)
{
    std::string data;
    char chunk[65536];
    off_t offset = 0;
    while (true) {
        const ssize_t n = pread(fd, chunk, sizeof(chunk), offset);
        if (n < 0) {
            if (errno == EINTR) {
                continue;
            }
            throw std::system_error(errno, std::generic_category(), "Cannot read " + path.string());
        }
        if (n == 0) {
            return data;
        }
        data.append(chunk, static_cast<std::size_t>(n));
        offset += n;
    }
}

// The key lines of `data`, oldest first: every complete line that is a key. A line an interrupted append left
// unfinished, or anything else, is no key.
std::vector<std::string> keyLines(std::string_view data)
{
    std::vector<std::string> keys;
    keys.reserve(data.size() / keyLineBytes);
    std::size_t start = 0;
    while (start < data.size()) {
        const auto end = data.find('\n', start);
        if (end == std::string_view::npos) {
            break;
        }
        const auto line = data.substr(start, end - start);
        if (ProofStore::isHexKey(line)) {
            keys.emplace_back(line);
        }
        start = end + 1;
    }
    return keys;
}

std::int64_t modifiedNs(const struct stat& st)
{
    return static_cast<std::int64_t>(st.st_mtim.tv_sec) * 1'000'000'000LL + st.st_mtim.tv_nsec;
}

struct ClosesFile
{
    int fd;
    ~ClosesFile()
    {
        if (fd >= 0) {
            close(fd);
        }
    }
};

}

ProofLines::ProofLines(std::filesystem::path path, std::size_t trimAt, std::size_t keptAfter)
    : file(std::move(path)), trimAt(trimAt), keptAfter(std::min(keptAfter, trimAt))
{
}

std::filesystem::path flakeProofPath(const std::filesystem::path& proofPath)
{
    return proofPath.parent_path() / "proofs_flake.txt";
}

// Locks the file currently at path, retrying if a rewrite replaced it while waiting.
int ProofLines::lockFile() const
{
    if (const auto parent = file.parent_path(); !parent.empty()) {
        std::filesystem::create_directories(parent);
    }
    while (true) {
        const int fd = open(file.c_str(), O_RDWR | O_APPEND | O_CREAT | O_CLOEXEC, 0644);
        if (fd < 0) {
            throw std::system_error(errno, std::generic_category(), "Cannot open " + file.string());
        }
        int locked;
        do {
            locked = flock(fd, LOCK_EX);
        } while (locked < 0 && errno == EINTR);
        if (locked < 0) {
            const int error = errno;
            close(fd);
            throw std::system_error(error, std::generic_category(), "Cannot lock " + file.string());
        }
        struct stat held{};
        struct stat standing{};
        if (fstat(fd, &held) == 0 && stat(file.c_str(), &standing) == 0 && held.st_dev == standing.st_dev &&
            held.st_ino == standing.st_ino) {
            return fd;
        }
        close(fd);
    }
}

std::vector<std::string> ProofLines::readLines(int fd)
{
    return keyLines(readAll(fd, {}));
}

// Replaces the file whole with `lines`, by a new file renamed into place; the caller holds the lock.
void ProofLines::rewrite(const std::vector<std::string>& lines) const
{
    std::string bytes;
    bytes.reserve(lines.size() * keyLineBytes);
    for (const auto& line : lines) {
        bytes += line;
        bytes += '\n';
    }
    std::string pattern = (file.parent_path() / ("." + file.filename().string() + ".XXXXXX")).string();
    const int fd = mkostemp(pattern.data(), O_CLOEXEC);
    if (fd < 0) {
        throw std::system_error(errno, std::generic_category(), "Cannot create a file beside " + file.string());
    }
    const std::filesystem::path temporary(pattern);
    try {
        const ClosesFile closes{fd};
        writeAll(fd, bytes, temporary);
        if (fchmod(fd, 0644) != 0 || fsync(fd) != 0) {
            throw std::system_error(errno, std::generic_category(), "Cannot write " + temporary.string());
        }
    } catch (...) {
        unlink(temporary.c_str());
        throw;
    }
    if (rename(temporary.c_str(), file.c_str()) != 0) {
        const int error = errno;
        unlink(temporary.c_str());
        throw std::system_error(error, std::generic_category(), "Cannot replace " + file.string());
    }
}

ProofLines::Appended ProofLines::append(std::string_view key, std::size_t times,
                                        std::optional<std::size_t> atMost) const
{
    if (!ProofStore::isHexKey(key)) {
        throw std::invalid_argument("Invalid proof key: " + std::string(key));
    }
    const ClosesFile locked{lockFile()};
    Appended result;
    std::optional<std::vector<std::string>> lines;
    if (atMost) {
        lines = readLines(locked.fd);
        result.held = static_cast<std::size_t>(std::count(lines->begin(), lines->end(), key));
        result.added = result.held >= *atMost ? 0 : std::min(times, *atMost - result.held);
    } else {
        result.added = times;
    }
    result.held += result.added;
    if (result.added == 0) {
        return result;
    }
    struct stat st{};
    if (fstat(locked.fd, &st) != 0) {
        throw std::system_error(errno, std::generic_category(), "Cannot read the size of " + file.string());
    }
    std::string bytes;
    char last = '\n';
    if (st.st_size > 0 && pread(locked.fd, &last, 1, st.st_size - 1) != 1) {
        throw std::runtime_error("Cannot read the end of " + file.string());
    }
    if (last != '\n') {
        // Ends the line an interrupted append left, which no reader takes for a key.
        bytes += '\n';
    }
    for (std::size_t i = 0; i < result.added; ++i) {
        bytes.append(key);
        bytes += '\n';
    }
    writeAll(locked.fd, bytes, file);
    if (lines) {
        lines->insert(lines->end(), result.added, std::string(key));
    } else if (static_cast<std::size_t>(st.st_size) + bytes.size() >= trimAt * keyLineBytes) {
        // Every line is a key line, so only a file this large may hold enough lines to trim.
        lines = readLines(locked.fd);
    }
    if (lines && lines->size() >= trimAt) {
        const std::vector<std::string> newest(lines->end() - static_cast<std::ptrdiff_t>(keptAfter), lines->end());
        rewrite(newest);
        result.trimmed = true;
        result.held = static_cast<std::size_t>(std::count(newest.begin(), newest.end(), key));
    }
    return result;
}

std::size_t ProofLines::removeAll(std::string_view key) const
{
    if (!ProofStore::isHexKey(key)) {
        throw std::invalid_argument("Invalid proof key: " + std::string(key));
    }
    const ClosesFile locked{lockFile()};
    auto lines = readLines(locked.fd);
    const auto kept = std::remove(lines.begin(), lines.end(), key);
    const auto removed = static_cast<std::size_t>(lines.end() - kept);
    if (removed > 0) {
        lines.erase(kept, lines.end());
        rewrite(lines);
    }
    return removed;
}

std::size_t ProofLines::count(std::string_view key) const
{
    const int fd = open(file.c_str(), O_RDONLY | O_CLOEXEC);
    const int openError = errno;
    const std::lock_guard lock(cacheMutex);
    if (fd < 0) {
        if (openError != ENOENT && openError != ENOTDIR) {
            throw std::system_error(openError, std::generic_category(), "Cannot open " + file.string());
        }
        cache = {};
        return 0;
    }
    const ClosesFile closes{fd};
    struct stat st{};
    if (fstat(fd, &st) != 0) {
        throw std::system_error(errno, std::generic_category(), "Cannot read " + file.string());
    }
    if (!cache.present || cache.device != st.st_dev || cache.inode != st.st_ino || cache.size != st.st_size ||
        cache.modifiedNs != modifiedNs(st)) {
        Reading reading{true, st.st_dev, st.st_ino, st.st_size, modifiedNs(st), {}};
        for (auto& line : keyLines(readAll(fd, file))) {
            ++reading.counts[std::move(line)];
        }
        cache = std::move(reading);
    }
    const auto found = cache.counts.find(std::string(key));
    return found == cache.counts.end() ? 0 : found->second;
}

std::vector<std::string> ProofLines::keys() const
{
    const int fd = open(file.c_str(), O_RDONLY | O_CLOEXEC);
    if (fd < 0) {
        if (errno == ENOENT || errno == ENOTDIR) {
            return {};
        }
        throw std::system_error(errno, std::generic_category(), "Cannot open " + file.string());
    }
    const ClosesFile closes{fd};
    return keyLines(readAll(fd, file));
}

ProofStore::ProofStore(std::filesystem::path directory) : dir(std::move(directory)) {}

bool ProofStore::isHexKey(std::string_view key) noexcept
{
    return key.size() == 64 &&
        std::all_of(key.begin(), key.end(), [](unsigned char ch) {
            return (ch >= '0' && ch <= '9') || (ch >= 'a' && ch <= 'f');
        });
}

bool ProofStore::isCommitOid(std::string_view commit) noexcept
{
    return (commit.size() == 40 || commit.size() == 64) &&
        std::all_of(commit.begin(), commit.end(), [](unsigned char ch) {
            return (ch >= '0' && ch <= '9') || (ch >= 'a' && ch <= 'f');
        });
}

std::string ProofStore::acceptanceKey(std::string_view seeddesk, std::string_view repository, std::string_view commit,
                                      std::string_view app)
{
    const nlohmann::json doc{{"app", app}, {"commit", commit}, {"repository", repository}, {"seeddesk", seeddesk}};
    return sha256Hex(canonicalAsciiJson(doc));
}

std::optional<std::string> ProofStore::acceptanceRefusal(std::string_view seeddesk, std::string_view repository,
                                                         std::string_view commit)
{
    if (!isCommitOid(seeddesk)) {
        return "Invalid SeedDesk commit OID: " + std::string(seeddesk);
    }
    if (!isCommitOid(commit)) {
        return "Invalid asset repository commit OID: " + std::string(commit);
    }
    if (repository.empty() || repository.size() > maxRepositoryName) {
        return "Invalid asset repository name: " + std::string(repository);
    }
    return std::nullopt;
}

std::string ProofStore::repositoryBuildKey(std::string_view repository, std::string_view commit)
{
    const nlohmann::json doc{{"commit", commit}, {"repository", repository}};
    return sha256Hex(canonicalAsciiJson(doc));
}

std::filesystem::path ProofStore::firstBuildPath(std::string_view repository, std::string_view commit) const
{
    if (!isCommitOid(commit)) {
        throw std::runtime_error("Invalid asset repository commit OID: " + std::string(commit));
    }
    if (repository.empty() || repository.size() > maxRepositoryName) {
        throw std::runtime_error("Invalid asset repository name: " + std::string(repository));
    }
    if (!configured()) {
        throw std::runtime_error("Proof store is not configured");
    }
    return dir / "repository-builds" / (repositoryBuildKey(repository, commit) + ".json");
}

void ProofStore::writeAtomically(const std::filesystem::path& finalPath, std::string_view key,
                                 std::string_view bytes)
{
    std::filesystem::create_directories(finalPath.parent_path());
    std::string tmpl = (finalPath.parent_path() / ("." + std::string(key) + ".XXXXXX")).string();
    std::vector<char> buf(tmpl.begin(), tmpl.end());
    buf.push_back('\0');
    const int fd = mkostemp(buf.data(), O_CLOEXEC);
    if (fd < 0) {
        throw std::system_error(errno, std::generic_category(),
                                "Cannot create temporary proof file in " + finalPath.parent_path().string());
    }
    const std::string tmpPath(buf.data());
    int openFd = fd;
    try {
        std::size_t off = 0;
        while (off < bytes.size()) {
            const ssize_t n = write(openFd, bytes.data() + off, bytes.size() - off);
            if (n < 0) {
                if (errno == EINTR) {
                    continue;
                }
                throw std::system_error(errno, std::generic_category(), "Cannot write proof file " + tmpPath);
            }
            off += static_cast<std::size_t>(n);
        }
        if (fchmod(openFd, 0644) != 0) {
            throw std::system_error(errno, std::generic_category(), "Cannot chmod proof file " + tmpPath);
        }
        close(openFd);
        openFd = -1;
        if (rename(tmpPath.c_str(), finalPath.c_str()) != 0) {
            throw std::system_error(errno, std::generic_category(),
                                    "Cannot rename proof file into " + finalPath.string());
        }
    } catch (...) {
        if (openFd >= 0) {
            close(openFd);
        }
        unlink(tmpPath.c_str());
        throw;
    }
}

std::optional<nlohmann::json> ProofStore::readBoundedJson(const std::filesystem::path& path)
{
    const int fd = open(path.c_str(), O_RDONLY | O_CLOEXEC);
    if (fd < 0) {
        if (errno == ENOENT || errno == ENOTDIR) {
            return std::nullopt;
        }
        throw std::system_error(errno, std::generic_category(), "Cannot open proof file " + path.string());
    }
    const FileDescriptor guard(fd);
    std::string data;
    char chunk[8192];
    while (true) {
        const ssize_t n = read(fd, chunk, sizeof(chunk));
        if (n < 0) {
            if (errno == EINTR) {
                continue;
            }
            throw std::system_error(errno, std::generic_category(), "Cannot read proof file " + path.string());
        }
        if (n == 0) {
            break;
        }
        if (data.size() + static_cast<std::size_t>(n) > maxProofBytes) {
            return std::nullopt;
        }
        data.append(chunk, static_cast<std::size_t>(n));
    }
    try {
        auto parsed = nlohmann::json::parse(data);
        if (!parsed.is_object()) {
            return std::nullopt;
        }
        return parsed;
    } catch (const nlohmann::json::exception&) {
        return std::nullopt;
    }
}

bool ProofStore::recordFirstBuild(std::string_view seeddesk, std::string_view repository, std::string_view commit,
                                  std::optional<std::time_t> timestamp) const
{
    if (!configured()) {
        throw std::runtime_error("Proof store is not configured");
    }
    if (!isCommitOid(seeddesk)) {
        throw std::runtime_error("Invalid SeedDesk commit OID: " + std::string(seeddesk));
    }
    const auto finalPath = firstBuildPath(repository, commit);
    if (readFirstBuild(repository, commit).has_value()) {
        return false;
    }
    const auto key = finalPath.stem().string();
    const nlohmann::json record{
        {"schema", schemaVersion},
        {"key", key},
        {"repository", repository},
        {"commit", commit},
        {"seeddesk", seeddesk},
        {"time", utcIsoTimestamp(timestamp.value_or(currentEpochSec()))},
    };
    writeAtomically(finalPath, key, prettyJsonLine(record));
    return true;
}

std::optional<nlohmann::json> ProofStore::readFirstBuild(std::string_view repository, std::string_view commit) const
{
    if (!configured()) {
        return std::nullopt;
    }
    const auto path = firstBuildPath(repository, commit);
    const auto record = readBoundedJson(path);
    if (!record) {
        return std::nullopt;
    }
    if (record->value("schema", 0) != schemaVersion ||
        record->value("key", std::string{}) != path.stem().string() ||
        record->value("repository", std::string{}) != repository ||
        record->value("commit", std::string{}) != commit ||
        !record->contains("seeddesk") || !record->at("seeddesk").is_string() ||
        !isCommitOid(record->at("seeddesk").get_ref<const std::string&>()) ||
        !record->contains("time") || !record->at("time").is_string()) {
        return std::nullopt;
    }
    return record;
}
