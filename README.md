# SoftwareLicensing

A provider-neutral Rust SDK for license lifecycle, offline access, and confidential
persistence. The core decides when access changes and when to request a provider
call or storage write. The host runs those effects and owns product scope, UI,
scheduling, and storage namespaces. Vendor integrations live in separate packages
and own their transport and provider-specific decisions.

| Crate                        | Responsibility                                     |
| ---------------------------- | -------------------------------------------------- |
| `software-licensing`         | Lifecycle, access checks, and transaction recovery |
| `software-licensing-macos`   | Keychain storage for one confidential record       |
| `software-licensing-windows` | User-scoped DPAPI storage for one encrypted record |

## Add a dependency

Add the core to your Cargo workspace and pin an existing full Git revision.

```toml
[dependencies]
software-licensing = { git = "https://github.com/naviapps/software-licensing.git", rev = "<full-commit-sha>" }
```

Use the same URL and revision for the storage crate on your target platform.
Keep the consuming application's Cargo.lock. For a runnable example that
acknowledges persistence and observes access expiry with a synthetic clock,
see the [standalone Rust client](fixtures/consumers/rust/src/main.rs).

## Drive the session

Create one `Session` for the record. Dispatch `Command::Restore` with the host's
`Policy`, the decoded stored record or its absence, and the current Unix time in
seconds. A host reading bytes can use `Session::stage_stored_record` before the
initial restore and supply `record: None` to restore the staged record. Treat a
read or restore failure as a recovery case and retain the original bytes.

Process each returned effect before continuing the operation.

1. For `Effect::Provider`, pass its typed `ProviderIntent` to the provider and
   deliver the `ProviderReply` to the same effect ID. Validation and release
   always carry the saved activation for issuer checks.
2. For `Effect::Persist`, use `Record::encode` for bounded, zeroized UTF-8 JSON.
   Atomically write it and acknowledge that exact attempt with `Command::Persisted`.
   Each retry has a new effect ID. A stale or repeated acknowledgement cannot
   advance the operation.
3. Use the returned credential-free `State` for UI and access decisions. A failed
   write can restrict access immediately. New grants and renewed deadlines
   require a successful acknowledgement.

`access_reply` maps a host-owned, read-only access check to provider-neutral
activation and validation replies. `None` requests a host access check. It
preserves the host's source and plan identity and uses no license key or remote
instance. Use a separate provider adapter when the integration manages remote
credentials or seats.

A host that awaits provider work can retain the result with
`Session::stage_provider_completion` and apply it with
`Session::complete_provider_effect` after observing cancellation. A cancelled
validation discards its result. Known activation and release outcomes still
need to be applied and saved. If the clock is unavailable after a provider call
or save finishes, pass `None` as the completion time, then apply the retained
outcome with `Session::resume_completion` once the clock recovers.

## Schedule refresh and access changes

Use `next_refresh_at` to schedule automatic validation and `next_transition_at`
to recheck access at a local deadline. Dispatch `Command::Refresh` with
`only_if_due: true` for automatic work and `false` for explicit validation.
The final refresh outcome reflects access at persistence completion and may
indicate expiry if the deadline passed during the save.

Offline grace starts from the last successful validation and is bounded by the
license expiry and any existing grace deadline. Repeated failures cannot extend
it. Authoritative rejection ends access. A live session's observed wall-clock
floor prevents rollback from restoring expired access. An invalid clock grants
no access. Read-only snapshots leave storage untouched, so observations since
the last successful write remain in memory.

## Storage and recovery

Use stable, host-owned identifiers and coordinate each record through a single
session. Keep license keys, provider instance identifiers, and raw records out
of logs, telemetry, and UI.

- `KeychainLicenseStorage::new(service, account)` scopes a generic-password
  item to the selected macOS Keychain identifiers. Reuse the original service
  and account to open an existing record. Updates preserve the item's
  after-first-unlock, device-only accessibility.
- `WindowsLicenseStorage::new(directory, namespace)` protects one
  `license.dpapi` file using current-user DPAPI and additional namespace
  entropy. Use a separate private absolute directory per record and keep the
  namespace stable. The namespace does not select a file. Writes replace
  ciphertext atomically and failed replacement retains the previous bytes.

The session writes UTF-8 version 2 records and upgrades version 1 in memory on
restore. Only an absent value denotes an empty store. Corrupt or unsupported
records stay untouched. Both platform adapters limit plaintext records to
1 MiB. The core's custom-storage decoder measures the normalized compact UTF-8
record and accepts older UTF-16 and UTF-32 JSON. For a reload, check
`Command::CheckReload` before reading and again at the replacement timestamp.
Keep the committed session if reading, restoring, or checking the clock fails.

### Activation and release

The session saves an activation intent before calling a provider. If the
outcome is unknown, the saved request blocks replay across restarts.
Cancellation before provider entry can clear a known unapplied request.
Cancellation after entry alone cannot establish whether the provider applied
the mutation. If a provider issued an activation but the save fails,
`Command::RetryPersistence` retries the same candidate.

Deactivation saves an inaccessible pending release before contacting the
provider. A failed or interrupted release retains the instance for retry.
After confirmed release, a failed final save can be retried in the live
session without another provider call. Following a restart, the saved pending
release can still require a provider call for that instance. A storage
adapter's `delete()` removes only the local record.

### Externally verified recovery

`Command::AdoptExternallyVerifiedActivation` accepts an activation only after
the host verifies authority, product scope, and current entitlement. It checks
the values and persists the candidate. A pending activation must match the
saved request key. Replacing an occupied remote identity requires first
releasing it.

`Command::ConfirmActivationNotAppliedAfterExternalVerification` and
`Command::ConfirmDeactivationAfterExternalVerification` resolve journaled
mutations after authoritative confirmation. A cached grant or generic HTTP
404 provides insufficient evidence. If the provider cannot establish the
outcome, keep the pending record and direct the user to support.

## Development checks

Use the [pinned Rust toolchain](rust-toolchain.toml) and
[developer tools](mise.toml). From the SDK root, run:

```sh
mise exec -- cargo fetch --locked
mise run check
```

The source gate runs formatting, Clippy, and offline workspace tests against the
lockfile. The [SDK workflow](.github/workflows/check.yml) runs this gate on macOS
and locked workspace tests on Windows x64. Fixtures use synthetic replies and
disposable storage.

Run `mise run check-distribution` from a clean, complete SDK checkout on macOS or
Windows x64. The [distribution plan](sdk-tooling.toml) runs static quality checks
on macOS and runs an independent Cargo client resolved from the exact Git commit
on both platforms. To run the client check directly, prepare the [pinned registry
helper's locked dependencies](https://github.com/naviapps/sdk-tooling/blob/main/docs/REFERENCE.md#git-and-registry-rust-packages)
in the producer Cargo home first.

```sh
mise run sdk-tooling -- rust-consumers
```

For Windows, install Visual Studio C++ tools for the x64 target and add
`--windows-architecture x64` to the client check. The distribution plan installs
the pinned Rust toolchain and x64 target on Windows. You can run the distribution
checks for the intended commit on `main` with GitHub Actions.

```sh
gh workflow run check-sdk-distribution.yml -R naviapps/sdk-tooling \
  -f sdk=software-licensing -f "revision=$(git rev-parse HEAD)"
```

## License

SoftwareLicensing uses the [MIT License](LICENSE). The macOS storage adapter
retains the [LicenseKit notice](ThirdParty/LicenseKit/LICENSE). When distributing
binaries, retain the applicable notices from the selected Cargo dependencies
and the Rust toolchain used to produce them.
