import unittest

from test_private_pulse_server import exercise_backend


class PrivatePipeWireServer(unittest.TestCase):
    def test_private_protocol_sources_pcm_and_retirement(self):
        exercise_backend('pipewire', supervised=True)
