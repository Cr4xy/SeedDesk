ifndef SEEDDESK_ROOT
SEEDDESK_ROOT := $(shell git -C '$(CURDIR)' rev-parse --show-toplevel 2>/dev/null)
endif
ifeq ($(wildcard $(SEEDDESK_ROOT)/scripts/app.mk),)
$(error SEEDDESK_ROOT names no SeedDesk checkout: run this app's goals with SEEDDESK_ROOT set to the SeedDesk checkout that builds it)
endif
APP_CLIPPY_PACKAGES := seeddesk-settings-ui seeddesk-settings-input seeddesk-settings-connections seeddesk-app-bluetooth seeddesk-app-obex seeddesk-app-network-manager
include $(SEEDDESK_ROOT)/scripts/app.mk
