"""Read-only counter descriptors; no program, map specification or target."""
from ....core import Operation

def counters(request):
    return request.cached[20].counters(request.uid, request.deadline)

# Codes 26, 27 and 28 belonged to a retired request and stay unused, so a
# client still sending one is refused instead of reaching another operation.
OPERATIONS = (Operation(22, counters, mutation=True),)
