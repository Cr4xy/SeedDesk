"""VM test for kernel quirks headless keyboards.rs cannot cover: real uinput EV_LED readback,
lighting a keyboard whose arrival races an EV_LED write (kernel drops it), and clearing another
session's LEDs on VT return. Fixture owned by keyboard_leds_fixture_backend.
"""
from __future__ import annotations

from .keyboard_leds_fixtures import KeyboardLedsExperiment, QualifyOwnedInput


def keyboard_leds_phase(context) -> None:
    fixtures = context.fixtures
    fixtures.start_desktop(deadline=context.deadline(150))
    context.experiments.run(KeyboardLedsExperiment.OWNED_INPUT, QualifyOwnedInput(),
                            deadline=context.deadline(150))
    fixtures.verify_indicators(deadline=context.deadline(240))
