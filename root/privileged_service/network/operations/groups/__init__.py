"""Fixed desktop placement, generated launch names and empty-only removal."""
from ....core import APPLIED, NOT_YOURS, Operation, Refused
from ... import generation, groups

def prepare_remove(request):
    groups.fixed_cgroup_mount(request.fds[0])

def create(request):
    return request.cached[20].create(request.uid, request.deadline)

def remove(request):
    return request.cached[20].remove(request.fds[0], request.uid)

def adopt(request):
    return request.cached[20].adopt(request.fds[0], request.uid, request.deadline)

def prepare_front(request):
    if request.peer_uid != request.uid:
        raise Refused(NOT_YOURS)
    if request.nice != 0 or request.start != 0:
        raise ValueError('foreground request accepts no values')
    if request.fds:
        groups.fixed_cgroup_mount(request.fds[0])

def front(request):
    groups.publish_front(request.fds[0] if request.fds else None, request.uid)
    return APPLIED, b'', []

OPERATIONS = (Operation(20, create, mutation=True),
              Operation(21, remove, descriptors=(1,), mutation=True, prepare=prepare_remove),
              Operation(23, front, descriptors=(0, 1), mutation=True, prepare=prepare_front),
              Operation(24, generation.join, mutation=True, prepare=generation.prepare,
                        peer_identity=True),
              # An adopted group's descriptor comes from the broker's session view, whose
              # mounts are copies: `groups.validate_delegated` checks the mount of the
              # service's own reopened descriptor instead.
              Operation(25, adopt, descriptors=(1,), mutation=True))
