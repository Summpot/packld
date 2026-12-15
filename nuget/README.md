# Packld

Link a .NET Native AOT executable with [packld](https://github.com/Summpot/packld).
The package includes the Windows and Linux x64 and arm64 drivers. Keep the
[Native AOT build prerequisites](https://learn.microsoft.com/dotnet/core/deploying/native-aot/)
installed. Users of the published executable need no additional tools.

Add a direct package reference to the application with `dotnet add package Packld`.
Use `PrivateAssets="all"` on the reference to keep the build tool local to that project.
Packld runs by default when you publish a Native AOT executable. Enable Native AOT
in the application project file if needed.

```xml
<PropertyGroup>
  <PublishAot>true</PublishAot>
</PropertyGroup>
```

Run `dotnet publish -c Release -r win-x64` on Windows or
`dotnet publish -c Release -r linux-x64` on Linux. The driver runs on the
build host, even when the target architecture differs. The package only
changes executable Native AOT links. Set `-p:UsePackld=false` for a native baseline.

On Linux the driver uses the SDK's compiler and runs symbol stripping before
code compression to preserve the separate debug file. Data compression
defaults to off on Linux. Windows uses MSVC and the SDK's response file.
Some images, including PE files with Control Flow Guard, retain their native
code. Set `PACKLD_TRACE=1` and use `-v:n` on a fresh publish to inspect
`code_saved`. Measure startup and memory usage on your application.

packld is available under MIT or Apache-2.0 at your option. See
`THIRD_PARTY_NOTICES.txt` for the decoder and other dependencies.
