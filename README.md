# SoftwareLicensing

Reusable licensing SDK for native applications. Rust owns license values,
operation admission, validation decisions, offline grace, persistence transactions,
and callback result mapping. The Swift manager executes native effects. Rust and
C hosts drive the effects explicitly. Host apps own product scope, commercial
policy, UI and secure-storage namespaces.

Start with [SwiftPM installation](#swiftpm-installation) or
[Rust and C installation](#rust-and-c-installation). The
[storage and recovery contract](#storage-and-recovery) applies to every interface.
Maintainers use [build and acceptance](#build-and-acceptance) and
[development tooling](#development-tooling).

## Layout

| Path                        | Contents                                   |
| --------------------------- | ------------------------------------------ |
| `crates/`                   | Rust implementation and C ABI declarations |
| `crates/ffi/tests/c/`       | C ABI tests                                |
| `Sources/`, `Tests/`        | Swift bindings and tests                   |
| `fixtures/consumers/`       | Independent SDK clients                    |
| `sdk-tooling.toml`          | Native distribution and consumer checks    |
| `Artifacts/`, `ThirdParty/` | Generated frameworks and upstream notices  |

## Products

| Component              | Swift                                            | Rust                                                        |
| ---------------------- | ------------------------------------------------ | ----------------------------------------------------------- |
| Lifecycle and recovery | `SoftwareLicensing`                              | `software-licensing`                                        |
| Native access callback | `CallbackLicenseProvider` in `SoftwareLicensing` | Core callback mapper                                        |
| Secure storage         | Host-supplied `LicenseStorage`                   | `software-licensing-macos` and `software-licensing-windows` |

The base exposes only lifecycle, secure storage and host-owned callback behavior.
Its Rust/C runtime has no vendor codecs or HTTP dependencies. Vendor providers
live in independent packages and binaries. Swift providers implement
`LicenseProvider`. Native providers use the public JSON values.
Native vendor frameworks remain configured by the host.
The SDK does not implement checkout, billing, merchant APIs or license issuance.

## Requirements

- Swift 6.3 and macOS 26 or later. The universal framework supports ARM64 and Intel.
- Rust development uses the toolchain pinned in [`rust-toolchain.toml`](rust-toolchain.toml).

## SwiftPM installation

SwiftPM downloads and verifies the universal framework from the SDK release.
Save the following as `Package.swift` in your host package.

```swift
// swift-tools-version: 6.3
import PackageDescription

let package = Package(
  name: "MyApp",
  platforms: [.macOS(.v26)],
  dependencies: [
    .package(url: "https://github.com/naviapps/software-licensing.git", exact: "0.1.0"),
  ],
  targets: [
    .executableTarget(
      name: "MyApp",
      dependencies: [
        .product(name: "SoftwareLicensing", package: "software-licensing"),
      ]),
  ]
)
```

For a first run, save the [standalone Swift example][swift-consumer] from the
selected revision as `Sources/MyApp/Consumer.swift` in your package, then run
`swift run MyApp` from the package directory. The example exercises the public
lifecycle with in-memory storage and synthetic access checks. The SDK tests
this same client against the prepared framework.

[swift-consumer]: fixtures/consumers/swift/Sources/CoreLifecycleConsumer/Consumer.swift

In an app, supply its own source, plan, confidential storage and read-only
access check.

```swift
import SoftwareLicensing

@MainActor
func makeLicenseManager(
  source: LicenseSource, planIdentifier: String, storage: any LicenseStorage,
  checkAccess: @escaping @Sendable () async throws -> Bool
) throws -> LicenseManager {
  let configuration = try CallbackLicenseProvider.Configuration(
    source: source, planIdentifier: planIdentifier)
  let provider = CallbackLicenseProvider(configuration: configuration, checkAccess: checkAccess)
  return try LicenseManager(provider: provider, storage: storage)
}
```

The manager restores the existing record from the supplied storage. Check
`initialRestoreError` before using that record. Call `try await manager.activate(.automatic)`
from the app's activation action. To retain an existing callback activation, pass
its original source and plan values unchanged; no vendor identity is built into
the facade. Callback activation has no license key or remote instance. Key-based
providers are supplied separately through the same generic port.

`checkAccess` must only read host access, without creating or releasing remote instances.
`CallbackLicenseProvider` failures are `LicenseError` values with
`mutationOutcome: .notApplied` because this adapter only reads host access.
Typed error codes, status codes and retry delays are preserved; untyped failures
become `transportFailure` and cancellation becomes `cancelled`. The manager still
throws `CancellationError` for cancellation and durably clears failed callback
activation intents before returning the failure. A later uncancelled activation
can retry, including after restart.

Keep the manager on the application actor. Its `state` is a time-evaluated,
credential-free snapshot. `needsRefresh()` is a scheduling decision; `refresh()`
explicitly validates even when the normal interval has not elapsed. Host apps
should call `refresh(onlyIfDue: true)` at startup or resume and use an explicit
refresh when users request it.
Snapshot equality uses the exact spelling of normalized provider source and plan
identifiers, so a change to either spelling remains visible to observers.
Use `plan` to read the current snapshot's plan. Use `needsRefresh(now:)` to supply
an observed wall time without calling the manager clock, provider or storage.
The session records that time for rollback protection. An unsupported explicit
time remains due.
When the manager clock is unavailable, snapshot reads and new observers see an
unlicensed state, and refresh eligibility reports due. Existing observers receive
the unlicensed snapshot when a snapshot read encounters the clock failure. The
next valid snapshot read restores the time-evaluated state without provider or
storage calls.
`nextRefreshAt` is the earliest automatic validation time; `nextTransitionAt` is
a local access deadline. These have different purposes. Retry timing is calculated
in Rust and persisted, including server `retryAfterSeconds` advice. The default
transient-failure retry interval is 60 seconds; the host selects policy and owns timers.

`refresh()` returns `LicenseRefreshResult` with a typed `LicenseRefreshOutcome`.
Swift case names match the JSON values emitted by Rust.

| Wire / Swift case               | Meaning                                                                              |
| ------------------------------- | ------------------------------------------------------------------------------------ |
| `validated`                     | The provider accepted validation and committed access is active.                     |
| `gracePeriod`                   | The check failed and committed access has bounded offline grace.                     |
| `expired`                       | Committed access is expired.                                                         |
| `invalid`                       | Committed access is invalid, including rejection or failed validation without grace. |
| `deactivated`                   | Refresh completed a pending release and durably cleared its activation.              |
| `skippedActivationInProgress`   | Activation already owns the provider operation.                                      |
| `skippedRefreshInProgress`      | Validation already owns the provider operation.                                      |
| `skippedDeactivationInProgress` | Release is already in flight.                                                        |
| `skippedNoActivation`           | There is no saved activation to validate.                                            |
| `skippedRefreshDisabled`        | Policy disables refresh of the saved activation.                                     |
| `skippedNotDue`                 | An automatic refresh was requested before its eligible time.                         |

Validation outcomes are evaluated at persistence completion, so a deadline reached
while saving produces `expired` or `invalid`. Inspect `state.lastRefreshFailure`
for validation failure details. Cancellation, storage failures and failures to
resume a release throw. Unknown wire outcomes and missing final refresh outcomes
are errors. Swift consumers switching over this public enum should handle future
cases with `@unknown default` and avoid inferring access from an unknown outcome.

Swift `states()` publishes credential-free snapshots, including in-flight
operations and local persistence failures. Each consumer buffers the latest
snapshot. Cancel iteration to unsubscribe. Schedule a local read of `state` at
`nextTransitionAt` to reflect expiration or the end of offline grace without
network requests. Re-evaluate on resume as well. The host owns scheduling.
Rust owns the transition time and resulting access state.

## Externally verified activation

`adoptExternallyVerifiedActivation(_:)` imports a value whose provider authority,
product scope and current entitlement the host has verified. The Rust/C command is
`adoptExternallyVerifiedActivation`. It checks value shape and expiration and
persists the candidate; it does not contact a provider, verify a receipt or prove
entitlement. Successful persistence can grant access, so never pass untrusted
input or an old cached grant as fresh verification. Use normal activation or
validation when the SDK's configured provider should establish entitlement.
An existing remote credential can only be renewed under the same source/key/instance
identity; importing a different identity requires releasing it first. Pending
activation recovery must match the saved request key. A provider returning another
key cannot resolve that request or grant access.

## Storage and recovery

One manager exclusively coordinates each namespace. Activation and validation
state are stored together in one versioned confidential record. The Rust
`KeychainLicenseStorage` uses a generic password item under a host-selected
service and account in the default macOS Keychain. It preserves the lookup and
write attributes of the previous Swift adapter, so an app can continue reading
its existing item with the same identifiers. Only an absent item yields an
empty store. Keychain updates replace the existing item atomically. Windows
uses current-user DPAPI, namespace
entropy and atomic encrypted-file replacement in a host-selected private directory.
No machine-wide encryption or security-setting changes are used. Windows temporary
files become cleanup-owned only after exclusive creation succeeds; collisions
preserve existing bytes and try up to 32 new candidates. Failed writes or replacement
clean up only the owned temporary file and preserve the previous target.

Each Windows storage directory owns one `license.dpapi` record. The `namespace`
supplies DPAPI entropy only; it does not select a file or partition the directory.
Use a distinct private absolute directory for each logical record/manager namespace,
and keep both directory and namespace stable. For example, two records can use
separate `.../app-A/license` and `.../app-B/license` directories with their own
stable namespace strings.

The host selects a stable namespace for its current record. Persisted record
version **2** accepts version **1** records and upgrades them in memory without
I/O. The next successful transaction writes version 2. Original credentials,
instance identifiers and source values are retained. Unknown versions and corrupt
records block mutation and leave the stored bytes untouched. `reload()` retries
reading those bytes; it never replaces them with an empty grant.
An invalid startup clock also blocks mutation. After the clock recovers, reload
or retry persistence to restore the saved record.
State and refresh-eligibility reads continue observing the committed session while
reload loads storage. Other mutations remain excluded until the replacement is ready.

Rust/C ABI is **7**, independently of the storage schema. Swift reports
`incompatibleABIVersion` before reading storage when the native ABI does not match.
Ship matching headers, Swift bindings and native artifacts together.
`unsupportedVersion` denotes a persisted-record version error only; existing
records containing that historical failure remain readable.

C drivers acknowledge host effects with `software_licensing_session_complete_provider`
or `software_licensing_session_complete_persistence`. Pass a nonfinite timestamp
to retain a completed effect when the clock is unavailable, then apply it once
with `software_licensing_session_resume_completion`. These entry points replace
the ABI 6 `completeEffect` and `resumeCompletion` JSON commands. Provider result
JSON is passed directly without a command envelope.

Custom Swift `LicenseStorage` implementations provide only atomic
load and save operations. Return the stored bytes directly. Only an absent
value denotes an empty store. Rust decodes present bytes before the host samples
the restore time. It rejects a present empty value, malformed JSON, JSON null
and other scalar values as storage failures. Swift reads UTF-8
(including a byte-order mark), UTF-16 and UTF-32 JSON from custom stores.
The SDK's own sessions pass Rust-generated UTF-8 directly to storage.
Windows Rust storage encrypts the supplied bytes. Its C entry point
`software_licensing_windows_storage` checks that the input is valid, non-null
UTF-8 JSON before encrypting the exact supplied bytes.
The 1 MiB custom-storage limit applies to the compact UTF-8 record,
so formatting whitespace does not count. Keychain and DPAPI storage apply
their existing 1 MiB limit to plaintext record bytes.
Deactivation saves its recovery state. Rust `KeychainLicenseStorage::delete()`
and `WindowsLicenseStorage::delete()` are explicit host operations. C hosts
pass the `directory`, `namespace` and `operation: "delete"` request members to
`software_licensing_windows_storage` with a null record pointer and zero length.
Use lifecycle deactivation to release a remote activation. Storage deletion
removes only the local record.

Activation saves a confidential intent before invoking its provider. The saved
intent contains the request, never a grant. If the process exits before confirming
the response, or a mutation fails with `mutationOutcome: unknown`,
`hasPendingActivation` blocks another activation, refresh or deactivation.
`lastOperationFailure` contains only stable failure metadata, never credentials.
A request known not to have applied durably clears its intent before returning
its failure. Cancellation before provider entry is known not applied; cancellation
after entry alone cannot establish that fact. Providers should preserve that distinction.

Unknown mutation failures throw `mutationOutcomeUnknown`. They must not be treated
as ordinary retryable activation failures. A host with fresh authoritative external
verification may resolve a matching issued instance through
`adoptExternallyVerifiedActivation`, or confirm a request did not apply through
`confirmActivationNotAppliedAfterExternalVerification`. The matching deactivation
confirmation API completes a release only after the host has external proof.
Neither confirmation API verifies authority itself. A generic 404 or an old cached
value is not that proof. If the provider cannot recover an unknown instance, the
host must offer support rather than silently create another remote seat.

Failed writes retain a pending transaction in memory. `retryPersistence()` saves
that candidate without making another activation request. If the write was the
first step of deactivation, it then resumes that already-planned release. Same-key activation
validates the saved instance; replacing a different key requires deactivation.
A retry while a write awaits completion fails with `operationInProgress`. Each
write attempt has its own opaque effect ID, including retries and the writes before
and after provider release. Save each emitted candidate once, then acknowledge
that exact ID once with `persisted`. Only a failed attempt can be retried. Late
or repeated acknowledgements cannot commit a candidate or advance a later
operation. The Swift manager handles these receipts internally.
If the final write after a successful release fails, retrying it in the same manager
does not call the provider again. After a restart, only the saved pending-release
marker remains, so recovery must ask the provider to release that instance again.
A saved release with no recorded failure is eligible for automatic refresh
immediately, regardless of the previous validation schedule. If a release
failure set a retry deadline, that deadline still applies after restart.
While a save is pending or has failed, validation rejection, shorter expiration
and bounded offline grace restrict access immediately. New activation grants,
plan changes and renewed deadlines require a successful save. The committed
record and pending candidate remain available for recovery; after restart only
the saved record can be restored.
A remotely created activation cannot be made durable if storage never succeeds
before the process exits. Surface the storage failure and retry it before exiting.

If a custom clock becomes unavailable after a save or provider call completes,
the Rust session retains the outcome until it can apply it at a valid time.
Access is never granted using an invalid time. After the clock recovers,
`retryPersistence()` acknowledges the saved result and
continues recovery without repeating a completed provider call or successful save.
A failed save becomes retryable after its failure is acknowledged. Cancellation
during that acknowledgement leaves the next write for a later request. Normal async
operations resume this recovery before starting their new work. In-memory completions
last for the process lifetime. The confidential journal governs recovery after restart.
Reloading requires one valid idle snapshot; a failed clock read never permits
replacement of an active session or a pending write. Reload owns its clock and
storage callbacks through replacement, rejecting reentrant mutations and reloads.
Read-only queries and new state observers continue to see the committed session.
Failed reads or schema validation keep the previous session and stored bytes intact.
Rust checks reload admission before storage access and again at the replacement
timestamp. A clock older than the live session's observed time, even by less than
a second, returns `clockRollback` instead of reviving an already observed expiration.
Wait for time to catch up or complete an authoritative provider validation; reloading
stored bytes alone cannot reset the clock floor. C drivers use `checkReload` at both
boundaries when replacing a live session; initial restore has no prior live floor.
Swift finishes state streams when the manager deinitializes. C callers destroy a
session only when they have exclusive ownership and all calls have finished.

Activation, refresh, deactivation and persistence retry check cancellation before
starting recovery and before invoking a provider. An already-cancelled request
does not reload or save recovery storage or invoke provider callbacks. Once a
provider accepts activation or release, its outcome is still saved even if the
request became cancelled during that call. Validation only reads remote state; a
cancelled validation ignores both a late result and a late provider failure. If
cancellation follows a saved
pending-release marker but precedes the provider call, an uncancelled retry can
resume that release.

Deactivation first saves an inaccessible pending-release record, then calls the
provider. A transport failure or cancellation preserves the instance identifier;
`deactivate()` or `refresh()` can resume the release after restart. Only successful
release clears the credential. Expired/rejected credentials remain inaccessible
but available for renewal validation and release.

Offline grace is anchored to the last successful validation, bounded by license
expiration and any existing grace deadline. Repeated failures cannot extend it.
Definitive rejection, expiration or invalid configuration cannot grant grace.
A live session retains the largest wall time it has observed, so moving the clock
back cannot restore access after observed expiry. Successful authoritative
validation/activation can establish a fresh boundary after durable saving. Every
normal transaction also retains its observation boundary in the confidential
record. Reading a snapshot performs no storage writes, so observations since the
last successful write are not durable across process exit. This is not tamper-proof
offline licensing or a substitute for the provider's authoritative check.

## Provider boundary

The base orders provider effects and validates returned activation/validation values;
it does not perform HTTP, define vendor endpoints or interpret vendor response bodies.
A separate provider package owns transport, scope validation, retry policy and its own
native binary. Provider adapters must retain an existing app's source strings and
stored activation identity. No base native internals are exposed to provider modules.

A Swift host that links its own Rust session and provider can use
`LicenseManager(sessionFactory:storage:)`. The driver only exposes provider effect
identifiers to Swift. `LicenseManager` stages saved bytes, acknowledges writes,
and publishes snapshots as it does with a Swift `LicenseProvider`. The Rust
session retains completed effects across clock failures and decides whether a failed
write can be retried. Use `Session::stage_provider_completion` when native provider
work finishes, then call `Session::complete_provider_effect` when the awaiting
host resumes so cancellation can discard validation without discarding a known
activation or release. The factory must create a fresh driver on each call so
reload can validate a saved record before replacing the live session.

## Rust and C installation

Add the core to an independent Cargo workspace using a published full Git revision:

```toml
[dependencies]
software-licensing = { git = "https://github.com/naviapps/software-licensing.git", rev = "<published-full-40-character-commit-revision>" }
```

Replace the placeholder with the commit you selected. Import `software_licensing`
and keep your own `Cargo.lock`. Use `software-licensing-macos` for Keychain or
`software-licensing-windows` for DPAPI at the same URL and revision. Construct
`software_licensing_macos::KeychainLicenseStorage::new(service, account)` with
stable app-owned identifiers. Its `load()` returns zeroizing plaintext bytes,
`save(bytes)` atomically stores the supplied record, and `delete()` explicitly
removes the item.
For a first run, copy the [standalone Rust example](fixtures/consumers/rust/src/main.rs)
from that revision into `src/main.rs` of a Cargo binary project and run `cargo run`.
It exercises persistence acknowledgement and expiry with synthetic data.

The core `Session` returns effects for the caller to execute. A persistence
effect shares its immutable `Arc<Record>` with the session and later attempts
to write that candidate. Pass `record.as_ref()` to APIs expecting `&Record`.
A Rust bridge can use `Reply::into_wire_parts()` to get session metadata and
separate persistence bytes. When the native bridge owns the provider, use
`Reply::into_native_provider_wire_parts()` to retain the request in Rust and
return only its receipt ID. Swift hosts pass the two buffers as
`LicenseSessionReply` from their `LicenseSessionDriver`.
C callers read the `persist` receipt ID with `software_licensing_json_view`
and copy the record from `software_licensing_json_persistence_record` before
destroying the result owner. Write those UTF-8 bytes atomically before sending
the receipt back to the session.

For C on macOS, download `CSoftwareLicensing.xcframework.zip` from the
[SDK release](https://github.com/naviapps/software-licensing/releases/tag/v0.1.0)
and check its SHA-256 against the release's `xcframeworks.json`.
Copy `CSoftwareLicensing.framework` from the `macos-arm64_x86_64` slice to an
installation directory. Keep its bundled `Resources/ThirdPartyNotices.txt`.
Include `<CSoftwareLicensing/software_licensing.h>`
and link the installed framework. With `sdk_install` set to the absolute
installation directory and your source in `main.c`:

```sh
xcrun clang -std=c17 main.c -F "$sdk_install" -framework CSoftwareLicensing \
  -Wl,-rpath,"$sdk_install" -o licensing-client
./licensing-client
```

This is the same framework and header used by the independent fixture under
`fixtures/consumers/c/`. Preserve the original notices when redistributing the
binary. The C client needs no Cargo workspace or SDK development tooling.

For C on Windows, use the matching x64 DLL and import library built by
[Windows native acceptance](#windows-native-acceptance). Include the generated
`software_licensing.h`, link the `.dll.lib` and place the DLL beside the x64
application executable. Retain the runtime notices with the DLL.

## Historical SwiftPM and .NET installation

Existing consumers can refer to the
[direct Git SwiftPM instructions](https://github.com/naviapps/software-licensing/blob/97be8d472eff21301d0c61af8b76760ec1e50839/README.md#swiftpm-installation)
and the [.NET guide](https://github.com/naviapps/software-licensing/blob/97be8d472eff21301d0c61af8b76760ec1e50839/bindings/dotnet/README.md)
at the last revision with the bundled framework and .NET binding.

## Build and acceptance

For Rust changes, use the pinned Rust toolchain and run `cargo fetch --locked`
and `make check-source` from the repository root. This runs rustfmt, Clippy and
the workspace tests with Cargo.

On macOS, review `mise.toml` and run the contributor setup and checks from the SDK root:

```sh
mise trust mise.toml
mise install
mise exec -- rustup target add aarch64-apple-darwin x86_64-apple-darwin
mise exec -- cargo fetch --locked
mise exec -- make check
```

`make check` prepares the local framework, then runs lint, Clippy, Rust and
strict Swift tests, the C ABI fixture under AddressSanitizer and the independent
[SwiftPM consumer][swift-consumer]. The [native build declaration](sdk-tooling.toml)
pins SDK Tooling and records the build policy.
Set `DEVELOPER_DIR` to select Xcode. Use `mise exec -- make check-bindings`
for lint and the native C ABI fixture or `mise exec -- make format` to format
source files.
For direct SwiftPM builds of an edited checkout, run `mise exec -- make prepare-native`
then use `SDK_TOOLING_LOCAL_FRAMEWORKS=1 swift build`.
`make native` aliases `make prepare-native`, which generates or reuses the
verified framework and receipt under `Artifacts/`. SDK Tooling generates the
C header and module map under `crates/ffi/` and embeds both in the framework.
Run `mise exec -- make generate-header` to generate only the declarations,
`make check-header` to verify them or `make native-verify` to verify the
framework and receipt.

## Development tooling

The [shared CI workflow](.github/workflows/check.yml) runs the same strict Swift
tests and standalone Swift consumer on macOS 26 and 27 after preparing the
native framework from source. The Windows x64 source
job runs Rust tests. These checks use synthetic fixture providers and disposable
storage without using product credentials, a live provider or Keychain items.

### Distribution checks

On macOS, `mise exec -- make check-distribution` prepares and verifies the framework,
tests C ownership under AddressSanitizer, tests the distribution driver and
runs the independent Rust and C consumers. Run `make test-c` to check the
C ABI fixture by itself.

Use `mise exec -- make test-installed-consumers` from a clean, complete SDK
checkout. The Rust fixture uses a local mirror of the exact SDK commit. The C
fixture uses the copied framework, header and notices. Both exercise synthetic
entitlement with a fixed clock.

Maintainers can run the macOS and Windows x64 distribution gates in the
SDK Tooling repository. Run this from the intended commit on `main`:

```sh
gh workflow run check-sdk-distribution.yml -R naviapps/sdk-tooling \
  -f sdk=software-licensing -f "revision=$(git rev-parse HEAD)"
```

### Windows native acceptance

Use a clean committed checkout on an owned Windows 11 worker (build 26100 or
later). Install the pinned Python and uv from [`mise.toml`](mise.toml),
host-native Visual Studio C++ tools for the x64 target, and the host-native Rust
toolchain from [`rust-toolchain.toml`](rust-toolchain.toml) with the
`x86_64-pc-windows-msvc` target. On ARM64, the x64 test programs run under emulation.

```powershell
mise run sdk-tooling -- windows accept
```

SDK Tooling prepares the pinned cbindgen, runs the Windows x64 Rust tests and
exercises the verified DLL with the C ABI and standalone lifecycle fixtures.
The Rust lifecycle fixture uses synthetic activation, reopen, refresh and
deactivation with disposable current-user DPAPI storage. Dedicated storage tests
cover exact bytes, incorrect namespace entropy and invalid input. The DLL,
import library, runtime notices and native receipt
stay under `.native-build/windows/win-x64/`. The generated public header is
`crates/ffi/include/software_licensing.h`. Hosted distribution runs the same
native acceptance on Windows x64.

## License

SoftwareLicensing is available under the [MIT License](LICENSE).
`ThirdParty/` retains Rust text notices, their provenance and the LicenseKit notice
for the storage adapter lineage. SDK Tooling reads registry dependency notices
from verified Cargo archives and `COPYRIGHT-library.html` from the pinned compiler.
The macOS framework contains the MIT license and original notices in
`Resources/ThirdPartyNotices.txt`. The Windows native build includes the
original notices in its `ThirdParty/` directory.
