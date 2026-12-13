#!/usr/bin/env python3
"""Build and exercise the native Windows x64 Software Licensing SDK."""

import sys
from pathlib import Path

from sdk_tooling.windows_delivery import accept_x64

ROOT = Path(__file__).resolve().parents[1]


def main():
    if sys.platform != "win32" or sys.getwindowsversion().build < 26100:
        raise ValueError("Windows 11 build 26100 or later is required for the DPAPI fixture")
    host = accept_x64(
        ROOT,
        c_fixture="crates/ffi/tests/c/abi.c",
        additional_c_fixtures=("fixtures/consumers/c/main.c",),
        c_standard="c11",
    )
    print(f"Windows x64 Software Licensing Rust and C acceptance passed on {host}.")


if __name__ == "__main__":
    main()
