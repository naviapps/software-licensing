"""Exercise the native Windows acceptance route without running Windows or DPAPI."""

import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

from distribution import verify_windows as driver


class WindowsAcceptanceTests(unittest.TestCase):
    def test_requires_a_supported_windows_worker(self):
        for platform, build in (("darwin", 26100), ("win32", 26099)):
            with (
                self.subTest(platform=platform, build=build),
                patch.object(driver.sys, "platform", platform),
                patch.object(
                    driver.sys,
                    "getwindowsversion",
                    return_value=SimpleNamespace(build=build),
                    create=True,
                ),
                patch.object(driver.windows, "host_architecture") as host,
                self.assertRaisesRegex(ValueError, "Windows 11 build 26100"),
            ):
                driver.main()
            host.assert_not_called()

    def test_both_c_fixtures_use_the_same_verified_x64_sdk(self):
        for host in ("x64", "arm64"):
            with self.subTest(host=host):
                self.check_route(host)

    def test_checks_staged_native_bytes_through_c_acceptance(self):
        self.check_route("x64", change="stage", error="Staged native files changed")

    def test_rejects_source_drift(self):
        self.check_route("x64", change="source", error="SDK source or support files changed")

    def test_refuses_an_unverified_header(self):
        self.check_route("x64", change="header", error="Native staging changed")

    def check_route(self, host, *, change=None, error=None):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            native_root = root / ".native-build"
            built = native_root / "windows/win-x64"
            built.mkdir(parents=True)
            dll = built / "software_licensing.dll"
            import_library = dll.with_suffix(".dll.lib")
            dll.write_bytes(b"verified DLL")
            import_library.write_bytes(b"verified import library")
            ffi = root / "crates/ffi"
            header = ffi / "include/software_licensing.h"
            header.parent.mkdir(parents=True)
            header.write_bytes(b"verified header")
            native = SimpleNamespace(ffi=ffi, library=dll.stem, headers=[header])
            receipt = {
                "outputs": driver.artifacts.hashes((dll, import_library), built),
                "inputs": driver.artifacts.hashes((header,), root),
                "toolchain": {
                    "backend": "msvc",
                    "host": driver.windows.MSVC_TARGETS[host],
                    "target": driver.TARGET,
                },
            }
            if change == "header":
                header.write_bytes(b"replacement header")
            tools = root / "msvc"
            env = {}
            source = ("a" * 40, None)
            final_source = ("b" * 40, None) if change == "source" else source
            fixtures = []

            def check_c(*, source, include_dirs, library, work_parent, argv):
                self.assertEqual(library.read_bytes(), dll.read_bytes())
                self.assertEqual(include_dirs, (library.parent,))
                self.assertEqual((library.parent / header.name).read_bytes(), header.read_bytes())
                self.assertEqual(
                    library.with_suffix(".dll.lib").read_bytes(), import_library.read_bytes()
                )
                self.assertEqual(work_parent, native_root)
                self.assertEqual(argv, ("--windows-architecture", "x64"))
                fixtures.append(source)
                if change == "stage" and source.name == "main.c":
                    library.write_bytes(b"replacement DLL")

            with (
                patch.object(driver, "ROOT", root),
                patch.object(driver.sys, "platform", "win32"),
                patch.object(
                    driver.sys,
                    "getwindowsversion",
                    return_value=SimpleNamespace(build=26100),
                    create=True,
                ),
                patch.object(driver, "acceptance_source", side_effect=(source, final_source)),
                patch.object(driver, "support_inputs", return_value={}),
                patch.object(driver, "prepare_generated"),
                patch.object(driver, "ffi_product", return_value=native),
                patch.object(driver.windows, "host_architecture", return_value=host),
                patch.object(
                    driver.windows, "native_msvc_environment", return_value=(env, tools)
                ) as configure,
                patch.object(driver.windows, "build_library", return_value=built) as build,
                patch.object(driver.windows, "verify_artifact", return_value=(built, receipt)),
                patch.object(driver.subprocess, "run") as run,
                patch.object(driver, "check_c", side_effect=check_c),
            ):
                if error:
                    with self.assertRaisesRegex(ValueError, error):
                        driver.main()
                else:
                    driver.main()
                configure.assert_called_once_with(host, target_architecture="x64")
                build.assert_called_once_with(native, env, tools, "x64", native_host=host)
                self.assertEqual(
                    [call.args[0][1] for call in run.call_args_list], ["fetch", "clippy", "test"]
                )
                self.assertEqual(
                    fixtures,
                    []
                    if change == "header"
                    else [ffi / "tests/c/abi.c", root / "fixtures/consumers/c/main.c"],
                )
