from .transfer_probe import NAMESPACE_PROBE


NETWORK_NAMESPACE_PROBE = NAMESPACE_PROBE


# Started and retained before any Import input. The opened parent directory
# survives the operation, and a replaced pathname cannot satisfy the result.
HOLD_DOWNLOAD = r'''
import json, os, runpy, sys
request = json.loads(sys.argv[1])
sys.path.insert(0, request['root'])
api = runpy.run_path(request['root'] + '/network-shares-servers.py')
api['require_root'](request['root'], request['root_identity'])
fd = os.open(request['directory'], os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
try:
    info = os.fstat(fd)
    identity = [info.st_dev, info.st_ino]
    if identity != request['identity'] or os.listdir(fd):
        raise RuntimeError('the import parent is replaced or not initially empty')
    publish({'held': identity, 'allocation': request['allocation']})
    if api['identity'](request['directory']) != identity:
        raise RuntimeError('the held import parent pathname was replaced')
    tree = api['snapshot_tree']('/proc/self/fd/' + str(fd) + '/.')
    if api['identity'](request['directory']) != identity:
        raise RuntimeError('the held import parent changed during the terminal read')
    publish({'held': identity, 'allocation': request['allocation'], 'tree': tree})
finally:
    os.close(fd)
'''


READ_LOCAL = r'''
import base64, json, os, stat, sys
request = json.loads(sys.argv[1])
root = os.open(request['root'], os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
try:
    info = os.fstat(root)
    if [info.st_dev, info.st_ino] != request['root_identity']:
        raise RuntimeError('the network allocation was replaced')
    name = request['name']
    if not name or '/' in name or name in ('.', '..'):
        raise RuntimeError('the network witness name is not local')
    fd = os.open(name, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=root)
    try:
        before = os.fstat(fd)
        if not stat.S_ISREG(before.st_mode) or before.st_size > 65536:
            raise RuntimeError('the finite network witness exceeded its bound')
        content = bytearray()
        while len(content) <= 65536:
            part = os.read(fd, min(4096, 65537 - len(content)))
            if not part:
                break
            content.extend(part)
        after = os.fstat(fd)
        current = os.stat(name, dir_fd=root, follow_symlinks=False)
        signature = lambda value: (value.st_dev, value.st_ino, value.st_size, value.st_mtime_ns, value.st_ctime_ns)
        if (signature(before) != signature(after) or signature(before) != signature(current)
                or len(content) != before.st_size):
            raise RuntimeError('the complete network witness changed during read')
        print(json.dumps({'identity': [before.st_dev, before.st_ino],
                          'bytes': base64.b64encode(content).decode('ascii')}))
    finally:
        os.close(fd)
finally:
    os.close(root)
'''
