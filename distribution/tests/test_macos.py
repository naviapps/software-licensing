"""Verify selection of the macOS NuGet consumer runtime."""

import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import Mock, patch

from distribution import verify_dotnet


class MacOSRuntimeTests(unittest.TestCase):
    def test_source_only_runs_the_declared_project_without_native_preparation(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            project = root / "fixtures/Bindings.csproj"
            project.parent.mkdir()
            project.touch()
            (root / "sdk-tooling.toml").write_text(
                '[checks.windows_bindings]\nprojects = ["fixtures/Bindings.csproj"]\n',
                encoding="utf-8",
            )
            managed = Mock()
            dotnet = str(root / "dotnet")
            env = {"DOTNET_BIN": dotnet, "DOTNET_CLI_USE_MSBUILD_SERVER": "0"}
            with (
                patch.object(verify_dotnet, "__file__", root / "distribution/verify_dotnet.py"),
                patch.object(verify_dotnet, "subprocess_environment", return_value=env),
                patch.object(
                    verify_dotnet, "select_dotnet_host", return_value=(dotnet, None, False)
                ),
                patch.object(verify_dotnet, "macos_dotnet_rid") as query,
                patch.object(verify_dotnet, "load", return_value=managed),
                patch.object(verify_dotnet, "xcframework") as framework,
                patch.object(verify_dotnet, "check_package") as package,
            ):
                verify_dotnet.main(["--source-only"])
            managed.run_managed.assert_called_once_with(
                dotnet,
                project,
                cwd=root,
                env=env,
                properties={"UseSharedCompilation": "false"},
                configuration="Release",
                runtime=None,
                nuget_config=None,
                verify_style=False,
                arguments=("--managed-only",),
            )
            framework.assert_not_called()
            query.assert_not_called()
            package.assert_not_called()

    def test_consumer_uses_selected_dotnet_runtime(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            dotnet = str(root / "dotnet-x64" / "dotnet")
            project = root / "bindings/dotnet/src/Example.Licensing/Example.Licensing.csproj"
            project.parent.mkdir(parents=True)
            project.touch()
            (root / "sdk-tooling.toml").write_text(
                '[checks.nuget]\npackage_id = "Example.Licensing"\n', encoding="utf-8"
            )
            native = SimpleNamespace(
                artifact=root / "Artifacts/CSoftwareLicensing.xcframework",
                module="CSoftwareLicensing",
                version="0.1.0",
            )
            framework = native.artifact / "macos-arm64_x86_64/CSoftwareLicensing.framework"
            framework.mkdir(parents=True)
            (framework / native.module).write_bytes(b"native framework")
            with (
                patch.object(verify_dotnet, "macos_dotnet_rid", return_value="osx-x64") as query,
                patch.object(verify_dotnet, "__file__", root / "distribution/verify_dotnet.py"),
                patch.object(
                    verify_dotnet, "select_dotnet_host", return_value=(dotnet, None, False)
                ),
                patch.object(verify_dotnet, "xcframework", return_value=native),
                patch.object(
                    verify_dotnet, "read_section", wraps=verify_dotnet.read_section
                ) as read,
                patch.object(verify_dotnet, "check_managed") as managed,
                patch.object(verify_dotnet, "check_package") as check,
            ):
                verify_dotnet.main([])
                read.assert_called_once_with(root, "checks")
                managed.assert_called_once()
            query.assert_called_once_with(dotnet, cwd=root, env=check.call_args.kwargs["env"])
            self.assertEqual(check.call_args.args, (dotnet,))
            self.assertEqual(check.call_args.kwargs["rid"], "osx-x64")
            self.assertEqual(
                check.call_args.kwargs["declaration"],
                ("Example.Licensing", project, {"package_id": "Example.Licensing"}),
            )
