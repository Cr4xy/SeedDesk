#include "src/common.hpp"
#include "src/config.hpp"
#include "src/host.hpp"
#include "src/planner.hpp"
#include "src/selection.hpp"
#include "src/storage.hpp"
#include "third-party/nlohmann/json.hpp"

#include <algorithm>
#include <cstddef>
#include <cstdint>
#include <sstream>
#include <string>
#include <string_view>
#include <vector>

// Coverage-guided libFuzzer harness (built on demand with clang++ -fsanitize=fuzzer,address,undefined).
// Exercises all SDScheduler text/JSON/version/path/probe/history/usage/CLI parsers on arbitrary byte inputs.
extern "C" int LLVMFuzzerTestOneInput(const std::uint8_t* data, std::size_t size)
{
    if (size == 0) {
        return 0;
    }
    const std::uint8_t selector = data[0];
    const std::string_view input(reinterpret_cast<const char*>(data + 1), size - 1);
    const std::string str(input);

    switch (selector % 16) {
    case 0: {
        static constexpr const char* backends[3] = {"dpkg", "dnf", "pacman"};
        const char* backend = backends[(selector / 16) % 3];
        const auto up = upstreamPackageVersion(input, backend);
        if (up.size() > input.size() || (up.find('-') == std::string::npos && upstreamPackageVersion(up, backend) != up)) {
            __builtin_trap();
        }
        static_cast<void>(validPackageName(input, backend));
        static_cast<void>(parsePackageVersionsOutput(input, backend, {"gcc", "qemu-system-x86"}));
        if (validPackageName(input, backend)) {
            const auto cmd = packageQueryCommand(backend, {str});
            if (cmd.empty()) {
                __builtin_trap();
            }
        }
        break;
    }
    case 1: {
        const auto lock = cargoTargetLock(input);
        if (!lock.empty() && (lock.back() == '/' || lock.rfind("$PWD/", 0) == 0)) {
            __builtin_trap();
        }
        static_cast<void>(isLocalOnlyDependencyJob(input, "check", input));
        break;
    }
    case 2: {
        std::istringstream in(str);
        try {
            static_cast<void>(Runner::parseResourceProbeOutput(in, {"/tmp", "/var"}));
        } catch (const std::exception&) {
        }
        break;
    }
    case 3: {
        static_cast<void>(parseRunnerCapabilitiesOutput(input));
        static_cast<void>(parseOsRelease(input));
        break;
    }
    case 4: {
        static_cast<void>(parseCpuListCount(input));
        if (const auto parsedId = parseId(str)) {
            if (parseId(std::to_string(*parsedId)) != parsedId) {
                __builtin_trap();
            }
        }
        if (const auto parsedKey = parsePriorityKey(input)) {
            if (parsePriorityKey(formatPriorityKey(*parsedKey)) != parsedKey) {
                __builtin_trap();
            }
        }
        static_cast<void>(parseJobKey(str));
        static_cast<void>(parsePositiveSize(str));
        static_cast<void>(parseCpuPercent(str));
        break;
    }
    case 5: {
        if (validExtraEnvName(input)) {
            static constexpr std::string_view denied[] = {
                "BASH_ENV", "ENV", "IFS", "SHELLOPTS", "BASHOPTS", "LD_PRELOAD", "LD_AUDIT",
                "LD_LIBRARY_PATH", "PYTHONSTARTUP", "PYTHONPATH", "SSL_CERT_FILE", "SEEDDESK_APP_REPOSITORIES",
            };
            for (const auto& bad : denied) {
                if (input == bad) {
                    __builtin_trap();
                }
            }
        }
        static_cast<void>(validCacheName(input));
        static_cast<void>(validServerAlias(str));
        if (validRelativeSubpath(input)) {
            if (input.empty() || input.front() == '/' || input.find('\0') != std::string_view::npos) {
                __builtin_trap();
            }
        }
        try {
            static_cast<void>(validatePlainAbsolutePath(str, "fuzz", (selector & 0x80) != 0));
        } catch (const std::exception&) {
        }
        break;
    }
    case 6: {
        if (input.find('\0') == std::string_view::npos) {
            const auto quoted = shellQuote(str);
            if (quoted.size() < 2 || quoted.front() != '\'' || quoted.back() != '\'') {
                __builtin_trap();
            }
        }
        break;
    }
    case 7: {
        const auto split = input.find('\0');
        const std::string reqJson(split == std::string_view::npos ? input : input.substr(0, split));
        const auto osMap = (split == std::string_view::npos)
            ? std::map<std::string, std::string>{{"ID", "ubuntu"}, {"VERSION_ID", "24.04"}}
            : parseOsRelease(input.substr(split + 1));
        try {
            static_cast<void>(matchHostProfile(reqJson, osMap));
        } catch (const std::exception&) {
        }
        break;
    }
    case 8: {
        try {
            const auto parsed = nlohmann::json::parse(input.begin(), input.end());
            static_cast<void>(parsed.dump(-1, ' ', false, nlohmann::json::error_handler_t::replace));
        } catch (const std::exception&) {
        }
        break;
    }
    case 9: {
        static_cast<void>(shortHash(input));
        static_cast<void>(sha256Hex(input));
        static_cast<void>(isFullCommit(input));
        static_cast<void>(classifySshError(str, "remote-1"));
        break;
    }
    case 10: {
        try {
            static_cast<void>(parseHistoryRow(input));
        } catch (const std::exception&) {
        }
        break;
    }
    case 11: {
        const auto report = parseFinalUsageReport(input);
        if (report.oomCeilingReached() && (report.oomLocal <= 0 || report.oomKill <= 0)) {
            __builtin_trap();
        }
        break;
    }
    case 12: {
        const auto escaped = escapeSystemdExecArg(input);
        const std::size_t dollars = static_cast<std::size_t>(std::count(input.begin(), input.end(), '$'));
        if (escaped.size() != input.size() + dollars) {
            __builtin_trap();
        }
        for (std::size_t i = 0; i < escaped.size(); ++i) {
            if (escaped[i] == '$') {
                if (i + 1 >= escaped.size() || escaped[i + 1] != '$') {
                    __builtin_trap();
                }
                ++i;
            }
        }
        break;
    }
    case 13: {
        const auto tag = shortHash(input);
        const auto slice = remoteSlicePrefix(str.substr(0, std::min<std::size_t>(str.size(), 16)), tag);
        const auto ref = remoteGitRef(tag, selector, str.substr(0, std::min<std::size_t>(str.size(), 16)));
        if (slice.empty() || ref.rfind("refs/sds/", 0) != 0) {
            __builtin_trap();
        }
        break;
    }
    case 14: {
        std::vector<std::string> argv;
        std::size_t start = 0;
        while (start < input.size() && argv.size() < 24) {
            const auto next = input.find('\0', start);
            const auto end = (next == std::string_view::npos) ? input.size() : next;
            argv.emplace_back(input.substr(start, end - start));
            if (next == std::string_view::npos) {
                break;
            }
            start = next + 1;
        }
        try {
            static_cast<void>(extractGlobalOptions(argv));
        } catch (const std::exception&) {
        }
        break;
    }
    case 15: {
        static_cast<void>(workspaceOwnerTag(std::filesystem::path(str)));
        static_cast<void>(isWithin(std::filesystem::path(str), std::filesystem::path("/tmp/root")));
        break;
    }
    }
    return 0;
}
