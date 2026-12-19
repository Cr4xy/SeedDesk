"""Root-owned component fixture invoked through a process interface."""

import gzip, hashlib, sys, tarfile
from pathlib import Path
root, output = map(Path, sys.argv[1:])
sys.path.insert(0, str(root / 'root/scripts'))
import host_dependency_packages as packages
import host_requirements
executable = 'usr/lib/seeddesk/fixture-helper'
claim = packages.Claim('seeddesk-fixture', 'install', (), ((executable, '#!/bin/sh\nexit 0\n'),),
                       maintainer_scripts=(('postinst', '#!/bin/sh\n:\n'),),
                       backend='pacman', file_modes=((executable, 0o755),))
backend = host_requirements.BACKENDS[claim.backend]
legacy = packages.InstalledClaim(claim.version.replace('.archive5.', '.archive4.'), '')
assert not backend.matches_claim(legacy, claim), 'The metadata repair must refresh an installed old-format claim'
with tarfile.open(packages.build(claim, output)) as archive:
    mtree = gzip.decompress(archive.extractfile('.MTREE').read()).decode()
    for path in ('.PKGINFO', '.INSTALL'):
        data = archive.extractfile(path).read()
        assert archive.getmember(path).mode == 0o644
        record = next(line for line in mtree.splitlines() if line.startswith('./' + path + ' '))
        assert ' mode=644 ' in record
        assert 'sha256digest=' + hashlib.sha256(data).hexdigest() in record
    assert archive.getmember(executable).mode == 0o755
    assert archive.extractfile(executable).read() == dict(claim.files)[executable].encode()
