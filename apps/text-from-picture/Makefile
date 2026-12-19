ifndef SEEDDESK_ROOT
SEEDDESK_ROOT := $(shell git -C '$(CURDIR)' rev-parse --show-toplevel 2>/dev/null)
endif
ifeq ($(wildcard $(SEEDDESK_ROOT)/scripts/app.mk),)
$(error SEEDDESK_ROOT names no SeedDesk checkout: run this app's goals with SEEDDESK_ROOT set to the SeedDesk checkout that builds it)
endif
include $(SEEDDESK_ROOT)/scripts/app.mk

# Diagnostic: distinguish this app's named package hardening from the
# wrapper's checked-test defaults, using the production code generation.
# Never index the crafted tensors, including when checks are disabled.
.PHONY: overflow-probe
overflow-probe: CARGO_TARGET_DIR := $(APP_DIRECTORY)/target/performance
overflow-probe:
	$(CARGO) test --release --locked --bin text-from-picture \
		--config profile.release.debug-assertions=false \
		--config profile.release.overflow-checks=false \
		--config 'profile.release.lto="thin"' \
		--config profile.release.codegen-units=1 \
		$(OVERFLOW_PROBE_FLAGS) -- overflowing_tensor_shape_panics
