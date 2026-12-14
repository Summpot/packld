# Benchmarks

## Winc startup on Windows x86-64

![Distribution of Winc launch times to the first frame for native MSVC, packld 0.1.2 and packld 0.1.3](results/winc-0.1.3.svg)

With default settings, Winc shrank from 14,853,120 bytes with 0.1.2 to 12,870,656 bytes with 0.1.3. The native executable was 24,582,656 bytes. The table shows the median of the per-round differences in time to the first frame. Negative values mean 0.1.3 was faster.

| File | 0.1.3 vs 0.1.2 | 0.1.3 vs native |
| --- | ---: | ---: |
| `large.rs` | −24.24 ms | +4.09 ms |
| `huge.txt` | −22.17 ms | +4.43 ms |
| `huge.rs` | −17.62 ms | +7.04 ms |

We linked [Winc 0.3.539](https://github.com/DEEIX-AI/Winc/tree/8cfebe143582751df39967cfc8b7a9c9e2653ba9) from identical inputs with MSVC 14.52, static CRT, fat LTO and one codegen unit. Disabling both data and code compression produced byte-identical executables with both drivers. The default Zstd level changed from 3 to 9. The measurements also include 0.1.3 at level 3 and both versions using misa77 at level 1.

The release comparison used Winc's `WINC_BENCH=startup` mode on an AMD Ryzen 7 9700X with a separate Windows desktop and an isolated profile. We kept the file cache warm, waited 200 ms between processes and discarded two warmups per build and file. Each of the six builds ran 60 times per file, ten times in each launch position. All 1,080 timed launches are included. The entry marker follows command-line parsing. The first frame is the first presentation with file content. Winc's 200 ms budget applies to the median time to that frame.

The [measurements](results/winc-0.1.3.json) include executable sizes, SHA-256 hashes and one array per build and sample in round order. The `columns` field defines each row. Compare builds within a single experiment and file.

- `release` uses the Windows x86-64 drivers from the 0.1.2 release and the 0.1.3 CI build. The `release_drivers` field records the exact commits and driver hashes. The Clang version used to build packld's runtime can affect the linked application's bytes.
- `parallel` covers 576 separate launches of `large.rs`. It compares a development build that already used parallel decoding with local builds of the new code. The prototype is distinct from 0.1.2.

To regenerate the figure or explore all combinations offline, run the following commands with Python 3.10 or later. The SVG command also prints the median of the per-round differences from native. The figure uses Winc's upper middle observation for the median and the nearest rank for P95. The interactive view reports the ordinary median of the paired differences, with conservative 95% intervals from a two-sided sign test. The intervals assume independent rounds and describe this machine with a warm file cache.

```sh
python benchmarks/winc.py --output winc.html
python benchmarks/winc.py --output benchmarks/results/winc-0.1.3.svg
python benchmarks/winc.py --view "Zstd level 3" --phase "Launch to entry" --output entry.svg
```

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
