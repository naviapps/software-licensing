SDK_TOOLING ?= mise run sdk-tooling --
FRAMEWORK_DIR := $(CURDIR)/Artifacts/CSoftwareLicensing.xcframework/macos-arm64_x86_64

.DEFAULT_GOAL := check
.PHONY: check check-source check-bindings check-distribution native prepare-native native-verify check-header generate-header lint lint-rust test test-rust test-c test-consumer test-installed-consumers format clean

check: check-source check-bindings test test-consumer

check-source: lint-rust test-rust
	cargo fmt --all -- --check

check-bindings: lint test-c

check-distribution: test-c test-installed-consumers

native: prepare-native

prepare-native:
	$(SDK_TOOLING) xcframework --ensure

native-verify:
	$(SDK_TOOLING) xcframework --verify

check-header:
	$(SDK_TOOLING) c-headers check

generate-header:
	$(SDK_TOOLING) c-headers generate

lint: lint-rust
	$(SDK_TOOLING) quality check

lint-rust:
	cargo clippy --workspace --all-targets --locked --offline -- -D warnings

format:
	$(SDK_TOOLING) quality format

test: prepare-native
	SDK_TOOLING_LOCAL_FRAMEWORKS=1 swift test -Xswiftc -warnings-as-errors

test-consumer: prepare-native
	$(SDK_TOOLING) swift-consumer

test-installed-consumers: prepare-native
	$(SDK_TOOLING) rust-c-consumers

test-rust:
	cargo test --workspace --locked --offline

test-c: prepare-native
	mkdir -p .native-build
	@set -e; work=$$(mktemp -d .native-build/licensing-abi.XXXXXXXX); \
	trap 'rm -rf -- "$$work"' 0; \
	xcrun clang -std=c17 -Wall -Wextra -Werror -fsanitize=address \
	  -I crates/ffi/include crates/ffi/tests/c/abi.c -F "$(FRAMEWORK_DIR)" \
	  -framework CSoftwareLicensing -Xlinker -rpath -Xlinker "$(FRAMEWORK_DIR)" -o "$$work/abi-test"; \
	"$$work/abi-test"

clean:
	$(SDK_TOOLING) clean target .build .native-build Artifacts
