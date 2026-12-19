from __future__ import annotations

import json
import shlex
import time

import atomic_file
from .account_install_packages import install_packages
from .account_install_payload import setup_command
from .causal_wait import await_condition
from .core import require
from .configuration import HOST_DESKTOP_ACTIVE_COMMAND, HOST_SESSION_RECORD
from .guest_recipes import selected_guest_recipe
from .launch import launch_command
from .operation import operation_scope

PROJECT = "/home/seedtest/SeedDesk"
ACCOUNT = "/home/seedtest/.local/share/seeddesk/runtime"
MODE = "sudo /opt/seeddesk/seeddeskctl-fault --account-launch-mode-fixture "
CHECKOUT_RECORD = "/var/lib/seeddesk/accounts/1000"

# SSH is a remote login, which the local-active-account PolicyKit rule rejects;
# runs this fixture command inside the open parallel PAM login with root credentials dropped
# instead.
from .parallel_login import _PARALLEL_MAKE


def activate_parallel_login(call, deadline):
    # Independent account cases have never launched SeedDesk. The ordinary
    # parallel-command fixture discovers and pins the actual existing Weston
    # PAM login before we can address it; no prior services case is required.
    recorded = call('sudo test -e ' + shlex.quote(HOST_SESSION_RECORD), check=False)
    if recorded.returncode == 1:
        prepared = parallel_account_command(call, 'true')
        if prepared.returncode != 0:
            raise RuntimeError('could not retain the existing parallel PAM login: '
                               + prepared.stdout + prepared.stderr)
    elif recorded.returncode != 0:
        raise RuntimeError('could not inspect the parallel PAM login record')
    host = json.loads(call('sudo cat ' + shlex.quote(HOST_SESSION_RECORD)).stdout)
    call('sudo loginctl activate -- ' + shlex.quote(host['id']))
    await_condition(lambda: call(HOST_DESKTOP_ACTIVE_COMMAND, check=False).returncode,
        lambda status: status == 0, boundary='returning to the existing parallel graphical login',
        seconds=deadline.remaining)


def parallel_account_command(call, command=None):
    source = ('import json,os,pwd,subprocess\nfrom pathlib import Path\n' + _PARALLEL_MAKE
        + '\nrun_parallel_make(' + repr(HOST_SESSION_RECORD) + ', ' + repr(command) + ')')
    return call("sudo python3 - <<'PARALLEL_ACCOUNT_COMMAND'\n" + source
        + "\nPARALLEL_ACCOUNT_COMMAND", check=False)


def await_account_login_retired(call, scope, *, deadline):
    """Observe the pinned login's fixed exit duty before stopping its holder."""
    def ended():
        units = ('seeddesk-login@seedtest.service', 'seeddesk-background-work.service')
        status = {unit: call(f'systemctl show {unit} -p ActiveState --value').stdout.strip()
                  for unit in units}
        events = shlex.quote(scope + '/cgroup.events')
        populated = call('test ! -e ' + events + ' || cat ' + events, check=False).stdout
        return {'units': status, 'scope_populated': 'populated 1' in populated}
    return await_condition(ended,
        lambda evidence: all(s in {'inactive', 'failed'} for s in evidence['units'].values())
                         and not evidence['scope_populated'],
        boundary='PAM login and package background holder ending with fixed logout cleanup',
        seconds=deadline.remaining)


def retire_account_console(call, *, deadline):
    # Stopping the login unit lets its opener end the login and empty the
    # logind scope. Capture that scope while the supervisor still answers,
    # end PAM, and wait for the opener's cleanup before anything else stops.
    previous = call('/opt/seeddesk/seeddeskctl-fault --account-supervision-fixture supervision',
                    check=False)
    scope = json.loads(previous.stdout)['scope'] if previous.returncode == 0 else None
    call('sudo systemctl stop seeddesk-login@seedtest.service')
    if scope is not None:
        await_account_login_retired(call, scope, deadline=deadline)


# Read-only observation of the real native compiler, while the real script
# performs its credential drops. The command and source are fixed fixture data.
_COMPILE = r'''
import json, pathlib, re, subprocess, time
source = '/home/seedtest/SeedDesk/root/spawner/main.rs'
started = time.monotonic()
child = subprocess.Popen(['sudo','make','run-fast'], cwd='/home/seedtest/SeedDesk',
                         stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
uids = set(); first = last = None
# Drain output independently so compiler/package output cannot fill its pipe.
import threading
output = bytearray()
# Twin of fresh_install.prompt_response and guest_profiles.ARCH's bounded
# confirmations; importing that host tool would bring its VM machinery here.
# Bootstrap and local claims each ask once. No other decision is authorized.
confirmation = b':: Proceed with installation? [Y/n]'
remaining_confirmations = 2
seen = b''; answers = []; prompt_error = None
def answer_prompt(chunk):
    global seen, remaining_confirmations
    seen = (seen + chunk)[-4096:]
    plain = re.sub(rb'\x1b(?:\[[0-?]*[ -/]*[@-~]|\][^\x07\x1b]*(?:\x07|\x1b\\)|[@-Z\\-_])', b'', seen)
    tail = plain.replace(b'\r', b'\n').split(b'\n')[-1].strip()
    if tail == confirmation:
        if remaining_confirmations == 0:
            raise RuntimeError('the fixture asked for more than two package confirmations')
        child.stdin.write(b'y\n'); child.stdin.flush()
        answers.append({'prompt': tail.decode(), 'answer': 'y', 'bytes': 2})
        remaining_confirmations -= 1
        seen = b''
    elif tail and confirmation.startswith(tail):
        return  # A read may end in the middle of the expected prompt.
    elif (re.search(rb'\[[yYnN]/[yYnN]\]\s*$', tail)
          or re.search(rb'\bEnter\b.*:\s*$', tail) or tail.endswith(b'?')):
        raise RuntimeError('the fixture asked an unexpected question: ' + tail.decode(errors='replace'))
progress_directory = pathlib.Path('/mnt/seeddesk-output')
if not progress_directory.is_dir(): progress_directory = pathlib.Path('/tmp')
progress = progress_directory/'account-root-setup-progress.json'
def checkpoint(phase):
    temporary = progress.with_suffix('.new')
    temporary.write_text(json.dumps({'phase':phase, 'pid':child.pid,
        'status':child.poll(), 'seconds':time.monotonic()-started,
        'uids':sorted(uids), 'output':bytes(output[-65536:]).decode(errors='replace'),
        'answers':answers, 'prompt_error':prompt_error}))
    temporary.replace(progress)
def drain():
    global prompt_error
    while True:
        chunk = child.stdout.read1(65536)
        if not chunk: break
        output.extend(chunk)
        if len(output) > 4*1024*1024: del output[:-4*1024*1024]
        if prompt_error is None:
            try:
                answer_prompt(chunk)
            except (RuntimeError, OSError) as error:
                prompt_error = str(error)
                # EOF cancels the transaction; keep draining its real refusal.
                child.stdin.close()
    if not child.stdin.closed: child.stdin.close()
reader = threading.Thread(target=drain); reader.start()
next_checkpoint = started
while child.poll() is None:
    for path in pathlib.Path('/proc').glob('[0-9]*/cmdline'):
        try:
            argv = path.read_bytes().split(bytes([0]))
            if source.encode() not in argv: continue
            fields = (path.parent/'status').read_text().split('Uid:')[1].splitlines()[0].split()
            uids.add(tuple(map(int, fields)))
            now = time.monotonic(); first = now if first is None else first; last = now
        except (OSError, IndexError, ValueError): pass
    if time.monotonic() >= next_checkpoint:
        checkpoint('waiting for make')
        next_checkpoint = time.monotonic() + 1
    time.sleep(0.02)
checkpoint('waiting for output EOF')
reader.join()
checkpoint('completed')
print(json.dumps({'status':child.returncode, 'output':output.decode(errors='replace'),
    'answers':answers, 'prompt_error':prompt_error,
    'uids':sorted(uids), 'command_seconds':time.monotonic()-started,
    'observed_compile_seconds':None if first is None else last-first+0.02,
    'observation_interval_seconds':0.02}))
'''

class AccountInstallOwner:
    def __init__(self, guest, bridge):
        self.guest, self.bridge = guest, bridge
        self.token = guest.observation_authority.capture()
        self.source_installed = False
        self.saved_marker = None
        self.saved_checkout = None
        self.timings = {}

    def _call(self, command, *, check=True):
        self.token.check()
        return self.guest.ssh(command, check=check)

    def _python(self, source, *, root=False, check=True):
        return self._call(('sudo ' if root else '') + "python3 - <<'ACCOUNT_FLOW'\n" + source + "\nACCOUNT_FLOW", check=check)

    def _make(self, *, sudo=False, evidence=None, parallel=False):
        if parallel:
            if sudo:
                raise ValueError('the parallel fixture executes only the plain account command')
            result = parallel_account_command(self._call)
        else:
            command = 'sudo make run-fast' if sudo else 'make run-fast'
            result = self._call('cd ' + PROJECT + '; ' + command, check=False)
        if evidence is not None:
            journal = self._call('sudo journalctl -t seeddesk -n 100 --no-pager', check=False)
            atomic_file.write_text(self.guest.work / (evidence + '.json'), json.dumps({
                'status': result.returncode, 'stdout': result.stdout, 'stderr': result.stderr,
                'broker_pid': self._broker_pid(), 'journal': journal.stdout + journal.stderr,
            }, indent=2) + '\n')
        return result

    def _broker_pid(self):
        result = self._call('/opt/seeddesk/account-session show -p MainPID --value', check=False)
        try:
            return int(result.stdout.strip()) if result.returncode == 0 else 0
        except ValueError:
            return 0

    def _account_state(self):
        result = self._call('/opt/seeddesk/seeddeskctl-fault --account-supervision-fixture state', check=False)
        try:
            value = json.loads(result.stdout)
        except ValueError:
            return {}
        if not isinstance(value, dict):
            return {}
        return value

    def _activate_parallel(self, deadline):
        activate_parallel_login(self._call, deadline)

    def run(self, *, deadline):
        with operation_scope(deadline, guest=self.guest):
            started = time.monotonic()
            self.source_installed = True
            self._call(setup_command())
            self.build = self._call('/opt/seeddesk/seeddesk --seeddesk-build-id').stdout.strip()
            require(len(self.build) == 40 and self._call('git -C ' + PROJECT + ' rev-parse HEAD').stdout.strip() == self.build,
                'the offline checkout and kept runtime name different commits',
                'stage the exact committed runtime and source', 'cat /opt/seeddesk/account-install/manifest.json')
            with install_packages(self.guest, deadline=deadline):
                self._split(deadline)
                # The root setup installed what it needed; its downloaded
                # packages would stay on the guest's disk to the end.
                self._call(selected_guest_recipe().package_cache_clean_command())
                self._launch(deadline)
            self.timings['flow_seconds'] = time.monotonic() - started
            atomic_file.write_text(self.guest.work / 'account-install-timings.json', json.dumps(self.timings, indent=2)+'\n')

    def _split(self, deadline):
        # The protected test seam establishes an already-selected account host
        # without opening any login, so the sudo part is package-only here.
        self._call(MODE + 'account-v1')
        # A fresh host has no checkout record until its sudo setup writes it;
        # the launch below needs the record that setup wrote.
        self.saved_checkout = self._call('sudo cat ' + CHECKOUT_RECORD).stdout
        self._call('sudo rm ' + CHECKOUT_RECORD)
        before = self._broker_pid()
        plain = self._make()
        output = plain.stdout + plain.stderr
        require(plain.returncode != 0 and 'sudo make run-fast' in output and 'Building' not in output,
            'plain make run-fast did not stop before build when root work was due',
            'perform the shared root-work check first', 'make run-fast')
        absent = self._call('find '+ACCOUNT+'/root-helpers/spawner -name built-v2.json -print').stdout
        require(not absent and self._broker_pid() == before,
            'the root-due plain command built a native helper or launched a broker',
            'stop before all compilation and launch', 'make run-fast')
        compiled = json.loads(self._python(_COMPILE).stdout)
        atomic_file.write_text(self.guest.work / 'account-root-setup.json', json.dumps(compiled, indent=2)+'\n')
        print('[desktop] account root setup measurements: ' + json.dumps({
            'root_setup_seconds': compiled['command_seconds'],
            'native_compile_seconds': compiled['observed_compile_seconds'],
        }, sort_keys=True), flush=True)
        self.timings['root_setup_seconds'] = compiled['command_seconds']
        self.timings['native_compile_seconds'] = compiled['observed_compile_seconds']
        self.timings['compile_observation_interval_seconds'] = compiled['observation_interval_seconds']
        after = self._broker_pid()
        ready = self._account_state().get('ready')
        require(compiled['status'] == 0 and compiled['prompt_error'] is None and compiled['uids'] == [[1000]*4]
                and after == before and not ready,
            'the sudo package step failed its account compilation or launch check '
            f'(exit {compiled["status"]}, compiler UIDs {compiled["uids"]}, '
            f'broker PID {before} -> {after}, account ready {ready}); see account-root-setup.json',
            'compile fixed helpers after the full account drop and keep account setup package-only',
            'sudo make run-fast; journalctl -u seeddesk-login@seedtest.service')
        paths = self._call(selected_guest_recipe().package_queries.files('seeddesk-host-install')).stdout.splitlines()
        ownership = json.loads(self._python("import json,os\npaths="+repr(paths)+"\nprint(json.dumps([p for p in paths if os.path.isfile(p) and os.lstat(p).st_uid != 0]))", root=True).stdout)
        require(not ownership, 'the installed native package has account-owned files',
            'assemble and install the package as root', 'dpkg-query -L seeddesk-host-install')
        current = self._make(sudo=True)
        require(current.returncode != 0 and 'without sudo' in current.stdout + current.stderr
                and self._broker_pid() == before,
            'a current root package did not make the sudo command stop',
            'name the ordinary account command', 'sudo make run-fast')
        marker = self._call("python3 -I -B " + PROJECT + "/scripts/root_work_status.py --root " + PROJECT + " --json", check=False)
        require(marker.returncode == 0, 'the installed package was still reported due',
            'retain the source-keyed native build and refreshed host policy', 'make run-fast')

    def _launch(self, deadline):
        # The package-only step above already prepared a switched host. Launch
        # the retained build through the ordinary account command.
        self._activate_parallel(deadline)
        launched = self._make(evidence='account-run-launch', parallel=True)
        require(launched.returncode == 0,
            'plain make run-fast failed before the account broker started; see account-run-launch.json: '
            + (launched.stdout + launched.stderr)[-4096:],
            'repair account launch before waiting for readiness', 'make run-fast')
        state = await_condition(self._account_state,
            lambda value: value.get('ready') is True and value.get('pid', 0) > 1,
            boundary='the fixed PAM opener registering the account broker', seconds=deadline.remaining)
        evidence = json.loads(self._python("import json,os\nfrom pathlib import Path\np=Path('/proc/"+str(state['pid'])+"')\nprint(json.dumps({'uids':(p/'status').read_text().split('Uid:')[1].splitlines()[0].split(),'exe':os.readlink(p/'exe'),'cgroup':(p/'cgroup').read_text()}))", root=True).stdout)
        require(evidence['uids'] == ['1000']*4
                and evidence['exe'] == ACCOUNT+'/artifact/seeddesk'
                and state['scope'].removeprefix('/sys/fs/cgroup') in evidence['cgroup']
                and state.get('login') and state.get('leader', 0) > 1
                and state.get('build') == self.build,
            'plain make run-fast did not start the requested account build; see account-run-launch.json: '
            + (launched.stdout + launched.stderr)[-4096:],
            'install atomically as the account and verify the running broker', 'make run-fast')
        self.bridge.session_restarted()
        self.saved_marker = self._call('cat /usr/lib/seeddesk/spawner/protocol-v1').stdout
        self._python("from pathlib import Path\np=Path('/usr/lib/seeddesk/spawner/protocol-v1')\nt=p.with_name(p.name+'.new')\nt.write_text('1\\n'+('0'*64)+'\\n'); t.chmod(0o644); t.replace(p)", root=True)
        pending = json.loads(self._call("python3 -I -B " + PROJECT + "/scripts/root_work_status.py --root " + PROJECT + " --json").stdout.splitlines()[-1])
        deferred = self._make(sudo=True)
        require(pending['pending'] and not pending['due'] and deferred.returncode != 0
                and 'the next time you log out of SeedDesk' in deferred.stdout + deferred.stderr
                and 'Run sudo make' not in deferred.stdout + deferred.stderr,
            'a pending spawner upgrade asked for another root installation',
            'name the logout that activates the installed component',
            'cat /run/seeddesk/running-v1')
        # Pending fixed activation still permits the ordinary account command.
        self._activate_parallel(deadline)
        launched = self._make(evidence='account-run-pending-launch', parallel=True)
        require(launched.returncode == 0 and self._account_state().get('build') == self.build,
            'plain make run-fast did not retain the requested account build while activation was pending',
            'use the installed compatible runtime without another sudo', 'make run-fast')
        self._restore_marker()

    def _restore_checkout(self):
        if self.saved_checkout is not None:
            self._python("from pathlib import Path\np=Path("+repr(CHECKOUT_RECORD)+")\nif not p.exists():\n t=p.with_name(p.name+'.new'); t.write_text("+repr(self.saved_checkout)+"); t.chmod(0o644); t.replace(p)", root=True)
            self.saved_checkout = None

    def _restore_marker(self):
        if self.saved_marker is not None:
            self._python("from pathlib import Path\np=Path('/usr/lib/seeddesk/spawner/protocol-v1')\nt=p.with_name(p.name+'.new')\nt.write_text("+repr(self.saved_marker)+"); t.chmod(0o644); t.replace(p)", root=True)
            self.saved_marker = None

    def retire(self, *, deadline):
        with operation_scope(deadline, guest=self.guest):
            retire_account_console(self._call, deadline=deadline)
            self._call('sudo systemctl stop seeddesk-background-work.service')

    def restore(self, *, deadline):
        with operation_scope(deadline, guest=self.guest):
            self._restore_marker()
            self._restore_checkout()
            self._call('/opt/seeddesk/seeddeskctl-fault --withdraw-account-layout-fixture', check=False)
            self._call('sudo systemctl daemon-reload')
            if self.source_installed:
                self._call('test ! -d '+PROJECT+'-operational || { rm -rf '+PROJECT+'; mv '+PROJECT+'-operational '+PROJECT+'; }')
                self._call('sudo rm -rf /opt/seeddesk/account-install', check=False)
