# SoftwareLicensing

Rust crates for activating, validating, releasing, and securely storing software
licenses. The core tracks access, offline grace, and interrupted operations. The
host supplies time, executes provider and storage effects, and presents the
resulting state.

| Crate                        | Use it for                             |
| ---------------------------- | -------------------------------------- |
| `software-licensing`         | License lifecycle and access decisions |
| `software-licensing-storage` | macOS Keychain or Windows DPAPI storage |

## Add the crates

Use Rust 1.99 or later. Select a published Git commit and replace
`<published-commit-sha>` with its full SHA. Use the example from that same
revision and keep your application's `Cargo.lock`.

```toml
[dependencies]
software-licensing = { git = "https://github.com/naviapps/software-licensing.git", rev = "<published-commit-sha>" }
```

For macOS Keychain or Windows DPAPI, add the storage crate to the same
`[dependencies]` table with the same revision. Cargo selects the native
implementation for your target OS.

```toml
software-licensing-storage = { git = "https://github.com/naviapps/software-licensing.git", rev = "<published-commit-sha>" }
```

If you add a separate provider crate, use its matching core revision so both
sides share the same Rust types.

## Run a local-access example

Install [rustup](https://rust-lang.org/tools/install/). On Windows, use the
MSVC toolchain with the Visual Studio C++ Build Tools and Windows SDK.
Follow the [MSVC setup guide](https://rust-lang.github.io/rustup/installation/windows-msvc.html).

Create a directory outside the SDK checkout and any existing Cargo workspace.

```sh
mkdir licensing-example
cd licensing-example
```

With rustup, save a `rust-toolchain.toml` with the Rust release [pinned by the
SDK revision](rust-toolchain.toml) before initializing the project.

```toml
[toolchain]
channel = "1.100.1"
profile = "minimal"
```

Put rustup's Cargo bin directory first on your terminal's `PATH`. On macOS and
Linux, set it in your shell.

```sh
export PATH="${CARGO_HOME:-$HOME/.cargo}/bin:$PATH"
```

On Windows, run this in PowerShell.

```powershell
$cargoHome = if ($env:CARGO_HOME) {
    $env:CARGO_HOME
} else {
    Join-Path $env:USERPROFILE '.cargo'
}
$env:Path = "$(Join-Path $cargoHome 'bin');$env:Path"
```

Initialize the project.

```sh
cargo init --bin --edition 2024
```

Add the `software-licensing` line above to the existing `[dependencies]` table in
`Cargo.toml`. Copy the
[local-access example](fixtures/consumers/rust/src/local_access.rs) from the
selected SDK revision into `src/main.rs` and run `cargo run` from the project
directory. It uses a test clock, an in-memory record, and a simulated positive
access check. Both modes of the installed Git consumer run this example.

## Drive the session

Initialize one serialized `Session` per record. Call
`Session::stage_stored_record` with loaded bytes, then dispatch
`Command::Restore { policy, record: None, now }`. Skip staging only when the
store reports absence. If you already have a decoded record from
`decode_stored_record`, pass it in `Restore.record` instead. Use Unix seconds
for command timestamps and seconds for policy intervals.

Drive `Reply.effect` until the session returns no effect. Read both the
returned `Result` and `Reply.error`. Use the credential-free `Reply.state`,
including `state.plan.is_licensed`, status, and pending-operation flags, for
access and UI. A pending save can immediately restrict access. New grants
and extended deadlines take effect after a successful acknowledgement.

- For `Effect::Provider { id, intent }`, execute the typed intent and complete
  the same ID with `EffectCompletion::Provider(reply)`.
- For `Effect::Persist { id, record }`, encode with `Record::encode`, save
  atomically and complete the same ID with `EffectCompletion::Persisted(success)`.

Use the actual completion time in `complete_effect`. The synchronous
`Command::Provider` and `Command::Persisted` forms also accept the effect ID
and a valid completion timestamp. Stale or repeated acknowledgements fail.
A failed save retains its candidate. Dispatch `RetryPersistence` to obtain a new
write ID and retry without repeating completed provider work.

### Choose an entitlement source

- A provider adapter receives `ProviderIntent::Activate` with the supplied key
  when present, or `Validate` and `Deactivate` with the saved activation. Verify
  the saved issuer and product scope before using its credentials. Return
  `ProviderReply::Activated`, `Validated`, `Deactivated`, or `Failed` for the
  same intent. Keep provider bodies and credentials out of diagnostics. For
  Polar customer license keys, see the
  [SoftwareLicensing Polar integration guide](https://github.com/naviapps/software-licensing-polar).
- For a host-owned access check, dispatch `Activate` without a key. Populate
  `AccessInput` from the intent and keep the source and plan stable.
  `access_reply` can resolve mismatches or release immediately. If it returns
  `None`, perform the access check and call it again with `has_access` set.
  This path has no remote seat.
- Use `AdoptExternallyVerifiedActivation` when the host has already verified
  authority, product scope, and current entitlement. The command validates and
  saves the activation without executing a provider call.

### Refresh, expiry, and cancellation

- Submit a license key with `Activate { license_key: Some(key), now }`.
  Re-entering the saved key validates its instance.
- Schedule automatic validation from `state.next_refresh_at` or use
  `NeedsRefresh` to read `Reply.needs_refresh`. Dispatch
  `Refresh { only_if_due: true, now }` for automatic attempts and
  `Refresh { only_if_due: false, now }` for explicit validation. Handle
  pending saves and deferred completions first. Read `Reply.outcome` for the
  final access or skip result.
- At `state.next_transition_at`, read `Session::snapshot(now)` or dispatch
  `Snapshot` to update access at a local deadline.
- Use `Deactivate` to release an activation. A due refresh can also resume a
  pending release.

`Policy` controls whether validation is enabled, its interval, the grace
intervals for request and server failures, and the retry interval. A provider's
`Failure::retry_after_seconds` can delay a retry further. Offline grace starts
at the last successful validation and stays bounded by the license expiry and
any existing grace deadline. Authoritative rejection ends access. The live
session keeps an observed clock floor so clock rollback cannot revive expired
access. A missing or invalid clock grants no access.

For asynchronous provider work, stage its result with
`stage_provider_completion`, then call `complete_provider_effect` after
observing cancellation. Cancelled validation is discarded. Known activation
and release outcomes still need to be applied and saved. To abandon an
uncompleted provider effect, `Cancel` releases its ID and leaves any journaled
mutation for recovery. If the provider call definitely never started, complete
the effect with a cancelled failure marked `MutationOutcome::NotApplied`.

If you cannot sample valid time after a provider call or write, use `None`
for the completion time. The result is retained even though the completion
returns an error. Check `has_deferred_completion` and use `resume_completion`
once time recovers. Acknowledging the retained result avoids re-running that
effect.

## Store and recover the record

The native adapters in `software-licensing-storage` provide `load()`,
`save(&[u8])`, and `delete()` on their own platform and accept up to 1 MiB of
plaintext. Both return `Option<Zeroizing<Vec<u8>>>` from a successful load.
Stage the loaded bytes when restoring. For a persistence effect,
encode the record and call `save(&bytes)`. Complete the effect as failed if
either step fails. `delete()` removes the local record. Use session deactivation
to release a provider instance.

- On macOS, import `software_licensing_storage::macos::KeychainLicenseStorage`.
  Call `KeychainLicenseStorage::new(service, account)` to select one generic-password
  item with after-first-unlock, device-only accessibility. Keep the original
  service and account to reopen an existing item.
- On Windows, import `software_licensing_storage::windows::WindowsLicenseStorage`.
  Call `WindowsLicenseStorage::new(directory, namespace)` to protect `license.dpapi`
  with current-user DPAPI. Use a private absolute directory per record. Keep the
  namespace stable for that directory.
- A custom store must provide confidential, atomic persistence and
  distinguish absence from a read failure. The core writes bounded, zeroized,
  UTF-8 version 2 records and upgrades version 1 in memory. The stored-record
  decoder also accepts older UTF-16 and UTF-32 JSON within the normalized
  1 MiB bound.

Use separate host-owned storage identities for production and tests. Keep
keys, provider instance identifiers, and record bytes out of UI, logs and
telemetry. Preserve unreadable or unsupported bytes. For a reload, use
`CheckReload` before reading and again at the replacement timestamp. Replace
the committed session only after the candidate restores and both checks pass.

- If activation succeeded and the resulting save failed, retry persistence in
  the live session. The same activation is retained.
- If activation outcome is unknown, the saved request blocks replay after
  restart. Adopt an authoritatively verified activation that matches the
  request key, or use `ConfirmActivationNotAppliedAfterExternalVerification`
  with proof it did not apply.
- If release was interrupted or failed, resume `Deactivate` with the saved
  instance. If release was confirmed before the final save failed, retry that
  save in the live session. After restart a saved pending release can still
  require provider work.
- If release was independently verified, use
  `ConfirmDeactivationAfterExternalVerification` to resolve the journal.

A cached grant or generic HTTP 404 cannot establish a mutation outcome. Keep
the recovery record and direct the user to support when authoritative
verification is unavailable. Release an occupied remote identity before
replacing it.

## Development checks

Use the [pinned toolchain](rust-toolchain.toml) and [mise tasks](mise.toml).
Fetch locked dependencies once with `mise exec -- cargo fetch --locked`, then
run `mise run check` for formatting, lint, and offline tests. For the complete
Rust API reference, run `cargo doc --workspace --no-deps --locked`.

Run `mise run check-quality` to check unused Rust dependencies and GitHub Actions
workflows. The task installs its pinned lint tools when needed.

From a clean, complete checkout, `mise run check-distribution` uses the
[host distribution plan](sdk-tooling.toml) and the
[independent Cargo consumer](fixtures/consumers/rust/src/main.rs) to verify
the exact Git commit on macOS or Windows x64. Both consumer modes exercise
the same synthetic licensing lifecycle. The portable mode verifies that only
the `software-licensing` crate is selected from the SDK. The native mode also
includes `software-licensing-storage` and verifies that both storage adapters
reject invalid arguments before accessing storage. The macOS plan also checks
Rust formatting, unused dependencies, and GitHub Actions workflows. The Windows
check requires the Visual Studio x64 C++ tools.

## License

SoftwareLicensing uses the [MIT License](LICENSE). The Rust macOS storage adapter
calls Apple's Security framework directly. When distributing binaries, retain the
applicable notices from the selected Cargo dependencies and the Rust toolchain
used to produce them.
