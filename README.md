# packld

packld is a Rust linker driver for Linux and Windows that compresses embedded data, ELF DWARF debug sections, and executable machine code during a standard link. Configure it as a Cargo `linker` or pass it via `-fuse-ld=packld` from C or C++. The output is an ordinary ELF or PE executable or shared library with no Cargo subcommand or post-link hook.

| Stage | Scope | Mechanism | Runtime W^X |
| --- | --- | --- | --- |
| Pre-link (Stage A) | Large `.rodata`, `.rdata`, `.data`, ELF `.data.rel.ro`, `.packld*`, and ELF `.debug_*` | Parallel fixed-block Zstandard or misa77 Light compression on objects and static archives, with `SHF_COMPRESSED` for DWARF | Restores data to non-executable pages and seals read-only ranges (`mprotect(PROT_READ)` / `VirtualProtect(PAGE_READONLY)`) |
| Image (Stage B) | Executable code sections (`.text` on PE, executable `PT_LOAD` on ELF) | Parallel fixed-block Zstandard or misa77 Light compression inside the same link invocation | Unpacks into `RW` pages, flushes instruction cache, and transitions one-way to `RX` (`PROT_READ | PROT_EXEC` / `PAGE_EXECUTE_READ`) |

No `RWX` section or segment is ever created on disk or in memory.

## Install

Download the archive for the machine that runs your builds from [GitHub Releases](https://github.com/Summpot/packld/releases/latest). Choose a Windows ZIP or a Linux tarball for x86-64 or ARM64. Check its SHA-256 digest against `SHA256SUMS`, extract the archive and put `packld` or `packld.exe` on `PATH`. Keep your native linker and target toolchain installed.

A source build requires Rust 1.89 or newer, Cargo, a host C compiler, Clang with x86-64 and AArch64 support for both ELF and COFF, and `rust-lld` (or `ld.lld` on `PATH`). Leave `ZSTD_SYS_USE_PKG_CONFIG` unset so the build uses the vendored Zstandard sources. Run these commands from the repository or the extracted release directory.

```sh
cargo install --path . --locked
packld --packld-version
packld --packld-help
```

For a published [crates.io release](https://crates.io/crates/packld), use `cargo install packld --locked` with the same build prerequisites.

## .NET Native AOT

Add [Packld](https://www.nuget.org/packages/Packld) directly to an application with `dotnet add package Packld`. Keep `<PublishAot>true</PublishAot>` in the application project. The package supplies a build host driver for Windows or Linux on x64 or arm64. Only the [Native AOT toolchain](https://learn.microsoft.com/dotnet/core/deploying/native-aot/) is required on the build machine.

```sh
dotnet publish -c Release -r win-x64
dotnet publish -c Release -r linux-x64
```

Use the command for your platform. Packld runs by default for Native AOT executables and shared libraries (`NativeLib=Shared`). Static libraries and managed builds are unaffected. Pass `-p:UsePackld=false` for a native baseline. On Linux the SDK's compiler driver links the image and the package runs the requested symbol processing before code compression. This preserves the separate `.dbg` file and its debug link. Avoid running `strip` or `objcopy` on the compressed image. See the [package guide](nuget/README.md) for details.

### AotAnywhere cross-publishing

In a project using [StuDev.AotAnywhere](https://github.com/StuDevLabs/AotAnywhere), add the Packld package and keep the existing publish command. Packld uses the Zig toolset selected by the upstream SDK. For example, a Windows x64 host can publish a Linux arm64 application with `dotnet publish -c Release -r linux-arm64`.

```xml
<Project Sdk="Microsoft.NET.Sdk">
  <Sdk Name="StuDev.AotAnywhere" Version="1.2.1" />
  <PropertyGroup>
    <OutputType>Exe</OutputType>
    <TargetFramework>net10.0</TargetFramework>
    <PublishAot>true</PublishAot>
  </PropertyGroup>
  <ItemGroup>
    <PackageReference Include="Packld" Version="0.1.5" PrivateAssets="all" />
  </ItemGroup>
</Project>
```

Windows and Linux x64 and arm64 hosts can pack AotAnywhere's `linux-*`, `linux-musl-*` and `win-*` targets on x64 and arm64. Other direct links, including macOS targets, stay with AotAnywhere. AotAnywhere handles stripping and debug sidecars. Its explicit `AotAnywhereUpxCompress=true` setting takes precedence over Packld. See the [package guide](nuget/README.md#aotanywhere) for restore and linker details.

## Cargo and C/C++ usage

Put the **build host** version of packld on `PATH`. One driver handles Linux and Windows targets on x86-64 and ARM64. To try it without changing your project, pass the [Cargo configuration](cargo-packld.toml) from the release archive to either command.

```sh
cargo build --release --config /path/to/cargo-packld.toml
cargo zigbuild --release --config /path/to/cargo-packld.toml --target aarch64-unknown-linux-gnu
```

For regular use, merge the output of `packld --packld-cargo-config` into your project's `.cargo/config.toml`. To enable just one target, use this entry instead.

```toml
[target.aarch64-unknown-linux-gnu]
rustflags = ["-Clinker=packld"]
```

Ordinary Cargo builds also accept `linker = "packld"`. For [cargo-zigbuild](https://github.com/rust-cross/cargo-zigbuild), use the `rustflags` form above. It selects packld after cargo-zigbuild sets Cargo's linker environment variable. packld then calls the generated Zig driver for that target, preserving the selected glibc version and CPU settings. If you already set `RUSTFLAGS` or `CARGO_ENCODED_RUSTFLAGS`, include `-Clinker=packld` in those flags or set the target's linker environment variable, for example `CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=packld`.

### Cross-compiling Rust applications

Install the Rust standard library for each destination. With the full `cargo-packld.toml` configuration in your project, choose the command that matches your toolchain.

```sh
rustup target add aarch64-unknown-linux-gnu aarch64-unknown-linux-musl
cargo build --release --target aarch64-unknown-linux-gnu
cargo build --release --target aarch64-unknown-linux-musl
cargo zigbuild --release --target aarch64-unknown-linux-gnu.2.28
cargo zigbuild --release --target aarch64-unknown-linux-musl
```

| Rust destination | Toolchain used for the final link |
| --- | --- |
| Linux GNU | Native `cc` or a cross compiler such as `aarch64-linux-gnu-gcc` with its target libraries |
| Linux musl | A target musl compiler, Clang with LLD, or Rust's bundled `rust-lld` for self-contained static executables |
| Windows GNU and GNU LLVM | MinGW-w64 or LLVM-MinGW for the target architecture |
| Windows MSVC | MSVC or `lld-link` with the target MSVC runtime and Windows SDK libraries |

Zig and cargo-zigbuild can supply the Linux and MinGW toolchains. For an ordinary cross build without a matching compiler, packld can also call an installed `cargo-zigbuild` for the final link. Use `cargo zigbuild` when dependencies need Zig to compile C or C++ or when specifying a glibc version. Rust's self-contained musl executables keep data compression with their standard startup objects. Custom entry points and bare `-nostartfiles` still disable it.

For pure Rust static musl executables, the default `cargo build` configuration can use the Rust toolchain alone. With no matching cross compiler or Clang/LLD pair, packld can pass rustc's standard self-contained link directly to `rust-lld`. In this mode, `PACKLD_DEBUG=auto` leaves DWARF uncompressed because some bundled linkers omit zlib. Custom compiler flags or native dependencies may require the target C toolchain.

To select an executable explicitly, use `CC_aarch64_unknown_linux_gnu` (or `CC_aarch64-unknown-linux-gnu`) for a single target. The generated Zig linker takes priority during `cargo zigbuild`. `PACKLD_REAL_LINKER` overrides automatic selection for every invocation. Set `PACKLD_TRACE=1` and force a fresh link to check the chosen `backend`, compressed `assets` and optional `code_saved` diagnostics.

### C and C++

Pass `-fuse-ld=packld` (or `PACKLD_FLAVOR=ld PACKLD_REAL_LINKER=ld.lld clang++ -fuse-ld="$(command -v packld)" ...` on Linux).

On Windows, packld filters the routine `link.exe` message about creating a matching `.lib` and `.exp` pair. Both files are still generated. MSVC warnings and errors remain visible. For non-UTF-8 diagnostics on standard output, packld tries the system OEM code page and forwards the original bytes if decoding fails. The console code page stays unchanged.

## Static data and archives

packld accepts both ordinary COFF objects and COFF BigObj, including members of static libraries. BigObj keeps its 32-bit section numbers and 20-byte symbols. Short import-library members and BigObj inputs with additional metadata pass through unchanged.

With `PACKLD_DATA=auto`, ordinary read-only sections in one ELF or COFF object can share the 128 KiB minimum. Each section must be at least 16 KiB, or 64 KiB on AArch64 ELF to match the page alignment. A section must save more than 4 KiB and the accepted records together must cover the estimated decoder cost. Each archive member has its own budget. Writable sections and explicitly marked `.packld` sections retain the per-section minimum.

Set `PACKLD_MIN_BYTES` to enforce a per-section threshold, including when setting it to `131072`. Use `PACKLD_DATA=marked` to select only `.packld` and `.packld.*` sections.

By default, packld tries a second encoding for read-only data without relocations when the section length is a multiple of four. In each complete 1 KiB tile it takes consecutive little-endian 32-bit differences and groups their bytes into four columns. The predictor resets at each tile and any partial tile stays in its original order. Only blocks of at least 4 KiB are tested. The transformed block must beat both the ordinary encoding and the raw bytes after alignment. Set `PACKLD_SHUFFLE=0` to skip these trials.

### Tables containing relocations

packld keeps the original section and symbol indices and reserves zero-filled space for the restored table. It moves the original relocations to aligned slots so the native linker and loader resolve the symbols and addends as usual. The compressed stream contains zeros at those field offsets. During initialization, packld decompresses the stream, copies the resolved fields back, adjusts site-relative values for the change in address and seals the table read-only.

| Input | Supported fields in read-only data |
| --- | --- |
| ELF x86-64, RELA | `R_X86_64_64`, `R_X86_64_PC32`, `R_X86_64_PC64` |
| ELF AArch64, RELA | `R_AARCH64_ABS64`, `R_AARCH64_PREL32`, `R_AARCH64_PREL64` |
| COFF x86-64 | `ADDR64`, `ADDR32NB`, `REL32`, `REL32_1` through `REL32_5` |
| COFF ARM64 | `ADDR64`, `ADDR32NB`, `REL32` |

ELF `.rodata` and `.data.rel.ro` tables, including their subsections, can use this layout. The native slots go in `.data.rel.ro.packld`, covered by the linker's normal RELRO mapping when enabled. The restored table lives on separate non-executable pages which the initializer protects with `mprotect(PROT_READ)`. COFF keeps the slots in the data record. For sparse COFF `ADDR64` tables, packld can instead leave pointer words and short gaps in literal blocks of up to 64 KiB total and compress the spans of at least 4 KiB between them.

Each record stores the distance from the end of the previous field to the start of the next, with two low bits for the relocation kind. The default width is one, two or four bytes according to the largest gap. If ULEB128 makes the aligned array smaller, packld uses it for that record. Tables with unaligned 32-bit site-relative fields use byte distances. The native slots stay aligned. The savings check includes these offsets, the slots and padding. Only non-relocated bytes count toward the section threshold. Overlapping fields, other misaligned fields and unsupported relocations leave that section unchanged. Site-relative fields require a target defined in the same object, except for 32-bit references to statically linked Native AOT runtime helpers (`Rhp*`). Writable tables with relocations, unresolved MinGW imports, ELF weak or TLS targets and externally visible tables in ELF shared objects stay native.

Rust GUI executables using `/SUBSYSTEM:WINDOWS` with `/ENTRY:mainCRTStartup` run the normal C runtime initializer. Native AOT console and GUI applications can also use `/ENTRY:wmainCRTStartup` with the SDK's `/MERGE:.managedcode=.text` and `/MERGE:hydrated=.bss` options. Custom entry points and other section merges disable automatic data compression.

For ordinary archives of 8 MiB or more, packld checks member and section headers before reading candidate bodies. When a member changes, packld updates the archive indexes and streams unchanged ranges into a private staging file. The original archive and its symbol order stay intact.

Set `PACKLD_TRACE=1` to see selected data sections (`assets`), their original relocation count (`fixups`), changed members (`members`), the combined data and DWARF byte counts (`raw` and `packed`), bytes saved by the data transform inside accepted blocks (`shuffle_saved`), and time spent before the native link (`prelink_ms`). These counts include prepared archive members even if the native linker never extracts them. Cached builds may skip linking. Set `PACKLD_CODE=off` to [measure pre-link data compression](benchmarks/README.md#pre-link-data-and-archive-costs) in isolation.

## How code compression works

With the default `PACKLD_CODE=auto`, the driver processes eligible images after a successful native link in the same invocation. This requires no linker plugin. It compresses machine code in parallel 256 KiB blocks. Executables use a freestanding, zero-relocation PIC unpacker stub.

When `PACKLD_BCJ=auto`, packld also tries a block-local branch filter on images eligible for parallel startup. It adjusts x86-64 `E8` call operands or AArch64 `BL` displacements relative to the start of the block. Workers can undo the transform independently before code relocations are applied. The driver compares aligned sizes per block and keeps the original encoding on a tie. `PACKLD_BCJ=on` extends the trial to single-threaded images, including ELF. `PACKLD_BCJ=off` skips it. The trace reports the selected block count in `bcj_blocks` and the difference in padded payload bytes in `bcj_saved`. Only `code_saved` includes the final image layout and stub costs.

Identical code folding follows the native linker's settings. packld does not change `/OPT:ICF` or `--icf` options.

- On **Windows x86-64 and ARM64** (MSVC and GNU), packld reserves zero-filled space for the compressed part of `.text`, moves its base relocations into a compact RVA list, and adds `.pkstub` (`RX`), `.pkdata` (`R`) and `.pkmeta` (`RW`). It preserves imports, the IAT, resources, unwind tables and TLS callbacks. The stub restores the code and replays the relocations before the first user TLS callback runs.
- On **Linux x86-64 and AArch64** (glibc and musl, PIE and non-PIE), packld inspects dynamic REL, RELA, RELR and PLT relocations. It keeps a native prefix through the last page needed for loader metadata or relocation writes, including writes that cross a page boundary. Only the remaining contiguous suffix of the executable `PT_LOAD` is compressed. Virtual addresses and `p_memsz` stay unchanged. On startup the stub restores the suffix on `RW` pages, flushes the instruction cache on AArch64, seals the pages `RX` and transfers control to the original `e_entry`. The trace reports the suffix size as `code_raw` and net file savings as `code_saved`.

The ELF loader can run preinitializers before reaching the entry point. Data and code compression can run together when the sole dynamic preinitializer is packld's own. The driver uses the two link-time address differences in `.packld.early` to locate the initializer and decoder even in stripped executables, and keeps both input code sections native. Additional callbacks, unresolved code boundaries, defined dynamic IFUNCs, `IRELATIVE` relocations or unrecognized dynamic relocation formats disable image compression. Pre-link data and DWARF compression remain available.

Shared library code compression requires the Native AOT SDK's library startup objects. On Windows the DLL uses the single-threaded PE startup path. On Linux the library retains a zero entry point. A linked `DT_INIT` function restores code before calling the CRT initializer. For AotAnywhere's Zig links without `DT_INIT`, packld verifies that its initializer is the first entry of `DT_INIT_ARRAY`. Libraries with a custom initializer or an unrecognized startup layout keep their native code.

packld keeps the native image if it cannot save at least 4 KiB after stub and alignment costs. PE images with Control Flow Guard (`GUARD_CF`), Authenticode signatures, CLR/.NET headers or overlays also keep their native code.

### Startup cost

The executable restores **all compressed code** before it runs the application. A smaller file can still start more slowly from a warm file cache because the native loader only needs to bring in pages the application touches. Both codecs use independent blocks. The misa77 Light decoder uses fixed-size copies within the bounds of each block, including its final literal run.

On Windows the entry thread shares the blocks with up to seven helper threads. The link step allows one job per full MiB of compressed-region **input** (before compression), with a minimum of one. The startup code also respects the process affinity mask. Each Zstd job has a private workspace. If a thread cannot start, the other threads finish the queue. All helpers exit before relocation and the transition to executable pages.

On the MSVC path, a parallel executable can also restore read-only data on the same workers. The driver checks that at least two records with no data fixups cover the entire output section in disjoint page-aligned ranges. After all workers finish, the entry thread seals the section read-only in one call. The trace reports the record count as `parallel_assets`. In all other cases the usual data initializer handles the entire stream.

Images with TLS callbacks or exports use a single job. This keeps thread creation and waits out of loader callbacks. ELF startup remains single-threaded. Set `PACKLD_DECODE_JOBS=1` **when linking** to disable startup parallelism. The trace shows the image's job limit as `decode_jobs`. Changing `PACKLD_JOBS` only affects the build.

If a linker order file or profile places frequently used functions first, set `PACKLD_CODE_PREFIX` to keep those bytes file-backed. For example, `PACKLD_CODE_PREFIX=8388608` keeps the first 8 MiB of PE `.text` or the executable ELF load segment native. The boundary rounds up to page alignment and respects any larger prefix required by the loader. The trace reports the actual `code_prefix` and the remaining `code_raw` bytes to restore. Larger prefixes generally trade file size for fewer private pages. Measure startup and working set on your application before selecting a prefix.

## Configuration

Zstd now defaults to level 9. For faster links at the previous level, set `PACKLD_LEVEL=3`. Both the compression level and the filter settings apply at link time. Re-link the executable after changing them.

| Variable | Default | Meaning |
| --- | --- | --- |
| `PACKLD_REAL_LINKER` | Automatic | Native linker or compiler driver executable |
| `PACKLD_FLAVOR` | `auto` | `auto`, `cc`, `ld`, or `msvc` |
| `PACKLD_ALGORITHM` | `zstd` | `zstd` or `misa77` |
| `PACKLD_LEVEL` | `9` (Zstd), `1` (misa77) | Zstd `-7..=22` or misa77 Light `1..=5` |
| `PACKLD_JOBS` | CPUs (capped at 8) | Link-time worker threads (`1..=256`) |
| `PACKLD_DECODE_JOBS` | `auto` | Windows code restoration limit including the entry thread (`auto` or `1..=8`) |
| `PACKLD_BCJ` | `auto` | Try a branch filter for parallel startup (`auto`), all eligible code (`on`), or none (`off`) |
| `PACKLD_SHUFFLE` | `1` | Try 32-bit delta encoding and byte shuffle on eligible read-only data |
| `PACKLD_CODE_PREFIX` | `0` | Minimum native prefix in bytes for executable code |
| `PACKLD_CODE` | `auto` | `auto` or `off` for executable code compression |
| `PACKLD_DATA` | `auto` | `auto`, `marked`, or `off` for pre-link data compression |
| `PACKLD_MIN_BYTES` | Unset | Use the automatic 128 KiB budget, or set a per-section minimum of at least 4096 bytes |
| `PACKLD_DEBUG` | `auto` | `auto`, `zlib`, `zstd`, or `off` for ELF DWARF compression |
| `PACKLD_DETERMINISTIC` | `1` | Reproducible PE timestamps, non-incremental linking, and stable PDB staging. Zig MinGW links use the existing `SOURCE_DATE_EPOCH` or zero. |
| `PACKLD_TRACE` | `0` | Print pre-link and image compression diagnostics to stderr |
| `PACKLD_DISABLE` | `0` | Bypass all transformations |
| `PACKLD_CLANG` | `clang` | Clang executable used when building packld from source |

## Verification and self-hosting bootstrap

```sh
cargo fmt --all -- --check
cargo clippy --locked --all-targets --offline -- -D warnings
cargo test --locked --offline --all-targets
python tools/bootstrap.py --offline --static-crt
```

`tools/bootstrap.py` builds Stage 0 natively, links Stage 1 with Stage 0 using one worker, then links Stage 2 with Stage 1 using eight workers. Only the final binary's linker changes between stages, so Cargo can reuse the same compiled dependencies. The script checks for writable executable sections or segments, compares the full SHA-256 digests and uses Stage 2 to link and run both a pure-code and an embedded-data program.

Example self-hosting results with Zstd level 9 are shown in bytes. Stage 1 and Stage 2 had identical hashes on each platform.

| Target and toolchain | Native | Stage 1 and Stage 2 | Share of native size |
| --- | ---: | ---: | ---: |
| Windows x86-64, Rust 1.100.1, MSVC static CRT | 2,369,536 | 1,217,024 | 51.36% |
| Linux x86-64, Rust 1.99.1, glibc | 2,800,984 | 1,690,936 | 60.37% |

On Windows x86-64, the default settings reduced the Winc executable from 23.44 MiB with native MSVC to 12.27 MiB, down from 14.17 MiB with packld 0.1.2. Across three sample files, the median of the within-round differences put the first frame 17.6–24.2 ms earlier than 0.1.2 and 4.1–7.0 ms later than native. See the [startup distributions and measurement conditions](benchmarks/README.md#winc-startup-on-windows-x86-64) and the [native and UPX comparisons](benchmarks/README.md#workloads).

## License

Choose either the [MIT license](LICENSE-MIT) or the [Apache License 2.0](LICENSE-APACHE).
[Third-party notices](THIRD_PARTY_NOTICES.txt) cover the dependencies and embedded decoders.
