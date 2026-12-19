"""Run the root components' independent Python fixtures inside an admitted job."""
from __future__ import annotations

import argparse
import json
from pathlib import Path
import sys
import unittest


def tests(suite):
    for test in suite:
        if isinstance(test, unittest.TestSuite):
            yield from tests(test)
        else:
            yield test


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--pattern", action="append")
    parser.add_argument("--list", action="store_true")
    parser.add_argument("--case")
    options = parser.parse_args()
    directory = Path(__file__).resolve().parent
    sys.path[:0] = [str(directory.parent / "scripts"), str(directory)]
    suite = unittest.TestSuite()
    if options.case:
        module = options.case.split(".", 1)[0]
        if not module.startswith("test_") or not module.isidentifier() or not (directory / (module + ".py")).is_file():
            parser.error("the case must belong to this component's test directory")
        suite.addTests(unittest.defaultTestLoader.loadTestsFromName(options.case))
    else:
        for pattern in options.pattern or ["test_*.py"]:
            suite.addTests(unittest.defaultTestLoader.discover(str(directory), pattern=pattern))
    if suite.countTestCases() == 0:
        parser.error("no root component tests matched")
    if options.list:
        print(json.dumps([test.id() for test in tests(suite)]))
        return 0
    if not options.case or suite.countTestCases() != 1:
        parser.error("the outer test runner must select exactly one case")
    result = unittest.TextTestRunner(verbosity=2).run(suite)
    return 0 if result.wasSuccessful() and not result.skipped else 1


if __name__ == "__main__":
    raise SystemExit(main())
