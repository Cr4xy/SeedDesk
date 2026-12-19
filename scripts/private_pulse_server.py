#!/usr/bin/env python3
"""Cardless Pulse-protocol fixture isolated from login audio and system bus: parent execs the native
server (preserving held-exec credentials), and on PipeWire a caretaker owns, terminates, and reaps
the private core and policy processes after the parent exits.
"""
from __future__ import annotations

import json
import os
from pathlib import Path
import select
import shlex
import signal
import socket
import stat
import subprocess
import sys
import tempfile
import time


class ExecutableAbsent(FileNotFoundError):
    """No candidate exists; this alone permits an audio capability skip."""


class ExecutableBroken(RuntimeError):
    """An installed executable or its trusted discovery inputs are broken."""


def verified_path(candidates, *, owner=None, account_access=True,
                  label='private audio executable', absent='private audio needs one of'):
    """Standalone Python counterpart of crates/seeddesk-core/src/system_executables.rs (embedded
    alone by guests/Rust tests): only absence advances to the next candidate (unsafe preferred path
    aborts); account_access=False checks metadata without claiming execute access. In sealed user
    namespaces with unmapped root, kernel overflowuid is accepted for immutable files while writable
    modes remain rejected on every link, parent, and target.
    """
    system_owner = owner is None
    if system_owner:
        try:
            overflow = int(Path('/proc/sys/kernel/overflowuid').read_text())
            mapped = any(int(line.split()[0]) <= overflow < int(line.split()[0]) + int(line.split()[2])
                         for line in Path('/proc/self/uid_map').read_text().splitlines())
        except (OSError, ValueError, IndexError) as error:
            raise ExecutableBroken(f'{label} ownership cannot be determined: ' + str(error)) from error
        owner = 0 if mapped else overflow
    for candidate in candidates:
        current = Path('/')
        pending = [(part, False) for part in Path(candidate).parts[1:]]
        links = 0
        try:
            while pending:
                component, alias_target = pending.pop(0)
                if component == '.':
                    continue
                if component == '..':
                    current = current.parent
                    continue
                current /= component
                entry = current.lstat()
                immutable = entry.st_uid == owner or system_owner and entry.st_uid == 0
                if not immutable or (not stat.S_ISLNK(entry.st_mode) and entry.st_mode & 0o022):
                    raise ValueError(f'unsafe {label} path: ' + str(current))
                if stat.S_ISLNK(entry.st_mode):
                    links += 1
                    if links > 40:
                        raise ValueError(f'{label} has too many aliases')
                    target = Path(os.readlink(current))
                    current = Path('/') if target.is_absolute() else current.parent
                    pending = [(part, True) for part in (target.parts[1:] if target.is_absolute() else target.parts)] + pending
                elif pending and not stat.S_ISDIR(entry.st_mode):
                    raise ValueError(f'{label} parent is not a directory')
            if (not current.is_file() or not entry.st_mode & 0o111
                    or account_access and not os.access(current, os.X_OK)):
                raise ValueError(f'{label} is not executable: ' + str(current))
            return str(current)
        except FileNotFoundError as error:
            if alias_target:
                raise ExecutableBroken(f'{label} has a dangling alias: ' + str(candidate)) from error
            continue
    raise ExecutableAbsent(f'{absent}: ' + ', '.join(candidates))


def backend_executables(backend):
    """Shared by capability discovery and launch: only an absent protocol server raises
    FileNotFoundError; once present, missing or unsafe support binaries fail even during capability
    discovery.
    """
    if backend not in ('pulse', 'pipewire'):
        raise ValueError('unknown private audio backend')
    protocol = Path(verified_path(['/usr/bin/pulseaudio'] if backend == 'pulse'
                                  else ['/usr/bin/pipewire-pulse']))
    if backend == 'pulse':
        return (protocol,)
    try:
        return (Path(verified_path(['/usr/bin/pipewire'])), protocol,
                Path(verified_path(['/usr/bin/wireplumber'])),
                Path(verified_path(['/usr/bin/pw-dump'])))
    except ExecutableAbsent as error:
        raise ExecutableBroken('installed private PipeWire protocol server lacks required support: ' + str(error)) from error


def modules_from_arguments(arguments):
    modules = []
    iterator = iter(arguments)
    for argument in iterator:
        if argument in ('-L', '--load'):
            modules.append(next(iterator))
        elif argument.startswith('--load='):
            modules.append(argument.partition('=')[2])
        elif argument in ('-F', '--file'):
            for line in Path(next(iterator)).read_text().splitlines():
                if line.startswith('load-module '):
                    modules.append(line.removeprefix('load-module '))
                elif line and line != '.fail' and not line.startswith('#'):
                    raise ValueError('unsupported private Pulse startup command: ' + line)
    return modules


def pulse_configuration(modules, runtime):
    addresses, commands = [], []
    for module in modules:
        words = shlex.split(module)
        options = dict(word.split('=', 1) for word in words[1:])
        if words[0] == 'module-native-protocol-unix':
            addresses.append('unix:' + options.get('socket', str(runtime / 'pulse/native')))
        elif words[0] == 'module-native-protocol-tcp':
            addresses.append('tcp:' + options.get('listen', '127.0.0.1') + ':' + options['port'])
        else:
            if words[0] == 'module-pipe-source':
                # PipeWire quirk: node.driver=false stops mic capture from hijacking the playback
                # graph's dummy clock; resample.disable=true avoids pipe-tunnel resampling that
                # drifts synthetic tone pitch by >1 Hz (leaving no complete 1s clean window) when a
                # producer stays one period ahead.
                properties = options.get('source_properties', '')
                options['source_properties'] = properties + ' node.driver=false resample.disable=true'
            elif words[0] == 'module-virtual-source' and 'source_name' in options:
                # PipeWire's loopback prefixes its output node's name unless
                # the playback properties pin it. Preserve the shared fixture
                # contract, including the ordinary source's exact name.
                properties = options.get('source_properties', '')
                options['source_properties'] = properties + ' node.name=' + options['source_name']
            if words[0] in ('module-pipe-source', 'module-virtual-source'):
                module = ' '.join([words[0], *(key + '=' + json.dumps(value)
                                              for key, value in options.items())])
            commands.append({'cmd': 'load-module', 'args': module})
    return {
        'context.properties': {'core.daemon': False, 'support.dbus': False},
        'context.spa-libs': {'audio.convert.*': 'audioconvert/libspa-audioconvert',
                             'support.*': 'support/libspa-support'},
        'context.modules': [{'name': 'libpipewire-module-protocol-native'},
                            {'name': 'libpipewire-module-client-node'},
                            {'name': 'libpipewire-module-adapter'},
                            {'name': 'libpipewire-module-metadata'},
                            {'name': 'libpipewire-module-protocol-pulse'}],
        'pulse.properties': {'server.address': addresses or ['unix:' + str(runtime / 'pulse/native')],
                             'pulse.default.format': 'S16LE', 'pulse.default.position': ['FL', 'FR']},
        'pulse.cmd': commands,
    }


def configuration_text(value):
    def render(item):
        if isinstance(item, dict):
            return '{ ' + ' '.join(key + ' = ' + render(entry) for key, entry in item.items()) + ' }'
        if isinstance(item, list):
            return '[ ' + ' '.join(render(entry) for entry in item) + ' ]'
        return json.dumps(item)
    return '\n'.join(key + ' = ' + render(item) for key, item in value.items()) + '\n'


def publish_configuration(path, text):
    temporary = path.with_name('.' + path.name + '.pending')
    try:
        temporary.write_text(text)  # atomic-write: exempt staged sibling; os.replace publishes it whole
        os.replace(temporary, path)
    finally:
        temporary.unlink(missing_ok=True)


def fixture_facts(backend, version_text=''):
    """Facts of the launched provider (never host profile) in a small line format parsed by embedded
    Rust fixtures without a parser dependency; PipeWire names its linked library in server info.
    """
    if backend == 'pulse':
        return 'pulse\nempty\npulseaudio\n'
    if backend != 'pipewire':
        raise ValueError('fixture facts need a selected private audio backend')
    versions = [line.removeprefix('Linked with libpipewire ').strip()
                for line in version_text.splitlines()
                if line.startswith('Linked with libpipewire ')]
    if len(versions) != 1 or not versions[0] or len(versions[0]) > 128:
        raise ValueError('private PipeWire did not identify its linked version')
    return f'pipewire\nexact-zero\nPulseAudio (on PipeWire {versions[0]})\n'


def publish_fixture_facts(backend, pipewire=None):
    # Only callers asking for these facts need the version query. It is owned
    # by the existing startup process/custody and unchanged startup guard.
    destination = os.environ.get('SEEDDESK_PRIVATE_AUDIO_FACTS')
    if destination:
        version = (subprocess.check_output([pipewire, '--version'], text=True)
                   if backend == 'pipewire' else '')
        publish_configuration(Path(destination), fixture_facts(backend, version))


def core_configuration():
    return {
        'context.properties': {'core.daemon': True, 'core.name': 'pipewire-0',
                               'support.dbus': False, 'default.clock.rate': 48000},
        'context.spa-libs': {'audio.convert.*': 'audioconvert/libspa-audioconvert',
                             'support.*': 'support/libspa-support'},
        'context.modules': [{'name': 'libpipewire-module-' + name, **(
            {'args': {'access.socket': {'pipewire-0': 'unrestricted'}}} if name == 'access' else {})} for name in
            ('protocol-native', 'access', 'metadata', 'spa-device-factory', 'spa-node-factory',
             'client-node', 'client-device', 'adapter', 'link-factory', 'session-manager')],
        'context.objects': [{'factory': 'spa-node-factory', 'args': {
            'factory.name': 'support.node.driver', 'node.name': 'Dummy-Driver',
            'node.group': 'pipewire.dummy', 'priority.driver': 20000}}],
    }


def private_environment(directory, inherited):
    environment = {'PATH': '/usr/bin:/bin', 'LANG': 'C.UTF-8',
                   'HOME': str(directory / 'home'), 'XDG_CONFIG_HOME': str(directory / 'config'),
                   'XDG_STATE_HOME': str(directory / 'state'), 'XDG_CACHE_HOME': str(directory / 'cache'),
                   'XDG_RUNTIME_DIR': str(directory / 'run'), 'PIPEWIRE_RUNTIME_DIR': str(directory / 'run'),
                   'PIPEWIRE_REMOTE': 'pipewire-0', 'PIPEWIRE_CONFIG_DIR': str(directory / 'config/pipewire'),
                   'WIREPLUMBER_CONFIG_DIR': str(directory / 'config/wireplumber')}
    # Only the caretaker may announce readiness. Native children can notify
    # before Pulse modules have become visible, and must never reach this socket.
    return environment


def client_configuration(runtime):
    """The same isolated native client context for policy and observation."""
    context = pulse_configuration([], runtime)
    context.pop('pulse.properties')
    context.pop('pulse.cmd')
    context['context.modules'] = [module for module in context['context.modules']
                                  if module['name'] != 'libpipewire-module-protocol-pulse']
    return context


def configure_policy(directory, wireplumber, *, vendor=Path('/usr/share/wireplumber')):
    configuration = directory / 'config/wireplumber'
    configuration.mkdir(parents=True)
    # Copy only the installed vendor configuration; never /etc or the user's
    # overrides. The two supported configuration generations are discovered.
    version = subprocess.check_output([wireplumber, '--version'], text=True)
    import shutil
    if 'libwireplumber 0.4.' in version:
        for name in ('main.lua.d', 'policy.lua.d'):
            source, target = vendor / name, configuration / name
            if source.is_dir():
                shutil.copytree(source, target)
            else:
                shutil.copyfile(source, target)
        context = client_configuration(directory / 'run')
        context['context.modules'].extend({'name': 'libpipewire-module-' + name}
                                          for name in ('client-device', 'session-manager', 'spa-node-factory'))
        context['context.properties']['wireplumber.script-engine'] = 'lua-scripting'
        context['wireplumber.components'] = [
            {'name': 'libwireplumber-module-lua-scripting', 'type': 'module'},
            {'name': 'main.lua', 'type': 'config/lua'}, {'name': 'policy.lua', 'type': 'config/lua'}]
        publish_configuration(configuration / 'wireplumber.conf', configuration_text(context))
        publish_configuration(configuration / 'main.lua.d/89-private.lua',
            'alsa_monitor.enabled = false\nv4l2_monitor.enabled = false\nlibcamera_monitor.enabled = false\n'
            'default_access.properties["enable-flatpak-portal"] = false\n')
    else:
        shutil.copyfile(vendor / 'wireplumber.conf', configuration / 'wireplumber.conf')
        fragments = configuration / 'wireplumber.conf.d'
        fragments.mkdir()
        publish_configuration(fragments / '99-private.conf', configuration_text({
            'context.properties': {'support.dbus': False},
            'override.context.modules': [{'name': 'libpipewire-module-' + name} for name in
                ('protocol-native', 'client-node', 'client-device', 'adapter', 'metadata',
                 'session-manager', 'spa-node-factory')],
            'wireplumber.profiles': {'main': {
            'monitor.alsa': 'disabled', 'monitor.alsa-midi': 'disabled', 'monitor.bluez': 'disabled',
            'monitor.bluez-midi': 'disabled', 'monitor.v4l2': 'disabled', 'monitor.libcamera': 'disabled',
            'support.dbus': 'disabled', 'support.portal-permissionstore': 'disabled',
            'support.reserve-device': 'disabled', 'support.logind': 'disabled'}}}))


def retire(children):
    for child in reversed(children):
        if child.poll() is None:
            try:
                child.terminate()
            except ProcessLookupError:
                pass
    for child in reversed(children):
        try:
            child.wait(timeout=10)
        except subprocess.TimeoutExpired:
            child.kill()
            child.wait()


def required_sources(modules):
    sources = set()
    for module in modules:
        words = shlex.split(module)
        options = dict(word.split('=', 1) for word in words[1:])
        if 'source_name' in options:
            sources.add(options['source_name'])
        if 'sink_name' in options:
            sources.add(options['sink_name'] + '.monitor')
    return sources


def sources_ready(pactl, endpoint, environment, expected):
    result = subprocess.run([pactl, '--format=json', 'list', 'sources'],
                            env={**environment, 'PULSE_SERVER': endpoint},
                            capture_output=True, text=True, timeout=5)
    if result.returncode != 0:
        return False
    sources = json.loads(result.stdout)
    return expected <= {source['name'] for source in sources}


def default_metadata_ready(pw_dump, environment):
    """Poll WirePlumber readiness via a read-only pw-dump snapshot without mutating test state:
    Pulse can enumerate sources before WirePlumber publishes the default metadata that
    set-default-sink/source needs.
    """
    result = subprocess.run([pw_dump, '-N', '-r', 'pipewire-0', 'default'],
                            env=environment, capture_output=True, text=True, timeout=5)
    if result.returncode != 0:
        return False
    # pw-dump emits no JSON at all when its selector matches no object yet.
    if not result.stdout.strip():
        return False
    objects = json.loads(result.stdout)
    if not isinstance(objects, list) or any(not isinstance(item, dict) for item in objects):
        raise ValueError('private PipeWire metadata snapshot is not an object list')
    return any(item.get('type') == 'PipeWire:Interface:Metadata'
               and isinstance(item.get('props'), dict)
               and item['props'].get('metadata.name') == 'default' for item in objects)


def notify_ready(address):
    if address:
        # systemd's abstract notification addresses use @ in the environment.
        with socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM) as notification:
            notification.connect('\0' + address[1:] if address.startswith('@') else address)
            notification.send(b'READY=1')


def caretaker(parent_fd, ready_fd, directory, environment, pipewire, wireplumber,
              endpoint, pactl, pw_dump, expected, notification):
    children = []
    def stop(_signal, _frame):
        raise InterruptedError('private audio custody ended')
    signal.signal(signal.SIGTERM, stop)
    signal.signal(signal.SIGINT, stop)
    try:
        children.append(subprocess.Popen([pipewire, '-c', 'private-core.conf'], env=environment))
        end = time.monotonic() + 90
        while not (directory / 'run/pipewire-0').exists():
            if children[0].poll() is not None or select.select([parent_fd], [], [], .02)[0]:
                raise RuntimeError('private PipeWire core ended during startup')
            if time.monotonic() > end:
                raise TimeoutError('private PipeWire core never listened')
        children.append(subprocess.Popen([wireplumber], env=environment))
        os.write(ready_fd, b'R')
        os.close(ready_fd)
        while not select.select([parent_fd], [], [], .02)[0]:
            if any(child.poll() is not None for child in children):
                raise RuntimeError('private PipeWire support ended during startup')
            try:
                ready = (sources_ready(pactl, endpoint, environment, expected)
                         and default_metadata_ready(pw_dump, environment))
            except subprocess.TimeoutExpired:
                ready = False
            if ready:
                notify_ready(notification)
                break
            if time.monotonic() > end:
                raise TimeoutError('private Pulse protocol server never supplied its sources and default-device metadata')
        while not select.select([parent_fd], [], [], .1)[0]:
            if any(child.poll() is not None for child in children):
                # Ending any support process ends the exact native server;
                # stale PID reuse is impossible while its pidfd stays held.
                break
    finally:
        # This applies to exceptions and signals as well as a support child
        # dying. The pidfd pins the native peer through the parent's exec.
        signal.signal(signal.SIGTERM, signal.SIG_IGN)
        signal.signal(signal.SIGINT, signal.SIG_IGN)
        try:
            try:
                signal.pidfd_send_signal(parent_fd, signal.SIGTERM)
            except ProcessLookupError:
                pass
        finally:
            try:
                retire(children)
            finally:
                os.close(parent_fd)
                import shutil
                shutil.rmtree(directory, ignore_errors=True)


def supervise(arguments):
    """Set PR_SET_CHILD_SUBREAPER to reap descendants when no external owner exists; held-exec
    fixtures omit this so the native peer keeps the admitted PID (their existing owner provides
    subreaper custody).
    """
    import ctypes
    library = ctypes.CDLL(None, use_errno=True)
    if library.prctl(36, 1, 0, 0, 0) != 0:  # PR_SET_CHILD_SUBREAPER
        raise OSError(ctypes.get_errno(), 'cannot own private audio descendants')
    previous = signal.pthread_sigmask(signal.SIG_BLOCK, {signal.SIGTERM, signal.SIGINT})
    child = os.fork()
    if child == 0:
        signal.pthread_sigmask(signal.SIG_SETMASK, previous)
        main(arguments)
        os._exit(125)
    child_fd = os.pidfd_open(child)
    def stop(_signal, _frame):
        try:
            signal.pidfd_send_signal(child_fd, signal.SIGTERM)
        except ProcessLookupError:
            pass
    signal.signal(signal.SIGTERM, stop)
    signal.signal(signal.SIGINT, stop)
    signal.pthread_sigmask(signal.SIG_SETMASK, previous)
    result = 125
    while True:
        try:
            pid, status = os.waitpid(-1, 0)
        except ChildProcessError:
            break
        if pid == child:
            result = os.waitstatus_to_exitcode(status)
    os.close(child_fd)
    raise SystemExit(max(0, result) if result >= 0 else 128 - result)


def main(arguments):
    backend = 'auto'
    if arguments and arguments[0].startswith('--backend='):
        backend = arguments.pop(0).partition('=')[2]
    if backend not in ('auto', 'pulse', 'pipewire'):
        raise ValueError('unknown private audio backend')
    modules = modules_from_arguments(arguments)
    for module in modules:
        words = shlex.split(module)
        if words[0] == 'module-pipe-source':
            options = dict(word.split('=', 1) for word in words[1:])
            path = Path(options['file'])
            if path.exists() and not stat.S_ISFIFO(path.lstat().st_mode):
                raise ValueError('private audio pipe source is not a FIFO')
    if backend != 'pipewire':
        try:
            pulse, = backend_executables('pulse')
        except FileNotFoundError:
            if backend == 'pulse':
                raise
        else:
            publish_fixture_facts('pulse')
            os.execv(pulse, [pulse, *arguments])
    pipewire, pulse, wireplumber, pw_dump = backend_executables('pipewire')
    publish_fixture_facts('pipewire', pipewire)
    pactl = verified_path(['/usr/bin/pactl'])
    # PipeWire's complete runtime and policy state are private even if the
    # caller exposes a Pulse socket in the disposable guest's login directory.
    directory = Path(tempfile.mkdtemp(prefix='sd-pw-'))
    environment = private_environment(directory, os.environ)
    for name in ('home', 'state', 'cache', 'run', 'config/pipewire'):
        (directory / name).mkdir(parents=True, exist_ok=True)
    try:
        configure_policy(directory, wireplumber)
        configuration = directory / 'config/pipewire'
        publish_configuration(configuration / 'private-core.conf', configuration_text(core_configuration()))
        publish_configuration(configuration / 'client.conf',
                              configuration_text(client_configuration(directory / 'run')))
        runtime = Path(os.environ.get('XDG_RUNTIME_DIR', str(directory / 'run')))
        pulse_config = pulse_configuration(modules, runtime)
        publish_configuration(configuration / 'private-pulse.conf', configuration_text(pulse_config))
    except BaseException:
        import shutil
        shutil.rmtree(directory, ignore_errors=True)
        raise
    parent_fd = os.pidfd_open(os.getpid())
    read_fd, ready_fd = os.pipe()
    child = os.fork()
    if child == 0:
        os.close(read_fd)
        try:
            caretaker(parent_fd, ready_fd, directory, environment, pipewire, wireplumber,
                      pulse_config['pulse.properties']['server.address'][0], pactl,
                      pw_dump, required_sources(modules), os.environ.get('NOTIFY_SOCKET'))
        finally:
            os._exit(0)
    os.close(parent_fd)
    os.close(ready_fd)
    try:
        if os.read(read_fd, 1) != b'R':
            raise RuntimeError('private PipeWire support failed to start')
        os.close(read_fd)
        os.execve(pulse, [pulse, '-c', 'private-pulse.conf'], environment)
    except BaseException:
        os.kill(child, signal.SIGTERM)
        os.waitpid(child, 0)
        raise


if __name__ == '__main__':
    arguments = sys.argv[1:]
    if arguments and arguments[0] == '--supervise':
        supervise(arguments[1:])
    else:
        main(arguments)
