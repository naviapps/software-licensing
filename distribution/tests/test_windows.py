"""Exercise the x64 acceptance contract off Windows without starting a worker."""

import hashlib
import json
import os
import shutil
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import Mock, patch

from sdk_tooling import artifacts, windows_delivery
from sdk_tooling.adapters import load

from distribution import verify_windows as driver


class WindowsOutputTests(unittest.TestCase):
    def test_redirected_x64_build_uses_one_native_candidate_for_all_fixtures(self):
        for host, stale, retain, native_aot in (
            ("arm64", False, False, False),
            ("arm64", True, False, False),
            ("arm64", False, True, False),
            ("x64", False, True, False),
            ("x64", False, True, True),
        ):
            with (
                self.subTest(host=host, stale=stale, retain=retain, native_aot=native_aot),
                tempfile.TemporaryDirectory() as temporary,
            ):
                self.exercise_driver(
                    Path(temporary), host=host, stale=stale, retain=retain, native_aot=native_aot
                )

    def test_rejects_changed_candidate_before_publishing(self):
        with tempfile.TemporaryDirectory() as temporary:
            self.exercise_driver(Path(temporary), mutate=True)

    def test_rejects_a_mismatched_runtime_copy_before_packing(self):
        with tempfile.TemporaryDirectory() as temporary:
            self.exercise_driver(Path(temporary), bad_copy=True)

    def test_rejects_changed_checkout_tools_before_publishing(self):
        with tempfile.TemporaryDirectory() as temporary:
            self.exercise_driver(Path(temporary), change_tools=True)

    def test_exports_only_the_verified_windows_native_build(self):
        with tempfile.TemporaryDirectory() as temporary:
            self.exercise_driver(Path(temporary), host="x64", retain=True, export=True)

    def test_export_does_not_accept_native_bytes_changed_after_validation(self):
        with tempfile.TemporaryDirectory() as temporary:
            self.exercise_driver(Path(temporary), retain=True, export=True, change_native=True)

    def test_rejects_captured_source_for_a_different_actions_revision(self):
        with (
            patch.dict(
                os.environ,
                {
                    "VM_RUNNER_SOURCE_COMMIT": "a" * 40,
                    "VM_RUNNER_SOURCE_FINGERPRINT": "b" * 64,
                    "GITHUB_SHA": "c" * 40,
                },
                clear=True,
            ),
            self.assertRaisesRegex(ValueError, "differs from the Actions revision"),
        ):
            driver.acceptance_source()

    def exercise_driver(
        self,
        root,
        *,
        host="arm64",
        stale=False,
        retain=False,
        mutate=False,
        bad_copy=False,
        change_native=False,
        change_tools=False,
        native_aot=False,
        export=False,
    ):
        fixture = root / "fixtures/consumers/dotnet/Renamed.cs"
        fixture.parent.mkdir(parents=True)
        fixture.write_text('System.Console.WriteLine("synthetic");')
        additional = fixture.with_name("Additional.cs")
        additional.write_text('System.Console.WriteLine("additional");')
        (root / "global.json").write_text('{"sdk":{"version":"10.0.403","rollForward":"disable"}}')
        managed_project = root / "fixtures/Bindings.csproj"
        managed_project.touch()
        package_id = "Example.Licensing"
        package_project = root / f"bindings/dotnet/src/{package_id}/{package_id}.csproj"
        package_project.parent.mkdir(parents=True, exist_ok=True)
        package_project.touch()
        (root / "sdk-tooling.toml").write_bytes(
            b'[[native.artifacts]]\nid = "sdk"\nsymbol_prefix = "software_licensing_"\nminimum_macos = "26.0"\n'
            + f'\n[checks.nuget]\npackage_id = "{package_id}"\n'.encode()
            + b'fixtures = ["fixtures/consumers/dotnet/Renamed.cs", "fixtures/consumers/dotnet/Additional.cs"]\n'
            b'\n[checks.windows_bindings]\nprojects = ["fixtures/Bindings.csproj"]\n'
        )
        output = root / ".native-build"
        built = output / "accepted"
        built.mkdir(parents=True)
        library = built / "software_licensing.dll"
        library.write_bytes(b"accepted SDK DLL")
        import_library = built / "software_licensing.dll.lib"
        import_library.write_bytes(b"accepted import library")
        receipt_path = built / "native-build.json"
        receipt_path.write_bytes(b"native receipt bytes")
        legacy = root / "target" / driver.TARGET / "release"
        stale_assets = root / "bindings/dotnet/runtimes/win-arm64/native"
        stale_assets.mkdir(parents=True)
        (stale_assets / library.name).write_bytes(b"stale ARM64 package DLL")
        if stale:
            legacy.mkdir(parents=True)
            (legacy / library.name).write_bytes(b"stale x64 build DLL")

        dotnet = root / "dotnet-x64/dotnet.exe"
        source = ("a" * 40, "b" * 64)
        tool_inputs = {"mise.toml": "c" * 64}
        msvc_targets = {"arm64": "aarch64-pc-windows-msvc", "x64": driver.TARGET}
        toolchain = {"backend": "msvc", "host": msvc_targets[host], "target": driver.TARGET}
        receipt = {
            "toolchain": toolchain,
            "outputs": artifacts.hashes([library, import_library], built),
        }
        ci = root / "ci"
        environment = {
            "DOTNET_BIN": str(dotnet),
            "Dotnet_Host_Path": "unexpected ARM64 executable",
            "VM_RUNNER_SOURCE_COMMIT": source[0],
            "VM_RUNNER_SOURCE_FINGERPRINT": source[1],
        }
        if retain:
            environment["VM_RUNNER_ARTIFACTS_DIR"] = str(ci)
        env = dict(environment, PATH="owned-toolchain", CARGO_TARGET_DIR=str(root / "redirected"))
        local_modules = {
            "vm_environment": load("vm_environment"),
            "windows_delivery": load("windows_delivery"),
            "windows": Mock(),
            "c_compiler": Mock(),
            "dotnet": Mock(),
            "nuget": Mock(),
            "ffi": Mock(),
            "artifacts": artifacts,
        }
        windows = local_modules["windows"]
        windows.host_architecture.return_value = host
        windows.MSVC_TARGETS = msvc_targets
        managed = local_modules["dotnet"]
        nuget = local_modules["nuget"]
        native = local_modules["ffi"].FfiProduct.return_value
        native.version = "0.1.0"
        native.library = "software_licensing"
        include = root / "crates/ffi/include"
        headers = [include / "software_licensing.h"]
        prepare_generated = Mock()
        windows.native_environment.return_value = (env, root / "MSVC", dotnet)
        windows.build_library.return_value = built
        windows.verify_artifact.return_value = (built, receipt)
        windows.verify_library.return_value = {"software_licensing_abi_version"}

        package_name = f"{package_id}.0.1.0.nupkg"
        package_bytes = b"accepted NuGet package"
        package_hash = hashlib.sha256(package_bytes).hexdigest()

        def pack(_dotnet, _project, *, output, properties, **_):
            assets = Path(properties["SdkNativeRuntimeAssets"])
            self.assertEqual(assets.parent.parent.resolve(), Path(tempfile.gettempdir()).resolve())
            self.assertEqual(
                [path.relative_to(assets).as_posix() for path in assets.rglob("*.dll")],
                ["win-x64/native/software_licensing.dll"],
            )
            output.mkdir()
            (output / package_name).write_bytes(package_bytes)

        def audit(_package, *, expected_files, runtime_files):
            self.assertEqual(expected_files["README.md"], root / "bindings/dotnet/README.md")
            self.assertEqual(set(runtime_files), {"runtimes/win-x64/native/software_licensing.dll"})
            (dll,) = runtime_files.values()
            self.assertEqual(dll.read_bytes(), library.read_bytes())
            if mutate:
                dll.write_bytes(b"changed after native fixture")
            if change_native:
                library.write_bytes(b"changed after native fixture")
            return package_hash

        managed.pack_project.side_effect = pack
        nuget.audit_package.side_effect = audit

        def check_output(command, **_):
            self.assertEqual(command, [str(dotnet), "--version"])
            return "10.0.403\n"

        copy_file = shutil.copyfile
        dll_targets = []

        def copy(source, target, *args, **kwargs):
            if Path(source).name == library.name:
                dll_targets.append(Path(target))
                if bad_copy:
                    Path(target).write_bytes(b"changed during native staging")
                    return target
            return copy_file(source, target, *args, **kwargs)

        with (
            patch.object(driver, "ROOT", root),
            patch.object(driver.sys, "platform", "win32"),
            patch.object(
                driver.sys,
                "getwindowsversion",
                return_value=SimpleNamespace(build=26100),
                create=True,
            ),
            patch.dict(os.environ, environment, clear=True),
            patch.object(driver, "load", side_effect=local_modules.__getitem__),
            patch.object(driver, "prepare_generated", prepare_generated),
            patch.object(
                driver,
                "support_inputs",
                side_effect=[tool_inputs, {} if change_tools else tool_inputs],
            ),
            patch.multiple(
                windows_delivery,
                windows=windows,
                c_compiler=local_modules["c_compiler"],
            ),
            patch.object(windows_delivery.subprocess, "run") as commands,
            patch.object(windows_delivery.subprocess, "check_output", side_effect=check_output),
            patch.object(shutil, "copyfile", side_effect=copy),
            patch.object(driver.platform, "platform", return_value="win32-arm64"),
            patch("builtins.print"),
        ):
            if bad_copy:
                with self.assertRaisesRegex(
                    ValueError, "Native staging changed the accepted artifact"
                ):
                    driver.main([])
                managed.pack_project.assert_not_called()
                self.assertFalse((output / driver.RID).exists())
                return
            if mutate:
                with self.assertRaisesRegex(ValueError, "Staged DLL or import library differs"):
                    driver.main([])
                self.assertFalse((output / driver.RID).exists())
                return
            if change_tools:
                with self.assertRaisesRegex(ValueError, "build tools changed during acceptance"):
                    driver.main([])
                self.assertFalse((output / driver.RID).exists())
                return
            arguments = ["--native-aot"] if native_aot else []
            if export:
                arguments.append("--export-native")
            if change_native:
                with self.assertRaisesRegex(ValueError, "differ from the accepted build"):
                    driver.main(arguments)
                self.assertEqual(tuple((ci / "sdk-windows").iterdir()), ())
                return
            driver.main(arguments)

        expected_environment = dict(environment)
        expected_environment.pop("Dotnet_Host_Path")
        windows.native_environment.assert_called_once_with(
            host, expected_environment, target_architecture="x64"
        )
        windows.build_library.assert_called_once_with(
            native, env, root / "MSVC", "x64", native_host=host
        )
        windows.verify_artifact.assert_called_once_with(native, "x64", environment=env)
        local_modules["ffi"].FfiProduct.assert_called_once_with(
            root.resolve(),
            symbol_prefix="software_licensing_",
            specification="sdk-tooling.toml",
        )
        self.assertEqual(
            commands.call_args_list[0].args[0], list(windows_delivery.locked_fetch_args())
        )
        self.assertTrue(
            all(
                call.args[0][call.args[0].index("--target") + 1] == driver.TARGET
                for call in commands.call_args_list
                if "--target" in call.args[0]
            )
        )
        self.assertFalse(
            any(call.args[0][:2] == ["cargo", "build"] for call in commands.call_args_list)
        )
        c = local_modules["c_compiler"].compile_c.call_args.kwargs
        candidate = c["output"].parent
        accepted_dll = candidate / library.name
        self.assertEqual(c["libraries"], [candidate / import_library.name])
        self.assertEqual(c["compiler"], [root / "MSVC/cl.exe"])
        self.assertEqual(c["include_dirs"], [include])
        prepare_generated.assert_called_once_with(root)
        windows.require_pe_machine.assert_called_once_with(c["output"], "x64")
        self.assertEqual(windows.verify_library.call_args.args[:2], (accepted_dll, headers))
        self.assertEqual(
            [path.name for path in dll_targets if path.is_relative_to(candidate)],
            [accepted_dll.name],
        )
        self.assertEqual(managed.run_managed.call_args.args, (dotnet, managed_project.resolve()))
        managed_call = managed.run_managed.call_args.kwargs
        self.assertEqual(managed_call["runtime"], "win-x64")
        self.assertEqual(managed_call["arguments"], ())
        self.assertTrue(managed_call["verify_style"])
        self.assertEqual(
            managed_call["properties"],
            {"UseAppHost": "false", "SoftwareLicensingNativeLibrary": str(accepted_dll)},
        )
        self.assertEqual(
            [call.kwargs["source"] for call in nuget.run_isolated_consumer.call_args_list],
            [fixture.read_text(), additional.read_text()],
        )
        fixture_call = nuget.run_isolated_consumer.call_args.kwargs
        self.assertEqual(managed.pack_project.call_args.args, (dotnet, package_project.resolve()))
        self.assertEqual(fixture_call["references"], {package_id: native.version})
        self.assertEqual(fixture_call["runtime"], "win-x64")
        self.assertEqual(fixture_call["native_aot"], native_aot)
        self.assertEqual(fixture_call["properties"]["TreatWarningsAsErrors"], "true")
        if native_aot:
            self.assertEqual(fixture_call["properties"]["DefineConstants"], "NATIVE_AOT_FIXTURE")
            self.assertEqual(fixture_call["properties"]["ILLinkTreatWarningsAsErrors"], "true")
            self.assertEqual(
                fixture_call["properties"]["JsonSerializerIsReflectionEnabledByDefault"], "false"
            )
        self.assertIn(built, fixture_call["exclude_paths"])
        self.assertIn(candidate.parents[2], fixture_call["exclude_paths"])
        self.assertFalse(fixture_call.get("clear_environment"))

        if export:
            retained = ci / "sdk-windows" / driver.RID
            self.assertEqual(
                artifacts.hashes(artifacts.files(retained), retained),
                artifacts.hashes(artifacts.files(built), built),
            )
            self.assertFalse(tuple(ci.rglob("*.nupkg")))
            self.assertFalse((output / driver.RID).exists())
            return

        local = output / driver.RID / native.version
        retained = json.loads((local / driver.RECEIPT).read_bytes())
        self.assertEqual(retained.get("nativeAotFixtureExecuted"), True if native_aot else None)
        self.assertEqual((retained["source"], retained["workspaceFingerprint"]), source)
        execution = "x64-native" if host == "x64" else "x64-emulated-on-arm64"
        self.assertEqual(retained["execution"], execution)
        self.assertEqual(retained["toolchain"], toolchain)
        self.assertEqual(retained["toolInputs"], tool_inputs)
        self.assertEqual(retained["nativeBuildReceiptSha256"], driver.sha256(receipt_path))
        self.assertEqual(retained["dllSha256"], driver.sha256(library))
        self.assertEqual(retained["packages"], {package_name: package_hash})
        self.assertEqual((local / package_name).read_bytes(), package_bytes)
        self.assertEqual((stale_assets / library.name).read_bytes(), b"stale ARM64 package DLL")
        if retain:
            external = ci / driver.RID / native.version
            self.assertEqual(
                (external / driver.RECEIPT).read_bytes(), (local / driver.RECEIPT).read_bytes()
            )
            self.assertEqual((external / package_name).read_bytes(), package_bytes)

    def test_refuses_arm64_package_and_pre_26100_windows(self):
        with (
            patch("sys.stderr"),
            self.assertRaises(SystemExit),
        ):
            driver.main(["--architecture", "arm64"])
        with (
            patch.object(driver.sys, "platform", "win32"),
            patch.object(
                driver.sys,
                "getwindowsversion",
                return_value=SimpleNamespace(build=26000),
                create=True,
            ),
            patch.object(driver, "load") as load,
            self.assertRaisesRegex(ValueError, "26100 or later"),
        ):
            driver.main([])
        load.assert_not_called()


if __name__ == "__main__":
    unittest.main()
