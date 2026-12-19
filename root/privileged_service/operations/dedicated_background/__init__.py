"""Fixed dedicated-core background operation."""
from ...core import Operation
from ..dedicated_cores.engine import background, masks

OPERATION = Operation(34, background, start=False, mutation=True, prepare=masks)
