# Private privileged recipes, reached by sudo make run or sudo make run-fast.
SHELL := /bin/sh
.DEFAULT_GOAL := run
.PHONY: run run-fast
run:
	@/bin/sh ./setup.sh --development $(ARGS)
run-fast:
	@/bin/sh ./setup.sh --fast $(ARGS)
