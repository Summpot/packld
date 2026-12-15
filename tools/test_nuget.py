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


def smoke(root, feed, source, framework, sdk):
    windows = os.name == "nt"
    env = {k: v for k, v in os.environ.items() if not k.startswith("PACKLD_")}
    # The Unix SDK passes native library paths from the cache to clang unquoted.
    cache = root / "packages"
    root = root / "sample app"
    root.mkdir()
    if sdk:
        (root / "global.json").write_text(json.dumps({
            "sdk": {"version": f"{sdk}.100", "rollForward": "latestFeature"}
        }), encoding="utf-8")
    env.update(NUGET_PACKAGES=str(cache), PACKLD_TRACE="1", MSBUILDDISABLENODEREUSE="1",
               DOTNET_NOLOGO="1")
    (root / "App.csproj").write_text(f"""<Project Sdk="Microsoft.NET.Sdk">
  <PropertyGroup>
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
    rid = check(["dotnet", "msbuild", "-nologo", "-getProperty:NETCoreSdkPortableRuntimeIdentifier"],
                root, env).strip()
    check(["dotnet", "restore", "-r", rid, "--disable-build-servers",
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
            # Native AOT libraries live for the lifetime of their host process.
            result = check([sys.executable, "-c", "import ctypes, sys; "
                            "verify = ctypes.CDLL(sys.argv[1]).verify_asset; print(verify(), verify())",
                            str(binary)], folder, env)
            if result.strip() != "42 42":
                raise RuntimeError(f"Shared library data mismatch: {result}")
        else:
            binary = folder / ("App.exe" if windows else "App")
            if check([str(binary)], folder, env).strip() != "42":
                raise RuntimeError("Executable data mismatch")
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
        if any(p.name.lower().startswith("packld") for p in folder.iterdir()):
            raise RuntimeError("Build tools must not be published with the application")
        return binary.read_bytes(), log

    for library, kind in [(False, "executable"), (True, "shared library")]:
        native, log = publish(library, "-p:UsePackld=false")
        if "packld: backend=" in log:
            raise RuntimeError("Used packld despite UsePackld=false")
        packed, log = publish(library)
        trace = [line.strip() for line in log.splitlines() if "packld: " in line]
        print(f"{framework} {rid} {kind}: native={len(native)}, packed={len(packed)}", *trace, sep="\n")
        if not re.search(r"code_saved=[1-9]", log) or len(packed) >= len(native):
            raise RuntimeError(f"Expected code compression in {kind}\n{log[-4000:]}")
        if asset not in native or asset in packed:
            raise RuntimeError(f"Native AOT resource was not compressed in {kind}")
        if len(publish(library, "-p:UsePackld=false")[0]) != len(native):
            raise RuntimeError(f"Disabling packld reused the packed {kind}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--feed", type=Path, default=ROOT / "target" / "nuget")
    parser.add_argument("--framework", default="net10.0", help="Target framework of the sample application")
    parser.add_argument("--sdk", help="Select an installed SDK by major and minor version, e.g. 10.0")
    parser.add_argument("--source", default="https://api.nuget.org/v3/index.json",
                        help="NuGet source containing the .NET SDK's Native AOT packs")
    opts = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="packld-") as tmp:
        smoke(Path(tmp), opts.feed.resolve(), opts.source, opts.framework, opts.sdk)
