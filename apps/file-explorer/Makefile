ifndef SEEDDESK_ROOT
SEEDDESK_ROOT := $(shell git -C '$(CURDIR)' rev-parse --show-toplevel 2>/dev/null)
endif
ifeq ($(wildcard $(SEEDDESK_ROOT)/scripts/app.mk),)
$(error SEEDDESK_ROOT names no SeedDesk checkout: run this app's goals with SEEDDESK_ROOT set to the SeedDesk checkout that builds it)
endif
include $(SEEDDESK_ROOT)/scripts/app.mk
