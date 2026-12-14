# packld

packld is a Rust linker driver for Linux and Windows that compresses embedded data, ELF DWARF debug sections, and executable machine code during a standard link. Configure it as a Cargo `linker` or pass it via `-fuse-ld=packld` from C or C++. The output is an ordinary ELF or PE executable or shared library with no Cargo subcommand or post-link hook.

| Stage | Scope | Mechanism | Runtime W^X |
| --- | --- | --- | --- |
| Pre-link (Stage A) | Large `.rodata`, `.rdata`, `.data`, `.packld*`, and ELF `.debug_*` | Parallel fixed-block Zstandard or misa77 Light compression on objects and static archives; `SHF_COMPRESSED` for DWARF | Restores data to non-executable pages and seals read-only ranges (`mprotect(PROT_READ)` / `VirtualProtect(PAGE_READONLY)`) |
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

On Windows, a COFF `.rdata` section can contain several tables interleaved with pointers. packld compresses spans of at least 4 KiB between aligned, non-overlapping absolute 64-bit relocations. The spans must meet the section threshold in total. Pointer words and shorter gaps stay uncompressed, with a combined limit of 64 KiB. The native linker resolves the pointers. Unsupported relocations and unresolved MinGW imports leave the section unchanged.

Rust GUI executables using `/SUBSYSTEM:WINDOWS` with `/ENTRY:mainCRTStartup` run the normal C runtime initializer. Custom entry points disable automatic data compression.

For ordinary archives of 8 MiB or more, packld checks member and section headers before reading candidate bodies. When a member changes, packld updates the archive indexes and streams unchanged ranges into a private staging file. The original archive and its symbol order stay intact.

Set `PACKLD_TRACE=1` to see selected data sections (`assets`), changed members (`members`), the combined data and DWARF byte counts (`raw` and `packed`), and time spent before the native link (`prelink_ms`). Cached builds may skip linking. Set `PACKLD_CODE=off` to [measure pre-link data compression](benchmarks/README.md#pre-link-data-and-archive-costs) in isolation.

## How code compression works

When `PACKLD_CODE=auto` (default), after the native linker produces an executable, packld compresses the executable code section in parallel 256 KiB blocks and attaches a freestanding, zero-relocation PIC unpacker stub:

- **PE (Windows x86-64 and ARM64, MSVC and GNU)**: Zeros `.text` on disk (`SizeOfRawData = 0`, `PointerToRawData = 0`, `READ | WRITE`), moves `.text` base relocations into a compact RVA list replayed after decompression, appends `.pkstub` (`READ | EXECUTE`), `.pkdata` (`READ`), and `.pkmeta` (`READ | WRITE`), and preserves original imports, IAT directory, resources, `.pdata` unwind tables, and TLS callbacks (hooking the first TLS callback idempotently so `.text` is `RX` before any user TLS callback executes).
- **ELF (Linux x86-64 and AArch64, glibc and musl, PIE and non-PIE)**: Replaces the executable `PT_LOAD` payload with the PIC unpacker stub and compressed block stream while preserving `p_memsz`, dynamic linking metadata (`PT_DYNAMIC`, `PT_INTERP`, `PT_TLS`), and `.eh_frame`. On startup, the stub copies itself and the payload to an anonymous mapping, maps the target `PT_LOAD` range `RW` via `MAP_FIXED`, decompresses, flushes the instruction cache on AArch64, seals the target `RX` via `mprotect`, unmaps the temporary payload, and jumps to the original `e_entry` with the original stack and `rtld_fini` preserved.

If the compressed image does not achieve at least 4 KiB net file savings (including stub overhead), or if the image uses Control Flow Guard (`GUARD_CF`), Authenticode signatures, CLR/.NET headers, overlays, or runtime relocations/`IRELATIVE` targeting `.text`, packld leaves the native binary untouched.

ELF executables with a dynamic preinitialization array keep native code. The dynamic loader can run these callbacks before the executable entry point. This includes the initializer for pre-link data records. Data and DWARF compression remain available.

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

`tools/bootstrap.py` builds Stage 0 natively, links Stage 1 with Stage 0 (1 worker), links Stage 2 with Stage 1 (8 workers), verifies zero `RWX` sections, confirms Stage 1 and Stage 2 have identical SHA-256 digests, and links and runs pure-code and embedded-data test programs with Stage 2.

On Windows x86-64 (`--static-crt`, Zstd 3):

- Stage 0 (native): `2,230,272` bytes
- Stage 1 (1 thread) & Stage 2 (8 threads): `1,191,424` bytes (`53.42%` of native, identical SHA-256)

See [benchmarks/README.md](benchmarks/README.md) for measured build times, sizes, and startup latencies compared against native builds and UPX.
