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
from pathlib import Path
import qrcode, qrcode.util
out = Path('.')
def write(name, matrix):
    (out / (name + '.modules')).write_text('\n'.join(''.join('1' if bit else '0' for bit in row) for row in matrix) + '\n')
for name, payload in [('text', b'SeedDesk QR\n\0ok'), ('binary', b'\xff\0\n'), ('empty', b''),
                      ('latin1', 'Größe: äöüß'.encode('latin-1')),
                      ('shift-jis', '日本語のテスト'.encode('shift_jis'))]:
    qr = qrcode.QRCode(version=1 if len(payload) < 16 else None, error_correction=qrcode.constants.ERROR_CORRECT_L,
                       border=4, box_size=1, mask_pattern=0)
    qr.add_data(qrcode.util.QRData(payload, mode=qrcode.util.MODE_8BIT_BYTE), optimize=0)
    qr.make(fit=False)
    write(name, qr.get_matrix())
```

`micro` is a Micro QR Code, which that generator does not make. This one, written for it from
the layout ISO/IEC 18004 gives, goes on from the code above:

```python
def micro(text):
    """An M2-L Micro QR Code of five alphanumeric characters, with mask 0."""
    signs = '0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ $%*+-./:'
    values = [signs.index(sign) for sign in text]
    bits = '1' + format(len(text), '03b')
    for first, second in zip(values[0::2], values[1::2]):
        bits += format(first * 45 + second, '011b')
    if len(values) % 2:
        bits += format(values[-1], '06b')
    bits = bits.ljust(40, '0')
    data = [int(bits[at:at + 8], 2) for at in range(0, 40, 8)]
    def times(one, other):
        product = 0
        while other:
            if other & 1:
                product ^= one
            one, other = one << 1 ^ (0x11d if one & 0x80 else 0), other >> 1
        return product
    generator, root = [1], 1
    for _ in range(5):
        generator = [left ^ times(right, root) for left, right in zip(generator + [0], [0] + generator)]
        root = times(root, 2)
    rest = data + [0] * 5
    for at in range(5):
        lead = rest[at]
        for step, factor in enumerate(generator):
            rest[at + step] ^= times(lead, factor)
    stream = ''.join(format(word, '08b') for word in data + rest[5:])
    grid = {}
    for row in range(8):
        for column in range(8):
            ring = max(abs(row - 3), abs(column - 3))
            grid[row, column] = int(ring in (0, 1, 3))
    for at in range(8, 13):
        grid[0, at] = grid[at, 0] = 1 - at % 2
    form = 1 << 2
    check = form << 10
    for shift in range(4, -1, -1):
        if check >> (shift + 10) & 1:
            check ^= 0x537 << shift
    form = format((form << 10 | check) ^ 0x4445, '015b')
    for bit, place in zip(form, [(8, at) for at in range(1, 9)] + [(at, 8) for at in range(7, 0, -1)]):
        grid[place] = int(bit)
    stream = iter(stream)
    for turn, right in enumerate(range(12, 0, -2)):
        for row in (range(12, -1, -1) if turn % 2 == 0 else range(13)):
            for column in (right, right - 1):
                if (row, column) not in grid:
                    grid[row, column] = int(next(stream)) ^ (row % 2 == 0)
    assert next(stream, None) is None
    return [[grid.get((row, column), 0) for column in range(-4, 17)] for row in range(-4, 17)]
write('micro', micro('PAINT'))
```

The expected payloads include a newline, embedded NUL, empty text, bytes that are
no text, and words in the Latin-1 and Shift JIS character sets, which name
neither. No fixture is a link to activate. Decoder tests use the real native
provider, while separate model tests inject answers to deterministically
exercise stale replies, cancellation and deliberate Copy permissions.
