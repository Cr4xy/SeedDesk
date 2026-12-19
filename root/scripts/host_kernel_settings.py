"""Account-side adapter for the fixed host-package kernel helper."""
# fixture-dependency: root/package/kernel/host-kernel-settings.py
import importlib.util
from pathlib import Path
import sys

source = Path(__file__).resolve().parents[2] / "root/package/kernel/host-kernel-settings.py"
spec = importlib.util.spec_from_file_location("seeddesk_host_kernel_settings", source)
runtime = importlib.util.module_from_spec(spec)
sys.modules[spec.name] = runtime
spec.loader.exec_module(runtime)


def effective_failures(root: Path, settings: dict) -> list[str]:
    """Read the effective kernel state, including queues that arrived later."""
    failures = []
    for relative, label, expected, floor in (
        (runtime.INOTIFY_PATH, "the directory-watch allowance", settings["inotify_instances_floor"], True),
        ("proc/sys/kernel/task_delayacct", "Task Manager's disk-wait accounting", settings["delay_accounting"], False),
    ):
        try:
            current = runtime.number_at(root / relative)
            configured = current >= expected if floor else current == expected
            if not configured:
                print(f"SeedDesk warning: {label} is not configured (/{relative} reads {current})", file=sys.stderr)
        except FileNotFoundError as error:
            print(f"SeedDesk warning: this kernel lacks {label}: {error}", file=sys.stderr)
        except (OSError, ValueError) as error:
            print(f"SeedDesk warning: cannot check {label}: {error}", file=sys.stderr)
    try:
        devices = [device for device in (root / "sys/block").iterdir()
                   if device.name.startswith("nvme") and (device / "mq").is_dir()
                   and (device / "dev").is_file()]
        if devices:
            states = {}
            for line in (root / runtime.QOS_PATH).read_text().splitlines():
                fields = line.split()
                if fields:
                    states[fields[0]] = dict(field.split("=", 1) for field in fields[1:] if "=" in field)
            expected = dict(field.split("=", 1) for field in settings["io_cost_qos"].split())
            for device in devices:
                number = (device / "dev").read_text().strip()
                actual = states.get(number, {})
                if not all(actual.get(key) == value for key, value in expected.items()):
                    failures.append(f"I/O cost control is not configured for {device.name} ({number})")
    except (OSError, ValueError) as error:
        failures.append(f"cannot check NVMe I/O cost control: {error}")
    return failures


# Preserve the account-side fixture API; installed callers never load this adapter.
runtime.effective_failures = effective_failures
if __name__ == "__main__":
    raise SystemExit(runtime.main(sys.argv[1:]))
sys.modules[__name__] = runtime
