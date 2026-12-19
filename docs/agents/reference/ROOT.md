# Privileged sources

Directory map of which `root/` directory owns each privileged component (source-boundary rule in [DESIGN_PHILOSOPHY.md](DESIGN_PHILOSOPHY.md#root-and-user-space-source-boundary)):

- `controller/`: fixed maintenance executable.
- `spawner/`: fixed console opener, display-manager preparer, session guard, and background holder.
- `census/`: fixed native process I/O census shared library loaded in-process by the unprivileged `process-io` unit.
- `privileged_service/`: fixed Python services.
- `printing/`: `admin_v1.py`, the fixed PolicyKit-authorized administration helper for one verified local CUPS scheduler.
- `saved_builds/`: `activate_v1.py` (PolicyKit-authorized activator of one archived root state) and `cli.py` (independent saved-build CLI installed as `/usr/lib/seeddesk/seeddesk-saved-build`).
- `setup/`: protected setup and package transactions; `setup.sh` is the entry point `root/Makefile` runs.
- `scripts/`: privileged-byte preparation, run as the account after a full credential drop (`root/scripts/package_api.py` is its value-only process interface).
- `programs.json`: declares native programs (manifest, source, binary, and compiler recipe) read by native setup, Cargo, and source classification via `root/scripts/native_programs.py`.
- `package/` and `config/`: installed policy, templates, and declarations.
- `support/`: private Rust helpers. `tests/`: independent Python fixtures.

`root/` Cargo workspace, lockfile, compiler pin, Clippy configuration, and supply-chain approvals are independent of the account tree. `boundary-v1.json` selects literal `root/` classification for this layout.
