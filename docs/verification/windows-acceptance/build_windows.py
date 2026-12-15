"""Explicit in-house build in a disposable Windows workspace. No installation."""
import argparse
import hashlib
import json
import os
from pathlib import Path, PurePosixPath
import re
import shutil
import stat
import subprocess
import sys

TOOLS = ("node.exe", "npm.cmd", "cargo-about.exe", "cmake.exe", "cl.exe", "link.exe",
         "dumpbin.exe", "rc.exe", "dotnet.exe", "powershell.exe", "tar.exe")
TESTS = ("test_windows_admission.py", "test_windows_content.py", "test_bridge_022.py", "test_vbcable.py")
ROLES = ("ui", "agent", "service", "update_worker", "crash_collector")


def require(condition, message):
    if not condition:
        raise ValueError(message)


def plain(path):
    mode = path.lstat()
    return not stat.S_ISLNK(mode.st_mode) and not (
        getattr(mode, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT)


def local_ntfs(anchor):
    """Check the output volume before creating even the scratch directory."""
    import ctypes
    from ctypes import wintypes as win
    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    drive = kernel.GetDriveTypeW
    drive.argtypes = [win.LPCWSTR]
    drive.restype = win.UINT
    volume = kernel.GetVolumeInformationW
    volume.argtypes = [win.LPCWSTR, win.LPWSTR, win.DWORD, win.LPDWORD, win.LPDWORD, win.LPDWORD,
                       win.LPWSTR, win.DWORD]
    volume.restype = win.BOOL
    filesystem = ctypes.create_unicode_buffer(32)
    # Only removable and fixed local drives. Do not request a volume serial number.
    return (drive(anchor) in (2, 3) and volume(anchor, None, 0, None, None, None, filesystem, len(filesystem))
            and filesystem.value.upper() == "NTFS")


def new_output(path, bundle):
    require(path.is_absolute() and not path.drive.startswith("\\") and ".." not in path.parts,
            "Output must be a new absolute local path")
    require(not any(c in str(path) for c in '%&|^!;<>'), "Choose a plain local output name")
    require(local_ntfs(path.anchor),
            "Build output requires a local NTFS volume for installer tests. No output directory was created.")
    require(all(plain(parent) for parent in path.parents), "Output parent cannot be a link or junction")
    parent = path.parent.resolve(strict=True)
    blocked = [bundle.resolve(), Path(__file__).resolve().parent, Path.home()]
    if Path.home().parent.name.casefold() in {"users", "profiles"}:
        blocked.append(Path.home().parent)
    for key in ("USERPROFILE", "LOCALAPPDATA", "APPDATA", "ProgramFiles", "ProgramFiles(x86)",
                "ProgramData", "SystemRoot", "CARGO_HOME", "RUSTUP_HOME"):
        if os.environ.get(key):
            blocked.append(Path(os.environ[key]).absolute())
    require(not any(parent.is_relative_to(p) for p in blocked), "Use a separate build drive or folder")
    for ancestor in path.parents:
        require(not any((ancestor / ".cargo" / name).exists() for name in ("config", "config.toml")),
                "An ancestor imposes another Cargo configuration")
    path.mkdir(exist_ok=False)
    return path


def copy_verified(bundle, out, tree, commit, manifest_hash):
    # Reopen only the manifest already verified by the PowerShell entry.
    raw = (bundle / "source-inventory.json").read_bytes()
    require(hashlib.sha256(raw).hexdigest() == manifest_hash, "The inventory changed after preflight")
    manifest = json.loads(raw)
    require(manifest["built_commit"] == commit and manifest["source_tree_sha256"] == tree
            and manifest["product"] == "Meldow" and manifest["schema"] == 1, "Wrong inventory")
    inventory = out / "source-inventory.json"
    with inventory.open("xb") as f:
        f.write(raw)
    src = bundle / "source"
    clone = out / "source"
    clone.mkdir()
    for item in manifest["files"]:
        name = item["path"]
        rel = PurePosixPath(name)
        require(rel.parts and not rel.is_absolute() and ".." not in rel.parts and rel.as_posix() == name
                and not re.search(r"[:\\\x00-\x1f]", name) and item["mode"] in ("100644", "100755"),
                "Invalid source entry")
        original = src / name
        require(plain(original) and original.resolve(strict=True).is_relative_to(src.resolve(strict=True)),
                "Unexpected source redirection")
        data = original.read_bytes()
        require(len(data) == item["size"] and hashlib.sha256(data).hexdigest() == item["sha256"],
                "A source file changed after preflight")
        copy = clone / name
        copy.parent.mkdir(exist_ok=True, parents=True)
        with copy.open("xb") as f:
            f.write(data)
    return clone, inventory


def isolated_environment(out, rust_bin):
    # Build tools inherit only Windows SDK and system discovery variables.
    # Never copy credentials, user registry configuration, signing or upload flags.
    keys = ("SYSTEMROOT", "WINDIR", "COMSPEC", "PATHEXT", "OS", "NUMBER_OF_PROCESSORS",
            "PROCESSOR_ARCHITECTURE", "ProgramFiles", "ProgramFiles(x86)", "ProgramW6432",
            "CommonProgramFiles", "CommonProgramFiles(x86)", "CommonProgramW6432", "SystemDrive",
            "INCLUDE", "LIB", "LIBPATH", "VSINSTALLDIR", "VCINSTALLDIR", "VisualStudioVersion",
            "VCToolsInstallDir", "VCToolsVersion", "VCToolsRedistDir", "VSCMD_ARG_TGT_ARCH",
            "WindowsSdkDir", "WindowsSDKVersion", "WindowsSdkVerBinPath", "WindowsLibPath",
            "UniversalCRTSdkDir", "UCRTVersion", "FrameworkDir", "FrameworkVersion")
    env = {key: os.environ[key] for key in keys if key in os.environ}
    tools = {}
    for name in TOOLS:
        path = shutil.which(name)
        require(path and Path(path).is_absolute(), f"Missing {name}")
        tools[name] = Path(path)
    require(tools["link.exe"].parent == tools["cl.exe"].parent, "Use the MSVC x64 developer shell")
    require((rust_bin.parent / "lib/rustlib/x86_64-pc-windows-msvc/lib").is_dir(), "Rust MSVC target missing")
    dirs = {
        "HOME": "home", "USERPROFILE": "home", "APPDATA": "home/Roaming", "LOCALAPPDATA": "home/Local",
        "TEMP": "temp", "TMP": "temp", "CARGO_HOME": "cargo", "CARGO_TARGET_DIR": "target",
        "RUSTUP_HOME": "rustup", "NPM_CONFIG_CACHE": "npm", "DOTNET_CLI_HOME": "dotnet",
        "NUGET_PACKAGES": "nuget", "MELDOW_HOME": "app-data", "OINK_PACKAGE_SCCACHE_DIR": "sccache",
    }
    for key, relative in dirs.items():
        path = out / "scratch" / relative
        path.mkdir(exist_ok=True, parents=True)
        env[key] = str(path)
    # Expose only cargo-about, not the user's rustup proxies or sccache daemon.
    private_bin = out / "scratch/cargo/bin"
    private_bin.mkdir()
    shutil.copyfile(tools.pop("cargo-about.exe"), private_bin / "cargo-about.exe")
    paths = [rust_bin, private_bin, Path(sys.executable).parent, *(p.parent for p in tools.values()),
             Path(env["SYSTEMROOT"]) / "System32", Path(env["SYSTEMROOT"])]
    env["PATH"] = os.pathsep.join(dict.fromkeys(map(str, paths)))
    require(not shutil.which("sccache.exe", path=env["PATH"]), "Use build tools without a shared sccache service")
    env.update(
        PYTHONUTF8="1", PYTHONNOUSERSITE="1", PYTHONDONTWRITEBYTECODE="1",
        PSModuleAnalysisCachePath=str(out / "scratch/PSModuleAnalysisCache"),
        DOTNET_CLI_TELEMETRY_OPTOUT="1", DOTNET_NOLOGO="1", DOTNET_GENERATE_ASPNET_CERTIFICATE="false",
        NPM_CONFIG_USERCONFIG=str(out / "scratch/home/.npmrc"),
        NPM_CONFIG_GLOBALCONFIG=str(out / "scratch/home/global.npmrc"),
        NPM_CONFIG_UPDATE_NOTIFIER="false", NPM_CONFIG_AUDIT="false", NPM_CONFIG_FUND="false",
        GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=str(out / "scratch/home/.gitconfig"),
        GIT_TERMINAL_PROMPT="0", GCM_INTERACTIVE="Never", MELDOW_UPLOAD_SYMBOLS="false",
    )
    return env


def check_result(packages, identity, tree, commit, build):
    folder = packages / tree / "windows-x64"
    record = json.loads((folder / "release.json").read_bytes())
    require(record["product"] == "Meldow" and record["architecture"] == "x64"
            and record["source_tree_sha256"] == tree and record["source_commit"] == commit
            and record["upgrade_code"] == identity["windows"]["upgrade_code"] and record["build"] == build
            and record["version"] == f"{identity['inhouse_version']}-inhouse.{build}"
            and record["signing"] == "unsigned" and not record["update_test_feed"]
            and not record["update_test_fail_health"], "Unexpected release metadata")
    expected = {identity["binaries"][role] + ".exe" for role in ROLES}
    require(set(record["components"]) == expected and
            {file["path"] for file in record["embedded_executables"]} == expected, "Wrong executable inventory")
    (artifact,) = record["artifacts"]
    name = f"Meldow-{record['version']}-windows-x64.msi"
    msi = folder / name
    require(artifact["name"] == name and plain(msi) and msi.stat().st_size == artifact["size"],
            "Unexpected MSI")
    with msi.open("rb") as stream:
        digest = hashlib.file_digest(stream, "sha256").hexdigest()
    require(artifact["sha256"] == digest and
            (folder / "SHA256SUMS").read_text("ascii").splitlines() == [f"{digest}  {name}"], "MSI digest mismatch")
    return dict(file=msi.relative_to(packages.parent).as_posix(), sha256=digest,
                size=artifact["size"], version=record["version"], signing="unsigned", executable_roles=len(expected))


def run_build(args, out, report):
    report["stage"] = "copy_and_verify"
    src, inventory = copy_verified(args.bundle, out, args.tree, args.commit, args.inventory_sha256)
    env = isolated_environment(out, args.rust_bin)
    report["stage"] = "toolchain"
    def run(*cmd, capture=False):
        return subprocess.run(cmd, cwd=src, env=env, stdin=subprocess.DEVNULL, check=True,
                              stdout=subprocess.PIPE if capture else None, text=True)
    # Absolute MSVC toolchain paths prevent rustup from installing anything.
    version = run(args.rust_bin / "rustc.exe", "-vV", capture=True).stdout.splitlines()
    require("release: 1.99.0" in version and "host: x86_64-pc-windows-msvc" in version, "Wrong Rust toolchain")
    about = run(args.rust_bin / "cargo.exe", "about", "--version", capture=True).stdout.strip()
    require(about.endswith("0.9.2"), "cargo-about 0.9.2 required")
    report["tools"] = dict(python=sys.version.split()[0], rust="1.99.0", cargo_about="0.9.2")
    report["stage"] = "isolated_installer_tests"
    report["checks"] = []
    for suite in TESTS:
        run(sys.executable, "-B", "-m", "unittest", "discover", "-s", "packaging/tests", "-p", suite)
        report["checks"].append(suite)
    report["stage"] = "package"
    packages = out / "packages"
    run(sys.executable, "-B", "build-support/package.py", "--platform", "windows",
        "--source-commit", args.commit, "--source-inventory", inventory, "--build", str(args.build),
        "--output-root", packages, "--tool-cache", out / "tools")
    report["stage"] = "verify_msi"
    identity = json.loads((src / "packaging/identity.json").read_bytes())
    report["msi"] = check_result(packages, identity, args.tree, args.commit, args.build)
    recorded = json.loads((packages / args.tree / "windows-x64/build-environment.json").read_bytes())
    report["tools"].update({name: recorded[name] for name in ("node", "npm", "rust")})
    report.update(stage="complete", status="built_unsigned")


def main():
    cli = argparse.ArgumentParser()
    for name in ("bundle", "rust-bin", "output"):
        cli.add_argument("--" + name, type=Path, required=True)
    for name in ("tree", "commit", "inventory-sha256"):
        cli.add_argument("--" + name, required=True)
    cli.add_argument("--build", type=int, required=True)
    args = cli.parse_args()
    require(sys.platform == "win32" and sys.version_info >= (3, 11) and sys.maxsize > 2**32, "64-bit Windows Python 3.11+ required")
    require(re.fullmatch(r"[0-9a-f]{40}", args.commit) and re.fullmatch(r"[0-9a-f]{64}", args.tree)
            and 0 < args.build < 2**31, "Invalid build inputs")
    require(re.fullmatch(r"[0-9a-f]{64}", args.inventory_sha256), "Missing inventory hash")
    out = new_output(args.output, args.bundle)
    report = dict(schema=1, product="Meldow", commit=args.commit, source_tree_sha256=args.tree, build=args.build,
                  status="failed", msi=None, installation="not_run", authenticode="not_verified",
                  permissions="not_changed", physical_acceptance="not_run")
    try:
        run_build(args, out, report)
    except (OSError, ValueError, KeyError, TypeError, subprocess.SubprocessError) as exc:
        report["error"] = type(exc).__name__
        if isinstance(exc, subprocess.CalledProcessError):
            report["exit_code"] = exc.returncode
        elif isinstance(exc, ValueError):
            print(str(exc), file=sys.stderr)
    finally:
        with (out / "report.json").open("x", encoding="utf-8") as output:
            json.dump(report, output, indent=2)
            output.write("\n")
        print(json.dumps(report, indent=2))
    return 0 if report["status"] == "built_unsigned" else 1


if __name__ == "__main__":
    raise SystemExit(main())
