"""
Manual native development bring-up in a copy of a pinned installed base; host only drives QEMU and
transfers committed source.
The guest runs ordinary make check on a canonical checkout to select its own distro's acceptance
guest, adding no Test Job or VM case.
"""

from contextlib import ExitStack, suppress
import errno
import json
import os
from pathlib import Path
import shlex
import shutil
import stat
import subprocess
import time

import atomic_file
import execution
import guest_harness
import guest_profiles
import runtime_probe

EVIDENCE = "/home/seedtest/development-evidence"
RUNNER = "/var/tmp/seeddesk-development-runner.py"

CHECKOUT_PREFLIGHT = r'''
import json, pathlib, subprocess, sys
commands = {'branch':['symbolic-ref','HEAD'], 'commit':['rev-parse','HEAD'],
            'status':['status','--porcelain=v1','--untracked-files=all'],
            'diff_stat':['diff','--stat'], 'diff_summary':['diff','--summary']}
results = {}
for name, arguments in commands.items():
    result = subprocess.run(['git', *arguments], capture_output=True, text=True)
    results[name] = {'exit_status':result.returncode, 'stdout':result.stdout, 'stderr':result.stderr}
markers = ['index.lock','MERGE_HEAD','rebase-merge','rebase-apply','CHERRY_PICK_HEAD','REVERT_HEAD','sequencer']
results['operation_markers'] = [name for name in markers if (pathlib.Path('.git')/name).exists()]
print(json.dumps(results, indent=2), flush=True)
raise SystemExit(int(any(results[name]['exit_status'] for name in commands)
                     or results['branch']['stdout'] != 'refs/heads/main\n'
                     or bool(results['status']['stdout']) or bool(results['operation_markers'])))
'''


def checkout(f, guest, revision, *, resume=False):
    if resume:
        guest.run("resume-checkout-before", "cd SeedDesk && python3 -B -c " + shlex.quote(CHECKOUT_PREFLIGHT))
    # Preserve identity and ancestry, rather than recommitting an archive.
    guest_harness.transfer_git_revisions(
        f, guest, (revision,), resume=resume,
        error_message="The exact development checkout could not be transferred.")
    guest.run("checkout", f"cd SeedDesk && git reset --hard {revision} && "
        f"test $(git rev-parse HEAD) = {revision} && test -z \"$(git status --porcelain)\" && "
        "sd_tree=$(git rev-parse --verify -q HEAD:sdscheduler || true) && "
        "if [ -n \"$sd_tree\" ] && [ \"$(cat .git/seeddesk/sdscheduler-tree 2>/dev/null || true)\" != \"$sd_tree\" ]; then "
        "rm -rf target/sdscheduler-build target/release/sdscheduler sdscheduler/build && "
        "mkdir -p .git/seeddesk && printf '%s\\n' \"$sd_tree\" > .git/seeddesk/sdscheduler-tree.new && "
        "mv -- .git/seeddesk/sdscheduler-tree.new .git/seeddesk/sdscheduler-tree; fi && sync")
    guest.run("development-runner", "cat > " + RUNNER,
              stdin=Path(__file__).with_name("development_runner.py").read_bytes())


def resume_source(directory, profile):
    report = directory / "summary.json"
    if directory.is_symlink() or not directory.is_dir() or report.is_symlink():
        raise ValueError("--resume requires a regular kept development artifact directory")
    record = json.loads(report.read_text())
    if record.get('durable_shutdown') is False:
        raise ValueError("The kept development guest did not shut down cleanly; start a fresh develop run.")
    if (record.get('schema_version') != 1 or record.get('mode') != 'develop'
            or record.get('profile') != profile.name or record.get('image') != profile.base_name
            or record.get('installer_audio') != profile.installer_audio or not record.get('keep')
            or record.get('verdict') not in ('passed', 'failed', 'incomplete', 'interrupted')):
        raise ValueError("--resume requires a stopped, kept develop run of the same profile and audio variant")
    working = execution.find_kept_working_directory(Path(record['working_directory']))
    names = ['guest.qcow2', '.run.lock'] + (['guest.qcow2.vars.fd'] if profile.uefi else [])
    if working.is_symlink() or not working.is_dir():
        raise ValueError("The kept development working directory is unavailable")
    for name in names:
        if not stat.S_ISREG((working / name).lstat().st_mode):
            raise ValueError("The kept development guest requires regular " + name)
    return working, record


def shutdown(guest, seconds):
    # QMP quit cuts power. A retained guest needs its own writeback and
    # filesystem shutdown before the host ends QEMU or copies its disk.
    guest.run("development-sync", "sync")
    guest.power_off()
    guest.machine.wait_until_off(seconds)


def monitored(guest, arguments, name, command, *, stdin=None, max_seconds=None):
    diagnostics = ["--nested-vm-diagnostics"] if name in ("check", "discovery", "diagnostic-job") else []
    if name == "diagnostic-job":
        diagnostics.append("--startup-diagnostics")
    elif name == "check":
        # Observe only the conversation job's guest, without changing gate selection,
        # admission, fixtures or verdicts. The observer is the runner's sibling.
        diagnostics += ["--startup-diagnostics", "--startup-job", "vm-mutator-conversation-chain"]
    budget = ["--max-seconds", str(max_seconds)] if max_seconds is not None else []
    wrapped = shlex.join(["python3", "-B", RUNNER, "--records", EVIDENCE + "/" + name,
                         "--stall-seconds", str(arguments.stall_seconds), *budget, *diagnostics, "--", *command])
    guest.run(name, "cd SeedDesk && " + wrapped, timeout=None, stdin=stdin)


def validation(guest, arguments, step, *, session_deadline=None):
    """Only an ordinary complete check can establish the native gate result."""
    step("make gate-info", lambda: monitored(guest, arguments, "gate-info", ["make", "gate-info"]))
    if arguments.diagnostic_job is not None:
        jobs = diagnostic_jobs(arguments)
        if len(jobs) == 1:
            step("diagnostic job " + jobs[0],
                 lambda: monitored(guest, arguments, "diagnostic-job", ["make", "job", "ID=" + jobs[0]]))
        else:
            command = shlex.join(['python3', '-B', 'tools/fresh-install/development_jobs.py',
                '--records', EVIDENCE, '--stall-seconds', str(arguments.stall_seconds), '--runner', RUNNER,
                '--parallelism', str(getattr(arguments, 'diagnostic_parallelism', 1)),
                *(['--stop-on-failure'] if getattr(arguments, 'diagnostic_stop_on_failure', False) else []), *jobs])
            step("diagnostic jobs " + ', '.join(jobs),
                 lambda: guest.run('diagnostic-jobs', 'cd SeedDesk && ' + command, timeout=None))
        return False
    if arguments.discovery:
        step("keep-going discovery", lambda: monitored(guest, arguments, "discovery",
            ["make", "test-all-profile", "KEEP_GOING=1", "VM_KEEP_GOING=1"]))
        return False
    max_seconds = None
    if session_deadline is not None:
        max_seconds = max(60, int(session_deadline - time.monotonic()))
    step("native authoritative make check",
         lambda: monitored(guest, arguments, "check", ["make", "check"], max_seconds=max_seconds))
    return True


def diagnostic_jobs(arguments):
    value = arguments.diagnostic_job
    return () if value is None else ((value,) if isinstance(value, str) else tuple(value))


def diagnostic_summary(arguments):
    jobs = diagnostic_jobs(arguments)
    result = {"diagnostic": bool(jobs or arguments.discovery),
              "diagnostic_job": jobs[0] if len(jobs) == 1 else None,
              "native_gate_passed": False}
    if len(jobs) > 1:
        result['diagnostic_jobs'] = list(jobs)
    return result


def collect(guest):
    # Retain all job/VM evidence, not only the tail which happened to reach SSH.
    # Missing directories are explicit in the inventory, never a tar failure
    # disguised as successful collection.
    source = r'''
import json, os, subprocess, tempfile
from pathlib import Path
root = Path.home()/"SeedDesk"
names = [".artifacts/test-jobs", ".artifacts/gate-progress", ".artifacts/flake-gate",
         ".artifacts/build-timing", "tests/vm/artifacts", ".git/seeddesk/check-history",
         ".git/seeddesk/gate-failures.jsonl"]
present = ["SeedDesk/"+name for name in names if (root/name).exists()]
evidence = Path.home()/"development-evidence"
evidence.mkdir(exist_ok=True)
with tempfile.NamedTemporaryFile(mode='w', dir=evidence, delete=False) as record:
    record.write(json.dumps({name:(root/name).exists() for name in names}, indent=2)+"\n")
os.replace(record.name, evidence/"retained-paths.json")
present.append("development-evidence")
raise SystemExit(subprocess.call(["tar", "-czf", "-", "-C", str(Path.home()), *present]))
'''
    destination = guest.machine.artifacts / "development-evidence.tar.gz"
    with atomic_file.replacing(destination, "wb") as target:
        result = subprocess.run(guest.argv("python3 -B -c " + shlex.quote(source)), stdout=target,
                                stderr=subprocess.PIPE, timeout=30 * 60)
        if result.returncode:
            raise RuntimeError("Development evidence collection failed: " + result.stderr.decode(errors="replace")[-2000:])


KVM_PROBE = r'''
import fcntl, json, os, stat
fd = os.open('/dev/kvm', os.O_RDWR | os.O_CLOEXEC)
try:
    version = fcntl.ioctl(fd, 0xAE00, 0)
    machine = fcntl.ioctl(fd, 0xAE01, 0)
    os.close(machine)
    print(json.dumps({'uid':os.getuid(), 'groups':os.getgroups(), 'api_version':version,
                      'created_vm':True, 'mode':oct(stat.S_IMODE(os.stat('/dev/kvm').st_mode))}))
    if version != 12 or os.getuid() == 0:
        raise RuntimeError('Nested KVM must work as the desktop account with API 12')
finally:
    os.close(fd)
'''

GROW_ROOT = r'''
import pathlib, re, subprocess
source, filesystem = subprocess.check_output(['findmnt','-n','-o','SOURCE,FSTYPE','/'], text=True).split()
# A Btrfs root names its subvolume after the device, as /dev/vda3[/root].
subvolume = re.fullmatch(r'(/dev/[a-z]+[0-9]+)\[/[^\]]*\]', source)
if subvolume and filesystem == 'btrfs':
    source = subvolume.group(1)
if not re.fullmatch(r'/dev/[a-z]+[0-9]+', source) or filesystem not in ('ext4', 'btrfs'):
    raise RuntimeError('Development overlay growth requires the installed plain ext4 or Btrfs root, found '+source+' '+filesystem)
name = pathlib.Path(source).name
number = (pathlib.Path('/sys/class/block')/name/'partition').read_text().strip()
parent = subprocess.check_output(['lsblk','-no','PKNAME',source], text=True).strip()
if not number.isdecimal() or not re.fullmatch(r'[a-z]+', parent):
    raise RuntimeError('Cannot identify the root partition and its parent disk')
result = subprocess.run(['growpart','/dev/'+parent,number], capture_output=True, text=True)
print(result.stdout, result.stderr, flush=True)
if result.returncode and not (result.returncode == 1 and result.stdout.startswith('NOCHANGE:')):
    raise RuntimeError('Root partition growth failed')
if filesystem == 'btrfs':
    subprocess.run(['btrfs','filesystem','resize','max','/'], check=True)
else:
    subprocess.run(['resize2fs',source], check=True)
subprocess.run(['df','-h','/'], check=True)
'''

# A directory-hashed store (Fedora's /etc/pki/tls/certs, no bundle file)
# loads certificates only on use, so get_ca_certs() starts empty there.
CERTIFICATE_COUNT = r'''
import pathlib, re, ssl
def certificate_count(capath):
    hashed = (sum(1 for entry in pathlib.Path(capath).iterdir() if re.fullmatch(r'[0-9a-f]{8}\.[0-9]+', entry.name))
              if capath and pathlib.Path(capath).is_dir() else 0)
    return len(ssl.create_default_context().get_ca_certs()) or hashed
'''

NATIVE_FACTS = CERTIFICATE_COUNT + r'''
import json, os, pathlib, socket, ssl, subprocess
facts = {'uid':os.getuid(), 'uname':list(os.uname()), 'groups':os.getgroups()}
for name in ['/proc/sys/user/max_user_namespaces','/proc/sys/kernel/unprivileged_userns_clone',
             '/proc/sys/kernel/unprivileged_userns_apparmor_policy','/sys/fs/cgroup/cgroup.controllers',
             '/sys/fs/cgroup/io.cost.qos','/sys/fs/cgroup/io.cost.model']:
    path = pathlib.Path(name)
    try:
        facts[name] = path.read_text() if path.exists() else None
    except PermissionError:
        # Some kernels let only root read a setting (Mint 22's AppArmor
        # user-namespace policy); that is a fact about the host, not a failure.
        facts[name] = {'unreadable': 'permission denied'}
facts['certificates'] = ssl.get_default_verify_paths()._asdict()
facts['certificate_count'] = certificate_count(facts['certificates']['capath'])
facts['dns'] = socket.getaddrinfo('archive.archlinux.org',443,type=socket.SOCK_STREAM)
with socket.create_connection(('archive.archlinux.org',443),timeout=30) as connection:
    with ssl.create_default_context().wrap_socket(connection,server_hostname='archive.archlinux.org') as secure:
        facts['verified_tls'] = {'protocol':secure.version(), 'peer':secure.getpeercert()}
for name, command in [('locale',['locale','-a']), ('bubblewrap_mode',['stat','-Lc','%a %u %g %n','/usr/bin/bwrap']),
    ('qemu',['qemu-system-x86_64','--version']), ('resource_service',['systemctl','show','seeddesk-background-work.service',
     '-p','Delegate','-p','ControlGroup','-p','MemoryHigh','-p','CPUWeight','-p','IOWeight','-p','AllowedCPUs'])]:
    result = subprocess.run(command,capture_output=True,text=True)
    facts[name] = {'exit_status':result.returncode,'stdout':result.stdout,'stderr':result.stderr}
group = subprocess.check_output(['systemctl','show','seeddesk-background-work.service','-p','ControlGroup','--value'],text=True).strip()
facts['resource_files'] = {}
if group:
    root = pathlib.Path('/sys/fs/cgroup'+group)
    facts['delegation_ownership'] = {'uid':root.stat().st_uid,'gid':root.stat().st_gid,'mode':oct(root.stat().st_mode & 0o7777)}
    for name in ['cpu.idle','cpu.weight','cpuset.cpus.effective','memory.high','memory.max',
                 'cgroup.controllers','cgroup.subtree_control','io.weight','io.cost.qos','io.cost.model']:
        path = root/name
        facts['resource_files'][name] = path.read_text() if path.exists() else None
print(json.dumps(facts,indent=2))
if facts['certificate_count'] == 0:
    raise RuntimeError('The native certificate store is empty')
'''

AUDIO_FACTS = r'''
import json, os, subprocess, sys
os.environ['XDG_RUNTIME_DIR'] = '/run/user/'+str(os.getuid())
info = subprocess.check_output(['pactl','info'],text=True)
fields = dict(line.split(': ',1) for line in info.splitlines() if ': ' in line)
provider = 'pipewire-pulse' if 'pipewire' in fields['Server Name'].lower() else 'pulseaudio'
if sys.argv[1] == 'pacman':
    command = ['pacman','--color','never','-Qi',provider]
elif sys.argv[1] == 'rpm':
    # Fedora packages PipeWire's PulseAudio server as pipewire-pulseaudio.
    command = ['rpm','-qi','pipewire-pulseaudio' if provider == 'pipewire-pulse' else provider]
else:
    command = ['dpkg-query','-s',provider]
metadata = subprocess.check_output(command,text=True)
print(json.dumps({'provider':provider,'server_name':fields['Server Name'],
                  'server_version':fields['Server Version'],'package_metadata':metadata,'raw_reply':info},indent=2))
'''


def audio_snapshot(guest, profile, label):
    guest.run(label, "python3 -B -c " + shlex.quote(AUDIO_FACTS) + " " + shlex.quote(profile.package_backend))
    return json.loads((guest.machine.artifacts / (label + ".log")).read_text())


def require_same_audio(before, after):
    for key in ("provider", "server_name", "server_version"):
        if before[key] != after[key]:
            raise ValueError("Development dependency installation changed the existing audio provider: " + key)
    old = before['package_metadata'].splitlines()
    new = after['package_metadata'].splitlines()
    if len(old) != len(new):
        raise ValueError("The audio provider's package metadata changed")
    for left, right in zip(old, new):
        if left == right:
            continue
        label, separator, names = left.partition(':')
        other_label, other_separator, other_names = right.partition(':')
        # pacman computes reverse dependencies from the current database.
        # Installing the development claim adds precisely this new consumer;
        # it does not alter the provider's own record. Retain both raw replies.
        if (separator and other_separator and label == other_label and label.strip() == 'Required By'
                and set(other_names.split()) - {'None', 'seeddesk-host-development'} == set(names.split()) - {'None'}
                and 'seeddesk-host-development' in other_names.split()):
            continue
        raise ValueError("The audio provider's package metadata changed: " + label.strip())


def grow_overlay(tool, overlay, minimum_gib):
    capacity = json.loads(subprocess.check_output([tool, "info", "--output=json", str(overlay)]))["virtual-size"]
    target = max(capacity, minimum_gib * 1024 ** 3)
    if target > capacity:
        subprocess.run([tool, "resize", "-q", str(overlay), str(target)], check=True)
    return target


def capture_job_memory(guest, arguments):
    """Retain the pool's measurements without treating older samples as live."""
    jobs = diagnostic_jobs(arguments)
    if not jobs:
        return
    source = r'''
import json, pathlib, sys, time
sys.path.insert(0, str(pathlib.Path.cwd()/'scripts'))
import check_history, test_job_model
root = pathlib.Path.cwd()
definitions, problems = test_job_model.parse_definitions((root/'TestJobDefinitions.json').read_bytes(),
    {path.relative_to(root).as_posix():path.read_bytes() for path in root.glob('apps/*/TestJobDefinitions.json')})
if definitions is None or problems:
    raise ValueError('native job definitions unavailable')
graph = {job.id:job for job in definitions.jobs}
selected = set()
def include(name):
    if name in selected:
        return
    selected.add(name)
    for dependency in graph[name].depends_on:
        include(dependency)
for name in json.loads(sys.argv[1]):
    include(name)
measurements = check_history.read_pool_measurements(check_history.pool_file(root))
fields = ['peak','max_peak','at','seconds','runs']
print(json.dumps({'observations_only':True,'native_gate_passed':False,'observed_unix_ns':time.time_ns(),
    'scope':'retained per-job pool measurements; compare sample time with command time',
    'available':measurements is not None,
    'jobs':{name:{field:record.get(field) for field in fields}
            for name in sorted(selected) if (record:=(measurements or {}).get(name)) is not None},
    'meminfo':pathlib.Path('/proc/meminfo').read_text()[:8192]},indent=2))
'''
    guest.run('development-job-memory', 'cd SeedDesk && python3 -B -c ' + shlex.quote(source)
              + ' ' + shlex.quote(json.dumps(jobs)), timeout=120)


def _resume_copy_command(arguments, profile) -> str:
    parts = []
    if profile.name != "mint":
        parts.extend(["--distro", profile.name])
    if profile.installer_audio != "stock":
        parts.extend(["--audio-provider", profile.installer_audio])
    resume_arg = getattr(arguments, "resume_display", None) or arguments.resume
    parts.extend(["develop", "--resume", str(resume_arg)])
    if getattr(arguments, "revision", None) and arguments.revision != "HEAD":
        parts.extend(["--revision", arguments.revision])
    if getattr(arguments, "discovery", False):
        parts.append("--discovery")
    for job in getattr(arguments, "diagnostic_job", None) or ():
        parts.extend(["--diagnostic-job", job])
    if getattr(arguments, "reverse_distro", None):
        parts.extend(["--reverse-distro", arguments.reverse_distro])
    if getattr(arguments, "keep", False):
        parts.append("--keep")
    return f"make fresh-install-test ARGS={shlex.quote(shlex.join(parts))}"


def _cross_filesystem_reuse_message(next_command: str | None) -> str:
    base = (
        "Cannot reuse the stopped guest disk in place because it lies on a different storage location "
        "than the disk chosen for this run. Resume without --reuse-stopped-overlay to copy it instead"
    )
    if next_command:
        return f"{base}: {next_command}"
    return f"{base} (for example: make fresh-install-test ARGS='develop --resume <previous-run>')."


def transfer_stopped_overlay(execution, source, destination, *, uefi, next_command=None):
    """
    Move a kept disk under source's lease and caller's destination VM_ARTIFACT_RUN lease, refusing
    live sources or existing targets.
    Same-filesystem rename preserves independent image identity without copying data or keeping a
    backing dependency.
    """
    if source.is_symlink() or destination.is_symlink() or source.resolve() == destination.resolve():
        raise ValueError("overlay transfer requires distinct regular working directories")
    with execution.run_lease(source, blocking=False) as held, ExitStack() as descriptors:
        if not held:
            raise ValueError("the kept source guest is still in use; no overlay was transferred")
        source_fd = os.open(source, os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC | os.O_NOFOLLOW)
        descriptors.callback(os.close, source_fd)
        target_fd = os.open(destination, os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC | os.O_NOFOLLOW)
        descriptors.callback(os.close, target_fd)
        if os.fstat(source_fd).st_dev != os.fstat(target_fd).st_dev:
            raise ValueError(_cross_filesystem_reuse_message(next_command))
        names = ['guest.qcow2', *(['guest.qcow2.vars.fd'] if uefi else [])]
        identities = {}
        for name in names:
            metadata = os.stat(name, dir_fd=source_fd, follow_symlinks=False)
            if not stat.S_ISREG(metadata.st_mode) or metadata.st_nlink != 1:
                raise ValueError("overlay transfer requires an independent regular " + name)
            identities[name] = {'device':metadata.st_dev, 'inode':metadata.st_ino,
                                'allocated_bytes':metadata.st_blocks * 512}
            try:
                os.stat(name, dir_fd=target_fd, follow_symlinks=False)
            except FileNotFoundError:
                pass
            else:
                raise ValueError("overlay transfer refuses an existing destination " + name)
        receipt = {'source':str(source), 'destination':str(destination), 'files':identities,
                   'full_copy':False, 'status':'transferring'}
        atomic_file.write_text(destination / 'disk-transfer.json', json.dumps(receipt, indent=2) + '\n')
        atomic_file.write_text(source / 'disk-transfer-out.json', json.dumps(receipt, indent=2) + '\n')
        moved = []
        try:
            for name in names:
                os.rename(name, name, src_dir_fd=source_fd, dst_dir_fd=target_fd)
                moved.append(name)
            os.fsync(source_fd)
            os.fsync(target_fd)
            receipt['status'] = 'transferred'
            atomic_file.write_text(destination / 'disk-transfer.json', json.dumps(receipt, indent=2) + '\n')
            atomic_file.write_text(source / 'disk-transfer-out.json', json.dumps(receipt, indent=2) + '\n')
        except BaseException as caught:
            for name in reversed(moved):
                os.rename(name, name, src_dir_fd=target_fd, dst_dir_fd=source_fd)
            os.fsync(source_fd)
            os.fsync(target_fd)
            receipt['status'] = 'rolled-back'
            atomic_file.write_text(destination / 'disk-transfer.json', json.dumps(receipt, indent=2) + '\n')
            atomic_file.write_text(source / 'disk-transfer-out.json', json.dumps(receipt, indent=2) + '\n')
            if isinstance(caught, OSError) and caught.errno == errno.EXDEV:
                raise ValueError(_cross_filesystem_reuse_message(next_command)) from caught
            raise
        return receipt


def parallel_desktop_active(guest):
    script = ("for id in $(loginctl list-sessions --no-legend | awk '{print $1}'); do "
              "loginctl show-session \"$id\" -p Name -p Type -p Active -p VTNr | tr '\\n' ' '; echo; done")
    for line in guest.output(script).splitlines():
        fields = dict(part.split("=", 1) for part in line.split() if "=" in part)
        if (fields.get("Name") == "seedtest" and fields.get("Type") in ("x11", "wayland")
                and fields.get("Active") == "yes" and fields.get("VTNr") != "9"):
            return None
    return "the parallel graphical session on a VT other than VT9 is not active yet"


def stop_and_return_to_desktop(f, guest, label):
    guest.run(label, f"{runtime_probe.MAINTENANCE_CONTROLLER} stop", sudo=True)
    f.wait_until(
        guest.machine,
        "The guest did not return to its parallel graphical session after stopping SeedDesk",
        lambda: parallel_desktop_active(guest),
        f.BOOT_SECONDS,
        f"{label}-no-desktop",
    )


def exercise_account_launches(f, guest, arguments, step):
    # Initial account activation is privileged setup and starts SeedDesk on VT9 when no reboot is
    # needed.
    # Each subsequent unprivileged SSH launch requires the parallel graphical session active again,
    # so stop SeedDesk and wait for it.
    step("one-time account setup", lambda: monitored(guest, arguments, "account-setup",
         ["sudo", "-S", "-p", "", "make", "run-fast"], stdin=(f.PASSWORD + "\n").encode()))
    step("SeedDesk on VT9 after setup", lambda: f.seeddesk_ready_on_vt9(guest))
    step("stop SeedDesk after setup", lambda: stop_and_return_to_desktop(f, guest, "stop-after-setup"))
    step("account make run-fast", lambda: monitored(guest, arguments, "run-fast", ["make", "run-fast"]))
    step("SeedDesk on VT9", lambda: f.seeddesk_ready_on_vt9(guest))
    step("stop SeedDesk before make run", lambda: stop_and_return_to_desktop(f, guest, "stop-before-run"))
    step("account make run", lambda: monitored(guest, arguments, "run", ["make", "run"]))
    step("SeedDesk on VT9 after make run", lambda: f.seeddesk_ready_on_vt9(guest))
    step("account launch mode", lambda: guest.run("account-mode", "test \"$(/usr/lib/seeddesk/spawner/seeddesk-spawner --broker-launch-mode)\" = account-v1"))
    step("resource controls after launch", lambda: guest.run("native-facts-after-launch", "python3 -B -c " + shlex.quote(NATIVE_FACTS)))


def run(arguments):
    import fresh_install as f
    profile = guest_profiles.selected(arguments)
    artifacts = arguments.artifact_directory
    working = arguments.working_directory
    f.require_host(arguments.cache, 1, profile)
    installed = (arguments.cache / profile.base_name).absolute()
    if not installed.is_file():
        raise f.Failure(f"No installed base; run {profile.base_command} first.")
    revision = subprocess.check_output([f.host_tool("git"), "-C", str(f.ROOT), "rev-parse", "--verify",
                                      arguments.revision + "^{commit}"], text=True).strip()
    with f.execution.cache_lock(arguments.cache, "iso-and-key"):
        key = f.ensure_key(arguments.cache)
    overlay = working / "guest.qcow2"
    previous = None
    if arguments.resume is not None:
        source, previous = resume_source(arguments.resume, profile)
        allowed_roots = [f.ROOT / '.artifacts/fresh-install', *f.execution.sds_cache_working_roots()]
        if (f.os.environ.get('SEEDDESK_MUTATOR_WORKTREE')
                and not any(source.resolve().is_relative_to(allowed.resolve()) for allowed in allowed_roots)):
            raise f.Failure("The resumed working directory must belong to this chat's fresh-install artifacts")
        if getattr(arguments, 'reuse_stopped_overlay', False):
            transfer_stopped_overlay(f.execution, source, working, uefi=profile.uefi,
                                     next_command=_resume_copy_command(arguments, profile))
        else:
            with f.execution.run_lease(source):
                # Flatten the chain while the original is stopped. Earlier evidence
                # and its disk stay untouched; deleting a superseded disk cannot
                # invalidate this new attempt's caches or proof store.
                subprocess.run([f.host_tool("qemu-img"), "convert", "-p", "-f", "qcow2", "-O", "qcow2",
                                str(source / 'guest.qcow2'), str(overlay)], check=True)
                if profile.uefi:
                    shutil.copyfile(source / 'guest.qcow2.vars.fd', overlay.with_suffix('.qcow2.vars.fd'))
    else:
        subprocess.run([f.host_tool("qemu-img"), "create", "-q", "-f", "qcow2", "-F", "qcow2", "-b",
                        str(installed), str(overlay)], check=True)
    capacity = grow_overlay(f.host_tool("qemu-img"), overlay, arguments.disk_gib)
    firmware = f.uefi_drives(overlay.with_suffix(".qcow2.vars.fd"),
        template=overlay.with_suffix(".qcow2.vars.fd") if previous else installed.with_suffix(".qcow2.vars.fd")) if profile.uefi else []
    machine = f.Machine(overlay, artifacts, arguments.memory_mib, arguments.cpus, arguments.display, firmware=firmware)
    guest = f.Guest(machine, key)
    steps = []
    booted = False
    checked_out = False
    gate_passed = False
    failure = None
    verdict = "failed"
    summary = dict(revision=revision, image=installed.name, cpus=arguments.cpus, memory_mib=arguments.memory_mib,
                   disk_gib=capacity // f.GIB, requested_disk_gib=arguments.disk_gib,
                   virtual_disk_bytes=capacity, discovery=arguments.discovery,
                   reverse_distro=arguments.reverse_distro, installer_audio=profile.installer_audio, overall_time_limit=None)
    summary.update(diagnostic_summary(arguments))
    summary.update(resumed_from=str(arguments.resume) if previous else None,
                   previous_revision=previous.get('revision') if previous else None, fresh_guest=previous is None,
                   resume_storage=('transferred' if getattr(arguments, 'reuse_stopped_overlay', False)
                                   else 'copied') if previous else 'base-overlay')
    session_budget = getattr(arguments, "session_budget_seconds", None)
    session_deadline = (time.monotonic() + session_budget) if session_budget is not None else None
    audio = {}

    def persist():
        prior = json.loads((artifacts / "summary.json").read_text())
        prior.update(summary, steps=steps, commands=guest.command_results)
        atomic_file.write_text(artifacts / "summary.json", json.dumps(prior, indent=2) + "\n")

    def step(name, action):
        record = {"name": name, "outcome": "running", "seconds": 0}
        steps.append(record)
        persist()
        f.log("Step: " + name)
        began = time.monotonic()
        try:
            action()
            record["outcome"] = "passed"
        except BaseException:
            record["outcome"] = "failed"
            raise
        finally:
            record["seconds"] = round(time.monotonic() - began)
            persist()

    def reboot(label):
        f.reboot_guest(guest, label)

    try:
        machine.start()
        step("boot", lambda: (guest.wait_for_ssh(f.BOOT_SECONDS), guest.wait_for_desktop(f.BOOT_SECONDS)))
        booted = True
        machine.screenshot("before")
        if previous is None:
            f.prepare_stock(guest, step, reboot, profile)
        step("exact canonical checkout", lambda: checkout(f, guest, revision, resume=previous is not None))
        checked_out = True
        step("audio before development", lambda: audio.update(before=audio_snapshot(guest, profile, "audio-before")))
        step("install development dependencies", lambda: f.install_dependencies(guest, profile))
        if f.dependencies_request_reboot(artifacts / "install-host-dependencies.log"):
            step("reboot after dependencies", lambda: reboot("dependencies-reboot"))
        for title, label, command in profile.development_steps:
            step(title, lambda label=label, command=command: guest.run(label, command, sudo=True))
        step("grow development root", lambda: guest.run("grow-root", "python3 -B -c " + shlex.quote(GROW_ROOT), sudo=True))
        # /dev/kvm access is an explicit development prerequisite. Enrol only
        # this disposable account in its existing device group, then reconnect.
        step("nested KVM group", lambda: guest.run("kvm-group", "test -c /dev/kvm && usermod -aG kvm seedtest", sudo=True))
        step("nested KVM as account", lambda: guest.run("nested-kvm", "python3 -B -c " + shlex.quote(KVM_PROBE)))
        step("native facts", lambda: guest.run("native-facts", "python3 -B -c " + shlex.quote(NATIVE_FACTS)))
        step("desktop account Bubblewrap", lambda: guest.run("bubblewrap", "bwrap --unshare-user --unshare-pid --unshare-ipc --unshare-uts --ro-bind / / --proc /proc --dev /dev -- /usr/bin/true"))
        def verify_audio():
            audio['after'] = audio_snapshot(guest, profile, "audio-after")
            try:
                require_same_audio(audio['before'], audio['after'])
            except ValueError as error:
                raise f.Failure(str(error)) from error
            summary['audio_provider_unchanged'] = True
        step("audio after development", verify_audio)
        gate_passed = validation(guest, arguments, step, session_deadline=session_deadline)
        summary["native_gate_passed"] = gate_passed
        persist()
        if arguments.diagnostic_job is None:
            exercise_account_launches(f, guest, arguments, step)
            if arguments.reverse_distro:
                prefix = ["python3", "-B", "tools/fresh-install/fresh_install.py", "--distro", arguments.reverse_distro]
                step("reverse distribution base", lambda: monitored(guest, arguments, "reverse-base", [*prefix, "base"]))
                step("reverse distribution run", lambda: monitored(guest, arguments, "reverse-run", [*prefix, "run", "--revision", revision]))
        verdict = "passed"
    except f.Failure as error:
        failure = str(error)
        f.log("Failed: " + failure)
        with suppress(Exception):
            machine.screenshot("failure")
        if checked_out:
            f.capture_desktop_failure(guest)
    finally:
        if booted:
            if checked_out:
                with suppress(f.Failure, OSError):
                    capture_job_memory(guest, arguments)
            with suppress(f.Failure, OSError):
                guest.run("checkout-final-state", "cd SeedDesk && python3 -B -c " + shlex.quote(CHECKOUT_PREFLIGHT))
            with suppress(f.Failure, OSError):
                guest.run("development-journal", "journalctl -b --no-pager -o short-iso", sudo=True)
            try:
                collect(guest)
                summary["evidence_archive"] = "development-evidence.tar.gz"
            except Exception as error:
                summary["evidence_collection_error"] = str(error)
                verdict = "incomplete"
            with suppress(f.Failure, OSError, subprocess.TimeoutExpired):
                f.collect_install_report(guest)
            try:
                step("durable guest shutdown", lambda: shutdown(guest, f.BOOT_SECONDS))
                summary["durable_shutdown"] = True
            except (f.Failure, OSError) as error:
                summary["durable_shutdown"] = False
                summary["shutdown_error"] = str(error)
                failure = failure or str(error)
                verdict = "incomplete"
        machine.stop()
        summary.update(native_gate_passed=gate_passed, measurement_verdict=verdict, error=failure)
        persist()
        arguments.measurement_verdict = verdict
        f.log(f"Native development of {revision}: {verdict}; authoritative gate passed: {gate_passed}.")
        f.log("Artifacts: " + str(artifacts))
    return 0 if verdict == "passed" else 1
