#include "src/common.hpp"

#include <cctype>
#include <cerrno>
#include <charconv>
#include <cmath>
#include <cstring>
#include <ctime>
#include <iomanip>
#include <sstream>
#include <sys/random.h>
#include <system_error>
#include <unistd.h>

FileDescriptor::~FileDescriptor()
{
    if (fd >= 0) {
        close(fd);
    }
}

const char* toString(RunnerState state)
{
    switch (state) {
        case RunnerState::Online:
            return "online";
        case RunnerState::Draining:
            return "draining";
        case RunnerState::Disabled:
            return "disabled";
        case RunnerState::Offline:
            return "offline";
        case RunnerState::NeedsLogin:
            return "needs_login";
    }
    return "unknown";
}

std::optional<PriorityKey> parsePriorityKey(std::string_view text)
{
    if (text.empty()) {
        return std::nullopt;
    }
    bool bracketed = false;
    if (text.size() >= 2 && text.front() == '[' && text.back() == ']') {
        bracketed = true;
        text = text.substr(1, text.size() - 2);
        const auto first = text.find_first_not_of(" \t");
        if (first == std::string_view::npos) {
            return PriorityKey{};
        }
        const auto last = text.find_last_not_of(" \t");
        text = text.substr(first, last - first + 1);
    }
    std::vector<std::int64_t> parts;
    std::size_t pos = 0;
    while (pos <= text.size()) {
        const auto comma = text.find(',', pos);
        auto token = text.substr(pos, comma == std::string_view::npos ? std::string_view::npos : comma - pos);
        if (bracketed) {
            const auto first = token.find_first_not_of(" \t");
            if (first == std::string_view::npos) {
                return std::nullopt;
            }
            const auto last = token.find_last_not_of(" \t");
            token = token.substr(first, last - first + 1);
        }
        if (token.empty() || parts.size() >= PriorityKey::kMaxDepth) {
            return std::nullopt;
        }
        std::int64_t value = 0;
        const auto [end, error] = std::from_chars(token.data(), token.data() + token.size(), value);
        if (error != std::errc{} || end != token.data() + token.size()) {
            return std::nullopt;
        }
        parts.push_back(value);
        if (comma == std::string_view::npos) {
            break;
        }
        pos = comma + 1;
    }
    if (parts.empty()) {
        return std::nullopt;
    }
    return PriorityKey(std::move(parts));
}

std::string formatPriorityKey(const PriorityKey& key)
{
    if (key.values.empty()) {
        return "0";
    }
    std::string out;
    for (std::size_t i = 0; i < key.values.size(); ++i) {
        if (i > 0) {
            out.push_back(',');
        }
        out += std::to_string(key.values[i]);
    }
    return out;
}

const char* toString(RequestState state)
{
    switch (state) {
    case RequestState::Waiting: return "waiting";
    case RequestState::Active: return "active";
    case RequestState::Passed: return "passed";
    case RequestState::Failed: return "failed";
    case RequestState::Cancelled: return "cancelled";
    case RequestState::Replaced: return "replaced";
    }
    return "unknown";
}

const char* toString(JobState state)
{
    switch (state) {
    case JobState::Waiting: return "waiting";
    case JobState::Running: return "running";
    case JobState::Passed: return "passed";
    case JobState::Failed: return "failed";
    case JobState::Blocked: return "blocked";
    case JobState::Proven: return "proven";
    }
    return "unknown";
}

std::optional<JobKey> parseJobKey(const std::string& text)
{
    constexpr std::size_t digitsPerWord = 16;
    JobKey key{};
    if (text.size() != digitsPerWord * key.size()) {
        return std::nullopt;
    }

    const auto* first = text.data();
    for (auto& word : key) {
        const auto* last = first + digitsPerWord;
        const auto [end, error] = std::from_chars(first, last, word, 16);
        if (error != std::errc{} || end != last) {
            return std::nullopt;
        }
        first = last;
    }
    return key;
}

std::string formatJobKey(const JobKey& key)
{
    std::ostringstream text;
    text << std::hex << std::setfill('0');
    for (const auto word : key) {
        text << std::setw(16) << word;
    }
    return text.str();
}

std::array<unsigned char, 32> sha256Raw(std::string_view bytes)
{
    constexpr std::array<std::uint32_t, 64> k{
        0x428a2f98u, 0x71374491u, 0xb5c0fbcfu, 0xe9b5dba5u, 0x3956c25bu, 0x59f111f1u, 0x923f82a4u, 0xab1c5ed5u,
        0xd807aa98u, 0x12835b01u, 0x243185beu, 0x550c7dc3u, 0x72be5d74u, 0x80deb1feu, 0x9bdc06a7u, 0xc19bf174u,
        0xe49b69c1u, 0xefbe4786u, 0x0fc19dc6u, 0x240ca1ccu, 0x2de92c6fu, 0x4a7484aau, 0x5cb0a9dcu, 0x76f988dau,
        0x983e5152u, 0xa831c66du, 0xb00327c8u, 0xbf597fc7u, 0xc6e00bf3u, 0xd5a79147u, 0x06ca6351u, 0x14292967u,
        0x27b70a85u, 0x2e1b2138u, 0x4d2c6dfcu, 0x53380d13u, 0x650a7354u, 0x766a0abbu, 0x81c2c92eu, 0x92722c85u,
        0xa2bfe8a1u, 0xa81a664bu, 0xc24b8b70u, 0xc76c51a3u, 0xd192e819u, 0xd6990624u, 0xf40e3585u, 0x106aa070u,
        0x19a4c116u, 0x1e376c08u, 0x2748774cu, 0x34b0bcb5u, 0x391c0cb3u, 0x4ed8aa4au, 0x5b9cca4fu, 0x682e6ff3u,
        0x748f82eeu, 0x78a5636fu, 0x84c87814u, 0x8cc70208u, 0x90befffau, 0xa4506cebu, 0xbef9a3f7u, 0xc67178f2u,
    };
    std::array<std::uint32_t, 8> state{
        0x6a09e667u, 0xbb67ae85u, 0x3c6ef372u, 0xa54ff53au,
        0x510e527fu, 0x9b05688cu, 0x1f83d9abu, 0x5be0cd19u,
    };
    const auto rotr = [](std::uint32_t value, unsigned shift) noexcept {
        return (value >> shift) | (value << (32u - shift));
    };
    const auto compress = [&](const unsigned char* block) noexcept {
        std::array<std::uint32_t, 64> w{};
        for (std::size_t i = 0; i < 16; ++i) {
            w[i] = (static_cast<std::uint32_t>(block[i * 4]) << 24) |
                (static_cast<std::uint32_t>(block[i * 4 + 1]) << 16) |
                (static_cast<std::uint32_t>(block[i * 4 + 2]) << 8) |
                static_cast<std::uint32_t>(block[i * 4 + 3]);
        }
        for (std::size_t i = 16; i < 64; ++i) {
            const std::uint32_t s0 = rotr(w[i - 15], 7) ^ rotr(w[i - 15], 18) ^ (w[i - 15] >> 3);
            const std::uint32_t s1 = rotr(w[i - 2], 17) ^ rotr(w[i - 2], 19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16] + s0 + w[i - 7] + s1;
        }
        auto [a, b, c, d, e, f, g, h] = state;
        for (std::size_t i = 0; i < 64; ++i) {
            const std::uint32_t s1 = rotr(e, 6) ^ rotr(e, 11) ^ rotr(e, 25);
            const std::uint32_t ch = (e & f) ^ ((~e) & g);
            const std::uint32_t temp1 = h + s1 + ch + k[i] + w[i];
            const std::uint32_t s0 = rotr(a, 2) ^ rotr(a, 13) ^ rotr(a, 22);
            const std::uint32_t maj = (a & b) ^ (a & c) ^ (b & c);
            const std::uint32_t temp2 = s0 + maj;
            h = g;
            g = f;
            f = e;
            e = d + temp1;
            d = c;
            c = b;
            b = a;
            a = temp1 + temp2;
        }
        state[0] += a;
        state[1] += b;
        state[2] += c;
        state[3] += d;
        state[4] += e;
        state[5] += f;
        state[6] += g;
        state[7] += h;
    };

    const auto* data = reinterpret_cast<const unsigned char*>(bytes.data());
    std::size_t offset = 0;
    while (bytes.size() - offset >= 64) {
        compress(data + offset);
        offset += 64;
    }
    std::array<unsigned char, 64> tail{};
    const std::size_t remaining = bytes.size() - offset;
    if (remaining > 0) {
        std::memcpy(tail.data(), data + offset, remaining);
    }
    tail[remaining] = 0x80u;
    if (remaining >= 56) {
        compress(tail.data());
        tail.fill(0);
    }
    const std::uint64_t bitLength = static_cast<std::uint64_t>(bytes.size()) * 8u;
    for (std::size_t i = 0; i < 8; ++i) {
        tail[56 + i] = static_cast<unsigned char>((bitLength >> ((7 - i) * 8)) & 0xffu);
    }
    compress(tail.data());

    std::array<unsigned char, 32> digest{};
    for (std::size_t i = 0; i < 8; ++i) {
        digest[i * 4 + 0] = static_cast<unsigned char>((state[i] >> 24) & 0xffu);
        digest[i * 4 + 1] = static_cast<unsigned char>((state[i] >> 16) & 0xffu);
        digest[i * 4 + 2] = static_cast<unsigned char>((state[i] >> 8) & 0xffu);
        digest[i * 4 + 3] = static_cast<unsigned char>(state[i] & 0xffu);
    }
    return digest;
}

namespace {

std::string bytesToHex(const unsigned char* data, std::size_t size)
{
    constexpr char digits[] = "0123456789abcdef";
    std::string hex;
    hex.reserve(size * 2);
    for (std::size_t i = 0; i < size; ++i) {
        hex.push_back(digits[data[i] >> 4]);
        hex.push_back(digits[data[i] & 0xfu]);
    }
    return hex;
}

}

std::string sha256Hex(std::string_view bytes)
{
    const auto digest = sha256Raw(bytes);
    return bytesToHex(digest.data(), digest.size());
}

std::string hmacSha256Hex(std::string_view keyBytes, std::string_view message)
{
    std::array<unsigned char, 64> blockKey{};
    if (keyBytes.size() > blockKey.size()) {
        const auto hashed = sha256Raw(keyBytes);
        std::memcpy(blockKey.data(), hashed.data(), hashed.size());
    } else if (!keyBytes.empty()) {
        std::memcpy(blockKey.data(), keyBytes.data(), keyBytes.size());
    }
    std::string inner;
    inner.reserve(64 + message.size());
    for (const auto b : blockKey) {
        inner.push_back(static_cast<char>(b ^ 0x36u));
    }
    inner.append(message.data(), message.size());
    const auto innerHash = sha256Raw(inner);

    std::string outer;
    outer.reserve(64 + 32);
    for (const auto b : blockKey) {
        outer.push_back(static_cast<char>(b ^ 0x5cu));
    }
    outer.append(reinterpret_cast<const char*>(innerHash.data()), innerHash.size());
    return sha256Hex(outer);
}

std::string randomHexBytes(std::size_t byteCount)
{
    std::vector<unsigned char> random(byteCount, 0);
    std::size_t filled = 0;
    while (filled < random.size()) {
        const auto count = getrandom(random.data() + filled, random.size() - filled, 0);
        if (count < 0) {
            if (errno == EINTR) {
                continue;
            }
            throw std::system_error(errno, std::generic_category(), "Could not read random bytes");
        }
        filled += static_cast<std::size_t>(count);
    }
    return bytesToHex(random.data(), random.size());
}

bool constantTimeEqual(std::string_view a, std::string_view b) noexcept
{
    if (a.size() != b.size()) {
        return false;
    }
    unsigned char diff = 0;
    for (std::size_t i = 0; i < a.size(); ++i) {
        diff |= static_cast<unsigned char>(a[i]) ^ static_cast<unsigned char>(b[i]);
    }
    return diff == 0;
}

std::string utcIsoTimestamp(std::time_t seconds)
{
    std::tm utc{};
    gmtime_r(&seconds, &utc);
    char buf[32];
    std::strftime(buf, sizeof(buf), "%Y-%m-%dT%H:%M:%SZ", &utc);
    return std::string(buf);
}

std::string shortHash(std::string_view text)
{
    return sha256Hex(text).substr(0, 12);
}

std::string leaseToken()
{
    return randomHexBytes(16);
}

std::string shellQuote(const std::string& argument)
{
    std::string quoted = "'";
    for (const char character : argument) {
        if (character == '\'') {
            quoted += "'\\''";
        } else {
            quoted += character;
        }
    }
    return quoted + "'";
}

std::string joinCommand(const std::vector<std::string>& arguments)
{
    std::string command;
    for (const auto& argument : arguments) {
        if (!command.empty()) {
            command += ' ';
        }
        command += shellQuote(argument);
    }
    return command;
}

std::string formatBytes(double bytes)
{
    constexpr std::array<const char*, 5> units{"B", "KiB", "MiB", "GiB", "TiB"};
    std::size_t unit = 0;
    while (std::abs(bytes) >= 1024 && unit + 1 < units.size()) {
        bytes /= 1024;
        ++unit;
    }
    std::ostringstream text;
    text << std::fixed << std::setprecision(unit == 0 ? 0 : 1) << bytes << ' ' << units[unit];
    return text.str();
}

std::string formatSeconds(double seconds)
{
    const auto total = static_cast<long long>(std::llround(std::abs(seconds)));
    std::ostringstream text;
    if (total >= 3600) {
        text << total / 3600 << "h " << std::setw(2) << std::setfill('0') << total % 3600 / 60 << 'm';
    } else if (total >= 60) {
        text << total / 60 << "m " << std::setw(2) << std::setfill('0') << total % 60 << 's';
    } else {
        text << total << " s";
    }
    return text.str();
}

std::string formatLimit(std::chrono::seconds limit)
{
    const auto seconds = limit.count();
    if (seconds % 3600 == 0) {
        return std::to_string(seconds / 3600) + " h";
    }
    return seconds % 60 == 0 ? std::to_string(seconds / 60) + " min" : std::to_string(seconds) + " s";
}

std::string formatTime(std::int64_t milliseconds)
{
    const std::time_t seconds = milliseconds / 1000;
    std::tm local{};
    localtime_r(&seconds, &local);
    std::ostringstream text;
    text << std::put_time(&local, "%Y-%m-%d %H:%M:%S");
    return text.str();
}

// Why a run was stopped at the time limit, with how long the job usually takes, so that whoever reads it can tell a
// hung job from one that simply needs longer.
std::string timeLimitReason(const Run& run, std::chrono::seconds runTimeLimit)
{
    auto reason = "Timeout: stopped after reaching the time limit of " + formatLimit(runTimeLimit) + ". ";
    if (run.exclusive) {
        return reason + "The job has no successful run on record, so how long it usually takes is unknown";
    }
    return reason + "The job usually takes up to " + formatSeconds(run.estimate.duration_seconds) +
        " (estimated from its successful runs)";
}

bool isFullCommit(std::string_view text)
{
    return (text.size() == 40 || text.size() == 64) &&
        text.find_first_not_of("0123456789abcdef") == std::string_view::npos;
}

std::optional<std::uint64_t> parseId(const std::string& text)
{
    if (text.empty() || text.size() > 20 || text.find_first_not_of("0123456789") != std::string::npos) {
        return std::nullopt;
    }
    std::uint64_t value = 0;
    const auto [end, error] = std::from_chars(text.data(), text.data() + text.size(), value);
    if (error != std::errc{} || end != text.data() + text.size()) {
        return std::nullopt;
    }
    return value;
}

std::optional<int> parseCpuListCount(std::string_view cpuList)
{
    const auto first = cpuList.find_first_not_of(" \t\r\n");
    if (first == std::string_view::npos) {
        return std::nullopt;
    }
    const auto last = cpuList.find_last_not_of(" \t\r\n");
    const auto trimmed = cpuList.substr(first, last - first + 1);
    std::set<std::uint32_t> cpus;
    std::size_t pos = 0;
    while (pos <= trimmed.size()) {
        const auto comma = trimmed.find(',', pos);
        const auto part = trimmed.substr(pos, comma == std::string_view::npos ? std::string_view::npos : comma - pos);
        if (part.empty()) {
            return std::nullopt;
        }
        const auto dash = part.find('-');
        const auto parseNum = [](std::string_view s) -> std::optional<std::uint32_t> {
            if (s.empty()) {
                return std::nullopt;
            }
            std::uint32_t v = 0;
            const auto [end, err] = std::from_chars(s.data(), s.data() + s.size(), v);
            if (err != std::errc{} || end != s.data() + s.size()) {
                return std::nullopt;
            }
            return v;
        };
        const auto start = parseNum(part.substr(0, dash));
        if (!start) {
            return std::nullopt;
        }
        std::uint32_t finish = *start;
        if (dash != std::string_view::npos) {
            const auto tail = part.substr(dash + 1);
            if (tail.find('-') != std::string_view::npos) {
                return std::nullopt;
            }
            const auto parsedEnd = parseNum(tail);
            if (!parsedEnd || *parsedEnd < *start || *parsedEnd - *start > 65536) {
                return std::nullopt;
            }
            finish = *parsedEnd;
        }
        for (std::uint32_t cpu = *start; cpu <= finish; ++cpu) {
            cpus.insert(cpu);
        }
        if (comma == std::string_view::npos) {
            break;
        }
        pos = comma + 1;
    }
    if (cpus.empty()) {
        return std::nullopt;
    }
    return static_cast<int>(cpus.size());
}

std::uint64_t deriveContentionSeed(std::uint64_t baseSeed, std::size_t passNumber) noexcept
{
    if (passNumber <= 1) {
        return baseSeed;
    }
    // SplitMix64 mixing so each repetition gets an independent, reproducible 64-bit contention schedule.
    std::uint64_t z = baseSeed + static_cast<std::uint64_t>(passNumber - 1) * 0x9e3779b97f4a7c15ULL;
    z = (z ^ (z >> 30)) * 0xbf58476d1ce4e5b9ULL;
    z = (z ^ (z >> 27)) * 0x94d049bb133111ebULL;
    return z ^ (z >> 31);
}

bool validExtraEnvName(std::string_view name)
{
    if (name.empty() || name.size() > 128) {
        return false;
    }
    const auto isAlpha = [](char c) { return (c >= 'A' && c <= 'Z') || (c >= 'a' && c <= 'z') || c == '_'; };
    const auto isAlnum = [&](char c) { return isAlpha(c) || (c >= '0' && c <= '9'); };
    if (!isAlpha(name.front())) {
        return false;
    }
    for (const char c : name) {
        if (!isAlnum(c)) {
            return false;
        }
    }
    // Never let user-supplied extra env override sandbox identity, paths, leases, certs, loaders, or privileged stores.
    static const std::set<std::string_view> reserved{
        "PATH", "HOME", "TMPDIR", "XDG_RUNTIME_DIR", "CARGO_HOME", "RUSTUP_HOME", "RUSTUP_AUTO_INSTALL",
        "SDSCHEDULER_WORK_DIR", "SDSCHEDULER_CACHE_DIR", "SDSCHEDULER_CACHE_DISK_DIR", "SDSCHEDULER_CACHE_PARTS_DIR",
        "SEEDDESK_JOB_ID", "SEEDDESK_JOB_OUTPUT_DIRECTORY",
        "SEEDDESK_JOB_SCRATCH_DIRECTORY", "SEEDDESK_GATE_PROGRESS_DIRECTORY", "SEEDDESK_COMPONENT_STORE",
        "SEEDDESK_COMPONENT_STORE_READ_ONLY",
        diagnosticInputsEnvName, diagnosticScratchEnvName,
        "SEEDDESK_APP_REPOSITORIES", "SEEDDESK_COMPILER_CACHE", "SEEDDESK_HOST_TARGET_DIRECTORY",
        "SEEDDESK_HOST_APP_TARGETS_DIRECTORY",
        "SEEDDESK_VALIDATION_VM_LOCK",
        "SEEDDESK_TEST_FAILURE_EVIDENCE",
        "SEEDDESK_TEST_JOB_CGROUP", "SEEDDESK_TEST_WORKER_LEASE", "SEEDDESK_TEST_WORKER_CPUS",
        "SEEDDESK_TEST_JOB_ONLY", "SEEDDESK_TEST_JOB_FOCUS", "SEEDDESK_LOCK_CONTENTION_SEED",
        "LD_PRELOAD", "LD_LIBRARY_PATH", "LD_AUDIT", "LD_DEBUG", "LD_USE_LOAD_BIAS",
        "BASH_ENV", "ENV", "IFS", "SHELLOPTS", "BASHOPTS",
        "PYTHONSTARTUP", "PYTHONPATH", "PYTHONHOME",
        "SSL_CERT_FILE", "REQUESTS_CA_BUNDLE", "CURL_CA_BUNDLE", "NODE_EXTRA_CA_CERTS",
        // Only a runtime build a person asked to continue past a known security advisory sets this, through the
        // request's own `accept_known_advisories` (acceptKnownAdvisoriesRefusal): never a caller's extra env.
        acceptKnownAdvisoriesEnv, "ACCEPT_KNOWN_ADVISORIES",
        // The same for one a person asked to accept a crate only an unreadable audit set might vouch for.
        acceptUnreadableAuditsEnv, "ACCEPT_UNREADABLE_AUDITS",
    };
    return reserved.count(name) == 0;
}

bool decodeStrictBase64(std::string_view encoded, std::size_t expectedBytes, std::string& decoded)
{
    decoded.clear();
    const std::size_t expectedEncoded = 4 * ((expectedBytes + 2) / 3);
    if (encoded.size() != expectedEncoded) {
        return false;
    }
    if (expectedBytes == 0) {
        return true;
    }
    const auto decodeChar = [](char ch) noexcept -> int {
        if (ch >= 'A' && ch <= 'Z') {
            return ch - 'A';
        }
        if (ch >= 'a' && ch <= 'z') {
            return 26 + (ch - 'a');
        }
        if (ch >= '0' && ch <= '9') {
            return 52 + (ch - '0');
        }
        if (ch == '+') {
            return 62;
        }
        if (ch == '/') {
            return 63;
        }
        return -1;
    };
    decoded.reserve(expectedBytes);
    for (std::size_t i = 0; i < encoded.size(); i += 4) {
        const bool lastQuartet = (i + 4 == encoded.size());
        const int v0 = decodeChar(encoded[i]);
        const int v1 = decodeChar(encoded[i + 1]);
        if (v0 < 0 || v1 < 0) {
            decoded.clear();
            return false;
        }
        const char c2 = encoded[i + 2];
        const char c3 = encoded[i + 3];
        if (c2 == '=' && c3 == '=') {
            if (!lastQuartet || (expectedBytes % 3) != 1 || (v1 & 0x0f) != 0) {
                decoded.clear();
                return false;
            }
            decoded.push_back(static_cast<char>((v0 << 2) | (v1 >> 4)));
            continue;
        }
        const int v2 = decodeChar(c2);
        if (v2 < 0) {
            decoded.clear();
            return false;
        }
        if (c3 == '=') {
            if (!lastQuartet || (expectedBytes % 3) != 2 || (v2 & 0x03) != 0) {
                decoded.clear();
                return false;
            }
            decoded.push_back(static_cast<char>((v0 << 2) | (v1 >> 4)));
            decoded.push_back(static_cast<char>(((v1 & 0x0f) << 4) | (v2 >> 2)));
            continue;
        }
        const int v3 = decodeChar(c3);
        if (v3 < 0) {
            decoded.clear();
            return false;
        }
        decoded.push_back(static_cast<char>((v0 << 2) | (v1 >> 4)));
        decoded.push_back(static_cast<char>(((v1 & 0x0f) << 4) | (v2 >> 2)));
        decoded.push_back(static_cast<char>(((v2 & 0x03) << 6) | v3));
    }
    if (decoded.size() != expectedBytes) {
        decoded.clear();
        return false;
    }
    return true;
}

bool isDisallowedDiagnosticScratchFilesystem(std::uint64_t fsType) noexcept
{
    // Refuse tmpfs (0x01021994), ramfs (0x858458f6) and FUSE (0x65735546).
    const std::uint32_t kind = static_cast<std::uint32_t>(fsType & 0xffffffffu);
    return kind == 0x01021994u || kind == 0x858458f6u || kind == 0x65735546u;
}

bool validLowerIdentifier(std::string_view name) noexcept
{
    constexpr std::string_view alphanumeric = "abcdefghijklmnopqrstuvwxyz0123456789";
    return !name.empty() && name.size() <= 64 && alphanumeric.find(name.front()) != std::string_view::npos &&
        name.find_first_not_of("abcdefghijklmnopqrstuvwxyz0123456789._-") == std::string_view::npos;
}

bool validAppFolderName(std::string_view name) noexcept
{
    return !name.empty() && name.find_first_not_of("abcdefghijklmnopqrstuvwxyz0123456789-") == std::string_view::npos &&
        name.front() != '-' && name.back() != '-' && name.find("--") == std::string_view::npos;
}

bool validCacheName(std::string_view name)
{
    return validLowerIdentifier(name);
}

std::string trimAscii(std::string_view value)
{
    const auto first = value.find_first_not_of(" \t\r\n");
    if (first == std::string_view::npos) {
        return {};
    }
    const auto last = value.find_last_not_of(" \t\r\n");
    return std::string(value.substr(first, last - first + 1));
}

std::string sanitizeFilenameToken(std::string_view text)
{
    std::string safe;
    safe.reserve(text.size());
    for (const char ch : text) {
        if ((ch >= 'a' && ch <= 'z') || (ch >= 'A' && ch <= 'Z') || (ch >= '0' && ch <= '9') ||
            ch == '.' || ch == '_' || ch == '-') {
            safe.push_back(ch);
        } else {
            safe.push_back('_');
        }
    }
    return safe;
}

bool validRelativeSubpath(std::string_view path)
{
    if (path.empty() || path.front() == '/' || path.find('\0') != std::string_view::npos) {
        return false;
    }
    std::size_t pos = 0;
    while (pos <= path.size()) {
        const auto slash = path.find('/', pos);
        const auto part = path.substr(pos, slash == std::string_view::npos ? std::string_view::npos : slash - pos);
        if (part.empty() || part == "." || part == "..") {
            return false;
        }
        if (slash == std::string_view::npos) {
            break;
        }
        pos = slash + 1;
    }
    return true;
}

bool validExportPath(std::string_view path)
{
    if (!validRelativeSubpath(path)) {
        return false;
    }
    const auto slash = path.find('/');
    const auto first = slash == std::string_view::npos ? path : path.substr(0, slash);
    return first == "target" || first == ".artifacts";
}

std::string cargoTargetLock(std::string_view command)
{
    // Extract a normalized --target-dir path when a command invokes scripts/cargo.sh with a Cargo
    // subcommand that takes an exclusive lock on the target directory (.cargo-lock). Read-only
    // subcommands like fmt and lock do not contend on the build directory lock.
    const auto cargoPos = command.find("cargo.sh");
    if (cargoPos == std::string_view::npos) {
        return {};
    }
    // Tokenize only the shell segment starting at cargo.sh (stop at &&, ||, ;, |).
    std::vector<std::string> tokens;
    std::size_t i = cargoPos;
    while (i < command.size()) {
        while (i < command.size() && (command[i] == ' ' || command[i] == '\t')) {
            ++i;
        }
        if (i >= command.size()) {
            break;
        }
        if (command[i] == ';' || command[i] == '|' ||
            (command[i] == '&' && i + 1 < command.size() && command[i + 1] == '&')) {
            break;
        }
        std::string token;
        char quote = '\0';
        while (i < command.size()) {
            const char ch = command[i];
            if (quote != '\0') {
                if (ch == quote) {
                    quote = '\0';
                    ++i;
                } else if (ch == '\\' && quote == '"' && i + 1 < command.size()) {
                    token.push_back(command[i + 1]);
                    i += 2;
                } else {
                    token.push_back(ch);
                    ++i;
                }
            } else if (ch == '"' || ch == '\'') {
                quote = ch;
                ++i;
            } else if (ch == ' ' || ch == '\t' || ch == ';' || ch == '|' ||
                       (ch == '&' && i + 1 < command.size() && command[i + 1] == '&')) {
                break;
            } else {
                token.push_back(ch);
                ++i;
            }
        }
        if (!token.empty()) {
            tokens.push_back(std::move(token));
        }
    }
    std::string targetDir;
    std::string subcommand;
    for (std::size_t idx = 1; idx < tokens.size(); ++idx) {
        const auto& tok = tokens[idx];
        if (tok == "--") {
            break;
        }
        if (tok == "--target-dir" && idx + 1 < tokens.size()) {
            targetDir = tokens[++idx];
            continue;
        }
        if (tok.rfind("--target-dir=", 0) == 0) {
            targetDir = tok.substr(std::string_view("--target-dir=").size());
            continue;
        }
        if ((tok == "--manifest-path" || tok == "--app-directory" || tok == "--build-id") && idx + 1 < tokens.size()) {
            ++idx;
            continue;
        }
        if (!tok.empty() && tok.front() == '-') {
            continue;
        }
        if (subcommand.empty()) {
            subcommand = tok;
            break;
        }
    }
    if (targetDir.empty()) {
        return {};
    }
    const bool locksTarget = (subcommand == "build" || subcommand == "check" || subcommand == "clippy" ||
                              subcommand == "test" || subcommand == "production-check" || subcommand == "doc");
    if (!locksTarget) {
        return {};
    }
    if (targetDir.rfind("$PWD/", 0) == 0) {
        targetDir.erase(0, 5);
    } else if (targetDir.rfind("${PWD}/", 0) == 0) {
        targetDir.erase(0, 7);
    }
    while (!targetDir.empty() && targetDir.back() == '/') {
        targetDir.pop_back();
    }
    return targetDir;
}

std::string absolutePath(const std::string& path)
{
    return std::filesystem::weakly_canonical(std::filesystem::absolute(path)).string();
}

std::int64_t effectiveJobMemoryLimit(std::int64_t declaredBytes, std::int64_t defaultLimitBytes)
{
    if (declaredBytes > 0 && defaultLimitBytes > 0) {
        return std::min(declaredBytes, defaultLimitBytes);
    }
    return declaredBytes > 0 ? declaredBytes : defaultLimitBytes;
}

std::int64_t effectiveJobMemoryLimit(const TestCase& testCase, std::int64_t defaultLimitBytes)
{
    return effectiveJobMemoryLimit(testCase.memoryLimit, defaultLimitBytes);
}

bool exceedsJobMemoryCeiling(const TestRun& run, std::int64_t ceilingBytes) noexcept
{
    return ceilingBytes > 0 && run.ram_peak && *run.ram_peak > ceilingBytes;
}
