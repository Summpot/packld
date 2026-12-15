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

On Linux the driver uses the SDK's compiler. When symbol stripping is enabled,
it runs `objcopy` before code compression and preserves the SDK's separate
`.dbg` file and debug link. Avoid stripping the packed file again.
Windows uses MSVC and the SDK's response file.
Data and code compression are both automatic on supported images.
Some images, including PE files with Control Flow Guard, retain their native
code. Set `PACKLD_TRACE=1` and use `-v:n` on a fresh publish to inspect
`assets`, `fixups` and `code_saved`. Measure startup and memory usage on your application.

packld is available under MIT or Apache-2.0 at your option. See
`THIRD_PARTY_NOTICES.txt` for the decoder and other dependencies.
