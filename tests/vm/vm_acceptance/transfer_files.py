FILES = r'''
import base64, json, math, os, signal, stat, sys
from pathlib import Path
request = json.loads(sys.argv[1])
seconds, allocation = request['seconds'], request['allocation']
if (type(seconds) not in (int, float) or not math.isfinite(seconds) or seconds <= 0
        or type(allocation) is not str or len(allocation) != 32
        or any(c not in '0123456789abcdef' for c in allocation)):
    raise RuntimeError('invalid inherited transfer-file allocation')
signal.signal(signal.SIGALRM, signal.SIG_DFL)
signal.setitimer(signal.ITIMER_REAL, seconds)
home = Path(request['home'])
if not home.is_absolute() or str(home) != str(home.resolve(strict=True)) or os.getuid() <= 0:
    raise RuntimeError('invalid disposable transfer account home')
root = home / ('transfer-' + allocation)
def identity(path, directory=False):
    value = path.lstat()
    if not (stat.S_ISDIR(value.st_mode) if directory else stat.S_ISREG(value.st_mode)):
        raise RuntimeError('the transfer allocation was replaced by another file kind')
    return [value.st_dev, value.st_ino]
def check_directories():
    actual = {'root': identity(root, True), 'imports': identity(root / 'imports', True)}
    if actual != request['directories']:
        raise RuntimeError('the original transfer directories were replaced')
    return actual
def relative(path):
    if (type(path) is not str or not path or '\0' in path or len(path.encode()) > 4096
            or any(part in ('', '.', '..') for part in path.split('/'))):
        raise RuntimeError('invalid finite transfer-file name')
    parent = root
    for part in path.split('/')[:-1]:
        parent = parent / part
        identity(parent, True)
    return root / path
operation = request['operation']
if operation == 'allocate':
    root.mkdir(mode=0o700)
    (root / 'imports').mkdir(mode=0o700)
    answer = {'root': identity(root, True), 'imports': identity(root / 'imports', True)}
elif operation == 'stat':
    check_directories()
    answer = {'identity': identity(relative(request['path']))}
elif operation == 'read':
    check_directories()
    path = relative(request['path'])
    before = identity(path)
    descriptor = os.open(path, os.O_RDONLY | os.O_NOFOLLOW)
    try:
        held = os.fstat(descriptor)
        if [held.st_dev, held.st_ino] != before or held.st_size > 65536:
            raise RuntimeError('the transfer witness changed or exceeded its bound')
        content = bytearray()
        while len(content) <= 65536:
            chunk = os.read(descriptor, min(4096, 65537 - len(content)))
            if not chunk:
                break
            content.extend(chunk)
        after = os.fstat(descriptor)
        if (len(content) != held.st_size or len(content) > 65536
                or identity(path) != before or (held.st_dev, held.st_ino, held.st_size) !=
                   (after.st_dev, after.st_ino, after.st_size)):
            raise RuntimeError('the transfer witness changed while read')
    finally:
        os.close(descriptor)
    answer = {'identity': before, 'bytes': base64.b64encode(content).decode('ascii')}
elif operation == 'retire':
    check_directories()
    files = request['files']
    if type(files) is not dict or len(files) > 16:
        raise RuntimeError('invalid finite transfer-file custody set')
    for name, expected in files.items():
        if identity(relative(name)) != expected:
            raise RuntimeError('an owned transfer file was replaced')
    expected_root = {'imports'} | {name for name in files if '/' not in name}
    expected_imports = {name.removeprefix('imports/') for name in files if name.startswith('imports/')}
    if set(os.listdir(root)) != expected_root or set(os.listdir(root / 'imports')) != expected_imports:
        raise RuntimeError('unobserved transfer files retain their allocation')
    for name in files:
        relative(name).unlink()
    (root / 'imports').rmdir()
    root.rmdir()
    answer = {'retired': allocation}
else:
    raise RuntimeError('unsupported finite transfer-file operation')
print(json.dumps(answer, separators=(',', ':')))
'''
