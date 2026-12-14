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

## Cargo and C/C++ usage

Add the target entries to `.cargo/config.toml`:

```toml
[target.x86_64-unknown-linux-gnu]
linker = "packld"

[target.aarch64-unknown-linux-gnu]
linker = "packld"

[target.x86_64-pc-windows-msvc]
linker = "packld"

[target.aarch64-pc-windows-msvc]
linker = "packld"

[target.x86_64-pc-windows-gnu]
linker = "packld"

[target.x86_64-pc-windows-gnullvm]
linker = "packld"

[target.aarch64-pc-windows-gnullvm]
linker = "packld"
```

Run `cargo build --release`, `cargo run`, and `cargo test --workspace` as normal. For C/C++, pass `-fuse-ld=packld` (or `PACKLD_FLAVOR=ld PACKLD_REAL_LINKER=ld.lld clang++ -fuse-ld="$(command -v packld)" ...` on Linux).

On Windows, packld filters the routine `link.exe` message about creating a matching `.lib` and `.exp` pair. Both files are still generated. MSVC warnings and errors remain visible. For non-UTF-8 diagnostics on standard output, packld tries the system OEM code page and forwards the original bytes if decoding fails. The console code page stays unchanged.

## Static data and archives

With `PACKLD_DATA=auto`, ordinary read-only sections in one ELF or COFF object can share the 128 KiB minimum. Each section must be at least 16 KiB, or 64 KiB on AArch64 ELF to match the page alignment. A section must save more than 4 KiB and the accepted records together must cover the estimated decoder cost. Each archive member has its own budget. Writable sections and explicitly marked `.packld` sections retain the per-section minimum.

Set `PACKLD_MIN_BYTES` to enforce a per-section threshold, including when setting it to `131072`. Use `PACKLD_DATA=marked` to select only `.packld` and `.packld.*` sections.

### Tables containing relocations

packld keeps the original section and symbol indices and reserves zero-filled space for the restored table. It moves the original relocations to aligned slots so the native linker and loader resolve the symbols and addends as usual. The compressed stream contains zeros at those field offsets. During initialization, packld decompresses the stream, copies the resolved fields back, adjusts site-relative values for the change in address and seals the table read-only.

| Input | Supported fields in read-only data |
| --- | --- |
| ELF x86-64, RELA | `R_X86_64_64`, `R_X86_64_PC32`, `R_X86_64_PC64` |
| ELF AArch64, RELA | `R_AARCH64_ABS64`, `R_AARCH64_PREL32`, `R_AARCH64_PREL64` |
| COFF x86-64 | `ADDR64`, `ADDR32NB`, `REL32`, `REL32_1` through `REL32_5` |
| COFF ARM64 | `ADDR64`, `ADDR32NB`, `REL32` |

ELF `.rodata` and `.data.rel.ro` tables, including their subsections, can use this layout. The native slots go in `.data.rel.ro.packld`, covered by the linker's normal RELRO mapping when enabled. The restored table lives on separate non-executable pages which the initializer protects with `mprotect(PROT_READ)`. COFF keeps the slots in the data record. For sparse COFF `ADDR64` tables, packld can instead leave pointer words and short gaps in literal blocks of up to 64 KiB total and compress the spans of at least 4 KiB between them.

Each record stores gaps between consecutive fields in one, two or four bytes according to its largest gap. The savings check includes these offsets, the slots and padding. Only non-relocated bytes count toward the section threshold. Overlapping, misaligned or unsupported fields leave that section unchanged. Site-relative fields require a target defined in the same object. Writable tables with relocations, unresolved MinGW imports, ELF weak or TLS targets and externally visible tables in ELF shared objects stay native.

Rust GUI executables using `/SUBSYSTEM:WINDOWS` with `/ENTRY:mainCRTStartup` run the normal C runtime initializer. Custom entry points disable automatic data compression.

For ordinary archives of 8 MiB or more, packld checks member and section headers before reading candidate bodies. When a member changes, packld updates the archive indexes and streams unchanged ranges into a private staging file. The original archive and its symbol order stay intact.

Set `PACKLD_TRACE=1` to see selected data sections (`assets`), their original relocation count (`fixups`), changed members (`members`), the combined data and DWARF byte counts (`raw` and `packed`), and time spent before the native link (`prelink_ms`). These counts include prepared archive members even if the native linker never extracts them. Cached builds may skip linking. Set `PACKLD_CODE=off` to [measure pre-link data compression](benchmarks/README.md#pre-link-data-and-archive-costs) in isolation.

## How code compression works

With the default `PACKLD_CODE=auto`, the driver waits for a successful native link and then processes the output executable in the same invocation. This requires no linker plugin. It compresses eligible machine code in parallel 256 KiB blocks and attaches a freestanding, zero-relocation PIC unpacker stub.

- On **Windows x86-64 and ARM64** (MSVC and GNU), packld reserves zero-filled space for `.text`, moves its base relocations into a compact RVA list, and adds `.pkstub` (`RX`), `.pkdata` (`R`) and `.pkmeta` (`RW`). It preserves imports, the IAT, resources, unwind tables and TLS callbacks. The stub restores the code and replays the relocations before the first user TLS callback runs.
- On **Linux x86-64 and AArch64** (glibc and musl, PIE and non-PIE), packld inspects dynamic REL, RELA, RELR and PLT relocations. It keeps a native prefix through the last page needed for loader metadata or relocation writes, including writes that cross a page boundary. Only the remaining contiguous suffix of the executable `PT_LOAD` is compressed. Virtual addresses and `p_memsz` stay unchanged. On startup the stub restores the suffix on `RW` pages, flushes the instruction cache on AArch64, seals the pages `RX` and transfers control to the original `e_entry`. The trace reports the suffix size as `code_raw` and net file savings as `code_saved`.

The ELF loader can run preinitializers before reaching the entry point. Data and code compression can run together when the sole dynamic preinitializer is packld's own. The driver uses the two link-time address differences in `.packld.early` to locate the initializer and decoder even in stripped executables, and keeps both input code sections native. Additional callbacks, unresolved code boundaries, defined dynamic IFUNCs, `IRELATIVE` relocations or unrecognized dynamic relocation formats disable image compression. Pre-link data and DWARF compression remain available.

packld keeps the native image if it cannot save at least 4 KiB after stub and alignment costs. PE images with Control Flow Guard (`GUARD_CF`), Authenticode signatures, CLR/.NET headers or overlays also keep their native code.

## Configuration

| Variable | Default | Meaning |
| --- | --- | --- |
| `PACKLD_REAL_LINKER` | Automatic | Native linker or compiler driver executable |
| `PACKLD_FLAVOR` | `auto` | `auto`, `cc`, `ld`, or `msvc` |
| `PACKLD_ALGORITHM` | `zstd` | `zstd` or `misa77` |
| `PACKLD_LEVEL` | `3` (Zstd), `1` (misa77) | Zstd `-7..=22`; misa77 Light `1..=5` |
| `PACKLD_JOBS` | CPUs (capped at 8) | Worker threads (`1..=256`) |
| `PACKLD_CODE` | `auto` | `auto` or `off` for executable code compression |
| `PACKLD_DATA` | `auto` | `auto`, `marked`, or `off` for pre-link data compression |
| `PACKLD_MIN_BYTES` | Unset | Use the automatic 128 KiB budget, or set a per-section minimum of at least 4096 bytes |
| `PACKLD_DEBUG` | `auto` | `auto`, `zlib`, `zstd`, or `off` for ELF DWARF compression |
| `PACKLD_DETERMINISTIC` | `1` | Reproducible PE timestamps, non-incremental linking, and stable PDB staging |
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

Example self-hosting results with Zstd level 3 are shown in bytes. Stage 1 and Stage 2 had identical hashes on each platform.

| Target and toolchain | Native | Stage 1 and Stage 2 | Share of native size |
| --- | ---: | ---: | ---: |
| Windows x86-64, Rust 1.100.1, MSVC static CRT | 2,332,672 | 1,249,792 | 53.58% |
| Linux x86-64, Rust 1.99.1, glibc | 2,752,880 | 1,712,472 | 62.21% |

See [benchmarks/README.md](benchmarks/README.md) for measured build times, sizes, and startup latencies compared against native builds and UPX.
