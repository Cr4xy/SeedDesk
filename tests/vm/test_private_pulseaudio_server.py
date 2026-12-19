import itertools
import time
import unittest
from unittest import mock

import test_private_pulse_server
from test_private_pulse_server import exercise_backend


class PrivatePulseAudioServer(unittest.TestCase):
    def test_private_protocol_sources_pcm_and_retirement(self):
        exercise_backend('pulse', supervised=True)

    def test_the_tone_is_waited_for_by_its_pcm_however_real_time_runs(self):
        """
        Regression guard: the probe previously read PCM for 10 real seconds, failing valid servers
        on busy hosts.
        Advancing the probe's clock by 1 hour per reading verifies it finishes as on an idle
        machine.
        """

        clock, readings = time, itertools.count()

        class Clock:
            def __getattr__(self, name):
                return getattr(clock, name)

            @staticmethod
            def monotonic():
                return clock.monotonic() + 3600 * next(readings)

        with mock.patch.object(test_private_pulse_server, 'time', Clock()):
            exercise_backend('pulse', supervised=True)
