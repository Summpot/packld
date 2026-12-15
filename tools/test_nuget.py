"""Restore a local Packld package and exercise a Native AOT executable and shared library."""

import argparse
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
from xml.sax.saxutils import quoteattr
from zlib import crc32

from package import ROOT, VERSION


def check(command, directory, env):
    result = subprocess.run(command, cwd=directory, env=env, stdout=subprocess.PIPE,
                            stderr=subprocess.STDOUT, encoding="utf-8", errors="replace")
    if result.returncode:
        raise RuntimeError(f"{command} failed ({result.returncode})\n{result.stdout[-6000:]}")
    return result.stdout


def verify_library(binary, root, env, musl):
    # Use a fresh host for every load. Native AOT libraries cannot be unloaded.
    if musl:
        loader = root / "load-musl"
        if not loader.exists():
            (root / "load.c").write_text("""#include <dlfcn.h>
#include <stdio.h>
int main(int argc, char **argv) {
    void *lib = dlopen(argv[1], RTLD_NOW);
    if (!lib) { puts(dlerror()); return 1; }
    int (*verify)(void) = dlsym(lib, "verify_asset");
    if (!verify) { puts(dlerror()); return 1; }
    int first = verify();
    printf("%d %d\\n", first, verify());
    return 0;
}
""", encoding="utf-8")
            check(["musl-gcc", "load.c", "-o", str(loader)], root, env)
        command = [str(loader), str(binary)]
    else:
        command = [sys.executable, "-c", "import ctypes, sys; "
                   "verify = ctypes.CDLL(sys.argv[1]).verify_asset; print(verify(), verify())",
                   str(binary)]
    result = check(command, binary.parent, env)
    if result.strip() != "42 42":
        raise RuntimeError(f"Shared library data mismatch: {result}")


def smoke(root, feed, source, framework, sdk, anywhere=None):
    env = {k: v for k, v in os.environ.items() if not k.startswith("PACKLD_")}
    # The Unix SDK passes native library paths from the cache to clang unquoted.
    cache = root / "packages"
    root = root / (anywhere or "native") / "sample app"
    root.mkdir(parents=True)
    if sdk:
        (root / "global.json").write_text(json.dumps({
            "sdk": {"version": f"{sdk}.100", "rollForward": "latestFeature"}
        }), encoding="utf-8")
    env.update(NUGET_PACKAGES=str(cache), PACKLD_TRACE="1", MSBUILDDISABLENODEREUSE="1",
               DOTNET_NOLOGO="1")
    extension = '  <Sdk Name="StuDev.AotAnywhere" Version="1.2.1" />\n' if anywhere else ""
    (root / "App.csproj").write_text(f"""<Project Sdk="Microsoft.NET.Sdk">
{extension}  <PropertyGroup>
    <OutputType>Exe</OutputType>
    <TargetFramework>{framework}</TargetFramework>
    <PublishAot>true</PublishAot>
  </PropertyGroup>
  <ItemGroup>
    <PackageReference Include="Packld" Version="{VERSION}" PrivateAssets="all" />
    <EmbeddedResource Include="asset.bin" LogicalName="asset" />
  </ItemGroup>
</Project>
""", encoding="utf-8")
    asset = bytes(range(256)) * 2048
    (root / "asset.bin").write_bytes(asset)
    (root / "Program.cs").write_text("""using System;
using System.Runtime.CompilerServices;
using System.Runtime.InteropServices;

public static class Program
{
    static int Check()
    {
        if (RuntimeFeature.IsDynamicCodeSupported) return -1;
        using var file = typeof(Program).Assembly.GetManifestResourceStream("asset");
        if (file == null || file.Length != 524288) return -2;
        for (int i = 0; i < file.Length; i++)
            if (file.ReadByte() != (byte)i) return -3;
        return 42;
    }

    public static void Main() => Console.WriteLine(Check());
    [UnmanagedCallersOnly(EntryPoint = "verify_asset")]
    public static int Verify() => Check();
}
""", encoding="utf-8")
    (root / "NuGet.Config").write_text(f"""<configuration>
  <packageSources>
    <clear />
    <add key="local" value={quoteattr(str(feed))} />
    <add key="sdk" value={quoteattr(source)} />
  </packageSources>
  <packageSourceMapping>
    <packageSource key="local"><package pattern="Packld" /></packageSource>
    <packageSource key="sdk"><package pattern="*" /></packageSource>
  </packageSourceMapping>
</configuration>
""", encoding="utf-8")
    host = check(["dotnet", "msbuild", "-nologo", "-getProperty:NETCoreSdkPortableRuntimeIdentifier"],
                 root, env).strip().splitlines()[-1]
    rid = anywhere or host
    windows = rid.startswith("win-")
    direct = anywhere is not None and not (windows and host.startswith("win-"))
    musl = rid.startswith("linux-musl-") and host == rid.replace("-musl-", "-")
    runnable = rid == host or musl
    if musl:
        # A glibc runner's ICU is unavailable to a musl process.
        env["DOTNET_SYSTEM_GLOBALIZATION_INVARIANT"] = "1"
    # AotAnywhere selects Zig from RuntimeIdentifier during restore. The
    # standalone .NET 8 SDK needs restore -r to fetch the runtime pack.
    target = [f"-p:RuntimeIdentifier={rid}"] if anywhere else ["-r", rid]
    check(["dotnet", "restore", *target, "--disable-build-servers",
           "--configfile", "NuGet.Config"], root, env)
    name = f"Packld.{VERSION}.nupkg"
    restored = cache / "packld" / VERSION / name.lower()
    if restored.read_bytes() != (feed / name).read_bytes():
        raise RuntimeError("NuGet did not restore the local package")

    def publish(library, *args):
        folder = root / ("published-library" if library else "published-app")
        if library:
            args += ("-p:OutputType=Library", "-p:NativeLib=Shared", "-p:IntermediateOutputPath=obj/lib/")
            if not windows:
                args += ("-p:StripSymbols=true",)
        log = check(["dotnet", "publish", "-c", "Release", "-r", rid, "--no-restore", "--disable-build-servers",
                     "-v:n", "-o", str(folder), *args], root, env)
        if library:
            binary = folder / "App.dll" if windows else next(folder.glob("*App.so"))
        else:
            binary = folder / ("App.exe" if windows else "App")
        if library and runnable:
            verify_library(binary, root, env, musl)
        elif runnable:
            if check([str(binary)], folder, env).strip() != "42":
                raise RuntimeError("Executable data mismatch")
        if windows and direct and not (folder / "App.pdb").stat().st_size:
            raise RuntimeError(f"Missing debug symbols for {binary}")
        if not windows:
            symbols = folder / (binary.name + ".dbg")
            if not symbols.is_file() or not symbols.stat().st_size:
                raise RuntimeError(f"Missing debug symbols for {binary}")
            # .gnu_debuglink stores the NUL-terminated basename padded to
            # four bytes, followed by the little-endian CRC of the debug file.
            link = symbols.name.encode() + b"\0"
            link += bytes(-len(link) % 4) + crc32(symbols.read_bytes()).to_bytes(4, "little")
            if link not in binary.read_bytes():
                raise RuntimeError(f"Missing or mismatched debug link for {binary}")
        if any(p.name.lower().startswith("packld") or p.name == "zig.path" for p in folder.rglob("*")):
            raise RuntimeError("Build tools must not be published with the application")
        return binary.read_bytes(), log

    for library, kind in [(False, "executable"), (True, "shared library")]:
        native, log = publish(library, "-p:UsePackld=false")
        if "packld: backend=" in log:
            raise RuntimeError("Used packld despite UsePackld=false")
        packed, log = publish(library)
        trace = [line.strip() for line in log.splitlines() if "packld: " in line]
        print(f"{framework} {rid} {kind}: native={len(native)}, packed={len(packed)}", *trace, sep="\n")
        if direct:
            backend = "Msvc" if windows else "Cc"
            if ("AotAnywhere: linking" not in log or log.count("packld: backend=") != 1
                    or f"flavor={backend}" not in log):
                raise RuntimeError(f"Expected one packed AotAnywhere {backend} link\n{log[-4000:]}")
        # Some COFF protection flags intentionally keep executable sections native.
        if (not (direct and windows) and not re.search(r"code_saved=[1-9]", log)) or len(packed) >= len(native):
            raise RuntimeError(f"Expected code compression in {kind}\n{log[-4000:]}")
        if asset not in native or asset in packed:
            raise RuntimeError(f"Native AOT resource was not compressed in {kind}")
        if len(publish(library, "-p:UsePackld=false")[0]) != len(native):
            raise RuntimeError(f"Disabling packld reused the packed {kind}")
        if direct and windows:
            single, log = publish(library, "-p:AotAnywhereWindowsLinkOptimize=false",
                                  "-p:NativeOutputPath=bin/single-pass/")
            if asset in single or log.count("packld: backend=") != 1 or "flavor=Cc" not in log:
                raise RuntimeError(f"Expected one packed zig cc link in {kind}\n{log[-4000:]}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--feed", type=Path, default=ROOT / "target" / "nuget")
    parser.add_argument("--framework", default="net10.0", help="Target framework of the sample application")
    parser.add_argument("--sdk", help="Select an installed SDK by major and minor version, e.g. 10.0")
    parser.add_argument("--aot-anywhere", nargs="+", metavar="RID",
                        choices=[f"{system}-{cpu}" for system in ("linux", "linux-musl", "win")
                                 for cpu in ("x64", "arm64")],
                        help="Publish these targets with the upstream StuDev.AotAnywhere SDK")
    parser.add_argument("--source", default="https://api.nuget.org/v3/index.json",
                        help="NuGet source containing the .NET SDK's Native AOT packs")
    opts = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="packld-") as tmp:
        for target in opts.aot_anywhere or [None]:
            smoke(Path(tmp), opts.feed.resolve(), opts.source, opts.framework, opts.sdk, target)
