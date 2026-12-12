SDK_TOOLING ?= mise run sdk-tooling --
DOTNET_BIN ?= dotnet
FRAMEWORK_DIR := $(CURDIR)/Artifacts/CSoftwareLicensing.xcframework/macos-arm64_x86_64

.DEFAULT_GOAL := check
.PHONY: check check-source test-managed check-distribution native native-verify check-header generate-header lint test test-rust test-distribution-tools test-dotnet test-c test-consumer test-installed-consumers format clean

check: check-source test test-consumer

check-source: lint check-header test-rust test-managed

check-distribution: test-distribution-tools test-dotnet test-c

native:
	$(SDK_TOOLING) xcframework

native-verify:
	$(SDK_TOOLING) xcframework --verify

# Framework verification checks the same generated C declarations.
ifneq ($(filter check-distribution native-verify test-c test-dotnet,$(MAKECMDGOALS)),)
check-header: native-verify
else
check-header:
	$(SDK_TOOLING) c-headers check
endif

# An installed C consumer can use declarations already checked by this invocation.
ifneq ($(filter check check-source check-header check-distribution native-verify test-c test-dotnet,$(MAKECMDGOALS)),)
test-installed-consumers: | check-header
endif

generate-header:
	$(SDK_TOOLING) c-headers generate

lint:
	$(SDK_TOOLING) quality check --dotnet
	cargo clippy --workspace --all-targets --locked --offline -- -D warnings

format:
	$(SDK_TOOLING) quality format --dotnet

test:
	swift test -Xswiftc -warnings-as-errors

test-consumer:
	$(SDK_TOOLING) swift-consumer

test-installed-consumers:
	$(SDK_TOOLING) rust-c-consumers

test-distribution-tools:
	$(SDK_TOOLING) python -m unittest discover -s distribution/tests -v

test-rust:
	cargo test --workspace --locked --offline

test-dotnet: native-verify
	DOTNET_BIN="$(DOTNET_BIN)" $(SDK_TOOLING) python distribution/verify_dotnet.py

test-c: native-verify
	mkdir -p .native-build
	@set -e; work=$$(mktemp -d .native-build/licensing-abi.XXXXXXXX); \
	trap 'rm -rf -- "$$work"' 0; \
	xcrun clang -std=c17 -Wall -Wextra -Werror -fsanitize=address \
	  -I crates/ffi/include crates/ffi/tests/c/abi.c -F "$(FRAMEWORK_DIR)" \
	  -framework CSoftwareLicensing -Xlinker -rpath -Xlinker "$(FRAMEWORK_DIR)" -o "$$work/abi-test"; \
	"$$work/abi-test"

ifneq ($(filter check-distribution test-dotnet,$(MAKECMDGOALS)),)
# Full binding validation includes the managed-only scenarios.
test-managed: test-dotnet
else
test-managed:
	DOTNET_BIN="$(DOTNET_BIN)" $(SDK_TOOLING) python distribution/verify_dotnet.py --source-only
endif

clean:
	$(SDK_TOOLING) clean target .build .native-build \
		bindings/dotnet/src/NaviApps.SoftwareLicensing/bin \
		bindings/dotnet/src/NaviApps.SoftwareLicensing/obj \
		bindings/dotnet/tests/SoftwareLicensing.Tests/bin \
		bindings/dotnet/tests/SoftwareLicensing.Tests/obj
