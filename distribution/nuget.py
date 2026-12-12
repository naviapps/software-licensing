"""Run managed source and isolated package licensing fixtures."""

from sdk_tooling.distribution import ordinary_file
from sdk_tooling.nuget import native_package_files, native_package_project
from sdk_tooling.windows_delivery import RID

NUGET_CONFIG = "bindings/dotnet/NuGet.Config"


def package_native_path(work, rid):
    name = "libsoftware_licensing.dylib" if rid.startswith("osx-") else "software_licensing.dll"
    return work / "runtimes" / rid / "native" / name


def package_declaration(root, *, checks):
    settings = checks["nuget"]
    package_id, project = native_package_project(root, settings)
    return package_id, project, settings


def check_managed(dotnet, root, library, env, *, checks, load_tools, windows_x64=False):
    projects = checks["windows_bindings"]["projects"]
    if not isinstance(projects, list) or not projects:
        raise ValueError("Select at least one managed binding test project")
    native = library is not None
    # Keep the compiler process local to Make, as with --disable-build-servers.
    properties = (
        {"SoftwareLicensingNativeLibrary": str(library)}
        if native
        else {"UseSharedCompilation": "false"}
    )
    if windows_x64:
        properties["UseAppHost"] = "false"
    run_managed = load_tools("dotnet").run_managed
    canonical = root.resolve()
    for project in projects:
        run_managed(
            dotnet,
            ordinary_file(canonical, project),
            cwd=root,
            env=env,
            properties=properties,
            configuration="Release",
            runtime=RID if windows_x64 else None,
            nuget_config=root / NUGET_CONFIG if native else None,
            verify_style=native,
            arguments=() if native else ("--managed-only",),
        )


def check_package(
    dotnet,
    *,
    root,
    declaration,
    version,
    rid,
    work,
    env,
    exclude_paths,
    load_tools,
    native_aot=False,
):
    """Pack the accepted library and exercise an isolated single-runtime consumer."""
    package_id, project, settings = declaration
    fixtures = settings["fixtures"]
    if not isinstance(fixtures, list) or not fixtures:
        raise ValueError("Select at least one NuGet consumer fixture")
    canonical = root.resolve()
    sources = [
        ordinary_file(canonical, fixture).read_text(encoding="utf-8") for fixture in fixtures
    ]
    macos = rid.startswith("osx-")
    assets = work / "runtimes"
    library = package_native_path(work, rid)
    packages = work / "packages"
    # The macOS fixture already built the portable managed project in Release.
    load_tools("dotnet").pack_project(
        dotnet,
        project,
        env=env,
        cwd=root,
        output=packages,
        properties={"SdkNativeRuntimeAssets": str(assets)},
        nuget_config=None if macos else root / NUGET_CONFIG,
        no_build=macos,
    )
    package = packages / f"{package_id}.{version}.nupkg"
    nuget = load_tools("nuget")
    digest = nuget.audit_package(
        package,
        expected_files=native_package_files(root),
        runtime_files={library.relative_to(work).as_posix(): library},
    )
    properties = {"Nullable": "enable", "TreatWarningsAsErrors": "true"}
    if native_aot:
        properties.update(
            DefineConstants="NATIVE_AOT_FIXTURE",
            ILLinkTreatWarningsAsErrors="true",
            JsonSerializerIsReflectionEnabledByDefault="false",
        )
    for source in sources:
        nuget.run_isolated_consumer(
            dotnet,
            packages=[package],
            references={package_id: version},
            source=source,
            work_parent=work,
            env=env,
            exclude_paths=exclude_paths,
            runtime=rid,
            properties=properties,
            native_aot=native_aot,
        )
    return package, digest
