from dataclasses import dataclass


@dataclass(frozen=True)
class NetworkSharesGuestFacts:

    executable_candidates: dict[str, tuple[str, ...]]
    trust_directory: str
    trust_refresh: tuple[str, ...]
    masked_services: tuple[str, ...]
    package_artifacts: dict[str, tuple[str, ...]]
