CXXFLAGS ?= -std=c++17 -Wall -Wextra -Wpedantic
BUILD_DIR ?= build
TARGET := $(BUILD_DIR)/SDScheduler
DEBUG_TARGET := $(BUILD_DIR)/SDScheduler-debug
TEST_TARGET := $(BUILD_DIR)/SDScheduler-tests
SIM_SOAK_TARGET := $(BUILD_DIR)/SDScheduler-sim-soak
FUZZ_TARGET := $(BUILD_DIR)/SDScheduler-fuzz-parsers
SDSCHEDULER_ARGS ?=
FUZZ_CXX ?= clang++
SANITIZE_FLAGS ?= -fsanitize=address,undefined -fno-omit-frame-pointer

# The folder check SDScheduler's export sandbox runs is the tool sandbox's own file, compiled in as a raw string, so
# both always run the same check.
HELD_PLACES_CHECK := ../crates/seeddesk-tool-sandbox/src/held_places_check.sh
GENERATED_DIR := $(BUILD_DIR)/generated
HELD_PLACES_CHECK_INC := $(GENERATED_DIR)/held_places_check.inc
HEADERS := $(wildcard src/*.hpp) $(wildcard tests/*.hpp) third-party/nlohmann/json.hpp $(HELD_PLACES_CHECK_INC)
LIB_SOURCES := src/attempts.cpp src/common.cpp src/storage.cpp src/proof_store.cpp src/host.cpp src/selection.cpp src/planner.cpp src/config.cpp src/service.cpp
MAIN_SOURCE := src/main.cpp

LIB_RELEASE_OBJS := $(patsubst src/%.cpp,$(BUILD_DIR)/obj/%.o,$(LIB_SOURCES))
LIB_DEBUG_OBJS := $(patsubst src/%.cpp,$(BUILD_DIR)/obj-debug/%.o,$(LIB_SOURCES))
LIB_TEST_OBJS := $(patsubst src/%.cpp,$(BUILD_DIR)/obj-test/%.o,$(LIB_SOURCES))
LIB_SAN_OBJS := $(patsubst src/%.cpp,$(BUILD_DIR)/obj-san/%.o,$(LIB_SOURCES))
RELEASE_OBJS := $(LIB_RELEASE_OBJS) $(BUILD_DIR)/obj/main.o
DEBUG_OBJS := $(LIB_DEBUG_OBJS) $(BUILD_DIR)/obj-debug/main.o
TEST_OBJS := $(LIB_TEST_OBJS) $(BUILD_DIR)/obj-test/sim_fuzzer.o $(BUILD_DIR)/obj-test/tests.o
SIM_SOAK_OBJS := $(LIB_SAN_OBJS) $(BUILD_DIR)/obj-san/sim_fuzzer.o $(BUILD_DIR)/obj-san/sim_soak_main.o

# The account's own systemd user manager. A terminal in a SeedDesk session points XDG_RUNTIME_DIR and the
# session bus at SeedDesk's own, where systemctl --user finds no manager.
USER_RUNTIME := /run/user/$(shell id -u)
USER_SYSTEMD := env XDG_RUNTIME_DIR=$(USER_RUNTIME) DBUS_SESSION_BUS_ADDRESS=unix:path=$(USER_RUNTIME)/bus
UNIT := sdscheduler.service

.PHONY: all test sim-soak fuzz-parsers start stop run-debug clean

all: $(TARGET)

test: $(TEST_TARGET)
	$(if $(filter /%,$(TEST_TARGET)),$(TEST_TARGET),./$(TEST_TARGET))

sim-soak: $(SIM_SOAK_TARGET)

fuzz-parsers: $(FUZZ_TARGET)

# Starts the service as a transient systemd user unit and returns once it takes requests (Type=notify).
# KillMode=mixed sends make stop's SIGTERM to the service alone, so the processes that follow its runs live on
# until it has stopped their units; TimeoutStopSec=infinity keeps systemd from killing it in the middle of that.
start: $(TARGET)
	@if $(USER_SYSTEMD) systemctl --user is-active --quiet $(UNIT); then \
		echo "SDScheduler is already running. A new build takes effect after make stop and make start."; \
	elif $(USER_SYSTEMD) systemd-run --user --unit=$(UNIT) --collect --quiet \
		--property=Type=notify --property=KillMode=mixed --property=TimeoutStopSec=infinity \
		$(abspath $(TARGET)) --service $(SDSCHEDULER_ARGS); then \
		echo "SDScheduler is running. Its output: journalctl --user -u sdscheduler"; \
	else \
		echo "SDScheduler did not start. See journalctl --user -u sdscheduler" >&2; \
		exit 1; \
	fi

stop:
	@if [ "$$($(USER_SYSTEMD) systemctl --user show --property=LoadState --value $(UNIT))" = loaded ]; then \
		$(USER_SYSTEMD) systemctl --user stop $(UNIT); \
	fi

run-debug: $(DEBUG_TARGET)
	$(if $(filter /%,$<),$<,./$<) --service $(SDSCHEDULER_ARGS)

clean:
	rm -rf $(BUILD_DIR)

$(HELD_PLACES_CHECK_INC): $(HELD_PLACES_CHECK) Makefile
	mkdir -p $(@D)
	{ printf 'R"SDSCHECK('; cat $(HELD_PLACES_CHECK); printf ')SDSCHECK"\n'; } > $@.tmp
	mv -f $@.tmp $@

$(BUILD_DIR)/obj/%.o: src/%.cpp $(HEADERS) Makefile
	mkdir -p $(@D)
	$(CXX) -I. -I$(GENERATED_DIR) $(CPPFLAGS) $(CXXFLAGS) -O3 -DNDEBUG -pthread -c -o $@ $<

$(BUILD_DIR)/obj-debug/%.o: src/%.cpp $(HEADERS) Makefile
	mkdir -p $(@D)
	$(CXX) -I. -I$(GENERATED_DIR) $(CPPFLAGS) $(CXXFLAGS) -O0 -g -UNDEBUG -pthread -c -o $@ $<

$(BUILD_DIR)/obj-test/%.o: src/%.cpp $(HEADERS) Makefile
	mkdir -p $(@D)
	$(CXX) -I. -I$(GENERATED_DIR) $(CPPFLAGS) $(CXXFLAGS) -O2 -g -UNDEBUG -pthread -c -o $@ $<

$(BUILD_DIR)/obj-test/sim_fuzzer.o: tests/sim_fuzzer.cpp $(HEADERS) Makefile
	mkdir -p $(@D)
	$(CXX) -I. -I$(GENERATED_DIR) $(CPPFLAGS) $(CXXFLAGS) -O2 -g -UNDEBUG -pthread -c -o $@ $<

$(BUILD_DIR)/obj-test/tests.o: tests/tests.cpp $(HEADERS) Makefile
	mkdir -p $(@D)
	$(CXX) -I. -I$(GENERATED_DIR) $(CPPFLAGS) $(CXXFLAGS) -O0 -g -UNDEBUG -pthread -c -o $@ $<

$(BUILD_DIR)/obj-san/%.o: src/%.cpp $(HEADERS) Makefile
	mkdir -p $(@D)
	$(CXX) -I. -I$(GENERATED_DIR) $(CPPFLAGS) $(CXXFLAGS) -O2 -g -UNDEBUG $(SANITIZE_FLAGS) -pthread -c -o $@ $<

$(BUILD_DIR)/obj-san/sim_fuzzer.o: tests/sim_fuzzer.cpp $(HEADERS) Makefile
	mkdir -p $(@D)
	$(CXX) -I. -I$(GENERATED_DIR) $(CPPFLAGS) $(CXXFLAGS) -O2 -g -UNDEBUG $(SANITIZE_FLAGS) -pthread -c -o $@ $<

$(BUILD_DIR)/obj-san/sim_soak_main.o: tests/sim_soak_main.cpp $(HEADERS) Makefile
	mkdir -p $(@D)
	$(CXX) -I. -I$(GENERATED_DIR) $(CPPFLAGS) $(CXXFLAGS) -O2 -g -UNDEBUG $(SANITIZE_FLAGS) -pthread -c -o $@ $<

$(TARGET): $(RELEASE_OBJS)
	mkdir -p $(@D)
	$(CXX) $(CXXFLAGS) -O3 -DNDEBUG -pthread $(LDFLAGS) -o $@ $(RELEASE_OBJS) $(LDLIBS)

$(DEBUG_TARGET): $(DEBUG_OBJS)
	mkdir -p $(@D)
	$(CXX) $(CXXFLAGS) -O0 -g -UNDEBUG -pthread $(LDFLAGS) -o $@ $(DEBUG_OBJS) $(LDLIBS)

$(TEST_TARGET): $(TEST_OBJS)
	mkdir -p $(@D)
	$(CXX) $(CXXFLAGS) -O2 -g -UNDEBUG -pthread $(LDFLAGS) -o $@ $(TEST_OBJS) $(LDLIBS)

$(SIM_SOAK_TARGET): $(SIM_SOAK_OBJS)
	mkdir -p $(@D)
	$(CXX) $(CXXFLAGS) -O2 -g -UNDEBUG $(SANITIZE_FLAGS) -pthread $(LDFLAGS) -o $@ $(SIM_SOAK_OBJS) $(LDLIBS)

$(FUZZ_TARGET): $(LIB_SOURCES) tests/fuzz_parsers.cpp $(HEADERS) Makefile
	mkdir -p $(@D)
	$(FUZZ_CXX) -I. -I$(GENERATED_DIR) $(CPPFLAGS) $(CXXFLAGS) -O2 -g -UNDEBUG -fsanitize=fuzzer,address,undefined -fno-omit-frame-pointer -pthread $(LDFLAGS) -o $@ $(LIB_SOURCES) tests/fuzz_parsers.cpp $(LDLIBS)
