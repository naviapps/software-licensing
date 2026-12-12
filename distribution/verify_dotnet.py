#!/usr/bin/env python3
"""Run source and isolated NuGet licensing fixtures against the macOS artifact."""

import argparse
from pathlib import Path

from sdk_tooling.adapters import load
from sdk_tooling.check_options import macos_dotnet_rid, select_dotnet_host
from sdk_tooling.dotnet import subprocess_environment
from sdk_tooling.manifest import read_section
from sdk_tooling.workspaces import temporary_workspace
from sdk_tooling.xcframework import xcframework

from distribution.nuget import (
    check_managed,
    check_package,
    package_declaration,
    package_native_path,
)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source-only", action="store_true", help="Run the managed-only tests")
    args = parser.parse_args(argv)
    root = Path(__file__).resolve().parents[1]
    env = subprocess_environment()
    try:
        dotnet, _, _ = select_dotnet_host(env, None)
    except ValueError as error:
        raise SystemExit(str(error)) from None
    checks = read_section(root, "checks")
    if args.source_only:
        check_managed(
            dotnet,
            root,
            None,
            env,
            checks=checks,
            load_tools=load,
        )
        return
    declaration = package_declaration(root, checks=checks)
    try:
        rid = macos_dotnet_rid(dotnet, cwd=root, env=env)
    except ValueError as error:
        raise SystemExit(str(error)) from None
    native = xcframework(root)
    framework = (
        native.artifact / "macos-arm64_x86_64" / (native.module + ".framework") / native.module
    )
    check_managed(
        dotnet,
        root,
        framework,
        env,
        checks=checks,
        load_tools=load,
    )
    output = root / ".native-build"
    output.mkdir(exist_ok=True)
    with temporary_workspace(output, prefix="dotnet-package-") as work:
        load("artifacts").stage_native(framework, package_native_path(work, rid))
        check_package(
            dotnet,
            root=root,
            declaration=declaration,
            version=native.version,
            rid=rid,
            work=work,
            env=env,
            exclude_paths=(root / "target", framework.parent, work / "runtimes"),
            load_tools=load,
        )


if __name__ == "__main__":
    main()
