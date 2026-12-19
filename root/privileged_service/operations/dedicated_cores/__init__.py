"""Apply broker-selected dedicated CPU masks to service-named partitions."""
from ...core import Operation
from .engine import apply, masks

OPERATION = Operation(30, apply, descriptors=(1,), start=True, mutation=True, prepare=masks)
