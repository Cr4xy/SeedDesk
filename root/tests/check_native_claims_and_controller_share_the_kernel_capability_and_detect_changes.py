"""Root-owned component fixture invoked through a process interface."""

import contextlib, io, json, sys, tarfile, types
from dataclasses import replace
from pathlib import Path
from unittest.mock import patch
root, host = map(Path, sys.argv[1:])
sys.path.insert(0, str(root / 'root/scripts'))
sys.path.insert(0, str(root / 'root/setup'))
import host_dependency_packages as packages
import host_power_access, host_requirements, root_work_status
import host_privileged_service, host_spawner, root_setup_account
enabled = packages.apparmor_enabled(root, host)
account = host_power_access.Account('seedtest', 1000)
profile_path = 'etc/apparmor.d/seeddesk-host-userns'
wrapper_path = 'usr/lib/seeddesk/userns/seeddesk-userns-exec'
for profile in ('ubuntu-24.04', 'arch'):
    requirements = host_requirements.load(root, profile=profile)
    variants = [packages.claims(requirements, 'install', root=root, account=account,
                               apparmor=state)[0] for state in (False, True)]
    absent, present = variants
    assert absent.dependencies == present.dependencies
    assert absent.version != present.version
    assert dict(absent.files) == {path: text for path, text in present.files if path != profile_path}
    assert dict(present.files)[profile_path] == (root / 'root/package/userns/seeddesk-host-userns').read_text()
    assert absent.payload_mode(wrapper_path) == present.payload_mode(wrapper_path) == 0o700
    assert absent.file_access == present.file_access == ((wrapper_path, account.uid, 'r-x'),)
    # Exercise real native extraction data, without compiling or running a spawner.
    for state, variant in enumerate(variants):
        claim = replace(variant, native_root=None)
        directory = host / f'{claim.backend}-{state}'
        if claim.backend == 'dpkg':
            stage = packages.host_requirements.BACKENDS["dpkg"].stage_claim(claim, directory)
            assert (stage / profile_path).exists() == bool(state)
            assert (stage / wrapper_path).read_bytes() == dict(claim.files)[wrapper_path].encode()
            assert (stage / wrapper_path).stat().st_mode & 0o777 == 0o700
            assert not state or (stage / profile_path).stat().st_mode & 0o777 == 0o644
        else:
            with tarfile.open(packages.build(claim, directory)) as archive:
                names = archive.getnames()
                assert (profile_path in names) == bool(state)
                assert archive.getmember(wrapper_path).mode == 0o700
                assert not state or archive.getmember(profile_path).mode == 0o644
    wanted = variants[int(enabled)]
    # Exercise the account setup caller before any native build or transfer.
    # Its selected claim must match the live verification and controller policy.
    class Prepared(Exception):
        pass
    with patch.object(host_requirements, 'load', return_value=requirements), \
         patch.object(packages, 'installed_claims', return_value={}), \
         patch.object(host_power_access, 'invoking_account', return_value=account), \
         patch.object(packages, 'apparmor_enabled', return_value=enabled), \
         patch.object(host_spawner, 'binary'), \
         patch.object(host_privileged_service, 'census_binary'), \
         patch.object(root_setup_account.subprocess, 'run'), \
         patch.object(packages, 'verify_host_files', side_effect=Prepared) as prepared:
        try:
            root_setup_account.prepare(root, 'install', types.SimpleNamespace(keep_pulseaudio=False, accept_known_advisories=False, accept_unreadable_audits=False),
                                       io.BytesIO(), package_due=True)
        except Prepared:
            pass
        else:
            raise AssertionError('setup did not prepare its native claims')
        assert prepared.call_args.args[0] == (wanted,)
    for installed_state in (False, True):
        installed = variants[int(installed_state)]
        inventory = {installed.name: packages.InstalledClaim(installed.version, ', '.join(installed.dependencies))}
        with patch.object(host_requirements, 'load', return_value=requirements), \
             patch.object(packages, 'installed_claims', return_value=inventory), \
             patch.object(host_power_access, 'invoking_account', return_value=account), \
             patch.object(packages, 'apparmor_enabled', return_value=enabled), \
             patch.object(root_work_status, 'protected_record', return_value=None), \
             patch.object(packages, 'access_failures', return_value=[]), \
             contextlib.redirect_stderr(io.StringIO()):
            result = packages.main(['--root', str(root), 'check', '--tier', 'install', '--quiet', '--installed-only'])
            assert result == (0 if installed_state == enabled else host_requirements.MISSING_STATUS)
            if installed_state != enabled:
                status = root_work_status.status(root, 'install')
                assert status.package_due and 'sudo make run-fast' in status.reason
        assert packages.buildable_claims((wanted,), inventory) == (wanted,)
print(json.dumps(enabled))
