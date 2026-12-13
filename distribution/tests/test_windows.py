"""Exercise the native Windows acceptance route without running Windows or DPAPI."""

import unittest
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
                patch.object(driver, "accept_x64") as accept,
                self.assertRaisesRegex(ValueError, "Windows 11 build 26100"),
            ):
                driver.main()
            accept.assert_not_called()

    def test_selects_the_abi_and_standalone_c11_clients(self):
        with (
            patch.object(driver.sys, "platform", "win32"),
            patch.object(
                driver.sys,
                "getwindowsversion",
                return_value=SimpleNamespace(build=26100),
                create=True,
            ),
            patch.object(driver, "accept_x64", return_value="x64") as accept,
            patch("builtins.print"),
        ):
            driver.main()

        accept.assert_called_once_with(
            driver.ROOT,
            c_fixture="crates/ffi/tests/c/abi.c",
            additional_c_fixtures=("fixtures/consumers/c/main.c",),
            c_standard="c11",
        )
