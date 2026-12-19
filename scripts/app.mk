SHELL := /bin/sh

# Standard app recipe included by each app Makefile (external repos rely on tooling passing SEEDDESK_ROOT); gate calls build and clippy.
# CARGO_TARGET_DIR is exported rather than only passed so all Cargo outputs land in the single directory promoted to a generation artifact.

APP_DIRECTORY := $(CURDIR)
APP_CLIPPY_PACKAGES ?=

CARGO ?= "$(SEEDDESK_ROOT)/scripts/cargo.sh" --manifest-path "$(APP_DIRECTORY)/Cargo.toml" --target-dir "$(CARGO_TARGET_DIR)"
# Hand runs keep their outputs, including the wrapper's dependency-security
# records, in the SeedDesk checkout that builds this app. A workspace-layout
# chat inherits a target beside that checkout, which its build sandbox cannot
# write. Keep an inherited target only when it resolves below this checkout;
# explicit make assignments and the gate's in-checkout target still win.
APP_DEFAULT_TARGET_DIR := $(abspath $(SEEDDESK_ROOT))/target/seeddesk-app-diagnostics/$(notdir $(APP_DIRECTORY))
APP_PERFORMANCE_TARGET_DIR := $(abspath $(SEEDDESK_ROOT))/target/seeddesk-app-performance/$(notdir $(APP_DIRECTORY))
ifneq ($(filter environment,$(origin CARGO_TARGET_DIR)),)
APP_INHERITED_TARGET_DIR := $(if $(strip $(CARGO_TARGET_DIR)),$(shell /usr/bin/realpath -m -- "$(CARGO_TARGET_DIR)"))
APP_CHECKOUT_DIRECTORY := $(shell /usr/bin/realpath -m -- "$(SEEDDESK_ROOT)")
ifeq ($(filter $(APP_CHECKOUT_DIRECTORY)/%,$(APP_INHERITED_TARGET_DIR)),)
override CARGO_TARGET_DIR := $(APP_DEFAULT_TARGET_DIR)
else
override CARGO_TARGET_DIR := $(APP_INHERITED_TARGET_DIR)
endif
endif
CARGO_TARGET_DIR ?= $(APP_DEFAULT_TARGET_DIR)
override SEEDDESK_APP_TARGET_DIR = $(CARGO_TARGET_DIR)
export CARGO_TARGET_DIR SEEDDESK_APP_TARGET_DIR

# App revision reported by --seeddesk-build-id; stamped post-link into the executable rather than compiled in.
# Unrelated commits avoid rebuilding the app, and copies of the executable carry their identity anywhere.
SEEDDESK_APP_BUILD_ID := $(shell \
	revision=$$(git -C "$(APP_DIRECTORY)" rev-parse --verify HEAD) || exit; \
	status=$$(git -C "$(APP_DIRECTORY)" status --porcelain --untracked-files=normal) || exit; \
	dirty=; \
	test -z "$$status" || dirty=-dirty; \
	printf '%s%s' "$$revision" "$$dirty")
ifeq ($(strip $(SEEDDESK_APP_BUILD_ID)),)
$(error could not determine the revision of $(notdir $(APP_DIRECTORY))'s sources for its build identity)
endif

# SeedDesk checkout revision stamped beside SEEDDESK_APP_BUILD_ID so "Point at..." resolves shared-crate files (differs for asset-repo apps).
# Uses deferred assignment (=) so only `build` pays the git cost against SEEDDESK_ROOT.
SEEDDESK_SHARED_BUILD_ID = $(shell \
	revision=$$(git -C "$(SEEDDESK_ROOT)" rev-parse --verify HEAD) || exit; \
	status=$$(git -C "$(SEEDDESK_ROOT)" status --porcelain --untracked-files=normal) || exit; \
	dirty=; \
	test -z "$$status" || dirty=-dirty; \
	printf '%s%s' "$$revision" "$$dirty")

.PHONY: all notices build footage production-check perf-build test-all test fmt clippy unit clean

all: test-all

test-all: test
	$(MAKE) build

build: notices
	$(CARGO) build --release --locked
	@shared='$(SEEDDESK_SHARED_BUILD_ID)'; \
	if [ -z "$$shared" ]; then \
		echo "could not determine the revision of SeedDesk's checkout $(SEEDDESK_ROOT) for $(notdir $(APP_DIRECTORY))'s shared build identity" >&2; \
		exit 1; \
	fi; \
	for executable in "$(CARGO_TARGET_DIR)"/release/*; do \
		[ -f "$$executable" ] && [ -x "$$executable" ] || continue; \
		/usr/bin/python3 -I -B "$(SEEDDESK_ROOT)/scripts/build_identity.py" stamp \
			--build-id '$(SEEDDESK_APP_BUILD_ID)' --shared-build-id "$$shared" -- "$$executable" || exit 1; \
	done

# Release payload with the footage feature for scripts/footage.py only; identity is unstamped and production/preview builds never enable it.
APP_FOOTAGE_FEATURE = $(shell /usr/bin/python3 -I -B "$(SEEDDESK_ROOT)/scripts/footage.py" --feature-of "$(APP_DIRECTORY)/Cargo.toml")

footage: notices
	@feature='$(APP_FOOTAGE_FEATURE)'; \
	if [ -z "$$feature" ]; then exit 2; fi; \
	$(CARGO) build --release --locked --features "$$feature"

# Select exactly what build selects, under the production profile, without
# code generation or linking. The payload build retains its executable probe
# wherever a test, preview or landing needs the actual payload.
production-check: notices
	$(CARGO) check --release --locked

# Compiles #[ignore]d release perf tests for scripts/performance.py, reverting scripts/cargo.sh's checked-test flags back to manifest production settings (assertions/overflow off, ThinLTO, manifest codegen-units).
# Uses separate APP_PERFORMANCE_TARGET_DIR so measurements cannot disturb the release payload promoted by `build`.
perf-build: override CARGO_TARGET_DIR := $(APP_PERFORMANCE_TARGET_DIR)
perf-build:
	@cgu=$$(/usr/bin/python3 -I -B -c 'import pathlib, sys, tomllib; p = pathlib.Path(sys.argv[1]); print(tomllib.loads(p.read_text(encoding="utf-8")).get("profile", {}).get("release", {}).get("codegen-units", 16) if p.is_file() else 16)' '$(APP_DIRECTORY)/Cargo.toml') && \
	$(CARGO) test --release --locked --no-run --bins --config profile.release.debug-assertions=false --config profile.release.overflow-checks=false --config 'profile.release.lto="thin"' --config "profile.release.codegen-units=$$cgu" $(PERF_CARGO_FLAGS)

test: notices fmt clippy unit

# The app's third-party notices are read from its own lockfile's checked crate
# archives and its own files, by paths relative to the app's directory, so they
# are checked wherever that directory lies.
notices:
	/usr/bin/python3 -I -B "$(SEEDDESK_ROOT)/scripts/third_party_notices.py" check \
		--root "$(SEEDDESK_ROOT)" --app-directory "$(APP_DIRECTORY)"

fmt:
	$(CARGO) fmt --all -- --check

# The shared crates come from SeedDesk's checkout rather than from this app, so
# they are no primary package here and the trailing `-D warnings` stops at the
# app: their Clippy comes from the `[lints]` table in their own manifests.
clippy:
	$(CARGO) clippy --release --all-targets --locked -- -D warnings
	@for package in $(APP_CLIPPY_PACKAGES); do \
		echo "cargo clippy --release --all-targets --locked -p $$package -- -D warnings"; \
		$(CARGO) clippy --release --all-targets --locked -p "$$package" -- -D warnings || exit 1; \
	done

# Opt-in diagnostic-only test output (`show` -> `--show-output`, `nocapture` -> `--nocapture`)
# for unit/test/debug-test only; never exported or applied to test-all/all.
unexport TEST_OUTPUT
MAKEOVERRIDES := $(filter-out TEST_OUTPUT=%,$(MAKEOVERRIDES))
override APP_TEST_OUTPUT_VALUE := $(strip $(value TEST_OUTPUT))
override APP_UNIT_OUTPUT_FLAG :=
ifneq ($(APP_TEST_OUTPUT_VALUE),)
ifeq ($(origin TEST_OUTPUT),file)
$(error TEST_OUTPUT may only be set for a diagnostic invocation, not in a Makefile)
else ifeq ($(origin TEST_OUTPUT),override)
$(error TEST_OUTPUT may only be set for a diagnostic invocation, not in a Makefile)
else ifneq ($(filter all test-all,$(if $(MAKECMDGOALS),$(MAKECMDGOALS),all)),)
ifeq ($(origin TEST_OUTPUT),command line)
$(error TEST_OUTPUT is diagnostic-only for unit, test, and debug-test, not test-all)
endif
else ifneq ($(filter test unit debug-test,$(MAKECMDGOALS)),)
ifeq ($(APP_TEST_OUTPUT_VALUE),show)
override APP_UNIT_OUTPUT_FLAG := --show-output
else ifeq ($(APP_TEST_OUTPUT_VALUE),nocapture)
override APP_UNIT_OUTPUT_FLAG := --nocapture
else
$(error TEST_OUTPUT must be empty, show, or nocapture)
endif
else ifeq ($(origin TEST_OUTPUT),command line)
$(error TEST_OUTPUT applies only to unit, test, and debug-test)
endif
endif

# Runs TestJobDefinitions.json unit invocations in order (`-p` is required for shared SeedDesk crates because `--all-targets` skips them).
# Must stay in sync with `build-rust-app-<id>`, which compiles the same invocations from the same list.
unit:
	@invocations=$$(/usr/bin/python3 -I -B "$(SEEDDESK_ROOT)/scripts/test_job_apps.py" unit "$(APP_DIRECTORY)") || exit 1; \
	output_flag='$(APP_UNIT_OUTPUT_FLAG)'; \
	printf '%s\n' "$$invocations" | while IFS= read -r invocation; do \
		if [ -n "$$output_flag" ]; then \
			case " $$invocation " in \
				*" -- "*) \
					echo "cargo test --release --locked $$invocation $$output_flag"; \
					$(CARGO) test --release --locked $$invocation "$$output_flag" </dev/null || exit 1 ;; \
				*) \
					echo "cargo test --release --locked $$invocation -- $$output_flag"; \
					$(CARGO) test --release --locked $$invocation -- "$$output_flag" </dev/null || exit 1 ;; \
			esac; \
		else \
			echo "cargo test --release --locked $$invocation"; \
			$(CARGO) test --release --locked $$invocation </dev/null || exit 1; \
		fi; \
	done

clean:
	$(CARGO) clean

# Explicit diagnostics; normal acceptance never selects the debug profile.
.PHONY: debug-build debug-test
debug-build:
	$(CARGO) build --profile=dev --locked

debug-test:
	$(CARGO) test --profile=test --all-targets --locked$(if $(APP_UNIT_OUTPUT_FLAG), -- $(APP_UNIT_OUTPUT_FLAG))
