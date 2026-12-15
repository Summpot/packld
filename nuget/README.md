# Packld

Compress .NET Native AOT executables and shared libraries with [packld](https://github.com/Summpot/packld).
The package includes the Windows and Linux x64 and arm64 drivers. Keep the
[Native AOT build prerequisites](https://learn.microsoft.com/dotnet/core/deploying/native-aot/)
installed. Users of the published application or library need no additional tools.

Add a direct package reference to the project with `dotnet add package Packld`.
Use `PrivateAssets="all"` on the reference to keep the build tool local to that project.
Packld runs by default when you publish with Native AOT enabled.

```xml
<PropertyGroup>
  <PublishAot>true</PublishAot>
</PropertyGroup>
```

Run `dotnet publish -c Release -r win-x64` on Windows or
`dotnet publish -c Release -r linux-x64` on Linux. The driver runs on the
build host, even when the target architecture differs. For a Native AOT library
use `<NativeLib>Shared</NativeLib>` and export methods with `UnmanagedCallersOnly`.
Static libraries and ordinary managed builds are unaffected.
Set `-p:UsePackld=false` for a native baseline.

For ordinary Linux publishes the driver uses the SDK's compiler. When symbol stripping is enabled,
it runs `objcopy` before code compression and preserves the SDK's separate
`.dbg` file and debug link. Avoid stripping the packed file again.
Native Windows builds use MSVC and the SDK's response file.
Data and code compression are both automatic on supported images.
Some images, including PE files with Control Flow Guard, retain their native
code. Set `PACKLD_TRACE=1` and use `-v:n` on a fresh publish to inspect
`assets`, `fixups` and `code_saved`. Measure startup and memory usage on your application.

## AotAnywhere

Keep the Packld reference in the application and add the upstream SDK directly
under `<Project Sdk="Microsoft.NET.Sdk">` for cross-publishing.

```xml
<Sdk Name="StuDev.AotAnywhere" Version="1.2.1" />
```

```sh
dotnet publish -c Release -r linux-arm64
dotnet publish -c Release -r linux-musl-x64
dotnet publish -c Release -r win-x64
```

The SDK reference lets NuGet restore Zig on a clean machine. With an explicit
restore, pass the target to both steps, for example
`dotnet restore -p:RuntimeIdentifier=linux-arm64` and
`dotnet publish --no-restore -c Release -r linux-arm64`.
The SDK's `UseExternalZig=true` setting also works with Zig on `PATH`.

On Windows and Linux x64 and arm64 hosts, Packld automatically wraps the
final Zig link for Linux glibc, Linux musl and Windows x64 or arm64 targets.
AotAnywhere retains its target flags, optional Windows `lld-link` pass
and symbol handling. The wrapper stays in the project's intermediate
directory. Windows-to-Windows publishes use the normal MSVC path.
Other AotAnywhere direct links pass through unchanged.

Use `-p:UsePackld=false` to publish with AotAnywhere alone. Enabling
`AotAnywhereUpxCompress` also skips Packld so only UPX compresses the output.

packld is available under MIT or Apache-2.0 at your option. See
`THIRD_PARTY_NOTICES.txt` for the decoder and other dependencies.
