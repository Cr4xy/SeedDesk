"""What a change to each file costs the gate (`scripts/test_job_costs.py`)."""

import json
from pathlib import Path
import sys
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts"))

import test_job_costs  # noqa: E402
from test_job_model import Tree, read_snapshot  # noqa: E402


DEFINITIONS = {
    "hub_files": ["hub.py"],
    "groups": {"everything": ["build-x", "tests-a", "tests-b", "vm-c"]},
    "jobs": [
        {"id": "build-x", "kind": "build", "command": "true", "description": "Builds x.",
         "skip_hashing": True},
        {"id": "tests-a", "kind": "tests", "command": "true", "description": "Tests a.",
         "depends_on": ["build-x"]},
        {"id": "tests-b", "kind": "tests", "command": "true", "description": "Tests b."},
        {"id": "vm-c", "kind": "vm", "command": "true", "description": "Runs c.",
         "depends_on": ["build-x"]},
    ],
}

MAPPING = {
    "hub.py": {"jobs": ["@everything"]},
    "nonhub.py": {"jobs": ["@everything"]},
    "small.py": {"jobs": ["tests-b"]},
    "split.py": {"jobs": ["tests-a", "vm-c"]},
    "unmeasured.py": {"jobs": ["tests-b", "vm-d"]},
}

MEASURED = {
    "build-x": {"seconds": 100.0, "cpu_seconds": 400.0},
    "tests-a": {"seconds": 30.0, "cpu_seconds": 30.0},
    "tests-b": {"seconds": 5.0, "cpu_seconds": 5.0},
    "vm-c": {"seconds": 200.0, "cpu_seconds": 200.0},
}


class MemoryTree(Tree):
    def __init__(self, documents: dict[str, bytes]):
        self.documents = documents

    def files(self):
        return {path: None for path in self.documents}

    def read_many(self, paths):
        return {path: self.documents[path] for path in paths}


def snapshot(definitions=DEFINITIONS, mapping=MAPPING):
    documents = {"TestJobDefinitions.json": json.dumps(definitions).encode(),
                 "tjm.json": json.dumps(mapping).encode()}
    documents.update({path: b"" for path in mapping})
    return read_snapshot(MemoryTree(documents))


def by_path(costs):
    return {cost.path: cost for cost in costs}


class TestJobCostsTests(unittest.TestCase):
    def test_a_file_costs_the_jobs_its_entry_names_and_the_builds_they_need(self):
        costs = by_path(test_job_costs.costs(snapshot(), MEASURED))
        split = costs["split.py"]
        self.assertEqual(split.jobs, ("build-x", "tests-a", "vm-c"))
        self.assertEqual(split.test_seconds, 230.0)
        self.assertEqual(split.build_seconds, 100.0)
        self.assertEqual((split.longest_job, split.longest_seconds), ("vm-c", 200.0))
        self.assertEqual(costs["small.py"].jobs, ("tests-b",))
        self.assertEqual(costs["small.py"].build_seconds, 0.0)

    def test_only_a_hub_file_reaches_a_group(self):
        costs = by_path(test_job_costs.costs(snapshot(), MEASURED))
        self.assertEqual(costs["hub.py"].jobs, ("build-x", "tests-a", "tests-b", "vm-c"))
        self.assertEqual(costs["hub.py"].test_seconds, 235.0)
        self.assertNotIn("nonhub.py", costs, "a group named outside a hub file reaches no job")

    def test_a_job_never_measured_is_unknown_not_guessed(self):
        mapping = dict(MAPPING)
        definitions = json.loads(json.dumps(DEFINITIONS))
        definitions["jobs"].append({"id": "vm-d", "kind": "vm", "command": "true", "description": "Runs d."})
        costs = by_path(test_job_costs.costs(snapshot(definitions, mapping), MEASURED, cpus=4, target=0.8))
        unmeasured = costs["unmeasured.py"]
        self.assertEqual(unmeasured.unmeasured, ["vm-d"])
        self.assertEqual(unmeasured.test_seconds, 5.0)
        self.assertIsNone(unmeasured.wall_seconds, "a wall estimate over an unknown job is unknown")
        self.assertIsNotNone(costs["split.py"].wall_seconds)

    def test_the_wall_estimate_covers_the_dependency_chain(self):
        costs = by_path(test_job_costs.costs(snapshot(), MEASURED, cpus=64, target=0.8))
        self.assertGreaterEqual(costs["split.py"].wall_seconds, 300.0, "build-x then vm-c")

    def test_files_rank_longest_tests_first_and_filter_by_prefix(self):
        costs = test_job_costs.costs(snapshot(), MEASURED)
        ranked = [cost.path for cost in test_job_costs.ranked(costs, sort="tests", under=[])]
        self.assertEqual(ranked[:3], ["hub.py", "split.py", "unmeasured.py"])
        mapping = {"dir/one.py": {"jobs": ["tests-b"]}}
        documents = {"TestJobDefinitions.json": json.dumps(DEFINITIONS).encode(),
                     "tjm.json": json.dumps(MAPPING).encode(),
                     "dir/tjm.json": json.dumps({"one.py": {"jobs": ["tests-b"]}}).encode(),
                     "dir/one.py": b""}
        documents.update({path: b"" for path in MAPPING})
        costs = test_job_costs.costs(read_snapshot(MemoryTree(documents)), MEASURED)
        self.assertEqual([cost.path for cost in test_job_costs.ranked(costs, sort="tests", under=["dir"])],
                         list(mapping))
        self.assertEqual(test_job_costs.ranked(costs, sort="tests", under=["di"]), [],
                         "a prefix matches whole path components only")
