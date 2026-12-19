"""Installed claim recovery against root-owned profile and builder fixtures."""

import contextlib, io, sys
from dataclasses import replace
from pathlib import Path
from unittest.mock import patch
root = Path(sys.argv[1])
sys.path.insert(0, str(root / 'root/scripts'))
import host_dependency_packages as packages
import host_power_access, host_requirements
declared = host_requirements.load_profiles(root)
# A profile declaring a gap never assembled claims, so recovery skips it; the
# rest of each backend's recovery is checked with its gaps exempted.
def assemblable(requirements):
    return replace(requirements, packages=tuple(
        replace(package, gap=None, not_applicable=package.gap) if package.gap is not None else package
        for package in requirements.packages))
profiles = {name: assemblable(requirements) for name, requirements in declared.items()}
account = host_power_access.Account('seedtest', 1000)
def unavailable(*args, **kwargs):
    raise host_requirements.HostDistributionUnavailable('fixture unknown host identity')
for name, backend in host_requirements.BACKENDS.items():
    requirements = next(profile for profile in profiles.values() if profile.backend == name)
    for tier in host_requirements.TIERS:
        for enabled in (False, True):
            wanted = packages.claims(requirements, tier, root=root, account=account, apparmor=enabled)
            inventory = {claim.name: packages.InstalledClaim(claim.version, ', '.join(claim.dependencies))
                         for claim in wanted}
            calls = []
            def installed(names, selected):
                calls.append(selected)
                assert set(packages.CLAIMS.values()) <= set(names)
                if selected == name:
                    return inventory
                raise host_requirements.RequirementsError('foreign database cannot be read')
            arguments = ['--root', str(root), 'check', '--tier', tier, '--quiet', '--installed-only']
            if declared != profiles and any(package.gap is not None for package in declared[requirements.profile_id].in_tiers(host_requirements.tiers_for(tier))):
                with patch.object(host_requirements, 'load', side_effect=unavailable), \
                     patch.object(packages, 'installed_claims', side_effect=installed), \
                     patch.object(packages, 'apparmor_enabled', return_value=enabled), \
                     patch.object(host_power_access, 'invoking_account', return_value=account), \
                     contextlib.redirect_stderr(io.StringIO()):
                    assert packages.main(arguments) == host_requirements.MISSING_STATUS
                calls.clear()
            with patch.object(host_requirements, 'load', side_effect=unavailable), \
                 patch.object(host_requirements, 'load_profiles', return_value=profiles), \
                 patch.object(packages, 'installed_claims', side_effect=installed), \
                 patch.object(packages, 'apparmor_enabled', return_value=enabled), \
                 patch.object(host_power_access, 'invoking_account', return_value=account), \
                 patch.object(backend, 'pulse_policy', return_value=False), \
                 patch.object(packages, 'access_failures', return_value=[]), \
                 contextlib.redirect_stderr(io.StringIO()):
                assert packages.main(arguments) == 0
                assert set(calls) == set(host_requirements.BACKENDS)
                # A declared grant the host does not have keeps root work due.
                with patch.object(packages, 'access_failures', return_value=['fixture grant']):
                    assert packages.main(arguments) == host_requirements.MISSING_STATUS
                # A hold on an unchanged installed package needs no root work.
                original = inventory[wanted[0].name]
                inventory[wanted[0].name] = replace(original, held=True)
                assert packages.main(arguments) == 0
                for damaged in (replace(original, version='old'),
                                replace(original, dependencies='missing-fixture'),
                                replace(original, configured=False)):
                    inventory[wanted[0].name] = damaged
                    assert packages.main(arguments) == host_requirements.MISSING_STATUS
                inventory[wanted[0].name] = original
                # The same kernel-capability change still makes root work due.
                with patch.object(packages, 'apparmor_enabled', return_value=not enabled):
                    assert packages.main(arguments) == host_requirements.MISSING_STATUS
                kernel = packages.kernel_files(root)
                changed = tuple((path, text + '\n# changed fixture payload\n') for path, text in kernel)
                with patch.object(packages, 'kernel_files', return_value=changed):
                    assert packages.main(arguments) == host_requirements.MISSING_STATUS
                removed = inventory.pop(wanted[0].name)
                assert packages.main(arguments) != 0
                inventory[wanted[0].name] = removed
                # A second claim database is ambiguous even if it is stale.
                with patch.object(packages, 'installed_claims', return_value=inventory):
                    assert packages.main(arguments) == 1
                with patch.object(packages, 'installed_claims', return_value={}):
                    assert packages.main(arguments) == host_requirements.MISSING_STATUS
                with patch.object(packages, 'installed_claims', side_effect=OSError('unreadable')):
                    assert packages.main(arguments) == 1
                with patch.object(packages, 'apparmor_enabled', side_effect=OSError('unreadable capability')):
                    assert packages.main(arguments) == 1
                # No non-recovery command may infer a profile from inventory.
                calls.clear()
                assert packages.main(['--root', str(root), 'check', '--tier', tier]) == 1
                assert packages.main(['--root', str(root), 'build', '--tier', tier, '--output', '/fixture']) == 1
                assert packages.main(['--root', str(root), 'backend']) == 1
                assert calls == []
