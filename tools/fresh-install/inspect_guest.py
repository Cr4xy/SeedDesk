import json
from pathlib import Path
import shlex
import stat
import subprocess
import time

import atomic_file
import execution
import guest_harness
from lock_context import held_flock, LockMode, LockPurpose


def source(root, directory, profile):
    parent = (root / ".artifacts/fresh-install").resolve()
    allowed_parents = [parent]
    allowed_working_roots = [parent]
    sds_cache = execution.sds_cache_dir()
    if sds_cache is not None:
        cache_root = sds_cache.resolve()
        allowed_parents.append((cache_root / "artifacts").resolve())
    for working_root in execution.sds_cache_working_roots(sds_cache):
        allowed_working_roots.append(working_root.resolve())
    if directory.is_symlink() or directory.resolve().parent not in allowed_parents:
        raise ValueError("inspect needs this checkout's own kept artifact directory")
    directory = directory.resolve()
    record = json.loads((directory / "summary.json").read_text())
    unfinished = record.get("verdict") in ("running", "interrupted")
    # Abrupt broker death or reconciliation to `interrupted` can leave `image` as `None` (older
    # runners wrote initial reports without it). Verdict finality is advisory: `run()` must still
    # hold the source lease before creating an overlay.
    image_matches = record.get("image") == profile.base_name or (unfinished and record.get("image") is None)
    if (record.get("schema_version") != 1 or record.get("profile") != profile.name
            or not image_matches or not record.get("keep")
            or record.get("verdict") not in ("passed", "failed", "incomplete", "interrupted", "running")):
        raise ValueError("inspect needs a compatible kept run of the selected guest recipe")
    working = execution.find_kept_working_directory(Path(record["working_directory"]), sds_cache_root=sds_cache)
    if (working.is_symlink() or not working.is_dir()
            or not any(working.resolve().is_relative_to(allowed) for allowed in allowed_working_roots)):
        raise ValueError("inspect needs the kept guest within this checkout's artifact root")
    # A forked run's last disk is backed by the first one, so both must be regular.
    disks = dict.fromkeys((execution.GUEST_DISK, execution.last_guest_disk(working).name))
    for name in (*disks, ".run.lock", *([disk + execution.FIRMWARE_SUFFIX for disk in disks] if profile.uefi else [])):
        if not stat.S_ISREG((working / name).lstat().st_mode):
            raise ValueError("inspect requires a regular kept " + name)
    return working, record


def stderr_command(source):
    """Use an observed log path only as diagnostic data, never shell source."""
    path = source.get("target")
    if not isinstance(path, str) or not path.startswith("/") or len(path) > 4096 or any(c in path for c in "\0\n\r"):
        raise ValueError("the recorded broker stderr has no bounded absolute log path")
    script = r'''
import json, os, stat, sys
source = json.loads(sys.argv[1])
fd = os.open(source['target'], os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
with os.fdopen(fd, 'rb') as stream:
    info = os.fstat(stream.fileno())
    if not stat.S_ISREG(info.st_mode):
        raise RuntimeError('recorded broker stderr is no longer a regular file')
    stream.seek(max(0, info.st_size - 2 * 1024 * 1024))
    text = stream.read(2 * 1024 * 1024).decode(errors='replace')
    print(json.dumps({'source': source, 'current': {'device': info.st_dev, 'inode': info.st_ino,
                      'uid': info.st_uid, 'mode': stat.S_IMODE(info.st_mode)}, 'text': text}))
'''
    return shlex.join(["python3", "-B", "-c", script, json.dumps(source)])


def capture(f, guest, source, prefix):
    guest_harness.collect_optional_artifacts(f, guest.machine.artifacts, (
        (prefix + "-restart-journal.txt", lambda: guest.output(
            "env XDG_RUNTIME_DIR=/run/user/$(id -u) DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/$(id -u)/bus "
            "journalctl --user -u seeddesk-account-restart --no-pager -n 400")),
        (prefix + "-stderr.json", lambda: guest.privileged_output(stderr_command(source))),
    ), write_unavailable=True)


def development_evidence(guest, original):
    if original.get("mode") != "develop":
        return {}
    import develop_guest
    develop_guest.collect(guest)
    # Recovering logs never establishes the interrupted gate's verdict.
    return {"evidence_archive": "development-evidence.tar.gz", "native_gate_passed": False}


AUTHORIZATION_FACTS = (
    "for id in $(loginctl list-sessions --no-legend | awk '{print $1}'); do "
    "loginctl show-session \"$id\" -p Id -p Name -p Class -p Type -p Remote -p Service -p Seat -p Active -p State; echo; done; "
    "getenforce; ls -lZ /usr/share/polkit-1/rules.d /etc/polkit-1/rules.d; "
    "cat /usr/share/polkit-1/rules.d/60-seeddesk-console-login.rules; "
    "systemctl list-units --all --no-pager --plain 'seeddesk*'; "
    "systemctl list-unit-files --no-pager --plain 'seeddesk*'; "
    "ls -lZ /usr/lib/seeddesk /var/lib/seeddesk /run/seeddesk* 2>&1; "
    "ps -eZ -o label,user,pid,comm | grep -i seeddesk; "
    "cat /etc/pam.d/sudo; true")

# pkcheck only asks; without --allow-user-interaction it never prompts and
# changes nothing. The unit is the account's escaped console instance.
ACCOUNT_AUTHORIZATION_CHECK = (
    "id; cat /proc/self/sessionid; echo; loginctl session-status --no-pager \"$XDG_SESSION_ID\" 2>&1 | head -n 8; "
    "unit=\"seeddesk-login@$(systemd-escape \"$(id -un)\").service\"; "
    "for verb in stop start; do echo \"pkcheck $unit $verb:\"; "
    "pkcheck --action-id org.freedesktop.systemd1.manage-units --process $$ "
    "--detail unit \"$unit\" --detail verb \"$verb\" 2>&1; echo \"exit status $?\"; done")

# Opt-in probe modifying only the disposable overlay: logs polkit's `manage-units` subjects without
# deciding, then tests stopping the account console unit (which is not running, so a granted stop is
# a no-op) from all three installation contexts.
AUTHORIZATION_PROBE_RULE_PATH = "/etc/polkit-1/rules.d/00-seeddesk-fresh-install-probe.rules"
AUTHORIZATION_PROBE_RULE = (
    'polkit.addRule(function(action, subject) {\n'
    '    if (action.id === "org.freedesktop.systemd1.manage-units")\n'
    '        polkit.log("seeddesk-authorization-probe " + subject + " unit=" + action.lookup("unit") +\n'
    '                   " verb=" + action.lookup("verb"));\n'
    '    return polkit.Result.NOT_HANDLED;\n'
    '});\n')
AUTHORIZATION_PROBE_SECONDS = 300
AUTHORIZATION_PROBE_STOP = ('unit="seeddesk-login@$(systemd-escape "$(id -un)").service"; '
                            'systemctl --no-ask-password stop "$unit"; echo "stop $unit exit status $?"')


def guest_commands(f, guest, commands):
    for index, command in enumerate(commands, 1):
        try:
            output = guest.privileged_output(f"( {command} ) 2>&1; echo \"exit status $?\"", timeout=900)
        except (f.Failure, subprocess.SubprocessError) as error:
            output = f"failed: {error}\n"
        atomic_file.write_text(guest.machine.artifacts / f"guest-command-{index}.log", f"$ {command}\n{output}")


def authorization_probe(f, guest):
    probe = {"rule": AUTHORIZATION_PROBE_RULE, "attempts": {}}
    guest.privileged_output(f"install -m 0644 /dev/stdin {AUTHORIZATION_PROBE_RULE_PATH} <<'EOF'\n"
                            + AUTHORIZATION_PROBE_RULE + "EOF\n")
    deadline = time.monotonic() + AUTHORIZATION_PROBE_SECONDS
    sessions = ""
    while time.monotonic() < deadline:
        sessions = guest.output("loginctl list-sessions --no-legend")
        if " seat0 " in f" {sessions} ":
            break
        # sleep: exempt the guest announces no autologin; the question is repeated after a pause
        time.sleep(5)
    probe["sessions"] = guest.output(
        "for id in $(loginctl list-sessions --no-legend | awk '{print $1}'); do "
        "loginctl show-session \"$id\" -p Id -p Name -p Class -p Type -p Remote -p Service -p Seat -p Active; echo; done")
    probe["user_state"] = guest.output("loginctl show-user \"$(id -un)\" -p State -p Display")
    # polkit.log writes at debug level; polkitd's LogControl1 raises it.
    probe["log_level"] = guest.privileged_output(
        "busctl set-property org.freedesktop.PolicyKit1 /org/freedesktop/LogControl1 "
        "org.freedesktop.LogControl1 LogLevel s debug 2>&1; echo \"exit status $?\"")
    since = guest.output("date +%s").strip()
    script = shlex.quote(AUTHORIZATION_PROBE_STOP)
    dropped = f"setpriv --reuid=seedtest --regid=seedtest --init-groups --reset-env sh -c {script}"
    # A person's first installation: sudo in the desktop's terminal, whose
    # shell runs in the user manager, then setup's drop back to the account.
    # The sessions listed inside sudo show whether its PAM opened one.
    desktop_sudo = shlex.quote(f"printf '%s\\n' {shlex.quote(f.PASSWORD)} | sudo -S -p '' sh -c "
                               + shlex.quote("cat /proc/self/sessionid; echo; loginctl list-sessions --no-legend; " + dropped))
    for name, command, privileged in (
            ("ssh-session", "sh -c " + script, False),
            ("root-dropped", dropped, True),
            ("user-manager", f"systemd-run --machine=seedtest@ --user --wait --pipe --quiet sh -c {script}", True),
            ("desktop-terminal-sudo-dropped",
             f"systemd-run --machine=seedtest@ --user --wait --pipe --quiet sh -c {desktop_sudo}", True)):
        try:
            read = guest.privileged_output if privileged else guest.output
            probe["attempts"][name] = read(command + " 2>&1")
        except f.Failure as error:
            probe["attempts"][name] = "failed: " + str(error)
    probe["polkit_journal"] = guest.privileged_output(
        f"journalctl --no-pager -o short-iso --since @{since} _COMM=polkitd + -u polkit.service || true")
    atomic_file.write_text(guest.machine.artifacts / "authorization-probe.json", json.dumps(probe, indent=2) + "\n")


def previous_system_evidence(f, guest, original):
    """Retain bounded observations even when the interrupted boot ran no broker."""
    bounded_command = r'''
import json, subprocess, sys, tempfile
with tempfile.TemporaryFile() as output:
    result = subprocess.run(sys.argv[1:], stdout=output, stderr=subprocess.STDOUT)
    size = output.seek(0, 2)
    output.seek(max(0, size - 262144))
    data = output.read(262144)
    print(json.dumps({'exit_status':result.returncode, 'truncated':len(data) != size,
                      'text':data.decode(errors='replace')}))
'''
    memory = r'''
import json, os, re, sys
from pathlib import Path
sys.path.insert(0, 'scripts')
import sdscheduler_client as sds
result = {'observations_only':True, 'native_gate_passed':False,
          'source':json.loads(sys.argv[1]), 'meminfo_scope':'current inspection boot'}
with Path('/proc/meminfo').open('rb') as stream:
    result['meminfo'] = stream.read(16384).decode(errors='replace')
log = Path.home()/'development-evidence/check/output.log'
jobs = []
if log.exists():
    with log.open('rb') as stream:
        stream.seek(0, 2)
        stream.seek(max(0, stream.tell() - 131072))
        text = stream.read(131072).decode(errors='replace')
    rows = re.findall(r'^Test jobs: .*?, \d+ running \(([^)]*)\)', text, re.M)
    if rows:
        names = [name.strip() for name in rows[-1].split(',')]
        jobs = [name for name in names[:512] if re.fullmatch(r'[a-z0-9-]{1,128}', name)]
        result['running_jobs_truncated_or_invalid'] = len(jobs) != len(names)
result['last_reported_running_jobs'] = jobs
result['memory_peak_scope'] = 'last recorded job measurements, not the interrupted run peak'
try:
    record = sds.read_measurements(Path.cwd())
    selected = {}
    for job in jobs:
        row = record.get(job)
        selected[job] = {key:row[key] for key in ('peak','max_peak','mean_peak','at','seconds')
            if isinstance(row.get(key), (int,float)) and not isinstance(row[key],bool)} if isinstance(row,dict) else None
    result['pool'] = {'available':bool(record), 'jobs':selected}
except (OSError, ValueError) as error:
    result['pool'] = {'available':False, 'reason':str(error)}
print(json.dumps(result))
'''
    reads = [
        ("previous-boot-inventory.json", shlex.join(["python3", "-B", "-c", bounded_command,
            "journalctl", "--list-boots", "--no-pager"]), True),
        ("previous-boot-kernel.json", shlex.join(["python3", "-B", "-c", bounded_command,
            "journalctl", "-k", "-b", "-1", "--no-pager", "-o", "short-iso", "-n", "1000"]), True),
        ("previous-boot-services.json", shlex.join(["python3", "-B", "-c", bounded_command,
            "journalctl", "-b", "-1", "--no-pager", "-o", "short-iso", "-n", "1000",
            "-u", "sshd.service", "-u", "ssh.service", "-u", "session-*.scope"]), True),
        # Authorization of the account's VT9 login unit and the spawner's
        # start: polkit's decisions, SeedDesk's own units and the system
        # manager's view of them, in the boot that ran the installation.
        ("previous-boot-authorization.json", shlex.join(["python3", "-B", "-c", bounded_command,
            "journalctl", "-b", "-1", "--no-pager", "-o", "short-iso", "-n", "2000",
            "-u", "polkit.service", "-u", "seeddesk*", "-u", "systemd-logind.service", "-u", "sudo*",
            "-t", "polkitd", "-t", "systemd", "-t", "audit", "-t", "seeddesk-spawner"]), True),
        ("installed-authorization-facts.json", shlex.join(["python3", "-B", "-c", bounded_command,
            "sh", "-c", AUTHORIZATION_FACTS]), True),
        # polkit's own answer for the account's SSH process, the subject the
        # installer's account launch had: whether the console rule applies.
        ("account-authorization-check.json", shlex.join(["python3", "-B", "-c", bounded_command,
            "sh", "-c", ACCOUNT_AUTHORIZATION_CHECK]), False),
        ("previous-boot-memory.json", "cd SeedDesk && " + shlex.join(["python3", "-B", "-c", memory,
            json.dumps({key:original.get(key) for key in ('revision','memory_mib','cpus','verdict')})]), False),
    ]
    if original.get("mode") == "develop":
        reads.append(("native-test-prerequisites.json", native_test_prerequisites(), False))
    guest_harness.collect_optional_artifacts(
        f, guest.machine.artifacts,
        [(name, (lambda cmd=command, priv=privileged: (guest.privileged_output if priv else guest.output)(cmd)))
         for name, command, privileged in reads],
        write_unavailable=True)


def native_test_prerequisites():
    script = r'''
import ctypes, json, os, shutil, stat, subprocess
from pathlib import Path
result = {'observations_only':True, 'native_gate_passed':False,
          'uid':os.geteuid(), 'groups':os.getgroups(), 'programs':{}}
for name in ('cupsd','lpadmin','ippeveprinter','avahi-daemon','pipewire','pipewire-pulse','wireplumber'):
    path = shutil.which(name)
    if path is None:
        path = next((str(Path(parent)/name) for parent in ('/usr/sbin','/usr/bin')
                     if (Path(parent)/name).is_file()),None)
    if path is None:
        result['programs'][name] = {'available':False}
        continue
    info = Path(path).stat()
    entry = {'path':path, 'resolved':str(Path(path).resolve()), 'mode':oct(stat.S_IMODE(info.st_mode)),
             'uid':info.st_uid, 'gid':info.st_gid, 'executable':os.access(path,os.X_OK)}
    try:
        with open(path,'rb') as stream:
            entry['readable'] = len(stream.read(1)) == 1
    except OSError as error:
        entry.update(readable=False, read_errno=error.errno)
    result['programs'][name] = entry
try:
    library = ctypes.CDLL('libxkbcommon.so.0')
    class Names(ctypes.Structure):
        _fields_ = [(name,ctypes.c_char_p) for name in ('rules','model','layout','variant','options')]
    library.xkb_context_new.argtypes = [ctypes.c_int]
    library.xkb_context_new.restype = ctypes.c_void_p
    library.xkb_keymap_new_from_names.argtypes = [ctypes.c_void_p,ctypes.POINTER(Names),ctypes.c_int]
    library.xkb_keymap_new_from_names.restype = ctypes.c_void_p
    library.xkb_keymap_num_layouts.argtypes = [ctypes.c_void_p]
    library.xkb_keymap_num_layouts.restype = ctypes.c_uint32
    library.xkb_keymap_layout_get_name.argtypes = [ctypes.c_void_p,ctypes.c_uint32]
    library.xkb_keymap_layout_get_name.restype = ctypes.c_char_p
    library.xkb_keymap_get_as_string.argtypes = [ctypes.c_void_p,ctypes.c_int]
    library.xkb_keymap_get_as_string.restype = ctypes.c_void_p
    library.xkb_keymap_unref.argtypes = [ctypes.c_void_p]
    library.xkb_context_unref.argtypes = [ctypes.c_void_p]
    libc = ctypes.CDLL(None)
    libc.free.argtypes = [ctypes.c_void_p]
    context = library.xkb_context_new(0)
    keymap = library.xkb_keymap_new_from_names(context,ctypes.byref(Names(b'evdev',b'pc105',b'de',b'',b'')),0)
    if not keymap:
        raise ValueError('native German keymap compilation failed')
    try:
        names = [library.xkb_keymap_layout_get_name(keymap,i).decode()
                 for i in range(library.xkb_keymap_num_layouts(keymap))]
        text = library.xkb_keymap_get_as_string(keymap,1)
        try:
            lines = ctypes.string_at(text).decode().splitlines()
            result['keyboard'] = {'layout_names':names,
                'group_declarations':[line.strip()[:256] for line in lines if line.strip().startswith('name[')][:32]}
        finally:
            libc.free(text)
    finally:
        library.xkb_keymap_unref(keymap)
        library.xkb_context_unref(context)
except (OSError,ValueError) as error:
    result['keyboard'] = {'unavailable':str(error)}
if shutil.which('pacman'):
    query = ['pacman','-Q','cups','libxkbcommon','xkeyboard-config','pipewire','pipewire-pulse','wireplumber']
elif shutil.which('rpm') and any(os.path.exists(p) for p in ('/usr/lib/sysimage/rpm/rpmdb.sqlite','/var/lib/rpm/rpmdb.sqlite','/var/lib/rpm/Packages')):
    query = ['rpm','-q','cups','libxkbcommon','xkeyboard-config','pipewire','pipewire-pulseaudio','wireplumber']
else:
    query = ['dpkg-query','-W','cups-daemon','libxkbcommon0','xkb-data','pipewire','pipewire-pulse','wireplumber']
reply = subprocess.run(query,capture_output=True,text=True)
result['package_versions'] = {'exit_status':reply.returncode,'stdout':reply.stdout[:16384],'stderr':reply.stderr[:16384]}
print(json.dumps(result))
'''
    return shlex.join(["python3", "-B", "-c", script])


# Host facts a later SeedDesk host profile needs, matching the candidate
# paths in seeddeskctl's preflight, system_executables.rs and
# xwayland_server.py. Library names keep their SONAME major as a wildcard.
FACT_LIBRARIES = {
    "gvfs-private": ("gvfs/libgvfscommon.so", "gvfs/libgvfsdaemon.so"),
    "gio": ("libgio-2.0.so.*",), "gobject": ("libgobject-2.0.so.*",), "glib": ("libglib-2.0.so.*",),
    "gudev": ("libgudev-1.0.so.*",), "libusb": ("libusb-1.0.so.*",), "libmtp": ("libmtp.so.*",),
    "libgphoto2": ("libgphoto2.so.*", "libgphoto2_port.so.*"), "libfuse3": ("libfuse3.so.*",),
    "gio-modules": ("gio/modules/libgvfsdbus.so", "gio/modules/libgioremote-volume-monitor.so"),
}
FACT_FONT_DIRECTORIES = ("/usr/share/fonts/X11/misc", "/usr/share/fonts/misc", "/usr/share/fonts/X11/encodings",
                         "/usr/share/fonts/encodings", "/usr/share/X11/fonts", "/usr/share/X11/fonts/misc",
                         "/usr/share/X11/fonts/encodings", "/etc/X11/fontpath.d")


def distribution_facts():
    """Bounded read-only host facts. Repository queries change only the
    disposable inspection overlay's package cache, never the kept source."""
    script = r'''
import glob, json, os, re, shutil, stat, subprocess, sys
LIMIT = 65536
def command(*argv, timeout=600):
    if shutil.which(argv[0]) is None:
        return {'available': False}
    try:
        reply = subprocess.run(argv, capture_output=True, timeout=timeout, env={**os.environ, 'LC_ALL': 'C', 'LANG': 'C'})
    except subprocess.TimeoutExpired:
        return {'timed_out': True}
    return {'exit_status': reply.returncode, 'stdout': reply.stdout[:LIMIT].decode(errors='replace'),
            'stderr': reply.stderr[:4096].decode(errors='replace'), 'truncated': len(reply.stdout) > LIMIT}
def entry(path, content=True):
    try:
        info = os.lstat(path)
    except FileNotFoundError:
        return {'path': path, 'present': False}
    result = {'path': path, 'present': True, 'mode': oct(stat.S_IMODE(info.st_mode)), 'uid': info.st_uid}
    if stat.S_ISLNK(info.st_mode):
        result.update(type='symlink', target=os.readlink(path), resolved=os.path.realpath(path))
    elif stat.S_ISDIR(info.st_mode):
        names = sorted(os.listdir(path))
        result.update(type='directory', entries=names[:256], entry_count=len(names))
    elif stat.S_ISREG(info.st_mode):
        result.update(type='file', size=info.st_size)
        if content:
            with open(path, 'rb') as stream:
                result['content'] = stream.read(LIMIT).decode(errors='replace')
    return result
def owner(path):
    reply = command('rpm', '-qf', '--qf', '%{NAME}-%{EVR}.%{ARCH}\n', path) if shutil.which('rpm') else \
            command('dpkg-query', '-S', path) if shutil.which('dpkg-query') else command('pacman', '-Qo', path)
    return reply.get('stdout', '').strip() if reply.get('exit_status') == 0 else None
facts = {'observations_only': True}
with open('/etc/os-release') as stream:
    text = stream.read(LIMIT)
fields = {name: value for name, _, value in re.findall(r'^([A-Z_]+)=("?)(.*)\2$', text, re.M)}
facts['os_release'] = {'fields': {key: fields.get(key) for key in ('ID', 'VERSION_ID', 'VARIANT_ID', 'ID_LIKE')}, 'text': text}
facts['selinux'] = {'getenforce': command('getenforce'), 'sestatus': command('sestatus'), 'config': entry('/etc/selinux/config')}
facts['libraries'] = {}
for name, leaves in json.loads(sys.argv[1]).items():
    found = []
    for leaf in leaves:
        for root in ('/usr/lib64', '/usr/lib', '/usr/lib/x86_64-linux-gnu'):
            for path in sorted(glob.glob(root + '/' + leaf))[:16]:
                found.append({**entry(path, content=False), 'owner': owner(path)})
    facts['libraries'][name] = found
facts['x11_fonts'] = {path: entry(path, content=False) for path in json.loads(sys.argv[2])}
for name in facts['x11_fonts'].get('/etc/X11/fontpath.d', {}).get('entries', [])[:64]:
    facts['x11_fonts']['/etc/X11/fontpath.d/' + name] = entry('/etc/X11/fontpath.d/' + name, content=False)
pam = entry(os.path.realpath('/etc/pam.d/system-auth'))
facts['authentication'] = {'authselect_current': command('authselect', 'current'),
    'system_auth_link': entry('/etc/pam.d/system-auth', content=False), 'system_auth': pam,
    'pam_faillock_lines': [line for line in pam.get('content', '').splitlines()
                           if 'pam_faillock' in line and not line.lstrip().startswith('#')]}
facts['core_dumps'] = {'core_pattern': entry('/proc/sys/kernel/core_pattern'),
    'sysctl_d': [line for line in command('systemd-analyze', 'cat-config', 'sysctl.d').get('stdout', '').splitlines()
                 if line.startswith('#') and line.endswith('.conf') or 'core_pattern' in line][:128],
    'packages': command('rpm', '-q', 'abrt', 'abrt-addon-ccpp', 'systemd-udev', 'systemd') if shutil.which('rpm') else None,
    'coredump_sysctl_owner': owner('/usr/lib/sysctl.d/50-coredump.conf'),
    'units': command('systemctl', 'show', '-p', 'Id', '-p', 'UnitFileState', '-p', 'ActiveState', '--',
                     'abrtd.service', 'abrt-journal-core.service', 'abrt-ccpp.service', 'systemd-coredump.socket')}
facts['memory_pressure'] = {'oomd_active': command('systemctl', 'is-active', 'systemd-oomd.service'),
    'root_slice': command('systemctl', 'show', '-p', 'ManagedOOMSwap', '-p', 'ManagedOOMMemoryPressure',
                          '-p', 'ManagedOOMMemoryPressureLimit', '-p', 'ManagedOOMPreference', '--', '-.slice'),
    'user_service': command('systemctl', 'show', '-p', 'ManagedOOMSwap', '-p', 'ManagedOOMMemoryPressure',
                            '-p', 'ManagedOOMMemoryPressureLimit', '--', 'user@1000.service'),
    'drop_ins': {path: {**entry(path), 'owner': owner(path)} for pattern in (
                 '/usr/lib/systemd/system/*.slice.d/*.conf', '/etc/systemd/system/*.slice.d/*.conf',
                 '/usr/lib/systemd/system/user@.service.d/*.conf', '/usr/lib/systemd/user/*.slice.d/*.conf',
                 '/usr/lib/systemd/oomd.conf.d/*.conf', '/etc/systemd/oomd.conf.d/*.conf')
                 for path in sorted(glob.glob(pattern))[:32]},
    'oomd_conf': entry('/etc/systemd/oomd.conf'), 'oomctl': command('oomctl', 'dump'),
    'swap': command('swapon', '--show', '--bytes', '--raw'), 'zram': command('zramctl', '--bytes', '--raw'),
    'zram_generator': [entry(path) for path in ('/usr/lib/systemd/zram-generator.conf', '/etc/systemd/zram-generator.conf')]}
facts['ldconfig'] = {'which': shutil.which('ldconfig'),
    'candidates': [{**entry(path, content=False), 'resolved': os.path.realpath(path),
                    'owner': owner(path) if os.path.exists(path) else None}
                   for path in ('/sbin/ldconfig', '/usr/sbin/ldconfig', '/usr/bin/ldconfig')],
    'directories': {path: os.readlink(path) if os.path.islink(path) else 'directory' if os.path.isdir(path) else None
                    for path in ('/sbin', '/usr/sbin', '/bin')}}
if shutil.which('rpm'):
    database = command('rpm', '--eval', '%_dbpath').get('stdout', '').strip()
    facts['package_database'] = {'rpm_dbpath': database, 'directory': entry(database) if database.startswith('/') else None,
                                 'lock': command('rpm', '--eval', '%_rpmlock_path').get('stdout', '').strip(),
                                 'legacy_var_lib_rpm': entry('/var/lib/rpm', content=False)}
    filelists = ('dnf5', '-q', 'repoquery', '--setopt=optional_metadata_types=filelists')
    facts['rustup'] = {'package': command(*filelists, '--latest-limit=1', '--qf', '%{name}-%{evr}.%{arch} %{repoid}\n', 'rustup'),
                       'files': command(*filelists, '--latest-limit=1', '-l', 'rustup')}
    facts['x11_font_packages'] = {path: command(*filelists, '--qf', '%{name}-%{evr}.%{arch}\n', '--whatprovides', path)
                                  for path in ('/usr/share/X11/fonts/misc', '/usr/share/X11/fonts/encodings',
                                               '/usr/share/fonts/X11/misc', '/usr/share/fonts/X11/encodings')}
    facts['x11_misc_font_files'] = command(*filelists, '--latest-limit=1', '-l', 'xorg-x11-fonts-misc')
print(json.dumps(facts, indent=2))
'''
    return shlex.join(["python3", "-B", "-c", script, json.dumps(FACT_LIBRARIES), json.dumps(FACT_FONT_DIRECTORIES)])


def update_download_evidence(guest):
    """Read the previous private download tree before a new login replaces it."""
    script = r'''
import json, os, pwd, stat
from pathlib import Path
cache = Path(pwd.getpwnam('seedtest').pw_dir) / '.cache/seeddesk/package-updates/pacman'
entries = []
def visit(directory, depth):
    with os.scandir(directory) as children:
        for child in children:
            if len(entries) >= 4096:
                raise RuntimeError('private download evidence exceeds 4096 entries')
            info = child.stat(follow_symlinks=False)
            entries.append({'path': str(Path(child.path).relative_to(cache)),
                            'mode': info.st_mode, 'uid': info.st_uid, 'gid': info.st_gid,
                            'size': info.st_size})
            if depth and stat.S_ISDIR(info.st_mode):
                visit(child.path, depth - 1)
for relative in ('sync', 'refresh/sync'):
    directory = cache / relative
    try:
        info = directory.lstat()
    except FileNotFoundError:
        continue
    if stat.S_ISDIR(info.st_mode):
        visit(directory, 1)
print(json.dumps({'entries': entries, 'relay_present':
    Path('/etc/systemd/system/seeddesk-diagnostic-update-mirror.service').exists()}))
'''
    raw = guest.privileged_output(shlex.join(["python3", "-B", "-c", script]))
    atomic_file.write_text(guest.machine.artifacts / "previous-update-downloads.json", raw)
    return json.loads(raw)


def observe_native_download(guest, mirror):
    """Observe native temporary directories without refreshing the host DB."""
    script = r'''
import hashlib, json, os, pwd, re, signal, stat, subprocess, sys, tempfile, time
from pathlib import Path
owner = pwd.getpwnam('seedtest')
def host_sync():
    return {path.name: {'sha256': hashlib.sha256(path.read_bytes()).hexdigest(),
        'mode': path.stat().st_mode, 'uid': path.stat().st_uid,
        'gid': path.stat().st_gid, 'mtime_ns': path.stat().st_mtime_ns}
        for path in Path('/var/lib/pacman/sync').iterdir() if path.is_file()}
result = {'host_before': host_sync(), 'samples': []}
with tempfile.TemporaryDirectory(prefix='seeddesk-download-observe-', dir=Path(owner.pw_dir) / '.cache') as temporary:
    database = Path(temporary)
    os.chown(database, owner.pw_uid, owner.pw_gid)
    sync = database / 'sync'
    sync.mkdir(mode=0o700)
    os.chown(sync, owner.pw_uid, owner.pw_gid)
    (database / 'local').symlink_to('/var/lib/pacman/local')
    config = database / 'pacman.conf'
    sys.path.insert(0, 'scripts')
    import atomic_file
    atomic_file.write_text(config, re.sub(r'(?m)^\s*Include\s*=\s*/etc/pacman.d/mirrorlist\s*$',
        'Server = ' + sys.argv[1] + '/$repo/os/$arch', Path('/etc/pacman.conf').read_text()))
    os.chown(config, owner.pw_uid, owner.pw_gid)
    os.chmod(config, 0o600)
    arguments = ['/usr/sbin/runuser', '-u', owner.pw_name, '--', '/usr/bin/env', '-i',
        'PATH=/usr/bin:/bin', 'LC_ALL=C', 'LANG=C', '/usr/bin/fakeroot', '--', '/usr/bin/pacman',
        '-Sy', '--dbpath', str(database), '--config', str(config), '--logfile', '/dev/null',
        '--disable-sandbox-filesystem']
    with tempfile.TemporaryFile() as stdout, tempfile.TemporaryFile() as stderr:
        process = subprocess.Popen(arguments, stdout=stdout, stderr=stderr, start_new_session=True)
        try:
            for _ in range(200):
                sample = []
                for path in sync.iterdir():
                    try:
                        info = path.lstat()
                    except FileNotFoundError:
                        continue
                    sample.append({'name': path.name, 'mode': info.st_mode, 'size': info.st_size})
                if sample and (not result['samples'] or result['samples'][-1] != sample):
                    result['samples'].append(sample)
                if process.poll() is not None:
                    break
                time.sleep(0.02)
            result['status'] = process.wait(timeout=120)
        finally:
            try:
                os.killpg(process.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            process.wait()
            for name, stream in (('stdout', stdout), ('stderr', stderr)):
                stream.seek(0)
                result[name] = stream.read(1024 * 1024).decode(errors='replace')
result['host_after'] = host_sync()
print(json.dumps(result))
if result['host_before'] != result['host_after']:
    raise RuntimeError('private native observation changed host sync DB')
'''
    raw = guest.privileged_output("cd SeedDesk && " + shlex.join(
        ["python3", "-B", "-c", script, mirror]), timeout=180)
    atomic_file.write_text(guest.machine.artifacts / "native-download-observation.json", raw)


def run(f, arguments):
    profile = f.guest_profiles.selected(arguments)
    working, original = source(f.ROOT, arguments.source_artifacts, profile)
    f.require_host(arguments.cache, 1, profile)
    artifacts = arguments.artifact_directory
    with (working / ".run.lock").open("r+b") as lock, held_flock(
            lock, LockMode.SHARED, purpose=LockPurpose.VM_ARTIFACT_RUN, blocking=False) as held:
        if not held:
            raise f.Failure("the kept source guest is still in use; inspect did not boot it")
        if original["verdict"] == "running":
            f.log("The source has no final verdict; its kernel lease permits read-only inspection. "
                  "Inspection establishes no result for the interrupted run.")
        overlay = arguments.working_directory / "guest.qcow2"
        firmware = guest_harness.create_overlay(f, execution.last_guest_disk(working), overlay, profile)
        with f.execution.cache_lock(arguments.cache, "iso-and-key"):
            key = f.ensure_key(arguments.cache)
        machine = f.Machine(overlay, artifacts, arguments.memory_mib, arguments.cpus, arguments.display, firmware=firmware)
        guest = f.Guest(machine, key)
        try:
            machine.start()
            guest.wait_for_ssh(f.BOOT_SECONDS)
            previous_system_evidence(f, guest, original)
            guest_harness.collect_optional_artifacts(
                f, artifacts,
                (("distribution-facts.json", lambda: guest.privileged_output(distribution_facts(), timeout=900)),),
                write_unavailable=True)
            if getattr(arguments, "authorization_probe", False):
                authorization_probe(f, guest)
            guest_commands(f, guest, getattr(arguments, "guest_command", None) or [])
            evidence = development_evidence(guest, original)
            event_source = arguments.source_artifacts / "broker-event-source.json"
            if event_source.exists():
                capture(f, guest, json.loads(event_source.read_text())["source"], "previous-login")
            guest.run("previous-boot-journal", "journalctl -b -1 --no-pager -t seeddesk -n 6000", sudo=True)
            guest.run("previous-update-relay-journal", "journalctl -b -1 --no-pager -u seeddesk-diagnostic-update-mirror.service -n 400", sudo=True)
            guest.run("previous-update-fixture",
                      "if test -f /var/tmp/seeddesk-update-scenarios/state.json && "
                      "test -f /var/tmp/seeddesk-fresh-update-helper.py; then "
                      "cd SeedDesk && python3 -B /var/tmp/seeddesk-fresh-update-helper.py --root \"$PWD\" report; fi",
                      sudo=True)
            if (arguments.source_artifacts / "update-initial.json").exists():
                import update_scenarios
                downloads = update_download_evidence(guest)
                observe_native_download(guest, profile.update_mirror)
                if downloads["relay_present"]:
                    update_scenarios.upload(guest)
                    # The source had disabled automatic login. An ordinary password
                    # login supplies the actual generation's namespaces and unit.
                    f.log_in_at_login_screen(guest, profile)
                    update_scenarios.diagnose(guest)
                else:
                    f.log("The completed fixture cleanup removed its relay; retained download evidence only.")
            guest.run("inspect-sync", "sync")
            guest.power_off()
            machine.wait_until_off(f.READY_SECONDS)
        finally:
            machine.stop()
        f.execution.report(artifacts / "summary.json", mode="inspect", profile=profile.name,
                           verdict="running", status=None,
                           started=json.loads((artifacts / "summary.json").read_text())["started_at"],
                           source_artifacts=str(arguments.source_artifacts), revision=original.get("revision"),
                           image=profile.base_name, source_verdict=original.get("verdict"),
                           commands=guest.command_results, **evidence)
    return 0
