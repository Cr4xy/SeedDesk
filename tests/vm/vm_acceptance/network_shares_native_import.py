"""
Finite ordinary GVfs Import retaining actual service and directory births.
While the GUI imports one representative file per backend, other filename/data specimens use the
file worker's public Import operation and FD capability with the held destination oracle unchanged.
"""
IMPORT_FILE = r'''
import array, json, os, signal, socket, struct, sys
from pathlib import Path
request = json.loads(sys.argv[1])
seconds = request['seconds']
signal.signal(signal.SIGALRM, signal.SIG_DFL)
signal.setitimer(signal.ITIMER_REAL, seconds)
command = {'operation': 'import', 'object': request['object'], 'destination': request['destination']}
def birth(root):
    fields = (root/'stat').read_text().rsplit(')', 1)[1].split()
    if fields[0] in ('Z', 'X', 'x'):
        raise RuntimeError('the retained native Import service ended')
    return int(fields[19])
def receive(stream, count):
    value = bytearray()
    while len(value) < count:
        part = stream.recv(count-len(value))
        if not part:
            raise RuntimeError('the native Import reply ended early')
        value.extend(part)
    return value
parent = str(Path(request['destination']).parent)
fd = os.open(parent, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | os.O_CLOEXEC)
try:
    stat = os.fstat(fd)
    if [stat.st_dev, stat.st_ino] != request['identity']:
        raise RuntimeError('the native Import destination directory was replaced')
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as stream:
        stream.settimeout(seconds)
        stream.connect('/run/user/%d/seeddesk-session-gvfs' % os.getuid())
        pid, uid, gid = struct.unpack('3i', stream.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, 12))
        if uid != os.getuid() or pid <= 0:
            raise RuntimeError('native Import reached another account')
        root = Path('/proc') / str(pid)
        peer = {'pid': pid, 'start_ticks': birth(root), 'pid_namespace': (root/'ns/pid').stat().st_ino}
        if peer != request['peer']:
            raise RuntimeError('native Import reached a replacement service')
        body = json.dumps(command, separators=(',', ':')).encode()
        packet = struct.pack('<I', len(body)) + body
        sent = stream.sendmsg([packet], [(socket.SOL_SOCKET, socket.SCM_RIGHTS, array.array('i', [fd]))])
        if sent < len(packet):
            stream.sendall(packet[sent:])
        count = struct.unpack('<I', receive(stream, 4))[0]
        if not 0 < count <= 1024 * 1024:
            raise RuntimeError('native Import reply exceeded its bound')
        reply = json.loads(receive(stream, count))
        if birth(root) != peer['start_ticks']:
            raise RuntimeError('native Import service ended during admission')
    print(json.dumps({'peer': peer, 'reply': reply}))
finally:
    os.close(fd)
'''
