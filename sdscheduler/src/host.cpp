#include "src/host.hpp"
#include "src/config.hpp"
#include "src/selection.hpp"
#include "src/service.hpp"
#include "src/storage.hpp"
#include "third-party/nlohmann/json.hpp"

#include <algorithm>
#include <array>
#include <cctype>
#include <cerrno>
#include <charconv>
#include <cmath>
#include <csignal>
#include <cstdlib>
#include <cstring>
#include <ctime>
#include <fcntl.h>
#include <fstream>
#include <iostream>
#include <iterator>
#include <linux/openat2.h>
#include <limits>
#include <poll.h>
#include <pthread.h>
#include <pwd.h>
#include <random>
#include <set>
#include <spawn.h>
#include <sstream>
#include <sys/file.h>
#include <sys/inotify.h>
#include <sys/stat.h>
#include <sys/statvfs.h>
#include <sys/syscall.h>
#include <sys/un.h>
#include <sys/wait.h>
#include <system_error>
#include <unistd.h>
#include <utility>
#include <unordered_set>

namespace {

// Where a job finds what SDScheduler gives it. The sandbox's root is the host's own, read-only, so new
// mount points can only be made inside a masked directory; /mnt is one. Short paths keep the Unix
// socket paths jobs create below them within the kernel's limit, for programs that bind them directly.
const std::string sandboxBase = "/mnt/sds";
const std::string sandboxCheckout = sandboxBase + "/worktree";
const std::string sandboxFailureEvidence = sandboxCheckout + "/.artifacts/failure-evidence";
const std::string sandboxWork = sandboxBase + "/work";
const std::string sandboxHome = sandboxBase + "/home";
const std::string sandboxRuntime = sandboxBase + "/runtime";
const std::string sandboxControl = sandboxBase + "/control";
const std::string sandboxProgress = sandboxControl + "/progress";
const std::string sandboxCargoHome = sandboxBase + "/cargo-home";
const std::string sandboxLease = sandboxBase + "/lease";
const std::string sandboxAssetsDir = sandboxBase + "/assets";
const std::string sandboxAppRepositories = sandboxBase + "/app-repositories.json";
const std::string sandboxVmSlotLock = sandboxBase + "/vm-acceptance.lock";

// Host paths exposed whole to jobs/probes, mirroring
// crates/seeddesk-mutator-backend/src/workspace/allowlist.rs; add any new host path probes or guest
// recipes need here.
constexpr std::array<std::string_view, 10> keptHostPaths{
    "/usr", "/etc", "/sys", "/var/cache/fontconfig", "/var/lib/dpkg/status", "/var/lib/dpkg/info",
    "/var/lib/pacman/local", "/var/lib/pacman/sync", "/var/lib/rpm", "/var/lib/dbus/machine-id"};
constexpr std::array<std::string_view, 5> replacedHostPaths{"/dev", "/proc", "/tmp", "/var/tmp", "/run"};

// systemd runs this in the same cgroup after the job's processes have ended. When DelegateSubgroup=main is set
// (every `tests` job), ExecStopPost executes inside `<unit>/.control` rather than `<unit>` or `<unit>/main`, so
// strip either subgroup to read the unit's hierarchical cpu.stat, memory.peak, memory.events* and io.*.
constexpr auto finalUsageScript = R"sh(
IFS=: read -r hierarchy controllers group < /proc/self/cgroup || exit 1
case "$group" in /*) ;; *) exit 1 ;; esac
case "$group" in */main|*/.control) group=${group%/*} ;; esac
group=/sys/fs/cgroup$group
{
    while read -r field value; do
        if [ "$field" = usage_usec ]; then
            printf 'cpu_usec %s\n' "$value"
            break
        fi
    done 2>/dev/null < "$group/cpu.stat"
    # A run's memory is what it holds in RAM and in swap. Never sum non-simultaneous memory.peak and
    # memory.swap.peak (which can double-count); take the maximum of memory.peak and simultaneous
    # memory.current + memory.swap.current, while RunSampler tracks simultaneous ram+swap peaks in flight.
    swapped_cur=0
    read -r swapped_cur 2>/dev/null < "$group/memory.swap.current" || swapped_cur=0
    cur=0
    has_cur=0
    if read -r cur 2>/dev/null < "$group/memory.current"; then
        has_cur=1
        printf 'ram_current %s\n' "$((cur + swapped_cur))"
    fi
    if read -r peak 2>/dev/null < "$group/memory.peak"; then
        sim=$((cur + swapped_cur))
        if [ "$has_cur" = 1 ] && [ "$sim" -gt "$peak" ]; then
            peak=$sim
        fi
        printf 'ram_peak %s\n' "$peak"
    fi
    while read -r field value; do
        if [ "$field" = oom ]; then
            printf 'oom_local %s\n' "$value"
            break
        fi
    done 2>/dev/null < "$group/memory.events.local"
    while read -r field value; do
        if [ "$field" = oom_kill ]; then
            printf 'oom_kill %s\n' "$value"
            break
        fi
    done 2>/dev/null < "$group/memory.events"
    if read -r value 2>/dev/null < "$group/memory.max"; then
        case "$value" in
            *[!0-9]*|'') ;;
            *) printf 'memory_max %s\n' "$value" ;;
        esac
    fi
    if [ -r "$group/io.stat" ]; then
        has_io=0
        rb=0
        wb=0
        ro=0
        wo=0
        while read -r _dev rest; do
            for tok in $rest; do
                case "$tok" in
                    rbytes=*)
                        v=${tok#rbytes=}
                        case "$v" in *[!0-9]*|'') ;; *) rb=$((rb + v)); has_io=1 ;; esac
                        ;;
                    wbytes=*)
                        v=${tok#wbytes=}
                        case "$v" in *[!0-9]*|'') ;; *) wb=$((wb + v)); has_io=1 ;; esac
                        ;;
                    rios=*)
                        v=${tok#rios=}
                        case "$v" in *[!0-9]*|'') ;; *) ro=$((ro + v)); has_io=1 ;; esac
                        ;;
                    wios=*)
                        v=${tok#wios=}
                        case "$v" in *[!0-9]*|'') ;; *) wo=$((wo + v)); has_io=1 ;; esac
                        ;;
                esac
            done
        done 2>/dev/null < "$group/io.stat"
        if [ "$has_io" = 1 ]; then
            printf 'io_read_bytes %s\nio_written_bytes %s\nio_read_ops %s\nio_write_ops %s\n' "$rb" "$wb" "$ro" "$wo"
        fi
    fi
    if [ -r "$group/io.pressure" ]; then
        while read -r kind _a _b _c total; do
            case "$total" in
                total=*)
                    v=${total#total=}
                    case "$v" in
                        *[!0-9]*|'') ;;
                        *)
                            if [ "$kind" = some ]; then
                                printf 'io_some_ms %s\n' "$((v / 1000))"
                            elif [ "$kind" = full ]; then
                                printf 'io_full_ms %s\n' "$((v / 1000))"
                            fi
                            ;;
                    esac
                    ;;
            esac
        done 2>/dev/null < "$group/io.pressure"
    fi
} > "$1"
)sh";

// Stages validated diagnostic inputs into `<job>/diagnostic-inputs` (0500, files 0400) and
// `<job>/diagnostic-scratch` (0700 on local disk-backed fs; rejects tmpfs/ramfs/FUSE).
constexpr auto stageDiagnosticInputsScript = R"py(import ctypes, hashlib, json, os, re, shutil, stat, struct, sys

MAX_FILES = 16
MAX_BYTES = 8000000
MANIFEST_MAX_BYTES = 65536
DISALLOWED_FS = (0x01021994, 0x858458f6, 0x65735546)

def fail(msg):
    print(msg, file=sys.stderr)
    raise SystemExit(1)

def read_exact(stream, count):
    buf = bytearray()
    while len(buf) < count:
        chunk = stream.read(count - len(buf))
        if not chunk:
            raise ValueError("Diagnostic inputs stream ended unexpectedly.")
        buf.extend(chunk)
    return bytes(buf)

def check_disk_fs(fd):
    buf = (ctypes.c_long * 64)()
    libc = ctypes.CDLL(None, use_errno=True)
    if libc.fstatfs(fd, ctypes.byref(buf)) != 0:
        raise OSError(ctypes.get_errno(), "inspect diagnostic scratch filesystem")
    if (buf[0] & 0xffffffff) in DISALLOWED_FS:
        raise ValueError("Diagnostic scratch requires a local disk-backed filesystem, not tmpfs, ramfs or FUSE.")

def validate_manifest(doc):
    if (not isinstance(doc, dict) or set(doc) != {"schema", "files"}
            or type(doc["schema"]) is not int or doc["schema"] != 1
            or not isinstance(doc["files"], list) or not 1 <= len(doc["files"]) <= MAX_FILES):
        raise ValueError("Diagnostic inputs require a version 1 manifest with 1 to 16 files.")
    names = set()
    total = 0
    for item in doc["files"]:
        if not isinstance(item, dict) or set(item) != {"name", "source", "size_bytes", "sha256"}:
            raise ValueError("Malformed diagnostic input manifest entry.")
        name, source = item["name"], item["source"]
        if (not isinstance(name, str) or re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9._-]{0,127}", name) is None
                or name == "manifest.json" or name in names):
            raise ValueError("Diagnostic input names must be unique flat filenames; manifest.json is reserved.")
        if (not isinstance(source, str) or len(source.encode("utf-8")) > 512 or "\x00" in source
                or any(part in ("", ".", "..") for part in source.split("/"))):
            raise ValueError("Diagnostic input sources must be paths below this chat workspace.")
        size = item["size_bytes"]
        digest = item["sha256"]
        if (type(size) is not int or not 0 <= size <= MAX_BYTES
                or not isinstance(digest, str) or re.fullmatch(r"[0-9a-f]{64}", digest) is None):
            raise ValueError("Diagnostic input sizes and SHA256 hashes must be explicit and bounded.")
        names.add(name)
        total += size
    if total > MAX_BYTES:
        raise ValueError("Diagnostic inputs exceed the 8,000,000 byte aggregate limit.")
    return {"schema": 1, "files": [dict(item) for item in doc["files"]]}

def write_file_at(dir_fd, name, data):
    fd = os.open(name, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW | os.O_CLOEXEC, 0o400, dir_fd=dir_fd)
    try:
        view = memoryview(data)
        while view:
            written = os.write(fd, view)
            if written <= 0:
                raise OSError("short write staging diagnostic input")
            view = view[written:]
        os.fchmod(fd, 0o400)
        st = os.fstat(fd)
        if not stat.S_ISREG(st.st_mode) or st.st_nlink != 1 or st.st_uid != os.geteuid() or st.st_size != len(data):
            raise ValueError("Staged diagnostic input did not verify as an owned regular file.")
    finally:
        os.close(fd)

job_dir = sys.argv[1]
inputs_path = os.path.join(job_dir, "diagnostic-inputs")
scratch_path = os.path.join(job_dir, "diagnostic-scratch")

def cleanup_partial():
    for path in (inputs_path, scratch_path):
        if os.path.lexists(path):
            try:
                if os.path.isdir(path) and not os.path.islink(path):
                    os.chmod(path, 0o700)
                    for root_dir, dirs, files in os.walk(path, followlinks=False):
                        os.chmod(root_dir, 0o700)
                        for d in dirs:
                            dp = os.path.join(root_dir, d)
                            if not os.path.islink(dp):
                                os.chmod(dp, 0o700)
                shutil.rmtree(path, ignore_errors=True)
            except OSError:
                pass

job_fd = -1
ifd = -1
sfd = -1
try:
    job_fd = os.open(job_dir, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | os.O_CLOEXEC)
    os.mkdir("diagnostic-scratch", 0o700, dir_fd=job_fd)
    sfd = os.open("diagnostic-scratch", os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | os.O_CLOEXEC, dir_fd=job_fd)
    os.fchmod(sfd, 0o700)
    sst = os.fstat(sfd)
    if not stat.S_ISDIR(sst.st_mode) or sst.st_uid != os.geteuid() or (sst.st_mode & 0o777) != 0o700:
        raise ValueError("Diagnostic scratch must be an owned private 0700 directory.")
    check_disk_fs(sfd)

    stdin = sys.stdin.buffer
    header = read_exact(stdin, 4)
    manifest_len = struct.unpack(">I", header)[0]
    if not 1 <= manifest_len <= MANIFEST_MAX_BYTES:
        raise ValueError("Diagnostic input manifest size is out of bounds.")
    manifest_raw = read_exact(stdin, manifest_len)
    manifest = validate_manifest(json.loads(manifest_raw.decode("utf-8")))
    canonical_manifest = json.dumps(manifest, sort_keys=True, separators=(",", ":"), ensure_ascii=False).encode("utf-8")
    if len(canonical_manifest) > MANIFEST_MAX_BYTES:
        raise ValueError("Diagnostic input manifest exceeds the 65,536 byte limit.")

    os.mkdir("diagnostic-inputs", 0o700, dir_fd=job_fd)
    ifd = os.open("diagnostic-inputs", os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | os.O_CLOEXEC, dir_fd=job_fd)
    for item in manifest["files"]:
        data = read_exact(stdin, item["size_bytes"])
        if hashlib.sha256(data).hexdigest() != item["sha256"]:
            raise ValueError("Diagnostic input " + item["name"] + " failed SHA-256 verification while staging.")
        write_file_at(ifd, item["name"], data)
    if stdin.read(1):
        raise ValueError("Unexpected trailing bytes after diagnostic inputs payload.")
    write_file_at(ifd, "manifest.json", canonical_manifest)
    os.fchmod(ifd, 0o500)
except Exception as exc:
    for fd in (ifd, sfd, job_fd):
        if fd >= 0:
            try:
                os.close(fd)
            except OSError:
                pass
    ifd = sfd = job_fd = -1
    cleanup_partial()
    fail("Could not stage diagnostic inputs: " + str(exc))
finally:
    for fd in (ifd, sfd, job_fd):
        if fd >= 0:
            try:
                os.close(fd)
            except OSError:
                pass
)py";

// In-sandbox fail-closed preflight for `diagnostic_inputs`; must contain no single quotes or `$`
// so it embeds cleanly in `jobCommandScript`.
#define SDS_DIAGNOSTIC_INPUTS_PREFLIGHT_SCRIPT R"py(import ctypes, hashlib, json, os, re, stat, sys
MAX_FILES = 16
MAX_BYTES = 8000000
MANIFEST_MAX_BYTES = 65536
INPUTS_PATH = "/tmp/seeddesk-diagnostic-inputs"
SCRATCH_PATH = "/tmp/seeddesk-diagnostic-scratch"
DISALLOWED_FS = (0x01021994, 0x858458f6, 0x65735546)
def fail(msg):
    print("Diagnostic inputs check failed before execution: " + msg, file=sys.stderr)
    raise SystemExit(1)
expected_sha = sys.argv[1] if len(sys.argv) > 1 else ""
if re.fullmatch(r"[0-9a-f]{64}", expected_sha) is None:
    fail("expected manifest SHA-256 is missing or malformed.")
inputs_env = os.environ.get("SEEDDESK_DIAGNOSTIC_INPUTS", "")
scratch_env = os.environ.get("SEEDDESK_DIAGNOSTIC_SCRATCH", "")
if inputs_env != INPUTS_PATH:
    fail("SEEDDESK_DIAGNOSTIC_INPUTS is missing or unexpected (" + repr(inputs_env) + ").")
if scratch_env != SCRATCH_PATH:
    fail("SEEDDESK_DIAGNOSTIC_SCRATCH is missing or unexpected (" + repr(scratch_env) + ").")
def read_at(dir_fd, name, maximum):
    try:
        fd = os.open(name, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK | os.O_CLOEXEC, dir_fd=dir_fd)
    except OSError as exc:
        fail("required diagnostic input " + name + " is missing or unreadable: " + str(exc))
    with os.fdopen(fd, "rb") as stream:
        st = os.fstat(stream.fileno())
        if not stat.S_ISREG(st.st_mode) or st.st_nlink != 1 or st.st_uid != os.geteuid() or st.st_size > maximum:
            fail("diagnostic input " + name + " is not an owned bounded regular file without hardlinks.")
        data = stream.read(maximum + 1)
        if len(data) > maximum or len(data) != st.st_size:
            fail("diagnostic input " + name + " size changed or exceeded limit while verifying.")
        return data
ifd = -1
sfd = -1
try:
    try:
        ifd = os.open(inputs_env, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | os.O_CLOEXEC)
    except OSError as exc:
        fail("diagnostic inputs directory " + inputs_env + " is missing: " + str(exc))
    ist = os.fstat(ifd)
    if ist.st_uid != os.geteuid():
        fail("diagnostic inputs directory is not owned by the active account.")
    if (os.fstatvfs(ifd).f_flag & os.ST_RDONLY) == 0:
        fail("diagnostic inputs directory " + inputs_env + " is not mounted read-only.")
    try:
        sfd = os.open(scratch_env, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | os.O_CLOEXEC)
    except OSError as exc:
        fail("diagnostic scratch directory " + scratch_env + " is missing: " + str(exc))
    sst = os.fstat(sfd)
    if sst.st_uid != os.geteuid() or (sst.st_mode & 0o777) != 0o700:
        fail("diagnostic scratch directory must be an owned private 0700 directory.")
    if (os.fstatvfs(sfd).f_flag & os.ST_RDONLY) != 0 or not os.access(scratch_env, os.W_OK | os.X_OK):
        fail("diagnostic scratch directory " + scratch_env + " is not writable.")
    fsbuf = (ctypes.c_long * 64)()
    libc = ctypes.CDLL(None, use_errno=True)
    if libc.fstatfs(sfd, ctypes.byref(fsbuf)) != 0:
        fail("could not inspect diagnostic scratch filesystem.")
    if (fsbuf[0] & 0xffffffff) in DISALLOWED_FS:
        fail("diagnostic scratch requires a local disk-backed filesystem, not tmpfs, ramfs or FUSE.")
    manifest_raw = read_at(ifd, "manifest.json", MANIFEST_MAX_BYTES)
    try:
        doc = json.loads(manifest_raw.decode("utf-8"))
    except (UnicodeDecodeError, ValueError) as exc:
        fail("manifest.json is invalid JSON: " + str(exc))
    if (not isinstance(doc, dict) or set(doc) != {"schema", "files"}
            or type(doc["schema"]) is not int or doc["schema"] != 1
            or not isinstance(doc["files"], list) or not 1 <= len(doc["files"]) <= MAX_FILES):
        fail("manifest.json failed schema validation.")
    names = set()
    total = 0
    for item in doc["files"]:
        if not isinstance(item, dict) or set(item) != {"name", "source", "size_bytes", "sha256"}:
            fail("manifest.json contains a malformed file entry.")
        name, source, size, digest = item["name"], item["source"], item["size_bytes"], item["sha256"]
        if (not isinstance(name, str) or re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9._-]{0,127}", name) is None
                or name == "manifest.json" or name in names):
            fail("manifest.json contains an invalid or duplicate filename.")
        if (not isinstance(source, str) or len(source.encode("utf-8")) > 512 or "\x00" in source
                or any(part in ("", ".", "..") for part in source.split("/"))):
            fail("manifest.json contains an invalid source path.")
        if (type(size) is not int or not 0 <= size <= MAX_BYTES
                or not isinstance(digest, str) or re.fullmatch(r"[0-9a-f]{64}", digest) is None):
            fail("manifest.json contains an invalid size or SHA-256.")
        names.add(name)
        total += size
    if total > MAX_BYTES:
        fail("manifest.json exceeds the aggregate size limit.")
    canonical = json.dumps({"schema": 1, "files": [dict(item) for item in doc["files"]]},
                           sort_keys=True, separators=(",", ":"), ensure_ascii=False).encode("utf-8")
    if hashlib.sha256(canonical).hexdigest() != expected_sha:
        fail("manifest.json SHA-256 does not match the accepted request manifest.")
    actual_entries = set(os.listdir(ifd))
    expected_entries = {"manifest.json"} | names
    if actual_entries != expected_entries:
        fail("diagnostic inputs directory entries do not match manifest.json.")
    for item in doc["files"]:
        data = read_at(ifd, item["name"], item["size_bytes"])
        if len(data) != item["size_bytes"] or hashlib.sha256(data).hexdigest() != item["sha256"]:
            fail("diagnostic input " + item["name"] + " failed size/SHA-256 verification.")
finally:
    for fd in (ifd, sfd):
        if fd >= 0:
            try:
                os.close(fd)
            except OSError:
                pass
)py"

constexpr auto diagnosticInputsPreflightScript = SDS_DIAGNOSTIC_INPUTS_PREFLIGHT_SCRIPT;

// Runs `$1` in sandbox, recording status in `$2` (verifying `$3` diagnostic inputs before `$1` if
// set). Soft limits match JOB_WORLD_LIMITS (scripts/test_job_runner.py: nofile=1024, core=0,
// stack=8 MiB). If disk-full prevents recording exit status, emits status 78 and "SeedDesk host
// unusable: " (scripts/host_storage.py) so the gate leaves the job unjudged.
constexpr auto jobCommandScript = R"sh(
printf 'started\n' > "$2/started" || exit 1
ulimit -S -n 1024 && ulimit -S -c 0 && ulimit -S -s 8192 || exit 1
if [ "$#" -ge 3 ] && [ -n "$3" ]; then
    if /usr/bin/python3 -I -c ')sh" SDS_DIAGNOSTIC_INPUTS_PREFLIGHT_SCRIPT R"sh(' "$3"; then
        /usr/bin/bash -c "$1"
        status=$?
    else
        status=1
    fi
else
    /usr/bin/bash -c "$1"
    status=$?
fi
if ! failure=$({ printf '%s\n' "$status" > "$2/exit-status"; } 2>&1); then
    printf '%s\n' "$failure" >&2
    case "$failure" in
        *'No space left on device'*|*'Disk quota exceeded'*)
            printf 'SeedDesk host unusable: the job finished with status %s, but its machine had no disk space left to record it\n' "$status" >&2
            exit 78
            ;;
    esac
    exit 1
fi
exit "$status"
)sh";
#undef SDS_DIAGNOSTIC_INPUTS_PREFLIGHT_SCRIPT

// Sets up per-test memory cgroup delegation (Delegate=memory + DelegateSubgroup=main) and
// bind-mounts SEEDDESK_TEST_JOB_CGROUP writable so rust_test_runtime.py / checkpoint_unittest.py
// can enforce 2 GiB/test. Avoids ${...} because systemd expands ${VAR} in ExecStart.
constexpr auto delegatedCgroupWrapper = R"sh(
set -u
checkout=$1; job_cmd=$2; cmd=$3; ctrl=$4; diag_sha=$5; shift 5
job_cg=
if IFS=: read -r _h _c grp < /proc/self/cgroup 2>/dev/null; then
    case "$grp" in
        /*/main)
            cand="/sys/fs/cgroup$(dirname "$grp")"
            (printf '+memory\n' > "$cand/cgroup.subtree_control") 2>/dev/null || :
            if [ -d "$cand" ] && [ -w "$cand" ] && [ -w "$cand/cgroup.procs" ] &&
               grep -qw memory "$cand/cgroup.subtree_control" 2>/dev/null; then
                job_cg=$cand
            fi
            ;;
    esac
fi
if [ -n "$job_cg" ]; then
    exec /usr/bin/bwrap "$@" --bind "$job_cg" "$job_cg" --setenv SEEDDESK_TEST_JOB_CGROUP "$job_cg" \
        --chdir "$checkout" -- /usr/bin/bash -c "$job_cmd" sds-job "$cmd" "$ctrl" "$diag_sha"
fi
exec /usr/bin/bwrap "$@" --chdir "$checkout" -- /usr/bin/bash -c "$job_cmd" sds-job "$cmd" "$ctrl" "$diag_sha"
)sh";

// Holds the F_OFD_SETLK write lock on byte 0 plus big-endian length-prefixed {"lease":"<token>"}
// required by crates/seeddesk-test-seal/src/admission.rs (F_OFD_GETLK). Inline Python because
// util-linux flock lacks --fcntl before 2.40.
constexpr auto leaseHolder =
    "import fcntl,os,struct,subprocess,sys; f=os.open(sys.argv[1],os.O_RDWR|os.O_CREAT|os.O_EXCL|os.O_CLOEXEC,0o600); "
    "fcntl.fcntl(f,fcntl.F_OFD_SETLK,struct.pack('hhqqi',fcntl.F_WRLCK,0,0,1,0)); "
    "p=('{\"lease\":\"'+sys.argv[2]+'\"}').encode(); os.pwrite(f,b'\\0'+len(p).to_bytes(4,'big')+p,0); "
    "r=subprocess.call(sys.argv[3:]); sys.exit(r if r>=0 else 128-r)";

// Confines itself with Landlock so that it and everything it starts connect only to abstract Unix sockets their own
// processes created, then becomes the command that follows it, keeping the process id. It is Python because it runs
// on gate runner servers, which hold no SeedDesk binary, and no standard command on Ubuntu 24.04 makes these system
// calls: 444 and 446 are landlock_create_ruleset and landlock_restrict_self on x86_64 and aarch64 alike, the
// 24-byte attribute handles no file or network access and asks only for LANDLOCK_SCOPE_ABSTRACT_UNIX_SOCKET, and 38
// is PR_SET_NO_NEW_PRIVS. Below Landlock ABI 6 (Linux 6.12), or where Landlock is off, it changes nothing. A kernel
// that offers the scope and then refuses it is the machine's condition, reported as in jobCommandScript. It holds no
// `$`, which systemd would expand in ExecStart.
constexpr auto jobAbstractSocketScope =
    R"py(import ctypes,os,struct,sys
l=ctypes.CDLL(None,use_errno=True)
v=l.syscall(444,None,ctypes.c_size_t(0),ctypes.c_uint32(1))
if v>=6:
    a=struct.pack("QQQ",0,0,1)
    f=l.syscall(444,a,ctypes.c_size_t(24),ctypes.c_uint32(0))
    if f<0 or l.prctl(38,1,0,0,0)!=0 or l.syscall(446,f,ctypes.c_uint32(0))!=0:
        print("SeedDesk host unusable: this machine's kernel offers Landlock ABI "+str(v)+" but refused to confine the job (errno "+str(ctypes.get_errno())+")",file=sys.stderr); sys.exit(78)
    os.close(f)
os.execv(sys.argv[1],sys.argv[1:])
)py";

// A child process with its standard input, output and error output as pipes, in a process group of its
// own, so that the service's own signals do not reach it.
struct Child
{
    pid_t pid = -1;
    int input = -1;
    int output = -1;
    int errors = -1;
};

// Duplicates a held folder's descriptor to a number of at least 10, so that handing it to a child as its
// descriptor 3 can never close or replace one of the descriptors the child is given before it.
int heldFolderForChild(int heldFolder)
{
    if (heldFolder < 0) {
        return -1;
    }
    const int copy = fcntl(heldFolder, F_DUPFD_CLOEXEC, 10);
    if (copy < 0) {
        throw std::system_error(errno, std::generic_category(), "Cannot hand a held folder to a sandbox");
    }
    return copy;
}

Child spawnPiped(std::vector<std::string> arguments, int heldFolder = -1, char* const* environment = environ)
{
    std::vector<char*> argv;
    for (auto& argument : arguments) {
        argv.push_back(argument.data());
    }
    argv.push_back(nullptr);
    int toChild[2];
    int fromChild[2];
    int errorsFromChild[2];
    if (pipe2(toChild, O_CLOEXEC) != 0) {
        throw std::system_error(errno, std::generic_category(), "Cannot create a pipe");
    }
    if (pipe2(fromChild, O_CLOEXEC) != 0) {
        close(toChild[0]);
        close(toChild[1]);
        throw std::system_error(errno, std::generic_category(), "Cannot create a pipe");
    }
    if (pipe2(errorsFromChild, O_CLOEXEC) != 0) {
        for (const int fd : {toChild[0], toChild[1], fromChild[0], fromChild[1]}) {
            close(fd);
        }
        throw std::system_error(errno, std::generic_category(), "Cannot create a pipe");
    }
    int held = -1;
    try {
        held = heldFolderForChild(heldFolder);
    } catch (...) {
        for (const int fd : {toChild[0], toChild[1], fromChild[0], fromChild[1], errorsFromChild[0],
                             errorsFromChild[1]}) {
            close(fd);
        }
        throw;
    }
    posix_spawn_file_actions_t actions;
    posix_spawn_file_actions_init(&actions);
    posix_spawn_file_actions_adddup2(&actions, toChild[0], STDIN_FILENO);
    posix_spawn_file_actions_adddup2(&actions, fromChild[1], STDOUT_FILENO);
    posix_spawn_file_actions_adddup2(&actions, errorsFromChild[1], STDERR_FILENO);
    if (held >= 0) {
        posix_spawn_file_actions_adddup2(&actions, held, 3);
    }
    posix_spawnattr_t attributes;
    posix_spawnattr_init(&attributes);
    posix_spawnattr_setflags(&attributes, POSIX_SPAWN_SETPGROUP);
    posix_spawnattr_setpgroup(&attributes, 0);
    Child child;
    const int error = posix_spawnp(&child.pid, argv.front(), &actions, &attributes, argv.data(), environment);
    posix_spawn_file_actions_destroy(&actions);
    posix_spawnattr_destroy(&attributes);
    if (held >= 0) {
        close(held);
    }
    close(toChild[0]);
    close(fromChild[1]);
    close(errorsFromChild[1]);
    if (error != 0) {
        close(toChild[1]);
        close(fromChild[0]);
        close(errorsFromChild[0]);
        throw std::runtime_error("Could not run " + arguments.front() + ": " + std::strerror(error));
    }
    child.input = toChild[1];
    child.output = fromChild[0];
    child.errors = errorsFromChild[0];
    return child;
}

bool writeAll(int fd, std::string_view text)
{
    while (!text.empty()) {
        const auto written = write(fd, text.data(), text.size());
        if (written < 0) {
            if (errno == EINTR) {
                continue;
            }
            return false;
        }
        text.remove_prefix(static_cast<std::size_t>(written));
    }
    return true;
}

std::string readAll(int fd)
{
    std::string text;
    std::array<char, 65536> buffer;
    while (true) {
        const auto count = read(fd, buffer.data(), buffer.size());
        if (count < 0 && errno == EINTR) {
            continue;
        }
        if (count <= 0) {
            return text;
        }
        text.append(buffer.data(), static_cast<std::size_t>(count));
    }
}

int waitFor(pid_t pid)
{
    int status;
    while (waitpid(pid, &status, 0) == -1) {
        if (errno != EINTR) {
            return 1;
        }
    }
    return WIFEXITED(status) ? WEXITSTATUS(status) : 128 + WTERMSIG(status);
}

void interruptExecution(int)
{
    executionInterrupted.store(true, std::memory_order_relaxed);
}

}

static_assert(std::atomic<bool>::is_always_lock_free);
std::atomic<bool> executionInterrupted{false};

ExecutionSignals::ExecutionSignals()
    : previousInt(std::signal(SIGINT, interruptExecution)),
      previousTerm(std::signal(SIGTERM, interruptExecution)),
      // A closed terminal sends SIGHUP to a service running in its foreground. Without a handler the process
      // would end at once and leave its runs' units and its CPU slice running.
      previousHup(std::signal(SIGHUP, interruptExecution))
{
}

ExecutionSignals::~ExecutionSignals()
{
    if (previousHup != SIG_ERR) {
        std::signal(SIGHUP, previousHup);
    }
    if (previousInt != SIG_ERR) {
        std::signal(SIGINT, previousInt);
    }
    if (previousTerm != SIG_ERR) {
        std::signal(SIGTERM, previousTerm);
    }
}

std::string lastLine(const std::string& text)
{
    const auto end = text.find_last_not_of('\n');
    if (end == std::string::npos) {
        return "no output";
    }
    const auto start = text.rfind('\n', end);
    const auto first = start == std::string::npos ? 0 : start + 1;
    return text.substr(first, end - first + 1);
}

std::string CommandOutput::said() const
{
    return lastLine(errors.find_first_not_of('\n') != std::string::npos ? errors : text);
}

std::string withoutNewline(std::string text)
{
    while (!text.empty() && text.back() == '\n') {
        text.pop_back();
    }
    return text;
}

int runLocalProcess(std::vector<std::string> arguments, const std::filesystem::path& log)
{
    std::vector<char*> argv;
    argv.reserve(arguments.size() + 1);
    for (auto& argument : arguments) {
        argv.push_back(argument.data());
    }
    argv.push_back(nullptr);

    const auto check = [&](int error) {
        if (error != 0) {
            throw std::runtime_error("Could not run " + arguments.front() + ": " + std::strerror(error));
        }
    };
    posix_spawn_file_actions_t actions;
    check(posix_spawn_file_actions_init(&actions));
    const auto destroyActions = [](posix_spawn_file_actions_t* value) { posix_spawn_file_actions_destroy(value); };
    const std::unique_ptr<posix_spawn_file_actions_t, decltype(destroyActions)> scopedActions(&actions, destroyActions);
    check(posix_spawn_file_actions_addopen(&actions, STDIN_FILENO, "/dev/null", O_RDONLY, 0));
    check(posix_spawn_file_actions_addopen(&actions, STDOUT_FILENO, log.c_str(), O_WRONLY | O_CREAT | O_APPEND, 0600));
    check(posix_spawn_file_actions_adddup2(&actions, STDOUT_FILENO, STDERR_FILENO));
    posix_spawnattr_t attributes;
    check(posix_spawnattr_init(&attributes));
    const auto destroyAttributes = [](posix_spawnattr_t* value) { posix_spawnattr_destroy(value); };
    const std::unique_ptr<posix_spawnattr_t, decltype(destroyAttributes)> scopedAttributes(&attributes, destroyAttributes);
    // The scheduler handles interruption and stops its units through systemd.
    check(posix_spawnattr_setflags(&attributes, POSIX_SPAWN_SETPGROUP));
    check(posix_spawnattr_setpgroup(&attributes, 0));
    pid_t pid;
    check(posix_spawnp(&pid, argv.front(), &actions, &attributes, argv.data(), environ));

    int status;
    while (waitpid(pid, &status, 0) == -1) {
        if (errno != EINTR) {
            check(errno);
        }
    }
    return WIFEXITED(status) ? WEXITSTATUS(status) : 128 + WTERMSIG(status);
}

namespace {

struct TimeLimitTestOverrides
{
    std::mutex mutex;
    std::chrono::milliseconds treeGit = treeGitLimit;
    std::chrono::milliseconds workspacePreparation = workspacePreparationLimit;
};

TimeLimitTestOverrides& timeLimitTestOverrides()
{
    static TimeLimitTestOverrides state;
    return state;
}

std::chrono::milliseconds currentTreeGitLimit()
{
    auto& state = timeLimitTestOverrides();
    const std::lock_guard lock(state.mutex);
    return state.treeGit;
}

std::chrono::milliseconds currentWorkspacePreparationLimit()
{
    auto& state = timeLimitTestOverrides();
    const std::lock_guard lock(state.mutex);
    return state.workspacePreparation;
}

}

ScopedTreeGitLimitForTest::ScopedTreeGitLimitForTest(std::chrono::milliseconds limit)
{
    auto& state = timeLimitTestOverrides();
    const std::lock_guard lock(state.mutex);
    previous = std::exchange(state.treeGit, limit);
}

ScopedTreeGitLimitForTest::~ScopedTreeGitLimitForTest()
{
    auto& state = timeLimitTestOverrides();
    const std::lock_guard lock(state.mutex);
    state.treeGit = previous;
}

ScopedWorkspacePreparationLimitForTest::ScopedWorkspacePreparationLimitForTest(std::chrono::milliseconds limit)
{
    auto& state = timeLimitTestOverrides();
    const std::lock_guard lock(state.mutex);
    previous = std::exchange(state.workspacePreparation, limit);
}

ScopedWorkspacePreparationLimitForTest::~ScopedWorkspacePreparationLimitForTest()
{
    auto& state = timeLimitTestOverrides();
    const std::lock_guard lock(state.mutex);
    state.workspacePreparation = previous;
}

LimitedWait::LimitedWait(pid_t childPid, std::optional<std::chrono::milliseconds> limit) noexcept : pid(childPid)
{
    if (pid <= 0 || !limit) {
        return;
    }
    deadline = Clock::now() + *limit;
    pidfd = static_cast<int>(::syscall(SYS_pidfd_open, pid, 0));
    if (pidfd < 0) {
        endGroup(CommandEndedBy::NoFileDescriptor);
    }
}

LimitedWait::~LimitedWait()
{
    if (pidfd >= 0) {
        ::close(pidfd);
        pidfd = -1;
    }
}

void LimitedWait::endGroup(CommandEndedBy reason) noexcept
{
    if (ended != CommandEndedBy::Itself) {
        return;
    }
    ended = reason;
    if (pid > 0) {
        ::kill(-pid, SIGKILL);
        ::kill(pid, SIGKILL);
    }
}

int LimitedWait::wait(pollfd* fds, nfds_t count)
{
    while (true) {
        int timeoutMs = -1;
        if (deadline && ended == CommandEndedBy::Itself) {
            const auto now = Clock::now();
            if (now >= *deadline) {
                endGroup(CommandEndedBy::TimeLimit);
            } else {
                const auto remaining =
                    std::chrono::duration_cast<std::chrono::milliseconds>(*deadline - now).count();
                timeoutMs = static_cast<int>(std::clamp<long long>(remaining, 1, 1000));
            }
        }
        const int ready = ::poll(fds, count, timeoutMs);
        if (ready > 0) {
            return ready;
        }
        if (ready == 0) {
            if (deadline && ended == CommandEndedBy::Itself) {
                if (Clock::now() >= *deadline) {
                    endGroup(CommandEndedBy::TimeLimit);
                } else if (executionInterrupted.load(std::memory_order_relaxed)) {
                    endGroup(CommandEndedBy::ServiceStopping);
                }
            }
            continue;
        }
        if (errno == EINTR) {
            continue;
        }
        return ready;
    }
}

CommandOutput runLocal(const std::vector<std::string>& arguments, const std::string& input, int heldFolder,
                       const std::vector<std::string>* environment, std::optional<std::chrono::milliseconds> limit)
{
    std::vector<char*> envp;
    if (environment != nullptr) {
        envp.reserve(environment->size() + 1);
        for (const auto& entry : *environment) {
            envp.push_back(const_cast<char*>(entry.c_str()));
        }
        envp.push_back(nullptr);
    }
    // Started from the thread that waits for it below: a sandbox's --die-with-parent follows the thread that started
    // it, not the process.
    auto child = spawnPiped(arguments, heldFolder, environment != nullptr ? envp.data() : environ);
    LimitedWait limiter(child.pid, limit);
    CommandOutput output;
    // Write stdin on a dedicated thread while concurrently draining stdout and stderr so commands
    // that emit output before finishing stdin (such as `tar -T - -cf -` or `cat` with >64 KiB) never deadlock.
    std::thread writer;
    if (input.empty()) {
        close(child.input);
    } else {
        writer = std::thread([fd = child.input, &input] {
            sigset_t pipeSignal;
            sigemptyset(&pipeSignal);
            sigaddset(&pipeSignal, SIGPIPE);
            pthread_sigmask(SIG_BLOCK, &pipeSignal, nullptr);
            writeAll(fd, input);
            close(fd);
        });
    }
    std::array<pollfd, 3> fds{{
        {child.output, POLLIN, 0},
        {child.errors, POLLIN, 0},
        {limiter.pidFd(), POLLIN, 0},
    }};
    std::array<char, 65536> buffer;
    const auto drainPipe = [&](pollfd& slot, std::string& dest) {
        if (slot.fd < 0 || slot.revents == 0) {
            return;
        }
        if ((slot.revents & POLLNVAL) != 0) {
            close(slot.fd);
            slot.fd = -1;
            return;
        }
        if ((slot.revents & (POLLIN | POLLHUP | POLLERR)) != 0) {
            const ssize_t count = read(slot.fd, buffer.data(), buffer.size());
            if (count > 0) {
                dest.append(buffer.data(), static_cast<std::size_t>(count));
            } else if (count == 0 || (errno != EINTR && errno != EAGAIN)) {
                close(slot.fd);
                slot.fd = -1;
            }
        }
    };
    while (fds[0].fd >= 0 || fds[1].fd >= 0 || fds[2].fd >= 0) {
        for (auto& slot : fds) {
            slot.revents = 0;
        }
        if (limiter.wait(fds.data(), fds.size()) < 0) {
            break;
        }
        drainPipe(fds[0], output.text);
        drainPipe(fds[1], output.errors);
        if (fds[2].fd >= 0 && fds[2].revents != 0) {
            fds[2].fd = -1;
        }
    }
    if (fds[0].fd >= 0) {
        close(fds[0].fd);
    }
    if (fds[1].fd >= 0) {
        close(fds[1].fd);
    }
    if (writer.joinable()) {
        writer.join();
    }
    output.status = waitFor(child.pid);
    output.endedBy = limiter.endedBy();
    return output;
}

SshConnections& SshConnections::instance()
{
    static SshConnections connections;
    return connections;
}

void SshConnections::setControlDirectory(std::filesystem::path directory)
{
    const std::lock_guard lock(mutex);
    controlDir = std::move(directory);
}

// The socket of one of the service's connections to a machine. Each connection gets a short, unique name so the
// socket path stays within sockaddr_un::sun_path even when runtime directories are deep, and a closing ssh never
// removes a newer connection's socket.
std::string SshConnections::controlPath(const std::string& address, std::uint64_t connection) const
{
    std::filesystem::path folder;
    {
        const std::lock_guard lock(mutex);
        folder = controlDir.empty() ? std::filesystem::path("/run/user/" + std::to_string(getuid())) / "sdscheduler"
                                    : controlDir;
    }
    const auto path = (folder / ("s-" + shortHash(address) + "-" + std::to_string(getpid()) + "-" +
                                 std::to_string(connection)))
                          .string();
    if (path.size() >= sizeof(sockaddr_un::sun_path)) {
        throw std::runtime_error("The SSH control socket path is too long: " + path);
    }
    return path;
}

std::vector<std::string> SshConnections::sshBase(const std::string& address, std::uint64_t connection) const
{
    // A broken connection is noticed within about 15 s.
    return {"ssh", "-T", "-o", "BatchMode=yes", "-o", "ForwardAgent=no", "-o", "LogLevel=ERROR",
            "-o", "ConnectTimeout=5", "-o", "ServerAliveInterval=5", "-o", "ServerAliveCountMax=3",
            "-o", "ControlPath=" + controlPath(address, connection)};
}

// The options of a command over one of the service's connections. It never opens a connection of its own: ssh would
// do that quietly when the shared one is gone, and the proxy that always fails stops it.
std::vector<std::string> SshConnections::sshOptions(const std::string& address, std::uint64_t connection) const
{
    auto options = sshBase(address, connection);
    options.insert(options.end(), {"-o", "ControlMaster=no", "-o", "ProxyCommand=false"});
    return options;
}

// Opens a connection without holding mutex so connect timeouts to unreachable machines do not block
// other commands; concurrent callers for the same machine wait on and share the single in-flight
// open attempt.
std::uint64_t SshConnections::acquire(const std::string& address)
{
    constexpr std::size_t kSoftMaxUsersPerConnection = 8;
    std::unique_lock lock(mutex);
    while (true) {
        auto& connections = machines[address];
        for (auto& [id, connection] : connections) {
            if (connection.open && !connection.full && connection.users < kSoftMaxUsersPerConnection) {
                ++connection.users;
                if (connection.users > 1) {
                    connection.sawMultipleUsers = true;
                }
                return id;
            }
        }
        if (const auto openIt = openings.find(address); openIt != openings.end() && openIt->second) {
            const auto attempt = openIt->second;
            opened.wait(lock, [&] { return attempt->done; });
            if (attempt->error) {
                std::rethrow_exception(attempt->error);
            }
            continue;
        }
        const auto id = nextId++;
        const auto epoch = machineEpoch[address];
        const auto attempt = std::make_shared<Opening>();
        openings[address] = attempt;
        lock.unlock();
        std::exception_ptr error;
        try {
            open(address, id);
        } catch (...) {
            error = std::current_exception();
        }
        lock.lock();
        attempt->error = error;
        attempt->done = true;
        if (const auto openIt = openings.find(address); openIt != openings.end() && openIt->second == attempt) {
            openings.erase(openIt);
        }
        if (!attempt->error) {
            const bool stillOpen = (machineEpoch[address] == epoch);
            machines[address][id] = {stillOpen, 1, false, false};
        }
        opened.notify_all();
        if (attempt->error) {
            std::rethrow_exception(attempt->error);
        }
        return id;
    }
}

void SshConnections::release(const std::string& address, std::uint64_t id) noexcept
{
    bool shouldClose = false;
    std::filesystem::path ctlDir;
    {
        const std::lock_guard lock(mutex);
        const auto machineIt = machines.find(address);
        if (machineIt == machines.end()) {
            return;
        }
        auto& connections = machineIt->second;
        const auto connIt = connections.find(id);
        if (connIt == connections.end()) {
            return;
        }
        auto& connection = connIt->second;
        if (connection.users > 0) {
            --connection.users;
        }
        connection.full = false;
        if (connection.users > 0) {
            return;
        }
        connection.sawMultipleUsers = false;
        constexpr std::size_t kMaxIdleConnections = 2;
        std::size_t otherOpenIdle = 0;
        for (const auto& entry : connections) {
            if (entry.first != id && entry.second.open && entry.second.users == 0) {
                ++otherOpenIdle;
            }
        }
        const bool allowPersist = nonPersistentMachines.count(address) == 0;
        if (connection.open && otherOpenIdle < kMaxIdleConnections && allowPersist) {
            return;
        }
        connections.erase(connIt);
        if (connections.empty()) {
            machines.erase(machineIt);
        }
        shouldClose = true;
        ctlDir = controlDir;
    }
    if (shouldClose) {
        close(address, id, std::move(ctlDir));
    }
}

// sshd refused a command on this connection: it is full until one of the commands that run there ends. Gives the
// refused command's place back without making the connection free again, and returns whether another connection
// may take the command: not if sshd refuses even a connection's lone command, whose place the caller releases.
bool SshConnections::refused(const std::string& address, std::uint64_t id)
{
    bool shouldClose = false;
    std::filesystem::path ctlDir;
    bool retry = false;
    {
        const std::lock_guard lock(mutex);
        const auto machineIt = machines.find(address);
        if (machineIt == machines.end()) {
            return false;
        }
        auto& connections = machineIt->second;
        const auto connIt = connections.find(id);
        if (connIt == connections.end()) {
            return false;
        }
        auto& connection = connIt->second;
        if (connection.users > 1) {
            --connection.users;
            connection.full = true;
            return true;
        }
        if (connection.users == 1 && connection.sawMultipleUsers) {
            // Peer commands that saturated MaxSessions already exited just before we re-acquired mutex.
            // Give our place back and retry once; clear sawMultipleUsers so a genuinely broken MaxSessions=0
            // server cannot loop forever.
            --connection.users;
            connection.sawMultipleUsers = false;
            connection.full = false;
            retry = true;
            const bool another = std::any_of(connections.begin(), connections.end(), [&](const auto& entry) {
                return entry.first != id && entry.second.open;
            });
            const bool allowPersist = nonPersistentMachines.count(address) == 0;
            if (!connection.open || another || !allowPersist) {
                connections.erase(connIt);
                if (connections.empty()) {
                    machines.erase(machineIt);
                }
                shouldClose = true;
                ctlDir = controlDir;
            }
        }
    }
    if (shouldClose) {
        close(address, id, std::move(ctlDir));
    }
    return retry;
}

// SSH failed on this connection: if the connection is gone, no command uses it again, and it is closed once the
// last one that did ends.
void SshConnections::failed(const std::string& address, std::uint64_t id)
{
    auto check = sshBase(address, id);
    check.insert(check.end(), {"-O", "check", "--", address});
    if (runLocal(check).status == 0) {
        return;
    }
    const std::lock_guard lock(mutex);
    const auto machineIt = machines.find(address);
    if (machineIt == machines.end()) {
        return;
    }
    const auto connIt = machineIt->second.find(id);
    if (connIt != machineIt->second.end()) {
        connIt->second.open = false;
    }
}

SshDiagnosis classifySshError(std::string_view stderrText, std::string_view alias)
{
    std::string lower;
    lower.reserve(stderrText.size());
    for (const unsigned char ch : stderrText) {
        lower.push_back(static_cast<char>(std::tolower(ch)));
    }
    const auto extractUrl = [](std::string_view text) -> std::string {
        const auto pos = text.find("https://");
        if (pos == std::string_view::npos) {
            return {};
        }
        std::size_t end = pos;
        while (end < text.size() && !std::isspace(static_cast<unsigned char>(text[end])) &&
               text[end] != '\'' && text[end] != '"' && text[end] != ')' && text[end] != '>') {
            ++end;
        }
        while (end > pos && (text[end - 1] == '.' || text[end - 1] == ',' || text[end - 1] == ';' ||
                             text[end - 1] == ':' || text[end - 1] == ']')) {
            --end;
        }
        return std::string(text.substr(pos, end - pos));
    };
    const bool tailscaleCheck =
        lower.find("tailscale ssh requires an additional check") != std::string::npos ||
        lower.find("tailscale ssh requires re-authentication") != std::string::npos ||
        lower.find("https://login.tailscale.com/") != std::string::npos ||
        (lower.find("tailscale ssh") != std::string::npos &&
         (lower.find("authenticate") != std::string::npos || lower.find("additional check") != std::string::npos));
    if (tailscaleCheck) {
        const auto url = extractUrl(stderrText);
        const std::string target = alias.empty() ? std::string("<server>") : std::string(alias);
        std::string msg = "Tailscale SSH requires browser login; run 'ssh " + target +
            "' once in a terminal to authenticate";
        if (!url.empty()) {
            msg += " (" + url + ")";
        }
        return {SshFailureKind::TailscaleNeedsLogin, std::move(msg), url};
    }
    if (lower.find("host key verification failed") != std::string::npos ||
        lower.find("remote host identification has changed") != std::string::npos) {
        return {SshFailureKind::HostKeyFailed,
                "SSH host key verification failed" +
                    (alias.empty() ? std::string{} : " for " + std::string(alias)) +
                    "; verify the key with 'ssh " + (alias.empty() ? std::string("<server>") : std::string(alias)) + "'",
                {}};
    }
    if (lower.find("permission denied") != std::string::npos ||
        lower.find("too many authentication failures") != std::string::npos) {
        return {SshFailureKind::AuthenticationFailed, lastLine(std::string(stderrText)), {}};
    }
    if (lower.find("connection timed out") != std::string::npos ||
        lower.find("connection refused") != std::string::npos ||
        lower.find("no route to host") != std::string::npos ||
        lower.find("could not resolve hostname") != std::string::npos ||
        lower.find("network is unreachable") != std::string::npos ||
        lower.find("operation timed out") != std::string::npos) {
        return {SshFailureKind::Unreachable, lastLine(std::string(stderrText)), {}};
    }
    return {SshFailureKind::Other, lastLine(std::string(stderrText)), {}};
}

void SshConnections::setPersistentAllowed(const std::string& address, bool allowed) noexcept
{
    const std::lock_guard lock(mutex);
    if (allowed) {
        nonPersistentMachines.erase(address);
    } else {
        nonPersistentMachines.insert(address);
    }
}

bool SshConnections::isPersistentAllowedForTest(const std::string& address) const noexcept
{
    const std::lock_guard lock(mutex);
    return nonPersistentMachines.count(address) == 0;
}

// Closes every idle connection to one machine and marks in-use connections closing so their last user
// closes and removes them safely in release(). Never invokes ssh -O exit while holding mutex.
void SshConnections::closeMachine(const std::string& address) noexcept
{
    std::vector<std::uint64_t> toClose;
    std::filesystem::path ctlDir;
    {
        const std::lock_guard lock(mutex);
        ++machineEpoch[address];
        ctlDir = controlDir;
        const auto found = machines.find(address);
        if (found != machines.end()) {
            auto& connections = found->second;
            for (auto it = connections.begin(); it != connections.end();) {
                it->second.open = false;
                if (it->second.users == 0) {
                    toClose.push_back(it->first);
                    it = connections.erase(it);
                } else {
                    ++it;
                }
            }
            if (connections.empty()) {
                machines.erase(found);
            }
        }
    }
    for (const auto id : toClose) {
        close(address, id, ctlDir);
    }
    clearRunnerHostFactsCache(address);
}

void SshConnections::closeAll() noexcept
{
    std::vector<std::pair<std::string, std::uint64_t>> toClose;
    std::filesystem::path ctlDir;
    {
        const std::lock_guard lock(mutex);
        ctlDir = controlDir;
        for (auto machineIt = machines.begin(); machineIt != machines.end();) {
            ++machineEpoch[machineIt->first];
            auto& connections = machineIt->second;
            for (auto connIt = connections.begin(); connIt != connections.end();) {
                connIt->second.open = false;
                if (connIt->second.users == 0) {
                    toClose.emplace_back(machineIt->first, connIt->first);
                    connIt = connections.erase(connIt);
                } else {
                    ++connIt;
                }
            }
            if (connections.empty()) {
                machineIt = machines.erase(machineIt);
            } else {
                ++machineIt;
            }
        }
    }
    for (const auto& [address, id] : toClose) {
        close(address, id, ctlDir);
    }
}

namespace {

std::optional<pid_t> parseControlSocketOwnerPid(std::string_view name, std::size_t prefixLength) noexcept
{
    const auto dash = name.find('-', prefixLength);
    if (dash == std::string_view::npos || dash == prefixLength) {
        return std::nullopt;
    }
    const auto pidPart = name.substr(prefixLength, dash - prefixLength);
    if (pidPart.size() > 10 || pidPart.find_first_not_of("0123456789") != std::string_view::npos) {
        return std::nullopt;
    }
    long long parsed = 0;
    const auto [end, ec] = std::from_chars(pidPart.data(), pidPart.data() + pidPart.size(), parsed);
    if (ec != std::errc{} || end != pidPart.data() + pidPart.size() || parsed <= 1) {
        return std::nullopt;
    }
    return static_cast<pid_t>(parsed);
}

bool isLiveOtherProcess(pid_t pid) noexcept
{
    if (pid <= 1 || pid == getpid()) {
        return false;
    }
    if (kill(pid, 0) != 0) {
        return errno == EPERM;
    }
    std::ifstream statFile("/proc/" + std::to_string(pid) + "/stat");
    std::string line;
    if (std::getline(statFile, line)) {
        const auto rparen = line.rfind(')');
        if (rparen != std::string::npos && rparen + 2 < line.size() && line[rparen + 2] == 'Z') {
            return false;
        }
    }
    return true;
}

}

// Closes the connections to a machine that a service before this one left open, and removes the error output of
// one it ended while opening. Never disturbs sockets owned by another currently live SDScheduler process.
void SshConnections::closeLeftovers(const std::string& address) const noexcept
{
    const std::array<std::string, 2> prefixes{"s-" + shortHash(address) + "-", "ssh-" + address + "-"};
    std::filesystem::path folder;
    try {
        folder = std::filesystem::path(controlPath(address, 0)).parent_path();
    } catch (const std::exception&) {
        return;
    }
    std::vector<std::filesystem::path> entries;
    std::error_code error;
    for (std::filesystem::directory_iterator entry(folder, error), end; !error && entry != end;
         entry.increment(error)) {
        entries.push_back(entry->path());
    }
    for (const auto& path : entries) {
        const auto name = path.filename().string();
        std::size_t prefixLength = 0;
        for (const auto& prefix : prefixes) {
            if (name.rfind(prefix, 0) == 0) {
                prefixLength = prefix.size();
                break;
            }
        }
        if (prefixLength == 0) {
            continue;
        }
        if (const auto ownerPid = parseControlSocketOwnerPid(name, prefixLength);
            ownerPid && isLiveOtherProcess(*ownerPid)) {
            continue;
        }
        if (name.size() > 7 && name.compare(name.size() - 7, 7, ".errors") == 0) {
            unlink(path.c_str());
            continue;
        }
        if (name.find_first_not_of("0123456789-", prefixLength) != std::string::npos) {
            continue;
        }
        try {
            std::vector<std::string> exit{"ssh", "-o", "ControlPath=" + path.string(), "-O", "exit", "--",
                                          address};
            runLocal(exit);
        } catch (const std::exception&) {
        }
        unlink(path.c_str());
    }
}

void SshConnections::open(const std::string& address, std::uint64_t id) const
{
    auto command = sshBase(address, id);
    command.insert(command.end(), {"-o", "ControlMaster=yes", "-o", "ControlPersist=yes", "-N", "-f", "--",
                                   address});
    // Redirect ssh -f stdout/stderr to a file so the backgrounded master does not hold pipes open;
    // watch it while opening to detect Tailscale SSH check-mode prompts immediately instead of
    // timing out.
    const auto errors = controlPath(address, id) + ".errors";
    std::vector<char*> argv;
    argv.reserve(command.size() + 1);
    for (auto& argument : command) {
        argv.push_back(argument.data());
    }
    argv.push_back(nullptr);

    posix_spawn_file_actions_t actions;
    posix_spawn_file_actions_init(&actions);
    const auto destroyActions = [](posix_spawn_file_actions_t* value) { posix_spawn_file_actions_destroy(value); };
    const std::unique_ptr<posix_spawn_file_actions_t, decltype(destroyActions)> scopedActions(&actions, destroyActions);
    posix_spawn_file_actions_addopen(&actions, STDIN_FILENO, "/dev/null", O_RDONLY, 0);
    posix_spawn_file_actions_addopen(&actions, STDOUT_FILENO, errors.c_str(), O_WRONLY | O_CREAT | O_TRUNC, 0600);
    posix_spawn_file_actions_adddup2(&actions, STDOUT_FILENO, STDERR_FILENO);

    posix_spawnattr_t attributes;
    posix_spawnattr_init(&attributes);
    const auto destroyAttributes = [](posix_spawnattr_t* value) { posix_spawnattr_destroy(value); };
    const std::unique_ptr<posix_spawnattr_t, decltype(destroyAttributes)> scopedAttributes(&attributes, destroyAttributes);
    posix_spawnattr_setflags(&attributes, POSIX_SPAWN_SETPGROUP);
    posix_spawnattr_setpgroup(&attributes, 0);

    pid_t pid = -1;
    if (const int err = posix_spawnp(&pid, argv.front(), &actions, &attributes, argv.data(), environ); err != 0) {
        unlink(errors.c_str());
        throw ConnectionLost("Could not start ssh for " + address + ": " + std::strerror(err),
                             SshFailureKind::Unreachable);
    }

    const auto readErrorsFile = [&] {
        std::ifstream file(errors);
        return std::string((std::istreambuf_iterator<char>(file)), std::istreambuf_iterator<char>());
    };

    const auto openPidFd = [](pid_t target) -> int {
        return static_cast<int>(syscall(SYS_pidfd_open, target, 0));
    };
    const auto waitChildUntil = [&](pid_t target, int& statusOut, Clock::time_point limit) -> bool {
        const FileDescriptor pidFd(openPidFd(target));
        while (true) {
            const pid_t done = waitpid(target, &statusOut, WNOHANG);
            if (done == target) {
                return true;
            }
            if (done < 0 && errno != EINTR) {
                return true;
            }
            const auto now = Clock::now();
            if (now >= limit) {
                return false;
            }
            const auto remainingMs =
                std::chrono::duration_cast<std::chrono::milliseconds>(limit - now).count();
            const int timeoutMs = static_cast<int>(std::clamp<long long>(remainingMs, 1, 10000));
            if (pidFd.get() >= 0) {
                pollfd pfd{pidFd.get(), POLLIN, 0};
                poll(&pfd, 1, timeoutMs);
            } else {
                // sleep: exempt fallback only when SYS_pidfd_open is unavailable on the host kernel
                poll(nullptr, 0, std::min(timeoutMs, 50));
            }
        }
    };

    const FileDescriptor pidFd(openPidFd(pid));
    const FileDescriptor inotifyFd(inotify_init1(IN_NONBLOCK | IN_CLOEXEC));
    bool watchingErrors = false;
    if (inotifyFd.get() >= 0) {
        const auto parent = std::filesystem::path(errors).parent_path();
        if (inotify_add_watch(inotifyFd.get(), parent.c_str(), IN_CREATE | IN_MODIFY | IN_CLOSE_WRITE | IN_MOVED_TO) >= 0) {
            watchingErrors = true;
        }
    }

    int waitStatus = 0;
    bool exited = false;
    bool abortedForLogin = false;
    bool timedOut = false;
    SshDiagnosis loginDiag{};
    std::optional<Clock::time_point> loginUrlGraceDeadline;
    const auto deadline = Clock::now() + std::chrono::seconds(15);
    while (true) {
        const pid_t done = waitpid(pid, &waitStatus, WNOHANG);
        if (done == pid) {
            exited = true;
            break;
        }
        if (done < 0 && errno != EINTR) {
            break;
        }
        const auto partial = readErrorsFile();
        if (!partial.empty()) {
            const auto diag = classifySshError(partial, address);
            if (diag.kind == SshFailureKind::TailscaleNeedsLogin) {
                loginDiag = diag;
                // Tailscale often flushes the banner line before the "https://login.tailscale.com/..." line.
                // Give ssh a brief grace window to flush the login URL before terminating it.
                if (!diag.loginUrl.empty()) {
                    abortedForLogin = true;
                    kill(-pid, SIGTERM);
                    break;
                }
                if (!loginUrlGraceDeadline) {
                    loginUrlGraceDeadline = Clock::now() + std::chrono::milliseconds(500);
                } else if (Clock::now() >= *loginUrlGraceDeadline) {
                    abortedForLogin = true;
                    kill(-pid, SIGTERM);
                    break;
                }
            }
        }
        const auto now = Clock::now();
        if (now >= deadline) {
            timedOut = true;
            kill(-pid, SIGTERM);
            break;
        }
        const auto nextLimit = loginUrlGraceDeadline ? std::min(deadline, *loginUrlGraceDeadline) : deadline;
        const auto remainingMs =
            std::chrono::duration_cast<std::chrono::milliseconds>(nextLimit - now).count();
        const int timeoutMs = static_cast<int>(std::clamp<long long>(remainingMs, 1, 15000));
        std::array<pollfd, 2> fds{};
        nfds_t count = 0;
        if (pidFd.get() >= 0) {
            fds[count++] = pollfd{pidFd.get(), POLLIN, 0};
        }
        if (watchingErrors) {
            fds[count++] = pollfd{inotifyFd.get(), POLLIN, 0};
        }
        if (count > 0) {
            poll(fds.data(), count, watchingErrors ? timeoutMs : std::min(timeoutMs, 100));
            if (watchingErrors) {
                std::array<char, 4096> discard{};
                while (read(inotifyFd.get(), discard.data(), discard.size()) > 0) {
                }
            }
        } else {
            // sleep: exempt fallback only when neither pidfd nor inotify is available
            poll(nullptr, 0, std::min(timeoutMs, 100));
        }
    }
    if (!exited) {
        if (!waitChildUntil(pid, waitStatus, Clock::now() + std::chrono::seconds(2))) {
            kill(-pid, SIGKILL);
            waitFor(pid);
        }
    }
    const auto text = readErrorsFile();
    unlink(errors.c_str());
    if (abortedForLogin) {
        const auto finalDiag = classifySshError(text, address);
        if (finalDiag.kind == SshFailureKind::TailscaleNeedsLogin && !finalDiag.loginUrl.empty()) {
            loginDiag = finalDiag;
        }
        throw ConnectionLost(loginDiag.message, SshFailureKind::TailscaleNeedsLogin, loginDiag.loginUrl);
    }
    if (timedOut) {
        const auto diag = classifySshError(text, address);
        if (diag.kind == SshFailureKind::TailscaleNeedsLogin) {
            throw ConnectionLost(diag.message, SshFailureKind::TailscaleNeedsLogin, diag.loginUrl);
        }
        throw ConnectionLost("Timed out connecting to " + address, SshFailureKind::Unreachable);
    }
    const int status = WIFEXITED(waitStatus) ? WEXITSTATUS(waitStatus) : 128 + WTERMSIG(waitStatus);
    if (status != 0) {
        const auto diag = classifySshError(text, address);
        throw ConnectionLost("Could not connect to " + address + ": " + diag.message, diag.kind, diag.loginUrl);
    }
}

void SshConnections::close(const std::string& address, std::uint64_t id, std::filesystem::path ctlDir) const noexcept
{
    try {
        const auto path = (ctlDir.empty() ? std::filesystem::path("/run/user/" + std::to_string(getuid())) / "sdscheduler"
                                          : ctlDir) /
            ("s-" + shortHash(address) + "-" + std::to_string(getpid()) + "-" + std::to_string(id));
        std::vector<std::string> command{"ssh", "-T", "-o", "BatchMode=yes", "-o", "ForwardAgent=no",
                                         "-o", "LogLevel=ERROR", "-o", "ConnectTimeout=5",
                                         "-o", "ControlPath=" + path.string(), "-O", "exit", "--", address};
        std::vector<char*> argv;
        argv.reserve(command.size() + 1);
        for (auto& arg : command) {
            argv.push_back(arg.data());
        }
        argv.push_back(nullptr);
        posix_spawn_file_actions_t actions;
        posix_spawn_file_actions_init(&actions);
        const auto destroyActions = [](posix_spawn_file_actions_t* value) { posix_spawn_file_actions_destroy(value); };
        const std::unique_ptr<posix_spawn_file_actions_t, decltype(destroyActions)> scopedActions(&actions, destroyActions);
        posix_spawn_file_actions_addopen(&actions, STDIN_FILENO, "/dev/null", O_RDONLY, 0);
        posix_spawn_file_actions_addopen(&actions, STDOUT_FILENO, "/dev/null", O_WRONLY, 0);
        posix_spawn_file_actions_addopen(&actions, STDERR_FILENO, "/dev/null", O_WRONLY, 0);
        posix_spawnattr_t attributes;
        posix_spawnattr_init(&attributes);
        const auto destroyAttributes = [](posix_spawnattr_t* value) { posix_spawnattr_destroy(value); };
        const std::unique_ptr<posix_spawnattr_t, decltype(destroyAttributes)> scopedAttributes(&attributes, destroyAttributes);
        posix_spawnattr_setflags(&attributes, POSIX_SPAWN_SETPGROUP);
        posix_spawnattr_setpgroup(&attributes, 0);
        pid_t pid = -1;
        if (posix_spawnp(&pid, argv.front(), &actions, &attributes, argv.data(), environ) == 0) {
            const auto waitUntil = [](pid_t target, int& statusOut, Clock::time_point limit) -> bool {
                const FileDescriptor pidFd(static_cast<int>(syscall(SYS_pidfd_open, target, 0)));
                while (true) {
                    const pid_t done = waitpid(target, &statusOut, WNOHANG);
                    if (done == target || (done < 0 && errno != EINTR)) {
                        return true;
                    }
                    const auto now = Clock::now();
                    if (now >= limit) {
                        return false;
                    }
                    const auto remainingMs =
                        std::chrono::duration_cast<std::chrono::milliseconds>(limit - now).count();
                    const int timeoutMs = static_cast<int>(std::clamp<long long>(remainingMs, 1, 5000));
                    if (pidFd.get() >= 0) {
                        pollfd pfd{pidFd.get(), POLLIN, 0};
                        poll(&pfd, 1, timeoutMs);
                    } else {
                        // sleep: exempt fallback only when SYS_pidfd_open is unavailable on the host kernel
                        poll(nullptr, 0, std::min(timeoutMs, 50));
                    }
                }
            };
            int waitStatus = 0;
            if (!waitUntil(pid, waitStatus, Clock::now() + std::chrono::seconds(5))) {
                kill(-pid, SIGTERM);
                if (!waitUntil(pid, waitStatus, Clock::now() + std::chrono::seconds(1))) {
                    kill(-pid, SIGKILL);
                    waitFor(pid);
                }
            }
        }
        // The socket of a connection that broke stays behind; the name is never used again.
        unlink(path.c_str());
    } catch (const std::exception&) {
    }
}

// Runs `attempt` with the options of a place on one of the machine's connections. When sshd refuses the command because
// that connection is full, nothing ran, and it runs on another.
CommandOutput overConnection(const std::string& address,
                             const std::function<CommandOutput(const std::vector<std::string>&)>& attempt)
{
    auto& connections = SshConnections::instance();
    while (true) {
        const auto id = connections.acquire(address);
        CommandOutput output;
        try {
            output = attempt(connections.sshOptions(address, id));
            // ssh's own words, whatever status the command that ran ssh ends with: git ends with its own.
            if (output.status != 0 &&
                output.errors.find("session request failed: Session open refused by peer") != std::string::npos &&
                connections.refused(address, id)) {
                continue;
            }
            if (output.status == 255) {
                connections.failed(address, id);
            }
        } catch (...) {
            connections.release(address, id);
            throw;
        }
        connections.release(address, id);
        return output;
    }
}

std::vector<std::string> Host::userSystemd(const std::vector<std::string>& arguments)
{
    std::vector<std::string> wrapped{
        "/bin/sh", "-c",
        "uid=$(id -u); export XDG_RUNTIME_DIR=/run/user/$uid DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/$uid/bus; "
        "exec \"$@\"",
        "sds-user-systemd"};
    wrapped.insert(wrapped.end(), arguments.begin(), arguments.end());
    return wrapped;
}

// Runs a command on a machine, with this as its standard input, and returns what it printed, apart from what it
// printed as errors, and its status. What SSH itself says is an error, so it never mixes into the output. A time limit
// in seconds, if given, ends the command on this PC, and SSH with it.
CommandOutput runOn(const Host& host, const std::vector<std::string>& command, const std::string& input,
                    int timeLimit, std::optional<std::chrono::milliseconds> limit)
{
    // Every command runs with umask 022. The service's user unit and an SSH login on Ubuntu both have 0002, which
    // makes every file of a checkout writable by its group, and SeedDesk's own checks refuse such files.
    std::vector<std::string> arguments{"sh", "-c", "umask 022 && exec \"$@\"", "sds-umask"};
    arguments.insert(arguments.end(), command.begin(), command.end());
    const auto limited = [&](std::vector<std::string> command) {
        if (timeLimit > 0) {
            command.insert(command.begin(), {"timeout", "-k", "1s", std::to_string(timeLimit) + "s"});
        }
        return command;
    };
    if (host.isLocal()) {
        return runLocal(limited(arguments), input, -1, nullptr, limit);
    }
    return overConnection(host.name(), [&](const std::vector<std::string>& options) {
        auto command = options;
        command.insert(command.end(), {"--", host.name(), joinCommand(arguments)});
        return runLocal(limited(std::move(command)), input);
    });
}

std::string requireCommandSucceeded(const Host& host, CommandOutput output, const std::string& what)
{
    if (!host.isLocal() && output.status == 255) {
        const auto diag = classifySshError(output.errors.empty() ? output.text : output.errors, host.name());
        throw ConnectionLost(what + ": the connection to " + host.name() + " failed: " + diag.message,
                             diag.kind, diag.loginUrl);
    }
    if (output.status != 0) {
        throw std::runtime_error(what + " on " + host.name() + ": " + output.said());
    }
    return std::move(output.text);
}

std::string checkedOn(const Host& host, const std::vector<std::string>& arguments, const std::string& what,
                      const std::string& input)
{
    return requireCommandSucceeded(host, runOn(host, arguments, input), what);
}

std::string probeOutput(const std::string& address, const std::vector<std::string>& arguments, int timeLimit)
{
    auto output = runOn(Host(address), arguments, {}, timeLimit);
    if (address != "local" && output.status == 255) {
        const auto diag = classifySshError(output.errors.empty() ? output.text : output.errors, address);
        throw ConnectionLost(diag.message, diag.kind, diag.loginUrl);
    }
    if (output.status != 0) {
        throw std::runtime_error("A command on " + address + " exited with status " + std::to_string(output.status) +
                                 ": " + output.said());
    }
    return std::move(output.text);
}

namespace {

constexpr auto kCapabilityProbeScript = R"sh(
set -u
printf 'ARCH %s\n' "$(uname -m 2>/dev/null || echo unknown)"
os_release_file=""
if [ -r /etc/os-release ]; then
    os_release_file=/etc/os-release
elif [ -r /usr/lib/os-release ]; then
    os_release_file=/usr/lib/os-release
fi
os_id=""
os_id_like=""
if [ -n "$os_release_file" ]; then
    while IFS= read -r line || [ -n "$line" ]; do
        case "$line" in
            ID=*)
                os_id=${line#ID=}
                os_id=${os_id#\"}; os_id=${os_id%\"}
                os_id=${os_id#\'}; os_id=${os_id%\'}
                ;;
            ID_LIKE=*)
                os_id_like=${line#ID_LIKE=}
                os_id_like=${os_id_like#\"}; os_id_like=${os_id_like%\"}
                os_id_like=${os_id_like#\'}; os_id_like=${os_id_like%\'}
                ;;
        esac
    done < "$os_release_file"
fi
pkg_backend=""
set -f
for tok in $os_id $os_id_like; do
    case "$tok" in
        ubuntu|debian|linuxmint)
            if command -v dpkg-query >/dev/null 2>&1; then pkg_backend=dpkg; break; fi
            ;;
        fedora|rhel|centos|rocky|almalinux)
            if command -v rpm >/dev/null 2>&1; then pkg_backend=dnf; break; fi
            ;;
        arch|archlinux)
            if command -v pacman >/dev/null 2>&1; then pkg_backend=pacman; break; fi
            ;;
    esac
done
set +f
if [ -z "$pkg_backend" ]; then
    if command -v dpkg-query >/dev/null 2>&1 && [ -s /var/lib/dpkg/status ]; then
        pkg_backend=dpkg
    elif command -v rpm >/dev/null 2>&1 && command -v dnf >/dev/null 2>&1; then
        pkg_backend=dnf
    elif command -v pacman >/dev/null 2>&1 && [ -d /var/lib/pacman/local ]; then
        pkg_backend=pacman
    elif command -v rpm >/dev/null 2>&1 && { [ -s /usr/lib/sysimage/rpm/rpmdb.sqlite ] || [ -s /var/lib/rpm/rpmdb.sqlite ] || [ -s /var/lib/rpm/Packages ]; }; then
        pkg_backend=dnf
    elif command -v dpkg-query >/dev/null 2>&1; then
        pkg_backend=dpkg
    elif command -v pacman >/dev/null 2>&1; then
        pkg_backend=pacman
    elif command -v rpm >/dev/null 2>&1; then
        pkg_backend=dnf
    fi
fi
if [ -n "$pkg_backend" ]; then
    printf 'BACKEND %s\n' "$pkg_backend"
else
    printf 'BACKEND unknown\n'
fi
printf 'OS_RELEASE_BEGIN\n'
if [ -n "$os_release_file" ]; then
    cat "$os_release_file"
fi
printf '\nOS_RELEASE_END\n'

# KVM probe: verify /dev/kvm char device, O_RDWR and KVM_GET_API_VERSION == 12 (matches test_capability_probes.py).
if command -v python3 >/dev/null 2>&1; then
    python3 -I -S -c '
import fcntl, os, stat
try:
    st = os.stat("/dev/kvm", follow_symlinks=False)
    if not stat.S_ISCHR(st.st_mode):
        print("KVM broken /dev/kvm is not a character device")
    else:
        fd = os.open("/dev/kvm", os.O_RDWR | os.O_CLOEXEC | os.O_NOFOLLOW)
        try:
            ver = fcntl.ioctl(fd, 0xAE00, 0)
            if ver == 12:
                print("KVM ok ")
            else:
                print("KVM broken KVM reported unsupported API version " + str(ver))
        finally:
            os.close(fd)
except FileNotFoundError:
    print("KVM absent this host exposes no /dev/kvm device")
except PermissionError:
    print("KVM denied this account has no read/write access to /dev/kvm")
except OSError as e:
    print("KVM broken KVM probe failed: " + str(e))
' 2>/dev/null || printf 'KVM broken KVM probe failed\n'
else
    if [ ! -e /dev/kvm ]; then
        printf 'KVM absent this host exposes no /dev/kvm device\n'
    elif [ ! -c /dev/kvm ]; then
        printf 'KVM broken /dev/kvm is not a character device\n'
    elif [ -r /dev/kvm ] && [ -w /dev/kvm ]; then
        printf 'KVM ok \n'
    else
        printf 'KVM denied this account has no read/write access to /dev/kvm\n'
    fi
fi

# QEMU probe
if command -v qemu-system-x86_64 >/dev/null 2>&1 && command -v qemu-img >/dev/null 2>&1; then
    printf 'QEMU ok \n'
else
    printf 'QEMU absent qemu-system-x86_64 or qemu-img is not installed\n'
fi

# fixture-user-xattrs
if command -v python3 >/dev/null 2>&1; then
    python3 -I -c '
import errno, os, tempfile
try:
    with tempfile.TemporaryDirectory(prefix="sds-cap-xattr-") as d:
        os.setxattr(d, "user.seeddesk-capability", b"fixture")
        if os.getxattr(d, "user.seeddesk-capability") == b"fixture":
            print("CAP fixture-user-xattrs available ")
        else:
            print("CAP fixture-user-xattrs broken user attribute probe returned a different value")
except OSError as e:
    if e.errno == errno.EOPNOTSUPP:
        print("CAP fixture-user-xattrs absent temporary filesystem supports no user extended attributes")
    else:
        print("CAP fixture-user-xattrs broken " + str(e))
' 2>/dev/null || printf 'CAP fixture-user-xattrs broken xattr probe failed\n'
fi

# apparmor-policy-parser
ap=""
for p in /usr/sbin/apparmor_parser /usr/bin/apparmor_parser; do
    if [ -x "$p" ]; then ap="$p"; break; fi
done
if [ -z "$ap" ]; then
    printf 'CAP apparmor-policy-parser absent no AppArmor policy parser is installed\n'
elif "$ap" --version >/dev/null 2>&1; then
    printf 'CAP apparmor-policy-parser available \n'
else
    printf 'CAP apparmor-policy-parser broken installed AppArmor policy parser failed\n'
fi

# installed-cups-scheduler-account-access
cups=""
for p in /usr/sbin/cupsd /usr/bin/cupsd; do
    if [ -e "$p" ]; then cups="$p"; break; fi
done
if [ -z "$cups" ]; then
    printf 'CAP installed-cups-scheduler-account-access absent no installed CUPS scheduler exists\n'
elif [ -r "$cups" ] && [ -x "$cups" ]; then
    printf 'CAP installed-cups-scheduler-account-access available \n'
else
    printf 'CAP installed-cups-scheduler-account-access absent account cannot read and execute installed CUPS scheduler\n'
fi

# compiler-trace
if command -v strace >/dev/null 2>&1; then
    printf 'CAP compiler-trace available \n'
else
    printf 'CAP compiler-trace absent strace is not installed\n'
fi

# archive-rar4-stored-multi-volume
if [ -x /usr/bin/7z ]; then
    if LC_ALL=C /usr/bin/7z i 2>/dev/null | awk '/^Formats:/{f=1;next}/^Codecs:/{f=0}f && /[ \t]Rar([ \t]|$)/{found=1}END{exit(found?0:1)}'; then
        printf 'CAP archive-rar4-stored-multi-volume available \n'
    else
        printf 'CAP archive-rar4-stored-multi-volume absent system 7-Zip has no RAR4 decoder\n'
    fi
else
    printf 'CAP archive-rar4-stored-multi-volume absent /usr/bin/7z is not installed\n'
fi

# private-test-pipewire-server
if command -v pipewire >/dev/null 2>&1 && command -v pipewire-pulse >/dev/null 2>&1 && command -v wireplumber >/dev/null 2>&1; then
    printf 'CAP private-test-pipewire-server available \n'
else
    printf 'CAP private-test-pipewire-server absent pipewire/pipewire-pulse/wireplumber is not installed\n'
fi

# private-test-pulseaudio-server
if command -v pulseaudio >/dev/null 2>&1; then
    printf 'CAP private-test-pulseaudio-server available \n'
else
    printf 'CAP private-test-pulseaudio-server absent pulseaudio is not installed\n'
fi

# Full installed package list & package DB mtime stamp (probed once at connect so activate() needs 0 SSH calls).
case "$pkg_backend" in
    dpkg)
        stamp=$(stat -c '%Y:%s' /var/lib/dpkg/status 2>/dev/null || true)
        [ -n "$stamp" ] && printf 'PKG_DB_STAMP %s\n' "$stamp"
        printf 'PACKAGES_BEGIN\n'
        dpkg-query -W -f='${binary:Package}\t${Version}\t${db:Status-Abbrev}\n' 2>/dev/null || true
        printf 'PACKAGES_END\n'
        ;;
    dnf)
        stamp=$(stat -c '%Y:%s' /usr/lib/sysimage/rpm/rpmdb.sqlite 2>/dev/null || stat -c '%Y:%s' /var/lib/rpm/rpmdb.sqlite 2>/dev/null || stat -c '%Y:%s' /var/lib/rpm/Packages 2>/dev/null || true)
        [ -n "$stamp" ] && printf 'PKG_DB_STAMP %s\n' "$stamp"
        printf 'PACKAGES_BEGIN\n'
        rpm -qa --queryformat='%{NAME}\t%|EPOCH?{%{EPOCH}:}:{}|%{VERSION}-%{RELEASE}\n' 2>/dev/null || true
        printf 'PACKAGES_END\n'
        ;;
    pacman)
        stamp=$(stat -c '%Y:%s' /var/lib/pacman/local 2>/dev/null || true)
        [ -n "$stamp" ] && printf 'PKG_DB_STAMP %s\n' "$stamp"
        printf 'PACKAGES_BEGIN\n'
        pacman -Q 2>/dev/null || true
        printf 'PACKAGES_END\n'
        ;;
esac
)sh";

}

RunnerCapabilities parseRunnerCapabilitiesOutput(std::string_view text)
{
    RunnerCapabilities caps;
    caps.probed = true;
    std::istringstream lines{std::string(text)};
    bool inOsRelease = false;
    bool inPackages = false;
    std::string osReleaseRaw;
    std::string packagesRaw;
    for (std::string line; std::getline(lines, line);) {
        if (!line.empty() && line.back() == '\r') {
            line.pop_back();
        }
        if (line == "OS_RELEASE_BEGIN") {
            inOsRelease = true;
            continue;
        }
        if (line == "OS_RELEASE_END") {
            inOsRelease = false;
            continue;
        }
        if (inOsRelease) {
            osReleaseRaw += line;
            osReleaseRaw.push_back('\n');
            continue;
        }
        if (line == "PACKAGES_BEGIN") {
            inPackages = true;
            continue;
        }
        if (line == "PACKAGES_END") {
            inPackages = false;
            continue;
        }
        if (inPackages) {
            packagesRaw += line;
            packagesRaw.push_back('\n');
            continue;
        }
        std::istringstream fields(line);
        std::string tag;
        if (!(fields >> tag)) {
            continue;
        }
        if (tag == "ARCH") {
            fields >> caps.architecture;
        } else if (tag == "BACKEND") {
            std::string backend;
            fields >> backend;
            if (backend == "dpkg" || backend == "dnf" || backend == "pacman") {
                caps.packageBackend = backend;
            }
        } else if (tag == "PKG_DB_STAMP") {
            fields >> caps.packageDbStamp;
        } else if (tag == "KVM") {
            std::string status;
            fields >> status;
            std::string rest;
            std::getline(fields, rest);
            rest = trimAscii(rest);
            if (status == "ok") {
                caps.kvmAvailable = true;
                caps.kvmReason.clear();
                caps.capabilities["accessible-kvm"] = {true, {}, false};
            } else if (status == "broken") {
                caps.kvmAvailable = false;
                caps.kvmReason = rest.empty() ? "KVM probe failed" : rest;
                caps.capabilities["accessible-kvm"] = {false, caps.kvmReason, true};
            } else {
                caps.kvmAvailable = false;
                caps.kvmReason = rest.empty() ? "KVM is unavailable" : rest;
                caps.capabilities["accessible-kvm"] = {false, caps.kvmReason, false};
            }
        } else if (tag == "QEMU") {
            std::string status;
            fields >> status;
            std::string rest;
            std::getline(fields, rest);
            rest = trimAscii(rest);
            caps.qemuAvailable = (status == "ok");
            caps.qemuReason = caps.qemuAvailable ? std::string{} : (rest.empty() ? "QEMU is unavailable" : rest);
        } else if (tag == "CAP") {
            std::string name, status;
            if (!(fields >> name >> status)) {
                continue;
            }
            std::string rest;
            std::getline(fields, rest);
            rest = trimAscii(rest);
            if (status == "available") {
                caps.capabilities[name] = {true, {}, false};
            } else if (status == "broken") {
                caps.capabilities[name] = {false, rest.empty() ? "capability probe failed" : rest, true};
            } else {
                caps.capabilities[name] = {false, rest.empty() ? "capability is absent" : rest, false};
            }
        }
    }
    caps.osRelease = parseOsRelease(osReleaseRaw);
    if (!packagesRaw.empty() && !caps.packageBackend.empty()) {
        caps.installedPackages = parseAllPackageVersionsOutput(packagesRaw, caps.packageBackend);
    }
    if (!caps.architecture.empty() && caps.architecture != "x86_64") {
        caps.vmJobsAllowed = false;
        caps.vmReason = "architecture " + caps.architecture + " does not match x86_64 VM guests";
    } else if (!caps.kvmAvailable) {
        caps.vmJobsAllowed = false;
        caps.vmReason = caps.kvmReason.empty() ? "KVM is unavailable" : caps.kvmReason;
    } else if (!caps.qemuAvailable) {
        caps.vmJobsAllowed = false;
        caps.vmReason = caps.qemuReason.empty() ? "QEMU is unavailable" : caps.qemuReason;
    } else {
        caps.vmJobsAllowed = true;
        caps.vmReason.clear();
    }
    return caps;
}

std::string capabilityProbeScript()
{
    return kCapabilityProbeScript;
}

RunnerCapabilities probeRunnerCapabilities(const Host& host)
{
    return parseRunnerCapabilitiesOutput(
        probeOutput(host.name(), {"env", "LC_ALL=C", "sh", "-c", kCapabilityProbeScript, "sds-cap-probe"}, 30));
}

void requireShellRunsCommandsAsWritten(const Host& host)
{
    // Safety invariant: every command/redirection character sits inside single quotes before the
    // first quote/backslash and ends before the newline, so shells with differing quoting rules can
    // only misprint or error, never execute commands.
    std::string text;
    for (int byte = 1; byte < 128; ++byte) {
        if (byte != '\'' && byte != '\\' && byte != '\n') {
            text.push_back(static_cast<char>(byte));
        }
    }
    text += "\n'' \\' \\\\ \\\\' \\";
    const auto output = runOn(host, {"printf", "%s", text}, {}, 15);
    if (!host.isLocal() && output.status == 255) {
        const auto diag = classifySshError(output.errors.empty() ? output.text : output.errors, host.name());
        throw ConnectionLost(diag.message, diag.kind, diag.loginUrl);
    }
    if (output.status == 0 && output.text == text) {
        return;
    }
    // This line has no backslash, `!` or newline, so fish, csh, bash and zsh read it alike.
    const auto named = runOn(host, {"printenv", "SHELL"}, {}, 10);
    std::string shell = named.status == 0 ? trimAscii(named.text) : std::string{};
    if (shell.empty()) {
        shell = "unknown";
    }
    throw std::runtime_error(
        "The SSH account on `" + host.name() +
        "` does not run SDScheduler's commands as written: its login shell (`" + shell +
        "`) reads shell quoting differently from sh, as fish, csh and PowerShell do, or one of its start-up files "
        "prints text. Make bash its login shell (`chsh -s /bin/bash` on that server) or use another account.");
}

std::map<std::string, std::string> probeRunnerPackages(const Host& host, std::string_view backend,
                                                       const std::vector<std::string>& packages)
{
    if (packages.empty() || (backend != "dpkg" && backend != "dnf" && backend != "pacman")) {
        return {};
    }
    const auto cmd = packageQueryCommand(backend, packages);
    const auto output = runOn(host, cmd, {}, 30);
    const int maxExit = backend == "dnf" ? 254 : 1;
    if (output.status < 0 || output.status > maxExit) {
        throw std::runtime_error("Package query failed on " + host.name() + " (status " +
                                 std::to_string(output.status) + "): " + output.said());
    }
    std::unordered_set<std::string> wanted(packages.begin(), packages.end());
    return parsePackageVersionsOutput(output.text, backend, wanted);
}

std::map<std::string, std::string> probeAllRunnerPackages(const Host& host, std::string_view backend)
{
    std::vector<std::string> cmd;
    if (backend == "dpkg") {
        cmd = {"env", "LC_ALL=C", "dpkg-query", "-W",
               "-f=${binary:Package}\t${Version}\t${db:Status-Abbrev}\n"};
    } else if (backend == "pacman") {
        cmd = {"env", "LC_ALL=C", "pacman", "-Q"};
    } else if (backend == "dnf") {
        cmd = {"env", "LC_ALL=C", "rpm", "-qa",
               "--queryformat=%{NAME}\t%|EPOCH?{%{EPOCH}:}:{}|%{VERSION}-%{RELEASE}\n"};
    } else {
        return {};
    }
    const auto output = runOn(host, cmd, {}, 30);
    if (output.status != 0) {
        throw std::runtime_error("Full package query failed on " + host.name() + " (status " +
                                 std::to_string(output.status) + "): " + output.said());
    }
    return parseAllPackageVersionsOutput(output.text, backend);
}

std::string localPackageDbStamp(std::string_view backend)
{
    const auto statStamp = [](const char* path) -> std::string {
        struct stat st{};
        if (stat(path, &st) == 0) {
            return std::to_string(st.st_mtime) + ":" + std::to_string(st.st_size);
        }
        return {};
    };
    if (backend == "dpkg") {
        return statStamp("/var/lib/dpkg/status");
    }
    if (backend == "pacman") {
        return statStamp("/var/lib/pacman/local");
    }
    if (backend == "dnf") {
        if (auto s = statStamp("/usr/lib/sysimage/rpm/rpmdb.sqlite"); !s.empty()) {
            return s;
        }
        if (auto s = statStamp("/var/lib/rpm/rpmdb.sqlite"); !s.empty()) {
            return s;
        }
        return statStamp("/var/lib/rpm/Packages");
    }
    return {};
}

std::string sanitizeUtf8ForJson(std::string_view input)
{
    std::string out;
    out.reserve(input.size());
    std::size_t i = 0;
    while (i < input.size()) {
        const auto b0 = static_cast<unsigned char>(input[i]);
        if (b0 == 0) {
            out.push_back('?');
            ++i;
        } else if (b0 < 0x80) {
            out.push_back(static_cast<char>(b0));
            ++i;
        } else if ((b0 & 0xE0) == 0xC0 && i + 1 < input.size()) {
            const auto b1 = static_cast<unsigned char>(input[i + 1]);
            const std::uint32_t cp = ((b0 & 0x1F) << 6) | (b1 & 0x3F);
            if ((b1 & 0xC0) == 0x80 && cp >= 0x80) {
                out.append(input.data() + i, 2);
                i += 2;
            } else {
                out.push_back('?');
                ++i;
            }
        } else if ((b0 & 0xF0) == 0xE0 && i + 2 < input.size()) {
            const auto b1 = static_cast<unsigned char>(input[i + 1]);
            const auto b2 = static_cast<unsigned char>(input[i + 2]);
            const std::uint32_t cp = ((b0 & 0x0F) << 12) | ((b1 & 0x3F) << 6) | (b2 & 0x3F);
            if ((b1 & 0xC0) == 0x80 && (b2 & 0xC0) == 0x80 && cp >= 0x800 && !(cp >= 0xD800 && cp <= 0xDFFF)) {
                out.append(input.data() + i, 3);
                i += 3;
            } else {
                out.push_back('?');
                ++i;
            }
        } else if ((b0 & 0xF8) == 0xF0 && i + 3 < input.size()) {
            const auto b1 = static_cast<unsigned char>(input[i + 1]);
            const auto b2 = static_cast<unsigned char>(input[i + 2]);
            const auto b3 = static_cast<unsigned char>(input[i + 3]);
            const std::uint32_t cp =
                ((b0 & 0x07) << 18) | ((b1 & 0x3F) << 12) | ((b2 & 0x3F) << 6) | (b3 & 0x3F);
            if ((b1 & 0xC0) == 0x80 && (b2 & 0xC0) == 0x80 && (b3 & 0xC0) == 0x80 && cp >= 0x10000 && cp <= 0x10FFFF) {
                out.append(input.data() + i, 4);
                i += 4;
            } else {
                out.push_back('?');
                ++i;
            }
        } else {
            out.push_back('?');
            ++i;
        }
    }
    return out;
}

std::string tailTextFromString(std::string_view full, std::size_t maxBytes)
{
    if (full.empty() || maxBytes == 0) {
        return {};
    }
    const bool truncated = full.size() > maxBytes;
    std::string raw(truncated ? full.substr(full.size() - maxBytes) : full);
    if (truncated) {
        if (const auto nl = raw.find('\n'); nl != std::string::npos && nl + 1 < raw.size()) {
            raw.erase(0, nl + 1);
        }
    }
    return sanitizeUtf8ForJson(raw);
}

std::pair<std::string, bool> readLogTailText(const std::filesystem::path& path, std::size_t maxBytes)
{
    if (path.empty() || maxBytes == 0) {
        return {{}, false};
    }
    std::ifstream in(path, std::ios::binary | std::ios::ate);
    if (!in) {
        return {{}, false};
    }
    const auto endPos = in.tellg();
    if (endPos <= 0) {
        return {{}, false};
    }
    const auto total = static_cast<std::size_t>(endPos);
    const bool truncated = total > maxBytes;
    const auto toRead = truncated ? maxBytes : total;
    in.seekg(static_cast<std::streamoff>(total - toRead), std::ios::beg);
    std::string raw(toRead, '\0');
    in.read(raw.data(), static_cast<std::streamsize>(toRead));
    raw.resize(static_cast<std::size_t>(in.gcount()));
    if (truncated) {
        if (const auto nl = raw.find('\n'); nl != std::string::npos && nl + 1 < raw.size()) {
            raw.erase(0, nl + 1);
        }
    }
    return {sanitizeUtf8ForJson(raw), truncated};
}

LogRange logRangeFromWindow(std::string raw, std::uint64_t offset, std::uint64_t size)
{
    LogRange range;
    offset = std::min(offset, size);
    range.offset = offset;
    range.size = size;
    if (offset + raw.size() < size) {
        if (const auto nl = raw.rfind('\n'); nl != std::string::npos) {
            raw.resize(nl + 1);
        }
    }
    range.nextOffset = offset + raw.size();
    range.text = sanitizeUtf8ForJson(raw);
    return range;
}

LogRange logRangeFromString(std::string_view full, std::uint64_t offset, std::size_t maxBytes)
{
    const auto size = static_cast<std::uint64_t>(full.size());
    const auto start = std::min(offset, size);
    return logRangeFromWindow(std::string(full.substr(static_cast<std::size_t>(start), maxBytes)), start, size);
}

std::optional<LogRange> readLogRange(const std::filesystem::path& path, std::uint64_t offset, std::size_t maxBytes)
{
    if (path.empty()) {
        return std::nullopt;
    }
    std::ifstream in(path, std::ios::binary | std::ios::ate);
    if (!in) {
        return std::nullopt;
    }
    const auto endPos = in.tellg();
    if (endPos < 0) {
        return std::nullopt;
    }
    const auto size = static_cast<std::uint64_t>(endPos);
    const auto start = std::min(offset, size);
    const auto toRead = static_cast<std::size_t>(std::min<std::uint64_t>(maxBytes, size - start));
    std::string raw(toRead, '\0');
    in.seekg(static_cast<std::streamoff>(start), std::ios::beg);
    in.read(raw.data(), static_cast<std::streamsize>(toRead));
    raw.resize(static_cast<std::size_t>(in.gcount()));
    return logRangeFromWindow(std::move(raw), start, size);
}

bool isWithin(const std::filesystem::path& path, const std::filesystem::path& ancestor)
{
    auto component = path.begin();
    for (const auto& part : ancestor) {
        if (component == path.end() || *component != part) {
            return false;
        }
        ++component;
    }
    return true;
}

namespace {

std::vector<std::string> hostRootFoldersToList()
{
    std::set<std::string> folders{"/"};
    for (const auto& kept : keptHostPaths) {
        for (auto folder = std::filesystem::path(kept).parent_path(); folder != folder.root_path();
             folder = folder.parent_path()) {
            folders.insert(folder.string());
        }
    }
    return {folders.begin(), folders.end()};
}

struct RunnerHostFacts
{
    std::string uid;
    std::string home;
};

std::mutex runnerHostFactsMutex;
std::map<std::string, RunnerHostFacts> runnerHostFactsCache;
std::mutex runnerVmOverlaysMutex;
std::map<std::string, std::string> runnerAutoVmOverlaysCache;
std::map<std::string, std::uint64_t> runnerVmOverlaysEpoch;
std::map<std::string, std::shared_ptr<std::mutex>> runnerVmOverlaysCreateMutexes;

std::shared_ptr<std::mutex> vmOverlaysCreateMutexFor(const std::string& address)
{
    const std::lock_guard lock(runnerVmOverlaysMutex);
    auto& entry = runnerVmOverlaysCreateMutexes[address];
    if (!entry) {
        entry = std::make_shared<std::mutex>();
    }
    return entry;
}

bool isPrivateOwnedDirectory(const std::string& path, uid_t expectedUid) noexcept
{
    if (path.empty()) {
        return false;
    }
    struct stat st{};
    if (lstat(path.c_str(), &st) != 0) {
        return false;
    }
    if (!S_ISDIR(st.st_mode) || st.st_uid != expectedUid) {
        return false;
    }
    return (st.st_mode & 0777) == 0700 || chmod(path.c_str(), 0700) == 0;
}

std::string createUnpredictableLocalVmOverlaysDir(const std::filesystem::path& baseDir)
{
    const uid_t uid = geteuid();
    const std::string prefix = "sds-vm-overlays-" + std::to_string(uid) + "-";
    for (int attempt = 0; attempt < 16; ++attempt) {
        const auto candidate = (baseDir / (prefix + randomHexBytes(12))).string();
        if (mkdir(candidate.c_str(), 0700) == 0) {
            struct stat st{};
            if (lstat(candidate.c_str(), &st) != 0 || !S_ISDIR(st.st_mode) || st.st_uid != uid ||
                chmod(candidate.c_str(), 0700) != 0) {
                throw std::runtime_error(candidate + " is not a real directory of this account");
            }
            return candidate;
        }
        if (errno == EEXIST) {
            continue;
        }
        throw std::system_error(errno, std::generic_category(),
                                "Could not create VM overlays directory under " + baseDir.string());
    }
    throw std::runtime_error("Could not pick a unique VM overlays directory name under " + baseDir.string());
}

void rememberAutoVmOverlaysDir(const std::string& address, const std::string& dir,
                               std::optional<std::uint64_t> expectedEpoch = std::nullopt)
{
    if (dir.empty()) {
        return;
    }
    const std::lock_guard lock(runnerVmOverlaysMutex);
    if (expectedEpoch && runnerVmOverlaysEpoch[address] != *expectedEpoch) {
        return;
    }
    runnerAutoVmOverlaysCache[address] = dir;
}

RunnerHostFacts probeRunnerHostFacts(const Host& host)
{
    constexpr auto script = R"sh(
set -eu
uid=$(id -u)
home=$(getent passwd "$uid" | cut -d: -f6)
if [ -z "$home" ]; then
    echo "Could not read account home" >&2
    exit 1
fi
export XDG_RUNTIME_DIR="/run/user/$uid"
export DBUS_SESSION_BUS_ADDRESS="unix:path=/run/user/$uid/bus"
systemctl --user show --property=Version >/dev/null
printf 'ACCOUNT\t%s\t%s\n' "$uid" "$home"
)sh";
    const std::vector<std::string> command{"sh", "-c", script, "sds-host-facts"};
    const auto output = checkedOn(host, command, "Could not inspect host environment on " + host.name());

    RunnerHostFacts facts;
    std::istringstream lines(output);
    for (std::string line; std::getline(lines, line);) {
        if (line.rfind("ACCOUNT\t", 0) == 0) {
            const auto rest = line.substr(8);
            const auto tab = rest.find('\t');
            if (tab != std::string::npos) {
                facts.uid = rest.substr(0, tab);
                facts.home = rest.substr(tab + 1);
            }
        }
    }
    if (facts.uid.empty() || facts.home.empty()) {
        throw std::runtime_error("Could not read the account on " + host.name());
    }
    return facts;
}

RunnerHostFacts cachedRunnerHostFacts(const Host& host)
{
    {
        const std::lock_guard lock(runnerHostFactsMutex);
        if (const auto found = runnerHostFactsCache.find(host.name()); found != runnerHostFactsCache.end()) {
            return found->second;
        }
    }
    auto facts = probeRunnerHostFacts(host);
    {
        const std::lock_guard lock(runnerHostFactsMutex);
        runnerHostFactsCache[host.name()] = facts;
    }
    return facts;
}

struct ListedEntry
{
    HostRootEntry entry;
    std::string owner;
    std::string mode;
};

// The preparation's NUL-separated records: `ENTRY`, then `find -printf` `%y`, `%p`, `%l`, `%U` and `%m`.
std::vector<ListedEntry> parseRunPreparation(std::string_view output)
{
    std::vector<std::string_view> fields;
    while (!output.empty()) {
        const auto end = output.find('\0');
        if (end == std::string_view::npos) {
            break;
        }
        fields.push_back(output.substr(0, end));
        output.remove_prefix(end + 1);
    }
    std::vector<ListedEntry> listed;
    for (std::size_t i = 0; i < fields.size();) {
        if (fields[i] == "ENTRY" && i + 5 < fields.size() && fields[i + 1].size() == 1) {
            listed.push_back(ListedEntry{
                HostRootEntry{std::string(fields[i + 2]), fields[i + 1].front(), std::string(fields[i + 3])},
                std::string(fields[i + 4]), std::string(fields[i + 5])});
            i += 6;
        } else {
            ++i;
        }
    }
    return listed;
}

// A shared cache folder is bound only while it is a directory of the account that nobody else can reach: not a
// link, owned by `uid`, with no group or other permission bits.
bool sharedCacheBindable(const ListedEntry& listed, const std::string& uid)
{
    if (listed.entry.type != 'd' || uid.empty() || listed.owner != uid) {
        return false;
    }
    try {
        return (std::stoi(listed.mode, nullptr, 8) & 0077) == 0;
    } catch (const std::exception&) {
        return false;
    }
}

}

// Root stays host's own (seeddesk-core requires root-owned /, /usr, /etc, /sys) and is masked in
// place; ancestors of keptHostPaths use per-run tmpfs so vanished entries don't fail bwrap (only
// vanished / entries fail). Never cache root listings across runs.
std::vector<std::string> jobRootMounts(const std::vector<HostRootEntry>& listing, const std::string& hostName)
{
    std::map<std::filesystem::path, std::vector<const HostRootEntry*>> entries;
    for (const auto& entry : listing) {
        entries[std::filesystem::path(entry.path).parent_path()].push_back(&entry);
    }
    for (auto& [folder, found] : entries) {
        std::sort(found.begin(), found.end(),
                  [](const HostRootEntry* a, const HostRootEntry* b) { return a->path < b->path; });
    }
    const auto rootEntries = entries.find("/");
    if (rootEntries == entries.end() || rootEntries->second.empty()) {
        throw std::runtime_error("Could not list host root '/' on " + hostName);
    }
    const auto kept = [](const std::filesystem::path& path) {
        return std::any_of(keptHostPaths.begin(), keptHostPaths.end(),
                           [&](std::string_view whole) { return isWithin(path, whole); });
    };
    const auto replaced = [](const std::filesystem::path& path) {
        return std::any_of(replacedHostPaths.begin(), replacedHostPaths.end(),
                           [&](std::string_view whole) { return isWithin(path, whole); });
    };
    const auto aboveKept = [](const std::filesystem::path& path) {
        return std::any_of(keptHostPaths.begin(), keptHostPaths.end(),
                           [&](std::string_view whole) { return whole != path.string() && isWithin(whole, path); });
    };
    std::vector<std::string> mounts{"--ro-bind", "/", "/"};
    const std::function<void(const std::filesystem::path&)> mirror = [&](const std::filesystem::path& folder) {
        const auto found = entries.find(folder);
        if (found == entries.end()) {
            return;
        }
        for (const auto* entry : found->second) {
            const std::filesystem::path path = entry->path;
            if (replaced(path)) {
                continue;
            }
            if (kept(path)) {
                if (entry->type == 'l') {
                    mounts.insert(mounts.end(), {"--symlink", entry->target, entry->path});
                } else {
                    mounts.insert(mounts.end(), {"--ro-bind-try", entry->path, entry->path});
                }
            } else if (entry->type == 'l') {
                mounts.insert(mounts.end(), {"--symlink", entry->target, entry->path});
            } else if (entry->type == 'd') {
                mounts.insert(mounts.end(), {"--dir", entry->path});
                if (aboveKept(path)) {
                    mirror(path);
                }
            } else {
                mounts.insert(mounts.end(), {"--ro-bind", "/dev/null", entry->path});
            }
        }
    };
    for (const auto* entry : rootEntries->second) {
        const std::filesystem::path path = entry->path;
        if (kept(path) || replaced(path) || entry->type == 'l') {
            continue;
        }
        if (entry->type == 'd' && aboveKept(path)) {
            mounts.insert(mounts.end(), {"--tmpfs", entry->path});
            mirror(path);
        } else if (entry->type == 'd') {
            mounts.insert(mounts.end(), {"--tmpfs", entry->path});
        } else {
            mounts.insert(mounts.end(), {"--ro-bind", "/dev/null", entry->path});
        }
    }
    return mounts;
}

std::vector<std::string> userNamespacePrefix()
{
    return {"/bin/sh", "-c", "if [ -f \"$0\" ] && [ -x \"$0\" ]; then exec \"$0\" \"$@\"; fi; exec \"$@\"",
            std::string(userNamespaceEntry)};
}

std::vector<std::string> systemFoldersRoot()
{
    std::vector<std::string> root{"--ro-bind", "/usr", "/usr", "--ro-bind", "/etc", "/etc"};
    // On merged-/usr systems these are links, which bubblewrap follows.
    for (const auto* folder : {"/bin", "/sbin", "/lib", "/lib32", "/lib64", "/libx32"}) {
        root.insert(root.end(), {"--ro-bind-try", folder, folder});
    }
    return root;
}

std::vector<std::string> keptHostFoldersRoot()
{
    auto root = systemFoldersRoot();
    for (const auto path : keptHostPaths) {
        if (path == "/usr" || path == "/etc") {
            continue;
        }
        const std::string text(path);
        root.insert(root.end(), {"--ro-bind-try", text, text});
    }
    return root;
}

void clearRunnerHostFactsCache(const std::string& address)
{
    {
        const std::lock_guard lock(runnerHostFactsMutex);
        runnerHostFactsCache.erase(address);
    }
    {
        const std::lock_guard lock(runnerVmOverlaysMutex);
        runnerAutoVmOverlaysCache.erase(address);
        ++runnerVmOverlaysEpoch[address];
    }
}

namespace {

// Shell tests directory/non-symlink itself and only reads numeric UID from stat: GNU stat %F
// translates file type by locale (e.g. "Verzeichnis" in German), which would break directory|UID
// matching.
constexpr const char* kRealDirectoryStateShell = R"sh(
sds_dir_state() {
    if [ -d "$1" ] && [ ! -L "$1" ]; then
        printf 'directory|%s' "$(stat -c '%u' -- "$1")"
    else
        printf 'other|'
    fi
}
)sh";

}

std::string ensureAutoVmOverlaysDir(const Host& host, const std::string& uid)
{
    const auto createMutex = vmOverlaysCreateMutexFor(host.name());
    const std::lock_guard createLock(*createMutex);

    std::string cached;
    std::uint64_t epoch = 0;
    {
        const std::lock_guard lock(runnerVmOverlaysMutex);
        if (const auto found = runnerAutoVmOverlaysCache.find(host.name()); found != runnerAutoVmOverlaysCache.end()) {
            cached = found->second;
        }
        epoch = runnerVmOverlaysEpoch[host.name()];
    }

    if (host.isLocal()) {
        if (isPrivateOwnedDirectory(cached, geteuid())) {
            return cached;
        }
        const auto created = createUnpredictableLocalVmOverlaysDir("/dev/shm");
        rememberAutoVmOverlaysDir(host.name(), created, epoch);
        return created;
    }

    if (!cached.empty()) {
        return cached;
    }

    const std::string initScript = std::string(R"sh(
set -eu
)sh") + kRealDirectoryStateShell + R"sh(
expected_uid=$1
dir=$(umask 077 && mktemp -d "/dev/shm/sds-vm-overlays-${expected_uid}-XXXXXXXXXXXX")
st=$(sds_dir_state "$dir")
if [ -L "$dir" ] || [ "$st" != "directory|$expected_uid" ]; then
    echo "$dir is not a real directory of this account" >&2
    exit 1
fi
chmod 700 -- "$dir"
printf '%s\n' "$dir"
)sh";
    auto created = withoutNewline(
        checkedOn(host, {"sh", "-c", initScript, "sds-vm-overlays-init", uid},
                  "Could not prepare the VM overlays directory"));
    const std::string expectedPrefix = "/dev/shm/sds-vm-overlays-" + uid + "-";
    if (created.rfind(expectedPrefix, 0) != 0 || created.size() <= expectedPrefix.size()) {
        throw std::runtime_error("Unexpected VM overlays directory returned by " + host.name() + ": " + created);
    }
    rememberAutoVmOverlaysDir(host.name(), created, epoch);
    return created;
}

const std::vector<std::string>& jobSandboxDevices()
{
    // KVM runs VM jobs' guests; the network tap device lets a test connect a network namespace of its own, as
    // pasta does for SeedDesk's application sandboxes.
    static const std::vector<std::string> devices{"/dev/kvm", "/dev/net/tun"};
    return devices;
}

std::string jobSandboxDevicesText()
{
    std::string text;
    for (const auto& device : jobSandboxDevices()) {
        if (!text.empty()) {
            text.push_back(':');
        }
        text += device;
    }
    return text;
}

DirtyOverlay captureDirtyOverlay(const std::string& checkoutPath)
{
    DirtyOverlay overlay;
    // A nested repository's own uncommitted changes are never taken: a job's clone holds no files of it.
    const auto status = runTreeGit(treeGit(PlannedTree::open(checkoutPath),
                                           {"status", "--porcelain=v1", "-z", "--untracked-files=all",
                                            "--ignore-submodules=dirty"},
                                           {GitPlace::WorkTree}));
    if (status.status != 0) {
        throw std::runtime_error("Could not inspect dirty state of " + checkoutPath + ": " + status.said());
    }
    const auto isReservedMountPath = [](std::string_view p) {
        return p == "target" || p.rfind("target/", 0) == 0 ||
            p == ".artifacts" || p.rfind(".artifacts/", 0) == 0 ||
            p == "tests/vm/cache" || p.rfind("tests/vm/cache/", 0) == 0 ||
            p == "tests/vm/artifacts" || p.rfind("tests/vm/artifacts/", 0) == 0;
    };
    std::set<std::string> modified;
    std::set<std::string> deleted;
    const std::string& raw = status.text;
    std::size_t pos = 0;
    while (pos < raw.size()) {
        const auto nul = raw.find('\0', pos);
        if (nul == std::string::npos || nul < pos + 4) {
            break;
        }
        const char x = raw[pos];
        const char y = raw[pos + 1];
        const std::string path = raw.substr(pos + 3, nul - (pos + 3));
        pos = nul + 1;
        std::string origPath;
        if (x == 'R' || x == 'C' || y == 'R' || y == 'C') {
            const auto nul2 = raw.find('\0', pos);
            if (nul2 == std::string::npos) {
                break;
            }
            origPath = raw.substr(pos, nul2 - pos);
            pos = nul2 + 1;
            if ((x == 'R' || y == 'R') && validRelativeSubpath(origPath) && !isReservedMountPath(origPath)) {
                deleted.insert(origPath);
            }
        }
        if (!validRelativeSubpath(path) || isReservedMountPath(path)) {
            continue;
        }
        std::error_code ec;
        const auto fullPath = std::filesystem::path(checkoutPath) / path;
        const auto st = std::filesystem::symlink_status(fullPath, ec);
        if (ec || !std::filesystem::exists(st)) {
            deleted.insert(path);
        } else if (std::filesystem::is_directory(st)) {
            // A tracked non-directory entry (file/symlink) was replaced by a directory on disk:
            // remove the old non-directory path before extracting the files inside the new directory.
            if (x == 'D' || y == 'D') {
                deleted.insert(path);
            }
        } else {
            // Remove any conflicting pre-existing file/directory/symlink at `path` before unpacking.
            deleted.insert(path);
            modified.insert(path);
        }
    }
    overlay.deletedPaths.assign(deleted.begin(), deleted.end());
    if (!modified.empty()) {
        std::string pathList;
        for (const auto& p : modified) {
            pathList += p;
            pathList.push_back('\0');
        }
        auto archived = runLocal({"tar", "-C", checkoutPath, "--null", "-T", "-", "-cf", "-"}, pathList);
        if (archived.status != 0) {
            throw std::runtime_error("Could not archive dirty files from " + checkoutPath + ": " + archived.said());
        }
        overlay.tarBytes.swap(archived.text);
    }
    return overlay;
}

DirtyOverlay captureDirectorySnapshot(const std::string& directoryPath)
{
    DirtyOverlay overlay;
    const auto listed = runLocal({"find", directoryPath, "-mindepth", "1", "-maxdepth", "1",
                                  "!", "-name", ".git", "!", "-name", "target", "!", "-name", ".artifacts",
                                  "-printf", "%P\\0"});
    if (listed.status != 0) {
        throw std::runtime_error("Could not list directory " + directoryPath + ": " + listed.said());
    }
    if (listed.text.empty()) {
        return overlay;
    }
    auto archived = runLocal({"tar", "-C", directoryPath, "--null", "-T", "-", "-cf", "-"}, listed.text);
    if (archived.status != 0) {
        throw std::runtime_error("Could not archive directory " + directoryPath + ": " + archived.said());
    }
    overlay.tarBytes.swap(archived.text);
    return overlay;
}

std::vector<std::string> overlaySandboxCommand(const std::string& snapshotDir,
                                               const std::vector<std::string>& command)
{
    // Matches compilerStorePassCommand namespaces; `/` is remounted read-only with no tmpfs so
    // writes outside the checkout fail loudly. Fresh /proc hides host /proc/<pid>/root links that
    // would escape the read-only root.
    auto sandboxed = userNamespacePrefix();
    sandboxed.insert(sandboxed.end(), {"/usr/bin/bwrap", "--unshare-user", "--unshare-ipc", "--unshare-pid",
                                       "--unshare-uts", "--unshare-net", "--die-with-parent", "--new-session",
                                       "--clearenv"});
    const auto systemRoot = systemFoldersRoot();
    sandboxed.insert(sandboxed.end(), systemRoot.begin(), systemRoot.end());
    sandboxed.insert(sandboxed.end(), {"--dev", "/dev", "--proc", "/proc", "--bind", snapshotDir, snapshotDir,
                                       "--remount-ro", "/", "--setenv", "PATH", "/usr/local/bin:/usr/bin:/bin",
                                       "--setenv", "LC_ALL", "C.UTF-8", "--chdir", snapshotDir, "--"});
    sandboxed.insert(sandboxed.end(), command.begin(), command.end());
    return sandboxed;
}

void applyDirtyOverlay(const Host& host, const std::string& snapshotDir, const DirtyOverlay& overlay, bool sandboxed)
{
    const auto confined = [&](const std::vector<std::string>& command) {
        return sandboxed ? overlaySandboxCommand(snapshotDir, command) : command;
    };
    if (!overlay.deletedPaths.empty()) {
        constexpr std::size_t chunkSize = 200;
        for (std::size_t offset = 0; offset < overlay.deletedPaths.size(); offset += chunkSize) {
            std::vector<std::string> rmCmd{"rm", "-rf", "--"};
            const auto end = std::min(offset + chunkSize, overlay.deletedPaths.size());
            for (std::size_t i = offset; i < end; ++i) {
                const auto& rel = overlay.deletedPaths[i];
                if (!validRelativeSubpath(rel)) {
                    throw std::runtime_error("Unsafe dirty overlay path: " + rel);
                }
                rmCmd.push_back(snapshotDir + "/" + rel);
            }
            checkedOn(host, confined(rmCmd), "Could not remove deleted dirty worktree paths");
        }
    }
    if (!overlay.tarBytes.empty()) {
        checkedOn(host, confined({"tar", "-C", snapshotDir, "--no-same-owner", "--unlink-first", "-xf", "-"}),
                  "Could not unpack dirty worktree snapshot", overlay.tarBytes);
    }
}

std::vector<std::string> checkoutMountFolders(const std::vector<std::string>& appTargets)
{
    // Keep in step with `checkoutBinds`: a new bind below the job's checkout names its place, and the folders above
    // it, here too. The test of the sandbox's binds fails, naming the path, until both agree.
    std::vector<std::string> folders{"target",   ".artifacts",     ".artifacts/failure-evidence", "tests",
                                     "tests/vm", "tests/vm/cache", "tests/vm/artifacts"};
    if (!appTargets.empty()) {
        folders.push_back("apps");
        for (const auto& app : appTargets) {
            folders.push_back("apps/" + app);
            folders.push_back("apps/" + app + "/target");
        }
    }
    return folders;
}

void requireRealMountFolders(const Host& host, const std::string& snapshotDir,
                             const std::vector<std::string>& appTargets)
{
    // Ubuntu bubblewrap 0.9.0 creates missing bind targets by path post-pivot, so a symlink along a
    // mount path escapes the sandbox (docs/agents/reference/HOST_DISTRIBUTIONS.md). Parents are
    // checked before children so no check traverses a symlink.
    constexpr auto script = R"sh(
cd -- "$0" || exit 1
for p; do
    if [ -L "$p" ] || [ ! -d "$p" ]; then
        printf '%s\n' "The request's changes make $p something other than a folder, so the job's sandbox cannot be set up there" >&2
        exit 1
    fi
done
)sh";
    std::vector<std::string> command{"sh", "-c", script, snapshotDir};
    const auto folders = checkoutMountFolders(appTargets);
    command.insert(command.end(), folders.begin(), folders.end());
    checkedOn(host, command, "Could not prepare the execution workspace");
}

namespace {

// The tool sandbox's folder check, `crates/seeddesk-tool-sandbox/src/held_places_check.sh`, compiled in from that one
// file (the Makefile wraps it as a raw string), so SDScheduler's export sandbox and the tool sandbox always run the
// same check. A change to that file rebuilds and retests SDScheduler too.
constexpr const char* kHeldPlacesCheck =
#include "held_places_check.inc"
    ;

struct ExportSandboxState
{
    std::mutex mutex;
    std::string bwrapPath = "/usr/bin/bwrap";
    ExportHookForTest hook;
};

ExportSandboxState& exportSandboxState()
{
    static ExportSandboxState state;
    return state;
}

std::string exportSandboxBinary()
{
    auto& state = exportSandboxState();
    const std::lock_guard lock(state.mutex);
    return state.bwrapPath;
}

void exportStepForTest(ExportStepForTest step, const std::filesystem::path& folder, const std::string& stagingName)
{
    ExportHookForTest hook;
    {
        auto& state = exportSandboxState();
        const std::lock_guard lock(state.mutex);
        hook = state.hook;
    }
    if (hook) {
        hook(step, folder, stagingName);
    }
}

std::uint64_t mountIdOf(int fd, const std::filesystem::path& path)
{
    struct statx info{};
    if (statx(fd, "", AT_EMPTY_PATH, STATX_MNT_ID, &info) != 0) {
        throw std::runtime_error("Could not inspect " + path.string() + ": " + std::strerror(errno));
    }
    if ((info.stx_mask & STATX_MNT_ID) == 0) {
        throw std::runtime_error("Could not inspect " + path.string() + ": the kernel names no mount");
    }
    return info.stx_mnt_id;
}

std::pair<dev_t, ino_t> identityOf(int fd, const std::filesystem::path& path)
{
    struct stat info{};
    if (fstat(fd, &info) != 0) {
        throw std::runtime_error("Could not inspect " + path.string() + ": " + std::strerror(errno));
    }
    return {info.st_dev, info.st_ino};
}

std::runtime_error standsInTheWay(const std::filesystem::path& path)
{
    return std::runtime_error("a symbolic link or file stands in the export destination: " + path.string());
}

}

HeldFolder::~HeldFolder()
{
    if (descriptor >= 0) {
        close(descriptor);
    }
}

HeldFolder::HeldFolder(HeldFolder&& other) noexcept
    : descriptor(std::exchange(other.descriptor, -1)), where(std::move(other.where))
{
}

HeldFolder& HeldFolder::operator=(HeldFolder&& other) noexcept
{
    if (this != &other) {
        if (descriptor >= 0) {
            close(descriptor);
        }
        descriptor = std::exchange(other.descriptor, -1);
        where = std::move(other.where);
    }
    return *this;
}

HeldFolder openExportFolder(const std::filesystem::path& exportDir, const std::filesystem::path& below,
                            const CallerFolder* caller)
{
    if (exportDir.empty() || !exportDir.is_absolute()) {
        throw std::runtime_error("Export destination must be an absolute directory path");
    }
    const bool restricted = caller != nullptr && caller->restricted;
    const auto target = below.empty() || below == "." ? exportDir : exportDir / below;
    const auto leftCallerFolder = [&] {
        return std::runtime_error(target.string() +
                                  " is no longer inside the folder the requesting program could write, so nothing "
                                  "was placed in it");
    };
    HeldFolder current(open("/", O_PATH | O_DIRECTORY | O_CLOEXEC), "/");
    if (current.fd() < 0) {
        throw std::system_error(errno, std::generic_category(), "Cannot open /");
    }
    const auto enter = [&](const std::filesystem::path& part, bool create) {
        const auto name = part.string();
        if (name.empty() || name == ".") {
            return false;
        }
        const auto at = current.path() / part;
        if (name == ".." || name.find('/') != std::string::npos) {
            throw std::runtime_error("Export destination must name its folders plainly: " + at.string());
        }
        constexpr int flags = O_PATH | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC;
        int next = openat(current.fd(), name.c_str(), flags);
        if (next < 0 && errno == ENOENT) {
            if (!create) {
                throw leftCallerFolder();
            }
            // EEXIST: another export made that folder meanwhile. It is opened the same way, so a link there still
            // fails.
            if (mkdirat(current.fd(), name.c_str(), 0777) != 0 && errno != EEXIST) {
                throw std::runtime_error("Could not create " + at.string() + ": " + std::strerror(errno));
            }
            next = openat(current.fd(), name.c_str(), flags);
        }
        if (next < 0) {
            if (errno == ENOTDIR || errno == ELOOP) {
                throw standsInTheWay(at);
            }
            throw std::runtime_error("Could not open " + at.string() + ": " + std::strerror(errno));
        }
        current = HeldFolder(next, at);
        return true;
    };
    // A restricted caller's export folder exists (it was judged): nothing is made on the way to it.
    for (const auto& part : exportDir.relative_path()) {
        enter(part, !restricted);
    }
    if (restricted && identityOf(current.fd(), current.path()) != std::pair{caller->device, caller->inode}) {
        throw leftCallerFolder();
    }
    for (const auto& part : below) {
        // Below the judged folder, a restricted caller's export never crosses into a mount that only SDScheduler's
        // view holds. A sandbox binds its checkout whole, so an honest export never crosses one.
        if (enter(part, true) && restricted && mountIdOf(current.fd(), current.path()) != caller->mountId) {
            throw leftCallerFolder();
        }
    }
    return current;
}

std::vector<std::string> heldPlacesCheckCommand(const std::vector<HeldPlace>& places,
                                                const std::vector<std::string>& command)
{
    if (places.empty()) {
        throw std::runtime_error("Held-places check requires at least one place");
    }
    std::vector<std::string> checked{"/usr/bin/sh", "-c", kHeldPlacesCheck, "check",
                                     std::to_string(places.size())};
    checked.reserve(checked.size() + 2 * places.size() + command.size());
    for (const auto& place : places) {
        checked.push_back(place.path);
        checked.push_back(std::to_string(place.device) + ":" + std::to_string(place.inode));
    }
    checked.insert(checked.end(), command.begin(), command.end());
    return checked;
}

std::vector<std::string> exportSandboxCommand(int heldFd, const std::filesystem::path& folderPath,
                                              const std::vector<std::string>& command)
{
    const auto [device, inode] = identityOf(heldFd, folderPath);
    const auto folder = folderPath.string();
    // Whole system folders only: a root built from a listing of the host's root fails to start once a listed entry is
    // gone, and package managers add and remove entries there at any time.
    auto sandbox = userNamespacePrefix();
    sandbox.insert(sandbox.end(), {exportSandboxBinary(), "--unshare-user", "--unshare-ipc", "--unshare-pid",
                                   "--unshare-uts", "--unshare-net", "--die-with-parent", "--new-session",
                                   "--clearenv", "--ro-bind", "/usr", "/usr", "--ro-bind", "/etc", "/etc"});
    for (const char* system : {"/bin", "/sbin", "/lib", "/lib32", "/lib64", "/libx32"}) {
        sandbox.insert(sandbox.end(), {"--ro-bind-try", system, system});
    }
    // The private folders come before the bind, so a held folder below /tmp or /run is mounted into them rather than
    // hidden by them. The root bubblewrap builds stays unwritable.
    sandbox.insert(sandbox.end(), {"--dev", "/dev", "--proc", "/proc", "--tmpfs", "/tmp", "--tmpfs", "/var/tmp",
                                   "--tmpfs", "/run", "--bind-fd", "3", folder, "--remount-ro", "/", "--chdir",
                                   folder, "--setenv", "PATH", "/usr/bin:/bin", "--setenv", "LC_ALL", "C.UTF-8",
                                   "--"});
    const auto checked = heldPlacesCheckCommand({HeldPlace{folder, device, inode}}, command);
    sandbox.insert(sandbox.end(), checked.begin(), checked.end());
    return sandbox;
}

ScopedExportSandboxBinaryForTest::ScopedExportSandboxBinaryForTest(std::string bwrapPath)
{
    auto& state = exportSandboxState();
    const std::lock_guard lock(state.mutex);
    previous = std::exchange(state.bwrapPath, std::move(bwrapPath));
}

ScopedExportSandboxBinaryForTest::~ScopedExportSandboxBinaryForTest()
{
    auto& state = exportSandboxState();
    const std::lock_guard lock(state.mutex);
    state.bwrapPath = std::move(previous);
}

ScopedExportHookForTest::ScopedExportHookForTest(ExportHookForTest hook)
{
    auto& state = exportSandboxState();
    const std::lock_guard lock(state.mutex);
    state.hook = std::move(hook);
}

ScopedExportHookForTest::~ScopedExportHookForTest()
{
    auto& state = exportSandboxState();
    const std::lock_guard lock(state.mutex);
    state.hook = nullptr;
}

namespace {

std::runtime_error callerRefusal(const std::filesystem::path& path, const std::string& reason)
{
    return std::runtime_error("must name a folder the requesting program can write itself: " + path.string() + " " +
                              reason);
}

int openFolderBeneath(int dirfd, const std::filesystem::path& path, std::uint64_t resolve)
{
    open_how how{};
    how.flags = O_PATH | O_DIRECTORY | O_CLOEXEC;
    how.resolve = resolve;
    return static_cast<int>(syscall(SYS_openat2, dirfd, path.c_str(), &how, sizeof how));
}

// Whether the process a pidfd names still runs: one that exited is gone, and so is a zombie, which still takes a
// signal but holds no root any more. A pidfd turns readable once its process exits.
bool processStillRuns(int pidfd)
{
    if (pidfd < 0 || syscall(SYS_pidfd_send_signal, pidfd, 0, nullptr, 0) != 0) {
        return false;
    }
    pollfd exited{pidfd, POLLIN, 0};
    return poll(&exited, 1, 0) == 0;
}

std::optional<std::pair<dev_t, ino_t>> pathIdentity(const std::string& path)
{
    struct stat info{};
    if (stat(path.c_str(), &info) != 0) {
        return std::nullopt;
    }
    return std::pair{info.st_dev, info.st_ino};
}

std::optional<std::string> readBoundedProcFile(const std::string& path, std::size_t maxBytes)
{
    const int fd = open(path.c_str(), O_RDONLY | O_CLOEXEC);
    if (fd < 0) {
        return std::nullopt;
    }
    const FileDescriptor held(fd);
    std::string content;
    std::array<char, 8192> chunk{};
    while (true) {
        const ssize_t got = read(held.get(), chunk.data(), chunk.size());
        if (got < 0) {
            if (errno == EINTR) {
                continue;
            }
            return std::nullopt;
        }
        if (got == 0) {
            return content;
        }
        if (content.size() + static_cast<std::size_t>(got) > maxBytes) {
            return std::nullopt;
        }
        content.append(chunk.data(), static_cast<std::size_t>(got));
    }
}

std::optional<ProcessRelation> parseProcStatusRelation(std::string_view statusText)
{
    bool hasParent = false;
    pid_t parent = 0;
    std::size_t namespaceDepth = 0;
    std::size_t pos = 0;
    while (pos < statusText.size()) {
        std::size_t end = statusText.find('\n', pos);
        if (end == std::string_view::npos) {
            end = statusText.size();
        }
        const std::string_view line = statusText.substr(pos, end - pos);
        pos = end + 1;
        if (line.rfind("PPid:", 0) == 0) {
            std::string_view rest = line.substr(5);
            while (!rest.empty() && (rest.front() == ' ' || rest.front() == '\t')) {
                rest.remove_prefix(1);
            }
            std::size_t digits = 0;
            while (digits < rest.size() && std::isdigit(static_cast<unsigned char>(rest[digits]))) {
                ++digits;
            }
            if (digits > 0) {
                long long parsed = 0;
                const auto [ptr, ec] = std::from_chars(rest.data(), rest.data() + digits, parsed);
                if (ec == std::errc{} && ptr == rest.data() + digits && parsed >= 0) {
                    parent = static_cast<pid_t>(parsed);
                    hasParent = true;
                }
            }
        } else if (line.rfind("NSpid:", 0) == 0) {
            std::string_view rest = line.substr(6);
            std::size_t count = 0;
            bool valid = true;
            std::size_t i = 0;
            while (i < rest.size()) {
                while (i < rest.size() && (rest[i] == ' ' || rest[i] == '\t' || rest[i] == '\r')) {
                    ++i;
                }
                if (i >= rest.size()) {
                    break;
                }
                const std::size_t start = i;
                while (i < rest.size() && rest[i] != ' ' && rest[i] != '\t' && rest[i] != '\r') {
                    if (!std::isdigit(static_cast<unsigned char>(rest[i]))) {
                        valid = false;
                    }
                    ++i;
                }
                if (i > start) {
                    ++count;
                }
            }
            if (valid && count > 0) {
                namespaceDepth = count;
            }
        }
    }
    if (!hasParent || namespaceDepth == 0) {
        return std::nullopt;
    }
    return ProcessRelation{parent, namespaceDepth};
}

RequestIdentityFields parseOuterEnvironIdentity(std::string_view environBytes)
{
    std::size_t chatCount = 0;
    std::size_t kindCount = 0;
    std::size_t attemptCount = 0;
    std::string_view chatVal;
    std::string_view kindVal;
    std::string_view attemptVal;

    std::size_t pos = 0;
    while (pos < environBytes.size()) {
        std::size_t end = environBytes.find('\0', pos);
        if (end == std::string_view::npos) {
            end = environBytes.size();
        }
        const std::string_view entry = environBytes.substr(pos, end - pos);
        pos = end + 1;
        const std::size_t eq = entry.find('=');
        if (eq == std::string_view::npos) {
            continue;
        }
        const std::string_view key = entry.substr(0, eq);
        const std::string_view val = entry.substr(eq + 1);
        if (key == "SEEDDESK_SDSCHEDULER_CHAT_ID") {
            ++chatCount;
            chatVal = val;
        } else if (key == "SEEDDESK_SDSCHEDULER_REQUEST_KIND") {
            ++kindCount;
            kindVal = val;
        } else if (key == "SEEDDESK_GATE_ATTEMPT_ID") {
            ++attemptCount;
            attemptVal = val;
        }
    }

    RequestIdentityFields identity;
    if (chatCount == 1) {
        std::string value(chatVal);
        if (validChatId(value)) {
            identity.chatId = std::move(value);
        }
    }
    if (kindCount == 1) {
        std::string value(kindVal);
        if (validRequestKind(value)) {
            identity.requestKind = std::move(value);
        }
    }
    if (attemptCount == 1 && !attemptVal.empty()) {
        std::string value(attemptVal);
        if (validAttemptId(value)) {
            identity.attemptId = std::move(value);
        }
    }
    if (identity.chatId.empty() && identity.requestKind.empty()) {
        RequestIdentityFields unconfirmed;
        unconfirmed.requestKind = "unconfirmed";
        return unconfirmed;
    }
    return identity;
}

} // namespace

int openCallerFolder(int callerRoot, const std::filesystem::path& path, CallerFolderNeed need,
                     std::filesystem::path& found)
{
    auto at = need == CallerFolderNeed::Folder ? path : path.parent_path();
    while (true) {
        const int fd = openFolderBeneath(callerRoot, at, RESOLVE_IN_ROOT | RESOLVE_NO_SYMLINKS | RESOLVE_NO_MAGICLINKS);
        if (fd >= 0) {
            found = at;
            return fd;
        }
        const int error = errno;
        if (error == ENOENT && need == CallerFolderNeed::NearestFolder && at.has_relative_path()) {
            at = at.parent_path();
            continue;
        }
        if (error == ENOENT) {
            throw callerRefusal(path, "does not exist for the requesting program");
        }
        if (error == ELOOP) {
            throw callerRefusal(path, "is reached through a symbolic link");
        }
        if (error == ENOTDIR) {
            throw callerRefusal(path, "is not a folder");
        }
        throw callerRefusal(path, std::string("cannot be opened: ") + std::strerror(error));
    }
}

CallerFolder callerFolderFor(pid_t pid, int pidfd, const std::filesystem::path& path, CallerFolderNeed need)
{
    const auto proc = "/proc/" + std::to_string(pid);
    const auto ownNamespace = pathIdentity("/proc/self/ns/mnt");
    const auto ownRoot = pathIdentity("/");
    const auto theirNamespace = pathIdentity(proc + "/ns/mnt");
    const auto theirRoot = pathIdentity(proc + "/root");
    if (ownNamespace && ownRoot && ownNamespace == theirNamespace && ownRoot == theirRoot && processStillRuns(pidfd)) {
        return {};
    }
    // The root is opened first and the process's identity checked after: a root opened through a process number that
    // a later process took over is never used.
    const int rootFd = open((proc + "/root").c_str(), O_PATH | O_DIRECTORY | O_CLOEXEC);
    const int rootError = errno;
    const HeldFolder root(rootFd, proc + "/root");
    // A process on its way out has no root any more before its pidfd says it exited.
    if (!processStillRuns(pidfd) || (rootFd < 0 && rootError == ENOENT)) {
        throw callerRefusal(path, "cannot be judged: the requesting process ended");
    }
    if (root.fd() < 0) {
        throw callerRefusal(path, std::string("cannot be judged: ") + std::strerror(rootError));
    }
    std::filesystem::path found;
    const HeldFolder theirs(openCallerFolder(root.fd(), path, need, found), path);
    struct statvfs space{};
    if (fstatvfs(theirs.fd(), &space) != 0) {
        throw callerRefusal(path, std::string("cannot be inspected: ") + std::strerror(errno));
    }
    if ((space.f_flag & ST_RDONLY) != 0) {
        throw callerRefusal(path, "is read-only for the requesting program");
    }
    const HeldFolder own(openFolderBeneath(AT_FDCWD, found, RESOLVE_NO_SYMLINKS | RESOLVE_NO_MAGICLINKS), found);
    if (own.fd() < 0 || identityOf(own.fd(), found) != identityOf(theirs.fd(), found)) {
        throw callerRefusal(path, "is not the same folder for the requesting program as for SDScheduler");
    }
    const auto [device, inode] = identityOf(own.fd(), found);
    return {true, found, device, inode, mountIdOf(own.fd(), found)};
}

const ProcessView& defaultProcessView()
{
    static const ProcessView view{
        [](pid_t pid) -> std::optional<ProcessRelation> {
            constexpr std::size_t kMaxStatusBytes = 64 * 1024;
            const auto text = readBoundedProcFile("/proc/" + std::to_string(pid) + "/status", kMaxStatusBytes);
            if (!text) {
                return std::nullopt;
            }
            return parseProcStatusRelation(*text);
        },
        [](pid_t pid) -> int { return static_cast<int>(syscall(SYS_pidfd_open, pid, 0)); },
        [](int fd) {
            if (fd >= 0) {
                close(fd);
            }
        },
        [](int fd) -> bool { return processStillRuns(fd); },
        [](pid_t pid) -> bool {
            const auto own = pathIdentity("/proc/self/ns/user");
            const auto theirs = pathIdentity("/proc/" + std::to_string(pid) + "/ns/user");
            return own && theirs && *own == *theirs;
        },
        [](pid_t pid) -> std::optional<std::string> {
            constexpr std::size_t kMaxEnvironBytes = 8 * 1024 * 1024;
            return readBoundedProcFile("/proc/" + std::to_string(pid) + "/environ", kMaxEnvironBytes);
        },
    };
    return view;
}

std::optional<RequestIdentityFields> callerIdentityFor(const PeerProcess& caller, const ProcessView& view)
{
    const auto unconfirmed = [] {
        RequestIdentityFields out;
        out.requestKind = "unconfirmed";
        return out;
    };
    if (caller.pid <= 0 || caller.pidfd < 0 || !view.relation || !view.hold || !view.stillRuns ||
        !view.sameUserNamespace || !view.environment) {
        return unconfirmed();
    }

    struct HeldHandle
    {
        int handle = -1;
        bool owned = false;
        const std::function<void(int)>* release = nullptr;

        HeldHandle() = default;
        HeldHandle(int h, bool own, const std::function<void(int)>* rel) noexcept
            : handle(h), owned(own), release(rel)
        {}
        ~HeldHandle() { reset(); }
        HeldHandle(const HeldHandle&) = delete;
        HeldHandle& operator=(const HeldHandle&) = delete;
        HeldHandle(HeldHandle&& other) noexcept
            : handle(other.handle), owned(other.owned), release(other.release)
        {
            other.handle = -1;
            other.owned = false;
        }
        HeldHandle& operator=(HeldHandle&& other) noexcept
        {
            if (this != &other) {
                reset();
                handle = other.handle;
                owned = other.owned;
                release = other.release;
                other.handle = -1;
                other.owned = false;
            }
            return *this;
        }
        void reset() noexcept
        {
            if (owned && handle >= 0 && release && *release) {
                (*release)(handle);
            }
            handle = -1;
            owned = false;
        }
    };

    constexpr std::size_t kMaxSteps = 1024;
    pid_t currentPid = caller.pid;
    HeldHandle currentHandle(caller.pidfd, false, &view.release);
    bool isCaller = true;

    const auto restartFromCaller = [&] {
        currentHandle.reset();
        currentPid = caller.pid;
        currentHandle = HeldHandle(caller.pidfd, false, &view.release);
        isCaller = true;
    };

    for (std::size_t step = 0; step < kMaxSteps; ++step) {
        const auto relation = view.relation(currentPid);
        if (!view.stillRuns(currentHandle.handle)) {
            if (isCaller) {
                return unconfirmed();
            }
            restartFromCaller();
            continue;
        }
        if (!relation || relation->namespaceDepth == 0) {
            return unconfirmed();
        }
        if (relation->namespaceDepth == 1) {
            if (isCaller) {
                if (view.sameUserNamespace(currentPid) && view.stillRuns(currentHandle.handle)) {
                    return std::nullopt;
                }
                return unconfirmed();
            }
            const auto env = view.environment(currentPid);
            if (!view.stillRuns(currentHandle.handle)) {
                restartFromCaller();
                continue;
            }
            if (!env) {
                return unconfirmed();
            }
            return parseOuterEnvironIdentity(*env);
        }
        if (relation->parent <= 0 || relation->parent == currentPid) {
            return unconfirmed();
        }
        HeldHandle parentHandle(view.hold(relation->parent), true, &view.release);
        const auto rechecked = view.relation(currentPid);
        if (!view.stillRuns(currentHandle.handle)) {
            if (isCaller) {
                return unconfirmed();
            }
            restartFromCaller();
            continue;
        }
        if (!rechecked || rechecked->parent != relation->parent) {
            restartFromCaller();
            continue;
        }
        if (parentHandle.handle < 0) {
            return unconfirmed();
        }
        currentPid = relation->parent;
        currentHandle = std::move(parentHandle);
        isCaller = false;
    }
    return unconfirmed();
}

void validateExtractedTreeNoEscape(const std::filesystem::path& root, ExtractedTreeCheck check)
{
    std::error_code ec;
    const auto normRoot = root.lexically_normal();
    // A root named with a trailing slash (a held folder's /proc/self/fd/N/, followed to the folder it holds) holds
    // the same entries as without it.
    const auto withinRoot = normRoot.has_filename() ? normRoot : normRoot.parent_path();
    const auto checkEntry = [&](const std::filesystem::path& entryPath) {
        std::error_code stEc;
        const auto st = std::filesystem::symlink_status(entryPath, stEc);
        if (stEc) {
            throw std::runtime_error("Could not inspect extracted entry: " + entryPath.string());
        }
        if (check == ExtractedTreeCheck::FilesAndDirectoriesOnly) {
            // What another machine sent is taken as plain data: folders and files of its own, nothing that
            // points elsewhere on this machine or shares a file with something outside the tree.
            if (std::filesystem::is_directory(st)) {
                return;
            }
            if (!std::filesystem::is_regular_file(st)) {
                throw std::runtime_error("Refusing a link or special file sent by another machine: " +
                                         entryPath.string());
            }
            struct stat info{};
            if (lstat(entryPath.c_str(), &info) != 0 || info.st_nlink != 1) {
                throw std::runtime_error("Refusing a hard-linked file sent by another machine: " + entryPath.string());
            }
            return;
        }
        if (std::filesystem::is_symlink(st)) {
            const auto target = std::filesystem::read_symlink(entryPath, stEc);
            if (stEc || target.empty() || target.is_absolute()) {
                throw std::runtime_error("Refusing unsafe absolute symlink in extracted tree: " + entryPath.string());
            }
            const auto resolved = (entryPath.parent_path() / target).lexically_normal();
            if (!isWithin(resolved, withinRoot)) {
                throw std::runtime_error("Refusing escaping symlink in extracted tree: " + entryPath.string());
            }
            return;
        }
        if (!std::filesystem::is_regular_file(st) && !std::filesystem::is_directory(st)) {
            throw std::runtime_error("Refusing special file in extracted tree: " + entryPath.string());
        }
    };
    checkEntry(normRoot);
    if (std::filesystem::is_directory(std::filesystem::symlink_status(normRoot, ec))) {
        for (std::filesystem::recursive_directory_iterator it(normRoot, std::filesystem::directory_options::none, ec),
             end;
             !ec && it != end; it.increment(ec)) {
            checkEntry(it->path());
        }
        if (ec) {
            throw std::runtime_error("Could not traverse extracted tree: " + ec.message());
        }
    }
}

std::string remoteSlicePrefix(const std::string& localSlicePrefix, const std::string& ownerTag)
{
    return localSlicePrefix + "h" + shortHash(ownerTag).substr(0, 8) + "p";
}

std::string remoteGitRef(const std::string& ownerTag, std::uint64_t requestId, const std::string& name)
{
    return "refs/sds/" + shortHash(ownerTag).substr(0, 12) + "/" + std::to_string(requestId) + "/" + name;
}

std::string escapeSystemdExecArg(std::string_view arg)
{
    std::string out;
    out.reserve(arg.size());
    for (const char ch : arg) {
        if (ch == '$') {
            out.push_back('$');
        }
        out.push_back(ch);
    }
    return out;
}

bool shouldExposeComponentStore(const TestCase& testCase, const Decision& decision) noexcept
{
    // A build continuing past a known security advisory neither plants its outputs for a gate to take nor takes
    // any: the store only ever holds what passed every check.
    return testCase.kind == "build" && !testCase.adHoc && !decision.dirtyRun && !decision.personOverride();
}

bool shouldExposeComponentStoreReadOnly(const TestCase& testCase, const Decision& decision) noexcept
{
    // Ad-hoc commands and dirty builds can read checked builds from a read-only component store
    // (unable to plant outputs); builds overriding a known security advisory are excluded
    // completely.
    return !shouldExposeComponentStore(testCase, decision) && !decision.personOverride() &&
        (testCase.kind == "build" || testCase.adHoc);
}

namespace {

struct StreamPipeResult
{
    int producerStatus = 1;
    std::string producerErrors;
    int consumerStatus = 1;
    std::string consumerErrors;
};

// How many bytes a stream may carry, however often it is started again, and what it carried so far.
struct StreamBound
{
    std::uint64_t limit = 0;
    std::uint64_t carried = 0;
    bool exceeded = false;
};

// Copies `from` into `to` until it ends or the bound is reached, where it ends the process group `producer` leads. The
// bytes beyond the bound are never written. Closes both descriptors. Runs on a thread of its own: SIGPIPE is blocked
// on it, so a consumer that ended early is an ordinary write error there.
void relayWithinBound(int from, int to, pid_t producer, StreamBound& bound)
{
    sigset_t pipeSignal;
    sigemptyset(&pipeSignal);
    sigaddset(&pipeSignal, SIGPIPE);
    pthread_sigmask(SIG_BLOCK, &pipeSignal, nullptr);
    std::vector<char> buffer(64 * 1024);
    while (true) {
        const ssize_t count = read(from, buffer.data(), buffer.size());
        if (count < 0 && errno == EINTR) {
            continue;
        }
        if (count <= 0) {
            break;
        }
        if (static_cast<std::uint64_t>(count) > bound.limit - bound.carried) {
            bound.exceeded = true;
            kill(-producer, SIGKILL);
            break;
        }
        bound.carried += static_cast<std::uint64_t>(count);
        ssize_t written = 0;
        while (written < count) {
            const ssize_t wrote = write(to, buffer.data() + written, static_cast<std::size_t>(count - written));
            if (wrote < 0 && errno == EINTR) {
                continue;
            }
            if (wrote < 0) {
                break;
            }
            written += wrote;
        }
        if (written < count) {
            break;
        }
    }
    close(from);
    close(to);
}

// Streams producer stdout to consumer stdin in O(pipe buffer) RAM (direct pipe when bound is null,
// counted relay otherwise); consumer receives consumerHeldFolder as fd 3. Both spawn on the waiting
// thread for bwrap --die-with-parent.
StreamPipeResult runStreamingPipe(std::vector<std::string> producerArgs, std::vector<std::string> consumerArgs,
                                  StreamBound* bound, int consumerHeldFolder = -1)
{
    int streamPipe[2];
    int consumerPipe[2] = {-1, -1};
    int prodErr[2];
    int consErr[2];
    if (pipe2(streamPipe, O_CLOEXEC) != 0) {
        throw std::system_error(errno, std::generic_category(), "Cannot create stream pipe");
    }
    if (bound && pipe2(consumerPipe, O_CLOEXEC) != 0) {
        const int error = errno;
        close(streamPipe[0]);
        close(streamPipe[1]);
        throw std::system_error(error, std::generic_category(), "Cannot create stream pipe");
    }
    const auto closeConsumerPipe = [&] {
        if (bound) {
            close(consumerPipe[0]);
            close(consumerPipe[1]);
        }
    };
    if (pipe2(prodErr, O_CLOEXEC) != 0) {
        close(streamPipe[0]);
        close(streamPipe[1]);
        closeConsumerPipe();
        throw std::system_error(errno, std::generic_category(), "Cannot create producer stderr pipe");
    }
    if (pipe2(consErr, O_CLOEXEC) != 0) {
        for (const int fd : {streamPipe[0], streamPipe[1], prodErr[0], prodErr[1]}) {
            close(fd);
        }
        closeConsumerPipe();
        throw std::system_error(errno, std::generic_category(), "Cannot create consumer stderr pipe");
    }

    auto makeArgv = [](std::vector<std::string>& args) {
        std::vector<char*> argv;
        argv.reserve(args.size() + 1);
        for (auto& a : args) {
            argv.push_back(a.data());
        }
        argv.push_back(nullptr);
        return argv;
    };

    auto prodArgv = makeArgv(producerArgs);
    auto consArgv = makeArgv(consumerArgs);
    int consHeld = -1;
    try {
        consHeld = heldFolderForChild(consumerHeldFolder);
    } catch (...) {
        for (const int fd : {streamPipe[0], streamPipe[1], prodErr[0], prodErr[1], consErr[0], consErr[1]}) {
            close(fd);
        }
        closeConsumerPipe();
        throw;
    }

    posix_spawn_file_actions_t prodActions;
    posix_spawn_file_actions_init(&prodActions);
    posix_spawn_file_actions_addopen(&prodActions, STDIN_FILENO, "/dev/null", O_RDONLY, 0);
    posix_spawn_file_actions_adddup2(&prodActions, streamPipe[1], STDOUT_FILENO);
    posix_spawn_file_actions_adddup2(&prodActions, prodErr[1], STDERR_FILENO);

    posix_spawn_file_actions_t consActions;
    posix_spawn_file_actions_init(&consActions);
    posix_spawn_file_actions_adddup2(&consActions, bound ? consumerPipe[0] : streamPipe[0], STDIN_FILENO);
    posix_spawn_file_actions_addopen(&consActions, STDOUT_FILENO, "/dev/null", O_WRONLY, 0);
    posix_spawn_file_actions_adddup2(&consActions, consErr[1], STDERR_FILENO);
    if (consHeld >= 0) {
        posix_spawn_file_actions_adddup2(&consActions, consHeld, 3);
    }

    posix_spawnattr_t attr;
    posix_spawnattr_init(&attr);
    posix_spawnattr_setflags(&attr, POSIX_SPAWN_SETPGROUP);
    posix_spawnattr_setpgroup(&attr, 0);

    pid_t prodPid = -1;
    pid_t consPid = -1;
    const int prodSpawnErr = posix_spawnp(&prodPid, prodArgv.front(), &prodActions, &attr, prodArgv.data(), environ);
    const int consSpawnErr = (prodSpawnErr == 0)
        ? posix_spawnp(&consPid, consArgv.front(), &consActions, &attr, consArgv.data(), environ)
        : 0;

    posix_spawn_file_actions_destroy(&prodActions);
    posix_spawn_file_actions_destroy(&consActions);
    posix_spawnattr_destroy(&attr);
    if (consHeld >= 0) {
        close(consHeld);
    }

    if (bound) {
        close(consumerPipe[0]);
    } else {
        close(streamPipe[0]);
    }
    close(streamPipe[1]);
    close(prodErr[1]);
    close(consErr[1]);

    if (prodSpawnErr != 0 || consSpawnErr != 0) {
        if (bound) {
            close(streamPipe[0]);
            close(consumerPipe[1]);
        }
        close(prodErr[0]);
        close(consErr[0]);
        if (prodPid > 0) {
            kill(-prodPid, SIGKILL);
            static_cast<void>(waitFor(prodPid));
        }
        if (consPid > 0) {
            kill(-consPid, SIGKILL);
            static_cast<void>(waitFor(consPid));
        }
        const int err = prodSpawnErr != 0 ? prodSpawnErr : consSpawnErr;
        const auto& bin = prodSpawnErr != 0 ? producerArgs.front() : consumerArgs.front();
        throw std::runtime_error("Could not run " + bin + ": " + std::strerror(err));
    }

    StreamPipeResult res;
    std::thread relay;
    if (bound) {
        relay = std::thread([&] { relayWithinBound(streamPipe[0], consumerPipe[1], prodPid, *bound); });
    }
    std::thread prodErrReader([&] { res.producerErrors = readAll(prodErr[0]); });
    res.consumerErrors = readAll(consErr[0]);
    close(consErr[0]);
    prodErrReader.join();
    close(prodErr[0]);
    // Before the producer is reaped, so the relay never signals a process group that is no longer its own.
    if (relay.joinable()) {
        relay.join();
    }

    res.producerStatus = waitFor(prodPid);
    res.consumerStatus = waitFor(consPid);
    return res;
}

// Streams tar into extractInto inside folder's export sandbox; byteLimit counts across all
// connections.
// Reports changed before inspecting the producer, whose write then fails on the closed pipe.
void streamTarFromHost(const Host& host, const std::vector<std::string>& sourceTarArgs, const HeldFolder& folder,
                       const std::string& extractInto, int timeLimitSeconds, const std::string& what,
                       const std::string& changed, std::optional<std::uint64_t> byteLimit = std::nullopt)
{
    StreamBound bound{byteLimit.value_or(0)};
    const auto consumerArgs =
        exportSandboxCommand(folder.fd(), folder.path(), {"tar", "-C", extractInto, "--no-same-owner", "-xf", "-"});
    const auto stream = [&](std::vector<std::string> producer) {
        auto res = runStreamingPipe(std::move(producer), consumerArgs, byteLimit ? &bound : nullptr, folder.fd());
        if (res.consumerStatus == heldFolderChangedStatus) {
            throw std::runtime_error(changed);
        }
        if (bound.exceeded) {
            throw std::runtime_error(what + " from " + host.name() + ": it sent more than the " +
                                     formatBytes(static_cast<double>(*byteLimit)) + " its files may take");
        }
        return res;
    };
    const auto withLimit = [timeLimitSeconds](std::vector<std::string> cmd) {
        if (timeLimitSeconds > 0) {
            cmd.insert(cmd.begin(), {"timeout", "--kill-after=5", std::to_string(timeLimitSeconds)});
        }
        return cmd;
    };

    if (host.isLocal()) {
        const auto res = stream(withLimit(sourceTarArgs));
        if (res.producerStatus != 0) {
            throw std::runtime_error(what + " from " + host.name() + ": " +
                                     (res.producerErrors.empty() ? "tar exited with status " +
                                                                       std::to_string(res.producerStatus)
                                                                 : lastLine(res.producerErrors)));
        }
        if (res.consumerStatus != 0) {
            throw std::runtime_error("Could not unpack " + what + ": " +
                                     (res.consumerErrors.empty() ? "tar exited with status " +
                                                                       std::to_string(res.consumerStatus)
                                                                 : lastLine(res.consumerErrors)));
        }
        return;
    }

    StreamPipeResult lastRes;
    const auto out = overConnection(host.name(), [&](const std::vector<std::string>& options) {
        auto prodCmd = options;
        prodCmd.insert(prodCmd.end(), {"--", host.name(), joinCommand(sourceTarArgs)});
        lastRes = stream(withLimit(std::move(prodCmd)));
        CommandOutput cmdOut;
        cmdOut.status = lastRes.producerStatus;
        cmdOut.errors = lastRes.producerErrors;
        return cmdOut;
    });
    if (out.status != 0) {
        throw std::runtime_error(what + " from " + host.name() + ": " +
                                 (out.errors.empty() ? "exit status " + std::to_string(out.status) : out.said()));
    }
    if (lastRes.consumerStatus != 0) {
        throw std::runtime_error("Could not unpack " + what + ": " +
                                 (lastRes.consumerErrors.empty() ? "tar exited with status " +
                                                                       std::to_string(lastRes.consumerStatus)
                                                                 : lastLine(lastRes.consumerErrors)));
    }
}

std::shared_ptr<std::mutex> exportDirectoryMutex(const std::filesystem::path& destDir)
{
    static std::mutex registryMutex;
    static std::map<std::string, std::weak_ptr<std::mutex>> registry;
    std::error_code ec;
    const auto canonical = std::filesystem::weakly_canonical(destDir, ec);
    const std::string key = ec ? destDir.lexically_normal().string() : canonical.string();
    const std::lock_guard lock(registryMutex);
    auto& entry = registry[key];
    auto locked = entry.lock();
    if (!locked) {
        locked = std::make_shared<std::mutex>();
        entry = locked;
    }
    return locked;
}

}

ExtractedTreeCheck extractedTreeCheckFor(const Host& host) noexcept
{
    return host.isLocal() ? ExtractedTreeCheck::LinksWithinTree : ExtractedTreeCheck::FilesAndDirectoriesOnly;
}

std::string remoteBareRepoPath(const std::string& repositoriesDir, const std::string& checkoutName)
{
    if (checkoutName.empty()) {
        return repositoriesDir + "/seeddesk.git";
    }
    return repositoriesDir + "/assets/" + checkoutName + ".git";
}

namespace {

// Fixed export-sandbox scripts: names are passed as args (never in script text) and none exit with
// heldFolderChangedStatus.
// kRemoveStagingScript ($1: staging folder) makes it owner-writable before rm -rf.
constexpr const char* kRemoveStagingScript = "chmod -R u+rwX -- \"$1\" 2>/dev/null; rm -rf -- \"$1\" || exit 1";
// $1: the staged object, $2: its name in the held folder, $3: the staging folder. Replaces whatever stands at $2 (a
// folder without read or search right too: made writable to the owner first) by the staged object.
constexpr const char* kPlaceScript = R"sh(staged=$1 name=$2 staging=$3
if [ -L "$name" ]; then
    rm -f -- "$name" || exit 1
elif [ -e "$name" ]; then
    chmod -R u+rwX -- "$name" 2>/dev/null
    rm -rf -- "$name" || exit 1
fi
mv -T -- "$staged" "$name" || exit 1
chmod -R u+rwX -- "$staging" 2>/dev/null
rm -rf -- "$staging"
exit 0
)sh";
// Merges $1 into $2 ($3: staging) via hard links (same held folder), failing if a symlink occupies
// a target dir.
// Uses cp -R rather than cp -a so existing destination dirs keep their checkout mode and
// timestamps.
constexpr const char* kMergeEvidenceScript = R"sh(src=$1 dst=$2 staging=$3
if [ -e "$src" ] || [ -L "$src" ]; then
    find "$src" -type d -print0 | xargs -0 -r sh -c '
        src=$1 dst=$2; shift 2
        for d; do
            t=$dst${d#"$src"}
            if [ -L "$t" ]; then
                printf "%s\n" "a symbolic link stands in the export destination: $t" >&2
                exit 1
            fi
            if [ -e "$t" ] && [ ! -d "$t" ]; then
                rm -f -- "$t" || exit 1
            fi
        done' merge "$src" "$dst" || exit 1
    find "$src" -type f -print0 | xargs -0 -r sh -c '
        src=$1 dst=$2; shift 2
        for f; do
            t=$dst${f#"$src"}
            if [ -d "$t" ] && [ ! -L "$t" ]; then
                chmod -R u+rwX -- "$t" 2>/dev/null
                rm -rf -- "$t" || exit 1
            fi
        done' merge "$src" "$dst" || exit 1
    cp -R -l -P --remove-destination -T -- "$src" "$dst" || exit 1
fi
chmod -R u+rwX -- "$staging" 2>/dev/null
rm -rf -- "$staging"
exit 0
)sh";

// Runs `script` with `arguments` in an export sandbox on `folder`. A sandbox that found its folder changed fails with
// `changed`; any other failure with `what` and what the script said.
void runInExportSandbox(const HeldFolder& folder, const char* script, const std::vector<std::string>& arguments,
                        const std::string& what, const std::string& changed)
{
    std::vector<std::string> command{"sh", "-c", script, "export"};
    command.insert(command.end(), arguments.begin(), arguments.end());
    const auto out = runLocal(exportSandboxCommand(folder.fd(), folder.path(), command), {}, folder.fd());
    if (out.status == heldFolderChangedStatus) {
        throw std::runtime_error(changed);
    }
    if (out.status != 0) {
        throw std::runtime_error(what + ": " + out.said());
    }
}

// A staging folder made in a held folder with mkdirat and held itself. Unless it was placed, it is removed in an
// export sandbox on that folder; a removal the folder check refuses is left undone, as the staging folder then lies
// in the folder that was moved, or went with it.
class HeldStaging
{
public:
    HeldStaging(const HeldFolder& folder, const std::string& prefix)
        : parent(folder), stagingName(prefix + leaseToken())
    {
        if (mkdirat(folder.fd(), stagingName.c_str(), 0700) != 0) {
            throw std::runtime_error("Could not create " + (folder.path() / stagingName).string() + ": " +
                                     std::strerror(errno));
        }
        const int fd = openat(folder.fd(), stagingName.c_str(), O_PATH | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC);
        if (fd < 0) {
            const int error = errno;
            remove();
            throw std::runtime_error("Could not open " + (folder.path() / stagingName).string() + ": " +
                                     std::strerror(error));
        }
        held = HeldFolder(fd, folder.path() / stagingName);
    }

    ~HeldStaging()
    {
        if (!placed) {
            remove();
        }
    }

    HeldStaging(const HeldStaging&) = delete;
    HeldStaging& operator=(const HeldStaging&) = delete;

    const std::string& name() const noexcept { return stagingName; }
    int fd() const noexcept { return held.fd(); }
    // The staging folder as this process reaches it through its descriptor, with the trailing slash that follows the
    // descriptor's magic link to the folder it holds.
    std::filesystem::path inside() const { return "/proc/self/fd/" + std::to_string(held.fd()) + "/"; }
    std::string withArtifacts() const
    {
        if (mkdirat(held.fd(), ".artifacts", 0777) != 0) {
            throw std::runtime_error("Could not create " + (held.path() / ".artifacts").string() + ": " +
                                     std::strerror(errno));
        }
        return stagingName + "/.artifacts";
    }
    void release() noexcept { placed = true; }

private:
    void remove() noexcept
    {
        try {
            static_cast<void>(runLocal(exportSandboxCommand(parent.fd(), parent.path(),
                                                            {"sh", "-c", kRemoveStagingScript, "remove", stagingName}),
                                       {}, parent.fd()));
        } catch (...) {
        }
    }

    const HeldFolder& parent;
    std::string stagingName;
    HeldFolder held;
    bool placed = false;
};

std::string folderChanged(const std::string& what, const std::filesystem::path& folder, const char* action)
{
    return what + ": the folder " + folder.string() + " was changed while the " + action +
        " ran, so nothing was placed in it";
}

void validateFetchPaths(const std::string& sourceDir, const std::filesystem::path& destDir, bool restricted)
{
    if (sourceDir.empty() || sourceDir.front() != '/') {
        throw std::runtime_error("Artifact source path must be an absolute path");
    }
    if (destDir.empty() || !destDir.is_absolute() || !destDir.has_filename()) {
        throw std::runtime_error("Artifact destination path must be an absolute path");
    }
    std::error_code destEc;
    const auto destSt = std::filesystem::symlink_status(destDir, destEc);
    if (!destEc && std::filesystem::exists(destSt)) {
        if (restricted) {
            throw std::runtime_error(
                "Refusing to replace an existing artifact destination for a program in a sandbox; name a folder that "
                "does not exist yet: " +
                destDir.string());
        }
        if (std::filesystem::is_symlink(destSt)) {
            throw std::runtime_error("Refusing to overwrite symlink artifact destination: " + destDir.string());
        }
        if (!std::filesystem::is_directory(destSt) || !std::filesystem::is_empty(destDir, destEc) || destEc) {
            throw std::runtime_error("Refusing to overwrite existing non-empty artifact destination: " + destDir.string());
        }
    }
}

}

std::vector<std::string> exportWorkspacePaths(const Host& host, const std::filesystem::path& workspaceDataDir,
                                              const std::vector<std::string>& exportPaths,
                                              const std::filesystem::path& destDir, const CallerFolder* caller)
{
    if (exportPaths.empty()) {
        return {};
    }
    if (destDir.empty() || !destDir.is_absolute()) {
        throw std::runtime_error("Export destination must be an absolute directory path");
    }
    const auto dirLock = exportDirectoryMutex(destDir);
    const std::lock_guard exportGuard(*dirLock);
    std::vector<std::string> exported;
    for (const auto& rel : exportPaths) {
        if (!validExportPath(rel)) {
            throw std::runtime_error("Invalid export path: " + rel);
        }
        std::string srcRoot;
        std::string srcRel;
        bool belowArtifacts = false;
        if (rel == "target" || rel.rfind("target/", 0) == 0) {
            srcRoot = workspaceDataDir.string();
            srcRel = rel;
        } else if (rel == ".artifacts") {
            srcRoot = workspaceDataDir.string();
            srcRel = "artifacts";
        } else if (rel.rfind(".artifacts/", 0) == 0) {
            srcRoot = (workspaceDataDir / "artifacts").string();
            srcRel = rel.substr(std::string_view(".artifacts/").size());
            belowArtifacts = true;
        } else {
            throw std::runtime_error("Invalid export path: " + rel);
        }
        // Every write goes through the destination's own folder held open, inside the export sandbox on it.
        const std::filesystem::path relPath(rel);
        const auto folder = openExportFolder(destDir, relPath.parent_path(), caller);
        const auto what = "Could not export '" + rel + "'";
        const auto changed = folderChanged(what, folder.path(), "export");
        HeldStaging staging(folder, ".sds-export-");
        exportStepForTest(ExportStepForTest::StagingMade, folder.path(), staging.name());
        const auto extractInto = belowArtifacts ? staging.withArtifacts() : staging.name();
        std::vector<std::string> tarCmd{"tar", "-C", srcRoot};
        if (rel == ".artifacts") {
            // Leave out the empty mount-point stub that every run shadows with its own private failure-evidence dir.
            tarCmd.insert(tarCmd.end(), {"--anchored", "--exclude=artifacts/failure-evidence"});
        }
        tarCmd.insert(tarCmd.end(), {"-cf", "-", "--", srcRel});
        streamTarFromHost(host, tarCmd, folder, extractInto, 120, what, changed);
        const auto staged = rel == ".artifacts" ? std::string("artifacts") : rel;
        validateExtractedTreeNoEscape(staging.inside() / staged, extractedTreeCheckFor(host));
        exportStepForTest(ExportStepForTest::BeforePlacing, folder.path(), staging.name());
        runInExportSandbox(folder, kPlaceScript,
                           {staging.name() + "/" + staged, relPath.filename().string(), staging.name()}, what,
                           changed);
        staging.release();
        exported.push_back(rel);
    }
    return exported;
}

namespace {

// Where an export path lives in a workspace: the directory its files are named from, and the path below it.
std::pair<std::filesystem::path, std::string> evidenceSource(const std::filesystem::path& workspaceDataDir,
                                                             const std::string& exportPath)
{
    if (exportPath == ".artifacts") {
        return {workspaceDataDir / "artifacts", "."};
    }
    if (exportPath.rfind(".artifacts/", 0) == 0) {
        return {workspaceDataDir / "artifacts", exportPath.substr(std::string_view(".artifacts/").size())};
    }
    if (exportPath == "target" || exportPath.rfind("target/", 0) == 0) {
        return {workspaceDataDir, exportPath};
    }
    throw std::runtime_error("Invalid export path: " + exportPath);
}

// The regular files below `root/below` on `host`, named relative to `root`, reached without following a symbolic
// link: one at `root` itself or on the way to `below` is refused. A path that does not exist lists nothing.
std::vector<EvidenceFile> listRegularFilesBelow(const Host& host, const std::string& root, const std::string& below)
{
    // $0: the directory files are named from, $1: the path below it. Prints `size<TAB>path<NUL>` per regular file.
    static constexpr const char* listScript =
        "[ -L \"$0\" ] && { echo \"$0 is a symbolic link\" >&2; exit 3; }; "
        "cd \"$0\" 2>/dev/null || exit 0; set -f; cur=.; IFS=/; "
        "for part in $1; do cur=$cur/$part; "
        "if [ -L \"$cur\" ]; then echo \"$cur is a symbolic link\" >&2; exit 3; fi; done; unset IFS; "
        "[ -e \"$1\" ] || exit 0; exec find \"$1\" -type f -printf '%s\\t%p\\0'";
    const auto out = runOn(host, {"sh", "-c", listScript, root, below}, {}, 120);
    if (out.status != 0) {
        throw std::runtime_error("Could not list " + host.name() + ":" + root + "/" + below + ": " +
                                 (out.errors.empty() ? "exit status " + std::to_string(out.status) : out.said()));
    }
    std::vector<EvidenceFile> files;
    std::size_t start = 0;
    while (start < out.text.size()) {
        auto end = out.text.find('\0', start);
        if (end == std::string::npos) {
            end = out.text.size();
        }
        const std::string_view record(out.text.data() + start, end - start);
        start = end + 1;
        const auto tab = record.find('\t');
        if (tab == std::string_view::npos || tab == 0) {
            continue;
        }
        std::uint64_t size = 0;
        const auto sizeText = record.substr(0, tab);
        const auto [parsedEnd, parseError] = std::from_chars(sizeText.data(), sizeText.data() + sizeText.size(), size);
        if (parseError != std::errc{} || parsedEnd != sizeText.data() + sizeText.size()) {
            continue;
        }
        std::string listed(record.substr(tab + 1));
        if (listed.rfind("./", 0) == 0) {
            listed.erase(0, 2);
        }
        if (validRelativeSubpath(listed)) {
            files.push_back({std::move(listed), size});
        }
    }
    return files;
}

// Copies the files `names` (relative to `root` on `host`) below `extractInto`, a path relative to the held `folder`,
// unpacking inside the export sandbox on it. A file that went away since it was listed is left out rather than
// failing the copy. With `byteLimit` the copy fails once its archive is longer.
void stageRegularFiles(const Host& host, const std::string& root, const std::vector<std::string>& names,
                       const HeldFolder& folder, const std::string& extractInto, const std::string& changed,
                       std::optional<std::uint64_t> byteLimit = std::nullopt)
{
    std::string list;
    for (const auto& name : names) {
        list += name;
        list.push_back('\0');
    }
    const auto made = runOn(host, {"sh", "-c", "list=$(mktemp) && cat > \"$list\" && printf '%s' \"$list\""}, list, 60);
    const auto listPath = withoutNewline(made.text);
    if (made.status != 0 || listPath.empty() || listPath.front() != '/') {
        throw std::runtime_error("Could not name the files to copy on " + host.name() + ": " + made.said());
    }
    try {
        streamTarFromHost(host,
                          {"tar", "-c", "-f", "-", "-C", root, "--ignore-failed-read", "--no-recursion", "--null",
                           "-T", listPath},
                          folder, extractInto, 600, "Could not copy files from " + host.name() + ":" + root, changed,
                          byteLimit);
    } catch (...) {
        static_cast<void>(runOn(host, {"rm", "-f", "--", listPath}, {}, 60));
        throw;
    }
    static_cast<void>(runOn(host, {"rm", "-f", "--", listPath}, {}, 60));
}

}

EvidenceSelection selectEvidenceFiles(std::vector<EvidenceFile> files, const std::vector<std::string>& excludes,
                                      std::uint64_t budget)
{
    const auto excluded = [&](const std::string& path) {
        return std::any_of(excludes.begin(), excludes.end(), [&](const std::string& exclude) {
            return path == exclude || (path.size() > exclude.size() && path.compare(0, exclude.size(), exclude) == 0 &&
                                       path[exclude.size()] == '/');
        });
    };
    files.erase(std::remove_if(files.begin(), files.end(),
                               [&](const EvidenceFile& file) { return excluded(file.path); }),
                files.end());
    std::sort(files.begin(), files.end(), [](const EvidenceFile& left, const EvidenceFile& right) {
        return left.size != right.size ? left.size < right.size : left.path < right.path;
    });
    EvidenceSelection selection;
    for (auto& file : files) {
        if (selection.omitted.empty() && file.size <= budget - selection.selectedBytes) {
            selection.selectedBytes += file.size;
            selection.selected.push_back(std::move(file));
        } else {
            selection.omittedBytes += file.size;
            selection.omitted.push_back(std::move(file));
        }
    }
    std::reverse(selection.omitted.begin(), selection.omitted.end());
    return selection;
}

std::vector<EvidenceFile> listEvidenceFiles(const Host& host, const std::filesystem::path& workspaceDataDir,
                                            const std::string& exportPath)
{
    if (!validExportPath(exportPath)) {
        throw std::runtime_error("Invalid export path: " + exportPath);
    }
    const auto [sourceRoot, below] = evidenceSource(workspaceDataDir, exportPath);
    auto files = listRegularFilesBelow(host, sourceRoot.string(), below);
    if (sourceRoot == workspaceDataDir / "artifacts") {
        for (auto& file : files) {
            file.path = ".artifacts/" + file.path;
        }
    }
    return files;
}

void copyEvidenceFiles(const Host& host, const std::filesystem::path& workspaceDataDir,
                       const std::vector<EvidenceFile>& files, const std::filesystem::path& destDir,
                       const std::string& exportPath, const CallerFolder* caller)
{
    if (files.empty()) {
        return;
    }
    if (destDir.empty() || !destDir.is_absolute()) {
        throw std::runtime_error("Export destination must be an absolute directory path");
    }
    if (!validExportPath(exportPath)) {
        throw std::runtime_error("Invalid export path: " + exportPath);
    }
    const auto sourceRoot = evidenceSource(workspaceDataDir, exportPath).first;
    std::vector<std::string> names;
    names.reserve(files.size());
    for (const auto& file : files) {
        if (!validExportPath(file.path)) {
            throw std::runtime_error("Invalid export path: " + file.path);
        }
        auto [root, below] = evidenceSource(workspaceDataDir, file.path);
        if (below == "." || root != sourceRoot ||
            (file.path != exportPath && file.path.rfind(exportPath + "/", 0) != 0)) {
            throw std::runtime_error("Invalid evidence file: " + file.path);
        }
        names.push_back(std::move(below));
    }
    const auto dirLock = exportDirectoryMutex(destDir);
    const std::lock_guard exportGuard(*dirLock);
    // Staged and merged through the export path's own folder held open, inside the export sandbox on it. A file
    // standing where a folder of the way to it goes fails the walk.
    const std::filesystem::path relPath(exportPath);
    const auto folder = openExportFolder(destDir, relPath.parent_path(), caller);
    const auto what = "Could not export '" + exportPath + "'";
    const auto changed = folderChanged(what, folder.path(), "export");
    HeldStaging staging(folder, ".sds-export-");
    exportStepForTest(ExportStepForTest::StagingMade, folder.path(), staging.name());
    const auto extractInto = sourceRoot == workspaceDataDir / "artifacts" ? staging.withArtifacts() : staging.name();
    stageRegularFiles(host, sourceRoot.string(), names, folder, extractInto, changed);
    // The staged tree is a folder, or a single file when the export path names one. Files that all went away since
    // they were listed leave nothing to merge.
    const auto staged = staging.inside() / exportPath;
    std::error_code ec;
    if (std::filesystem::exists(std::filesystem::symlink_status(staged, ec))) {
        validateExtractedTreeNoEscape(staged, extractedTreeCheckFor(host));
    }
    exportStepForTest(ExportStepForTest::BeforePlacing, folder.path(), staging.name());
    runInExportSandbox(folder, kMergeEvidenceScript,
                       {staging.name() + "/" + exportPath, relPath.filename().string(), staging.name()}, what,
                       changed);
    staging.release();
}

std::optional<std::uint64_t> availableBytesAt(const std::filesystem::path& path)
{
    auto probe = path.lexically_normal();
    while (true) {
        std::error_code ec;
        if (std::filesystem::exists(probe, ec)) {
            struct statvfs space
            {
            };
            if (::statvfs(probe.c_str(), &space) != 0) {
                return std::nullopt;
            }
            return static_cast<std::uint64_t>(space.f_bavail) * static_cast<std::uint64_t>(space.f_frsize);
        }
        if (!probe.has_relative_path()) {
            return std::nullopt;
        }
        probe = probe.parent_path();
    }
}

// The longest archive a selection's files can take: their listed sizes and what the archive adds. The allowance for the
// latter has a fixed ceiling, so the number and the names of the files a machine lists cannot raise the bound.
static std::uint64_t evidenceArchiveLimit(const EvidenceSelection& selection)
{
    constexpr std::uint64_t archiveEnd = 1024 * 1024;
    constexpr std::uint64_t perFile = 4096;
    constexpr std::uint64_t allowanceAtMost = 64 * 1024 * 1024;
    std::uint64_t allowance = archiveEnd;
    for (const auto& file : selection.selected) {
        allowance += perFile + 2 * file.path.size();
        if (allowance >= allowanceAtMost) {
            allowance = allowanceAtMost;
            break;
        }
    }
    const auto most = std::numeric_limits<std::uint64_t>::max();
    return selection.selectedBytes > most - allowance ? most : selection.selectedBytes + allowance;
}

EvidenceSelection fetchEvidenceDirectoryFromHost(const Host& host, const std::string& sourceDir,
                                                 const std::filesystem::path& destDir, std::uint64_t budget,
                                                 const CallerFolder* caller)
{
    const bool restricted = caller != nullptr && caller->restricted;
    validateFetchPaths(sourceDir, destDir, restricted);
    auto selection = selectEvidenceFiles(listRegularFilesBelow(host, sourceDir, "."), {}, budget);
    // One route for every caller: a trusted caller does not make the folder it names safe, since a chat's agent
    // writes the folder below which the chat host's fetches land. The destination's parent is opened from the judged
    // folder for a restricted caller, otherwise from `/`, never following a link.
    const auto parent = destDir.parent_path();
    const auto folder = restricted ? openExportFolder(caller->path, parent.lexically_relative(caller->path), caller)
                                   : openExportFolder("/", parent.relative_path(), nullptr);
    const auto what = "Could not fetch the kept files to " + destDir.string();
    const auto changed = folderChanged(what, folder.path(), "fetch");
    HeldStaging staging(folder, ".sds-fetch-");
    exportStepForTest(ExportStepForTest::FetchStagingMade, folder.path(), staging.name());
    if (!selection.selected.empty()) {
        std::vector<std::string> names;
        names.reserve(selection.selected.size());
        for (const auto& file : selection.selected) {
            names.push_back(file.path);
        }
        stageRegularFiles(host, sourceDir, names, folder, staging.name(), changed, evidenceArchiveLimit(selection));
    }
    requireStagedFilesAsListed(host, staging.inside(), selection.selected);
    validateExtractedTreeNoEscape(staging.inside(), extractedTreeCheckFor(host));
    // A rename replaces only an empty folder: `destDir` stays absent (or empty for an unrestricted caller) until the
    // whole fetch is there.
    runInExportSandbox(folder, "mv -T -- \"$1\" \"$2\" || exit 1", {staging.name(), destDir.filename().string()},
                       what, changed);
    staging.release();
    return selection;
}

void requireStagedFilesAsListed(const Host& host, const std::filesystem::path& staging,
                                const std::vector<EvidenceFile>& listed)
{
    std::error_code ec;
    // A directory iterator follows its starting path, so a link there would be walked.
    if (!std::filesystem::is_directory(std::filesystem::symlink_status(staging, ec)) || ec) {
        throw std::runtime_error("Refusing the fetched files from " + host.name() + ": " + staging.string() +
                                 " is not a folder");
    }
    std::unordered_map<std::string, std::uint64_t> sizes;
    sizes.reserve(listed.size());
    for (const auto& file : listed) {
        sizes.emplace(file.path, file.size);
    }
    // Named relative to the staging folder without its trailing slash, as the files were listed.
    const auto base = staging.has_filename() ? staging : staging.parent_path();
    for (std::filesystem::recursive_directory_iterator it(staging, std::filesystem::directory_options::none, ec), end;
         !ec && it != end; it.increment(ec)) {
        std::error_code entryEc;
        const auto status = it->symlink_status(entryEc);
        if (entryEc) {
            throw std::runtime_error("Could not inspect a fetched entry: " + it->path().string());
        }
        if (status.type() != std::filesystem::file_type::regular) {
            continue;
        }
        const auto rel = it->path().lexically_relative(base).string();
        const auto found = sizes.find(rel);
        if (found == sizes.end()) {
            throw std::runtime_error(host.name() + " sent " + rel + ", which it did not list");
        }
        struct stat info{};
        if (lstat(it->path().c_str(), &info) != 0) {
            throw std::runtime_error("Could not inspect a fetched entry: " + it->path().string());
        }
        if (static_cast<std::uint64_t>(info.st_size) > found->second) {
            throw std::runtime_error(host.name() + " sent " + rel + " larger than the " +
                                     std::to_string(found->second) + " bytes it listed");
        }
    }
    if (ec) {
        throw std::runtime_error("Could not traverse the fetched files: " + ec.message());
    }
}

KeptArtifacts keepFailedRunArtifacts(const Host& host, const std::string& source, const std::filesystem::path& keptBase,
                                     const std::string& stamp, const std::string& runId, const std::string& log,
                                     bool vmJob)
{
    // Named by the run, never by its job: the kept folder's path is SDScheduler's own value, and nothing from the
    // tested tree goes into it. Pruning orders kept folders by age, so old and new names are pruned together.
    const auto kept = (keptBase / ((vmJob ? "vm-" : "evidence-") + stamp + "-" + runId)).string();
    const auto keepOut = runOn(
        host,
        {"sh", "-c",
         "a=$0; kept=$1; log=$2; is_vm=$3; "
         "if [ -L \"$a\" ]; then "
         "  echo 'The failure evidence of this failed job was not kept: it is a symbolic link, not a folder.' >> \"$log\"; "
         "elif [ ! -d \"$a\" ] || [ -z \"$(ls -A \"$a\" 2>/dev/null)\" ]; then "
         "  if [ \"$is_vm\" = 1 ]; then echo 'This failed VM job left no VM artifacts to keep.' >> \"$log\"; fi; "
         "elif mkdir -p \"$(dirname \"$kept\")\" && { mv \"$a\" \"$kept\" 2>/dev/null || cp -a \"$a\" \"$kept\"; }; then "
         "  if [ \"$is_vm\" = 1 ]; then echo \"VM artifacts of this failed job kept at $kept\" >> \"$log\"; "
         "  else echo \"Failure evidence of this failed job kept at $kept\" >> \"$log\"; fi; "
         "  printf 'KEPT_VM_ARTIFACTS\\n'; "
         "  (cd \"$kept\" && find . -maxdepth 4 -type f 2>/dev/null | sed 's|^\\./||' | LC_ALL=C sort | head -n 64 | "
         "    while IFS= read -r rel; do [ -n \"$rel\" ] && printf 'KEPT_VM_ARTIFACT_FILE %s\\n' \"$rel\"; done); "
         "else echo \"Could not keep the artifacts of this failed job at $kept\" >> \"$log\"; fi",
         source, kept, log, vmJob ? "1" : "0"});
    KeptArtifacts result;
    if (keepOut.status != 0) {
        return result;
    }
    std::istringstream keepLines(keepOut.text);
    for (std::string line; std::getline(keepLines, line);) {
        // The path is never read back from the output: a kept file's name may hold anything.
        if (line == "KEPT_VM_ARTIFACTS") {
            result.path = kept;
        } else if (line.rfind("KEPT_VM_ARTIFACT_FILE ", 0) == 0) {
            auto rel = withoutNewline(line.substr(22));
            if (!rel.empty()) {
                result.files.push_back(std::move(rel));
            }
        }
    }
    return result;
}

std::string workspaceOwnerTag(const std::filesystem::path& socketPath)
{
    char hostBuf[256]{};
    const std::string host = (gethostname(hostBuf, sizeof(hostBuf) - 1) == 0 && hostBuf[0] != '\0') ? hostBuf : "host";
    std::string safeHost = sanitizeFilenameToken(host);
    if (safeHost.empty()) {
        safeHost = "host";
    }
    if (safeHost.size() > 64) {
        safeHost.resize(64);
    }
    return safeHost + ":" + shortHash(socketPath.string());
}

namespace {

std::string normalizeDiskPath(std::string_view raw)
{
    if (raw.empty()) {
        return {};
    }
    auto normalized = std::filesystem::path(raw).lexically_normal().string();
    while (normalized.size() > 1 && normalized.back() == '/') {
        normalized.pop_back();
    }
    return normalized;
}

}

std::string persistentCacheDiskBase(std::string_view diskPath)
{
    const auto normalized = normalizeDiskPath(diskPath);
    if (normalized.empty()) {
        return {};
    }
    const std::filesystem::path path(normalized);
    const auto parent = path.parent_path();
    if (path.filename() == "workspaces" && !parent.empty() && parent != "/") {
        return normalizeDiskPath(parent.string());
    }
    return normalized;
}

std::string persistentCachePartId(std::string_view diskPath)
{
    const auto base = persistentCacheDiskBase(diskPath);
    if (base.empty()) {
        return {};
    }
    return sha256Hex(base).substr(0, 16);
}

std::vector<PersistentCachePart> persistentCachePartsFor(const std::vector<std::string>& disks,
                                                         const std::string& chosenDisk,
                                                         const std::string& cacheName)
{
    if (cacheName.empty()) {
        return {};
    }
    const auto chosenBase = persistentCacheDiskBase(chosenDisk);
    std::map<std::string, PersistentCachePart> byId;
    const auto add = [&](const std::string& rawDisk) {
        const auto normDisk = normalizeDiskPath(rawDisk);
        const auto base = persistentCacheDiskBase(normDisk);
        if (base.empty()) {
            return;
        }
        const auto id = sha256Hex(base).substr(0, 16);
        const bool isChosen = !chosenBase.empty() && base == chosenBase;
        if (const auto existing = byId.find(id); existing != byId.end()) {
            if (isChosen) {
                existing->second.chosen = true;
                existing->second.diskPath = normDisk;
            }
            return;
        }
        const std::filesystem::path basePath(base);
        const auto parentDir = (basePath / "cache-parts").string();
        const auto hostDir = (basePath / "cache-parts" / cacheName).string();
        const auto sandboxDir = "/mnt/sds/cache-parts/" + cacheName + "/" + id;
        byId.emplace(id, PersistentCachePart{id, normDisk, parentDir, hostDir, sandboxDir, isChosen});
    };
    for (const auto& disk : disks) {
        add(disk);
    }
    if (!chosenDisk.empty()) {
        add(chosenDisk);
    }
    std::vector<PersistentCachePart> parts;
    parts.reserve(byId.size());
    for (auto& [id, part] : byId) {
        static_cast<void>(id);
        parts.push_back(std::move(part));
    }
    return parts;
}

std::vector<PersistentCachePart> parsePreparedCacheParts(std::string_view batchOutput,
                                                         const std::vector<PersistentCachePart>& requestedParts)
{
    std::map<std::string, const PersistentCachePart*> requestedById;
    for (const auto& part : requestedParts) {
        requestedById.emplace(part.id, &part);
    }
    std::vector<PersistentCachePart> preparedCacheParts;
    std::set<std::string> seenPreparedPartIds;
    std::istringstream lines{std::string(batchOutput)};
    for (std::string line; std::getline(lines, line);) {
        if (line.rfind("PCACHE_PART\t", 0) != 0) {
            continue;
        }
        std::istringstream fields(line.substr(12));
        std::string id, hostDir, chosenFlag;
        if (std::getline(fields, id, '\t') && std::getline(fields, hostDir, '\t') &&
            std::getline(fields, chosenFlag)) {
            const auto it = requestedById.find(id);
            if (it != requestedById.end() && hostDir == it->second->hostDir &&
                seenPreparedPartIds.insert(id).second) {
                auto prepared = *it->second;
                prepared.chosen = (chosenFlag == "1") && it->second->chosen;
                preparedCacheParts.push_back(std::move(prepared));
            }
        }
    }
    return preparedCacheParts;
}

std::vector<std::string> persistentCacheMounts(const std::string& persistentCacheHostDir,
                                               const std::string& persistentCacheName,
                                               const std::vector<PersistentCachePart>& requestedParts,
                                               const std::vector<PersistentCachePart>& preparedParts,
                                               const std::string& hostName)
{
    if (persistentCacheHostDir.empty() || persistentCacheName.empty()) {
        return {};
    }
    std::vector<std::string> mounts;
    const auto sandboxCache = "/mnt/sds/cache/" + persistentCacheName;
    mounts.insert(mounts.end(), {"--bind", persistentCacheHostDir, sandboxCache,
                                 "--setenv", "SDSCHEDULER_CACHE_DIR", sandboxCache});
    if (!requestedParts.empty()) {
        const auto chosenIt = std::find_if(preparedParts.begin(), preparedParts.end(),
                                           [](const PersistentCachePart& p) { return p.chosen; });
        if (chosenIt == preparedParts.end()) {
            throw std::runtime_error("Could not prepare the chosen disk cache part on " + hostName);
        }
        const auto sandboxPartsRoot = "/mnt/sds/cache-parts/" + persistentCacheName;
        mounts.insert(mounts.end(), {"--setenv", "SDSCHEDULER_CACHE_PARTS_DIR", sandboxPartsRoot,
                                     "--setenv", "SDSCHEDULER_CACHE_DISK_DIR", chosenIt->sandboxDir});
        for (const auto& part : preparedParts) {
            mounts.insert(mounts.end(), {"--bind", part.hostDir, part.sandboxDir});
        }
    }
    return mounts;
}

Workspace::Workspace(Host where, const std::string& parent, const std::vector<ExecutionCheckout>& checkouts,
                     const std::vector<std::string>& sources, const std::string& vmCache, std::string keptVmArtifacts,
                     std::string localVmOverlays,
                     const DirtyOverlays& dirtyOverlays,
                     bool adHocWorkspace,
                     std::string persistentCacheHostDir,
                     std::string persistentCacheName,
                     std::string ownerTag,
                     std::vector<std::string> persistentCacheDisks)
    : host(std::move(where)), failedVmArtifacts(std::move(keptVmArtifacts))
{
    try {
        prepare(parent, checkouts, sources, vmCache, localVmOverlays, dirtyOverlays, adHocWorkspace,
                persistentCacheHostDir, persistentCacheName, ownerTag, persistentCacheDisks);
    } catch (...) {
        if (!root.empty()) {
            removeData();
        }
        throw;
    }
}

Workspace::Workspace(SimulatedTag, std::string runner, std::filesystem::path fakeRoot)
    : host(std::move(runner)), root(std::move(fakeRoot)), simulated(true)
{}

std::shared_ptr<Workspace> Workspace::makeSimulatedForTest(std::string runner, std::filesystem::path fakeRoot)
{
    return std::shared_ptr<Workspace>(new Workspace(SimulatedTag{}, std::move(runner), std::move(fakeRoot)));
}

Workspace::~Workspace()
{
    if (!simulated && !(skipRemoteCleanup && !host.isLocal())) {
        removeData();
    }
}

void Workspace::removeData() noexcept
{
    try {
        const auto output = runOn(host, {"sh", "-c", "chmod -R u+rwX -- \"$0\" 2>/dev/null || :; rm -rf -- \"$0\"",
                                         data().string()},
                                  {}, 30);
        if (output.status != 0) {
            std::cerr << "Could not remove execution data " << data().string() << " on " << host.name() << ": "
                      << output.said() << '\n';
        }
    } catch (const std::exception& error) {
        std::cerr << "Could not remove execution data " << data().string() << " on " << host.name() << ": "
                  << error.what() << '\n';
    }
}

// Shared under the Git common dir's seeddesk/: vm-acceptance.lock (port reservations with
// tests/vm/vm_acceptance/slot_locking.py)
// and compiler-cache (scripts/compiler_cache.py; checksum-verified, real account-private dir so
// embedded paths stay valid).
std::optional<std::string> workspacePrepareRootFromOutput(std::string_view output)
{
    std::size_t pos = 0;
    while (pos < output.size()) {
        const auto end = output.find('\n', pos);
        auto line = output.substr(pos, end == std::string_view::npos ? std::string_view::npos : end - pos);
        if (!line.empty() && line.back() == '\r') {
            line.remove_suffix(1);
        }
        if (line.rfind("ROOT\t", 0) == 0 && line.size() > 5) {
            return std::string(line.substr(5));
        }
        if (end == std::string_view::npos) {
            break;
        }
        pos = end + 1;
    }
    return std::nullopt;
}

std::string workspacePrepareScript()
{
    return std::string(R"sh(
set -eu
)sh") + treeGitShellEnvironment() + kRealDirectoryStateShell + R"sh(
parent=$1
owner=$2
expected_uid=$3
adhoc=$4
vm_cache=$5
vm_overlays=$6
vm_overlays_auto=$7
pcache=$8
manifest=$9
shift 9
ncheckouts=$1
shift 1

ws_root=$(mktemp -d "$parent/sds-execution-XXXXXXXX")
cleanup_on_err() {
    rc=$?
    if [ "$rc" -ne 0 ] && [ -n "${ws_root:-}" ] && [ -d "$ws_root/data" ]; then
        chmod -R u+rwX -- "$ws_root/data" 2>/dev/null || :
        rm -rf -- "$ws_root/data" 2>/dev/null || :
    fi
    exit "$rc"
}
trap cleanup_on_err EXIT

data="$ws_root/data"
source="$data/source"
mkdir -- "$ws_root/logs" "$data" "$data/target" "$data/artifacts" "$data/artifacts/failure-evidence" "$data/cargo" "$data/runs" "$data/assets" "$data/leases"
if [ -n "$owner" ]; then
    printf '%s\n' "$owner" > "$data/.sds-owner"
fi
cat > "$data/final-usage.sh"
printf 'ROOT\t%s\n' "$ws_root"
printf 'HOST_TARGET\t%s\n' "$(cd -P -- "$data/target" && pwd -P)"

if [ "$ncheckouts" -eq 0 ]; then
    mkdir -p -- "$source"
else
    i=0
    asset_names=""
    pids=""
    active_jobs=0
    while [ "$i" -lt "$ncheckouts" ]; do
        # The common Git directory of the checkout, as SDScheduler found it, or a runner's bare repository.
        origin=$1
        snap_rel=$2
        head=$3
        aname=$4
        shift 4
        snap="$data/$snap_rel"
        # A job is shown only the objects folder of the repository SDScheduler named, never a folder that
        # its objects/info/alternates lists: a chat can write that file.
        printf 'OBJECTS\t%s\n' "$origin/objects"
        if [ -z "$aname" ]; then
            state="$origin/seeddesk"
            lock="$state/vm-acceptance.lock"
            cache="$state/compiler-cache"
            comps="$state/component-outputs"
            mkdir -p -- "$state"
            (umask 077 && : >> "$lock")
            mkdir -m 700 -- "$cache" 2>/dev/null || :
            cache_st=$(sds_dir_state "$cache")
            if [ "$cache_st" != "directory|$expected_uid" ]; then
                echo "$cache is not a real directory of this account" >&2
                exit 1
            fi
            mkdir -m 700 -- "$comps" 2>/dev/null || :
            comps_st=$(sds_dir_state "$comps")
            if [ "$comps_st" != "directory|$expected_uid" ]; then
                echo "$comps is not a real directory of this account" >&2
                exit 1
            fi
            printf 'SHARED\t%s\t%s\t%s\n' "$lock" "$cache" "$comps"
        else
            asset_names="${asset_names}${aname}
"
        fi
        if [ "$ncheckouts" -eq 1 ]; then
            sds_git_with_file_transport git --git-dir="$origin" clone --shared --no-checkout --no-tags -- "$origin" "$snap" >&2
            git --git-dir="$snap/.git" --work-tree="$snap" checkout --detach "$head" >&2
        else
            (
                sds_git_with_file_transport git --git-dir="$origin" clone --shared --no-checkout --no-tags -- "$origin" "$snap" >&2
                git --git-dir="$snap/.git" --work-tree="$snap" checkout --detach "$head" >&2
            ) &
            pids="$pids $!"
            active_jobs=$((active_jobs + 1))
            if [ "$active_jobs" -ge 4 ]; then
                for p in $pids; do
                    wait "$p"
                done
                pids=""
                active_jobs=0
            fi
        fi
        i=$((i + 1))
    done
    for p in $pids; do
        wait "$p"
    done
    for reserved in app-repositories target .artifacts .artifacts/failure-evidence tests tests/vm tests/vm/cache tests/vm/artifacts; do
        if [ -L "$source/$reserved" ] || { [ -e "$source/$reserved" ] && [ ! -d "$source/$reserved" ]; }; then
            echo "The request's commit records $reserved as something other than a folder" >&2
            exit 1
        fi
    done
    if [ -n "$asset_names" ]; then
        mkdir -p -- "$source/app-repositories"
        printf '%s' "$asset_names" | while IFS= read -r aname; do
            [ -n "$aname" ] || continue
            rm -rf -- "$source/app-repositories/$aname"
            ln -s -- "/mnt/sds/assets/$aname" "$source/app-repositories/$aname"
        done
    fi
    if [ -n "$manifest" ]; then
        printf '%s' "$manifest" > "$data/app-repositories.json"
    fi
fi

if [ "$adhoc" = 1 ]; then
    mkdir -p -- "$source/target" "$source/.artifacts" "$source/.artifacts/failure-evidence" "$source/tests/vm/cache" "$source/tests/vm/artifacts"
else
    mkdir -- "$source/target" "$source/.artifacts" "$source/.artifacts/failure-evidence" "$source/tests/vm/cache" "$source/tests/vm/artifacts" || {
        echo "A reserved output directory exists in the source tree or cannot be made" >&2
        exit 1
    }
fi

if [ -d "$source/apps" ]; then
    # App folders are app identifiers (`validAppFolderName`); if the repository ever widens its rule, widen this
    # pattern with it. `LC_ALL=C` keeps `[a-z]` to ASCII; the assignment makes `set -e` stop on a failing `find`.
    bad=$(LC_ALL=C find "$source/apps" -mindepth 1 -maxdepth 1 -type d -regextype posix-extended ! -regex '.*/[a-z0-9]+(-[a-z0-9]+)*' -printf x -quit)
    if [ -n "$bad" ]; then
        echo "A folder directly below apps/ has a name that is no app identifier: lowercase letters and digits, in words joined by single hyphens" >&2
        exit 1
    fi
    set -f
    for app in $(find "$source/apps" -mindepth 1 -maxdepth 1 -type d -printf '%f\n' 2>/dev/null | LC_ALL=C sort); do
        if [ "$adhoc" = 1 ]; then
            mkdir -p -- "$source/apps/$app/target"
        else
            mkdir -- "$source/apps/$app/target" || {
                echo "An app's reserved target directory exists in the source tree or cannot be made" >&2
                exit 1
            }
        fi
        printf 'APP\t%s\n' "$app"
    done
    set +f
fi

if [ "$ncheckouts" -gt 0 ]; then
    printf '\n/target/\n/.artifacts/\n/app-repositories/\n/tests/vm/cache/\n/tests/vm/artifacts/\n/apps/*/target/\n' >> "$source/.git/info/exclude"
fi

mkdir -p -- "$vm_cache" && chmod 700 -- "$vm_cache"
while [ "${vm_overlays%/}" != "$vm_overlays" ] && [ "$vm_overlays" != "/" ]; do
    vm_overlays=${vm_overlays%/}
done
if [ "$vm_overlays_auto" = 1 ]; then
    if [ -z "$vm_overlays" ] || [ -L "$vm_overlays" ] || [ "$(sds_dir_state "$vm_overlays" 2>/dev/null || :)" != "directory|$expected_uid" ]; then
        vm_overlays=$(umask 077 && mktemp -d "/dev/shm/sds-vm-overlays-${expected_uid}-XXXXXXXXXXXX")
    fi
else
    if [ -z "$vm_overlays" ] || [ -L "$vm_overlays" ]; then
        echo "${vm_overlays:-<empty>} is not a real directory of this account" >&2
        exit 1
    fi
    mkdir -m 700 -p -- "$vm_overlays" || {
        echo "$vm_overlays is not a real directory of this account" >&2
        exit 1
    }
fi
vm_overlays_st=$(sds_dir_state "$vm_overlays")
if [ -L "$vm_overlays" ] || [ "$vm_overlays_st" != "directory|$expected_uid" ]; then
    echo "$vm_overlays is not a real directory of this account" >&2
    exit 1
fi
chmod 700 -- "$vm_overlays"
printf 'VM_OVERLAYS\t%s\n' "$vm_overlays"
if [ -n "$pcache" ]; then
    while [ "${pcache%/}" != "$pcache" ] && [ "$pcache" != "/" ]; do
        pcache=${pcache%/}
    done
    mkdir -p -m 700 -- "$pcache"
    pcache_st=$(sds_dir_state "$pcache")
    if [ -L "$pcache" ] || [ "$pcache_st" != "directory|$expected_uid" ]; then
        echo "$pcache is not a real directory of this account" >&2
        exit 1
    fi
    chmod 700 -- "$pcache"
fi
if [ "$#" -gt 0 ]; then
    ncache_parts=$1
    shift 1
    ci=0
    while [ "$ci" -lt "$ncache_parts" ]; do
        part_id=$1
        part_disk=$2
        part_parent=$3
        part_dir=$4
        part_chosen=$5
        shift 5
        if [ ! -d "$part_disk" ]; then
            if [ "$part_chosen" = 1 ]; then
                echo "$part_disk is unavailable for the chosen cache part" >&2
                exit 1
            fi
            ci=$((ci + 1))
            continue
        fi
        if [ "$(stat -L -c '%u' -- "$part_disk")" != "$expected_uid" ]; then
            if [ "$part_chosen" = 1 ]; then
                echo "$part_disk is not owned by this account" >&2
                exit 1
            fi
            ci=$((ci + 1))
            continue
        fi
        mkdir -m 700 -- "$part_parent" 2>/dev/null || :
        part_parent_st=$(sds_dir_state "$part_parent")
        if [ -L "$part_parent" ] || [ "$part_parent_st" != "directory|$expected_uid" ]; then
            echo "$part_parent is not a real directory of this account" >&2
            exit 1
        fi
        chmod 700 -- "$part_parent"
        mkdir -m 700 -- "$part_dir" 2>/dev/null || :
        part_dir_st=$(sds_dir_state "$part_dir")
        if [ -L "$part_dir" ] || [ "$part_dir_st" != "directory|$expected_uid" ]; then
            echo "$part_dir is not a real directory of this account" >&2
            exit 1
        fi
        chmod 700 -- "$part_dir"
        printf 'PCACHE_PART\t%s\t%s\t%s\n' "$part_id" "$part_dir" "$part_chosen"
        ci=$((ci + 1))
    done
fi
)sh";
}

void Workspace::prepare(const std::string& parent, const std::vector<ExecutionCheckout>& checkouts,
                        const std::vector<std::string>& sources, const std::string& vmCache,
                        const std::string& localVmOverlays, const DirtyOverlays& dirtyOverlays,
                        bool adHocWorkspace, const std::string& persistentCacheHostDir,
                        const std::string& persistentCacheName, const std::string& ownerTag,
                        const std::vector<std::string>& persistentCacheDisks)
{
    const auto facts = cachedRunnerHostFacts(host);
    const auto& uid = facts.uid;
    const auto& home = facts.home;
    rustupHome = home + "/.rustup";
    // Each run checks these again and binds them only while they are the account's private folders (`executeRun`).
    accountUid = uid;
    sharedCacheFolders = {home + "/.cache/seeddesk/shared-build-cache", home + "/.cache/seeddesk/dependency-records"};
    crateStandingTable = home + "/.cache/seeddesk/crate-standing/table";
    const auto registry = home + "/.cargo/registry";
    sourceMounts.insert(sourceMounts.end(), {"--ro-bind-try", registry, registry});
    const bool explicitVmOverlays = host.isLocal() && !localVmOverlays.empty();
    if (explicitVmOverlays) {
        vmOverlays = localVmOverlays;
        while (vmOverlays.size() > 1 && vmOverlays.back() == '/') {
            vmOverlays.pop_back();
        }
    } else {
        vmOverlays = ensureAutoVmOverlaysDir(host, uid);
    }

    // Order root checkouts before asset checkouts so `source/` is always cloned before asset symlinks are placed.
    std::vector<std::size_t> orderedIdx;
    orderedIdx.reserve(checkouts.size());
    for (std::size_t i = 0; i < checkouts.size(); ++i) {
        if (checkouts[i].name.empty()) {
            orderedIdx.push_back(i);
        }
    }
    for (std::size_t i = 0; i < checkouts.size(); ++i) {
        if (!checkouts[i].name.empty()) {
            orderedIdx.push_back(i);
        }
    }

    auto assetsManifest = nlohmann::json::array();
    for (const auto idx : orderedIdx) {
        const auto& checkout = checkouts[idx];
        if (checkout.name.empty()) {
            continue;
        }
        const auto mountPath = sandboxAssetsDir + "/" + checkout.name;
        nlohmann::json entry{{"name", checkout.name}, {"checkout", mountPath}};
        if (checkout.base) {
            entry["base"] = *checkout.base;
        }
        assetsManifest.push_back(std::move(entry));
    }
    const std::string manifestText = assetsManifest.empty()
        ? std::string{}
        : nlohmann::json{{"schema", 1}, {"repositories", assetsManifest}}.dump() + "\n";

    const std::string batchPrepareScript = workspacePrepareScript();

    const bool hasPersistentCache = !persistentCacheHostDir.empty() && !persistentCacheName.empty();
    const auto requestedCacheParts = hasPersistentCache
        ? persistentCachePartsFor(persistentCacheDisks, parent, persistentCacheName)
        : std::vector<PersistentCachePart>{};
    std::vector<std::string> batchCmd{
        "sh", "-c", batchPrepareScript, "sds-ws-prepare",
        parent,
        ownerTag,
        uid,
        adHocWorkspace ? "1" : "0",
        vmCache,
        vmOverlays,
        explicitVmOverlays ? "0" : "1",
        hasPersistentCache ? persistentCacheHostDir : std::string{},
        manifestText,
        std::to_string(orderedIdx.size()),
    };
    for (const auto idx : orderedIdx) {
        const auto& checkout = checkouts[idx];
        const auto& origin = sources.at(idx);
        const std::string snapRel = checkout.name.empty() ? std::string("source") : ("assets/" + checkout.name);
        batchCmd.push_back(origin);
        batchCmd.push_back(snapRel);
        batchCmd.push_back(checkout.head);
        batchCmd.push_back(checkout.name);
    }
    if (!requestedCacheParts.empty()) {
        batchCmd.push_back(std::to_string(requestedCacheParts.size()));
        for (const auto& part : requestedCacheParts) {
            batchCmd.push_back(part.id);
            batchCmd.push_back(part.diskPath);
            batchCmd.push_back(part.parentDir);
            batchCmd.push_back(part.hostDir);
            batchCmd.push_back(part.chosen ? "1" : "0");
        }
    }

    const auto batchLimit = host.isLocal()
        ? std::optional<std::chrono::milliseconds>(currentWorkspacePreparationLimit())
        : std::nullopt;
    auto batchOutput = runOn(host, batchCmd, finalUsageScript, 0, batchLimit);
    if (batchOutput.endedBy != CommandEndedBy::Itself) {
        if (const auto partialRoot = workspacePrepareRootFromOutput(batchOutput.text)) {
            root = *partialRoot;
        }
        const std::string gitDir = !orderedIdx.empty() ? sources.at(orderedIdx.front()) : parent;
        if (batchOutput.endedBy == CommandEndedBy::TimeLimit) {
            throw std::runtime_error(
                "Preparing the job's folder did not finish within 10 minutes. Something in the repository's Git "
                "folder " +
                gitDir + " may make Git wait, such as a named pipe below objects/. Remove it and ask again.");
        }
        throwIfTreeGitEnded(batchOutput.endedBy, gitDir);
    }
    const auto batchOut =
        requireCommandSucceeded(host, std::move(batchOutput), "Could not prepare the execution workspace");
    std::unordered_set<std::string> objectDirectories;
    std::string resolvedVmOverlays;
    const auto preparedCacheParts = parsePreparedCacheParts(batchOut, requestedCacheParts);
    std::istringstream lines(batchOut);
    for (std::string line; std::getline(lines, line);) {
        if (line.rfind("ROOT\t", 0) == 0) {
            root = line.substr(5);
        } else if (line.rfind("HOST_TARGET\t", 0) == 0) {
            hostTarget = line.substr(12);
        } else if (line.rfind("VM_OVERLAYS\t", 0) == 0) {
            resolvedVmOverlays = line.substr(12);
        } else if (line.rfind("OBJECTS\t", 0) == 0) {
            const auto objs = line.substr(8);
            if (!objs.empty() && objectDirectories.insert(objs).second) {
                sourceMounts.insert(sourceMounts.end(), {"--ro-bind", objs, objs});
            }
        } else if (line.rfind("SHARED\t", 0) == 0) {
            std::istringstream fields(line.substr(7));
            std::string lock, cache, comps;
            if (std::getline(fields, lock, '\t') && std::getline(fields, cache, '\t') && std::getline(fields, comps)) {
                componentStore = comps;
                sourceMounts.insert(sourceMounts.end(), {"--bind", lock, sandboxVmSlotLock,
                                                         "--setenv", "SEEDDESK_VALIDATION_VM_LOCK", sandboxVmSlotLock});
                sourceMounts.insert(sourceMounts.end(), {"--bind", cache, cache,
                                                         "--setenv", "SEEDDESK_COMPILER_CACHE", cache});
                // Only the root checkout's repository has the store; its commit carries the collector.
                const auto rootCheckout = std::find_if(checkouts.begin(), checkouts.end(),
                                                       [](const ExecutionCheckout& c) { return c.name.empty(); });
                if (rootCheckout != checkouts.end()) {
                    compilerStoreSite = CompilerStoreSite{host.name(), cache, rootCheckout->head, {}};
                }
            }
        } else if (line.rfind("APP\t", 0) == 0) {
            const auto app = line.substr(4);
            if (!validAppFolderName(app)) {
                throw std::runtime_error("Could not prepare the execution workspace on " + host.name() +
                                         ": the preparation named an app folder that is no app identifier");
            }
            appTargets.push_back(app);
        }
    }
    if (root.empty()) {
        throw std::runtime_error("Could not create the execution workspace on " + host.name());
    }
    if (compilerStoreSite) {
        compilerStoreSite->workspaceFolders = {root.parent_path().string()};
    }
    if (resolvedVmOverlays.empty()) {
        throw std::runtime_error("Could not prepare the VM overlays directory on " + host.name());
    }
    vmOverlays = resolvedVmOverlays;
    if (!explicitVmOverlays) {
        rememberAutoVmOverlaysDir(host.name(), vmOverlays);
    }
    std::sort(appTargets.begin(), appTargets.end());

    const auto data = this->data().string();
    const auto source = data + "/source";
    if (checkouts.empty()) {
        if (const auto ov = dirtyOverlays.find(""); ov != dirtyOverlays.end()) {
            applyDirtyOverlay(host, source, ov->second);
        }
        sourceMounts.insert(sourceMounts.end(), {"--ro-bind", source, sandboxCheckout});
    } else {
        for (const auto idx : orderedIdx) {
            const auto& checkout = checkouts[idx];
            const auto snapshot = checkout.name.empty() ? source : data + "/assets/" + checkout.name;
            if (const auto ov = dirtyOverlays.find(checkout.name); ov != dirtyOverlays.end()) {
                applyDirtyOverlay(host, snapshot, ov->second);
            }
            if (checkout.name.empty()) {
                sourceMounts.insert(sourceMounts.end(), {"--ro-bind", snapshot, sandboxCheckout});
            } else {
                sourceMounts.insert(sourceMounts.end(), {"--ro-bind", snapshot, sandboxAssetsDir + "/" + checkout.name});
            }
        }
        if (!manifestText.empty()) {
            const auto manifest = data + "/app-repositories.json";
            sourceMounts.insert(sourceMounts.end(), {"--ro-bind", manifest, sandboxAppRepositories,
                                                     "--setenv", "SEEDDESK_APP_REPOSITORIES", sandboxAppRepositories});
        }
    }

    // Nothing writes the snapshot after this: every job sees it read-only.
    requireRealMountFolders(host, source, appTargets);

    if (hostTarget.empty() || hostTarget.front() != '/') {
        throw std::runtime_error("Could not find the execution workspace's target folder on " + host.name());
    }
    vmCacheDir = vmCache;
    sourceMounts.insert(sourceMounts.end(), {"--bind", data + "/cargo", sandboxCargoHome});
    if (hasPersistentCache) {
        const auto cacheMounts = persistentCacheMounts(persistentCacheHostDir, persistentCacheName,
                                                       requestedCacheParts, preparedCacheParts, host.name());
        sourceMounts.insert(sourceMounts.end(), cacheMounts.begin(), cacheMounts.end());
    }
}

std::vector<std::string> runAppTargetMounts(const std::string& job, const std::string& hostJob,
                                            const std::vector<std::string>& apps)
{
    // In the sandbox's mount list after `--clearenv`, so the variable survives it.
    std::vector<std::string> mounts{"--setenv", std::string(hostAppTargetsEnvironment), hostJob + "/app-targets"};
    for (const auto& app : apps) {
        mounts.insert(mounts.end(),
                      {"--bind", job + "/app-targets/" + app, sandboxCheckout + "/apps/" + app + "/target"});
    }
    return mounts;
}

RunFolder runFolderOf(const Workspace& workspace, const std::string& runId)
{
    RunFolder folder;
    folder.path = (workspace.data() / "runs" / runId).string();
    folder.host = workspace.hostTarget.empty()
        ? folder.path
        : (std::filesystem::path(workspace.hostTarget).parent_path() / "runs" / runId).string();
    return folder;
}

std::vector<std::string> checkoutTargetMounts(const std::string& data, const std::string& hostTarget)
{
    // In the sandbox's mount list, which `executeRun` places after `--clearenv`, so the variable survives it.
    return {"--bind", data + "/target", sandboxCheckout + "/target",
            "--setenv", std::string(hostTargetEnvironment), hostTarget};
}

std::vector<std::string> checkoutBinds(const Workspace& workspace, const RunFolder& run)
{
    // Every place bound here, and every folder above it, is in `checkoutMountFolders`, which the workspace's
    // preparation requires to be real folders (`requireRealMountFolders`).
    const auto data = workspace.data().string();
    auto binds = checkoutTargetMounts(data, workspace.hostTarget);
    binds.insert(binds.end(), {"--bind", data + "/artifacts", sandboxCheckout + "/.artifacts",
                               // Fresh for each run, mounted below .artifacts/ so seeddesk-test-seal accepts it while
                               // keeping the shared data/artifacts/failure-evidence stub empty and private per run.
                               "--bind", run.path + "/failure-evidence", sandboxFailureEvidence,
                               "--setenv", "SEEDDESK_TEST_FAILURE_EVIDENCE", sandboxFailureEvidence,
                               "--bind", workspace.vmCacheDir, sandboxCheckout + "/tests/vm/cache",
                               // Fresh for each run: what a VM case keeps of its guests, and what an app's own
                               // build writes.
                               "--bind", run.path + "/vm-artifacts", sandboxCheckout + "/tests/vm/artifacts"});
    const auto appTargetMounts = runAppTargetMounts(run.path, run.host, workspace.appTargets);
    binds.insert(binds.end(), appTargetMounts.begin(), appTargetMounts.end());
    return binds;
}

std::string_view toString(CompilerStoreCollectionOutcome outcome) noexcept
{
    switch (outcome) {
    case CompilerStoreCollectionOutcome::Started:
        return "started";
    case CompilerStoreCollectionOutcome::NotDue:
        return "not due";
    case CompilerStoreCollectionOutcome::Busy:
        return "busy";
    case CompilerStoreCollectionOutcome::CollectedByCheckout:
        return "collected by its repository's maintenance";
    case CompilerStoreCollectionOutcome::NoStore:
        return "no store";
    case CompilerStoreCollectionOutcome::NoCollector:
        return "no collector in its revision";
    }
    return "unknown";
}

// $1: store; rest: workspace parent dirs. Prints clock, store presence, resolved dirs, workspace
// data/target
// and active run app-targets, repo maintenance flag, non-blocking/non-creating lock check, and
// schedule.
std::string_view compilerStoreInspectionScript() noexcept
{
    return R"sh(
set -u
store=$1
shift
state=${store%/*}
printf 'NOW\t%s\n' "$(date +%s)"
if [ -L "$store" ] || [ ! -d "$store" ]; then
    exit 0
fi
echo PRESENT
for folder in "$@"; do
    real=$(cd -P -- "$folder" 2>/dev/null && pwd -P) || continue
    printf 'FOLDER\t%s\n' "$real"
    for target in "$real"/sds-execution-*/data/target "$real"/sds-execution-*/data/runs/*/app-targets; do
        if [ -d "$target" ] && [ ! -L "$target" ]; then
            printf 'TARGET\t%s\n' "$target"
        fi
    done
done
if [ -e "$state/maintenance/objects.json" ]; then
    echo CHECKOUT
fi
lock="$store/collection.lock"
if [ -f "$lock" ] && [ ! -L "$lock" ]; then
    status=0
    flock -n -E 75 "$lock" true 2>/dev/null || status=$?
    if [ "$status" -eq 75 ]; then
        echo BUSY
    fi
fi
if [ -f "$store/collection.json" ] && [ ! -L "$store/collection.json" ]; then
    echo SCHEDULE
    head -c 65536 -- "$store/collection.json"
fi
)sh";
}

// $1: store, $2: rev, $3: exported collector dir, $4: pin ref (compilerStoreCollectorRef); rest:
// pass cmd. Prints FALLBACK if using pinned collector.
// Runs detached at lowest CPU/idle I/O priority and removes its collector on exit (stale ones after
// 1 h).
std::string_view compilerStoreStartScript() noexcept
{
    return R"sh(
set -eu
store=$1
revision=$2
collector=$3
pin=$4
shift 4
state=${store%/*}
common=${state%/*}
find "$state" -mindepth 1 -maxdepth 1 -name 'compiler-cache-collector.*' -mmin +60 \
    -exec chmod -R u+rwX -- {} + -exec rm -rf -- {} + 2>/dev/null || :
collects() {
    git --git-dir="$common" cat-file blob "$1:scripts/cache_maintenance.py" 2>/dev/null |
        grep -q -e '--workspaces-listed-at'
}
if collects "$revision"; then
    git --git-dir="$common" update-ref "$pin" "$revision" 2>/dev/null || :
elif pinned=$(git --git-dir="$common" rev-parse -q --verify "$pin^{commit}" 2>/dev/null) && collects "$pinned"; then
    revision=$pinned
    printf 'FALLBACK\t%s\n' "$revision"
else
    echo NOCOLLECTOR
    exit 0
fi
command -v setsid >/dev/null 2>&1 || { echo "setsid is missing" >&2; exit 1; }
mkdir -m 700 -- "$collector"
if ! git --git-dir="$common" archive --format=tar "$revision" scripts | tar -x -C "$collector"; then
    rm -rf -- "$collector"
    echo "Could not export the collector of $revision" >&2
    exit 1
fi
setsid sh -c '
collector=$1
shift
trap "rm -rf -- \"\$collector\"" EXIT
trap "exit 129" HUP
trap "exit 130" INT
trap "exit 143" TERM
if command -v ionice >/dev/null 2>&1; then
    nice -n 19 ionice -c 3 "$@"
else
    nice -n 19 "$@"
fi
' sds-compiler-cache-collection "$collector" "$@" </dev/null >/dev/null 2>&1 &
printf 'STARTED\t%s\n' "$!"
)sh";
}

CompilerStoreInspection parseCompilerStoreInspection(std::string_view text)
{
    CompilerStoreInspection inspection;
    std::size_t position = 0;
    while (position < text.size()) {
        const auto end = text.find('\n', position);
        const auto line = text.substr(position, end == std::string_view::npos ? std::string_view::npos : end - position);
        position = end == std::string_view::npos ? text.size() : end + 1;
        if (line.rfind("NOW\t", 0) == 0) {
            inspection.now = std::strtod(std::string(line.substr(4)).c_str(), nullptr);
        } else if (line == "PRESENT") {
            inspection.present = true;
        } else if (line.rfind("FOLDER\t", 0) == 0) {
            inspection.folders.emplace_back(line.substr(7));
        } else if (line.rfind("TARGET\t", 0) == 0) {
            inspection.targets.emplace_back(line.substr(7));
        } else if (line == "CHECKOUT") {
            inspection.collectedByCheckout = true;
        } else if (line == "BUSY") {
            inspection.busy = true;
        } else if (line == "SCHEDULE") {
            inspection.schedule = std::string(text.substr(position));
            break;
        }
    }
    return inspection;
}

bool compilerStoreCollectionDue(const std::optional<std::string>& schedule, double now)
{
    if (!schedule) {
        return true;
    }
    const auto document = nlohmann::json::parse(*schedule, nullptr, false);
    if (!document.is_object()) {
        return true;
    }
    const auto due = document.find("due");
    if (due == document.end() || !due->is_number()) {
        return true;
    }
    const auto at = due->get<double>();
    return !std::isfinite(at) || now >= at;
}

CompilerStoreCollectionOutcome decideCompilerStoreCollection(const CompilerStoreInspection& inspection)
{
    if (!inspection.present) {
        return CompilerStoreCollectionOutcome::NoStore;
    }
    if (inspection.collectedByCheckout) {
        return CompilerStoreCollectionOutcome::CollectedByCheckout;
    }
    if (inspection.busy) {
        return CompilerStoreCollectionOutcome::Busy;
    }
    if (!compilerStoreCollectionDue(inspection.schedule, inspection.now)) {
        return CompilerStoreCollectionOutcome::NotDue;
    }
    return CompilerStoreCollectionOutcome::Started;
}

namespace {

// Whether `target` is the `data/target` of a workspace directly in one of `folders`, or the `app-targets` folder of
// one of its runs (`data/runs/<run>/app-targets`), as the inspection lists them.
bool workspaceTargetIn(const std::vector<std::string>& folders, const std::string& target)
{
    if (target.find('\0') != std::string::npos) {
        return false;
    }
    std::vector<std::string> parts;
    for (std::size_t at = 0; at <= target.size();) {
        const auto next = target.find('/', at);
        const auto end = next == std::string::npos ? target.size() : next;
        parts.push_back(target.substr(at, end - at));
        at = end + 1;
    }
    const auto plain = [](const std::string& part) { return !part.empty() && part != "." && part != ".."; };
    constexpr std::string_view prefix = "sds-execution-";
    // <folder>/<workspace>/data/target, or <folder>/<workspace>/data/runs/<run>/app-targets.
    for (const std::size_t tail : {std::size_t{3}, std::size_t{5}}) {
        if (parts.size() <= tail + 1) {
            continue;
        }
        const auto at = parts.size() - tail;
        const auto& workspace = parts[at];
        const bool shaped = tail == 3 ? parts[at + 1] == "data" && parts[at + 2] == "target"
                                      : parts[at + 1] == "data" && parts[at + 2] == "runs" && plain(parts[at + 3]) &&
                                            parts[at + 4] == "app-targets";
        if (!shaped || workspace.size() <= prefix.size() || workspace.compare(0, prefix.size(), prefix) != 0) {
            continue;
        }
        std::string folder;
        for (std::size_t i = 0; i < at; ++i) {
            folder += (i == 0 ? "" : "/") + parts[i];
        }
        if (folder.empty()) {
            folder = "/";
        }
        if (std::find(folders.begin(), folders.end(), folder) != folders.end()) {
            return true;
        }
    }
    return false;
}

}

std::vector<std::string> compilerStorePassCommand(const CompilerStoreSite& site, const std::string& collector,
                                                  const CompilerStoreInspection& view, bool sandboxed)
{
    const std::string sandboxCollector = sandboxBase + "/collector";
    const auto program = (sandboxed ? sandboxCollector : collector) + "/scripts/cache_maintenance.py";
    std::vector<std::string> pass{"python3", "-B", program, "--collector", "objects", "--apply",
                                  "--compiler-cache", site.store, "--workspaces-listed-at",
                                  std::to_string(static_cast<long long>(std::floor(view.listedAt)))};
    if (!sandboxed) {
        return pass;
    }
    // Uses job namespaces plus --unshare-net (store-only pass needs no network), keeping host
    // cgroup namespace as in executeRun.
    // Uses fixed systemFoldersRoot instead of host root entries since the collector touches only
    // the store and bound targets.
    auto command = userNamespacePrefix();
    command.insert(command.end(), {"/usr/bin/bwrap", "--unshare-user", "--unshare-ipc", "--unshare-pid",
                                   "--unshare-uts", "--unshare-net", "--die-with-parent", "--new-session",
                                   "--clearenv"});
    const auto root = systemFoldersRoot();
    command.insert(command.end(), root.begin(), root.end());
    command.insert(command.end(), {"--dev", "/dev", "--proc", "/proc", "--tmpfs", "/tmp", "--tmpfs", "/var/tmp",
                                   "--tmpfs", "/run"});
    // Ro-binds each resolved target/app-targets (excluding sources/homes/logs) so GC sees live
    // links without bwrap symlink errors.
    // Placed after system dirs and /tmp so neither shadows a target; --ro-bind-try skips vanished
    // dirs, and root is remounted ro after the store.
    std::set<std::string> bound;
    for (const auto& target : view.targets) {
        if (workspaceTargetIn(view.folders, target) && bound.insert(target).second) {
            command.insert(command.end(), {"--ro-bind-try", target, target});
        }
    }
    command.insert(command.end(), {"--ro-bind", collector, sandboxCollector, "--bind", site.store, site.store,
                                   "--remount-ro", "/",
                                   "--setenv", "PATH", "/usr/local/bin:/usr/bin:/bin", "--setenv", "HOME", "/tmp",
                                   "--setenv", "TMPDIR", "/tmp", "--setenv", "LANG", "C.UTF-8",
                                   "--setenv", "LC_ALL", "C.UTF-8", "--chdir", sandboxCollector, "--"});
    command.insert(command.end(), pass.begin(), pass.end());
    return command;
}

CompilerStoreCollectionResult collectCompilerStore(const CompilerStoreSite& site, bool sandboxed,
                                                   const CompilerStoreFolders& current)
{
    constexpr std::string_view suffix = "/seeddesk/compiler-cache";
    if (site.store.empty() || site.store.front() != '/' || site.store.size() <= suffix.size() ||
        site.store.compare(site.store.size() - suffix.size(), suffix.size(), suffix) != 0 ||
        site.revision.empty() || site.revision.find_first_not_of("0123456789abcdef") != std::string::npos) {
        throw std::runtime_error("Not a compiler store and revision SDScheduler collects: " + site.store);
    }
    const Host host(site.host);
    // Bounded, so a machine that stops answering holds up neither the next store nor the service's end.
    const auto bounded = [&](const std::vector<std::string>& command, int seconds, const std::string& what) {
        auto output = runOn(host, command, {}, seconds);
        if (!host.isLocal() && output.status == 255) {
            const auto diag = classifySshError(output.errors.empty() ? output.text : output.errors, host.name());
            throw ConnectionLost(what + ": the connection to " + host.name() + " failed: " + diag.message,
                                 diag.kind, diag.loginUrl);
        }
        if (output.status != 0) {
            throw std::runtime_error(what + " on " + host.name() + ": " + output.said());
        }
        return std::move(output.text);
    };
    // The clock first, then the folders: a folder a preparation adds after the clock holds only workspaces made
    // after it, whose references the pass keeps; one added before it is among the folders read.
    const auto clock = bounded({"sh", "-c", "date +%s", "sds-compiler-cache-clock"}, 30,
                               "Could not read the clock beside the compiler store " + site.store);
    const double listedAt = std::strtod(clock.c_str(), nullptr);
    if (!std::isfinite(listedAt) || listedAt <= 0) {
        throw std::runtime_error("The clock beside the compiler store " + site.store + " on " + site.host +
                                 " said nothing usable");
    }
    const auto folders = current ? current() : site.workspaceFolders;
    std::vector<std::string> inspect{"sh", "-c", std::string(compilerStoreInspectionScript()),
                                     "sds-compiler-cache-inspect", site.store};
    inspect.insert(inspect.end(), folders.begin(), folders.end());
    const auto looked = bounded(inspect, 30, "Could not look at the compiler store " + site.store);
    auto view = parseCompilerStoreInspection(looked);
    view.listedAt = listedAt;
    CompilerStoreCollectionResult result;
    result.outcome = decideCompilerStoreCollection(view);
    if (result.outcome != CompilerStoreCollectionOutcome::Started) {
        return result;
    }
    std::random_device random;
    std::ostringstream name;
    name << std::hex << random() << random();
    const auto state = site.store.substr(0, site.store.size() - std::string_view("/compiler-cache").size());
    const auto collector = state + "/compiler-cache-collector." + name.str();
    std::vector<std::string> command{"sh", "-c", std::string(compilerStoreStartScript()),
                                     "sds-compiler-cache-start", site.store, site.revision, collector,
                                     std::string(compilerStoreCollectorRef)};
    const auto pass = compilerStorePassCommand(site, collector, view, sandboxed);
    command.insert(command.end(), pass.begin(), pass.end());
    const auto started = bounded(command, 120, "Could not start a pass over the compiler store " + site.store);
    if (started.rfind("NOCOLLECTOR", 0) == 0) {
        result.outcome = CompilerStoreCollectionOutcome::NoCollector;
        return result;
    }
    const auto at = started.find("STARTED\t");
    if (at == std::string::npos) {
        throw std::runtime_error("A pass over the compiler store " + site.store + " on " + site.host +
                                 " did not say it started");
    }
    result.pid = std::strtol(started.c_str() + at + 8, nullptr, 10);
    if (const auto fallback = started.find("FALLBACK\t"); fallback != std::string::npos) {
        const auto begin = fallback + 9;
        auto revision = started.substr(begin, started.find('\n', begin) - begin);
        if (!revision.empty() && revision.find_first_not_of("0123456789abcdef") == std::string::npos) {
            result.fallbackRevision = std::move(revision);
        }
    }
    return result;
}

CompilerStoreCollection::CompilerStoreCollection(Starter starter) : starter(std::move(starter)) {}

CompilerStoreCollection::~CompilerStoreCollection()
{
    {
        const std::lock_guard lock(mutex);
        stopping = true;
    }
    changed.notify_all();
    if (worker.joinable()) {
        worker.join();
    }
}

void CompilerStoreCollection::remember(CompilerStoreSite site)
{
    {
        const std::lock_guard lock(mutex);
        const auto key = std::make_pair(site.host, site.store);
        // A store seen for the first time is looked at at once; a newer revision waits for the next minute.
        remembered = remembered || known.count(key) == 0;
        // Workspaces on every folder another preparation used still link the store.
        auto folders = std::move(site.workspaceFolders);
        if (const auto found = known.find(key); found != known.end()) {
            folders.insert(folders.end(), found->second.workspaceFolders.begin(),
                           found->second.workspaceFolders.end());
        }
        for (auto& folder : folders) {
            while (folder.size() > 1 && folder.back() == '/') {
                folder.pop_back();
            }
        }
        std::sort(folders.begin(), folders.end());
        folders.erase(std::unique(folders.begin(), folders.end()), folders.end());
        folders.erase(std::remove_if(folders.begin(), folders.end(),
                                     [](const std::string& folder) { return folder.empty() || folder.front() != '/'; }),
                      folders.end());
        site.workspaceFolders = std::move(folders);
        known[std::move(key)] = std::move(site);
    }
    changed.notify_all();
}

void CompilerStoreCollection::forget(const std::string& host)
{
    const std::lock_guard lock(mutex);
    for (auto entry = known.begin(); entry != known.end();) {
        entry = entry->first.first == host ? known.erase(entry) : std::next(entry);
    }

}

std::vector<CompilerStoreSite> CompilerStoreCollection::sites() const
{
    const std::lock_guard lock(mutex);
    std::vector<CompilerStoreSite> list;
    for (const auto& [key, site] : known) {
        list.push_back(site);
    }
    return list;
}

std::map<std::string, std::string> CompilerStoreCollection::tick()
{
    std::map<std::string, std::string> said;
    for (const auto& site : sites()) {
        {
            const std::lock_guard lock(mutex);
            if (stopping) {
                break;
            }
        }
        const auto where = site.host + ":" + site.store;
        const auto key = std::make_pair(site.host, site.store);
        // The folders as they are when asked, which is after the machine's clock was read.
        const CompilerStoreFolders current = [this, &key, &site] {
            const std::lock_guard lock(mutex);
            const auto found = known.find(key);
            return found == known.end() ? site.workspaceFolders : found->second.workspaceFolders;
        };
        std::string text;
        try {
            const auto result = starter(site, current);
            text = std::string(toString(result.outcome));
            if (result.fallbackRevision) {
                // The newest preparation checked out a revision older than this collection: the store's pinned
                // collector keeps it collected until a newer preparation brings its own.
                text += " with the collector of " + *result.fallbackRevision;
            }
            if (result.pid) {
                text += " (process " + std::to_string(*result.pid) + ")";
            }
        } catch (const std::exception& error) {
            text = std::string("failed: ") + error.what();
        }
        said[where] = text;
        // A started pass is news each time; anything else only when it changes.
        const bool started = text.rfind("started", 0) == 0;
        const std::lock_guard lock(mutex);
        if (started || lastSaid[where] != text) {
            std::cerr << "Compiler store collection on " << where << ": " << text << '\n';
        }
        lastSaid[where] = text;
    }
    return said;
}

void CompilerStoreCollection::startThread()
{
    const std::lock_guard lock(mutex);
    if (!worker.joinable() && !stopping) {
        worker = std::thread([this] { loop(); });
    }
}

void CompilerStoreCollection::loop()
{
    // A pass that ran out of its time budget is due again a minute after it ended (`next_due` in
    // scripts/background_maintenance.py); looking each minute continues it at that pace.
    constexpr auto interval = std::chrono::minutes(1);
    while (true) {
        {
            std::unique_lock lock(mutex);
            changed.wait_for(lock, interval, [this] { return stopping || remembered; });
            if (stopping) {
                return;
            }
            remembered = false;
        }
        tick();
    }
}

CpuSlice::CpuSlice(Host host, double cores, std::string slicePrefix, bool idlePriority)
    : host(std::move(host)), cpuCores(cores), idlePriority(idlePriority)
{
    const auto quota = std::llround(cores * 1'000'000);
    if (quota <= 0) {
        throw std::runtime_error("The CPU target of " + this->host.name() + " disables execution");
    }
    // Only one service for this instance runs at a time, so a slice with its prefix that is there already belongs
    // to one that ended without stopping it, with every run still in it, which nothing will collect.
    const auto stopPattern = slicePrefix + "[0-9]*.slice";
    checkedOn(this->host, Host::userSystemd({"systemctl", "--user", "stop", stopPattern}),
              "Could not stop the CPU slices an earlier service left");
    const auto slice = slicePrefix + std::to_string(getpid()) + ".slice";
    // systemd measures the quota in microseconds of CPU time per second of wall time.
    checkedOn(this->host, Host::userSystemd({"busctl", "--user", "call", "org.freedesktop.systemd1",
                                             "/org/freedesktop/systemd1", "org.freedesktop.systemd1.Manager",
                                             "StartTransientUnit", "ssa(sv)a(sa(sv))", slice, "fail", "3",
                                             "CPUAccounting", "b", "true", "MemoryAccounting", "b", "true",
                                             "CPUQuotaPerSecUSec", "t", std::to_string(quota), "0"}),
              "Could not create the CPU slice");
    sliceName = slice;
    try {
        start(cores);
        if (this->idlePriority) {
            applyIdlePriority();
        }
    } catch (...) {
        stop();
        throw;
    }
}

std::unique_ptr<CpuSlice> CpuSlice::makeManualForTest(double cores)
{
    return std::unique_ptr<CpuSlice>(new CpuSlice(cores));
}

CpuSlice::~CpuSlice()
{
    stopQuotaWorker();
    stop();
}

void CpuSlice::stopQuotaWorker() noexcept
{
    {
        const std::lock_guard lock(quotaWorkerMutex);
        quotaWorkerStopping = true;
        pendingQuotaCores.reset();
    }
    quotaWorkerCv.notify_all();
    if (quotaWorker.joinable()) {
        quotaWorker.join();
    }
}

// The worker CPUs SeedDesk is told a run was admitted with: the whole CPU limit of the machine, which every run
// there shares.
std::string CpuSlice::workerCpus() const
{
    return std::to_string(std::max<long long>(
        1, static_cast<long long>(std::floor(cpuCores.load(std::memory_order_relaxed)))));
}

bool CpuSlice::updateQuota(double newCores)
{
    const auto quota = std::llround(newCores * 1'000'000);
    if (quota <= 0 || sliceName.empty()) {
        return false;
    }
    const std::lock_guard opLock(quotaOpMutex);
    const auto now = Clock::now();
    if (lastQuotaFailure != Clock::time_point{} && now - lastQuotaFailure < std::chrono::seconds(30)) {
        return false;
    }
    try {
        const auto out = runOn(host, Host::userSystemd({"busctl", "--user", "call", "org.freedesktop.systemd1",
                                                        "/org/freedesktop/systemd1", "org.freedesktop.systemd1.Manager",
                                                        "SetUnitProperties", "sba(sv)", sliceName, "true", "1",
                                                        "CPUQuotaPerSecUSec", "t", std::to_string(quota)}),
                               {}, 10);
        if (out.status != 0) {
            throw std::runtime_error(out.said());
        }
        lastQuotaFailure = Clock::time_point{};
        cpuCores.store(newCores, std::memory_order_relaxed);
        return true;
    } catch (const std::exception& error) {
        lastQuotaFailure = now;
        std::cerr << "Could not update CPU quota of " << sliceName << " on " << host.name() << ": "
                  << error.what() << '\n';
        return false;
    }
}

void CpuSlice::requestQuotaUpdate(double newCores)
{
    if (sliceName.empty() || std::llround(newCores * 1'000'000) <= 0) {
        return;
    }
    {
        const std::lock_guard lock(quotaWorkerMutex);
        if (quotaWorkerStopping) {
            return;
        }
        pendingQuotaCores = newCores;
        if (!quotaWorker.joinable()) {
            quotaWorker = std::thread([this] {
                while (true) {
                    double desired = 0.0;
                    {
                        std::unique_lock qlock(quotaWorkerMutex);
                        quotaWorkerCv.wait(qlock, [this] { return quotaWorkerStopping || pendingQuotaCores.has_value(); });
                        if (quotaWorkerStopping) {
                            return;
                        }
                        desired = *pendingQuotaCores;
                        pendingQuotaCores.reset();
                    }
                    if (std::abs(desired - cores()) > 0.05 && updateQuota(desired)) {
                        std::cout << host.name() << ": updated CPU limit to " << desired << " cores\n";
                    }
                }
            });
        }
    }
    quotaWorkerCv.notify_one();
}

void CpuSlice::applyIdlePriority() noexcept
{
    try {
        // The minimum weight rather than CPUWeight=idle: under cpu.idle=1 a task waking on a CPU that runs jobs can wait
        // tens of milliseconds, which costs the desktop frames. systemd writes cpu.idle=0 along with a numeric weight.
        checkedOn(host, Host::userSystemd({"systemctl", "--user", "set-property", "--runtime", sliceName, "CPUWeight=1"}),
                  "Could not set the job slice's CPU weight");
    } catch (const std::exception& error) {
        std::cerr << error.what() << '\n';
    }
    // Managers may accept properties for controllers they were never delegated.
    // An empty io.stat on a new slice is valid. Require the files at the actual
    // ControlGroup, including on SSH runners, before reporting the weight.
    ioWeightReadback = "request_failed";
    try {
        const auto request = runOn(host, Host::userSystemd({"systemctl", "--user", "set-property", "--runtime",
                                                           sliceName, "IOAccounting=yes", "IOWeight=10"}));
        ioWeightReadback = "controller_unavailable";
        const auto report = checkedOn(host, {"sh", "-c", "cat \"$1/io.stat\" >/dev/null && cat \"$1/io.weight\"",
                                             "sds-io", cgroupPath}, "Could not read the job slice's I/O controller");
        ioWeightReadback = request.status == 0 ? "weight_mismatch" : "request_failed";
        std::istringstream weights(report);
        std::string line;
        bool valid = std::getline(weights, line) && line == "default 10";
        while (valid && std::getline(weights, line)) {
            std::istringstream fields(line);
            std::string device, value, extra;
            fields >> device >> value;
            const auto colon = device.find(':');
            valid = value == "10" && !(fields >> extra) && colon != std::string::npos && colon > 0 &&
                    colon + 1 < device.size() && device.find(':', colon + 1) == std::string::npos &&
                    device.find_first_not_of("0123456789:") == std::string::npos;
        }
        if (valid) {
            ioWeightReadback = "verified_10";
            return;
        }
    } catch (const std::exception&) {
        // Keep the runner usable with its quota and memory limits intact.
    }
    std::cerr << host.name() << ": job slice I/O priority not verified (" << ioWeightReadback
              << "). Check io delegation to the systemd user manager and the installed host policy.\n";
}

void CpuSlice::start(double cores)
{
    checkedOn(host, Host::userSystemd({"systemctl", "--user", "start", sliceName}), "Could not start the CPU slice");
    auto group = checkedOn(host, Host::userSystemd({"systemctl", "--user", "show", "--property=ControlGroup",
                                                    "--value", sliceName}),
                           "Could not read the CPU slice's control group");
    if (group.size() < 2 || group.front() != '/' || group.back() != '\n') {
        throw std::runtime_error("The CPU slice on " + host.name() + " has no control group");
    }
    group.pop_back();
    const auto path = "/sys/fs/cgroup" + group;
    std::istringstream cpuMax(checkedOn(host, {"cat", path + "/cpu.max"}, "Could not read the CPU slice's quota"));
    std::uint64_t limit, period;
    if (!(cpuMax >> limit >> period) || period == 0 || limit == 0 ||
        std::abs(static_cast<double>(limit) - cores * period) > 1.0) {
        throw std::runtime_error("The kernel did not apply the requested CPU quota to " + sliceName + " on " +
                                 host.name());
    }
    cgroupPath = path;
}

void CpuSlice::stop() noexcept
{
    if (sliceName.empty()) {
        return;
    }
    if (!host.isLocal() && skipRemoteStop.load(std::memory_order_relaxed)) {
        return;
    }
    try {
        const auto stopped = runOn(host, Host::userSystemd({"systemctl", "--user", "stop", sliceName}), {}, 10);
        if (stopped.status != 0) {
            std::cerr << "Could not stop " << sliceName << " on " << host.name() << ": " << stopped.said() << '\n';
        }
    } catch (const std::exception& error) {
        std::cerr << "Could not stop " << sliceName << " on " << host.name() << ": " << error.what() << '\n';
    }
}

RunSampler::RunSampler(const Host& host, std::string job, std::function<std::optional<RunUsage>()> usage,
                       std::string logPath, std::shared_ptr<RunLiveTelemetry> live)
    : host(host), job(std::move(job)), usage(std::move(usage)), logPath(std::move(logPath)), live(std::move(live))
{
    try {
        worker = std::thread([this] { sample(); });
    } catch (const std::system_error&) {
        // The run goes on without measurements while it lasts; the final ones remain.
    }
}

RunSampler::~RunSampler()
{
    stop();
}

void RunSampler::stop()
{
    if (worker.joinable()) {
        {
            const std::lock_guard lock(mutex);
            stopping = true;
        }
        changed.notify_one();
        worker.join();
    }
}

void RunSampler::sample()
{
    std::optional<std::int64_t> lastRam;
    Clock::time_point lastAt{};
    Clock::time_point lastCpuAt{};
    bool haveLastCpu = false;
    double seconds = 0;
    double byteSeconds = 0;
    auto nextDisk = Clock::now();
    std::unique_lock lock(mutex);
    while (!stopping) {
        lock.unlock();
        const auto now = Clock::now();
        if (const auto current = usage()) {
            if (current->ram > 0 || current->swap > 0) {
                const auto bytes = current->ram + current->swap;
                if (lastRam && now > lastAt) {
                    const auto elapsed = std::chrono::duration<double>(now - lastAt).count();
                    byteSeconds += (static_cast<double>(*lastRam) + static_cast<double>(bytes)) * 0.5 * elapsed;
                    seconds += elapsed;
                }
                lastRam = bytes;
                lastAt = now;
                ramPeak = std::max(ramPeak, lastRam);
            }
            if (live && current->cpu && *current->cpu >= 0.0) {
                if (haveLastCpu && now > lastCpuAt) {
                    const auto elapsed = std::chrono::duration<double>(now - lastCpuAt).count();
                    const auto deltaUsec = static_cast<std::int64_t>(std::llround((*current->cpu) * elapsed * 1e6));
                    if (deltaUsec > 0) {
                        live->cpuUsec.fetch_add(deltaUsec, std::memory_order_relaxed);
                    }
                }
                lastCpuAt = now;
                haveLastCpu = true;
            }
        }
        if (now >= nextDisk) {
            // Only this run's private folders can be attributed to it. A machine that cannot be reached gives no
            // measurement; the run itself notices the lost connection. Nothing may escape this thread: an
            // exception there would end the whole service.
            try {
                if (live && !logPath.empty()) {
                    const auto output = runOn(
                        host,
                        {"sh", "-c",
                         "du -s -x -B1 -- \"$0\" 2>/dev/null | awk '{print \"disk\", $1}'; "
                         "stat -c 'log %s %Y' -- \"$1\" 2>/dev/null; true",
                         job, logPath},
                        {}, 10);
                    if (output.status == 0) {
                        std::istringstream lines(output.text);
                        for (std::string line; std::getline(lines, line);) {
                            std::istringstream fields(line);
                            std::string tag;
                            fields >> tag;
                            if (tag == "disk") {
                                std::int64_t bytes = -1;
                                if (fields >> bytes && bytes >= 0) {
                                    diskPeak = std::max(diskPeak, std::optional<std::int64_t>(bytes));
                                }
                            } else if (tag == "log") {
                                std::int64_t size = -1;
                                std::int64_t mtime = 0;
                                if (fields >> size >> mtime && size >= 0) {
                                    live->logBytes.store(size, std::memory_order_relaxed);
                                    live->logMtime.store(mtime, std::memory_order_relaxed);
                                }
                            }
                        }
                    }
                } else {
                    const auto output = runOn(host, {"du", "-s", "-x", "-B1", job}, {}, 10);
                    std::istringstream line(output.text);
                    std::int64_t bytes;
                    if (output.status == 0 && line >> bytes && bytes >= 0) {
                        diskPeak = std::max(diskPeak, std::optional<std::int64_t>(bytes));
                    }
                }
            } catch (const std::exception&) {
            }
            nextDisk = Clock::now() + std::chrono::seconds(5);
        }
        lock.lock();
        changed.wait_until(lock, now + std::chrono::seconds(1), [this] { return stopping; });
    }
    ramAverage = seconds > 0 ? std::optional<std::int64_t>(std::llround(byteSeconds / seconds)) : lastRam;
}

bool isExecutingKind(std::string_view kind) noexcept
{
    return kind == "tests" || kind == "vm";
}

namespace {

bool isHex16Lower(std::string_view s) noexcept
{
    if (s.size() != 16) {
        return false;
    }
    return std::all_of(s.begin(), s.end(), [](char c) {
        return (c >= '0' && c <= '9') || (c >= 'a' && c <= 'f');
    });
}

std::string stripCargoDigestName(std::string_view name)
{
    // Match `check_observation._CARGO_DIGEST`: `(Cargo [a-z]+) [0-9a-f]{16}`
    constexpr std::string_view prefix = "Cargo ";
    if (name.size() <= prefix.size() + 17 || name.substr(0, prefix.size()) != prefix) {
        return std::string(name);
    }
    const auto lastSpace = name.rfind(' ');
    if (lastSpace == std::string_view::npos || lastSpace <= prefix.size()) {
        return std::string(name);
    }
    const auto op = name.substr(prefix.size(), lastSpace - prefix.size());
    const auto hex = name.substr(lastSpace + 1);
    if (op.empty() || !std::all_of(op.begin(), op.end(), [](char c) { return c >= 'a' && c <= 'z'; }) ||
        !isHex16Lower(hex)) {
        return std::string(name);
    }
    return std::string(name.substr(0, lastSpace));
}

std::string sanitizeLaneNames(const std::vector<std::string>& names)
{
    constexpr std::size_t maxLaneBytes = 256;
    std::string text;
    for (std::size_t i = 0; i < names.size(); ++i) {
        if (i > 0) {
            text += " > ";
        }
        text += stripCargoDigestName(names[i]);
    }
    for (char& ch : text) {
        const unsigned char u = static_cast<unsigned char>(ch);
        if (u < 0x20 || u > 0x7E || ch == '/' || ch == '\\') {
            ch = '_';
        }
    }
    if (text.size() > maxLaneBytes) {
        text.resize(maxLaneBytes);
    }
    return text;
}

bool validVmName(std::string_view name) noexcept
{
    constexpr std::size_t maxJobBytes = 96;
    if (name.empty() || name.size() > maxJobBytes) {
        return false;
    }
    bool wordHasChar = false;
    for (const char ch : name) {
        if (ch == '-' || ch == '_') {
            if (!wordHasChar) {
                return false;
            }
            wordHasChar = false;
        } else if ((ch >= 'a' && ch <= 'z') || (ch >= '0' && ch <= '9')) {
            wordHasChar = true;
        } else {
            return false;
        }
    }
    return wordHasChar;
}

bool validDriveName(std::string_view name) noexcept
{
    constexpr std::size_t maxDriveBytes = 64;
    if (name.empty() || name.size() > maxDriveBytes) {
        return false;
    }
    const auto isAlnum = [](char c) {
        return (c >= 'A' && c <= 'Z') || (c >= 'a' && c <= 'z') || (c >= '0' && c <= '9');
    };
    if (!isAlnum(name.front())) {
        return false;
    }
    for (std::size_t i = 1; i < name.size(); ++i) {
        const char ch = name[i];
        if (!isAlnum(ch) && ch != '_' && ch != '.' && ch != '-') {
            return false;
        }
    }
    return true;
}

std::optional<std::int64_t> parseNonNegCounter(const nlohmann::json& obj, const char* field)
{
    const auto it = obj.find(field);
    if (it == obj.end() || it->is_boolean() || !it->is_number_integer()) {
        return std::nullopt;
    }
    const auto val = it->get<std::int64_t>();
    if (val < 0) {
        return std::nullopt;
    }
    return val;
}

std::optional<double> parseFiniteNumber(const nlohmann::json& obj, const char* field)
{
    const auto it = obj.find(field);
    if (it == obj.end() || it->is_boolean() || !it->is_number()) {
        return std::nullopt;
    }
    const double val = it->get<double>();
    if (!std::isfinite(val)) {
        return std::nullopt;
    }
    return val;
}

std::vector<std::string_view> splitLinesStripCr(std::string_view text)
{
    std::vector<std::string_view> lines;
    std::size_t pos = 0;
    while (pos < text.size()) {
        const auto nl = text.find('\n', pos);
        const auto end = (nl == std::string_view::npos) ? text.size() : nl;
        auto line = text.substr(pos, end - pos);
        if (!line.empty() && line.back() == '\r') {
            line.remove_suffix(1);
        }
        lines.push_back(line);
        if (nl == std::string_view::npos) {
            break;
        }
        pos = nl + 1;
    }
    return lines;
}

std::string jsonStringField(const nlohmann::json& obj, const char* key, std::string fallback = {})
{
    if (const auto it = obj.find(key); it != obj.end() && it->is_string()) {
        return it->get<std::string>();
    }
    return fallback;
}

std::string joinLines(const std::vector<std::string>& items)
{
    std::string out;
    for (std::size_t i = 0; i < items.size(); ++i) {
        if (i > 0) {
            out.push_back('\n');
        }
        out += items[i];
    }
    return out;
}

}

VmRunsSummary parseVmRunsJsonl(std::string_view text, bool truncated)
{
    constexpr std::size_t maxVmRuns = 8;
    constexpr std::size_t maxVmDrives = 8;
    constexpr std::size_t maxVmCases = 32;
    constexpr std::array<const char*, 5> driveFields{
        "read_bytes", "written_bytes", "read_operations", "write_operations", "flush_operations"};

    VmRunsSummary out;
    if (text.empty()) {
        return out;
    }
    auto lines = splitLinesStripCr(text);
    if (truncated && !lines.empty()) {
        lines.pop_back();
        ++out.dropped;
    }
    for (const auto line : lines) {
        if (line.empty()) {
            continue;
        }
        nlohmann::json doc;
        try {
            doc = nlohmann::json::parse(line);
        } catch (const nlohmann::json::exception&) {
            ++out.dropped;
            continue;
        }
        if (!doc.is_object() || !doc.contains("mode") || !doc["mode"].is_string() ||
            !validVmName(doc["mode"].get_ref<const std::string&>()) ||
            !doc.contains("cases") || !doc["cases"].is_array() || doc["cases"].size() > maxVmCases) {
            ++out.dropped;
            continue;
        }
        bool casesOk = true;
        auto casesArr = nlohmann::json::array();
        for (const auto& item : doc["cases"]) {
            if (!item.is_string() || !validVmName(item.get_ref<const std::string&>())) {
                casesOk = false;
                break;
            }
            casesArr.push_back(item.get<std::string>());
        }
        if (!casesOk) {
            ++out.dropped;
            continue;
        }
        nlohmann::json normalized{
            {"mode", doc["mode"].get<std::string>()},
            {"cases", std::move(casesArr)},
            {"incarnation", nullptr},
        };
        if (const auto inc = parseNonNegCounter(doc, "incarnation")) {
            normalized["incarnation"] = *inc;
        }
        if (!doc.contains("drives") || doc["drives"].is_null()) {
            if (!doc.contains("unobserved") || !doc["unobserved"].is_string()) {
                ++out.dropped;
                continue;
            }
            const auto& reason = doc["unobserved"].get_ref<const std::string&>();
            if (reason != "exited" && reason != "unanswered") {
                ++out.dropped;
                continue;
            }
            normalized["drives"] = nullptr;
            normalized["unobserved"] = reason;
        } else if (doc["drives"].is_array() && doc["drives"].size() <= maxVmDrives) {
            bool drivesOk = true;
            auto drivesArr = nlohmann::json::array();
            for (const auto& drv : doc["drives"]) {
                if (!drv.is_object() || !drv.contains("drive") || !drv["drive"].is_string() ||
                    !validDriveName(drv["drive"].get_ref<const std::string&>())) {
                    drivesOk = false;
                    break;
                }
                nlohmann::json entry{{"drive", drv["drive"].get<std::string>()}};
                for (const char* field : driveFields) {
                    if (const auto counter = parseNonNegCounter(drv, field)) {
                        entry[field] = *counter;
                    }
                }
                drivesArr.push_back(std::move(entry));
            }
            if (!drivesOk) {
                ++out.dropped;
                continue;
            }
            normalized["drives"] = std::move(drivesArr);
        } else {
            ++out.dropped;
            continue;
        }
        if (out.runsJson.size() >= maxVmRuns) {
            ++out.dropped;
            continue;
        }
        out.runsJson.push_back(normalized.dump(-1, ' ', false, nlohmann::json::error_handler_t::replace));
    }
    return out;
}

ExecutedChecksSummary countExecutedChecks(std::string_view eventsJsonl)
{
    constexpr std::size_t maxFailures = 4096;
    constexpr std::size_t maxFailedSteps = 64;
    constexpr std::size_t maxDepth = 64;

    struct ActiveExec
    {
        std::string check;
        std::optional<int> repetition;
        std::optional<double> startedAt;
    };

    ExecutedChecksSummary summary;
    std::map<std::string, std::string> started;
    std::map<std::string, std::string> outcomes;
    std::map<std::string, std::pair<std::string, std::string>> nodes;
    std::map<std::string, std::deque<ActiveExec>> running;
    std::map<std::string, double> failedNodes;
    std::set<std::string> failedBelow;
    std::set<std::string> executedSet;
    std::optional<double> origin;
    double lastAt = 0.0;

    const auto markParentFailed = [&](const std::string& identifier) {
        if (const auto it = nodes.find(identifier); it != nodes.end() && !it->second.first.empty()) {
            failedBelow.insert(it->second.first);
        }
    };
    const auto computeLane = [&](const std::string& identifier, bool including) {
        std::vector<std::string> chain;
        std::string current = nodes.count(identifier) ? nodes.at(identifier).first : std::string{};
        while (!current.empty() && current != "gate" && chain.size() < maxDepth) {
            chain.push_back(current);
            const auto it = nodes.find(current);
            current = (it != nodes.end()) ? it->second.first : std::string{};
        }
        std::reverse(chain.begin(), chain.end());
        if (including) {
            chain.push_back(identifier);
        }
        std::vector<std::string> names;
        names.reserve(chain.size());
        for (const auto& id : chain) {
            if (const auto it = nodes.find(id); it != nodes.end()) {
                names.push_back(it->second.second);
            }
        }
        return sanitizeLaneNames(names);
    };
    const auto recordEnded = [&](const std::string& identifier, const ActiveExec& exec,
                                 const std::string& outcome, std::optional<double> atOpt) {
        const bool isFailing = (outcome == "failed" || outcome == "interrupted");
        if (isFailing) {
            markParentFailed(identifier);
        }
        if (outcome == "skipped") {
            ++summary.telemetry.skipped;
            return;
        }
        executedSet.insert(exec.check);
        if (outcome != "interrupted" && atOpt && exec.startedAt) {
            auto& dur = summary.telemetry.durations[exec.check];
            dur.first += std::max(0.0, *atOpt - *exec.startedAt);
            ++dur.second;
        }
        if (isFailing) {
            if (summary.telemetry.failures.size() >= maxFailures) {
                ++summary.telemetry.failuresDropped;
            } else {
                const double atVal = atOpt.value_or(lastAt);
                const double offset = origin ? std::max(0.0, atVal - *origin) : 0.0;
                summary.telemetry.failures.push_back({exec.check, outcome, computeLane(identifier, false),
                                                      exec.repetition, std::round(offset * 1000.0) / 1000.0});
            }
        }
    };

    std::istringstream lines{std::string(eventsJsonl)};
    for (std::string line; std::getline(lines, line);) {
        if (line.empty()) {
            continue;
        }
        nlohmann::json event;
        try {
            event = nlohmann::json::parse(line);
        } catch (const nlohmann::json::exception&) {
            ++summary.invalidLines;
            continue;
        }
        if (!event.is_object()) {
            ++summary.invalidLines;
            continue;
        }
        const auto atOpt = parseFiniteNumber(event, "at");
        if (atOpt) {
            if (!origin) {
                origin = *atOpt;
            }
            lastAt = std::max(lastAt, *atOpt);
        }
        const auto kindIt = event.find("event");
        const auto keyIt = event.find("key");
        if (kindIt == event.end() || !kindIt->is_string() || keyIt == event.end() || !keyIt->is_string()) {
            continue;
        }
        const auto& kind = kindIt->get_ref<const std::string&>();
        const auto& key = keyIt->get_ref<const std::string&>();
        if (kind == "start") {
            const auto parentStr = jsonStringField(event, "parent");
            if (!parentStr.empty()) {
                if (const auto nameIt = event.find("name"); nameIt != event.end() && nameIt->is_string()) {
                    nodes[key] = {parentStr, nameIt->get<std::string>()};
                }
            }
            const auto checkIt = event.find("check");
            if (checkIt != event.end() && checkIt->is_string()) {
                const auto checkName = checkIt->get<std::string>();
                started[key] = checkName;
                std::optional<int> rep;
                if (const auto repIt = event.find("repetition");
                    repIt != event.end() && repIt->is_number_integer() && !repIt->is_boolean()) {
                    rep = repIt->get<int>();
                }
                running[key].push_back({checkName, rep, atOpt});
            } else if (event.value("kind", std::string{}) == "tests" && !parentStr.empty()) {
                if (const auto pIt = nodes.find(parentStr);
                    pIt != nodes.end() && pIt->second.second.rfind("Rust tests ", 0) == 0) {
                    ++summary.telemetry.unidentified;
                }
            }
        } else if (kind == "finish") {
            const auto runIt = running.find(key);
            if (runIt != running.end() && !runIt->second.empty()) {
                const auto exec = runIt->second.front();
                runIt->second.pop_front();
                if (runIt->second.empty()) {
                    running.erase(runIt);
                }
                const auto outcome = jsonStringField(event, "outcome");
                const bool knownOutcome =
                    (outcome == "passed" || outcome == "failed" || outcome == "skipped" || outcome == "interrupted");
                outcomes[exec.check] = outcome.empty() ? std::string("unknown") : outcome;
                const std::string normalizedOutcome = knownOutcome
                    ? outcome
                    : (event.contains("success") && event["success"].is_boolean() && event["success"].get<bool>()
                           ? std::string("passed")
                           : std::string("failed"));
                recordEnded(key, exec, normalizedOutcome, atOpt);
            } else {
                const auto found = started.find(key);
                if (found != started.end()) {
                    outcomes[found->second] = jsonStringField(event, "outcome", "unknown");
                } else if (event.contains("success") && event["success"].is_boolean() && !event["success"].get<bool>()) {
                    failedNodes.try_emplace(key, atOpt.value_or(lastAt));
                    markParentFailed(key);
                }
            }
        }
    }
    // Any check still running when the job exited ended interrupted for check-history telemetry
    // (without changing `executedChecks` used by the Zero-Test Guard).
    for (const auto& [key, queue] : running) {
        for (const auto& exec : queue) {
            recordEnded(key, exec, "interrupted", origin ? std::optional<double>(lastAt) : std::nullopt);
        }
    }
    summary.startedChecks = started.size();
    for (const auto& [check, outcome] : outcomes) {
        static_cast<void>(check);
        if (outcome == "passed" || outcome == "failed") {
            ++summary.executedChecks;
            if (outcome == "failed") {
                ++summary.failedChecks;
            }
        } else if (outcome == "skipped") {
            ++summary.skippedChecks;
        }
    }
    summary.telemetry.executed.assign(executedSet.begin(), executedSet.end());
    std::vector<std::pair<double, std::string>> stepPairs;
    for (const auto& [identifier, atVal] : failedNodes) {
        if (failedBelow.count(identifier) == 0) {
            stepPairs.emplace_back(atVal, identifier);
        }
    }
    std::sort(stepPairs.begin(), stepPairs.end());
    for (std::size_t i = 0; i < stepPairs.size() && i < maxFailedSteps; ++i) {
        summary.telemetry.failedSteps.push_back(computeLane(stepPairs[i].second, true));
    }
    return summary;
}

namespace {

constexpr std::array<const char*, 4> certificateEnvVars{
    "SSL_CERT_FILE", "REQUESTS_CA_BUNDLE", "CURL_CA_BUNDLE", "NODE_EXTRA_CA_CERTS"};

bool safeAbsoluteCertPath(std::string_view path)
{
    if (path.size() < 2 || path.front() != '/' || path.size() > 4096) {
        return false;
    }
    for (const unsigned char ch : path) {
        if (ch == '\0' || ch == ':' || ch < 32 || (ch >= 127 && ch < 160)) {
            return false;
        }
    }
    std::size_t pos = 1;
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

}

std::vector<std::string> buildCertificateBwrapArgs(const std::map<std::string, std::string>& env)
{
    std::vector<std::string> args;
    std::set<std::string> boundPaths;
    for (const char* name : certificateEnvVars) {
        const auto found = env.find(name);
        if (found == env.end() || !safeAbsoluteCertPath(found->second)) {
            continue;
        }
        if (boundPaths.insert(found->second).second) {
            args.insert(args.end(), {"--ro-bind-try", found->second, found->second});
        }
        args.insert(args.end(), {"--setenv", name, found->second});
    }
    return args;
}

std::map<std::string, std::string> currentCertificateEnv()
{
    std::map<std::string, std::string> env;
    for (const char* name : certificateEnvVars) {
        if (const char* value = std::getenv(name); value != nullptr && value[0] != '\0') {
            env.emplace(name, value);
        }
    }
    return env;
}

FinalUsageReport parseFinalUsageReport(std::string_view reportText)
{
    FinalUsageReport parsed;
    std::istringstream lines{std::string(reportText)};
    for (std::string line; std::getline(lines, line);) {
        std::istringstream fields(line);
        std::string key;
        std::int64_t value = -1;
        fields >> key;
        if (key == "started") {
            parsed.started = true;
        } else if (fields >> value && value >= 0) {
            if (key == "exit-status") {
                parsed.commandStatus = static_cast<int>(value);
            } else if (key == "cpu_usec") {
                parsed.cpuUsec = value;
            } else if (key == "ram_peak") {
                parsed.ramPeak = value;
            } else if (key == "ram_current") {
                parsed.ramCurrent = value;
            } else if (key == "disk") {
                parsed.disk = value;
            } else if (key == "oom_local") {
                parsed.oomLocal = value;
            } else if (key == "oom_kill") {
                parsed.oomKill = value;
            } else if (key == "memory_max") {
                parsed.memoryMax = value;
            } else if (key == "io_read_bytes") {
                parsed.io.readBytes = value;
            } else if (key == "io_written_bytes") {
                parsed.io.writtenBytes = value;
            } else if (key == "io_read_ops") {
                parsed.io.readOperations = value;
            } else if (key == "io_write_ops") {
                parsed.io.writeOperations = value;
            } else if (key == "io_some_ms") {
                parsed.io.ioSomeMs = value;
            } else if (key == "io_full_ms") {
                parsed.io.ioFullMs = value;
            }
        }
    }
    return parsed;
}

namespace {

std::string sanitizeSingleLine(std::string_view input, std::size_t maxLen)
{
    std::string out;
    out.reserve(std::min(input.size(), maxLen));
    bool prevSpace = false;
    for (const unsigned char ch : input) {
        if (ch < 0x20 || ch == 0x7f) {
            if (!out.empty() && !prevSpace && out.size() < maxLen) {
                out.push_back(' ');
                prevSpace = true;
            }
            continue;
        }
        if (ch == ' ' && (out.empty() || prevSpace)) {
            continue;
        }
        if (out.size() >= maxLen) {
            break;
        }
        out.push_back(static_cast<char>(ch));
        prevSpace = (ch == ' ');
    }
    while (!out.empty() && out.back() == ' ') {
        out.pop_back();
    }
    return out;
}

bool cgroupFieldMatchesLeaf(std::string_view line, std::string_view fieldPrefix, std::string_view leaf)
{
    if (leaf.empty()) {
        return false;
    }
    const auto fieldPos = line.find(fieldPrefix);
    if (fieldPos == std::string_view::npos) {
        return false;
    }
    const auto valStart = fieldPos + fieldPrefix.size();
    const auto valEnd = line.find(',', valStart);
    const auto val = valEnd == std::string_view::npos ? line.substr(valStart) : line.substr(valStart, valEnd - valStart);
    const std::string needle = "/" + std::string(leaf);
    const bool bareUnit = leaf.find('.') == std::string_view::npos;
    std::size_t pos = 0;
    while ((pos = val.find(needle, pos)) != std::string_view::npos) {
        const auto after = pos + needle.size();
        if (after == val.size() || val[after] == '/') {
            return true;
        }
        if (bareUnit) {
            const auto tail = val.substr(after);
            for (const std::string_view suffix : {std::string_view{".service"}, std::string_view{".scope"}}) {
                if (tail.size() >= suffix.size() && tail.substr(0, suffix.size()) == suffix &&
                    (tail.size() == suffix.size() || tail[suffix.size()] == '/')) {
                    return true;
                }
            }
        }
        pos = after;
    }
    return false;
}

bool isGenericCargoSpan(std::string_view name)
{
    constexpr std::string_view prefix = "Cargo ";
    if (name.size() <= prefix.size() + 17 || name.substr(0, prefix.size()) != prefix) {
        return false;
    }
    const auto space = name.rfind(' ');
    if (space == std::string_view::npos || name.size() - space - 1 != 16) {
        return false;
    }
    for (std::size_t i = space + 1; i < name.size(); ++i) {
        const char ch = name[i];
        if (!((ch >= '0' && ch <= '9') || (ch >= 'a' && ch <= 'f'))) {
            return false;
        }
    }
    return true;
}

std::string stripTrailingPeriod(std::string_view text)
{
    while (!text.empty() && (text.back() == '.' || text.back() == ' ' || text.back() == '\r')) {
        text.remove_suffix(1);
    }
    return std::string(text);
}

constexpr std::string_view oomContextScript =
    "dur=$2; "
    "end=$(date +%s 2>/dev/null || echo 0); "
    "start=$((end - dur - 15)); [ \"$start\" -lt 0 ] && start=0; "
    "printf '__SDS_OOM_KERNEL_BEGIN__\\n'; "
    "if klog=$(journalctl -k -o cat --no-pager --since \"@$start\" --until \"@$((end + 5))\" 2>/dev/null) && [ -n \"$klog\" ]; then "
    "  printf '%s\\n' \"$klog\" | grep -aE 'oom-kill:|Killed process' | tail -c 65536 || true; "
    "elif klog=$(dmesg 2>/dev/null) && [ -n \"$klog\" ]; then "
    "  printf '%s\\n' \"$klog\" | grep -aE 'oom-kill:|Killed process' | tail -c 65536 || true; "
    "fi; "
    "printf '\\n__SDS_OOM_EVENTS_BEGIN__\\n'; "
    "if [ -s \"$0/progress/events.jsonl\" ]; then head -c 4194304 \"$0/progress/events.jsonl\" 2>/dev/null || true; fi; "
    "printf '\\n__SDS_OOM_LOG_BEGIN__\\n'; "
    "if [ -s \"$1\" ]; then tail -c 65536 \"$1\" 2>/dev/null || true; fi; "
    "true";

}

std::vector<std::string> parseOomKilledProcesses(std::string_view kernelLog, std::string_view unitOrCgroupLeaf)
{
    std::vector<std::string> results;
    std::unordered_set<std::string> seen;
    bool pendingKilledLine = false;
    std::istringstream stream{std::string(kernelLog)};
    for (std::string line; std::getline(stream, line);) {
        if (!line.empty() && line.back() == '\r') {
            line.pop_back();
        }
        const std::string_view view(line);
        if (view.find("oom-kill:") != std::string_view::npos) {
            const bool matched = cgroupFieldMatchesLeaf(view, "oom_memcg=", unitOrCgroupLeaf) ||
                cgroupFieldMatchesLeaf(view, "task_memcg=", unitOrCgroupLeaf);
            pendingKilledLine = false;
            if (!matched) {
                continue;
            }
            std::string task;
            std::string pid;
            const auto taskPos = view.find(",task=");
            if (taskPos != std::string_view::npos) {
                const auto taskStart = taskPos + 6;
                const auto pidTag = view.find(",pid=", taskStart);
                const auto taskEnd = pidTag != std::string_view::npos ? pidTag : view.find(',', taskStart);
                const auto rawTask = taskEnd == std::string_view::npos
                    ? view.substr(taskStart)
                    : view.substr(taskStart, taskEnd - taskStart);
                task = sanitizeSingleLine(rawTask, 64);
                if (pidTag != std::string_view::npos) {
                    const auto pidStart = pidTag + 5;
                    std::size_t pidEnd = pidStart;
                    while (pidEnd < view.size() && view[pidEnd] >= '0' && view[pidEnd] <= '9') {
                        ++pidEnd;
                    }
                    if (pidEnd > pidStart) {
                        pid = std::string(view.substr(pidStart, pidEnd - pidStart));
                    }
                }
            }
            if (!task.empty()) {
                const std::string entry = pid.empty() ? task : (task + " (pid " + pid + ")");
                if (seen.insert(entry).second) {
                    results.push_back(entry);
                }
            } else {
                pendingKilledLine = true;
            }
            continue;
        }
        if (pendingKilledLine) {
            pendingKilledLine = false;
            const auto pos = view.find("Killed process ");
            if (pos != std::string_view::npos) {
                const auto pidStart = pos + 15;
                std::size_t pidEnd = pidStart;
                while (pidEnd < view.size() && view[pidEnd] >= '0' && view[pidEnd] <= '9') {
                    ++pidEnd;
                }
                const auto openParen = view.find('(', pidEnd);
                const auto closeParen = openParen == std::string_view::npos ? std::string_view::npos
                                                                            : view.find(')', openParen + 1);
                if (openParen != std::string_view::npos && closeParen != std::string_view::npos &&
                    closeParen > openParen + 1) {
                    const auto task = sanitizeSingleLine(view.substr(openParen + 1, closeParen - openParen - 1), 64);
                    const auto pid = pidEnd > pidStart ? std::string(view.substr(pidStart, pidEnd - pidStart))
                                                       : std::string{};
                    if (!task.empty()) {
                        const std::string entry = pid.empty() ? task : (task + " (pid " + pid + ")");
                        if (seen.insert(entry).second) {
                            results.push_back(entry);
                        }
                    }
                }
            }
        }
    }
    return results;
}

std::string inferActiveBuildStep(std::string_view eventsJsonl, std::string_view logTail)
{
    std::vector<std::string> order;
    std::map<std::string, std::string> unfinished;
    if (!eventsJsonl.empty()) {
        std::istringstream stream{std::string(eventsJsonl)};
        for (std::string line; std::getline(stream, line);) {
            if (line.empty()) {
                continue;
            }
            try {
                const auto ev = nlohmann::json::parse(line);
                if (!ev.is_object()) {
                    continue;
                }
                const auto evType = ev.value("event", std::string{});
                const auto evKey = ev.contains("key") && ev["key"].is_string()
                    ? ev["key"].get<std::string>()
                    : (ev.contains("key") ? ev["key"].dump() : std::string{});
                if (evKey.empty()) {
                    continue;
                }
                if (evType == "start") {
                    std::string name = ev.value("name", std::string{});
                    if (name.empty()) {
                        name = ev.value("check", std::string{});
                    }
                    if (unfinished.find(evKey) == unfinished.end()) {
                        order.push_back(evKey);
                    }
                    unfinished[evKey] = sanitizeSingleLine(name, 160);
                } else if (evType == "finish") {
                    unfinished.erase(evKey);
                }
            } catch (const std::exception&) {
            }
        }
    }
    std::vector<std::string> descriptive;
    std::string fallbackCargoSpan;
    for (const auto& key : order) {
        const auto it = unfinished.find(key);
        if (it == unfinished.end() || it->second.empty()) {
            continue;
        }
        if (isGenericCargoSpan(it->second)) {
            fallbackCargoSpan = it->second;
        } else {
            descriptive.push_back(it->second);
        }
    }
    if (!descriptive.empty()) {
        if (descriptive.size() >= 2) {
            const std::string combined = descriptive[descriptive.size() - 2] + " / " + descriptive.back();
            return sanitizeSingleLine(combined, 160);
        }
        return descriptive.back();
    }

    // Fallback for jobs or older revisions without structured `job_trace` spans: inspect the
    // end of the job log backwards for the last announced build or VM step.
    if (!logTail.empty()) {
        std::vector<std::string> lines;
        std::istringstream stream{std::string(logTail)};
        for (std::string line; std::getline(stream, line);) {
            lines.push_back(std::move(line));
        }
        std::string compilingFallback;
        for (auto it = lines.rbegin(); it != lines.rend(); ++it) {
            std::string_view line(*it);
            while (!line.empty() && (line.back() == '\r' || line.back() == ' ')) {
                line.remove_suffix(1);
            }
            if (line.empty()) {
                continue;
            }
            if (line.rfind("[production] Starting ", 0) == 0) {
                return sanitizeSingleLine(stripTrailingPeriod(line.substr(22)), 160);
            }
            if (line.rfind("Building the fault executables of ", 0) == 0) {
                return sanitizeSingleLine("fault build: " + stripTrailingPeriod(line.substr(34)), 160);
            }
            if (line.rfind("Building the file-operations probe ", 0) == 0) {
                return sanitizeSingleLine(stripTrailingPeriod(line), 160);
            }
            if (line.rfind("Building the managed X server's pinned ", 0) == 0) {
                return sanitizeSingleLine("Xwayland build (" + stripTrailingPeriod(line.substr(39)) + ")", 160);
            }
            if (line.rfind("Starting the focused ", 0) == 0 || line.rfind("Starting only the focused ", 0) == 0) {
                return sanitizeSingleLine(stripTrailingPeriod(line), 160);
            }
            if (line.find("make: Entering directory '") != std::string_view::npos &&
                line.find("/sdscheduler'") != std::string_view::npos) {
                return "sdscheduler build";
            }
            if (compilingFallback.empty()) {
                std::string_view trimmed = line;
                if (trimmed.rfind("[production] ", 0) == 0) {
                    trimmed.remove_prefix(13);
                }
                while (!trimmed.empty() && trimmed.front() == ' ') {
                    trimmed.remove_prefix(1);
                }
                if (trimmed.rfind("Compiling ", 0) == 0) {
                    auto rest = trimmed.substr(10);
                    const auto space = rest.find(' ');
                    if (space != std::string_view::npos) {
                        rest = rest.substr(0, space);
                    }
                    const auto crate = sanitizeSingleLine(rest, 80);
                    if (!crate.empty()) {
                        compilingFallback = "compiling " + crate;
                    }
                }
            }
        }
        if (!compilingFallback.empty()) {
            return compilingFallback;
        }
    }
    return fallbackCargoSpan;
}

std::string formatMemoryCeilingError(std::string_view jobId, std::int64_t ceilingBytes,
                                     const std::vector<std::string>& killedProcesses, std::string_view activeStep)
{
    std::string message = std::string(jobId) + " reached its memory ceiling of " +
        formatBytes(static_cast<double>(ceilingBytes)) + ", and the kernel ended ";
    if (killedProcesses.empty()) {
        message += "one of its processes";
    } else {
        constexpr std::size_t maxShown = 4;
        const auto count = std::min(killedProcesses.size(), maxShown);
        for (std::size_t i = 0; i < count; ++i) {
            if (i > 0) {
                message += ", ";
            }
            message += killedProcesses[i];
        }
        if (killedProcesses.size() > maxShown) {
            message += ", and " + std::to_string(killedProcesses.size() - maxShown) + " more";
        }
    }
    if (!activeStep.empty()) {
        message += " during \"" + sanitizeSingleLine(activeStep, 160) + "\"";
    }
    return message;
}

// How a completed run's state is read on its machine, outside the job's sandbox. `exit-status` is read only from
// a regular file (never a named pipe or link) and capped to 64 bytes so a job cannot block or exhaust memory here.
constexpr std::string_view runFinalReportScript =
    "test -e \"$0/started\" && echo started; "
    "[ -f \"$0/exit-status\" ] && [ ! -L \"$0/exit-status\" ] && "
    "printf 'exit-status %s\\n' \"$(head -c 64 \"$0/exit-status\")\"; "
    "cat \"$1\" 2>/dev/null; du -s -x -B1 \"$2\" 2>/dev/null | sed 's/^/disk /'; true";

std::string_view runFinalReportScriptSource() noexcept
{
    return runFinalReportScript;
}

std::string_view finalUsageScriptSource() noexcept
{
    return finalUsageScript;
}

std::string_view jobCommandScriptSource() noexcept
{
    return jobCommandScript;
}

std::string_view jobAbstractSocketScopeSource() noexcept
{
    return jobAbstractSocketScope;
}

std::string_view stageDiagnosticInputsScriptSource() noexcept
{
    return stageDiagnosticInputsScript;
}

std::string_view diagnosticInputsPreflightScriptSource() noexcept
{
    return diagnosticInputsPreflightScript;
}

std::string serializeDiagnosticInputsWire(const DiagnosticInputPackage& package)
{
    if (package.manifestJson.empty() || package.manifestJson.size() > diagnosticInputsManifestMaxBytes) {
        throw std::runtime_error("Diagnostic input manifest size is out of bounds");
    }
    std::size_t totalBytes = 4 + package.manifestJson.size();
    for (const auto& file : package.files) {
        if (file.data.size() != file.sizeBytes) {
            throw std::runtime_error("Diagnostic input " + file.name + " payload size does not match manifest");
        }
        totalBytes += file.data.size();
    }
    std::string wire;
    wire.reserve(totalBytes);
    const std::uint32_t manifestLen = static_cast<std::uint32_t>(package.manifestJson.size());
    wire.push_back(static_cast<char>((manifestLen >> 24) & 0xffu));
    wire.push_back(static_cast<char>((manifestLen >> 16) & 0xffu));
    wire.push_back(static_cast<char>((manifestLen >> 8) & 0xffu));
    wire.push_back(static_cast<char>(manifestLen & 0xffu));
    wire.append(package.manifestJson);
    for (const auto& file : package.files) {
        wire.append(file.data);
    }
    return wire;
}

void stageDiagnosticInputs(const Host& host, const std::string& jobDir, const DiagnosticInputPackage& package)
{
    const auto payload = serializeDiagnosticInputsWire(package);
    checkedOn(host, {"/usr/bin/python3", "-I", "-c", std::string(stageDiagnosticInputsScript), jobDir},
              "Could not stage diagnostic inputs", payload);
}

std::vector<std::string> systemdRunUnitProperties(const CpuSlice& slice, const Decision& decision,
                                                  const TestCase& testCase, const Workspace& workspace,
                                                  const std::string& finalUsage, std::chrono::seconds runTimeLimit,
                                                  std::int64_t defaultJobMemoryLimit)
{
    std::vector<std::string> args{
        "/usr/bin/systemd-run", "--user", "--slice=" + slice.name(),
        "--wait", "--pipe", "--collect", "--quiet", "--unit=" + decision.run.systemdName,
        "--property=ExitType=cgroup", "--property=KillMode=control-group",
        // Bound stop-sigterm escalation so a bwrap pid-namespace init race or SIGTERM-ignoring
        // job process is SIGKILLed within 5 s instead of blocking cancel/stop/shutdown for systemd's
        // 90 s default stop timeout.
        "--property=TimeoutStopSec=5s", "--property=SendSIGKILL=yes",
        "--property=RuntimeMaxSec=" + std::to_string(runTimeLimit.count()),
        "--property=CPUAccounting=yes", "--property=MemoryAccounting=yes", "--property=IOAccounting=yes",
        testCase.kind == "vm" ? "--property=IOWeight=1000" : "--property=IOWeight=100",
        "--property=OOMScoreAdjust=1000",
        // The user manager starts units with umask 0002, so every file a job made would be
        // writable by its group; SeedDesk refuses to install a runtime built that way.
        "--property=UMask=0022",
        "--setenv=SDS_USAGE_SCRIPT=" + (workspace.data() / "final-usage.sh").string(),
        "--setenv=SDS_USAGE_OUTPUT=" + finalUsage,
        "--property=ExecStopPost=-/usr/bin/bash ${SDS_USAGE_SCRIPT} ${SDS_USAGE_OUTPUT}"};
    const auto memLimit = effectiveJobMemoryLimit(testCase, defaultJobMemoryLimit);
    if (memLimit > 0) {
        args.push_back("--property=MemoryMax=" + std::to_string(memLimit));
    }
    if (testCase.kind == "tests") {
        args.insert(args.end(), {
            "--property=Delegate=memory",
            "--property=DelegateSubgroup=main",
        });
    }
    if (testCase.kind == "vm") {
        // Keep VM guest memory out of swap (swapped QEMU guests freeze for 10+ s and trip in-guest
        // watchdogs) and prioritize guest vCPUs/IO above parallel compiler bursts.
        args.insert(args.end(), {
            "--property=MemorySwapMax=0",
            "--property=CPUWeight=1000",
        });
    }
    return args;
}

// Runs one job in its sandbox on the workspace's machine and reports how it went. `usage` reads what the resource
// probe of that machine last measured for the run.
RunResult executeRun(const Decision& decision, const TestCase& testCase, const Workspace& workspace,
                     const CpuSlice& slice, std::chrono::seconds runTimeLimit,
                     std::function<std::optional<RunUsage>()> usage, RetentionPolicy vmArtifactRetention,
                     std::int64_t defaultJobMemoryLimit, std::shared_ptr<std::atomic<bool>> cancelFlag,
                     std::shared_ptr<RunLiveTelemetry> live)
{
    RunResult result;
    result.runId = decision.run.id;
    const auto& host = workspace.host;
    const auto start = Clock::now();
    const auto run = runFolderOf(workspace, decision.run.id);
    const auto& job = run.path;
    const auto log = (workspace.logs() / (decision.run.id + ".log")).string();
    const auto lease = (workspace.leases() / decision.run.id).string();
    const auto finalUsage = (workspace.data() / ("final-" + decision.run.id)).string();
    const auto control = job + "/control";
    const auto appendLog = [&](const std::string& text) {
        try {
            static_cast<void>(runOn(host, {"sh", "-c", "printf '%s\\n' \"$1\" >> \"$0\"", log, text}, {}, 10));
        } catch (const std::exception&) {
        }
    };
    bool jobPrepared = false;
    bool jobCleaned = false;
    try {
        if (cancelFlag && cancelFlag->load(std::memory_order_relaxed)) {
            result.started = false;
            result.exitStatus = 143;
            result.error = "cancelled before start";
            return result;
        }
        const bool privateTmp = tmpfsScratchEstimate(testCase) <= 0;
        // Single-command setup: creates run/missing cache dirs and runs one find over /, kept-path
        // parents, and cache parents for jobRootMounts and cache binds.
        // Args: job dir, artifacts dir, tmp flag, ncache, nlist, list dirs, mkdir dirs; fails only
        // if folder creation fails.
        constexpr auto prepareRun = R"sh(
job=$0; artifacts=$1; tmp=$2; ncache=$3; nlist=$4; shift 4
while [ "$ncache" -gt 0 ]; do
    dir=$1; shift; ncache=$((ncache - 1))
    [ -d "${dir%/*}" ] || mkdir -p -- "${dir%/*}" 2>/dev/null || :
    [ -e "$dir" ] || mkdir -m 0700 -- "$dir" 2>/dev/null || :
done
refs=; i=1
while [ "$i" -le "$nlist" ]; do refs="$refs \"\${$i}\""; i=$((i + 1)); done
eval "find $refs -mindepth 1 -maxdepth 1 -printf 'ENTRY\0%y\0%p\0%l\0%U\0%m\0' 2>/dev/null &"
shift "$nlist"
if [ ! -L "$artifacts" ] && [ ! -L "$artifacts/failure-evidence" ] &&
    mkdir -p -- "$@" && [ -d "$artifacts/failure-evidence" ] && [ ! -L "$artifacts/failure-evidence" ] &&
    chmod 700 "$job/runtime" && : > "$job/control/progress/events.jsonl" &&
    { [ "$tmp" = 0 ] || chmod 1777 "$job/tmp"; }; then
    wait
    exit 0
fi
wait
exit 1
)sh";
        const auto artifacts = (workspace.data() / "artifacts").string();
        std::vector<std::string> make;
        for (const auto* folder :
             {"work", "home", "runtime", "control", "control/progress", "vm-artifacts", "failure-evidence"}) {
            make.push_back(job + "/" + folder);
        }
        make.push_back(artifacts + "/failure-evidence");
        for (const auto& app : workspace.appTargets) {
            make.push_back(job + "/app-targets/" + app);
        }
        if (privateTmp) {
            // Sticky and writable by all, as a real /tmp is: SeedDesk judges such a folder by that.
            make.push_back(job + "/tmp");
        }
        const auto rootFolders = hostRootFoldersToList();
        std::vector<std::string> toList = rootFolders;
        for (const auto& folder : workspace.sharedCacheFolders) {
            const auto parent = std::filesystem::path(folder).parent_path().string();
            if (std::find(toList.begin(), toList.end(), parent) == toList.end()) {
                toList.push_back(parent);
            }
        }
        std::vector<std::string> folders{"sh", "-c", prepareRun, job, artifacts, privateTmp ? "1" : "0",
                                         std::to_string(workspace.sharedCacheFolders.size()),
                                         std::to_string(toList.size())};
        folders.insert(folders.end(), workspace.sharedCacheFolders.begin(), workspace.sharedCacheFolders.end());
        folders.insert(folders.end(), toList.begin(), toList.end());
        folders.insert(folders.end(), make.begin(), make.end());
        const auto listed = parseRunPreparation(checkedOn(host, folders, "Could not prepare the run's folders"));
        jobPrepared = true;
        if (testCase.diagnosticInputs) {
            if (cancelFlag && cancelFlag->load(std::memory_order_relaxed)) {
                runOn(host, {"sh", "-c", "chmod -R u+rwX -- \"$0\" 2>/dev/null || :; rm -rf -- \"$0\" \"$1\" \"$2\"",
                             job, lease, finalUsage});
                jobCleaned = true;
                result.started = false;
                result.exitStatus = 143;
                result.error = "cancelled before start";
                return result;
            }
            stageDiagnosticInputs(host, job, *testCase.diagnosticInputs);
        }
        std::vector<HostRootEntry> rootListing;
        for (const auto& found : listed) {
            const auto parent = std::filesystem::path(found.entry.path).parent_path().string();
            if (std::find(rootFolders.begin(), rootFolders.end(), parent) != rootFolders.end()) {
                rootListing.push_back(found.entry);
            }
        }
        // Built for this run alone, from its own listing: never cached across runs.
        const auto jobRoot = jobRootMounts(rootListing, host.name());
        std::vector<std::string> sharedCacheBinds;
        for (const auto& folder : workspace.sharedCacheFolders) {
            const auto found = std::find_if(listed.begin(), listed.end(),
                                            [&](const ListedEntry& entry) { return entry.entry.path == folder; });
            if (found != listed.end() && sharedCacheBindable(*found, workspace.accountUid)) {
                sharedCacheBinds.insert(sharedCacheBinds.end(), {"--bind", folder, folder});
            }
        }

        const auto token = leaseToken();
        const auto payload = "{\"lease\":\"" + token + "\"}";
        const auto leaseReference = "1:0:1:" + std::to_string(4 + payload.size()) + ":" + token + ":" + sandboxLease;
        std::vector<std::string> command{
            "/bin/sh", "-c",
            "uid=$(id -u); export XDG_RUNTIME_DIR=/run/user/$uid DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/$uid/bus; "
            "log=$0; exec \"$@\" >> \"$log\" 2>&1",
            log, "python3", "-I", "-c", leaseHolder, lease, token};
        const auto memLimit = effectiveJobMemoryLimit(testCase, defaultJobMemoryLimit);
        const bool delegateMemory = (testCase.kind == "tests");
        auto unitProps = systemdRunUnitProperties(slice, decision, testCase, workspace, finalUsage, runTimeLimit,
                                                  defaultJobMemoryLimit);
        command.insert(command.end(), std::make_move_iterator(unitProps.begin()),
                       std::make_move_iterator(unitProps.end()));
        std::vector<std::string> bwrapArgs{
            // Omits --unshare-net (Cargo/VM/dep checks need internet; 6.12+ kernels scope abstract
            // sockets via jobAbstractSocketScope, see GATE_RUNNER_SERVERS.md)
            // and --unshare-cgroup (inside one, /sys/fs/cgroup root is /../../.., which SeedDesk
            // refuses, and sockets still expose real cgroup).
            "--unshare-user", "--unshare-ipc", "--unshare-pid", "--unshare-uts",
            "--die-with-parent", "--new-session", "--clearenv"};
        bwrapArgs.insert(bwrapArgs.end(), jobRoot.begin(), jobRoot.end());
        bwrapArgs.insert(bwrapArgs.end(), {
            "--dev", "/dev", "--tmpfs", "/dev/shm"});
        if (testCase.kind == "vm") {
            // Share the overlay placement directory across concurrent VM sandboxes on this machine so
            // overlay_placement.py sees live reservations and enforces its RAM ceiling accurately.
            bwrapArgs.insert(bwrapArgs.end(), {"--bind", workspace.vmOverlays, "/dev/shm/seeddesk-vm-overlays"});
        }
        for (const auto& device : jobSandboxDevices()) {
            bwrapArgs.insert(bwrapArgs.end(), {"--dev-bind-try", device, device});
        }
        bwrapArgs.insert(bwrapArgs.end(), {
            "--setenv", "SEEDDESK_JOB_SANDBOX_DEVICES", jobSandboxDevicesText(),
            "--proc", "/proc", "--tmpfs", "/run",
            // /etc/resolv.conf names the resolver's stub file here.
            "--ro-bind-try", "/run/systemd/resolve", "/run/systemd/resolve",
            "--bind", job + "/work", sandboxWork, "--bind", job + "/home", sandboxHome,
            "--bind", job + "/runtime", sandboxRuntime, "--bind", control, sandboxControl,
            "--setenv", "PATH", "/usr/local/bin:/usr/bin:/bin",
            "--setenv", "HOME", sandboxHome, "--setenv", "TMPDIR", "/tmp",
            "--setenv", "XDG_RUNTIME_DIR", sandboxRuntime, "--setenv", "CARGO_HOME", sandboxCargoHome,
            "--setenv", "LANG", "C.UTF-8", "--setenv", "LC_ALL", "C.UTF-8", "--setenv", "TZ", "UTC",
            "--setenv", "PYTHONUNBUFFERED", "1",
            "--setenv", "SDSCHEDULER_WORK_DIR", sandboxWork,
            "--setenv", "SEEDDESK_JOB_ID", testCase.id,
            "--setenv", "SEEDDESK_JOB_OUTPUT_DIRECTORY", sandboxWork,
            "--setenv", "SEEDDESK_JOB_SCRATCH_DIRECTORY", "/tmp",
            "--setenv", "SEEDDESK_GATE_PROGRESS_DIRECTORY", sandboxProgress
        });
        // Mount /tmp and /var/tmp BEFORE componentStore and certificate mounts so a component store
        // or CA certificate located under /tmp is never hidden by the sandbox's /tmp mount.
        if (!privateTmp) {
            // Each is a mount of its own with the limit, so a job's scratch in either counts against the size.
            for (const auto* directory : {"/tmp", "/var/tmp"}) {
                bwrapArgs.insert(bwrapArgs.end(), {"--perms", "1777", "--size", std::to_string(tmpfsScratchSize(testCase)),
                                                   "--tmpfs", directory});
            }
        } else {
            bwrapArgs.insert(bwrapArgs.end(), {"--bind", job + "/tmp", "/tmp", "--bind", job + "/tmp", "/var/tmp"});
        }
        if (testCase.diagnosticInputs) {
            bwrapArgs.insert(bwrapArgs.end(), {
                "--ro-bind", job + "/diagnostic-inputs", std::string(diagnosticInputsSandboxPath),
                "--bind", job + "/diagnostic-scratch", std::string(diagnosticScratchSandboxPath),
                "--setenv", std::string(diagnosticInputsEnvName), std::string(diagnosticInputsSandboxPath),
                "--setenv", std::string(diagnosticScratchEnvName), std::string(diagnosticScratchSandboxPath),
            });
        }
        if (shouldExposeComponentStore(testCase, decision) && !workspace.componentStore.empty()) {
            // Only clean, non-ad-hoc build jobs receive SEEDDESK_COMPONENT_STORE so tests/checks/dirty/ad-hoc runs
            // can never plant forged or dirty outputs into the shared store.
            bwrapArgs.insert(bwrapArgs.end(), {"--bind", workspace.componentStore, workspace.componentStore,
                                               "--setenv", "SEEDDESK_COMPONENT_STORE", workspace.componentStore});
        } else if (shouldExposeComponentStoreReadOnly(testCase, decision) && !workspace.componentStore.empty()) {
            bwrapArgs.insert(bwrapArgs.end(), {"--ro-bind", workspace.componentStore, workspace.componentStore,
                                               "--setenv", "SEEDDESK_COMPONENT_STORE_READ_ONLY",
                                               workspace.componentStore});
        }
        if (host.isLocal()) {
            const auto certArgs = buildCertificateBwrapArgs(currentCertificateEnv());
            bwrapArgs.insert(bwrapArgs.end(), certArgs.begin(), certArgs.end());
        }
        if (!decision.onlyTests.empty()) {
            bwrapArgs.insert(bwrapArgs.end(), {"--setenv", "SEEDDESK_TEST_JOB_ONLY", joinLines(decision.onlyTests)});
        }
        if (!decision.focusTests.empty()) {
            bwrapArgs.insert(bwrapArgs.end(), {"--setenv", "SEEDDESK_TEST_JOB_FOCUS", joinLines(decision.focusTests)});
        }
        if (decision.contentionSeed) {
            bwrapArgs.insert(bwrapArgs.end(),
                             {"--setenv", "SEEDDESK_LOCK_CONTENTION_SEED", std::to_string(*decision.contentionSeed)});
        }
        std::string capabilityReportKeyHex;
        if (!testCase.adHoc && !testCase.capabilityContextJson.empty()) {
            capabilityReportKeyHex = randomHexBytes(32);
            bwrapArgs.insert(bwrapArgs.end(), {
                "--setenv", "SEEDDESK_TEST_CAPABILITY_CONTEXT", testCase.capabilityContextJson,
                "--setenv", "SEEDDESK_CAPABILITY_REPORT_KEY", capabilityReportKeyHex
            });
        }
        if (!testCase.adHoc && !testCase.hostCondition.empty()) {
            bwrapArgs.insert(bwrapArgs.end(), {
                "--setenv", "SEEDDESK_TEST_JOB_HOST_CONDITION", testCase.hostCondition
            });
        }
        if (!testCase.adHoc && !decision.dirtyRun && !testCase.jobKeyHex.empty()) {
            // The job's own key and environment, as SDScheduler keyed it: a job reads them rather than key itself.
            bwrapArgs.insert(bwrapArgs.end(), {
                "--setenv", "SEEDDESK_JOB_KEY", testCase.jobKeyHex,
                "--setenv", "SEEDDESK_JOB_ENVIRONMENT", testCase.environmentDocJson
            });
        }
        for (const auto& [envKey, envVal] : decision.extraEnv) {
            if (validExtraEnvName(envKey) && envVal.find('\0') == std::string::npos) {
                bwrapArgs.insert(bwrapArgs.end(), {"--setenv", envKey, envVal});
            }
        }
        if (decision.acceptKnownAdvisories && host.isLocal() && !testCase.adHoc) {
            // Only this PC builds what a person's launch installs; a gate runner server never sees it.
            bwrapArgs.insert(bwrapArgs.end(), {"--setenv", std::string(acceptKnownAdvisoriesEnv), "1"});
        }
        if (decision.acceptUnreadableAudits && host.isLocal() && !testCase.adHoc) {
            bwrapArgs.insert(bwrapArgs.end(), {"--setenv", std::string(acceptUnreadableAuditsEnv), "1"});
        }
        if (!workspace.rustupHome.empty()) {
            bwrapArgs.insert(bwrapArgs.end(), {"--ro-bind-try", workspace.rustupHome, workspace.rustupHome,
                                               "--setenv", "RUSTUP_HOME", workspace.rustupHome,
                                               "--setenv", "RUSTUP_AUTO_INSTALL", "0"});
        }
        bwrapArgs.insert(bwrapArgs.end(), sharedCacheBinds.begin(), sharedCacheBinds.end());
        if (!workspace.crateStandingTable.empty()) {
            bwrapArgs.insert(bwrapArgs.end(),
                             {"--ro-bind-try", workspace.crateStandingTable, workspace.crateStandingTable});
        }
        bwrapArgs.insert(bwrapArgs.end(), workspace.sourceMounts.begin(), workspace.sourceMounts.end());
        // After the snapshot's own bind at the checkout, which `sourceMounts` holds.
        const auto checkoutMounts = checkoutBinds(workspace, run);
        bwrapArgs.insert(bwrapArgs.end(), checkoutMounts.begin(), checkoutMounts.end());
        bwrapArgs.insert(bwrapArgs.end(), {
            "--ro-bind", lease, sandboxLease,
            "--setenv", "SEEDDESK_TEST_WORKER_LEASE", leaseReference,
            "--setenv", "SEEDDESK_TEST_WORKER_CPUS", slice.workerCpus()
        });
        const auto chdirPath = testCase.subdir.empty() ? sandboxCheckout : (sandboxCheckout + "/" + testCase.subdir);
        // Escape every '$' as '$$' in arguments passed to systemd-run ExecStart so systemd never expands
        // host environment variables or corrupts shell syntax (${VAR}, $PWD, $$) before bwrap runs.
        const auto pushExecArg = [&](std::string_view arg) {
            command.push_back(escapeSystemdExecArg(arg));
        };
        command.push_back("--");
        // First in the unit: systemd starts it outside any profile SDScheduler has, and the socket scope sets
        // no_new_privs, which can keep a later exec from entering one.
        for (const auto& arg : userNamespacePrefix()) {
            pushExecArg(arg);
        }
        for (std::string_view arg : {"/usr/bin/python3", "-I", "-c", jobAbstractSocketScope}) {
            pushExecArg(arg);
        }
        const std::string diagManifestSha =
            testCase.diagnosticInputs ? testCase.diagnosticInputs->manifestSha256 : std::string{};
        if (delegateMemory) {
            for (std::string_view arg : {"/bin/sh", "-c", delegatedCgroupWrapper, "sds-cgroup-prep",
                                         chdirPath.c_str(), jobCommandScript, testCase.command.c_str(),
                                         sandboxControl.c_str(), diagManifestSha.c_str()}) {
                pushExecArg(arg);
            }
            for (const auto& arg : bwrapArgs) {
                pushExecArg(arg);
            }
        } else {
            pushExecArg("/usr/bin/bwrap");
            for (const auto& arg : bwrapArgs) {
                pushExecArg(arg);
            }
            for (std::string_view arg : {"--chdir", chdirPath.c_str(), "--", "/usr/bin/bash", "-c", jobCommandScript,
                                         "sds-job", testCase.command.c_str(), sandboxControl.c_str(),
                                         diagManifestSha.c_str()}) {
                pushExecArg(arg);
            }
        }

        if (cancelFlag && cancelFlag->load(std::memory_order_relaxed)) {
            runOn(host, {"sh", "-c", "chmod -R u+rwX -- \"$0\" 2>/dev/null || :; rm -rf -- \"$0\" \"$1\" \"$2\"",
                         job, lease, finalUsage});
            jobCleaned = true;
            result.started = false;
            result.exitStatus = 143;
            result.error = "cancelled before start";
            return result;
        }
        result.history.timestamp_ms = std::chrono::duration_cast<std::chrono::milliseconds>(
            std::chrono::system_clock::now().time_since_epoch()).count();
        RunSampler sampler(host, job, std::move(usage), log, live);
        const auto runStart = Clock::now();
        const auto ran = runOn(host, command);
        const auto runEnd = Clock::now();
        sampler.stop();
        result.exitStatus = ran.status;
        result.seconds = std::chrono::duration<double>(runEnd - runStart).count();

        const auto report =
            runOn(host, {"sh", "-c", std::string(runFinalReportScript), control, finalUsage, job});
        if (!host.isLocal() && (ran.status == 255 || report.status == 255) &&
            (report.status == 255 || report.text.find("exit-status ") == std::string::npos)) {
            // SSH itself failed: the run may still be going on there, or the machine is gone. Its unit is stopped if
            // it can still be reached, and the run counts as not having run.
            runOn(host, host.userSystemd({"systemctl", "--user", "stop", decision.run.systemdName}));
            result.lost = true;
            result.error = "the connection to " + host.name() + " broke during the run";
            return result;
        }
        const auto parsedReport = parseFinalUsageReport(report.text);
        result.started = parsedReport.started;
        result.io = parsedReport.io;
        const auto& finalCpuUsec = parsedReport.cpuUsec;
        const auto& finalRamPeak = parsedReport.ramPeak;
        const auto& finalDisk = parsedReport.disk;
        const auto& commandStatus = parsedReport.commandStatus;
        if (!host.isLocal() && ran.status == 255 && commandStatus) {
            // SSH ended without the run's status, but the job finished and wrote its own: that is the run's.
            result.exitStatus = *commandStatus;
        }
        if (parsedReport.oomCeilingReached()) {
            const auto ceilingBytes = parsedReport.memoryMax.value_or(memLimit);
            result.exitStatus = result.exitStatus != 0 ? result.exitStatus : 1;
            std::vector<std::string> killedProcesses;
            std::string activeStep;
            try {
                const auto durSecs = std::max<std::int64_t>(1, static_cast<std::int64_t>(std::ceil(result.seconds)));
                const auto oomInfo = runOn(
                    host,
                    {"sh", "-c", std::string(oomContextScript), control, log, std::to_string(durSecs)},
                    {}, 10);
                if (oomInfo.status == 0) {
                    constexpr std::string_view kMarker = "__SDS_OOM_KERNEL_BEGIN__\n";
                    constexpr std::string_view eMarker = "\n__SDS_OOM_EVENTS_BEGIN__\n";
                    constexpr std::string_view lMarker = "\n__SDS_OOM_LOG_BEGIN__\n";
                    const std::string_view body(oomInfo.text);
                    const auto kPos = body.find(kMarker);
                    const auto ePos = kPos == std::string_view::npos
                        ? std::string_view::npos
                        : body.find(eMarker, kPos + kMarker.size());
                    const auto lPos = ePos == std::string_view::npos
                        ? std::string_view::npos
                        : body.find(lMarker, ePos + eMarker.size());
                    std::string_view kernelPart;
                    std::string_view eventsPart;
                    std::string_view logPart;
                    if (kPos != std::string_view::npos && ePos != std::string_view::npos && ePos >= kPos + kMarker.size()) {
                        kernelPart = body.substr(kPos + kMarker.size(), ePos - (kPos + kMarker.size()));
                    }
                    if (ePos != std::string_view::npos && lPos != std::string_view::npos && lPos >= ePos + eMarker.size()) {
                        eventsPart = body.substr(ePos + eMarker.size(), lPos - (ePos + eMarker.size()));
                    }
                    if (lPos != std::string_view::npos) {
                        logPart = body.substr(lPos + lMarker.size());
                    }
                    killedProcesses = parseOomKilledProcesses(kernelPart, decision.run.systemdName);
                    activeStep = inferActiveBuildStep(eventsPart, logPart);
                }
            } catch (const std::exception&) {
            }
            result.error = formatMemoryCeilingError(testCase.id, ceilingBytes, killedProcesses, activeStep);
            appendLog("\nSDScheduler: " + result.error);
        } else if (result.exitStatus != 0 && runEnd - runStart >= runTimeLimit) {
            // Only the time limit ends a unit this late: systemd stopped it.
            result.error = timeLimitReason(decision.run, runTimeLimit);
            appendLog("\nSDScheduler: " + result.error);
        }
        if (result.started && result.exitStatus == 0 && commandStatus.value_or(-1) != 0) {
            result.exitStatus = 1;
            const bool cancelled = cancelFlag && cancelFlag->load(std::memory_order_relaxed);
            result.error = cancelled ? "Unit stopped on cancellation" : "Unit ended without a successful command exit";
            appendLog("\nSDScheduler: " + result.error);
        }
        if (result.started && !testCase.adHoc) {
            // Read progress/events.jsonl, optional VM drive-write records (`vm-runs.jsonl`), and any HMAC
            // capability receipt lines in one command for Zero-Test Guard, check-history telemetry, and
            // verified capability skip receipts.
            const bool executing = isExecutingKind(testCase.kind);
            const bool isVm = (testCase.kind == "vm");
            const auto events = runOn(
                host,
                {"sh", "-c",
                 "if [ -s \"$0/progress/events.jsonl\" ]; then head -c 33554432 \"$0/progress/events.jsonl\" 2>/dev/null; fi; "
                 "if [ -n \"$3\" ] && [ -f \"$3/vm-runs.jsonl\" ] && [ ! -L \"$3/vm-runs.jsonl\" ]; then "
                 "printf '\\n__SDS_VM_RUNS_BEGIN__\\n'; head -c 262145 \"$3/vm-runs.jsonl\" 2>/dev/null || true; fi; "
                 "if [ -n \"$2\" ]; then printf '\\n__SDS_CAP_RECEIPTS_BEGIN__\\n'; "
                 "grep -a '^Capability receipt: ' -- \"$1\" 2>/dev/null || true; fi; true",
                 control, log, (executing && !capabilityReportKeyHex.empty()) ? "1" : "",
                 isVm ? (job + "/work") : std::string{}},
                {}, 15);
            const bool cleanExit = (result.exitStatus == 0 && result.error.empty());
            if (!host.isLocal() && events.status == 255) {
                if (executing && cleanExit) {
                    result.lost = true;
                    result.error = "the connection to " + host.name() + " broke while reading test progress";
                    return result;
                }
            } else if (events.status == 0) {
                constexpr std::string_view capMarker = "\n__SDS_CAP_RECEIPTS_BEGIN__\n";
                constexpr std::string_view vmMarker = "\n__SDS_VM_RUNS_BEGIN__\n";
                std::string_view eventsPart = events.text;
                std::string_view receiptsPart;
                std::string_view vmRunsPart;
                if (const auto capPos = eventsPart.find(capMarker); capPos != std::string_view::npos) {
                    receiptsPart = eventsPart.substr(capPos + capMarker.size());
                    eventsPart = eventsPart.substr(0, capPos);
                }
                if (const auto vmPos = eventsPart.find(vmMarker); vmPos != std::string_view::npos) {
                    vmRunsPart = eventsPart.substr(vmPos + vmMarker.size());
                    eventsPart = eventsPart.substr(0, vmPos);
                }
                if (!vmRunsPart.empty()) {
                    constexpr std::size_t maxVmRunsBytes = 256 * 1024;
                    auto vmSummary = parseVmRunsJsonl(vmRunsPart, vmRunsPart.size() > maxVmRunsBytes);
                    result.vmRunsJson = std::move(vmSummary.runsJson);
                    result.vmRunsDropped = vmSummary.dropped;
                }
                if (executing || !eventsPart.empty()) {
                    auto summary = countExecutedChecks(eventsPart);
                    if (executing) {
                        result.executedChecks = summary.executedChecks;
                    }
                    result.failedChecks = summary.failedChecks;
                    result.checkTelemetry = std::move(summary.telemetry);
                    if (executing && cleanExit && summary.executedChecks == 0) {
                        result.exitStatus = 1;
                        const char* noun = testCase.kind == "vm" ? "case" : "test";
                        result.error = testCase.id + " exited successfully but executed no " + noun + "; a " +
                            testCase.kind +
                            " job that runs nothing proves nothing, so check its command's selection";
                        appendLog("\nSDScheduler: " + result.error);
                    } else if (executing && cleanExit && !capabilityReportKeyHex.empty()) {
                        auto verified = verifyCapabilityReceipts(receiptsPart, capabilityReportKeyHex,
                                                                 testCase.capabilityContextJson);
                        if (!verified.inconsistentError.empty()) {
                            result.exitStatus = 1;
                            result.error = std::move(verified.inconsistentError);
                            appendLog("\nSDScheduler: " + result.error);
                        }
                    }
                }
            }
        }
        result.history.exit_status = result.exitStatus;
        if (result.started) {
            result.history.duration_seconds = result.seconds;
            if (finalCpuUsec && result.seconds > 0) {
                result.history.cpu_avg = static_cast<double>(*finalCpuUsec) / (1'000'000.0 * result.seconds);
            }
            result.history.ram_peak = std::max(sampler.ramPeak, finalRamPeak);
            // Only record sampled in-flight RAM average; never fall back to post-exit bash RSS (finalRam) so
            // fast runs fall back to ram_peak in estimateDemand rather than under-estimating memory by 100x.
            result.history.ram_avg = sampler.ramAverage;
            result.history.disk_peak = std::max(sampler.diskPeak, finalDisk);
        }
        const bool passed = result.started && result.exitStatus == 0 && result.error.empty();
        if (!passed && !workspace.failedVmArtifacts.empty()) {
            // Keeps what a failed VM job left in tests/vm/artifacts (screenshots, guest journals, traces),
            // or what a failed sealed Rust/native test left in $SEEDDESK_TEST_FAILURE_EVIDENCE
            // (/mnt/sds/worktree/.artifacts/failure-evidence, bound from <job>/failure-evidence).
            const bool isVmJob = (testCase.kind == "vm");
            const std::string srcDir = isVmJob ? (job + "/vm-artifacts") : (job + "/failure-evidence");
            const auto now = std::time(nullptr);
            std::tm localTime{};
            localtime_r(&now, &localTime);
            char stamp[32];
            std::strftime(stamp, sizeof stamp, "%Y%m%d-%H%M%S", &localTime);
            auto kept = keepFailedRunArtifacts(host, srcDir, workspace.failedVmArtifacts, stamp, decision.run.id,
                                               log, isVmJob);
            result.keptVmArtifacts = std::move(kept.path);
            result.keptVmArtifactFiles = std::move(kept.files);
            if (isVmJob || !result.keptVmArtifacts.empty()) {
                pruneHostArtifacts(host, workspace.failedVmArtifacts.string(), vmArtifactRetention);
            }
        }
        const auto cleanup = runOn(host, {"sh", "-c",
                                          "chmod -R u+rwX -- \"$0\" 2>/dev/null || :; rm -rf -- \"$0\" \"$1\" \"$2\"",
                                          job, lease, finalUsage});
        jobCleaned = true;
        if (cleanup.status != 0) {
            appendLog("Could not remove temporary run data: " + cleanup.said());
        }
        if (!result.started && result.error.empty()) {
            result.error = ran.said();
        }
        if (!passed && !result.lost && !decision.extra) {
            constexpr std::size_t maxRemoteLogFetchBytes = 16 * 1024 * 1024;
            constexpr std::size_t maxFailureTailBytes = 128 * 1024;
            try {
                if (!host.isLocal()) {
                    const auto fetched = runOn(
                        host,
                        {"sh", "-c", "[ -r \"$0\" ] && tail -c \"$1\" -- \"$0\" 2>/dev/null",
                         log, std::to_string(maxRemoteLogFetchBytes + 1)},
                        {}, 30);
                    if (fetched.status == 0 && !fetched.text.empty()) {
                        std::string text = fetched.text;
                        if (text.size() > maxRemoteLogFetchBytes) {
                            result.localLogTruncated = true;
                            text.erase(0, text.size() - maxRemoteLogFetchBytes);
                        }
                        result.failureLogTail = tailTextFromString(text, maxFailureTailBytes);
                        result.failedRemoteLog = std::move(text);
                    }
                } else {
                    result.failureLogTail = readLogTailText(log, maxFailureTailBytes).first;
                }
            } catch (const std::exception&) {
            }
        }
    } catch (const ConnectionLost& error) {
        result.lost = true;
        result.error = error.what();
        result.failureKind = error.failureKind;
        result.loginUrl = error.loginUrl;
    } catch (const std::exception& error) {
        if (jobPrepared && !jobCleaned) {
            try {
                runOn(host, {"sh", "-c", "chmod -R u+rwX -- \"$0\" 2>/dev/null || :; rm -rf -- \"$0\" \"$1\" \"$2\"",
                             job, lease, finalUsage}, {}, 30);
            } catch (const std::exception&) {
            }
        }
        result.error = error.what();
    }
    if (result.seconds <= 0) {
        result.seconds = std::chrono::duration<double>(Clock::now() - start).count();
    }
    return result;
}

CapabilityReceiptResult verifyCapabilityReceipts(std::string_view receiptLines, std::string_view reportKeyHex,
                                                 std::string_view capabilityContextJson)
{
    CapabilityReceiptResult out;
    if (reportKeyHex.size() != 64 || receiptLines.empty()) {
        return out;
    }
    std::string keyBytes;
    keyBytes.reserve(32);
    const auto hexVal = [](char ch) -> int {
        if (ch >= '0' && ch <= '9') return ch - '0';
        if (ch >= 'a' && ch <= 'f') return 10 + (ch - 'a');
        return -1;
    };
    for (std::size_t i = 0; i < 64; i += 2) {
        const int hi = hexVal(reportKeyHex[i]);
        const int lo = hexVal(reportKeyHex[i + 1]);
        if (hi < 0 || lo < 0) {
            return out;
        }
        keyBytes.push_back(static_cast<char>((hi << 4) | lo));
    }

    std::set<std::string> hostAbsent;
    std::set<std::string> guestAbsent;
    if (!capabilityContextJson.empty()) {
        try {
            const auto ctx = nlohmann::json::parse(capabilityContextJson);
            if (ctx.is_object()) {
                if (ctx.contains("host_absent") && ctx["host_absent"].is_object()) {
                    for (const auto& [name, _] : ctx["host_absent"].items()) {
                        hostAbsent.insert(name);
                    }
                }
                if (ctx.contains("guest_absent") && ctx["guest_absent"].is_object()) {
                    for (const auto& [name, _] : ctx["guest_absent"].items()) {
                        guestAbsent.insert(name);
                    }
                }
            }
        } catch (const nlohmann::json::exception&) {
        }
    }

    constexpr std::string_view authPrefix = "Capability receipt: ";
    std::set<std::string> seenPayloads;
    for (const auto line : splitLinesStripCr(receiptLines)) {
        if (line.size() <= authPrefix.size() || !startsWith(line, authPrefix)) {
            continue;
        }
        const auto rest = line.substr(authPrefix.size());
        const auto space = rest.find(' ');
        if (space == std::string_view::npos) {
            continue;
        }
        const auto signature = rest.substr(0, space);
        const auto payload = rest.substr(space + 1);
        const auto expected = hmacSha256Hex(keyBytes, payload);
        if (!constantTimeEqual(signature, expected)) {
            continue;
        }
        const std::string payloadStr(payload);
        if (!seenPayloads.insert(payloadStr).second) {
            continue;
        }
        try {
            const auto doc = nlohmann::json::parse(payloadStr);
            if (!doc.is_object() || doc.size() != 4) {
                continue;
            }
            const auto validText = [&](const char* field) -> std::optional<std::string> {
                if (!doc.contains(field) || !doc[field].is_string()) {
                    return std::nullopt;
                }
                const auto& s = doc[field].get_ref<const std::string&>();
                if (s.find('\n') != std::string::npos || s.find_first_not_of(" \t\r\n") == std::string::npos) {
                    return std::nullopt;
                }
                return s;
            };
            const auto test = validText("test");
            const auto cap = validText("capability");
            const auto reason = validText("reason");
            const auto reqField = validText("requires");
            if (!test || !cap || !reason || !reqField) {
                continue;
            }
            const bool isVm = test->rfind("vm:", 0) == 0;
            const auto& absentSet = isVm ? guestAbsent : hostAbsent;
            if (absentSet.count(*cap) == 0) {
                out.inconsistentError = "recorded skip of " + *test + " names capability " + *cap +
                    ", but this job's key does not list it as absent; no pass or proof is recorded";
                return out;
            }
            out.skips.push_back({*test, *cap, *reason, *reqField});
        } catch (const nlohmann::json::exception&) {
        }
    }
    return out;
}

LiveEventsSnapshot updateLiveEventsTelemetry(RunLiveTelemetry& live, const std::filesystem::path& eventsPath)
{
    LiveEventsSnapshot snapshot;
    const std::lock_guard lock(live.eventsMutex);
    if (!eventsPath.empty()) {
        const FileDescriptor fd(::open(eventsPath.c_str(), O_RDONLY | O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC));
        struct stat st{};
        if (fd.get() >= 0 && ::fstat(fd.get(), &st) == 0 && S_ISREG(st.st_mode)) {
            const auto fileSize = static_cast<std::uint64_t>(std::max<off_t>(0, st.st_size));
            if (fileSize < live.eventsOffset) {
                live.eventsOffset = 0;
                live.eventsPartialLine.clear();
                live.unfinishedEvents.clear();
                live.unfinishedOrder.clear();
                live.failedEventKeys.clear();
            }
            if (fileSize > live.eventsOffset) {
                std::array<char, 65536> buf{};
                while (true) {
                    const ssize_t gotRaw = ::pread(fd.get(), buf.data(), buf.size(),
                                                   static_cast<off_t>(live.eventsOffset));
                    if (gotRaw < 0) {
                        if (errno == EINTR) {
                            continue;
                        }
                        break;
                    }
                    if (gotRaw == 0) {
                        break;
                    }
                    const auto got = static_cast<std::size_t>(gotRaw);
                    live.eventsOffset += got;
                    live.eventsPartialLine.append(buf.data(), got);
                    std::size_t startPos = 0;
                    while (true) {
                        const auto nl = live.eventsPartialLine.find('\n', startPos);
                        if (nl == std::string::npos) {
                            break;
                        }
                        const std::string_view line(live.eventsPartialLine.data() + startPos, nl - startPos);
                        startPos = nl + 1;
                        if (line.empty()) {
                            continue;
                        }
                        try {
                            const auto ev = nlohmann::json::parse(line);
                            if (!ev.is_object()) {
                                continue;
                            }
                            const auto evType = ev.value("event", std::string{});
                            const auto evKey = ev.contains("key") && ev["key"].is_string()
                                ? ev["key"].get<std::string>()
                                : (ev.contains("key") ? ev["key"].dump() : std::string{});
                            if (evType == "start") {
                                const auto kind = ev.value("kind", std::string{});
                                std::string name = ev.value("name", std::string{});
                                if (name.empty()) {
                                    name = ev.value("check", std::string{});
                                }
                                if (live.unfinishedEvents.find(evKey) == live.unfinishedEvents.end()) {
                                    live.unfinishedOrder.push_back(evKey);
                                }
                                live.unfinishedEvents[evKey] = {kind, name};
                            } else if (evType == "finish") {
                                live.unfinishedEvents.erase(evKey);
                                if (ev.value("outcome", std::string{}) == "failed" && !evKey.empty()) {
                                    live.failedEventKeys.insert(evKey);
                                }
                            }
                        } catch (const std::exception&) {
                        }
                    }
                    if (startPos > 0) {
                        live.eventsPartialLine.erase(0, startPos);
                    }
                }
            }
        }
    }
    std::set<std::string> kinds;
    std::vector<std::string> names;
    for (const auto& key : live.unfinishedOrder) {
        const auto it = live.unfinishedEvents.find(key);
        if (it == live.unfinishedEvents.end()) {
            continue;
        }
        if (!it->second.first.empty()) {
            kinds.insert(it->second.first);
        }
        if (!it->second.second.empty()) {
            names.push_back(it->second.second);
        }
    }
    if (live.unfinishedOrder.size() > live.unfinishedEvents.size() * 4 + 256) {
        std::vector<std::string> compacted;
        compacted.reserve(live.unfinishedEvents.size());
        for (const auto& key : live.unfinishedOrder) {
            if (live.unfinishedEvents.count(key) != 0) {
                compacted.push_back(key);
            }
        }
        live.unfinishedOrder.swap(compacted);
    }
    snapshot.kinds.assign(kinds.begin(), kinds.end());
    if (names.size() > 2) {
        names.erase(names.begin(), names.end() - 2);
    }
    snapshot.unfinished = std::move(names);
    snapshot.failedChecks = live.failedEventKeys.size();
    live.failedChecksCount.store(snapshot.failedChecks, std::memory_order_relaxed);
    return snapshot;
}

bool ensureVerifiedWorkspacesDir(const VerifiedStorageBase& base)
{
    const int root = open(base.storageDir.c_str(), O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC);
    if (root < 0) {
        return false;
    }
    int current = root;
    const auto closeFd = [](int& fd) {
        if (fd >= 0) {
            close(fd);
            fd = -1;
        }
    };
    struct stat info{};
    if (fstat(current, &info) != 0 || info.st_uid != geteuid()) {
        closeFd(current);
        return false;
    }
    for (const char* part : {".seeddesk-private", "sdscheduler", "workspaces"}) {
        if (mkdirat(current, part, 0700) != 0 && errno != EEXIST) {
            closeFd(current);
            return false;
        }
        const int next = openat(current, part, O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC);
        closeFd(current);
        if (next < 0) {
            return false;
        }
        if (fstat(next, &info) != 0 || info.st_uid != geteuid()) {
            close(next);
            return false;
        }
        current = next;
    }
    closeFd(current);
    return true;
}

namespace {

constexpr auto remoteWorkspaceSweepScript = R"sh(
set -u
max_entries=$1
max_age=$2
max_bytes=$3
sweep_data=$4
owner_tag=$5
foreign_min_age=$6
shift 6
now=$(date +%s)
orphans=0
pruned=0
for disk do
    [ -d "$disk" ] || continue
    if [ "$sweep_data" = 1 ]; then
        for d in "$disk"/sds-execution-*; do
            [ -d "$d" ] && [ ! -L "$d" ] || continue
            [ -e "$d/data" ] || continue
            can_sweep=1
            if [ -n "$owner_tag" ]; then
                dir_owner=$(cat -- "$d/data/.sds-owner" 2>/dev/null || :)
                if [ "$dir_owner" != "$owner_tag" ]; then
                    data_mtime=$(stat -c '%Y' -- "$d/data" 2>/dev/null || echo "$now")
                    log_mtime=$(stat -c '%Y' -- "$d/logs" 2>/dev/null || echo 0)
                    newest=$data_mtime
                    if [ "$log_mtime" -gt "$newest" ]; then
                        newest=$log_mtime
                    fi
                    if [ "$now" -le "$newest" ] || [ $((now - newest)) -lt "$foreign_min_age" ]; then
                        can_sweep=0
                    fi
                fi
            fi
            if [ "$can_sweep" = 1 ]; then
                chmod -R u+rwX -- "$d/data" 2>/dev/null || :
                rm -rf -- "$d/data" && orphans=$((orphans + 1))
            fi
        done
    fi
    list=$(
        for d in "$disk"/sds-execution-*; do
            [ -d "$d" ] && [ ! -L "$d" ] || continue
            [ ! -e "$d/data" ] || continue
            mtime=$(stat -c '%Y' -- "$d" 2>/dev/null) || continue
            bytes=0
            if [ "$max_bytes" -gt 0 ]; then
                bytes=$(du -sb -- "$d" 2>/dev/null | awk '{print $1}') || bytes=0
            fi
            printf '%s\t%s\t%s\n' "$mtime" "$bytes" "$d"
        done | sort -t '	' -k1,1nr -k3,3r
    )
    kept=0
    kept_bytes=0
    while IFS='	' read -r mtime bytes dir; do
        [ -n "$dir" ] || continue
        drop=0
        if [ "$max_age" -gt 0 ] && [ "$now" -gt "$mtime" ] && [ $((now - mtime)) -gt "$max_age" ]; then
            drop=1
        fi
        if [ "$max_entries" -gt 0 ] && [ "$kept" -ge "$max_entries" ]; then
            drop=1
        fi
        if [ "$max_bytes" -gt 0 ] && [ "$kept" -gt 0 ] && [ $((kept_bytes + bytes)) -gt "$max_bytes" ]; then
            drop=1
        fi
        if [ "$drop" = 1 ]; then
            chmod -R u+rwX -- "$dir" 2>/dev/null || :
            rm -rf -- "$dir" && pruned=$((pruned + 1))
        else
            kept=$((kept + 1))
            kept_bytes=$((kept_bytes + bytes))
        fi
    done <<EOF
$list
EOF
done
printf '%s %s\n' "$orphans" "$pruned"
)sh";

constexpr auto remoteArtifactPruneScript = R"sh(
set -u
dir=$1
max_entries=$2
max_age=$3
[ -d "$dir" ] || exit 0
now=$(date +%s)
list=$(
    for d in "$dir"/*; do
        [ -d "$d" ] && [ ! -L "$d" ] || continue
        mtime=$(stat -c '%Y' -- "$d" 2>/dev/null) || continue
        printf '%s\t%s\n' "$mtime" "$d"
    done | sort -t '	' -k1,1nr -k2,2r
)
kept=0
printf '%s\n' "$list" | while IFS='	' read -r mtime entry; do
    [ -n "$entry" ] || continue
    drop=0
    if [ "$max_age" -gt 0 ] && [ "$now" -gt "$mtime" ] && [ $((now - mtime)) -gt "$max_age" ]; then
        drop=1
    fi
    if [ "$max_entries" -gt 0 ] && [ "$kept" -ge "$max_entries" ]; then
        drop=1
    fi
    if [ "$drop" = 1 ]; then
        rm -rf -- "$entry"
    else
        kept=$((kept + 1))
    fi
done
)sh";

}

SweepSummary sweepHostWorkspaces(const Host& host, const std::vector<std::string>& disks,
                                 const std::set<std::string>& activeRoots, const RetentionPolicy& logPolicy,
                                 bool sweepOrphanedData, const std::string& ownerTag) noexcept
{
    SweepSummary total;
    try {
        if (host.isLocal()) {
            std::set<std::filesystem::path> activePaths;
            for (const auto& root : activeRoots) {
                activePaths.insert(std::filesystem::path(root));
            }
            for (const auto& disk : disks) {
                const auto part = sweepLocalWorkspaces(disk, activePaths, logPolicy, sweepOrphanedData,
                                                       std::nullopt, ownerTag);
                total.orphanedDataRemoved += part.orphanedDataRemoved;
                total.dirsPruned += part.dirsPruned;
                total.bytesReclaimed += part.bytesReclaimed;
            }
            return total;
        }
        // Only sweep remote workspaces when activeRoots is empty or by skipping active ones via path match;
        // when activeRoots is non-empty, only prune ended dirs (which lack `data/`), so active workspaces are untouched.
        // When `ownerTag` is set, orphaned `data/` dirs owned by another instance are left untouched for 24 h.
        std::vector<std::string> args{
            "sh", "-c", remoteWorkspaceSweepScript, "sds-sweep",
            std::to_string(logPolicy.maxEntries),
            std::to_string(logPolicy.maxAge.count()),
            std::to_string(logPolicy.maxBytes),
            (sweepOrphanedData && activeRoots.empty()) ? "1" : "0",
            ownerTag,
            std::to_string(24 * 3600),
        };
        args.insert(args.end(), disks.begin(), disks.end());
        const auto output = runOn(host, args, {}, 30);
        if (output.status == 0) {
            std::istringstream parsed(output.text);
            parsed >> total.orphanedDataRemoved >> total.dirsPruned;
        }
    } catch (const std::exception& error) {
        std::cerr << "Could not sweep workspaces on " << host.name() << ": " << error.what() << '\n';
    }
    return total;
}

SweepSummary pruneHostArtifacts(const Host& host, const std::string& artifactsDir,
                                const RetentionPolicy& policy) noexcept
{
    if (artifactsDir.empty()) {
        return {};
    }
    try {
        if (host.isLocal()) {
            return pruneLocalArtifactDirs(artifactsDir, policy);
        }
        runOn(host,
              {"sh", "-c", remoteArtifactPruneScript, "sds-prune-artifacts", artifactsDir,
               std::to_string(policy.maxEntries), std::to_string(policy.maxAge.count())},
              {}, 30);
    } catch (const std::exception& error) {
        std::cerr << "Could not prune VM artifacts on " << host.name() << ": " << error.what() << '\n';
    }
    return {};
}

namespace {

constexpr auto remoteVmOverlaySweepScript = R"py(
import fcntl, os, shutil, stat, sys, time
from pathlib import Path

target = sys.argv[1]
sweep_siblings = sys.argv[2] == "1"
uid = os.geteuid()
base_name = f"sds-vm-overlays-{uid}"
prefix = base_name + "-"

roots = []
seen = set()
def add_root(p):
    s = os.fspath(p)
    if s not in seen:
        seen.add(s)
        roots.append(Path(s))

if target:
    add_root(target)
if sweep_siblings:
    shm = Path("/dev/shm")
    if shm.is_dir():
        try:
            for entry in shm.iterdir():
                if entry.name == base_name or entry.name.startswith(prefix):
                    add_root(entry)
        except OSError:
            pass

pruned = 0
reclaimed = 0
now = time.time()
for root in roots:
    try:
        st = root.stat(follow_symlinks=False)
    except OSError:
        continue
    if not stat.S_ISDIR(st.st_mode) or st.st_uid != uid:
        continue
    try:
        pfd = os.open(root / "placement.lock", os.O_RDWR | os.O_CREAT | os.O_CLOEXEC | os.O_NOFOLLOW, 0o600)
    except OSError:
        continue
    try:
        try:
            fcntl.flock(pfd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            continue
        has_subdirs = False
        try:
            children = list(root.iterdir())
        except OSError:
            children = []
        for child in children:
            try:
                cst = child.stat(follow_symlinks=False)
            except OSError:
                continue
            if not stat.S_ISDIR(cst.st_mode) or cst.st_uid != uid:
                continue
            try:
                lfd = os.open(child / "capacity.lock", os.O_RDWR | os.O_CREAT | os.O_CLOEXEC | os.O_NOFOLLOW, 0o600)
            except OSError:
                has_subdirs = True
                continue
            try:
                try:
                    fcntl.flock(lfd, fcntl.LOCK_EX | fcntl.LOCK_NB)
                except BlockingIOError:
                    has_subdirs = True
                    continue
                nbytes = 0
                for walk_root, _dirs, files in os.walk(child, followlinks=False):
                    for fn in files:
                        try:
                            fst = os.lstat(os.path.join(walk_root, fn))
                            if stat.S_ISREG(fst.st_mode) and fst.st_blocks > 0:
                                nbytes += fst.st_blocks * 512
                        except OSError:
                            pass
                shutil.rmtree(child, ignore_errors=True)
                if not child.exists():
                    pruned += 1
                    reclaimed += nbytes
                else:
                    has_subdirs = True
            finally:
                os.close(lfd)
        if (sweep_siblings and not has_subdirs and os.fspath(root) != target
                and root.name.startswith(prefix) and (now - st.st_mtime) > 3600):
            shutil.rmtree(root, ignore_errors=True)
    finally:
        os.close(pfd)

print(f"{pruned} {reclaimed}")
)py";

SweepSummary sweepLocalVmOverlaysDir(const std::filesystem::path& overlayRoot, bool* hasRemainingSubdirs = nullptr)
{
    SweepSummary summary;
    if (hasRemainingSubdirs) {
        *hasRemainingSubdirs = true;
    }
    struct stat rootSt{};
    if (lstat(overlayRoot.c_str(), &rootSt) != 0 || !S_ISDIR(rootSt.st_mode) || rootSt.st_uid != geteuid()) {
        return summary;
    }
    const auto placementPath = overlayRoot / "placement.lock";
    const int placementFd = open(placementPath.c_str(), O_RDWR | O_CREAT | O_CLOEXEC | O_NOFOLLOW, 0600);
    if (placementFd < 0) {
        return summary;
    }
    const auto closeFd = [](int* fd) {
        if (fd && *fd >= 0) {
            close(*fd);
        }
    };
    int placementHandle = placementFd;
    const std::unique_ptr<int, decltype(closeFd)> placementGuard(&placementHandle, closeFd);
    int locked = -1;
    do {
        locked = flock(placementFd, LOCK_EX | LOCK_NB);
    } while (locked < 0 && errno == EINTR);
    if (locked < 0) {
        return summary;
    }

    bool anySubdirs = false;
    std::error_code ec;
    for (const auto& entry : std::filesystem::directory_iterator(overlayRoot, ec)) {
        if (ec) {
            anySubdirs = true;
            break;
        }
        const auto childPath = entry.path();
        struct stat childSt{};
        if (lstat(childPath.c_str(), &childSt) != 0 || !S_ISDIR(childSt.st_mode) || childSt.st_uid != geteuid()) {
            continue;
        }
        const auto leasePath = childPath / "capacity.lock";
        const int leaseFd = open(leasePath.c_str(), O_RDWR | O_CREAT | O_CLOEXEC | O_NOFOLLOW, 0600);
        if (leaseFd < 0) {
            anySubdirs = true;
            continue;
        }
        int leaseHandle = leaseFd;
        const std::unique_ptr<int, decltype(closeFd)> leaseGuard(&leaseHandle, closeFd);
        int leaseLocked = -1;
        do {
            leaseLocked = flock(leaseFd, LOCK_EX | LOCK_NB);
        } while (leaseLocked < 0 && errno == EINTR);
        if (leaseLocked < 0) {
            anySubdirs = true;
            continue;
        }
        using BytesType = decltype(summary.bytesReclaimed);
        BytesType bytes = 0;
        std::error_code walkEc;
        for (const auto& sub : std::filesystem::recursive_directory_iterator(
                 childPath, std::filesystem::directory_options::skip_permission_denied, walkEc)) {
            if (walkEc) {
                break;
            }
            struct stat subSt{};
            if (lstat(sub.path().c_str(), &subSt) == 0 && S_ISREG(subSt.st_mode) && subSt.st_blocks > 0) {
                bytes += static_cast<BytesType>(subSt.st_blocks) * static_cast<BytesType>(512);
            }
        }
        std::error_code rmEc;
        std::filesystem::remove_all(childPath, rmEc);
        if (!rmEc && !std::filesystem::exists(childPath, rmEc)) {
            ++summary.dirsPruned;
            summary.bytesReclaimed += bytes;
        } else {
            anySubdirs = true;
        }
    }
    if (hasRemainingSubdirs) {
        *hasRemainingSubdirs = anySubdirs;
    }
    return summary;
}

}

SweepSummary sweepHostVmOverlays(const Host& host, const std::string& vmOverlaysDir,
                                 bool sweepSiblingDefaultDirs) noexcept
{
    SweepSummary total;
    try {
        if (host.isLocal()) {
            const std::string baseName = "sds-vm-overlays-" + std::to_string(geteuid());
            const std::string prefix = baseName + "-";
            const std::filesystem::path targetPath =
                vmOverlaysDir.empty() ? std::filesystem::path{} : std::filesystem::path(vmOverlaysDir);
            std::set<std::filesystem::path> roots;
            if (!targetPath.empty()) {
                roots.insert(targetPath);
            }
            if (sweepSiblingDefaultDirs) {
                std::error_code ec;
                for (const auto& entry : std::filesystem::directory_iterator("/dev/shm", ec)) {
                    if (ec) {
                        break;
                    }
                    const auto name = entry.path().filename().string();
                    if (name == baseName || name.rfind(prefix, 0) == 0) {
                        roots.insert(entry.path());
                    }
                }
            }
            const auto now = std::time(nullptr);
            for (const auto& root : roots) {
                bool hasSubdirs = true;
                const auto part = sweepLocalVmOverlaysDir(root, &hasSubdirs);
                total.dirsPruned += part.dirsPruned;
                total.bytesReclaimed += part.bytesReclaimed;
                if (sweepSiblingDefaultDirs && !hasSubdirs && root != targetPath &&
                    root.filename().string().rfind(prefix, 0) == 0) {
                    struct stat st{};
                    if (lstat(root.c_str(), &st) == 0 && S_ISDIR(st.st_mode) && st.st_uid == geteuid() &&
                        now > st.st_mtime && (now - st.st_mtime) > 3600) {
                        std::error_code rmEc;
                        std::filesystem::remove_all(root, rmEc);
                    }
                }
            }
            return total;
        }
        const auto output = runOn(
            host,
            {"python3", "-I", "-c", remoteVmOverlaySweepScript, vmOverlaysDir, sweepSiblingDefaultDirs ? "1" : "0"},
            {}, 30);
        if (output.status == 0) {
            std::istringstream parsed(output.text);
            parsed >> total.dirsPruned >> total.bytesReclaimed;
        }
    } catch (const std::exception& error) {
        std::cerr << "Could not sweep VM overlays on " << host.name() << ": " << error.what() << '\n';
    }
    return total;
}

namespace {

constexpr std::size_t maxListedServerUpdatePackages = 32;
constexpr std::string_view serverUpdateRescanPrefix = "server-package-updates.rescan.";

bool validSimpleVersion(std::string_view text)
{
    if (text.empty() || text.size() > 128) {
        return false;
    }
    return std::all_of(text.begin(), text.end(), [](unsigned char ch) {
        return ch > 0x20 && ch < 0x7f;
    });
}

constexpr auto kRemoteServerUpdateProbeScript = R"sh(
LC_ALL=C
export LC_ALL
if [ -x /usr/bin/apt ] && [ -s /var/lib/dpkg/status ]; then
    printf 'BACKEND dpkg\n'
    # The pattern leaves out upgrades apt defers while their release is phased in, which `apt upgrade` would not
    # install. An apt older than the pattern refuses it; list every upgrade then.
    /usr/bin/apt -o APT::Color=0 list --upgradable '?not(?phasing)' 2>/dev/null ||
        /usr/bin/apt -o APT::Color=0 list --upgradable 2>/dev/null
elif [ -x /usr/bin/dnf ]; then
    printf 'BACKEND dnf\n'
    rc=0
    NO_COLOR=1 /usr/bin/dnf --quiet check-upgrade 2>/dev/null || rc=$?
    [ "$rc" -eq 0 ] || [ "$rc" -eq 100 ]
elif [ -x /usr/bin/pacman ]; then
    printf 'BACKEND pacman\n'
    rc=0
    if [ -x /usr/bin/checkupdates ]; then
        /usr/bin/checkupdates --nocolor 2>/dev/null || rc=$?
        [ "$rc" -eq 0 ] || [ "$rc" -eq 2 ]
    else
        /usr/bin/pacman -Qu --color never 2>/dev/null || rc=$?
        [ "$rc" -eq 0 ] || [ "$rc" -eq 1 ]
    fi
else
    printf 'BACKEND unsupported\n'
fi
)sh";

}

std::string remoteServerUpdateProbeScript()
{
    return kRemoteServerUpdateProbeScript;
}

std::optional<ServerUpdateRecord> parseServerUpdateProbeOutput(const std::string& alias, std::string_view output)
{
    if (!validServerAlias(alias)) {
        return std::nullopt;
    }
    std::istringstream lines{std::string(output)};
    std::string header;
    while (std::getline(lines, header)) {
        header = trimAscii(header);
        if (!header.empty()) {
            break;
        }
    }
    if (header.rfind("BACKEND ", 0) != 0) {
        return std::nullopt;
    }
    const std::string backend = trimAscii(std::string_view(header).substr(8));
    if (backend != "dpkg" && backend != "dnf" && backend != "pacman") {
        return std::nullopt;
    }

    struct UpdateEntry
    {
        std::string key;
        std::string package;
        std::string installed;
        std::string available;
    };
    std::vector<UpdateEntry> entries;

    for (std::string rawLine; std::getline(lines, rawLine);) {
        if (!rawLine.empty() && rawLine.back() == '\r') {
            rawLine.pop_back();
        }
        if (backend == "dpkg") {
            const auto slash = rawLine.find('/');
            if (slash == std::string::npos || slash == 0) {
                continue;
            }
            const auto markerPos = rawLine.find("[upgradable from: ");
            if (markerPos == std::string::npos || rawLine.back() != ']') {
                continue;
            }
            const std::string package = rawLine.substr(0, slash);
            std::istringstream fields(rawLine.substr(slash + 1, markerPos - (slash + 1)));
            std::string suite, available, arch;
            if (!(fields >> suite >> available >> arch)) {
                continue;
            }
            const auto installedStart = markerPos + std::string_view("[upgradable from: ").size();
            const std::string installed = rawLine.substr(installedStart, rawLine.size() - installedStart - 1);
            if (!validPackageName(package, "dpkg") || !validSimpleVersion(available) || !validSimpleVersion(installed)) {
                continue;
            }
            entries.push_back({package + ":" + arch, package, installed, available});
        } else if (backend == "dnf") {
            const std::string line = trimAscii(rawLine);
            if (line.empty() || line == "Upgrades") {
                continue;
            }
            if (line == "Obsoleting packages" || line == "Obsoleting Packages") {
                break;
            }
            std::istringstream fields(line);
            std::string key, available, repo, extra;
            if (!(fields >> key >> available >> repo) || (fields >> extra)) {
                continue;
            }
            const auto dot = key.rfind('.');
            if (dot == std::string::npos || dot == 0 || dot + 1 >= key.size()) {
                continue;
            }
            const std::string package = key.substr(0, dot);
            const std::string arch = key.substr(dot + 1);
            const bool archOk = std::all_of(arch.begin(), arch.end(), [](unsigned char ch) {
                return std::isalnum(ch) || ch == '_';
            });
            if (!archOk || !validPackageName(package, "dnf") || !validSimpleVersion(available)) {
                continue;
            }
            entries.push_back({key, package, {}, available});
        } else if (backend == "pacman") {
            const std::string line = trimAscii(rawLine);
            if (line.empty()) {
                continue;
            }
            std::istringstream fields(line);
            std::vector<std::string> tokens;
            for (std::string tok; fields >> tok;) {
                tokens.push_back(std::move(tok));
            }
            const bool validCount = (tokens.size() == 4) || (tokens.size() == 5 && tokens[4] == "[ignored]");
            if (!validCount || tokens[2] != "->" || !validPackageName(tokens[0], "pacman") ||
                !validSimpleVersion(tokens[1]) || !validSimpleVersion(tokens[3])) {
                continue;
            }
            entries.push_back({tokens[0], tokens[0], tokens[1], tokens[3]});
        }
    }

    std::sort(entries.begin(), entries.end(), [](const UpdateEntry& a, const UpdateEntry& b) {
        if (a.key != b.key) {
            return a.key < b.key;
        }
        if (a.available != b.available) {
            return a.available < b.available;
        }
        return a.installed < b.installed;
    });
    entries.erase(std::unique(entries.begin(), entries.end(), [](const UpdateEntry& a, const UpdateEntry& b) {
        return a.key == b.key && a.installed == b.installed && a.available == b.available;
    }), entries.end());

    std::set<std::string> distinctPackages;
    std::string canonical;
    for (const auto& entry : entries) {
        distinctPackages.insert(entry.package);
        canonical += entry.key;
        canonical.push_back('\t');
        canonical += entry.installed;
        canonical.push_back('\t');
        canonical += entry.available;
        canonical.push_back('\n');
    }

    ServerUpdateRecord record;
    record.alias = alias;
    record.backend = backend;
    record.updates = entries.size();
    record.packageNames = distinctPackages.size();
    for (const auto& name : distinctPackages) {
        if (record.packages.size() >= maxListedServerUpdatePackages) {
            break;
        }
        record.packages.push_back(name);
    }
    record.identity = sha256Hex(canonical);
    return record;
}

std::optional<ServerUpdateRecord> probeRemoteServerUpdates(const Host& host)
{
    if (host.isLocal() || !validServerAlias(host.name())) {
        return std::nullopt;
    }
    const auto output = runOn(host, {"sh", "-c", kRemoteServerUpdateProbeScript}, {}, 20);
    if (output.status != 0) {
        return std::nullopt;
    }
    return parseServerUpdateProbeOutput(host.name(), output.text);
}

std::map<std::string, ServerUpdateRecord> loadServerUpdatesNotice(const std::filesystem::path& noticePath)
{
    std::map<std::string, ServerUpdateRecord> loaded;
    std::error_code ec;
    const auto st = std::filesystem::symlink_status(noticePath, ec);
    if (ec || !std::filesystem::is_regular_file(st)) {
        return loaded;
    }
    std::ifstream in(noticePath, std::ios::binary);
    if (!in) {
        return loaded;
    }
    const std::string raw((std::istreambuf_iterator<char>(in)), std::istreambuf_iterator<char>());
    try {
        const auto doc = nlohmann::json::parse(raw);
        if (!doc.is_object() || doc.value("schema", 0) != 1 || !doc.contains("servers") || !doc["servers"].is_array()) {
            return loaded;
        }
        for (const auto& entry : doc["servers"]) {
            if (!entry.is_object()) {
                continue;
            }
            ServerUpdateRecord rec;
            rec.alias = entry.value("alias", std::string{});
            rec.backend = entry.value("backend", std::string{});
            rec.updates = entry.value("updates", std::size_t{0});
            rec.packageNames = entry.value("package_names", std::size_t{0});
            rec.identity = entry.value("identity", std::string{});
            if (entry.contains("packages") && entry["packages"].is_array()) {
                for (const auto& pkg : entry["packages"]) {
                    if (pkg.is_string()) {
                        rec.packages.push_back(pkg.get<std::string>());
                    }
                }
            }
            if (!validServerAlias(rec.alias) ||
                (rec.backend != "dpkg" && rec.backend != "dnf" && rec.backend != "pacman") ||
                rec.identity.empty()) {
                continue;
            }
            loaded[rec.alias] = std::move(rec);
        }
    } catch (const std::exception&) {
    }
    return loaded;
}

void writeServerUpdatesNoticeAtomically(const std::filesystem::path& noticePath,
                                        const std::vector<ServerUpdateRecord>& records)
{
    auto servers = nlohmann::json::array();
    for (const auto& rec : records) {
        if (!validServerAlias(rec.alias)) {
            continue;
        }
        servers.push_back({{"alias", rec.alias},
                           {"backend", rec.backend},
                           {"updates", rec.updates},
                           {"package_names", rec.packageNames},
                           {"packages", rec.packages},
                           {"identity", rec.identity}});
    }
    writeFileAtomic(noticePath, nlohmann::json{{"schema", 1}, {"servers", std::move(servers)}}.dump(2) + "\n");
}

std::set<std::string> consumeServerUpdateRescanTriggers(const std::filesystem::path& noticeDir)
{
    std::set<std::string> aliases;
    std::error_code ec;
    if (!std::filesystem::is_directory(noticeDir, ec) || ec) {
        return aliases;
    }
    for (const auto& entry : std::filesystem::directory_iterator(noticeDir, ec)) {
        if (ec) {
            break;
        }
        const auto name = entry.path().filename().string();
        if (name.rfind(serverUpdateRescanPrefix, 0) != 0) {
            continue;
        }
        const std::string alias = name.substr(serverUpdateRescanPrefix.size());
        if (!validServerAlias(alias)) {
            continue;
        }
        if (unlink(entry.path().c_str()) == 0 || errno == ENOENT) {
            aliases.insert(alias);
        }
    }
    return aliases;
}

namespace {

struct TrustedRepositories
{
    std::mutex mutex;
    std::vector<std::string> commonDirs;
};

TrustedRepositories& trustedRepositories()
{
    static TrustedRepositories trusted;
    return trusted;
}

std::optional<std::string> realPathOf(const std::string& path)
{
    char* resolved = ::realpath(path.c_str(), nullptr);
    if (resolved == nullptr) {
        return std::nullopt;
    }
    std::string text(resolved);
    std::free(resolved);
    return text;
}

constexpr std::size_t maxGitPointerBytes = 4096;
constexpr std::size_t maxRepositoryConfigBytes = 1024 * 1024;

std::optional<std::string> readBoundedBelow(int dirfd, const char* name, std::size_t limit, bool owned)
{
    const int fd = ::openat(dirfd, name, O_RDONLY | O_NOFOLLOW | O_CLOEXEC | O_NONBLOCK);
    if (fd < 0) {
        return std::nullopt;
    }
    const HeldFolder file(fd, name);
    struct stat info{};
    if (::fstat(fd, &info) != 0 || !S_ISREG(info.st_mode) || (owned && info.st_uid != ::geteuid()) ||
        static_cast<std::size_t>(info.st_size) > limit) {
        return std::nullopt;
    }
    std::string text;
    std::array<char, 4096> buffer{};
    while (text.size() <= limit) {
        const auto count = ::read(fd, buffer.data(), buffer.size());
        if (count < 0) {
            if (errno == EINTR) {
                continue;
            }
            return std::nullopt;
        }
        if (count == 0) {
            break;
        }
        text.append(buffer.data(), static_cast<std::size_t>(count));
    }
    if (text.size() > limit) {
        return std::nullopt;
    }
    return text;
}

std::string lowered(std::string_view text)
{
    std::string out(text);
    std::transform(out.begin(), out.end(), out.begin(), [](unsigned char c) { return std::tolower(c); });
    return out;
}

std::string_view trimmedView(std::string_view text)
{
    while (!text.empty() && (text.front() == ' ' || text.front() == '\t' || text.front() == '\r')) {
        text.remove_prefix(1);
    }
    while (!text.empty() && (text.back() == ' ' || text.back() == '\t' || text.back() == '\r')) {
        text.remove_suffix(1);
    }
    return text;
}

// Whether a Git boolean value is true, as Git reads it: true, yes, on or a nonzero number.
bool gitBooleanTrue(std::string_view value)
{
    auto text = lowered(trimmedView(value));
    if (text.size() >= 2 && text.front() == '"' && text.back() == '"') {
        text = text.substr(1, text.size() - 2);
    }
    if (text == "true" || text == "yes" || text == "on") {
        return true;
    }
    if (text.empty() || text == "false" || text == "no" || text == "off") {
        return false;
    }
    return text.find_first_not_of("0") != std::string::npos;
}

}

// Whether a repository's `config` switches on per-worktree configuration (`extensions.worktreeConfig`), read as Git
// reads the repository format: that one file, its includes not followed, the last definition winning.
bool repositoryConfigEnablesWorktreeConfig(const std::string& config)
{
    bool enabled = false;
    bool inExtensions = false;
    std::istringstream lines(config);
    for (std::string raw; std::getline(lines, raw);) {
        std::string_view line = trimmedView(raw);
        if (!line.empty() && line.front() == '[') {
            const auto close = line.find(']');
            if (close == std::string_view::npos) {
                inExtensions = false;
                continue;
            }
            inExtensions = lowered(trimmedView(line.substr(1, close - 1))) == "extensions";
            line = trimmedView(line.substr(close + 1));
        }
        if (!inExtensions || line.empty() || line.front() == '#' || line.front() == ';') {
            continue;
        }
        const auto equals = line.find('=');
        const auto key = lowered(trimmedView(line.substr(0, equals)));
        if (key != "worktreeconfig") {
            continue;
        }
        if (equals == std::string_view::npos) {
            enabled = true;
            continue;
        }
        auto value = line.substr(equals + 1);
        if (const auto comment = value.find_first_of("#;"); comment != std::string_view::npos &&
            value.substr(0, comment).find('"') == std::string_view::npos) {
            value = value.substr(0, comment);
        }
        enabled = gitBooleanTrue(value);
    }
    return enabled;
}

void setTrustedRepositories(const std::optional<std::filesystem::path>& configuredCommonGitDir,
                            const std::vector<std::string>& forTests)
{
    std::vector<std::string> dirs;
    if (configuredCommonGitDir) {
        if (const auto real = realPathOf(configuredCommonGitDir->string())) {
            dirs.push_back(*real);
        }
    }
    for (const auto& dir : forTests) {
        if (const auto real = realPathOf(dir)) {
            dirs.push_back(*real);
        }
    }
    auto& trusted = trustedRepositories();
    const std::lock_guard lock(trusted.mutex);
    trusted.commonDirs = std::move(dirs);
}

void trustGitDirectoryForTests(const std::filesystem::path& commonGitDir)
{
    const auto real = realPathOf(commonGitDir.string());
    if (!real) {
        throw std::runtime_error("A test named a Git directory that does not exist: " + commonGitDir.string());
    }
    auto& trusted = trustedRepositories();
    const std::lock_guard lock(trusted.mutex);
    trusted.commonDirs.push_back(*real);
}

std::vector<std::string> trustedGitDirsForTestsFromEnvironment()
{
    std::vector<std::string> dirs;
    const char* value = std::getenv("SDSCHEDULER_TRUSTED_GIT_DIRS_FOR_TESTS");
    if (value == nullptr) {
        return dirs;
    }
    std::istringstream parts{std::string(value)};
    for (std::string part; std::getline(parts, part, ':');) {
        if (!part.empty() && part.front() == '/') {
            dirs.push_back(part);
        }
    }
    return dirs;
}

std::filesystem::path assetRepositoryStore()
{
    return accountHome() / ".local" / "share" / "seeddesk" / "app-repositories";
}

namespace {

// Whether `commonDir`, a real path, is the Git directory of a repository SDScheduler plans: the configured one, one
// a test named, or a clone's `.git` directly in the Asset Repositories store.
bool trustedCommonDir(const std::string& commonDir)
{
    {
        auto& trusted = trustedRepositories();
        const std::lock_guard lock(trusted.mutex);
        if (std::find(trusted.commonDirs.begin(), trusted.commonDirs.end(), commonDir) != trusted.commonDirs.end()) {
            return true;
        }
    }
    const std::filesystem::path common(commonDir);
    if (common.filename() != ".git" || !validLowerIdentifier(common.parent_path().filename().string())) {
        return false;
    }
    std::optional<std::string> store;
    try {
        store = realPathOf(assetRepositoryStore().string());
    } catch (const std::exception&) {
        return false;
    }
    return store && common.parent_path().parent_path() == std::filesystem::path(*store);
}

std::string untrustedTreeRefusal(const std::string& path)
{
    std::string message = "SDScheduler plans only SeedDesk's own repository, its worktrees, and the app repositories' "
                          "clones and their worktrees; " +
        path + " is none of these.";
    const auto below = [](const std::string& text) {
        return text.find("/target/app-repository-snapshots/") != std::string::npos;
    };
    if (below(path) || below(realPathOf(path).value_or(std::string{}))) {
        message += " This gate's scripts are older than SDScheduler: merge canon into the chat and run the gate again.";
    }
    return message;
}

bool ownRealFolder(const std::string& path)
{
    const HeldFolder folder(openFolderBeneath(AT_FDCWD, path, RESOLVE_NO_SYMLINKS | RESOLVE_NO_MAGICLINKS), path);
    struct stat info{};
    return folder.fd() >= 0 && ::fstat(folder.fd(), &info) == 0 && S_ISDIR(info.st_mode) &&
        info.st_uid == ::geteuid();
}

}

std::optional<PlannedTree> PlannedTree::tryOpen(const std::string& path, std::string* why)
{
    const auto refuse = [&](std::string message) -> std::optional<PlannedTree> {
        if (why != nullptr) {
            *why = std::move(message);
        }
        return std::nullopt;
    };
    if (path.empty() || path.find('\0') != std::string::npos || path.front() != '/') {
        return refuse(untrustedTreeRefusal(path));
    }
    const auto real = realPathOf(path);
    if (!real) {
        return refuse(untrustedTreeRefusal(path));
    }
    const HeldFolder tree(openFolderBeneath(AT_FDCWD, *real, RESOLVE_NO_SYMLINKS | RESOLVE_NO_MAGICLINKS), *real);
    struct stat treeInfo{};
    if (tree.fd() < 0 || ::fstat(tree.fd(), &treeInfo) != 0) {
        return refuse(untrustedTreeRefusal(path));
    }
    PlannedTree planned;
    planned.worktree = *real;
    planned.device = treeInfo.st_dev;
    planned.inode = treeInfo.st_ino;
    struct stat dotGit{};
    if (::fstatat(tree.fd(), ".git", &dotGit, AT_SYMLINK_NOFOLLOW) != 0) {
        return refuse(untrustedTreeRefusal(path));
    }
    if (S_ISDIR(dotGit.st_mode)) {
        planned.commonDir = *real + "/.git";
        planned.gitDir = planned.commonDir;
        if (dotGit.st_uid != ::geteuid() || !trustedCommonDir(planned.commonDir)) {
            return refuse(untrustedTreeRefusal(path));
        }
        return planned;
    }
    // A linked worktree: `.git` names its private directory, `<common>/worktrees/<leaf>`.
    const auto pointer = readBoundedBelow(tree.fd(), ".git", maxGitPointerBytes, true);
    constexpr std::string_view prefix = "gitdir: ";
    if (!pointer || pointer->compare(0, prefix.size(), prefix) != 0) {
        return refuse(untrustedTreeRefusal(path));
    }
    auto named = pointer->substr(prefix.size());
    if (!named.empty() && named.back() == '\n') {
        named.pop_back();
    }
    const std::filesystem::path privateDir(named);
    const auto leaf = privateDir.filename().string();
    if (!privateDir.is_absolute() || privateDir.lexically_normal() != privateDir || leaf.empty() || leaf == "." ||
        leaf == ".." || privateDir.parent_path().filename() != "worktrees") {
        return refuse(untrustedTreeRefusal(path));
    }
    const auto common = realPathOf(privateDir.parent_path().parent_path().string());
    if (!common || !trustedCommonDir(*common)) {
        return refuse(untrustedTreeRefusal(path));
    }
    planned.commonDir = *common;
    planned.gitDir = *common + "/worktrees/" + leaf;
    if (!ownRealFolder(planned.gitDir)) {
        return refuse(untrustedTreeRefusal(path));
    }
    // The private directory must point back at this very tree: a `.git` naming another worktree's leaf is refused.
    const HeldFolder own(openFolderBeneath(AT_FDCWD, planned.gitDir, RESOLVE_NO_SYMLINKS | RESOLVE_NO_MAGICLINKS),
                         planned.gitDir);
    const auto back = own.fd() < 0 ? std::nullopt : readBoundedBelow(own.fd(), "gitdir", maxGitPointerBytes, true);
    if (!back) {
        return refuse(untrustedTreeRefusal(path));
    }
    auto backPath = withoutNewline(*back);
    constexpr std::string_view dotGitSuffix = "/.git";
    struct stat backInfo{};
    if (backPath.size() <= dotGitSuffix.size() ||
        backPath.compare(backPath.size() - dotGitSuffix.size(), dotGitSuffix.size(), dotGitSuffix) != 0 ||
        ::stat(backPath.substr(0, backPath.size() - dotGitSuffix.size()).c_str(), &backInfo) != 0 ||
        backInfo.st_dev != treeInfo.st_dev || backInfo.st_ino != treeInfo.st_ino) {
        return refuse(untrustedTreeRefusal(path));
    }
    // With per-worktree configuration Git also reads the private directory's `config.worktree`.
    const HeldFolder commonFolder(openFolderBeneath(AT_FDCWD, planned.commonDir,
                                                    RESOLVE_NO_SYMLINKS | RESOLVE_NO_MAGICLINKS),
                                  planned.commonDir);
    const auto config = commonFolder.fd() < 0
        ? std::nullopt
        : readBoundedBelow(commonFolder.fd(), "config", maxRepositoryConfigBytes, false);
    if (config && repositoryConfigEnablesWorktreeConfig(*config)) {
        return refuse("Git's per-worktree configuration (`extensions.worktreeConfig`) is switched on in " +
                      planned.commonDir +
                      ". SeedDesk does not run Git on a chat's worktree with it, because a chat's agent can write "
                      "that file.");
    }
    return planned;
}

PlannedTree PlannedTree::open(const std::string& path)
{
    std::string why;
    auto planned = tryOpen(path, &why);
    if (!planned) {
        throw std::runtime_error(why);
    }
    return std::move(*planned);
}

PlannedTree PlannedTree::own(std::string gitDir)
{
    PlannedTree planned;
    planned.commonDir = gitDir;
    planned.gitDir = std::move(gitDir);
    return planned;
}

namespace {

// Every key the repository's own configuration could set to start a program, or to look inside nested
// repositories, set to a value that does neither.
const std::vector<std::pair<std::string, std::string>>& fixedGitSettings()
{
    static const std::vector<std::pair<std::string, std::string>> settings{
        {"core.fsmonitor", "false"},         {"core.hooksPath", "/dev/null"},
        {"core.attributesFile", "/dev/null"}, {"core.excludesFile", "/dev/null"},
        {"core.pager", "cat"},               {"sequence.editor", "true"},
        {"credential.helper", ""},           {"core.askPass", ""},
        {"core.sshCommand", ""},             {"protocol.allow", "never"},
        {"commit.gpgSign", "false"},         {"tag.gpgSign", "false"},
        {"log.showSignature", "false"},      {"merge.verifySignatures", "false"},
        {"gpg.program", "false"},            {"submodule.recurse", "false"},
        {"status.submoduleSummary", "false"}, {"diff.submodule", "short"},
        {"gc.auto", "0"},                    {"maintenance.auto", "false"},
        {"rerere.enabled", "false"},         {"rerere.autoUpdate", "false"},
        {"diff.autoRefreshIndex", "false"},
    };
    return settings;
}

const std::vector<std::string>& fixedGitVariables()
{
    static const std::vector<std::string> variables{
        "GIT_CONFIG_NOSYSTEM=1", "GIT_CONFIG_GLOBAL=/dev/null", "GIT_ATTR_NOSYSTEM=1",
        "GIT_NO_REPLACE_OBJECTS=1", "GIT_TERMINAL_PROMPT=0",   "GIT_EDITOR=true",
    };
    return variables;
}

bool droppedVariable(std::string_view entry)
{
    const auto name = entry.substr(0, entry.find('='));
    return name.rfind("GIT_", 0) == 0 || name == "SSH_ASKPASS";
}

std::vector<std::string> fixedGitEnvironment(bool reads, const std::vector<std::string>& extraSettings)
{
    std::vector<std::string> env;
    if (environ != nullptr) {
        for (char** entry = environ; *entry != nullptr; ++entry) {
            if (!droppedVariable(*entry)) {
                env.emplace_back(*entry);
            }
        }
    }
    env.insert(env.end(), fixedGitVariables().begin(), fixedGitVariables().end());
    if (reads) {
        env.push_back("GIT_OPTIONAL_LOCKS=0");
    }
    std::size_t count = 0;
    const auto setting = [&](const std::string& key, const std::string& value) {
        env.push_back("GIT_CONFIG_KEY_" + std::to_string(count) + "=" + key);
        env.push_back("GIT_CONFIG_VALUE_" + std::to_string(count) + "=" + value);
        ++count;
    };
    for (const auto& [key, value] : fixedGitSettings()) {
        setting(key, value);
    }
    for (const auto& extra : extraSettings) {
        const auto equals = extra.find('=');
        if (equals == std::string::npos || equals == 0 || lowered(extra).rfind("include", 0) == 0) {
            throw std::runtime_error("Invalid Git setting for a tree command: " + extra);
        }
        setting(extra.substr(0, equals), extra.substr(equals + 1));
    }
    env.push_back("GIT_CONFIG_COUNT=" + std::to_string(count));
    return env;
}

}

std::vector<std::string> checkoutGitEnvironment()
{
    return fixedGitEnvironment(true, {});
}

TreeGitCommand treeGit(const PlannedTree& tree, std::vector<std::string> arguments, const TreeGitOptions& options)
{
    if (tree.commonDir.empty() || tree.gitDir.empty()) {
        throw std::runtime_error("Git was asked to run on a tree with no Git directory");
    }
    if (options.place == GitPlace::WorkTree && tree.worktree.empty()) {
        throw std::runtime_error("Git was asked to read the work tree of " + tree.gitDir + ", which has none");
    }
    TreeGitCommand command;
    command.arguments = options.wrapper;
    command.arguments.push_back("/usr/bin/git");
    if (options.place != GitPlace::WorkTree) {
        command.arguments.push_back("--bare");
    }
    command.arguments.insert(command.arguments.end(), std::make_move_iterator(arguments.begin()),
                             std::make_move_iterator(arguments.end()));
    command.environment = fixedGitEnvironment(!options.writes, options.settings);
    auto& env = command.environment;
    env.push_back("GIT_DIR=" + (options.place == GitPlace::Repository ? tree.commonDir : tree.gitDir));
    env.push_back("GIT_COMMON_DIR=" + tree.commonDir);
    if (options.place == GitPlace::WorkTree) {
        env.push_back("GIT_WORK_TREE=" + tree.worktree);
    }
    for (const auto& extra : options.environment) {
        if (extra.find('=') == std::string::npos) {
            throw std::runtime_error("Invalid environment entry for a tree command: " + extra);
        }
        env.push_back(extra);
    }
    if (options.wrapper.empty()) {
        command.limit = currentTreeGitLimit();
    }
    command.treeName = tree.worktree.empty() ? tree.gitDir : tree.worktree;
    return command;
}

void throwIfTreeGitEnded(CommandEndedBy endedBy, const std::string& treeName)
{
    switch (endedBy) {
    case CommandEndedBy::Itself:
        return;
    case CommandEndedBy::TimeLimit:
        throw std::runtime_error(
            "Git did not finish reading " + treeName +
            " within 90 seconds. Something there makes Git wait, such as a named pipe where Git reads a file (a "
            ".gitignore or .gitattributes file, the index or HEAD of its Git directory, or a file below objects/ in "
            "the repository). Remove it and ask again.");
    case CommandEndedBy::ServiceStopping:
        throw std::runtime_error("SDScheduler is stopping. Ask again once it runs.");
    case CommandEndedBy::NoFileDescriptor:
        throw std::runtime_error("SDScheduler has too many open files to run Git. Ask again.");
    }
}

CommandOutput runTreeGit(const TreeGitCommand& command, const std::string& input)
{
    auto output = runLocal(command.arguments, input, -1, &command.environment, command.limit);
    throwIfTreeGitEnded(output.endedBy, command.treeName);
    return output;
}

std::string treeGitShellEnvironment()
{
    const auto quoted = [](const std::string& value) {
        std::string out = "'";
        for (const char c : value) {
            if (c == '\'') {
                out += "'\\''";
            } else {
                out.push_back(c);
            }
        }
        return out + "'";
    };
    std::string script = "for sds_git_variable in $(env | sed -n 's/^\\(GIT_[A-Za-z0-9_]*\\)=.*/\\1/p'); do\n"
                         "    unset \"$sds_git_variable\" 2>/dev/null || :\n"
                         "done\n"
                         "unset SSH_ASKPASS 2>/dev/null || :\n";
    for (const auto& variable : fixedGitVariables()) {
        const auto equals = variable.find('=');
        script += "export " + variable.substr(0, equals) + "=" + quoted(variable.substr(equals + 1)) + "\n";
    }
    std::size_t count = 0;
    for (const auto& [key, value] : fixedGitSettings()) {
        script += "export GIT_CONFIG_KEY_" + std::to_string(count) + "=" + quoted(key) + " GIT_CONFIG_VALUE_" +
            std::to_string(count) + "=" + quoted(value) + "\n";
        ++count;
    }
    script += "export GIT_CONFIG_COUNT=" + std::to_string(count) + "\n";
    // The job workspace's clone reads its local source through the file transport, and nothing else does.
    script += "sds_git_with_file_transport() {\n    GIT_CONFIG_COUNT=" + std::to_string(count + 1) +
        " GIT_CONFIG_KEY_" + std::to_string(count) + "=protocol.file.allow GIT_CONFIG_VALUE_" +
        std::to_string(count) + "=always \"$@\"\n}\n";
    return script;
}
