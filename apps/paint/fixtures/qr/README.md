# SeedDesk QR fixtures

These matrices encode SeedDesk-authored test payloads, not copied sample
artwork. They are declared MIT in Paint's third-party-licenses.json. `1` is a
black module, `0` white; every file includes a four-module quiet border. Tests
expand each module to 4 × 4 grayscale pixels without an image codec.

Generated using the already installed Ubuntu `python3-qrcode`
7.4.2-4 (upstream python-qrcode 7.4.2, BSD-3-Clause), with no new package or
runtime dependency. No encoder implementation was copied. The generator's
published copyright text is retained as notice evidence, conservatively.

Reproduction with that generator:

```python
import qrcode, qrcode.util
from pathlib import Path
for name, payload in [('text', b'SeedDesk QR\n\0ok'),
                      ('binary', b'\xff\0\n'), ('empty', b'')]:
    qr = qrcode.QRCode(version=1, error_correction=qrcode.constants.ERROR_CORRECT_L,
                       border=4, box_size=1, mask_pattern=0)
    qr.add_data(qrcode.util.QRData(payload, mode=qrcode.util.MODE_8BIT_BYTE), optimize=0)
    qr.make(fit=False)
    Path(name + '.modules').write_text('\n'.join(
        ''.join('1' if bit else '0' for bit in row) for row in qr.get_matrix()) + '\n')
```

The expected payloads include a newline, embedded NUL, empty text, and invalid
UTF-8. No fixture is a link to activate. Decoder tests use the real native
provider, while separate model tests inject answers to deterministically
exercise stale replies, cancellation and deliberate Copy permissions.
