"""Fixed dedicated-core release operation."""
from ...core import Operation
from ..dedicated_cores.engine import release, masks

OPERATION = Operation(31, release, start=True, mutation=True, prepare=masks)
