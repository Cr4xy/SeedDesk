"""Root-owned component fixture invoked through a process interface."""

import json, subprocess, sys
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch
root = Path(sys.argv[1])
sys.path.insert(0, str(root / 'root/scripts'))
import host_requirements, root_setup_account
current = {'due': False, 'package_due': False, 'selected': True}
for identity in ({'ID': 'seeddesk-unrecognised'}, {'ID': 'arch'}):
    profiles = host_requirements.validated_profiles(host_requirements._read(root))
    if identity['ID'] == 'arch':
        profiles['fixture-ambiguous'] = profiles['arch']
    with patch.object(host_requirements, 'read_os_release', return_value=identity), \
         patch.object(host_requirements, 'validated_profiles', return_value=profiles), \
         patch.object(root_setup_account.subprocess, 'run', side_effect=AssertionError('no installed shortcut')):
        try:
            root_setup_account.status(root, 'install')
        except host_requirements.HostDistributionUnavailable as error:
            assert 'host distribution' in str(error)
        else:
            raise AssertionError('explicit setup accepted an unavailable host identity')
for tier in ('install', 'development'):
    with patch.object(host_requirements, 'load', return_value=SimpleNamespace(validated=True)) as selected, \
         patch.object(root_setup_account.subprocess, 'run',
                      return_value=subprocess.CompletedProcess([], 0, json.dumps(current), '')) as probed:
        assert root_setup_account.status(root, tier) == current
        selected.assert_called_once_with(root)
        assert probed.call_args.args[0][-3:] == [tier, '--json', '--fresh']
