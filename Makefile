# Public command routing. Each side owns its recipes and implementation.
SHELL := /bin/sh
.DEFAULT_GOAL := run
unexport CMD RECORDS_DIRECTORY
ifeq ($(shell /usr/bin/id -u),0)
.PHONY: run run-fast
run run-fast:
	@$(MAKE) --no-print-directory -C root $@
%:
	@printf '%s\n' 'Run this Make goal without sudo. Root work uses sudo make run or sudo make run-fast.' >&2; exit 1
else
include scripts/account.mk
endif
