"""Local service-manager replacement for real provisioning-shell regressions."""
from pathlib import Path
import sys

import atomic_file


def install_service_mask_stub(root: Path, *, preceding_mask: tuple[str, ...] | None = None) -> Path:
    """
    Enforce exact ordered systemd mask invocations without touching host service manager (unknown,
    reordered, or repeated commands fail).
    Package-command stubs require the returned marker before recording `apt`; optional
    `preceding_mask` must precede the Samba mask.
    """
    marker = root / 'masked.json'
    preceding = root / 'preceding-mask.json'
    first = list(preceding_mask) if preceding_mask is not None else None
    expected = ['mask', '--quiet', 'smbd.service', 'nmbd.service', 'samba-ad-dc.service']
    source = (
        f'#!{sys.executable}\n'
        'import json, pathlib, sys\n'
        f'first, marker, preceding = {first!r}, pathlib.Path({str(marker)!r}), pathlib.Path({str(preceding)!r})\n'
        'if first is not None and sys.argv[1:] == first:\n'
        '    assert not marker.exists(), "preceding mask ran after the final mask"\n'
        '    with preceding.open("x") as stream:\n'
        '        json.dump(sys.argv[1:], stream)\n'
        'else:\n'
        f'    assert sys.argv[1:] == {expected!r}\n'
        '    if first is not None:\n'
        '        assert json.loads(preceding.read_text()) == first\n'
        '    with marker.open("x") as stream:\n'
        '        json.dump(sys.argv[1:], stream)\n'
    )
    executable = root / 'systemctl'
    atomic_file.write_text(executable, source)
    executable.chmod(0o755)
    return marker
