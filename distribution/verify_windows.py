#!/usr/bin/env python3
"""Build and exercise the native Windows x64 Software Licensing SDK."""

import subprocess
import sys
from pathlib import Path

from sdk_tooling import artifacts, windows
from sdk_tooling.adapters import support_inputs
from sdk_tooling.binding_checks import check_c
from sdk_tooling.c_headers import prepare_generated
from sdk_tooling.native_plan import ffi_product
from sdk_tooling.windows_delivery import (
    TARGET,
    acceptance_source,
    locked_fetch_args,
    stage_verified_library,
)
from sdk_tooling.workspaces import temporary_workspace

ROOT = Path(__file__).resolve().parents[1]


def main():
    if sys.platform != "win32" or sys.getwindowsversion().build < 26100:
        raise ValueError("Windows 11 build 26100 or later is required for the DPAPI fixture")
    source = acceptance_source(ROOT, match_actions=True)
    support = support_inputs(ROOT)
    host = windows.host_architecture()
    env, tools = windows.native_msvc_environment(host, target_architecture="x64")
    subprocess.run(locked_fetch_args(), cwd=ROOT, env=env, check=True)
    prepare_generated(ROOT, env=env)
    native = ffi_product(ROOT)
    built = windows.build_library(native, env, tools, "x64", native_host=host)
    workspace = ("--workspace", "--target", TARGET, "--locked", "--offline")
    subprocess.run(
        ("cargo", "clippy", *workspace, "--all-targets", "--", "-D", "warnings"),
        cwd=ROOT,
        env=env,
        check=True,
    )
    subprocess.run(("cargo", "test", *workspace), cwd=ROOT, env=env, check=True)
    output = ROOT / ".native-build"
    with temporary_workspace(output, prefix="licensing-x64-") as candidate:
        with artifacts.build_lock(output):
            verified, receipt = windows.verify_artifact(native, "x64", environment=env)
            toolchain = {"backend": "msvc", "host": windows.MSVC_TARGETS[host], "target": TARGET}
            if verified != built or receipt.get("toolchain") != toolchain:
                raise ValueError("Windows x64 library differs from the selected host build")
            dll, import_library = stage_verified_library(native, built, candidate, receipt)
            (header,) = native.headers
            header_digest = receipt["inputs"][header.relative_to(ROOT).as_posix()]
            installed_header = artifacts.stage_native(
                header, candidate / header.name, expected_sha256=header_digest
            )
        for fixture in (native.ffi / "tests/c/abi.c", ROOT / "fixtures/consumers/c/main.c"):
            check_c(
                source=fixture,
                include_dirs=(candidate,),
                library=dll,
                work_parent=output,
                argv=("--windows-architecture", "x64"),
            )
        expected = {
            dll.name: receipt["outputs"][dll.name],
            import_library.name: receipt["outputs"][import_library.name],
            installed_header.name: header_digest,
        }
        if artifacts.hashes((dll, import_library, installed_header), candidate) != expected:
            raise ValueError("Staged native files changed during C acceptance")
        if source != acceptance_source(ROOT, match_actions=True) or support != support_inputs(ROOT):
            raise ValueError("SDK source or support files changed during Windows acceptance")
    print(f"Windows x64 Software Licensing Rust and C acceptance passed on {host}.")


if __name__ == "__main__":
    main()
