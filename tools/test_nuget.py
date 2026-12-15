"""Restore a local Packld package and link and run a Native AOT application."""

import argparse
import os
from pathlib import Path
import re
import subprocess
import tempfile
from xml.sax.saxutils import quoteattr

from package import ROOT, VERSION


def check(command, directory, env):
    result = subprocess.run(command, cwd=directory, env=env, stdout=subprocess.PIPE,
                            stderr=subprocess.STDOUT, encoding="utf-8", errors="replace")
    if result.returncode:
        raise RuntimeError(f"{command} failed ({result.returncode})\n{result.stdout[-6000:]}")
    return result.stdout


def smoke(root, feed, source, framework):
    windows = os.name == "nt"
    env = {k: v for k, v in os.environ.items() if not k.startswith("PACKLD_")}
    # The Unix SDK passes native library paths from the cache to clang unquoted.
    cache = root / "packages"
    root = root / "sample app"
    root.mkdir()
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
  </ItemGroup>
</Project>
""", encoding="utf-8")
    (root / "Program.cs").write_text(
        'System.Console.WriteLine(System.Runtime.CompilerServices.RuntimeFeature.IsDynamicCodeSupported'
        ' ? "dynamic" : "native");\n', encoding="utf-8")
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

    def publish(*args):
        log = check(["dotnet", "publish", "-c", "Release", "-r", rid, "--no-restore", "--disable-build-servers",
                     "-v:n", "-o", str(root / "publish"), *args], root, env)
        app = root / "publish" / ("App.exe" if windows else "App")
        if check([str(app)], root, env).strip() != "native":
            raise RuntimeError("Expected a working Native AOT executable")
        if not windows and not (root / "publish" / "App.dbg").is_file():
            raise RuntimeError("Missing Native AOT debug symbols")
        if any(p.name.lower().startswith("packld") for p in app.parent.iterdir()):
            raise RuntimeError("Build tools must not be published with the application")
        return app.stat().st_size, log

    native, log = publish("-p:UsePackld=false")
    if "packld: backend=" in log:
        raise RuntimeError("Used packld despite UsePackld=false")
    packed, log = publish()
    trace = [line.strip() for line in log.splitlines() if "packld: " in line]
    print(f"{framework} {rid}: native={native}, packed={packed}", *trace, sep="\n")
    if not re.search(r"code_saved=[1-9]", log) or packed >= native:
        raise RuntimeError(f"Expected a smaller executable\n{log[-4000:]}")
    if publish("-p:UsePackld=false")[0] != native:
        raise RuntimeError("Disabling packld reused the packed executable")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--feed", type=Path, default=ROOT / "target" / "nuget")
    parser.add_argument("--framework", default="net10.0", help="Target framework of the sample application")
    parser.add_argument("--source", default="https://api.nuget.org/v3/index.json",
                        help="NuGet source containing the .NET SDK's Native AOT packs")
    opts = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="packld-") as tmp:
        smoke(Path(tmp), opts.feed.resolve(), opts.source, opts.framework)
