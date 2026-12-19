"""Explicit guest data for unit tests; never select from the test host."""

import sys
import unittest
from unittest import mock

from vm_acceptance import core, provisioning, guest_recipes
from vm_acceptance.ubuntu_guest import UBUNTU_24_04
import vm_substrate


def use_noble_recipe():
    """Keep fixture cache bytes and commands fixed for this test module."""
    selector = guest_recipes.selected_guest_recipe
    # Patch imported readers as well as the origin. Later imports receive the
    # same explicit fixture, so a new recipe reader cannot rediscover the host.
    for name, module in tuple(sys.modules.items()):
        if (name.startswith('vm_acceptance.') or name == 'vm_substrate') and getattr(
                module, 'selected_guest_recipe', None) is selector:
            unittest.enterModuleContext(mock.patch.object(
                module, 'selected_guest_recipe', return_value=UBUNTU_24_04))
