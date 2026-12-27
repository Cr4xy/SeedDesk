"""One host-independent suite for exact rolling guests and their identities."""

from contextlib import ExitStack, contextmanager
from dataclasses import replace
import io
import json
from pathlib import Path
import stat
import subprocess
import tempfile
import unittest
from unittest import mock
import tarfile
from types import SimpleNamespace

from vm_acceptance.arch_packages import resolver, store, boot
from vm_acceptance import arch_guest, guest_recipes, core
from vm_acceptance.arch_packages.recipe_data import NATIVE_LIBRARY_NEEDS
from test_arch_package_store import DATE, KEYRING, ORIGIN, REFERENCE, Clock, Origins, database, package
import atomic_file
import release_signatures


def setUpModule():
    # Package fixtures may use only authored stand-ins. A new fixture that
    # forgets its binary override must fail before touching the install cache
    # or invoking rustup, even when a real native binary is already cached.
    for module, builder in (
        ("host_spawner", "binary"),
        ("host_spawner", "guest_binary"),
        ("host_privileged_service", "census_binary"),
        ("host_privileged_service", "guest_census_binary"),
    ):
        guard = mock.patch(f"{module}.{builder}", side_effect=AssertionError(
            "Python package fixtures must mock account-built native helpers"))
        guard.start()
        unittest.addModuleCleanup(guard.stop)


def compare(left, right):
    """Fixture ordering only; production always delegates to pacman's vercmp."""
    order = {"0.5-1": 0, "1.0-1": 1, "1.0": 1, "1-64": 1, "2.0-1": 2,
             "2.0": 2, "2-64": 2, "1:1.0-1": 3, "1:1.0": 3, "2:1.0-1": 4}
    return (order[left] > order[right]) - (order[left] < order[right])


def host(record):
    return resolver.HostPackage(record.name, record.version, record.depends, record.provides)


TRUST_FILES = {name: ("authored " + name).encode() for name in
               ("archlinux.gpg", "archlinux-trusted", "archlinux-revoked")}


def _temp_dir(test_case: unittest.TestCase) -> Path:
    return Path(test_case.enterContext(tempfile.TemporaryDirectory()))


class ResolverTests(unittest.TestCase):
    def setUp(self):
        self.library, _, _ = package("library", provides=("libsample.so=1-64",))
        self.application, _, _ = package("fixture", depends=("libsample.so=1-64",))
        self.snapshot, _ = database([self.library, self.application])
        self.manifest = (host(self.library),)
        self.recipe = {"base_inputs_sha256": "a" * 64,
                       "cloud_config_sha256": "b" * 64, "public_key": "authored SSH key fixture",
                       "guest_disk_size": "8G", "library_needs": ["declared-library"]}

    def resolve(self, **kwargs):
        arguments = dict(host=self.manifest, snapshot=(self.snapshot,), guest_packages=("fixture",),
                         bootstrap=(), keyring=KEYRING, recipe_identity=self.recipe, compare=compare)
        arguments.update(kwargs)
        return resolver.resolve(**arguments)

    def test_identical_manifests_reuse_the_image_without_clock_or_input_order(self):
        first = self.resolve()
        same_db = replace(self.snapshot, records=tuple(reversed(self.snapshot.records)))
        second = self.resolve(snapshot=(same_db,), guest_packages=("fixture", "fixture"))
        self.assertEqual(first.vm_image, second.vm_image)
        self.assertEqual(first.identity_document(), second.identity_document())
        self.assertEqual(store.parse_database(resolver.repository_bytes(first.packages)),
                         tuple(value.record for value in first.packages))
        self.assertEqual(resolver.repository_bytes(reversed(first.packages)), resolver.repository_bytes(first.packages))

    def test_exact_host_upgrade_uses_package_tree_before_a_daily_snapshot_exists(self):
        upgraded, _, _ = package("library", "2.0-1", provides=("libsample.so=1-64",))
        exact, _ = database([upgraded], date=None)
        before = self.resolve()
        after = self.resolve(host=(host(upgraded),), exact=(exact,))
        self.assertNotEqual(before.vm_image, after.vm_image)
        self.assertEqual(next(value.record.version for value in after.packages if value.record.name == "library"), "2.0-1")
        resource = next(value for value in after.resources(ORIGIN) if value.package.name == "library")
        self.assertEqual(resource.origins, (f"{ORIGIN}/packages/l/library/{upgraded.filename}",))
        self.assertEqual(after.date, DATE)

    def test_mixed_host_package_dates_are_not_a_snapshot_selection_heuristic(self):
        other, _, _ = package("other", "1:1.0-1")
        exact, _ = database([other], date="2026/09/03")
        result = self.resolve(host=(host(other), host(self.library)), exact=(exact,))
        self.assertEqual({value.record.name: value.record.version for value in result.packages},
                         {"fixture": "1.0-1", "library": "1.0-1", "other": "1:1.0-1"})
        result.require_same_host((host(self.library), host(other)))

    def test_missing_exact_version_names_the_package_and_refuses_an_older_guest(self):
        upgraded = replace(host(self.library), version="2.0-1")
        with self.assertRaisesRegex(resolver.ResolutionError, "exact host package library 2.0-1 is absent"):
            self.resolve(host=(upgraded,))

    def test_unsatisfied_mixed_date_dependencies_refuse_partial_upgrades(self):
        upgraded, _, _ = package("library", "2.0-1", depends=("other>=2.0",), provides=("libsample.so=1-64",))
        other, _, _ = package("other", "1.0-1")
        exact, _ = database([upgraded, other], date=None)
        with self.assertRaisesRegex(resolver.ResolutionError, "guest dependency other>=2.0"):
            self.resolve(host=(host(upgraded), host(other)), exact=(exact,))

    def test_bootstrap_downgrades_missing_fixture_versions_and_mixed_fallback_dates_fail(self):
        with self.assertRaisesRegex(resolver.ResolutionError, "downgrade bootstrap 2.0-1"):
            self.resolve(bootstrap=(resolver.HostPackage("library", "2.0-1"),))
        with self.assertRaisesRegex(resolver.ResolutionError, "required guest package missing"):
            self.resolve(guest_packages=("missing",))
        other, _ = database([self.application], date="2026/10/04", repository="extra")
        with self.assertRaisesRegex(resolver.ResolutionError, "one coherent Archive date"):
            self.resolve(snapshot=(self.snapshot, other))
        with self.assertRaisesRegex(resolver.ResolutionError, "one coherent Archive date"):
            self.resolve(snapshot=())

    def test_exact_epoch_versions_are_checked_against_the_bootstrap_floor(self):
        upgraded, _, _ = package("library", "1:1.0-1", provides=("libsample.so=1-64",))
        exact, _ = database([upgraded], date=None)
        result = self.resolve(host=(host(upgraded),), exact=(exact,), bootstrap=(host(self.library),))
        self.assertEqual(next(value.record.version for value in result.packages if value.record.name == "library"), "1:1.0-1")
        with self.assertRaisesRegex(resolver.ResolutionError, "downgrade bootstrap 2:1.0-1"):
            self.resolve(host=(host(upgraded),), exact=(exact,), bootstrap=(resolver.HostPackage("library", "2:1.0-1"),))

    def test_a_newer_package_cannot_drop_a_required_soname(self):
        changed, _, _ = package("library", provides=("libsample.so=2-64",))
        changed_snapshot, _ = database([changed, self.application])
        with self.assertRaisesRegex(resolver.ResolutionError, "missing host soname libsample.so=1-64"):
            self.resolve(snapshot=(changed_snapshot,))

    def test_conflicts_ambiguous_providers_and_contradictory_records_fail(self):
        conflicting, _, _ = package("fixture", conflicts=("library",))
        conflicting_db, _ = database([self.library, conflicting])
        with self.assertRaisesRegex(resolver.ResolutionError, "conflicts with library"):
            self.resolve(snapshot=(conflicting_db,))
        virtual_a, _, _ = package("provider-a", provides=("virtual",))
        virtual_b, _, _ = package("provider-b", provides=("virtual",))
        fixture, _, _ = package("fixture", depends=("virtual",))
        ambiguous, _ = database([self.library, fixture, virtual_a, virtual_b])
        with self.assertRaisesRegex(resolver.ResolutionError, "no unique compatible provider"):
            self.resolve(snapshot=(ambiguous,))
        altered, _, _ = package("library", body=b"different signed archive")
        altered_db, _ = database([altered], date=None)
        with self.assertRaisesRegex(resolver.ResolutionError, "conflicting authenticated records"):
            self.resolve(exact=(altered_db,))

    def test_every_trust_and_recipe_input_changes_identity_and_upgrade_reprobe_refuses(self):
        result = self.resolve()
        for kwargs in (dict(keyring=replace(KEYRING, package_sha256="b" * 64)),
                       dict(recipe_identity={**self.recipe, "public_key": "another key"}),
                       dict(recipe_identity={**self.recipe, "cloud_config_sha256": "c" * 64}),
                       dict(bootstrap=(host(self.library),))):
            with self.subTest(inputs=kwargs):
                self.assertNotEqual(self.resolve(**kwargs).vm_image, result.vm_image)
        result.require_same_host(self.manifest)
        with self.assertRaisesRegex(resolver.ResolutionError, "changed after guest planning"):
            result.require_same_host((replace(self.manifest[0], version="2.0-1"),))

    def test_unrelated_sync_metadata_changes_provenance_without_reprovisioning(self):
        result = self.resolve()
        unrelated, _, _ = package("unrelated")
        refreshed, _ = database([self.library, self.application, unrelated])
        second = self.resolve(snapshot=(refreshed,))
        self.assertNotEqual(result.identity_document(), second.identity_document())
        self.assertEqual(result.image_identity_document(), second.image_identity_document())
        self.assertEqual(result.vm_image, second.vm_image)
        other_date = replace(refreshed, pin=replace(refreshed.pin, date="2026/10/06"))
        self.assertEqual(result.vm_image, self.resolve(snapshot=(other_date,)).vm_image)
        changed = replace(self.library, depends=("unrelated",))
        altered, _ = database([changed, self.application, unrelated])
        self.assertNotEqual(result.vm_image, self.resolve(snapshot=(altered,)).vm_image)

    def test_soname_v2_is_an_exact_virtual_dependency(self):
        library, _, _ = package("library", provides=("lib:libsample.so.1",))
        fixture, _, _ = package("fixture", depends=("lib:libsample.so.1",))
        snapshot, _ = database([library, fixture])
        result = self.resolve(host=(host(library),), snapshot=(snapshot,))
        self.assertEqual(len(result.packages), 2)
        self.assertEqual(resolver.capture_manifest(("fixture",), (host(library), host(fixture)), compare=compare),
                         (host(fixture), host(library)))
        self.assertEqual(resolver.relation("lib:libsample.so.1"), ("lib:libsample.so.1", None, None))

    def test_the_bootstrap_selects_its_existing_virtual_provider(self):
        first, _, _ = package("first-provider", provides=("virtual",))
        second, _, _ = package("second-provider", provides=("virtual",))
        fixture, _, _ = package("fixture", depends=("virtual",))
        snapshot, _ = database([self.library, fixture, first, second])
        result = self.resolve(snapshot=(snapshot,), bootstrap=(host(second),))
        self.assertEqual({value.record.name for value in result.packages},
                         {"library", "fixture", "second-provider"})

    def test_generated_database_is_pinned_and_the_recipe_input_is_frozen(self):
        result = self.resolve()
        before = result.vm_image
        self.recipe["public_key"] = "changed after planning"
        self.assertEqual(result.vm_image, before)
        resource = result.database_resource()
        self.assertEqual(resource.sha256, store.digest(resolver.repository_bytes(result.packages)))
        self.assertFalse(resource.origins)
        self.assertIn(result.vm_image, resource.target)


class RecipeTests(unittest.TestCase):
    def setUp(self):
        self.library, _, _ = package("library", provides=("libsample.so=1-64",))
        self.fixture, _, _ = package("fixture", depends=("libsample.so=1-64",))
        snapshot, _ = database([self.library, self.fixture])
        self.plan = resolver.resolve((host(self.library),), (snapshot,), guest_packages=("fixture",),
                                     bootstrap=(), keyring=KEYRING, recipe_identity={"fixture": True}, compare=compare)
        self.trust = dict(TRUST_FILES)
        self.recipe = arch_guest.ARCH

    def test_arch_udisks_mount_root_is_run_media(self):
        from vm_acceptance import removable_diagnostics, removable_mounts
        self.assertEqual(self.recipe.removable_mount_root, '/run/media/seedtest')
        with mock.patch.object(removable_mounts, 'selected_guest_recipe', return_value=self.recipe):
            self.assertEqual(removable_diagnostics.mounts(),
                             ('/run/media/seedtest/SEEDUSB', '/run/media/seedtest/SEEDISO'))
            self.assertEqual(removable_mounts.for_guest("mount = '/media/seedtest/SEEDUSB'"),
                             "mount = '/run/media/seedtest/SEEDUSB'")

    def test_nested_guests_receive_the_native_graphical_vm_tools(self):
        requirements = arch_guest.profile()
        packages = requirements.names_for_needs((
            'acceptance-virtual-machine', 'virtual-machine-disks', 'virtual-machine-seed-iso'))
        self.assertEqual(packages, ('qemu-desktop', 'qemu-img', 'cdrtools'))
        self.assertLessEqual(set(packages), set(self.recipe.guest_packages))

    def test_polkit_ownership_names_its_packaged_pam_policy(self):
        # polkit127-3 publishes this vendor policy below /usr/lib, not /etc.
        # https://archlinux.org/packages/extra/x86_64/polkit/files/
        paths = self.recipe.file_explorer_artifacts['polkit']
        self.assertIn('/usr/lib/pam.d/polkit-1', paths)
        self.assertNotIn('/etc/pam.d/polkit-1', paths)
        self.assertEqual(self.recipe.package_queries.owner('/usr/lib/pam.d/polkit-1'),
            'owner=$(pacman -Qqo -- /usr/lib/pam.d/polkit-1) && printf "%s: %s\\n" "$owner" /usr/lib/pam.d/polkit-1')

    def document(self):
        rendered = arch_guest.render_cloud_config(self.recipe, "ssh-ed25519 fixture comment", self.plan.vm_image,
                                                  self.plan, self.trust)
        self.assertTrue(rendered.startswith("#cloud-config\n"))
        return json.loads(rendered.split('\n', 1)[1])

    def write_files(self):
        return {row['path']: row['content'] for row in self.document()['write_files']}

    @contextmanager
    def _planning_env(self, snapshot, *, cache=None, patch_host=True, extra_patches=()):
        from vm_acceptance import configuration
        with ExitStack() as stack:
            if cache is not None:
                stack.enter_context(mock.patch.object(configuration, 'CACHE', cache))
            plans = stack.enter_context(mock.patch.object(arch_guest, '_PLANS', {}))
            stack.enter_context(mock.patch.object(arch_guest, 'DATABASES', (snapshot.pin,)))
            if patch_host:
                stack.enter_context(mock.patch.object(arch_guest, 'capture_host', return_value=self.plan.host))
            for patcher in extra_patches:
                stack.enter_context(patcher)
            yield plans

    def _run_seal_verifier(self, expected, code, packages, sonames):
        with mock.patch.object(Path, 'read_text', return_value=expected), \
                mock.patch.object(subprocess, 'check_output', side_effect=(packages, sonames)):
            exec(code, {})

    def test_cold_planning_is_read_only_and_names_the_execution_preparation(self):
        snapshot, _ = database([self.library, self.fixture])
        directory = _temp_dir(self)
        with self._planning_env(snapshot, cache=directory) as plans, \
                mock.patch.object(arch_guest.urllib.request, 'urlopen') as download:
            cached = directory / 'arch-inputs' / (snapshot.pin.sha256 + '.db')
            diagnostic = ('VM job keys are unknown until make check prepares authenticated pinned Arch '
                          f'{snapshot.pin.repository} ({snapshot.pin.date}, SHA-256 {snapshot.pin.sha256}) '
                          f'databases from {arch_guest.ORIGIN}. Missing or corrupt input: {cached}')

            def assert_unavailable():
                with self.assertRaises(core.HostUnavailable) as raised:
                    self.recipe.planning_identity('authored key')
                self.assertIs(type(raised.exception), core.HostUnavailable)
                self.assertIs(type(raised.exception.__cause__), arch_guest.PlanningInputsUnavailable)
                self.assertEqual(str(raised.exception), diagnostic)
                download.assert_not_called()

            assert_unavailable()
            self.assertEqual(list(directory.iterdir()), [])
            cached.parent.mkdir()
            atomic_file.write_bytes(cached, b'corrupt cached database')
            assert_unavailable()
            self.assertEqual(plans, {})
            self.assertEqual(cached.read_bytes(), b'corrupt cached database')

    def test_concurrent_preparation_downloads_once_and_plans_identical_authenticated_keys(self):
        from concurrent.futures import ThreadPoolExecutor
        from vm_acceptance import provisioning
        snapshot, data = database([self.library, self.fixture])
        recipe = replace(self.recipe, guest_packages=('fixture',))
        resolve = resolver.resolve
        directory = _temp_dir(self)
        def prepare_and_plan():
            with provisioning.provisioned_cache_lock(exclusive=True):
                recipe.prepare_planning_inputs()
                return recipe.planning_identity('authored key')
        with self._planning_env(snapshot, cache=directory, extra_patches=(
                mock.patch.object(provisioning, 'CACHE', directory),
                mock.patch.object(arch_guest, '_ACTIVE', None),
                mock.patch.object(arch_guest, 'base_floor', return_value=()),
                mock.patch.object(resolver, 'resolve', side_effect=lambda *a, **kw: resolve(*a, **kw, compare=compare)),
                mock.patch.object(Path, 'glob', return_value=[]))), \
                mock.patch.object(arch_guest.urllib.request, 'urlopen', return_value=io.BytesIO(data)) as download, \
                ThreadPoolExecutor(max_workers=2) as workers:
            first, second = list(workers.map(lambda _: prepare_and_plan(), range(2)))
            self.assertEqual(first, second)
            download.assert_called_once()
            cached = directory / 'arch-inputs' / (snapshot.pin.sha256 + '.db')
            self.assertEqual(cached.read_bytes(), data)
            self.assertEqual(store.authenticate_database(cached.read_bytes(), snapshot.pin), snapshot)

    def test_failed_database_authentication_publishes_no_input_or_plan(self):
        snapshot, _ = database([self.library, self.fixture])
        directory = _temp_dir(self)
        with self._planning_env(snapshot, cache=directory, patch_host=False) as plans, \
                mock.patch.object(arch_guest.urllib.request, 'urlopen', return_value=io.BytesIO(b'foreign database')):
            with self.assertRaisesRegex(store.StoreError, 'download disagrees with its pin: .*repos/'):
                self.recipe.prepare_planning_inputs()
            self.assertEqual(plans, {})
            self.assertFalse((directory / 'arch-inputs').exists())

    def test_nocloud_prepares_trust_then_installs_the_entire_curated_transaction(self):
        import base64
        import shlex
        document = self.document()
        self.assertEqual(document['growpart'], {'mode': 'auto', 'devices': ['/']})
        self.assertTrue(document['resize_rootfs'])
        self.assertEqual(document['users'][0]['uid'], 1000)
        self.assertEqual(document['users'][0]['groups'], list(self.recipe.initial_groups))
        self.assertEqual(document['users'][0]['ssh_authorized_keys'], ['ssh-ed25519 fixture comment'])
        writes = {row['path']: row for row in document['write_files']}
        for name, data in self.trust.items():
            row = writes['/usr/share/pacman/keyrings/' + name]
            self.assertEqual(row['encoding'], 'b64')
            self.assertEqual(base64.b64decode(row['content']), data)
        configuration = writes['/etc/pacman.conf']['content']
        self.assertEqual(configuration, arch_guest.pacman_config(self.plan.vm_image))
        self.assertIn('PackageRequired PackageTrustedOnly DatabaseNever', configuration)
        self.assertEqual([line for line in configuration.splitlines() if line.startswith('[')],
                         ['[options]', '[seeddesk]'])
        script = document['runcmd'][0]
        transactions = [shlex.split(line) for line in script.splitlines() if line.startswith('pacman ')]
        self.assertEqual(transactions, [
            ['pacman', '-Syu', '--print-format', '%n %v', '--', 'fixture', 'library'],
            ['pacman', '-Syu', '--noconfirm', '--', 'fixture', 'library']])
        self.assertLess(script.index('pacman-key --populate'), script.index('pacman -Syu'))
        # The guest's pacman judges signatures as of the snapshot, as the host
        # does: a fresh keyring whose gpg clock is frozen there before its
        # own key is made.
        moment = release_signatures.faked_system_time(arch_guest.SIGNATURE_REFERENCE_TIME)
        self.assertEqual(moment, "20261005T235959!")
        keyring = arch_guest.GUEST_PACMAN_KEYRING
        steps = [f'rm -rf {keyring}', f"printf '%s\\n' 'faked-system-time {moment}' > {keyring}/gpg.conf.new && "
                 f"mv -- {keyring}/gpg.conf.new {keyring}/gpg.conf",
                 'pacman-key --init', 'pacman-key --populate archlinux']
        self.assertEqual(sorted(steps, key=script.index), steps)
        self.assertLess(script.index(self.plan.database_resource().sha256), script.index('pacman -Syu'))
        self.assertIn('btrfs filesystem resize max /', script)
        self.assertIn('mkinitcpio -P', script)
        self.assertIn('systemctl reboot', script)
        self.assertNotIn('cloud-init.disabled', script)
        finalizer = writes['/usr/local/libexec/seeddesk-cache-finalize']['content']
        self.assertLess(finalizer.index('seeddesk-discover-boot'), finalizer.index('cloud-init.disabled'))
        self.assertIn('ConditionPathExists=/etc/seeddesk-cache-pending',
                      writes['/etc/systemd/system/seeddesk-cache-finalize.service']['content'])
        from vm_acceptance.configuration import CACHE_READY_MARKER, CACHE_FAILURE_MARKER
        self.assertIn(CACHE_READY_MARKER, finalizer)
        self.assertIn(CACHE_FAILURE_MARKER, finalizer)
        pam_path = arch_guest.locations.resolve('PAM_SERVICE_PATH')
        self.assertEqual(writes[pam_path]['content'],
                         (arch_guest.requirements_root() / arch_guest.profile().unlock_pam_policy).read_text())
        for shell in (script, finalizer):
            result = subprocess.run(['/bin/bash', '-n'], input=shell, text=True, capture_output=True, check=False)
            self.assertEqual(result.returncode, 0, result.stderr)

    def test_cloud_config_masks_samba_before_package_transaction(self):
        script = self.document()['runcmd'][0]
        mask = 'systemctl mask smb.service nmb.service samba.service'
        self.assertIn(mask, script)
        self.assertLess(script.index(mask), script.index('pacman -Syu'))

    def test_provisioned_cache_key_does_not_replace_package_store_identity(self):
        cache_key = "f" * 64
        rendered = arch_guest.render_cloud_config(
            self.recipe, "ssh-ed25519 fixture comment", cache_key, self.plan, self.trust)
        document = json.loads(rendered.split('\n', 1)[1])
        writes = {row['path']: row for row in document['write_files']}
        self.assertEqual(writes['/etc/pacman.conf']['content'],
                         arch_guest.pacman_config(self.plan.vm_image))
        script = document['runcmd'][0]
        self.assertIn(f"/arch/{self.plan.vm_image}/seeddesk/seeddesk.db", script)
        self.assertNotIn(f"/arch/{cache_key}/seeddesk/seeddesk.db", script)
        self.assertIn(cache_key, writes['/usr/local/libexec/seeddesk-cache-finalize']['content'])

    def test_cloud_config_accepts_the_matching_provisioned_cache_key(self):
        cache_key = "f" * 64
        host = SimpleNamespace(public="ssh-ed25519 fixture")
        with mock.patch.object(arch_guest, "_ACTIVE", self.plan), \
             mock.patch("vm_acceptance.provisioning.cache_identity", return_value=(cache_key, {})), \
             mock.patch.object(arch_guest, "render_cloud_config", return_value="rendered"):
            self.assertEqual(self.recipe.cloud_config("key", cache_key, host), "rendered")
        with mock.patch.object(arch_guest, "_ACTIVE", self.plan), \
             mock.patch("vm_acceptance.provisioning.cache_identity", return_value=("0" * 64, {})), \
             mock.patch.object(arch_guest, "render_cloud_config", return_value="rendered"):
            with self.assertRaisesRegex(store.StoreError, "exact frozen Arch plan"):
                self.recipe.cloud_config("key", cache_key, host)

    def test_reboot_finalization_has_no_cloud_final_target_ordering_cycle(self):
        import host_unit_fixture
        name = 'seeddesk-cache-finalize.service'
        body = self.write_files()['/etc/systemd/system/' + name]
        self.assertEqual(host_unit_fixture.values(body, 'Unit', 'After'), ['cloud-final.service'])
        self.assertEqual(host_unit_fixture.values(body, 'Install', 'WantedBy'), ['cloud-init.target'])
        self.assertNotIn('DefaultDependencies=no', body)
        self.assertEqual(host_unit_fixture.values(body, 'Service', 'StandardOutput'), ['journal+console'])
        self.assertEqual(host_unit_fixture.values(body, 'Service', 'StandardError'), ['inherit'])
        # Authored units preserve upstream cloud-init and target default Wants ordering for the
        # observed skipped service:
        # https://github.com/canonical/cloud-init/blob/main/systemd/cloud-final.service and https://github.com/canonical/cloud-init/blob/main/systemd/cloud-init.target
        def enabled_units(finalizer):
            units = {**host_unit_fixture.BASE,
                     'multi-user.target': '[Unit]\nRequires=basic.target\nAfter=basic.target\n',
                     'cloud-init.target': '[Unit]\nAfter=multi-user.target\nWants=cloud-final.service\n',
                     'cloud-final.service': '[Unit]\nAfter=multi-user.target\n[Service]\nType=oneshot\nExecStart=/fixture/true\n',
                     name: finalizer}
            for target in host_unit_fixture.values(finalizer, 'Install', 'WantedBy'):
                units[target] += '[Unit]\nWants=' + name + '\n'
            return units
        self.assertIsNone(host_unit_fixture.ordering_cycle(enabled_units(body)))
        previous = body.replace('WantedBy=cloud-init.target', 'WantedBy=multi-user.target')
        cycle = host_unit_fixture.ordering_cycle(enabled_units(previous))
        self.assertIsNotNone(cycle)
        self.assertEqual(set(cycle), {'multi-user.target', 'cloud-final.service', name})

    def test_package_and_soname_validation_rejects_partial_or_incompatible_guests(self):
        writes = self.write_files()
        expected = writes['/etc/seeddesk-vm-packages.json']
        code = writes['/usr/local/libexec/seeddesk-verify-packages']
        installed = 'fixture 1.0-1\nlibrary 1.0-1\n'
        listing = 'header\n libsample.so.1 (libc6,x86-64) => /usr/lib/libsample.so.1\n'
        for packages, sonames, accepted in ((installed, listing, True),
                                            ('library 1.0-1\n', listing, False),
                                            (installed.replace('library 1.0', 'library 2.0'), listing, False),
                                            (installed, 'header\n', False)):
            with self.subTest(packages=packages, sonames=sonames):
                if accepted:
                    self._run_seal_verifier(expected, code, packages, sonames)
                else:
                    with self.assertRaises(SystemExit):
                        self._run_seal_verifier(expected, code, packages, sonames)

    def test_seal_verifier_checks_complete_unversioned_and_versioned_sonames(self):
        provisions = ('libsample.so=1-64', 'librubberband-jni.so=librubberband-jni.so-64',
                      'libalias.so=libactual-other.so-64', 'lib:libsample-v2.so.2', 'libbasic.so')
        self.plan = replace(self.plan, host=(replace(self.plan.host[0], provides=provisions),))
        writes = self.write_files()
        expected = writes['/etc/seeddesk-vm-packages.json']
        code = writes['/usr/local/libexec/seeddesk-verify-packages']
        required = {'libsample.so.1', 'librubberband-jni.so', 'libactual-other.so',
                    'libsample-v2.so.2', 'libbasic.so'}
        for missing in (None, *sorted(required)):
            names = sorted(required - ({missing} if missing else set()))
            listing = 'header\n' + ''.join(f' {name} (libc6,x86-64) => /usr/lib/{name}\n' for name in names)
            with self.subTest(missing=missing):
                if missing is None:
                    self._run_seal_verifier(expected, code, 'fixture 1.0-1\nlibrary 1.0-1\n', listing)
                else:
                    with self.assertRaises(SystemExit) as refused:
                        self._run_seal_verifier(expected, code, 'fixture 1.0-1\nlibrary 1.0-1\n', listing)
                    self.assertEqual(str(refused.exception), 'guest is missing required host sonames: ' + repr({missing}))

    def test_store_preparation_authenticates_the_frozen_archives_before_guest_delivery(self):
        resources = (*self.plan.resources(ORIGIN), self.plan.database_resource())
        real_store = store.Store
        for accepted in (True, False):
            with self.subTest(accepted=accepted), tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                config = store.StoreConfig(root / 'store', resources, KEYRING, root / 'store.log',
                                           reference_time=REFERENCE)
                prepared = arch_guest.ProvisioningStore(config, self.plan, root / 'bootstrap', root / 'manifest')
                origins = Origins()
                for resource in resources:
                    if resource.package is not None:
                        _, body, signature = package(resource.package.name)
                        origins.routes[resource.origins[0]] = body
                        origins.routes[resource.origins[0] + '.sig'] = signature
                def authenticate(path, signature):
                    if not accepted:
                        raise store.StoreError('authored signature refusal')
                    self.assertEqual(signature, b'authored detached signature: ' + store.digest(path.read_bytes()).encode())
                verifier = mock.Mock(side_effect=authenticate)
                def make_store(configuration, actual_verifier):
                    self.assertIs(actual_verifier, verifier)
                    return real_store(configuration, actual_verifier, opener=origins, clock=Clock())
                with mock.patch.object(arch_guest, 'capture_host', return_value=self.plan.host), \
                     mock.patch.object(arch_guest, 'pinned_download'), \
                     mock.patch.object(store, 'bootstrap_files', return_value=self.trust), \
                     mock.patch.object(store, 'GpgVerifier', return_value=verifier) as factory, \
                     mock.patch.object(store, 'Store', side_effect=make_store):
                    if accepted:
                        self.assertTrue(arch_guest.ArchiveBackend.prepare_store(prepared))
                    else:
                        with self.assertRaisesRegex(store.StoreError, 'Archive resource could not be authenticated: .*authored signature refusal'):
                            arch_guest.ArchiveBackend.prepare_store(prepared)
                factory.assert_called_once()
                self.assertEqual(factory.call_args.args[1:], (KEYRING, self.trust))
                self.assertEqual(factory.call_args.kwargs, {'reference_time': REFERENCE})
                self.assertTrue(verifier.called)
                for resource in resources:
                    if resource.package is None:
                        continue
                    published = config.store / 'objects' / resource.key[:2] / resource.key
                    self.assertEqual((published / 'data').exists(), accepted)
                    self.assertEqual((published / 'signature').exists(), accepted)
                if accepted:
                    calls = list(origins.calls)
                    origins.routes.clear()
                    offline = real_store(config, verifier, opener=origins, clock=Clock())
                    try:
                        for resource in resources:
                            if resource.package is not None:
                                offline.get(resource)
                    finally:
                        offline.log.close()
                    self.assertEqual(origins.calls, calls)

    def test_recipe_selection_uses_the_profile_but_install_support_does_not_imply_a_guest(self):
        self.assertIs(guest_recipes.recipe_for_host({'ID': 'arch'}), self.recipe)
        with mock.patch.object(guest_recipes.host_requirements, 'load',
                               return_value=SimpleNamespace(profile_id='future', validated=True)):
            with self.assertRaisesRegex(guest_recipes.UnsupportedGuestRecipe, 'no acceptance VM guest recipe'):
                guest_recipes.recipe_for_host({'ID': 'future'})
        # A known family's unvalidated release installs, but acceptance stays exact.
        with self.assertRaisesRegex(guest_recipes.UnsupportedGuestRecipe,
                                    'no acceptance VM guest recipe exists for host release ubuntu-26.04, which SeedDesk has not validated'):
            guest_recipes.recipe_for_host({'ID': 'ubuntu', 'VERSION_ID': '26.04'})

    def test_every_validated_release_has_its_exact_guest_recipe(self):
        # Acceptance copies host-built binaries into a guest of the exact
        # release, so validating a release requires its recipe.
        profiles = guest_recipes.host_requirements.load_profiles(Path(__file__).resolve().parents[2])
        recipes = {recipe.name for recipe in guest_recipes.RECIPES}
        self.assertLessEqual({id for id, profile in profiles.items() if profile.validated}, recipes)
        self.assertLessEqual(recipes, set(profiles))

    def test_proof_identity_fixes_both_ssh_fields_and_plans_without_fetching(self):
        from vm_acceptance.configuration import PROOF_PUBLIC_KEY
        def plan(public_key, *, cached_only):
            cloud = self.recipe.cloud_config(public_key, "CACHE_KEY")
            return replace(self.plan, recipe_identity_bytes=store.canonical({
                "public_key": public_key, "cloud_config_sha256": store.digest(cloud.encode())}))
        with mock.patch.object(type(self.recipe), "plan", side_effect=plan) as planned:
            one, one_doc = self.recipe.cache_identity("ssh-ed25519 first")
            two, two_doc = self.recipe.cache_identity("ssh-ed25519 second")
            self.assertNotEqual(one, two)
            self.assertNotEqual(one_doc["recipe"]["cloud_config_sha256"], two_doc["recipe"]["cloud_config_sha256"])
            first = self.recipe.proof_identity()
            planned.assert_called_with(PROOF_PUBLIC_KEY, cached_only=True)
            self.assertEqual(first, self.recipe.proof_identity())
            self.assertEqual(first, self.recipe.planning_identity(PROOF_PUBLIC_KEY))

    def test_cache_identity_and_every_use_rechecks_the_frozen_library_manifest(self):
        with mock.patch.object(self.recipe.__class__, 'plan', return_value=self.plan):
            self.assertEqual(self.recipe.cache_identity('key'),
                             (self.plan.vm_image, self.plan.image_identity_document()))
        with mock.patch.object(arch_guest, '_ACTIVE', self.plan), \
             mock.patch.object(arch_guest, 'capture_host', return_value=self.plan.host):
            configuration = self.recipe.store_config(Path('fixture.log'))
            self.assertEqual(configuration.resolution, self.plan)
            with tempfile.TemporaryDirectory() as directory:
                configuration = replace(configuration, manifest=Path(directory) / 'serve.json')
                self.assertIn('hostfwd=tcp:127.0.0.1:22001-:22', self.recipe.netdev(22001, configuration))
            changed = (replace(self.plan.host[0], version='2.0-1'),)
            with mock.patch.object(arch_guest, 'capture_host', return_value=changed):
                for operation in (lambda: self.recipe.store_config(Path('fixture.log')),
                                  lambda: self.recipe.netdev(22001, configuration),
                                  lambda: arch_guest.ArchiveBackend.prepare_store(configuration),
                                  lambda: self.recipe.verify_boot_facts([], self.plan.vm_image, Path('fixture.img'))):
                    with self.assertRaisesRegex(core.HostUnavailable, 'changed after guest planning'):
                        operation()
        with mock.patch.object(arch_guest, '_ACTIVE', None):
            with self.assertRaisesRegex(store.StoreError, 'exact frozen Arch plan'):
                self.recipe.cloud_config('key', 'image')

    def test_guest_boot_facts_require_the_complete_transaction_and_canonical_source(self):
        cache_key = "f" * 64
        facts = ['marker ' + cache_key, 'cloud-init-disabled 1', 'bwrap 1',
                 'repository-config ' + store.digest(arch_guest.pacman_config(self.plan.vm_image).encode()) + '  /etc/pacman.conf',
                 'root-blocks 12582912', 'package fixture 1.0-1', 'package library 1.0-1',
                 'sshd-login passwordauthentication no', 'sshd-login kbdinteractiveauthentication no']
        with mock.patch.object(arch_guest, '_ACTIVE', self.plan), \
             mock.patch.object(arch_guest, 'capture_host', return_value=self.plan.host):
            self.recipe.verify_boot_facts(facts, cache_key, Path('fixture.img'))
            for old, new in (('package library 1.0-1', 'package library 2.0-1'),
                             ('cloud-init-disabled 1', 'cloud-init-disabled 0'),
                             ('root-blocks 12582912', 'root-blocks 1024'),
                             ('bwrap 1', 'bwrap 0'),
                             ('sshd-login passwordauthentication no', 'sshd-login passwordauthentication yes'),
                             ('sshd-login kbdinteractiveauthentication no', 'sshd-login kbdinteractiveauthentication yes'),
                             (facts[3], 'repository-config wrong')):
                with self.subTest(changed=old), self.assertRaises(RuntimeError):
                    self.recipe.verify_boot_facts([new if line == old else line for line in facts],
                                                  cache_key, Path('fixture.img'))

    def test_planning_freezes_fixture_databases_and_hashes_rendered_recipe_inputs(self):
        snapshot, data = database([self.library, self.fixture])
        resolve = resolver.resolve
        recipe = replace(self.recipe, guest_packages=('fixture',))
        def plan(selected, key='ssh-ed25519 fixture'):
            with self._planning_env(snapshot, extra_patches=(
                    mock.patch.object(arch_guest, '_ACTIVE', None),
                    mock.patch.object(arch_guest, 'base_floor', return_value=()),
                    mock.patch.object(arch_guest, 'pinned_download', return_value=data),
                    mock.patch.object(resolver, 'resolve', side_effect=lambda *a, **kw: resolve(*a, **kw, compare=compare)),
                    mock.patch.object(Path, 'glob', return_value=[]))):
                return selected.plan(key)
        first = plan(recipe)
        self.assertEqual(first.host, self.plan.host)
        self.assertEqual(json.loads(first.recipe_identity_bytes)['cloud_config_sha256'],
                         store.digest(recipe.cloud_config('ssh-ed25519 fixture', 'CACHE_KEY').encode()))
        for selected, key in ((replace(recipe, base_inputs_sha256='d' * 64), 'ssh-ed25519 fixture'),
                              (replace(recipe, device_groups=('render',)), 'ssh-ed25519 fixture'),
                              (recipe, 'ssh-ed25519 other')):
            with self.subTest(selected=selected, key=key):
                self.assertNotEqual(first.vm_image, plan(selected, key).vm_image)

    def test_native_guest_claim_uses_the_production_payload_without_host_dependencies(self):
        import host_dependency_packages
        import host_power_access
        import host_privileged_service
        import host_spawner
        expected = host_dependency_packages.claims(arch_guest.profile(), 'install', root=arch_guest.requirements_root(),
                   account=host_power_access.Account(self.recipe.user, self.recipe.uid))[0]
        output = _temp_dir(self)
        native_bytes = b"\x7fELF\xff\x00 authored account-built native fixture"
        native = output / 'native-fixture'
        atomic_file.write_bytes(native, native_bytes)
        census_bytes = b"\x7fELF\xff\x01 authored account-built census fixture"
        census = output / 'census-fixture.so'
        atomic_file.write_bytes(census, census_bytes)
        with mock.patch.object(host_spawner, 'guest_binary', return_value=native) as binary, \
             mock.patch.object(host_spawner, 'binary', side_effect=AssertionError(
                 'guest packaging must not use the trusted host-helper cache')) as host_binary, \
             mock.patch.object(host_privileged_service, 'guest_census_binary', return_value=census) as census_guest, \
             mock.patch.object(host_privileged_service, 'census_binary', side_effect=AssertionError(
                 'guest packaging must not use the trusted host-helper cache')) as census_host:
            archive = self.recipe.build_host_policy(output)
        binary.assert_called_once_with(arch_guest.requirements_root(), output)
        host_binary.assert_not_called()
        census_guest.assert_called_once_with(arch_guest.requirements_root(), output)
        census_host.assert_not_called()
        self.assertEqual(archive.name, self.recipe.host_policy_filename)
        with tarfile.open(archive) as package_archive:
            for path, content in expected.files:
                member = package_archive.getmember(path)
                self.assertEqual((member.uid, member.gid), (0, 0))
                if path == host_spawner.EXECUTABLE:
                    data = native_bytes
                elif path == host_privileged_service.CENSUS_LIBRARY:
                    data = census_bytes
                else:
                    data = content.encode()
                self.assertEqual(package_archive.extractfile(member).read(), data)
                if path in (host_spawner.EXECUTABLE, host_privileged_service.CENSUS_LIBRARY):
                    self.assertEqual(member.mode, 0o755)
            pkginfo = package_archive.extractfile('.PKGINFO').read().decode()
            self.assertNotIn('\ndepend = ', pkginfo)
            self.assertEqual(package_archive.extractfile('.INSTALL').read().decode(), expected.install_script)
        self.assertIn(archive.name, self.recipe.host_policy_install_command())


class BootFileTests(unittest.TestCase):
    def setUp(self):
        self.root = _temp_dir(self)
        self.release = 'fixture-release'
        self.write('/etc/mkinitcpio.d/linux.preset', b'ALL_kver="/boot/generated-kernel"\ndefault_image="/boot/generated-initrd"\n')
        self.write('/usr/lib/modules/' + self.release + '/vmlinuz', b'authored kernel bytes')
        self.builtin_file = self.write('/usr/lib/modules/' + self.release + '/modules.builtin',
                                       b'kernel/fs/ext4/ext4.ko\n')
        self.write('/boot/generated-kernel', b'authored kernel bytes')
        self.write('/boot/generated-initrd', b'authored initramfs bytes')
        self.listing = '\n'.join('/usr/lib/modules/' + self.release + '/kernel/' + name + '.ko.zst'
                                 for name in ('virtio_blk', 'btrfs')) + '\n'

    def write(self, name, data):
        path = self.root / name.lstrip('/')
        path.parent.mkdir(parents=True, exist_ok=True)
        atomic_file.write_bytes(path, data)
        return path

    def discover(self):
        def run(args, **kwargs):
            self.assertEqual(args, ['/usr/bin/lsinitcpio', '-l', str(self.root / 'boot/generated-initrd')])
            return subprocess.CompletedProcess(args, 0, self.listing, '')
        return boot.discover_boot_files(self.root, self.release, run=run, require_root_owner=False)

    def test_discovery_uses_the_generated_preset_and_exact_running_kernel(self):
        self.assertEqual(self.discover(), (self.root / 'boot/generated-kernel', self.root / 'boot/generated-initrd'))
        self.write('/boot/generated-kernel', b'other kernel')
        with self.assertRaisesRegex(ValueError, 'does not match'):
            self.discover()

    def test_staging_requires_the_owned_source_and_keeps_generated_output_exact(self):
        source = self.root / 'usr/lib/modules' / self.release / 'vmlinuz'
        targets = [self.root / ('run/seeddesk-boot-' + name) for name in ('vmlinuz', 'initrd')]
        targets[0].parent.mkdir()
        for kernel_owner, builtin_owner in (('linux', 'linux'), ('foreign-kernel', 'linux'),
                                            (None, 'linux'), ('linux', 'foreign-kernel'), ('linux', None)):
            commands = []
            def run(args, **kwargs):
                commands.append(args)
                self.assertTrue(kwargs['check'])
                if args[0] == '/usr/bin/lsinitcpio':
                    return subprocess.CompletedProcess(args, 0, self.listing, '')
                self.assertEqual(args[:2], ['/usr/bin/pacman', '-Qqo'])
                self.assertIn(args[2], (str(source), str(self.builtin_file)))
                owner = kernel_owner if args[2] == str(source) else builtin_owner
                if owner is None:
                    raise subprocess.CalledProcessError(1, args, stderr='unowned')
                return subprocess.CompletedProcess(args, 0, owner + '\n', '')
            for target in targets:
                target.unlink(missing_ok=True)
                atomic_file.write_text(target, 'previous staging')
            with self.subTest(kernel_owner=kernel_owner, builtin_owner=builtin_owner):
                if kernel_owner == builtin_owner == 'linux':
                    boot.stage_boot_files(self.root, self.release, run=run, require_root_owner=False)
                    self.assertEqual([target.readlink() for target in targets],
                                     [self.root / 'boot/generated-kernel', self.root / 'boot/generated-initrd'])
                else:
                    with self.assertRaises((ValueError, subprocess.CalledProcessError)):
                        boot.stage_boot_files(self.root, self.release, run=run, require_root_owner=False)
                    self.assertEqual([target.read_text() for target in targets], ['previous staging'] * 2)
            self.assertEqual(commands[1], ['/usr/bin/pacman', '-Qqo', str(source)])
            if kernel_owner == 'linux':
                self.assertEqual(commands[2], ['/usr/bin/pacman', '-Qqo', str(self.builtin_file)])
            self.assertEqual(len(commands), 3 if kernel_owner == 'linux' else 2)
        self.write('/boot/generated-kernel', b'wrong generated bytes')
        with self.assertRaisesRegex(ValueError, 'does not match'), mock.patch.object(subprocess, 'run') as query:
            boot.stage_boot_files(self.root, self.release, run=query, require_root_owner=False)
        query.assert_not_called()

    def test_root_drivers_may_be_loadable_built_in_or_mixed_for_the_same_kernel(self):
        builtin_paths = {'virtio_blk': 'kernel/drivers/block/virtio_blk.ko',
                         'btrfs': 'kernel/fs/btrfs/btrfs.ko'}
        for builtins in ((), ('virtio_blk',), ('btrfs',), ('virtio_blk', 'btrfs')):
            for suffix in ('', '.zst', '.xz', '.gz'):
                with self.subTest(builtins=builtins, suffix=suffix):
                    self.listing = '/usr/lib/modules/' + self.release + '/kernel/other.ko\n'
                    self.listing += ''.join('/usr/lib/modules/' + self.release + '/' + path + suffix + '\n'
                                            for name, path in builtin_paths.items() if name not in builtins)
                    atomic_file.write_text(self.builtin_file, 'kernel/fs/ext4/ext4.ko\n' + ''.join(
                        builtin_paths[name] + '\n' for name in builtins))
                    self.assertEqual(self.discover(),
                                     (self.root / 'boot/generated-kernel', self.root / 'boot/generated-initrd'))
        self.listing = self.listing.replace(self.release, 'other-release')
        with self.assertRaisesRegex(ValueError, 'does not match the running kernel'):
            self.discover()

    def test_builtin_metadata_requires_the_exact_driver_paths_and_trusted_release_file(self):
        self.listing = '/usr/lib/modules/' + self.release + '/kernel/other.ko\n'
        for builtin in ('kernel/other/virtio_blk.ko\nkernel/fs/btrfs/btrfs.ko\n',
                        'kernel/drivers/block/virtio_blk.ko\nkernel/fs/other/btrfs.ko\n',
                        'kernel/drivers/block/virtio_blk.ko.extra\nkernel/fs/btrfs/btrfs.ko\n'):
            atomic_file.write_text(self.builtin_file, builtin)
            with self.subTest(builtin=builtin), self.assertRaisesRegex(ValueError, 'missing root-storage driver'):
                self.discover()
        atomic_file.write_text(self.builtin_file, 'kernel/drivers/block/virtio_blk.ko\nkernel/fs/btrfs/btrfs.ko\n')
        self.builtin_file.chmod(0o666)
        with self.assertRaisesRegex(ValueError, 'untrusted'):
            self.discover()
        self.builtin_file.chmod(0o644)
        old_release = self.write('/usr/lib/modules/other-release/modules.builtin', self.builtin_file.read_bytes())
        self.builtin_file.unlink()
        with self.assertRaises(FileNotFoundError):
            self.discover()
        self.builtin_file.symlink_to(old_release)
        with self.assertRaisesRegex(ValueError, 'untrusted'):
            self.discover()

    def test_a_failed_driver_check_retains_its_raw_inputs(self):
        self.listing = self.listing.replace('/virtio_blk.ko.zst', '/unrelated.ko.zst')
        with mock.patch('sys.stderr', new_callable=io.StringIO) as output:
            with self.assertRaisesRegex(ValueError, 'missing root-storage driver virtio_blk'):
                self.discover()
        prefix = 'Boot validation inputs: '
        self.assertTrue(output.getvalue().startswith(prefix))
        self.assertEqual(json.loads(output.getvalue()[len(prefix):]), {
            'release': self.release, 'initramfs': str(self.root / 'boot/generated-initrd'),
            'initramfs_listing': self.listing, 'builtin_file': str(self.builtin_file),
            'builtin_listing': self.builtin_file.read_text(),
        })

    def test_an_unsafe_file_or_parent_never_falls_back(self):
        path = self.root / 'boot/generated-kernel'
        path.chmod(0o666)
        with self.assertRaisesRegex(ValueError, 'untrusted'):
            self.discover()
        path.chmod(0o644)
        path.unlink()
        path.symlink_to(self.root / 'usr/lib/modules' / self.release / 'vmlinuz')
        with self.assertRaisesRegex(ValueError, 'untrusted'):
            self.discover()
        path.unlink()
        self.write('/boot/generated-kernel', b'authored kernel bytes')
        path.parent.chmod(0o777)
        with self.assertRaisesRegex(ValueError, 'untrusted'):
            self.discover()

    def test_other_kernel_modules_missing_root_drivers_and_dynamic_presets_refuse(self):
        for listing in (self.listing.replace(self.release, 'other-release'),
                        self.listing.replace('/btrfs.ko.zst', '/other.ko.zst'),
                        self.listing + self.listing.replace(self.release, 'other-release')):
            self.listing, previous = listing, self.listing
            with self.subTest(listing=listing), self.assertRaises(ValueError):
                self.discover()
            self.listing = previous
        for preset in ('ALL_kver="$(touch /unexpected)"\ndefault_image="/boot/initrd"\n',
                       'ALL_kver="/boot/kernel"\n',
                       'ALL_kver="/boot/kernel"\nALL_kver="/boot/other"\ndefault_image="/boot/initrd"\n'):
            with self.subTest(preset=preset), self.assertRaises(ValueError):
                boot.preset_paths(preset)


class HostManifestTests(unittest.TestCase):
    def test_frozen_sync_database_is_digest_bound_and_refuses_symlinks(self):
        record, _, _ = package(provides=("lib:libsample.so.1",))
        parsed, data = database([record])
        root = _temp_dir(self)
        path = root / "core.db"
        atomic_file.write_bytes(path, data)
        result = resolver.freeze_sync_database(path, "core", require_root_owner=False)
        self.assertIsNone(result.pin.date)
        self.assertEqual(result.records, parsed.records)
        self.assertEqual(result.pin.sha256, store.digest(data))
        link = root / "link.db"
        link.symlink_to(path)
        with self.assertRaisesRegex(resolver.ResolutionError, "untrusted"):
            resolver.freeze_sync_database(link, "core", require_root_owner=False)
    def test_declared_roots_add_the_installed_runtime_dependency_closure(self):
        library = resolver.HostPackage("library", "1.0-1", ("dependency>=1.0",))
        dependency = resolver.HostPackage("dependency", "1.0-1", ("loader",))
        loader = resolver.HostPackage("glibc", "1.0-1", (), ("loader",))
        unrelated = resolver.HostPackage("unrelated", "2.0-1")
        result = resolver.capture_manifest(("library",), (unrelated, library, loader, dependency), compare=compare)
        self.assertEqual(result, (dependency, loader, library))
        other_unrelated = replace(unrelated, version="1:1.0-1")
        self.assertEqual(resolver.capture_manifest(("library",), (other_unrelated, library, loader, dependency), compare=compare), result)

    def test_missing_and_ambiguous_installed_dependencies_refuse_the_manifest(self):
        library = resolver.HostPackage("library", "1.0-1", ("virtual",))
        with self.assertRaisesRegex(resolver.ResolutionError, "no unique provider"):
            resolver.capture_manifest(("library",), (library,), compare=compare)
        providers = tuple(resolver.HostPackage(name, "1.0-1", provides=("virtual",)) for name in ("first", "second"))
        with self.assertRaisesRegex(resolver.ResolutionError, "no unique provider"):
            resolver.capture_manifest(("library",), (library, *providers), compare=compare)
        with self.assertRaisesRegex(resolver.ResolutionError, "not installed"):
            resolver.capture_manifest(("missing",), (library,), compare=compare)

    def test_recipe_needs_resolve_through_one_mapping_and_unknown_needs_fail(self):
        class Requirements:
            backend = "pacman"
            def names_for_needs(self, needs):
                names = {"c-library": "glibc", "device-library": "systemd-libs"}
                try:
                    return tuple(names[need] for need in needs)
                except KeyError as error:
                    raise ValueError("unknown need") from error
        self.assertEqual(resolver.provider_names(Requirements(), ("device-library", "c-library")), ("glibc", "systemd-libs"))
        with self.assertRaisesRegex(resolver.ResolutionError, "no host package mapping"):
            resolver.provider_names(Requirements(), ("unknown",))
        class Inapplicable:
            backend = "pacman"
            def names_for_needs(self, needs):
                return () if needs == ("missing",) else ("glibc",)
        with self.assertRaisesRegex(resolver.ResolutionError, "no host package mapping"):
            resolver.provider_names(Inapplicable(), ("c-library", "missing"))
        document = json.loads((Path(__file__).resolve().parents[2] / "config/host-requirements.json").read_text())
        declared = {need["id"] for need in document["needs"]}
        self.assertFalse(set(NATIVE_LIBRARY_NEEDS) - declared)
        profile = next(value for value in document["profiles"] if value["id"] == "arch")
        self.assertTrue(all("name" in profile["packages"][need] for need in NATIVE_LIBRARY_NEEDS))
        self.assertTrue({"qr-reader-runtime", "qr-reader-support", "qr-reader-image-support",
                         "qr-reader-compression-support"}.issubset(NATIVE_LIBRARY_NEEDS))
        requirements = arch_guest.profile()
        self.assertTrue({"zxing-cpp", "zint", "libpng", "zlib"}.issubset(
            resolver.provider_names(requirements)))

    def test_installed_metadata_ignores_build_and_install_dates(self):
        root = _temp_dir(self)
        entry = root / "library-1.0-1"
        entry.mkdir()
        text = "%NAME%\nlibrary\n%VERSION%\n1.0-1\n%DEPENDS%\nother\n%BUILDDATE%\n1\n%INSTALLDATE%\n2\n"
        atomic_file.write_text(entry / "desc", text)
        first = resolver.read_installed_database(root, require_root_owner=False)
        atomic_file.write_text(entry / "desc", text.replace("%BUILDDATE%\n1", "%BUILDDATE%\n2000"))
        self.assertEqual(resolver.read_installed_database(root, require_root_owner=False), first)
        (entry / "desc").unlink()
        (entry / "desc").symlink_to(root / "elsewhere")
        with self.assertRaisesRegex(resolver.ResolutionError, "untrusted"):
            resolver.read_installed_database(root, require_root_owner=False)

    def test_installed_metadata_accepts_only_unmapped_host_root_in_a_user_namespace(self):
        self.assertTrue(resolver._immutable_root_owner(0, 65534, "1000 1000 1\n"))
        self.assertTrue(resolver._immutable_root_owner(65534, 65534, "1000 1000 1\n"))
        self.assertFalse(resolver._immutable_root_owner(65534, 65534, "0 0 4294967295\n"))
        self.assertFalse(resolver._immutable_root_owner(1000, 65534, "1000 1000 1\n"))
        self.assertFalse(resolver._immutable_root_owner(65534, 65534, None))

        root = Path("/var/lib/pacman/local")
        entry = root / "library-1.0-1"
        desc = entry / "desc"

        def fake_lstat(path):
            if path == Path("/"):
                return SimpleNamespace(st_mode=stat.S_IFDIR | 0o755, st_uid=1000)
            if path == desc:
                return SimpleNamespace(st_mode=stat.S_IFREG | 0o644, st_uid=65534, st_size=128)
            return SimpleNamespace(st_mode=stat.S_IFDIR | 0o755, st_uid=65534)

        text = "%NAME%\nlibrary\n%VERSION%\n1.0-1\n"
        with mock.patch.object(resolver, "_root_owner_context", return_value=(65534, "1000 1000 1\n")), \
             mock.patch.object(Path, "lstat", fake_lstat), \
             mock.patch.object(Path, "iterdir", return_value=iter([entry])), \
             mock.patch.object(Path, "read_text", return_value=text):
            packages = resolver.read_installed_database(root)
        self.assertEqual([package.name for package in packages], ["library"])

    def test_sync_metadata_uses_the_same_namespace_owner_rule(self):
        path = Path("/var/lib/pacman/sync/core.db")

        def fake_lstat(candidate):
            if candidate == Path("/"):
                return SimpleNamespace(st_mode=stat.S_IFDIR | 0o755, st_uid=1000)
            if candidate == path:
                return SimpleNamespace(st_mode=stat.S_IFREG | 0o644, st_uid=65534)
            return SimpleNamespace(st_mode=stat.S_IFDIR | 0o755, st_uid=65534)

        with mock.patch.object(resolver, "_root_owner_context", return_value=(65534, "1000 1000 1\n")), \
             mock.patch.object(Path, "lstat", fake_lstat), \
             mock.patch("builtins.open", mock.mock_open(read_data=b"database")), \
             mock.patch.object(resolver, "authenticate_database", return_value="authenticated"):
            result = resolver.freeze_sync_database(path, "core")
        self.assertEqual(result, "authenticated")

    def test_only_the_sandboxs_own_tmpfs_folders_may_lie_above_the_databases(self):
        tmpfs, ext4 = resolver.TMPFS_MAGIC, 0xef53
        sandbox, host = "1000 1000 1\n", "0 0 4294967295\n"
        database = Path("/var/lib/pacman/local")
        scaffolding = {Path("/var"), Path("/var/lib"), Path("/var/lib/pacman")}
        for case, owner, mode, kind, uid_map, database_owner, accepted in (
                ("job sandbox", 1000, 0o755, tmpfs, sandbox, 65534, True),
                ("planning sandbox", 1000, 0o700, tmpfs, sandbox, 65534, True),
                ("caller's folder on disk", 1000, 0o755, ext4, sandbox, 65534, False),
                ("another account's folder", 1001, 0o755, tmpfs, sandbox, 65534, False),
                ("group writable", 1000, 0o775, tmpfs, sandbox, 65534, False),
                ("world writable", 1000, 0o757, tmpfs, sandbox, 65534, False),
                ("outside a sandbox", 1000, 0o755, tmpfs, host, 0, False),
                ("caller's own database", 1000, 0o755, tmpfs, sandbox, 1000, False)):
            def fake_lstat(path):
                if path in scaffolding:
                    return SimpleNamespace(st_mode=stat.S_IFDIR | mode, st_uid=owner)
                return SimpleNamespace(st_mode=stat.S_IFDIR | 0o755, st_uid=database_owner)
            with self.subTest(case=case), \
                 mock.patch.object(resolver.os, "geteuid", return_value=1000), \
                 mock.patch.object(resolver, "filesystem_type", return_value=kind), \
                 mock.patch.object(Path, "lstat", fake_lstat):
                if accepted:
                    resolver._require_trusted_parents(database, (65534, uid_map), "untrusted parent")
                else:
                    with self.assertRaisesRegex(resolver.ResolutionError, "untrusted parent"):
                        resolver._require_trusted_parents(database, (65534, uid_map), "untrusted parent")

    def test_version_order_is_pacmans_including_epochs_and_pkgrel(self):
        calls = []
        def run(args, **kwargs):
            calls.append(args)
            self.assertEqual(kwargs["env"]["LC_ALL"], "C")
            return subprocess.CompletedProcess(args, 0, "1\n", "")
        self.assertEqual(resolver.pacman_compare("2:1.0-1", "1:3.6-1", run=run), 1)
        self.assertEqual(calls, [["/usr/bin/vercmp", "2:1.0-1", "1:3.6-1"]])
        def no_order(args, **kwargs):
            return subprocess.CompletedProcess(args, 0, "unknown\n", "")
        with self.assertRaisesRegex(resolver.ResolutionError, "returned no ordering"):
            resolver.pacman_compare("1.0-1", "1.0", run=no_order)
        with self.assertRaisesRegex(resolver.ResolutionError, "invalid pacman version"):
            resolver.pacman_compare("1.0;false", "1.0", run=run)


class BaseDiskTests(unittest.TestCase):
    """The Arch base disk: installed from the dated medium and the snapshot alone."""

    def setUp(self):
        self.shell, _, _ = package("shell", provides=("sh",))
        self.other_shell, _, _ = package("other-shell", provides=("sh",))
        self.tool, _, _ = package("tool", depends=("sh",))
        self.library, _, _ = package("library", provides=("libsample.so=1-64",))
        self.fixture, _, _ = package("fixture", depends=("libsample.so=1-64",))
        self.snapshot, _ = database([self.shell, self.other_shell, self.tool, self.library, self.fixture])
        self.trust = dict(TRUST_FILES)

    def base(self, names, snapshots=None):
        return resolver.resolve_base(snapshots or (self.snapshot,), packages=names, keyring=KEYRING,
                                     recipe_identity={"fixture": True}, compare=compare)

    def test_a_named_package_settles_a_virtual_dependency_and_nothing_else_enters(self):
        plan = self.base(("tool", "shell"))
        self.assertEqual([value.record.name for value in plan.packages], ["shell", "tool"])
        self.assertEqual((plan.host, plan.bootstrap, plan.date), ((), (), DATE))
        self.assertEqual(plan.vm_image, self.base(("shell", "tool", "tool")).vm_image)

    def test_an_unnamed_choice_a_missing_package_or_no_package_refuses(self):
        with self.assertRaisesRegex(resolver.ResolutionError, "dependency sh has no unique compatible provider"):
            self.base(("tool",))
        with self.assertRaisesRegex(resolver.ResolutionError, "absent has no authenticated record"):
            self.base(("absent",))
        with self.assertRaisesRegex(resolver.ResolutionError, "names no packages"):
            self.base(())
        undated, _ = database([self.shell], date=None)
        with self.assertRaisesRegex(resolver.ResolutionError, "one coherent Archive date"):
            self.base(("shell",), (undated,))

    def test_the_guest_transaction_keeps_every_base_package_as_its_floor(self):
        floor = resolver.installed_floor(self.base(("tool", "shell")))
        self.assertEqual(floor, (resolver.HostPackage("shell", "1.0-1", (), ("sh",)),
                                 resolver.HostPackage("tool", "1.0-1", ("sh",), ())))
        guest = resolver.resolve((host(self.library),), (self.snapshot,), guest_packages=("fixture",),
                                 bootstrap=floor, keyring=KEYRING, recipe_identity={}, compare=compare)
        self.assertEqual({value.record.name for value in guest.packages}, {"fixture", "library", "shell", "tool"})

    def test_the_base_inputs_name_the_disk_and_every_input_changes_them(self):
        digest = store.digest(store.canonical(arch_guest.base_inputs()))
        self.assertEqual(arch_guest.BASE_INPUTS_SHA256, digest)
        self.assertEqual(arch_guest.ARCH.base_inputs_sha256, digest)
        self.assertEqual(arch_guest.ARCH.base_image_name, f"arch-base-{digest[:16]}-x86_64.qcow2")
        self.assertIs(core.base_image_builder(arch_guest.ARCH), arch_guest.ARCH)
        # The medium is the Archive's dated copy, which it keeps for every month.
        self.assertTrue(arch_guest.ISO_URL.startswith("https://archive.archlinux.org/iso/2026.10.01/"))
        for name, value in (("ISO_SHA256", "e" * 64), ("ISO_KERNEL", ("/k", "e" * 64)),
                            ("ISO_COMMAND_LINE", "archisobasedir=arch"), ("BASE_PACKAGES", ("base",)),
                            ("BASE_SERVICES", ("sshd.service",)), ("DATABASES", ()), ("BASE_DISK_SIZE", "8G"),
                            ("SIGNATURE_REFERENCE_TIME", REFERENCE + 1)):
            with self.subTest(changed=name), mock.patch.object(arch_guest, name, value):
                self.assertNotEqual(store.digest(store.canonical(arch_guest.base_inputs())), digest)

    def test_the_installer_installs_exactly_the_plan_from_the_store_with_its_own_frozen_trust(self):
        from vm_acceptance.guest_facts import GuestHostKey
        plan = self.base(("tool", "shell"))
        rendered = arch_guest.render_installer_config(
            "ssh-ed25519 fixture comment", plan, self.trust,
            host_key=GuestHostKey(private="authored private key\n", public="ssh-ed25519 authored-host"))
        self.assertTrue(rendered.startswith("#cloud-config\n"))
        document = json.loads(rendered.split("\n", 1)[1])
        script = document["runcmd"][0]
        writes = {row["path"]: row for row in document["write_files"]}
        configuration = writes[arch_guest.INSTALLER_PACMAN_CONFIG]["content"]
        self.assertIn(f"GPGDir = {arch_guest.INSTALLER_KEYRING}\n", configuration)
        self.assertIn("SigLevel = PackageRequired PackageTrustedOnly DatabaseNever\n", configuration)
        self.assertIn(f"Server = http://10.0.2.100/arch/{plan.vm_image}/seeddesk\n", configuration)
        for name, data in self.trust.items():
            import base64
            self.assertEqual(base64.b64decode(writes["/usr/share/pacman/keyrings/" + name]["content"]), data)
        self.assertEqual(document["users"][0]["ssh_authorized_keys"], ["ssh-ed25519 fixture comment"])
        self.assertEqual(document["ssh_keys"]["ed25519_public"], "ssh-ed25519 authored-host")
        keyring = arch_guest.INSTALLER_KEYRING
        moment = release_signatures.faked_system_time(arch_guest.SIGNATURE_REFERENCE_TIME)
        steps = [f"rm -rf {keyring}", f"'faked-system-time {moment}' > {keyring}/gpg.conf.new",
                 f"pacman-key --gpgdir {keyring} --init", f"pacman-key --gpgdir {keyring} --populate archlinux",
                 f"echo '{plan.database_resource().sha256}  /mnt/var/lib/pacman/sync/seeddesk.db' | sha256sum --check --strict",
                 f"pacstrap -C {arch_guest.INSTALLER_PACMAN_CONFIG} -G -M /mnt shell tool\n",
                 "systemd-firstboot --root=/mnt --locale=C.UTF-8 --keymap=us --timezone=UTC --hostname=archlinux",
                 "arch-chroot /mnt grub-install --target=i386-pc /dev/vda",
                 "systemctl --root=/mnt enable " + " ".join(arch_guest.BASE_SERVICES),
                 "test -e /mnt/etc/pacman.d/gnupg || ls /mnt/etc/ssh/ssh_host_*", "umount -R /mnt",
                 "mv -- /run/seeddesk-cache-ready.new /run/seeddesk-cache-ready"]
        positions = [script.index(step) for step in steps]
        self.assertEqual(positions, sorted(positions))
        # The live system's own keyring is never used.
        self.assertNotIn("pacman-key --init", script)
        # The template the inputs digest covers carries no real plan or key.
        template = arch_guest.render_installer_config("PUBLIC_KEY")
        for placeholder in ("BASE_KEY", "BASE_DATABASE_SHA256", "BASE_PACKAGE_NAMES", "ARCHLINUX.GPG_BASE64",
                            "CACHE_READY_MARKER", "CACHE_FAILURE_MARKER"):
            self.assertIn(placeholder, template)

    def test_the_base_installer_reaches_only_the_store_and_seals_the_plan(self):
        from vm_acceptance import configuration
        plan = self.base(("tool", "shell"))
        with tempfile.TemporaryDirectory() as directory, \
             mock.patch.object(configuration, "CACHE", Path(directory)), \
             mock.patch.object(arch_guest, "authenticated_snapshots", return_value=(self.snapshot,)), \
             mock.patch.object(arch_guest, "base_plan", return_value=plan), \
             mock.patch.object(core, "pinned_file", side_effect=lambda path, *_: path) as medium, \
             mock.patch.object(arch_guest, "extract_medium_file", side_effect=lambda _, __, target: target), \
             mock.patch.object(arch_guest.ArchiveBackend, "fill_store", return_value=True) as fill, \
             mock.patch.object(store, "bootstrap_files", return_value=self.trust), \
             mock.patch.object(store, "serve_command", return_value=["authored-store"]):
            work = Path(directory) / "work"
            installer = arch_guest.ARCH.base_installer(work)
            medium.assert_called_once_with(Path(directory) / "arch-inputs/archlinux-2026.10.01-x86_64.iso",
                                           arch_guest.ISO_URL, arch_guest.ISO_SHA256, "pinned Arch installation medium")
            served = fill.call_args.args[0].config
            self.assertEqual({resource.target for resource in served.resources},
                             {*(resource.target for resource in plan.resources(arch_guest.ORIGIN)),
                              plan.database_resource().target})
            self.assertEqual(served.reference_time, arch_guest.SIGNATURE_REFERENCE_TIME)
            self.assertEqual((installer.kernel, installer.initrd), (work / "installer-vmlinuz", work / "installer-initrd"))
            self.assertEqual((installer.command_line, installer.disk_size), (arch_guest.ISO_COMMAND_LINE, arch_guest.BASE_DISK_SIZE))
            self.assertEqual(installer.packages, tuple(value.record.identity() for value in plan.packages))
            netdev = installer.netdev(2222)
            self.assertTrue(netdev.startswith("user,id=net0,restrict=on,hostfwd=tcp:127.0.0.1:2222-:22,guestfwd="))
            self.assertIn(f"arch/{plan.vm_image}/seeddesk", installer.user_data("ssh-ed25519 key", None))

    def test_medium_files_are_held_to_their_pins(self):
        member = ("/arch/boot/x86_64/vmlinuz-linux", store.digest(b"authored kernel"))
        calls = []

        def isoinfo(command, *, stdout, **_):
            calls.append(command)
            stdout.write(b"authored kernel")
            return subprocess.CompletedProcess(command, 0, stderr="")
        target = _temp_dir(self) / "kernel"
        with mock.patch.object(arch_guest.shutil, "which", return_value="/usr/bin/isoinfo"), \
             mock.patch.object(arch_guest.subprocess, "run", side_effect=isoinfo):
            self.assertEqual(arch_guest.extract_medium_file(Path("medium.iso"), member, target), target)
            self.assertEqual(calls, [["isoinfo", "-R", "-i", "medium.iso", "-x", member[0]]])
            with self.assertRaisesRegex(store.StoreError, "does not hold the expected /arch/boot/x86_64/vmlinuz-linux"):
                arch_guest.extract_medium_file(Path("medium.iso"), (member[0], "f" * 64), target)
        with mock.patch.object(arch_guest.shutil, "which", return_value=None), \
             self.assertRaisesRegex(core.HostUnavailable, "isoinfo is missing"):
            arch_guest.extract_medium_file(Path("medium.iso"), member, target)
