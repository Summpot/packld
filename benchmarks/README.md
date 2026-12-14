# Benchmarks

## Reproduce

Use Python 3.10+, a release build of `packld`, and `upx` on `PATH` (or `--upx`).

```sh
cargo build --locked --offline --release
python benchmarks/bench.py --case both --jobs 8 --builds 7 --starts 31 --output benchmarks/results/windows-x86_64.json
```

## Workloads

- **plain**: Compiles `benchmarks/probe.rs` (pure code, no large static array) with `rustc -Copt-level=2 -Ccodegen-units=1 -Cstrip=symbols`.
- **assets**: Compiles `benchmarks/probe.rs` with an 8 MiB generated JSON Lines static array in `.packld`.

## Measured results (Windows 11 x86_64, rustc 1.100.0, UPX 5.3.1)

| Workload | Variant | Size (bytes) | % Native | Build P50 | Start P50 |
| --- | --- | ---: | ---: | ---: | ---: |
| `plain` | `native` | 134,656 | 100.00% | 311.85 ms | 6.72 ms |
| `plain` | `packld zstd 3` | 130,048 | 96.58% | 289.59 ms | 7.19 ms |
| `plain` | `packld misa77 1` | 113,664 | 84.41% | 290.53 ms | 7.27 ms |
| `plain` | `upx 6` | 66,560 | 49.43% | 285.94 ms | 8.26 ms |
| `assets` (8 MiB) | `native` | 8,523,264 | 100.00% | 349.70 ms | 8.10 ms |
| `assets` (8 MiB) | `packld zstd 3` | 736,768 | 8.64% | 361.45 ms | 13.52 ms |
| `assets` (8 MiB) | `packld misa77 1` | 1,917,952 | 22.50% | 362.90 ms | 12.61 ms |
| `assets` (8 MiB) | `upx 6` | 1,440,768 | 16.90% | 868.11 ms | 20.96 ms |

For larger pure-code executables where the ~36 KiB Zstandard stub is amortized (such as `packld.exe` itself), Zstandard achieves substantially higher compression (`2,230,272` bytes -> `1,191,424` bytes, `53.42%` of native).

## Pre-link data and archive costs

Use Python 3.10+, Clang and LLVM's archive tools. On Windows the benchmark uses the MSVC libraries. The optional `--baseline` argument accepts another packld executable.

```sh
python benchmarks/prelink.py --packld path/to/packld --baseline path/to/reference --mib 64 --jobs 8 --rounds 7 --output prelink.json
```

The benchmark reuses identical objects, disables image and DWARF compression, warms up each driver once and alternates their order. It runs each result and checks repeated SHA-256 digests. Times are medians in milliseconds. `prelink_ms` ends before the native linker starts. `link_ms` includes the native linker and driver cleanup. On Windows, `peak_mib` measures only the packld process's peak working set.

| Workload | Input | What it measures |
| --- | --- | --- |
| `unchanged` | A large, unreferenced archive member and a small function | Scanning without a rewrite |
| `one_member` | The same members plus a 2 MiB catalog | Staging one compressed member and relocating the index |
| `small_tables` | Eight separate constant arrays in one object | Automatic selection of subthreshold tables |

The [Windows x86-64 measurements](results/windows-x86_64-prelink.json) use Clang 23.1.3, eight workers and seven timed links per driver. The JSON includes the SHA-256 digests of both drivers and each output.

| Workload | Pre-link time | Complete link | Driver peak | Output bytes |
| --- | ---: | ---: | ---: | ---: |
| `unchanged` | 8.32 ms | 97.70 ms | 13.74 MiB | 108,544 |
| `one_member` | 49.30 ms | 190.44 ms | 14.01 MiB | 143,872 |
| `small_tables` | 14.09 ms | 126.73 ms | 14.09 MiB | 146,432 |
