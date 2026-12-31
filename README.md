# packld

packld is a Rust linker driver for Linux and Windows that compresses embedded data and executable machine code during a standard link. Configure it as a Cargo `linker` or pass it via `-fuse-ld=packld` from C or C++. The output is an ordinary ELF or PE executable or shared library with no Cargo subcommand or post-link hook.

| Stage | Scope | Mechanism | Runtime W^X |
| --- | --- | --- | --- |
| Pre-link (Stage A) | Large `.rodata`, `.rdata`, `.data`, ELF `.data.rel.ro`, and `.packld*` | Parallel fixed-block PLZ compression on objects and static archives | Restores data to non-executable pages and seals read-only ranges (`mprotect(PROT_READ)` / `VirtualProtect(PAGE_READONLY)`) |
| Image (Stage B) | PE `.text`, `.rdata`, x64 `.pdata` and initialized `.data`, ELF executable and read-only loads | Independent PLZ blocks | Restores into `RW` pages, then seals code `RX` and read-only data `R` |

No `RWX` section or segment is ever created on disk or in memory.

## Install

Download the archive for the machine that runs your builds from [GitHub Releases](https://github.com/Summpot/packld/releases/latest). Choose a Windows ZIP or a Linux tarball for x86-64 or ARM64. Check its SHA-256 digest against `SHA256SUMS`, extract the archive and put `packld` or `packld.exe` on `PATH`. Keep your native linker and target toolchain installed.

A source build requires Rust 1.89 or newer, Cargo, a host C compiler, Clang with x86-64 and AArch64 support for both ELF and COFF, and `rust-lld` (or `ld.lld` on `PATH`). Run these commands from the repository or the extracted release directory.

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
    <PackageReference Include="Packld" Version="0.1.12" PrivateAssets="all" />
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

For pure Rust static musl executables, the default `cargo build` configuration can use the Rust toolchain alone. With no matching cross compiler or Clang/LLD pair, packld can pass rustc's standard self-contained link directly to `rust-lld`. Custom compiler flags or native dependencies may require the target C toolchain.

To select an executable explicitly, use `CC_aarch64_unknown_linux_gnu` (or `CC_aarch64-unknown-linux-gnu`) for a single target. The generated Zig linker takes priority during `cargo zigbuild`. `PACKLD_REAL_LINKER` overrides automatic selection for every invocation. Set `PACKLD_TRACE=1` and force a fresh link to check the chosen `backend`, compressed `assets` and optional `code_saved` diagnostics.

### C and C++

Pass `-fuse-ld=packld` (or `PACKLD_FLAVOR=ld PACKLD_REAL_LINKER=ld.lld clang++ -fuse-ld="$(command -v packld)" ...` on Linux).

On Windows, packld filters the routine `link.exe` message about creating a matching `.lib` and `.exp` pair. Both files are still generated. MSVC warnings and errors remain visible. For non-UTF-8 diagnostics on standard output, packld tries the system OEM code page and forwards the original bytes if decoding fails. The console code page stays unchanged.

## Static data and archives

packld accepts both ordinary COFF objects and COFF BigObj, including members of static libraries. BigObj keeps its 32-bit section numbers and 20-byte symbols. Short import-library members and BigObj inputs with additional metadata pass through unchanged.

With `PACKLD_DATA=auto`, ordinary read-only sections in one ELF or COFF object can share the 128 KiB minimum. Each section must be at least 16 KiB, or 64 KiB on AArch64 ELF to match the page alignment. A section must save more than 4 KiB and the accepted records together must cover the estimated decoder cost. Each archive member has its own budget. Writable sections and explicitly marked `.packld` sections retain the per-section minimum.

For MSVC-style executable links with image packing (the default), Stage A applies the 128 KiB minimum to each section. This leaves smaller tables together for Stage B to compress in eligible ranges of the linked image. DLLs and `PACKLD_CODE=off` retain the shared budget.

Set `PACKLD_MIN_BYTES` to enforce a per-section threshold, including when setting it to `131072`. Use `PACKLD_DATA=marked` to select only `.packld` and `.packld.*` sections.

By default, packld samples up to eight tiles of read-only data without relocations when the section length is a multiple of four. Repeated bytes in consecutive differences trigger a second encoding. In each complete 1 KiB tile it takes consecutive little-endian 32-bit differences and groups their bytes into four columns. The predictor resets at each tile and any partial tile stays in its original order. Only blocks of at least 4 KiB are tested. The transformed block must beat both the ordinary encoding and the raw bytes after alignment. Set `PACKLD_SHUFFLE=0` to skip these trials.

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

Set `PACKLD_TRACE=1` to see selected data sections (`assets`), their original relocation count (`fixups`), changed members (`members`), the pre-link byte counts (`raw` and `packed`), bytes saved by the data transform inside accepted blocks (`shuffle_saved`), and time spent before the native link (`prelink_ms`). These counts include prepared archive members even if the native linker never extracts them. Cached builds may skip linking. Set `PACKLD_CODE=off` to [measure pre-link data compression](benchmarks/README.md#pre-link-data-and-archive-costs) in isolation.

## How code compression works

With the default `PACKLD_CODE=auto`, the driver processes eligible images after a successful native link in the same invocation. Executables use a freestanding, zero-relocation PIC unpacker stub. PLZ uses independent blocks with up to 1 MiB of history. For parallel startup, the encoder chooses 256 KiB, 512 KiB or 1 MiB blocks based on section length and the expected worker count. It aims to leave at least two blocks per worker where the section size permits.

Both `PACKLD_BCJ=auto` and `PACKLD_BCJ=on` try a block-local filter on every code block, including single-threaded images. It converts x86-64 relative calls, near jumps, conditional jumps and common RIP-relative references, or AArch64 `B`, `BL` and `ADRP` operands, to block-relative targets. The driver compares filtered and ordinary compression after alignment. Ties favor the unfiltered block. `PACKLD_BCJ=off` skips the filter. The trace reports the selected block count in `bcj_blocks` and the padded bytes saved over unfiltered storage in `bcj_saved`. Only `code_saved` includes the final image layout and stub costs.

Identical code folding follows the native linker's settings. packld does not change `/OPT:ICF` or `--icf` options.

- On **Windows x86-64 and ARM64** (MSVC and GNU), packld reserves zero-filled space at the original addresses of packed code and data. It keeps pages containing loader tables, the IAT, TLS storage and loader-written fields native. A late table can divide `.rdata` into several sections with separate native prefixes. For x86-64 exception tables, packld predicts each function start from the preceding aligned end, and stores the length and the change in unwind address. Repeated relocation strides share one run count. The stub in `.pkstub` (`RX`) reads the section descriptors and compressed blocks in `.pkdata` (`R`), using `.pkmeta` (`RW`) for imports and initialization state. It restores the sections, replays base relocations and seals code `RX` and read-only data `R` before the first user TLS callback. Initialized `.data` remains writable.
- On **Linux x86-64 and AArch64** (glibc and musl, PIE and non-PIE), packld keeps the pages needed for loader metadata and REL, RELA, RELR and PLT relocation writes, including writes that cross a page boundary. Entry-driven images can pack both the executable load and a separate read-only load containing constants and unwind records. When GNU ld places an ABI note at the end of the read-only load, packld preserves its page in a separate mapping. The executable load ends at the last file-backed page. A separate non-executable load reserves the rest of its address range, and the expanded program headers have a read-only mapping above the original image. The stub decodes directly from the file mapping into private `RW` pages and moves them into place with `mremap`. If a fixed move fails, it copies the restored bytes to a fresh mapping at the original address. The stub seals read-only data `R`, flushes the instruction cache on AArch64 and seals code `RX` before transferring control to the original entry point.

The ELF loader can run preinitializers before reaching the entry point. Data and code compression can run together when the sole dynamic preinitializer is packld's own. The driver uses the two link-time address differences in `.packld.early` to locate the initializer and decoder even in stripped executables, and keeps both input code sections native. Additional callbacks, unresolved code boundaries, defined dynamic IFUNCs, `IRELATIVE` relocations or unrecognized dynamic relocation formats disable image compression. Pre-link data compression remains available.

Shared library code compression requires the Native AOT SDK's library startup objects. On Windows the DLL uses the single-threaded PE startup path. On Linux the library retains a zero entry point. A linked `DT_INIT` function restores code before calling the CRT initializer. For AotAnywhere's Zig links without `DT_INIT`, packld verifies that its initializer is the first entry of `DT_INIT_ARRAY`. Libraries with a custom initializer or an unrecognized startup layout keep their native code.

packld keeps the native image if it cannot save at least 4 KiB after stub and alignment costs. PE images with Control Flow Guard (`GUARD_CF`), Authenticode signatures, CLR/.NET headers or overlays also keep their native code.

### Startup cost

Restoring compressed code before the application runs means a smaller file can still start more slowly from a warm file cache, because the native loader only needs to bring in pages the application touches.

On Windows the entry thread shares code, data and unwind blocks with up to seven helper threads. The driver allows one job per full MiB of code and data to be restored, with a minimum of one. A single-job executable carries a smaller stub that omits thread management. The startup code also respects the process affinity mask. Each worker builds its PLZ tables on the stack. If a thread cannot start, the other threads finish the queue. After the helpers exit, the entry thread reconstructs the exception table, replays relocations and sets final page protections.

On the MSVC path, Stage A keeps its records in `.pkld` and reserves page-aligned output in `.bss$pkd`. Both LINK and lld-link fold this storage into the zero-filled tail of `.data`, keeping `.rdata` close to `.text` for RIP-relative branch filtering. GNU ld retains separate `.pkldb` storage.

A parallel MSVC executable can also restore Stage A records on the same workers. Workers claim individual blocks, so a single large record can run in parallel. The driver checks that all linked records are free of data fixups and occupy consecutive, disjoint pages at the end of `.data`, beyond the file-backed bytes. The entry thread seals each contiguous run of read-only pages in one call. The trace reports the record count as `parallel_assets`. In all other cases the usual data initializer handles the entire stream.

After eager restoration, the Windows stub calls `VirtualUnlock` on consumed source pages to trim the working set. The import directory and lookup tables start on a separate page. The compressed bytes remain mapped and can be paged back in.

DLLs and images with TLS callbacks or exports use a single job. This keeps thread creation and waits out of loader callbacks. ELF startup remains single-threaded. Set `PACKLD_DECODE_JOBS=1` **when linking** to disable startup parallelism. The trace shows the image's job limit as `decode_jobs`. Changing `PACKLD_JOBS` only affects the build.

If a linker order file or profile places frequently used functions first, set `PACKLD_CODE_PREFIX` to keep those bytes file-backed. For example, `PACKLD_CODE_PREFIX=8388608` keeps the first 8 MiB of PE `.text` or the executable ELF load segment native. The boundary rounds up to page alignment and respects any larger prefix required by the loader. The trace reports the actual `code_prefix` for the executable region. `code_raw` and `code_packed` count the input and block stream bytes across all restored regions. Larger prefixes generally trade file size for fewer private pages. Measure startup and working set on your application before selecting a prefix.

## Configuration

[Adaptive PLZ](src/codec/plz.md) is the only algorithm for static data and code. You can leave `PACKLD_ALGORITHM` unset or set it to `plz`. Debug sections are left to the native linker; pass standard linker flags such as `-Wl,--compress-debug-sections=zstd` or `-Wl,--compress-debug-sections=zlib` directly if you want compressed DWARF.

PLZ starts with a lazy parse, then refines match choices with a forward search using the actual recent offsets and literal context of each path. The encoder reuses match candidates across passes and stops when the encoded size stabilizes. It also samples data for correlated changes before trying delta shuffle and separates x86-64 code into instruction, normalized target and displacement streams.

For independent blocks, PLZ can spend up to 0.5% over the smallest eight-byte-aligned stream to reduce decode time. It estimates work from sequence counts, table setup and literal mode. The decisions use integer counts and are independent of worker scheduling.

With `PACKLD_TRACE=1`, both stages report `finder_ms`, `initial_parse_ms`, `reparse_ms`, `rans_emit_ms`, `bcj_trial_ms` and `shuffle_trial_ms`. These times include nested work and concurrent workers, so they can overlap. Use `prelink_ms` and `image_ms` for elapsed time.

Compression settings apply at link time. Cargo can reuse an existing binary when only `PACKLD_*` variables change. Use a fresh target directory for each configuration when comparing builds.

PLZ v5 chooses staged literal models (`DIRECT`, `DELTA`, `POSITION`, `PREVIOUS`) per block and decodes four literals at a time using independent integer operations on x86-64 and NEON on AArch64. Four recent distances and two-byte matches help compress short repeated sequences. Uniform blocks use a two-byte repeat. The encoder counts table overhead and padding and keeps raw blocks when compression saves no space.

Each executable carries the unified PLZ decoder, which builds its 14.25 KiB tables on the stack and supports all modes including residual prediction and phrase dictionaries.

| Variable | Default | Meaning |
| --- | --- | --- |
| `PACKLD_REAL_LINKER` | Automatic | Native linker or compiler driver executable |
| `PACKLD_FLAVOR` | `auto` | `auto`, `cc`, `ld`, or `msvc` |
| `PACKLD_ALGORITHM` | `plz` | Accepts only `plz` |
| `PACKLD_JOBS` | CPUs (capped at 8) | Link-time worker threads (`1..=256`) |
| `PACKLD_DECODE_JOBS` | `auto` | Windows restoration limit including the entry thread (`auto` or `1..=8`) |
| `PACKLD_BCJ` | `auto` | Try the filter on all eligible code (`auto` or `on`), or skip it (`off`) |
| `PACKLD_SHUFFLE` | `1` | Try 32-bit delta encoding and byte shuffle on eligible read-only data |
| `PACKLD_CODE_PREFIX` | `0` | Minimum native prefix in bytes for executable code |
| `PACKLD_CODE` | `auto` | `auto` or `off` for executable code compression |
| `PACKLD_DATA` | `auto` | `auto`, `marked`, or `off` for pre-link data compression |
| `PACKLD_MIN_BYTES` | Unset | Use the automatic 128 KiB budget, or set a per-section minimum of at least 4096 bytes |
| `PACKLD_DETERMINISTIC` | `1` | Reproducible PE timestamps, non-incremental linking, and stable PDB staging. Zig MinGW links use the existing `SOURCE_DATE_EPOCH` or zero. |
| `PACKLD_TRACE` | `0` | Print pre-link and image compression diagnostics to stderr |
| `PACKLD_DISABLE` | `0` | Bypass all transformations |
| `PACKLD_CLANG` | `clang` | Clang executable used when building packld from source |

At link time, packld uses a private Rayon work-stealing pool for input files, archive members, sections, blocks and independent compression trials. The pool starts on demand. Set `PACKLD_JOBS=1` for serial compression or lower the worker count to limit peak memory. This setting does not control the application's startup threads.

## Verification and self-hosting bootstrap

```sh
cargo fmt --all -- --check
cargo clippy --locked --all-targets --offline -- -D warnings
cargo test --locked --offline plz
cargo test --locked --offline --test code
cargo test --locked --offline pe
cargo test --locked --offline elf
cargo test --locked --offline blocks
python tools/bootstrap.py --offline --static-crt
```

`tools/bootstrap.py` builds Stage 0 natively, links Stage 1 with Stage 0 using one worker, then links Stage 2 with Stage 1 using eight workers. Only the final binary's linker changes between stages, so Cargo can reuse the same compiled dependencies. The script checks for writable executable sections or segments, compares the full SHA-256 digests and uses Stage 2 to link and run both a pure-code and an embedded-data program.

See the [application size and startup measurements](benchmarks/README.md#forward-plz-on-windows-and-linux) for Windows and Linux comparisons against the previous driver, including link time and memory use.

See the [historical lazy-code results](benchmarks/README.md#demand-paged-plz-v5-on-windows-x86-64) for prior demand-paged measurements. The [benchmark guide](benchmarks/README.md#reproduce) also covers native linking and UPX.

## License

Choose either the [MIT license](LICENSE-MIT) or the [Apache License 2.0](LICENSE-APACHE).
[Third-party notices](THIRD_PARTY_NOTICES.txt) cover the Rust dependencies.
