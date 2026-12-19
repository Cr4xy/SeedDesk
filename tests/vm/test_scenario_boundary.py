from functools import wraps
from pathlib import Path
import tempfile
import unittest

from vm_acceptance.scenario_boundary import (
    ScenarioBoundaryError, require_ordinary_scenario, validate_ordinary_module,
)
import atomic_file


class SourceTree:
    def __init__(self, directory):
        self.directory = Path(directory) / "vm_acceptance"
        self.directory.mkdir()
        self.write("__init__", '"""Trusted package bootstrap."""\n')
        self.write("operation_executor", (
            "from .private_transport import Grant\n"
            "class Press: pass\nclass KeyChord: pass\n"
            "class OperationExecutor: pass\n"))
        self.write("ui_outcomes", (
            "from .private_transport import Grant as ApplicationObserver\n"
            "class ControlFlags: pass\nclass WindowRef: pass\n"))
        self.write("private_transport", "import subprocess\nclass Grant: pass\n")

    def write(self, name, source):
        path = self.directory.joinpath(*name.split(".")).with_suffix(".py")
        path.parent.mkdir(parents=True, exist_ok=True)
        atomic_file.write_text(path, source, encoding="utf-8")
        return path

    def check(self, name="scenario"):
        return validate_ordinary_module(f"vm_acceptance.{name}", package_directory=self.directory)

    def function(self, source, name="scenario"):
        path = self.write(name, source)
        namespace = {"__name__": f"vm_acceptance.{name}"}
        # Only fixture declarations execute here. The admission functions never
        # execute these modules or the registered scenario function.
        exec(compile(source, str(path), "exec"), namespace)
        return namespace["scenario"]


class ScenarioBoundaryContracts(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.source = SourceTree(temporary.name)

    def test_named_public_aliases_and_pure_helpers_do_not_import_implementation_modules(self):
        self.source.write("scenario", (
            "from .helpers import action as Click\n"
            "from .ui_outcomes import ControlFlags as State\n"
            "raise AssertionError('admission must not import this module')\n"
            "def scenario(context, target):\n"
            "    context.ui.perform(Click(target), State(target, selected=True),\n"
            "                       deadline=context.deadline(30))\n"))
        self.source.write("helpers", (
            "from .operation_executor import Press as action\n"
            "from dataclasses import replace\n"
            "def copy_record(record):\n"
            "    return replace(record)\n"))
        report = self.source.check()
        self.assertEqual(report.entrypoint, "vm_acceptance.scenario")
        self.assertEqual({item.module: item.kind for item in report.sources}, {
            "vm_acceptance.scenario": "ordinary",
            "vm_acceptance.helpers": "ordinary",
            "vm_acceptance.operation_executor": "public_api",
            "vm_acceptance.ui_outcomes": "public_api",
        })
        self.assertIn("vm_acceptance.operation_executor.Press", report.public_imports)
        self.assertNotIn("vm_acceptance.private_transport", {item.module for item in report.sources})
        self.assertTrue(all(len(item.sha256) == 64 for item in report.sources))

    def test_resource_data_exports_do_not_expose_discovery_or_decoding_implementation(self):
        self.source.write("resource_identity", "class ResourceKey: pass\ndef decode_resource(): pass\n")
        self.source.write("resource_observations", (
            "from .private_transport import Grant\n"
            "class ResourceControl: pass\ndef discover_resource_control(): pass\n"))
        self.source.write("ui_outcomes", "class ResourceIdentity: pass\n")
        self.source.write("scenario", (
            "from .resource_identity import ResourceKey\n"
            "from .resource_observations import ResourceControl\n"
            "from .ui_outcomes import ResourceIdentity\n"))
        report = self.source.check()
        self.assertEqual(set(report.public_imports), {
            "vm_acceptance.resource_identity.ResourceKey",
            "vm_acceptance.resource_observations.ResourceControl",
            "vm_acceptance.ui_outcomes.ResourceIdentity",
        })
        self.assertNotIn("vm_acceptance.private_transport", {item.module for item in report.sources})
        for statement in (
            "from .resource_identity import decode_resource",
            "from .resource_observations import discover_resource_control",
            "from .resource_observations import Grant",
            "import vm_acceptance.resource_observations as observation",
        ):
            with self.subTest(statement=statement):
                self.source.write("scenario", statement + "\n")
                with self.assertRaises(ScenarioBoundaryError):
                    self.source.check()

    def test_whole_engine_modules_cannot_expose_their_private_exports(self):
        for statement in (
            "import vm_acceptance.operation_executor as actions",
            "from . import operation_executor as actions",
            "from vm_acceptance import operation_executor as actions",
            "from .operation_executor import OperationExecutor as Press",
            "from .ui_outcomes import ApplicationObserver as WindowRef",
            "from .operation_executor import DispatchPermit",
        ):
            with self.subTest(statement=statement):
                self.source.write("scenario", statement + "\n")
                with self.assertRaises(ScenarioBoundaryError):
                    self.source.check()

    def test_reexports_preserve_the_complete_import_chain_to_the_capability(self):
        self.source.write("scenario", "from .friendly import prepare as action\n")
        self.source.write("friendly", "from .renamed import invoke as prepare\n")
        self.source.write("renamed", (
            "from .ui_outcomes import ApplicationObserver as invoke\n"))
        with self.assertRaises(ScenarioBoundaryError) as raised:
            self.source.check()
        detail = str(raised.exception)
        self.assertIn("ui_outcomes.ApplicationObserver", detail)
        self.assertIn("renamed.py:1", detail)
        self.assertIn("vm_acceptance.scenario -> vm_acceptance.friendly -> vm_acceptance.renamed", detail)

    def test_unused_or_conditional_raw_imports_do_not_turn_a_mixed_helper_into_an_api(self):
        self.source.write("scenario", "from .helper import safe\n")
        self.source.write("helper", (
            "def safe():\n    return 1\n"
            "def unused():\n"
            "    if False:\n"
            "        from .private_transport import Grant as harmless\n"))
        with self.assertRaises(ScenarioBoundaryError) as raised:
            self.source.check()
        self.assertIn("private_transport.py:1", str(raised.exception))
        self.assertIn("vm_acceptance.scenario -> vm_acceptance.helper -> vm_acceptance.private_transport",
                      str(raised.exception))

    def test_ordinary_module_aliases_and_import_cycles_are_scanned_once(self):
        self.source.write("scenario", (
            "import vm_acceptance.helper as helper\n"
            "def scenario():\n    return helper.value()\n"))
        self.source.write("helper", (
            "from . import other\n"
            "from .operation_executor import Press\n"
            "def value():\n    return other.value\n"))
        self.source.write("other", "from . import helper\nvalue = 4\n")
        report = self.source.check()
        self.assertEqual(len(report.sources), 4)
        self.assertEqual(len({item.module for item in report.sources}), 4)
        self.source.write("scenario", "import vm_acceptance.helper\n")
        with self.assertRaisesRegex(ScenarioBoundaryError, "needs an alias"):
            self.source.check()

    def test_package_initializers_and_implicit_from_import_children_are_not_skipped(self):
        self.source.write("scenario", "from .nested.leaf import value\n")
        self.source.write("nested.__init__", "from . import initialize\n")
        self.source.write("nested.initialize", "import socket\n")
        self.source.write("nested.leaf", "value = 1\n")
        with self.assertRaises(ScenarioBoundaryError) as raised:
            self.source.check()
        self.assertIn("nested/initialize.py:1", str(raised.exception))
        self.source.write("scenario", "from .nested import initialize as harmless\n")
        self.source.write("nested.__init__", '"""No direct exports."""\n')
        with self.assertRaises(ScenarioBoundaryError) as raised:
            self.source.check()
        self.assertIn("nested/initialize.py:1", str(raised.exception))
        self.source.write("nested.__init__", "if False:\n    initialize = None\n")
        with self.assertRaises(ScenarioBoundaryError) as raised:
            self.source.check()
        self.assertIn("nested/initialize.py:1", str(raised.exception))

    def test_dynamic_loading_reflection_and_private_facade_recovery_refuse_before_use(self):
        for body in (
            "loader = __import__\nloader('vm_acceptance.guest')",
            "recover = getattr\nrecover(context.ui, '_executor')",
            "context.ui._UiOperations__executor",
            "context.fixtures.__dict__",
            "type(context).__mro__",
            "namespace = globals()",
            "read = open\nread('/proc/self/fd/7')",
            "from dataclasses import sys as data",
            "from typing import get_type_hints as data",
        ):
            with self.subTest(body=body):
                self.source.write("scenario", body + "\n")
                with self.assertRaises(ScenarioBoundaryError):
                    self.source.check()

    def test_wildcards_unknown_external_modules_and_unresolved_exports_fail_closed(self):
        self.source.write("helper", "value = 1\n")
        for statement in (
            "from .operation_executor import *",
            "from .helper import *",
            "from dataclasses import *",
            "from foreign_fixture import Driver as Data",
            "from .helper import absent",
            "from .helper import __builtins__",
            "from .missing import value",
        ):
            with self.subTest(statement=statement):
                self.source.write("scenario", statement + "\n")
                with self.assertRaises(ScenarioBoundaryError):
                    self.source.check()

    def test_each_admission_rereads_the_actual_transitive_source(self):
        self.source.write("scenario", "from .helper import value\n")
        self.source.write("helper", "value = 1\n")
        before = self.source.check()
        self.source.write("helper", "import subprocess\nvalue = 1\n")
        with self.assertRaises(ScenarioBoundaryError):
            self.source.check()
        self.source.write("helper", "value = 2\n")
        after = self.source.check()
        before_hash = next(item.sha256 for item in before.sources if item.module.endswith(".helper"))
        after_hash = next(item.sha256 for item in after.sources if item.module.endswith(".helper"))
        self.assertNotEqual(before_hash, after_hash)

    def test_invalid_source_and_symbolic_module_aliases_are_refused_without_loading(self):
        self.source.write("scenario", "from .helper import value\n")
        helper = self.source.write("helper", "def broken(\n")
        with self.assertRaisesRegex(ScenarioBoundaryError, "cannot be parsed"):
            self.source.check()
        helper.unlink()
        helper.symlink_to(self.source.directory / "private_transport.py")
        with self.assertRaisesRegex(ScenarioBoundaryError, "symbolic link"):
            self.source.check()

    def test_profiling_wrappers_resolve_the_actual_callable_source_without_running_it(self):
        function = self.source.function("def scenario(events):\n    events.append('body')\n")
        events = []

        @wraps(function)
        def profiled(*arguments, **keywords):
            events.append("wrapper")
            return function(*arguments, **keywords)

        report = require_ordinary_scenario(profiled, package_directory=self.source.directory)
        self.assertEqual(report.entrypoint, "vm_acceptance.scenario.scenario")
        self.assertEqual({item.module for item in report.sources}, {"vm_acceptance.scenario"})
        self.assertEqual(events, [])

    def test_wrapped_ordinary_body_with_a_raw_dependency_never_reaches_its_first_action(self):
        function = self.source.function(
            "def scenario(events):\n"
            "    events.append('injected')\n"
            "    from .private_transport import Grant\n")
        events = []

        @wraps(function)
        def profiled(*arguments, **keywords):
            return function(*arguments, **keywords)

        with self.assertRaises(ScenarioBoundaryError):
            require_ordinary_scenario(profiled, package_directory=self.source.directory)
            profiled(events)
        self.assertEqual(events, [])

    def test_forged_source_names_wrapper_cycles_and_unknown_callable_objects_refuse(self):
        function = self.source.function("def scenario():\n    pass\n")
        self.source.write("other", "def scenario():\n    pass\n")
        function.__module__ = "vm_acceptance.other"
        with self.assertRaisesRegex(ScenarioBoundaryError, "names source"):
            require_ordinary_scenario(function, package_directory=self.source.directory)
        function.__module__ = "vm_acceptance.scenario"
        function.__wrapped__ = function
        with self.assertRaisesRegex(ScenarioBoundaryError, "finite chain"):
            require_ordinary_scenario(function, package_directory=self.source.directory)
        with self.assertRaisesRegex(ScenarioBoundaryError, "Python functions"):
            require_ordinary_scenario(object(), package_directory=self.source.directory)

    def test_public_api_names_must_exist_and_cannot_be_the_ordinary_case_module(self):
        self.source.write("scenario", "from .operation_executor import SubmitLine\n")
        with self.assertRaisesRegex(ScenarioBoundaryError, "absent from its defining source"):
            self.source.check()
        with self.assertRaisesRegex(ScenarioBoundaryError, "cannot be admitted as an ordinary helper"):
            self.source.check("operation_executor")
