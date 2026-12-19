import array
import json
import math
import os
from pathlib import Path
import select
import shlex
import signal
import socket
import struct
import subprocess
import tempfile
import time  # the probe's clock, which a test runs ahead to show nothing here reads it
from types import SimpleNamespace
import unittest
from unittest import mock

import audio_tone
import atomic_file
import private_pulse_server as server


def exercise_backend(backend, *, supervised=False):
    from audio_fixture_custody import AudioFixtureCustody, AudioProcessTree
    with tempfile.TemporaryDirectory(prefix='sd-audio-probe-') as temporary, AudioFixtureCustody() as custody:
        root = Path(temporary)
        runtime = root / 'runtime'
        runtime.mkdir()
        errors = custody.enter_context((root / 'server.log').open('w+b'))  # atomic-write: exempt a live log appended to by native audio children
        tree = AudioProcessTree(errors)
        custody.callback(tree.close)
        tones = audio_tone.ToneFeeders(root, (("microphone.fifo", 440), ("playback.fifo", 880)))
        custody.callback(tones.stop)
        endpoint = root / 'native'
        notifications = custody.enter_context(socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM))
        notification_path = root / 'notify'
        notifications.bind(str(notification_path))
        environment = {'PATH': '/usr/bin:/bin', 'HOME': str(root), 'XDG_RUNTIME_DIR': str(runtime),
                       'LC_ALL': 'C', 'NOTIFY_SOCKET': str(notification_path)}
        tree.start(['/usr/bin/python3', str(Path(server.__file__)),
                    *(['--supervise'] if supervised else []), '--backend=' + backend,
                    '-n', '--daemonize=no', '--use-pid-file=no', '--exit-idle-time=-1',
                    '-L', 'module-native-protocol-unix socket=' + str(endpoint) + ' auth-anonymous=1',
                    '-L', 'module-null-sink sink_name=fixture sink_properties=device.description=Fixture',
                    '-L', 'module-virtual-source source_name=fixture_virtual master=fixture.monitor',
                    '-L', 'module-pipe-source source_name=fixture_mic file=' + str(root / 'microphone.fifo') + ' format=s16le rate=48000 channels=2',
                    '-L', 'module-pipe-source source_name=fixture_playback file=' + str(root / 'playback.fifo') + ' format=s16le rate=48000 channels=2',
                    '-L', 'module-loopback source=fixture_playback sink=fixture latency_msec=200 adjust_time=0'],
                   environment=environment)
        client = {**environment, 'PULSE_SERVER': 'unix:' + str(endpoint)}
        observed = select.select([notifications, tree.handle], [], [], 90)[0]
        if notifications not in observed:
            errors.seek(0)
            raise AssertionError('private server never announced readiness: ' + errors.read().decode())
        if notifications.recv(4096) != b'READY=1':
            raise AssertionError('private server sent an unexpected readiness notification')

        def pactl(*arguments):
            return subprocess.run(['/usr/bin/pactl', *arguments], env=client,
                                  capture_output=True, text=True, timeout=10, check=True).stdout
        sources = json.loads(pactl('--format=json', 'list', 'sources'))
        if not {'fixture.monitor', 'fixture_mic', 'fixture_playback', 'fixture_virtual'} <= {source['name'] for source in sources}:
            raise AssertionError('READY=1 preceded the configured fixture sources: ' + repr(sources))
        sinks = json.loads(pactl('--format=json', 'list', 'sinks'))
        if not any(sink['name'] == 'fixture' for sink in sinks):
            raise AssertionError('the ready server lacks its fixture sink')
        tones.start()
        modules = json.loads(pactl('--format=json', 'list', 'modules'))
        if not all(any(module['name'] == expected for module in modules) for expected in
                   ('module-pipe-source', 'module-null-sink', 'module-loopback')):
            raise AssertionError('private server did not retain the shared fixture modules')
        index = pactl('load-module', 'module-virtual-source', 'source_name=fixture_dynamic',
                      'master=fixture.monitor').strip()
        pactl('unload-module', index)
        # Observe the actual PCM routed by the same pipe/loopback path used by
        # both fixtures, rather than treating module-loading success as audio.
        for source, frequency in (('fixture_mic', 440), ('fixture.monitor', 880)):
            capture = subprocess.Popen(['/usr/bin/parec', '--raw', '--format=s16le', '--rate=48000',
                                        '--channels=2', '--device=' + source], env=client,
                                       stdout=subprocess.PIPE, stderr=errors)
            try:
                # Native audio graphs can emit startup silence before links flow, so read complete
                # windows until the tone arrives.
                # Intentionally unbounded by wall-clock time: process/capture exits end it
                # immediately, and a silent live graph hang is caught by the job bound.
                level = 0
                while level < 9000:
                    data = bytearray()
                    while len(data) < 48000 * 4:
                        ready = select.select([capture.stdout, tree.handle], [], [])[0]
                        ended = [child.poll() for child in tones.children]
                        if tree.handle in ready or any(code is not None for code in ended):
                            errors.seek(0)
                            raise AssertionError(f'private {source} had no {frequency} Hz tone: {level}; '
                                f'partial PCM bytes={len(data)}; producers={ended}; '
                                f'server tree ended={tree.handle in ready}; log={errors.read().decode()}')
                        if capture.stdout not in ready:
                            continue
                        block = os.read(capture.stdout.fileno(), 48000 * 4 - len(data))
                        if not block:
                            errors.seek(0)
                            raise AssertionError('private PCM capture ended at ' + source + ': ' + errors.read().decode())
                        data.extend(block)
                    samples = array.array('h', data)[::2]
                    if os.sys.byteorder != 'little':
                        samples.byteswap()
                    phase = 2 * math.pi * frequency / 48000
                    level = 2 * abs(sum(sample * complex(math.cos(phase * i), math.sin(phase * i))
                                        for i, sample in enumerate(samples))) / len(samples)
            finally:
                capture.terminate()
                try:
                    capture.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    capture.kill()
                    capture.wait()
                capture.stdout.close()

        if supervised:
            signal.pidfd_send_signal(tree.handle, signal.SIGTERM)
            if not select.select([tree.handle], [], [], 10)[0]:
                raise AssertionError('private supervisor did not reap its native audio children')
            tree.close()
            if tree.result['reaped'] != [tree.pid]:
                raise AssertionError('private supervisor left descendants to its outer owner: ' + repr(tree.result))


class PrivateAudioConfiguration(unittest.TestCase):
    def test_fixture_facts_keep_empty_and_exact_zero_expectations_distinct(self):
        self.assertEqual(server.fixture_facts('pulse'), 'pulse\nempty\npulseaudio\n')
        self.assertEqual(server.fixture_facts('pipewire',
            'pipewire\nCompiled with libpipewire 1.6.8\nLinked with libpipewire 1.6.9\n'),
            'pipewire\nexact-zero\nPulseAudio (on PipeWire 1.6.9)\n')
        for version in ('', 'Linked with libpipewire \n',
                        'Linked with libpipewire 1.6.9\nLinked with libpipewire 1.6.8\n'):
            with self.assertRaisesRegex(ValueError, 'linked version'):
                server.fixture_facts('pipewire', version)
        with self.assertRaisesRegex(ValueError, 'selected private audio backend'):
            server.fixture_facts('auto')

    def test_fixture_facts_are_published_only_for_the_provider_actually_selected(self):
        class Selected(Exception):
            pass
        for installed, expected in ((True, 'pulse'), (False, 'pipewire')):
            def discover(backend):
                if backend == 'pulse':
                    if not installed:
                        raise server.ExecutableAbsent('no PulseAudio')
                    return (Path('/fixture/pulseaudio'),)
                return (Path('/fixture/pipewire'), Path('/fixture/pipewire-pulse'),
                        Path('/fixture/wireplumber'), Path('/fixture/pw-dump'))
            with mock.patch.object(server, 'backend_executables', side_effect=discover), \
                    mock.patch.object(server, 'publish_fixture_facts', side_effect=Selected) as publish:
                with self.assertRaises(Selected):
                    server.main([])
                self.assertEqual(publish.call_args.args[0], expected)
                if expected == 'pipewire':
                    self.assertEqual(publish.call_args.args[1], Path('/fixture/pipewire'))

    def test_embedded_fixture_contract_is_published_whole_without_changing_readiness(self):
        with tempfile.TemporaryDirectory() as temporary:
            facts = Path(temporary) / 'facts'
            with mock.patch.dict(os.environ, {'SEEDDESK_PRIVATE_AUDIO_FACTS': str(facts)}), \
                    mock.patch.object(server.subprocess, 'check_output',
                                      return_value='Linked with libpipewire 1.6.9\n') as version:
                server.publish_fixture_facts('pulse')
                version.assert_not_called()
                self.assertEqual(facts.read_text(), server.fixture_facts('pulse'))
                server.publish_fixture_facts('pipewire', Path('/fixture/pipewire'))
                self.assertEqual(facts.read_text(),
                                 server.fixture_facts('pipewire', 'Linked with libpipewire 1.6.9\n'))
                version.assert_called_once_with([Path('/fixture/pipewire'), '--version'], text=True)
            self.assertEqual(list(Path(temporary).iterdir()), [facts])

    def test_fifo_sources_use_the_private_cores_single_clock_and_pass_samples_unresampled(self):
        modules = [
            'module-pipe-source source_name=mic file=/fixture/mic rate=48000',
            'module-pipe-source source_name=playback file=/fixture/playback '
            'source_properties="device.description=Playback"',
        ]
        configuration = server.pulse_configuration(modules, Path('/fixture/runtime'))
        for original, command in zip(modules, configuration['pulse.cmd']):
            before = dict(word.split('=', 1) for word in shlex.split(original)[1:])
            after = dict(word.split('=', 1) for word in shlex.split(command['args'])[1:])
            self.assertEqual(command['cmd'], 'load-module')
            self.assertEqual(shlex.split(after.pop('source_properties'))[-2:],
                             ['node.driver=false', 'resample.disable=true'])
            before.pop('source_properties', None)
            self.assertEqual(after, before)
        self.assertIn('device.description=Playback', configuration['pulse.cmd'][1]['args'])

    def test_native_endpoints_and_module_options_are_preserved(self):
        modules = server.modules_from_arguments([
            '-n', '--daemonize=no', '-L', 'module-native-protocol-unix socket=/fixture/native',
            '--load=module-null-sink sink_name=fixture sink_properties="device.description=First_Output"',
            '-L', 'module-native-protocol-tcp listen=127.22.33.44 port=5555 auth-anonymous=1'])
        configuration = server.pulse_configuration(modules, Path('/fixture/runtime'))
        self.assertEqual(configuration['pulse.properties']['server.address'],
                         ['unix:/fixture/native', 'tcp:127.22.33.44:5555'])
        self.assertEqual(configuration['pulse.cmd'], [{'cmd': 'load-module', 'args': modules[1]}])
        self.assertFalse(configuration['context.properties']['support.dbus'])
        json.dumps(configuration)

    def test_virtual_sources_keep_the_declared_name_and_existing_properties(self):
        original = ('module-virtual-source source_name=fixture_mic master=fixture.monitor '
                    'source_properties="device.description=Microphone"')
        command, = server.pulse_configuration([original], Path('/fixture/run'))['pulse.cmd']
        options = dict(word.split('=', 1) for word in shlex.split(command['args'])[1:])
        self.assertEqual(options.pop('source_properties'),
                         'device.description=Microphone node.name=fixture_mic')
        self.assertEqual(options, {'source_name': 'fixture_mic', 'master': 'fixture.monitor'})

    def test_private_configuration_never_inherits_session_addresses(self):
        environment = server.private_environment(Path('/fixture'), {
            'DBUS_SESSION_BUS_ADDRESS': 'unix:/live/bus', 'DBUS_SYSTEM_BUS_ADDRESS': 'unix:/live/system',
            'PIPEWIRE_REMOTE': 'live-server', 'PULSE_SERVER': 'unix:/live/pulse',
            'HOME': '/live/home', 'XDG_RUNTIME_DIR': '/run/user/1000', 'NOTIFY_SOCKET': '/live/notify'})
        self.assertEqual(environment['PIPEWIRE_REMOTE'], 'pipewire-0')
        self.assertEqual(environment['XDG_RUNTIME_DIR'], '/fixture/run')
        self.assertNotIn('PULSE_SERVER', environment)
        self.assertNotIn('DBUS_SESSION_BUS_ADDRESS', environment)
        self.assertNotIn('DBUS_SYSTEM_BUS_ADDRESS', environment)
        self.assertNotIn('NOTIFY_SOCKET', environment)
        self.assertNotIn('/live', json.dumps(environment))
        self.assertTrue(server.core_configuration()['context.properties']['core.daemon'])

    def test_observation_client_has_a_private_context_without_a_pulse_listener(self):
        configuration = server.client_configuration(Path('/fixture/run'))
        self.assertFalse(configuration['context.properties']['core.daemon'])
        self.assertFalse(configuration['context.properties']['support.dbus'])
        modules = [module['name'] for module in configuration['context.modules']]
        self.assertIn('libpipewire-module-protocol-native', modules)
        self.assertIn('libpipewire-module-metadata', modules)
        self.assertNotIn('libpipewire-module-protocol-pulse', modules)
        self.assertNotIn('pulse.properties', configuration)
        self.assertNotIn('pulse.cmd', configuration)

    def test_alias_discovery_preserves_order_and_refuses_unsafe_first_entry(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            # The trust policy's owner is injected; this fixture works as root
            # or a desktop account and never looks at the host's package state.
            program = root / 'program'
            atomic_file.write_text(program, 'fixture')
            program.chmod(0o755)
            alias = root / 'alias'
            alias.symlink_to('program')
            # /tmp has intentionally mutable parents, so place discovery's
            # fixture root behind an injected metadata policy in this test.
            real = Path.lstat
            def metadata(path):
                entry = real(path)
                return SimpleNamespace(st_uid=os.getuid(), st_mode=entry.st_mode & ~0o022)
            with mock.patch.object(Path, 'lstat', metadata):
                self.assertEqual(server.verified_path([str(root / 'absent'), str(alias)], owner=os.getuid()),
                                 str(program))
            program.chmod(0o777)
            with self.assertRaisesRegex(ValueError, 'unsafe private audio executable path'):
                server.verified_path([str(alias), '/usr/bin/true'], owner=os.getuid())

    def test_pcm_is_stereo_and_preserves_distinct_fixture_frequencies(self):
        for frequency in (440, 880):
            samples = list(struct.iter_unpack('<hh', audio_tone.pcm(frequency)))
            self.assertEqual(len(samples), 4800)
            self.assertTrue(all(left == right for left, right in samples))
            self.assertGreaterEqual(max(left for left, _ in samples), 16380)
            self.assertLessEqual(min(left for left, _ in samples), -16380)
            rising = sum(previous[0] <= 0 < current[0] for previous, current in zip(samples, samples[1:]))
            self.assertEqual(rising, frequency // 10)

    def test_a_delayed_pcm_producer_cannot_flood_the_server_to_catch_up(self):
        instant = 0.0
        emitted = []
        packets = []

        def now():
            return instant

        def wait(delay):
            nonlocal instant
            self.assertGreater(delay, 0)
            instant += delay

        def write(descriptor, samples):
            nonlocal instant
            self.assertEqual(descriptor, 17)
            self.assertEqual(len(samples), 4800 * 4)
            if len(emitted) == 10:
                raise StopIteration
            emitted.append(instant)
            packets.append(bytes(samples))
            if len(emitted) == 2:
                instant += .8  # A blocked write crosses several device periods.
            return len(samples)

        with self.assertRaises(StopIteration):
            audio_tone.clocked_pcm(17, 880, now=now, wait=wait, write=write)
        self.assertEqual(len(emitted), 10)
        self.assertEqual(b''.join(packets), audio_tone.pcm(880) * 10)
        for actual, expected in zip(emitted, [0, 0, *(.8 + .1 * i for i in range(8))]):
            self.assertAlmostEqual(actual, expected)

    def test_pcm_partial_and_interrupted_writes_preserve_every_sample(self):
        written = bytearray()
        calls = 0
        def write(_descriptor, samples):
            nonlocal calls
            calls += 1
            if calls == 2:
                raise InterruptedError
            if len(written) == 4800 * 4:
                raise StopIteration
            count = min(137, len(samples))
            written.extend(samples[:count])
            return count
        with self.assertRaises(StopIteration):
            audio_tone.clocked_pcm(17, 440, now=lambda: 0, wait=lambda _delay: None, write=write)
        self.assertEqual(written, audio_tone.pcm(440))

    def test_readiness_requires_each_configured_source_and_monitor(self):
        expected = server.required_sources([
            'module-null-sink sink_name=fixture', 'module-pipe-source source_name=mic file=/fixture/fifo'])
        self.assertEqual(expected, {'fixture.monitor', 'mic'})
        for names, ready in (([], False), (['fixture.monitor'], False), (['mic'], False),
                             (['fixture.monitor', 'mic'], True)):
            result = subprocess.CompletedProcess([], 0, json.dumps([{'name': name} for name in names]), '')
            with mock.patch.object(server.subprocess, 'run', return_value=result) as run:
                self.assertEqual(server.sources_ready('/fixture/pactl', 'unix:/fixture/native', {}, expected), ready)
                self.assertEqual(run.call_args.kwargs['env']['PULSE_SERVER'], 'unix:/fixture/native')

    def test_backend_discovery_skips_only_an_absent_protocol_executable(self):
        for backend, protocol in (('pulse', '/usr/bin/pulseaudio'), ('pipewire', '/usr/bin/pipewire-pulse')):
            with mock.patch.object(server, 'verified_path', side_effect=server.ExecutableAbsent) as discover:
                with self.assertRaises(FileNotFoundError):
                    server.backend_executables(backend)
                discover.assert_called_once_with([protocol])
            with mock.patch.object(server, 'verified_path', side_effect=lambda candidates: candidates[0]):
                expected = ((Path(protocol),) if backend == 'pulse' else
                            (Path('/usr/bin/pipewire'), Path(protocol), Path('/usr/bin/wireplumber'),
                             Path('/usr/bin/pw-dump')))
                self.assertEqual(server.backend_executables(backend), expected)
            with mock.patch.object(server, 'verified_path', side_effect=ValueError('unsafe executable')):
                with self.assertRaisesRegex(ValueError, 'unsafe executable'):
                    server.backend_executables(backend)
        with mock.patch.object(server, 'verified_path', side_effect=['/fixture/pipewire-pulse', server.ExecutableAbsent]):
            with self.assertRaisesRegex(RuntimeError, 'lacks required support'):
                server.backend_executables('pipewire')

    def test_default_metadata_readiness_is_read_only_on_the_private_core(self):
        environment = server.private_environment(Path('/fixture'), {})
        metadata = {'type': 'PipeWire:Interface:Metadata', 'props': {'metadata.name': 'default'}}
        for objects, ready in (([], False), ([metadata], True),
                               ([{**metadata, 'props': {'metadata.name': 'settings'}}], False),
                               ([{**metadata, 'type': 'PipeWire:Interface:Node'}], False)):
            result = subprocess.CompletedProcess([], 0, json.dumps(objects), '')
            with mock.patch.object(server.subprocess, 'run', return_value=result) as run:
                self.assertEqual(server.default_metadata_ready('/fixture/pw-dump', environment), ready)
                run.assert_called_once_with(['/fixture/pw-dump', '-N', '-r', 'pipewire-0', 'default'],
                    env=environment, capture_output=True, text=True, timeout=5)
        with mock.patch.object(server.subprocess, 'run',
                               return_value=subprocess.CompletedProcess([], 1, '', 'not yet connected')):
            self.assertFalse(server.default_metadata_ready('/fixture/pw-dump', environment))
        with mock.patch.object(server.subprocess, 'run',
                               return_value=subprocess.CompletedProcess([], 0, '', '')):
            self.assertFalse(server.default_metadata_ready('/fixture/pw-dump', environment))
        for malformed in ('not JSON', '{}', '[1]'):
            with mock.patch.object(server.subprocess, 'run',
                                   return_value=subprocess.CompletedProcess([], 0, malformed, '')):
                with self.assertRaises(ValueError):
                    server.default_metadata_ready('/fixture/pw-dump', environment)

    def test_missing_or_unusable_metadata_observer_is_broken_support_not_a_skip(self):
        import test_capability_probes as probes
        declaration = {'kind': 'private-pulse-server', 'backend': 'pipewire'}
        for failure in (server.ExecutableAbsent('missing pw-dump'), ValueError('unusable pw-dump')):
            def discover(candidates):
                if candidates == ['/usr/bin/pw-dump']:
                    raise failure
                return candidates[0]
            with mock.patch.object(server, 'verified_path', side_effect=discover) as discover_path:
                answer = probes.read(declaration)
                self.assertIn('broken', answer)
                self.assertIn('pw-dump', answer['broken'])
                self.assertEqual(discover_path.call_args.args[0], ['/usr/bin/pw-dump'])

    def _caretaker_root(self, temporary):
        root = Path(temporary)
        (root / 'run').mkdir()
        (root / 'run/pipewire-0').touch()
        return root

    def _run_caretaker(self, root, notify='/fixture/notify'):
        server.caretaker(17, 18, root, {}, '/fixture/pipewire', '/fixture/wireplumber',
                         'unix:/fixture/native', '/fixture/pactl', '/fixture/pw-dump', {'mic'}, notify)

    def _assert_caretaker_waits_for(self, gated_probe, ready_probe):
        children = [mock.Mock(), mock.Mock()]
        for child in children:
            child.poll.return_value = None
        with tempfile.TemporaryDirectory() as temporary, \
                mock.patch.object(server.signal, 'signal'), \
                mock.patch.object(server.signal, 'pidfd_send_signal'), \
                mock.patch.object(server.subprocess, 'Popen', side_effect=children), \
                mock.patch.object(server.os, 'write'), mock.patch.object(server.os, 'close'), \
                mock.patch.object(server.select, 'select', side_effect=[([], [], []), ([], [], []), ([17], [], [])]), \
                mock.patch.object(server, 'notify_ready') as notify, \
                mock.patch.object(server, ready_probe, return_value=True), \
                mock.patch.object(server, gated_probe) as gated:
            def probe(*_args):
                notify.assert_not_called()
                return gated.call_count == 2
            gated.side_effect = probe
            self._run_caretaker(self._caretaker_root(temporary))
            self.assertEqual(gated.call_count, 2)
            notify.assert_called_once_with('/fixture/notify')

    def test_caretaker_announces_readiness_only_after_the_sources_exist(self):
        self._assert_caretaker_waits_for('sources_ready', 'default_metadata_ready')

    def test_listening_sources_do_not_announce_readiness_before_default_metadata(self):
        self._assert_caretaker_waits_for('default_metadata_ready', 'sources_ready')

    def test_policy_generations_use_only_the_injected_vendor_tree(self):
        for version in ('0.4.17', '0.5.17'):
            with self.subTest(version), tempfile.TemporaryDirectory() as temporary:
                root = Path(temporary)
                vendor = root / 'vendor'
                vendor.mkdir()
                for name in ('main.lua.d', 'policy.lua.d'):
                    (vendor / name).mkdir()
                    atomic_file.write_text(vendor / name / '10-fixture.lua', 'fixture_policy = true\n')
                atomic_file.write_text(vendor / 'wireplumber.conf', '# vendor policy\n')
                with mock.patch.object(server.subprocess, 'check_output', return_value='libwireplumber ' + version):
                    server.configure_policy(root, '/fixture/wireplumber', vendor=vendor)
                config = root / 'config/wireplumber'
                if version.startswith('0.4.'):
                    self.assertIn('lua-scripting', (config / 'wireplumber.conf').read_text())
                    self.assertIn('alsa_monitor.enabled = false', (config / 'main.lua.d/89-private.lua').read_text())
                    self.assertEqual((config / 'policy.lua.d/10-fixture.lua').read_text(), 'fixture_policy = true\n')
                else:
                    self.assertEqual((config / 'wireplumber.conf').read_text(), '# vendor policy\n')
                    self.assertIn('monitor.alsa = "disabled"', (config / 'wireplumber.conf.d/99-private.conf').read_text())

    def test_caretaker_failure_and_signals_end_the_exact_native_peer(self):
        for by_signal in (False, True):
            child = mock.Mock()
            child.poll.return_value = None
            handlers = {}
            def spawn_policy(*_args, **_kwargs):
                if by_signal:
                    handlers[signal.SIGTERM](signal.SIGTERM, None)
                raise RuntimeError('fixture spawn failure')
            with tempfile.TemporaryDirectory() as temporary, \
                    mock.patch.object(server.signal, 'signal', side_effect=lambda number, handler: handlers.update({number: handler})), \
                    mock.patch.object(server.signal, 'pidfd_send_signal') as send, \
                    mock.patch.object(server.subprocess, 'Popen', side_effect=[child, mock.DEFAULT]) as spawn, \
                    mock.patch.object(server.os, 'write'), mock.patch.object(server.os, 'close'):
                spawn.return_value = None
                spawn.side_effect = lambda *_args, **_kwargs: child if spawn.call_count == 1 else spawn_policy()
                with self.assertRaises(InterruptedError if by_signal else RuntimeError):
                    self._run_caretaker(self._caretaker_root(temporary), notify=None)
                send.assert_called_once_with(17, signal.SIGTERM)
                child.terminate.assert_called_once()
                child.wait.assert_called_once_with(timeout=10)

    def test_central_backend_probe_uses_launch_discovery_and_refuses_broken_support(self):
        import test_capability_probes as probes
        for backend in ('pulse', 'pipewire'):
            declaration = {'kind': 'private-pulse-server', 'backend': backend}
            with mock.patch.object(server, 'backend_executables', return_value=(Path('/fixture/server'),)) as discover:
                self.assertEqual(probes.read(declaration), {'available': True})
                discover.assert_called_once_with(backend)
            with mock.patch.object(server, 'backend_executables', side_effect=server.ExecutableAbsent('absent provider')):
                self.assertEqual(probes.read(declaration), {'available': False, 'reason': 'absent provider'})
            for failure in (RuntimeError('missing support'), ValueError('untrusted provider')):
                with mock.patch.object(server, 'backend_executables', side_effect=failure):
                    self.assertEqual(probes.read(declaration), {'broken': str(failure)})
        for invalid in ({'kind': 'private-pulse-server'},
                        {'kind': 'private-pulse-server', 'backend': 'unknown'},
                        {'kind': 'private-pulse-server', 'backend': 'pulse', 'path': '/fixture'}):
            with self.assertRaises(ValueError):
                probes.validate(invalid)
