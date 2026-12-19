ifndef SEEDDESK_ROOT
SEEDDESK_ROOT := $(shell git -C '$(CURDIR)' rev-parse --show-toplevel 2>/dev/null)
endif
ifeq ($(wildcard $(SEEDDESK_ROOT)/scripts/app.mk),)
$(error SEEDDESK_ROOT names no SeedDesk checkout: run this app's goals with SEEDDESK_ROOT set to the SeedDesk checkout that builds it)
endif
# The GPU probe, the measuring crate and the headless recorder are packages of
# this app's own, and the shared UI crate is linted here as well: Clippy holds
# them to the app's contract.
APP_CLIPPY_PACKAGES := task-manager-gpu-probe task-manager-metrics task-manager-recorder seeddesk-app-ui
include $(SEEDDESK_ROOT)/scripts/app.mk
