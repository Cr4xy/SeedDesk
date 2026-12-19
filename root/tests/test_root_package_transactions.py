"""Fixed root transactions over recording native-manager doubles."""

import sys
from pathlib import Path
sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts"))
import importlib.util
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

import atomic_file
import host_requirements

ROOT = Path(__file__).resolve().parents[2]
spec = importlib.util.spec_from_file_location("package_transactions", ROOT / "root/setup/package_transactions.py")
transactions = importlib.util.module_from_spec(spec)
spec.loader.exec_module(transactions)


class RootPackageTransactionTests(unittest.TestCase):
    def test_root_dependency_snapshots_preserve_the_native_backend_observations(self):
        for name in transactions.BACKENDS:
            root_backend, account_backend = transactions.BACKENDS[name], host_requirements.BACKENDS[name]
            replies = {
                "dpkg": ["new\tii \t1-1\nmanual\tii \t2-1\nmulti\tii \t1-1\n", "new\nmulti:amd64\n"],
                "pacman": ["new 1-1\nmanual 2-1\n", "manual\n", "new\n"],
                # dnf's reasons per architecture; disagreeing multilib reasons are manual.
                "dnf": ["new\t1-1\tDependency\nmanual\t2-1\tUser\nmulti\t1-1\tDependency\nmulti\t1-1\tUser\n"],
            }[name]
            observed = []
            for backend in (root_backend, account_backend):
                completed = [subprocess.CompletedProcess([],0,text,"") for text in replies]
                with patch.object(transactions.subprocess, "run", side_effect=completed):
                    observed.append(backend.package_snapshot())
            self.assertEqual(observed[0], observed[1])
            self.assertEqual(observed[0]["new"], ("1-1", True))
            self.assertFalse(observed[0]["manual"][1])
            if name in ("dpkg", "dnf"):
                self.assertFalse(observed[0]["multi"][1])
            for value in ("1-1", "2:1.2~rc1-3", "bad;command", "", "1/2"):
                self.assertEqual(root_backend.valid_version(value), account_backend.valid_version(value))

    def test_root_transactions_ignore_account_command_search_and_close_descriptors(self):
        with patch.dict("os.environ", {"PATH":"/account/tools", "APT_CONFIG":"/account/config"}), \
                patch.object(transactions.subprocess,"run", return_value=subprocess.CompletedProcess([],0)) as run:
            transactions.PackageTransaction().run(["apt-get","update"],check=True)
        self.assertEqual(run.call_args.kwargs["env"], {"PATH":"/usr/bin:/bin","LC_ALL":"C"})
        self.assertEqual(run.call_args.kwargs["cwd"],"/")
        self.assertTrue(run.call_args.kwargs["close_fds"])

    def test_debian_bootstrap_installs_only_missing_prerequisites_as_dependencies(self):
        commands = []
        def run(command, **kwargs):
            commands.append(command)
            if command[0] == "dpkg-query":
                return subprocess.CompletedProcess(command, 0 if command[-1] == "present" else 1,
                    "install ok installed" if command[-1] == "present" else "", "")
            return subprocess.CompletedProcess(command, 0)
        with patch.object(transactions.subprocess, "run", side_effect=run):
            self.assertFalse(transactions.BACKENDS["dpkg"].bootstrap_native(["present", "missing"]))
        self.assertEqual(commands[-1], ["apt-get", "-o", "DPkg::Lock::Timeout=600", "install", "--yes",
            "--no-remove", "--mark-auto", "missing"])
        self.assertNotIn("present", commands[-1])

    def test_debian_installs_only_exact_received_claim_labels(self):
        with tempfile.TemporaryDirectory() as temporary:
            directory = Path(temporary)
            atomic_file.write_bytes(directory / "seeddesk-host-install.deb", b"verified")
            atomic_file.write_bytes(directory / "foreign.deb", b"must not install")
            commands = []
            with patch.object(transactions.subprocess, "run", side_effect=lambda args, **kwargs: commands.append((args, kwargs))):
                transactions.BACKENDS["dpkg"].install_directory(directory)
        self.assertEqual(tuple(commands[0][0]), ("apt-get", "-o", "DPkg::Lock::Timeout=600", "update"))
        self.assertEqual(commands[1][0][-1], "./seeddesk-host-install.deb")
        self.assertIn("--no-remove", commands[1][0])
        self.assertIn("--allow-downgrades", commands[1][0])
        self.assertNotIn("foreign.deb", " ".join(commands[1][0]))
        self.assertEqual(commands[1][1]["cwd"], directory)

    def test_pacman_restores_prior_install_reasons_on_success_and_failure(self):
        backend = transactions.PacmanBackend()
        before = {"dependency": False, "manual": True}
        after = {"dependency": True, "manual": False, "new": True}
        for fails in (False, True):
            commands = []
            def run(args, **kwargs):
                commands.append(args)
                if fails and args == ["fixed-install"]:
                    raise subprocess.CalledProcessError(1, args)
                return subprocess.CompletedProcess(args, 0)
            with patch.object(backend, "installed_reasons", return_value=after), \
                    patch.object(transactions.subprocess, "run", side_effect=run):
                if fails:
                    with self.assertRaises(subprocess.CalledProcessError):
                        backend.run_transaction((["fixed-install"],), before)
                else:
                    backend.run_transaction((["fixed-install"],), before)
            self.assertIn(["/usr/bin/pacman", "-D", "--asdeps", "--", "dependency"], commands)
            self.assertIn(["/usr/bin/pacman", "-D", "--asexplicit", "--", "manual"], commands)

    def test_pacman_transaction_receives_only_the_fixed_environment_and_download_proxies(self):
        backend = transactions.PacmanBackend()
        invoking = {"PATH": "/account/tools", "LC_ALL": "de_DE.UTF-8", "LD_PRELOAD": "/account/hook.so",
                    "GNUPGHOME": "/account/keys", "HTTP_PROXY": "http://ignored-by-curl",
                    "http_proxy": "http://proxy", "HTTPS_PROXY": "http://secure-proxy", "no_proxy": "localhost"}
        environments = []
        def run(args, **kwargs):
            if args == ["fixed-install"]:
                environments.append(kwargs["env"])
            return subprocess.CompletedProcess(args, 0)
        with patch.dict("os.environ", invoking, clear=True), \
                patch.object(backend, "installed_reasons", return_value={}), \
                patch.object(transactions.subprocess, "run", side_effect=run):
            backend.run_transaction((["fixed-install"],), {})
        self.assertEqual(environments, [{"PATH": "/usr/bin:/bin", "LC_ALL": "C", "http_proxy": "http://proxy",
                                         "HTTPS_PROXY": "http://secure-proxy", "no_proxy": "localhost"}])

    def test_pacman_upgrade_never_overrides_an_ignored_repository_package(self):
        backend = transactions.PacmanBackend()
        with self.assertRaises(transactions.RequirementsError):
            backend.refuse_ignored_upgrade({"held-package"})
        self.assertEqual(backend.install_sequence(["claim.pkg.tar.xz"]),
            (("/usr/bin/pacman", "-Syu"), ("/usr/bin/pacman", "-U", "--", "claim.pkg.tar.xz")))
