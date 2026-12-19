"""Root-owned component fixture invoked through a process interface."""

import subprocess, sys
from pathlib import Path
from unittest.mock import patch
sys.path.insert(0, str(Path(sys.argv[1]) / 'root/scripts'))
import host_requirements
backend = host_requirements.BACKENDS['pacman']
for held in ('missing-fixture', 'installed-fixture'):
    replies = {'IgnorePkg': '', 'HoldPkg': '', 'IgnoreGroup': 'drivers*\n',
               '-Qg': 'tools installed-fixture\n', '-Sgg': 'drivers-new ' + held + '\n'}
    calls = []
    def probe(command, **unused):
        calls.append(command)
        return subprocess.CompletedProcess(command, 0, replies[command[-1]], '')
    with patch.object(backend, 'probe', side_effect=probe), \
         patch.object(backend, 'installed_reasons', return_value={'installed-fixture': True}), \
         patch.object(backend, 'repository_packages', return_value={'installed-fixture'}), \
         patch.object(backend, 'run_transaction') as transaction:
        try:
            backend.bootstrap_native(['missing-fixture'])
        except host_requirements.RequirementsError as error:
            assert 'complete Arch upgrade cannot keep ignored packages' in str(error)
            assert held in str(error)
        else:
            raise AssertionError('Repository group hold reached a native transaction')
        transaction.assert_not_called()
    assert any(command[-1] == '-Sgg' for command in calls)
