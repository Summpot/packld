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
python benchmarks/bench.py --case both --jobs 8 --builds 7 --starts 40 --output probes.json
```

The probe benchmark compares native linking, adaptive PLZ and UPX. UPX uses its default level unless you set `--upx-level`. PLZ chooses its encoding per block and has no level option. Use `--input FILE` to replace the catalog or `--compare-jobs` to check single-worker output against the selected worker count.

## Workloads

- **plain**: Compiles `benchmarks/probe.rs` (pure code, no large static array) with `rustc -Copt-level=2 -Ccodegen-units=1 -Cstrip=symbols`.
- **assets**: Compiles `benchmarks/probe.rs` with an 8 MiB generated JSON Lines static array in `.packld`.

## Codec comparison

Run from the repository root with the locked Cargo dependencies cached. The comparison builds packld in a separate temporary target directory. On Windows it uses the static CRT for packld itself. Each packld variant uses the same dependencies and a fresh final link. UPX processes the corresponding native executable. The optional `--input FILE` adds a fourth workload alongside the generated catalog.

```sh
python benchmarks/compare.py --starts 80 120 --output comparison.json
```

The comparison includes native linking, adaptive PLZ, default UPX and UPX `--best --lzma`. It checks UPX's output with `upx -t`, runs every driver on the same Rust fixture and verifies identical SHA-256 hashes for the linked fixture. Every timed launch must produce the same output as native and exit successfully.

If UPX returns `NotCompressibleException`, both benchmark scripts record that method under `unavailable` for the affected workload. The remaining variants continue with balanced launch positions. Other UPX errors stop the run.

Pass `--baseline PATH` to link the same inputs with a second driver using `PACKLD_ALGORITHM=plz`, labeled `baseline-plz`. Each `self` build contains the current program. Only the linker and the decoder it supplies change. The optional `--pair-starts` adds separate matched rounds of `plz` and `baseline-plz` on the same packld and catalog executables.

```sh
python benchmarks/compare.py --baseline path/to/previous/packld --input sources.bin --starts 100 140 --pair-starts 240 240 --output comparison.json
```

Size is the complete file divided by the corresponding native file. The `metrics` fields separate compressed data and code from the final file size. The code region can include a data decoder, so its input length can vary by driver. Timing starts before process creation and ends when the parent reads the first flushed line. The probes finish hashing their data after that line. The driver prints `--packld-version`. Startup includes process creation and file-cache effects. These warm-cache measurements do not predict a cold launch or GUI time to first frame.

Each session starts with three untimed launches per variant. A complete group of rounds places each variant in every launch position once. With all variants available, use multiples of four rounds for the default comparison and five with `--baseline`. The JSON records each order and every observation in microseconds. P50 is the ordinary median and P95 uses the nearest rank across all sessions.

## Demand-paged PLZ v5 on Windows x86-64

The [matched lazy-code measurements](results/plz-v5-lazy-windows-x86_64.json) use the same release inputs with fat LTO, one codegen unit and the static MSVC CRT. Startup covers process creation through the first line of `packld.exe --packld-version`. Each variant has ten warmups and 120 balanced rounds.

| Build | File bytes | Overhead over eager | Warm P50 | Warm P95 |
| --- | ---: | ---: | ---: | ---: |
| Native | 1,576,448 | | 9.68 ms | 14.79 ms |
| Eager | 550,400 | | 15.47 ms | 21.71 ms |
| On demand, 32 KiB dictionary | 576,000 | 25,600 B | 13.23 ms | 18.28 ms |
| On demand, 64 KiB dictionary | 569,856 | 19,456 B | 13.12 ms | 19.20 ms |
| Prefetch, 64 KiB dictionary | 569,856 | 19,456 B | 13.40 ms | 19.49 ms |

The shared model occupied 2,380 bytes. All 36 chunks used it. The 64 KiB dictionary occupied 28,728 bytes including its record header and padding. It saved 6,144 bytes in the final executable compared with the 32 KiB dictionary. The linker also compares each trained layout with a layout using only entry history.

With the same inputs, the previous v5 linker produced 550,400 bytes eager and 628,736 bytes on demand. The two eager code streams were byte-identical. Sharing tables, normalizing BCJ positions across chunks and extending match history reduced the on-demand code payload from 489,816 to 430,464 bytes.

In eight separate observations at the first stdout write, on-demand startup had restored 11 chunks including the entry chunk. The other 25 remained `PAGE_NOACCESS`. The shared model and history were read-only. Prefetch had restored all 36 chunks and removed its handler by the time of each observation.

## PLZ v5 on Windows x86-64

The [matched measurements](results/plz-v5-windows-x86_64.json) include input and output hashes, table overhead, decoder samples, self-link checks and warm launches. These block sizes include the complete models and exclude the enclosing record header and alignment padding.

| Input | Input bytes | PLZ v4 | High 3 bits | High 4 bits | Adaptive 8 | Adaptive 16 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| `driver.text.bcj` | 1,048,576 | 390,821 | 377,620 | 377,079 | 371,745 | 370,888 |
| `plain.text.bcj` | 81,510 | 40,521 | 39,592 | 39,551 | 38,896 | 38,703 |
| `driver.rdata` | 669,254 | 190,587 | 184,083 | 184,083 | 184,489 | 184,083 |

The high-bit variants select an Order-1 row from the preceding output byte. The adaptive variants also compare learned groupings of predecessor bytes. Each variant can select staged literals and optimizes its own parse. Sixteen contexts saved 1,456 bytes across the three inputs compared with eight. Both code blocks used learned groups. Read-only data used four-lane direct literals.

| `plain.exe` build | Native bytes | Phase 2 bytes | PLZ v5 bytes | Phase 2 median launch | PLZ v5 median launch |
| --- | ---: | ---: | ---: | ---: | ---: |
| MSVC, `-Copt-level=2` | 134,656 | 76,288 | 74,240 | 6.39 ms | 6.19 ms |
| Size-tuned LLD | 114,688 | 64,000 | 62,464 | 5.68 ms | 5.95 ms |

Both probe builds retain panic unwinding. The LLD build uses `-Copt-level=s -Clto=fat -Cllvm-args=-inline-threshold=40 -Clink-arg=/merge:.tls=.data -Clink-arg=/debug:none`. Launch times measure 30 warm runs to the first flushed line.

Inline Order-1 introduces a dependency on the previous output byte. In 21 interleaved rounds, median full-decoder throughput for the driver and probe code was 422 and 310 MiB/s with v5, compared with 636 and 604 MiB/s for the compacted v4 runtime. For read-only data the respective rates were 746 and 843 MiB/s. Measurements include table construction and exclude inverse BCJ.

## Historical comparisons

The following measurements refer to the builds recorded in the linked result files. Their decoder sizes and available algorithms vary by version.

### Demand-paged PLZ v4 on Windows 11 x86-64

These builds use the same release sources, fat LTO, one codegen unit and the static CRT. Each timed round launches all four drivers in randomized order with `--packld-version`. Timing ends at the first line of stdout. The [measurements](results/plz-lazy-code-windows-x86_64.json) include 120 warm samples per driver, section sizes, protections, hashes and separate page observations.

| Driver | File bytes | Warm P50 | Warm P95 |
| --- | ---: | ---: | ---: |
| Native | 2,304,000 | 10.66 ms | 17.23 ms |
| PLZ eager | 800,256 | 15.02 ms | 22.73 ms |
| PLZ on demand | 878,592 | 13.45 ms | 21.14 ms |
| PLZ with prefetch | 878,592 | 13.44 ms | 20.76 ms |

In eight separate launches per lazy mode, a full stdout pipe held the process at the version write. On demand, the entry chunk and 12 faulted chunks were executable. The other 34 stayed inaccessible. With prefetch, the handler restored 10–12 chunks and the background thread completed the remainder after the entry chunk. All 47 were executable and the handler was unregistered by the 75 ms observation. The worker could continue while stdout was blocked.

Both lazy modes added 78,336 bytes to the eager image. The 400-byte index is part of that increase. The lazy driver reproduced its own SHA-256 with one link worker after the native driver built it with eight. All four drivers also produced identical fixture binaries for each of the eager and on-demand settings.

### PLZ v4 on Windows 11 x86-64

The [v4 measurements](results/plz-v4-windows-x86_64.json) include the compiler flags, PE section sizes and permissions, file hashes, decoder timings and warm launches. The driver uses the static CRT. The probe builds retain panic unwinding.

| Build | Native bytes | PLZ v4 bytes | Median warm launch |
| --- | ---: | ---: | ---: |
| packld, release with fat LTO | 2,237,952 | 778,240 | 15.70 ms |
| packld, thin LTO, 1 codegen unit, opt-level 3 | 2,590,208 | 901,632 | — |
| packld, thin LTO, 1 codegen unit, opt-level s | 2,207,232 | 786,432 | 17.27 ms |
| Probe, MSVC, opt-level 2 | — | 76,288 | 6.41 ms |
| Probe, LLD, fat LTO, opt-level s | 118,272 | 65,536 | 7.59 ms |
| Probe, LLD, fat LTO, additional size flags | 114,688 | 64,000 | 7.82 ms |

The last row adds `-Cllvm-args=-inline-threshold=40 -Clink-arg=/merge:.tls=.data -Clink-arg=/debug:none` to the preceding build. The compact x86-64 PE stub occupies 2,240 bytes including its decoder and configuration, or 2,560 bytes with file alignment. The release driver in that experiment used a 10,128-byte stub.

On identical BCJ-filtered code, full decoder throughput rose from 1,135 to 1,355 MiB/s for the first MiB of packld and from 1,055 to 1,292 MiB/s for the probe. The compact decoder omits checkpoints and decoded the probe at 522 MiB/s versus 1,013 MiB/s for v3 direct. These medians include table construction and exclude inverse BCJ. Across 60 warm launches per build, the release driver went from 17.37 ms with v3 to 15.70 ms with v4. The LLD probe with standard size flags went from 7.50 to 7.59 ms.

### PLZ v3 on Windows 11 x86-64

The table gives file size relative to native and warm startup P50 in milliseconds. Each cell covers 240 launches in sessions of 100 and 140 rounds on an Intel Core Ultra 9 285H with rustc 1.100.1, MSVC 14.52.37025, Clang 23.1.3 and UPX 5.3.1. The [raw measurements](results/plz-adaptive-windows-x86_64.json) include P95, hashes, decoder sizes, launch orders, 9,600 observations and 1,920 additional paired launches.

| Algorithm | Small program | packld | 8 MiB JSON Lines | Embedded sources |
| --- | ---: | ---: | ---: | ---: |
| Native | 134,656 B / 10.36 | 2,568,192 B / 17.31 | 8,523,264 B / 11.82 | 459,776 B / 10.32 |
| Adaptive PLZ | 70.72% / 10.62 | 46.45% / 20.05 | 4.16% / 17.50 | 37.31% / 10.99 |
| Zstd 9 | 95.44% / 10.45 | 51.02% / 20.27 | 8.12% / 18.34 | 50.00% / 11.10 |
| Zstd 22 | 93.16% / 10.31 | 48.72% / 20.87 | 7.23% / 18.66 | 47.66% / 11.27 |
| misa77 Light 1 | 85.93% / 10.47 | 66.43% / 19.60 | 22.54% / 17.18 | 53.45% / 10.68 |
| misa77 Light 5 | 78.71% / 10.31 | 58.39% / 18.53 | 18.19% / 17.13 | 44.77% / 10.87 |
| UPX default | 47.91% / 11.34 | 35.05% / 31.25 | 14.34% / 22.55 | 31.40% / 12.28 |
| UPX LZMA | 45.63% / 13.42 | 30.38% / 62.71 | 4.28% / 39.17 | 28.73% / 17.22 |
| PLZ v2 default | 72.24% / 10.68 | 48.27% / 21.39 | 6.67% / 17.52 | 38.75% / 11.13 |
| PLZ v2 highest | 71.10% / 10.43 | 47.15% / 20.40 | 6.31% / 17.90 | 37.75% / 11.23 |

Adaptive PLZ produced the smallest executable for the JSON Lines workload. Its 354,304 bytes included a 256,024-byte data record. The UPX LZMA file was 365,056 bytes. Both UPX variants produced smaller files than PLZ on the other three workloads. PLZ started earlier than both UPX variants on all four by median time.

The table below compares PLZ with the same inputs linked by the previous driver. Savings include PE alignment and decoder overhead. The final column is the median of within-round startup differences in milliseconds (adaptive minus previous highest level) and a two-sided sign-test 95% interval from [winc.py](winc.py). Negative differences favor adaptive PLZ. The interval assumes independent rounds.

| Workload | Previous highest, bytes | Adaptive, bytes | Saved | Paired difference, ms |
| --- | ---: | ---: | ---: | ---: |
| Small program | 95,744 | 95,232 | 0.53% | +0.21 [-0.12, +0.48] |
| packld | 1,210,880 | 1,192,960 | 1.48% | -0.003 [-0.75, +0.52] |
| 8 MiB JSON Lines | 537,600 | 354,304 | 34.10% | -0.73 [-1.13, -0.06] |
| Embedded sources | 173,568 | 171,520 | 1.18% | -0.42 [-0.60, -0.05] |

Each additional paired comparison used two sessions of 240 rounds on the same executable hashes. Each variant started first once per pair of rounds.

| Workload | Previous default P50 | Adaptive P50 | Paired difference and 95% interval, ms |
| --- | ---: | ---: | ---: |
| packld | 19.53 ms | 19.15 ms | -0.23 [-0.65, +0.19] |
| 8 MiB JSON Lines | 18.34 ms | 18.26 ms | -0.04 [-0.33, +0.24] |

The JSON Lines probe also has 15 separate timed builds per variant with eight link workers. Median end-to-end rustc time was 528.6 ms for adaptive PLZ, 449.5 ms for the previous default, 757.9 ms for the previous highest level, 435.3 ms for Zstd 9 and 401.7 ms for misa77 Light 1. Each one-worker build produced the same hash as its eight-worker counterpart.

The [v2 measurements](results/plz-v2-windows-x86_64.json) and [v1 measurements](results/plz-windows-x86_64.json) include earlier builds. Compare rows within a single measurement file to keep the linked inputs matched.

The earlier PLZ builds had the following Windows x86-64 decoder and stub sizes before file alignment.

| Format | Decoder bytes | Complete stub bytes |
| --- | ---: | ---: |
| PLZ v3 direct | 1,644 | 4,048 |
| PLZ v3 full | 1,992 | 4,384 |
| PLZ v2 | 1,952 | 4,352 |
| PLZ v1 | 2,013 | 4,416 |

The cross-compiled AArch64 v3 decoders occupied 1,484 bytes for direct blocks and 1,752 bytes for the full format on both Windows and Linux. Launch timings apply only to Windows x86-64.

### Source input

To reproduce the optional source input, run this Python snippet at the repository root and pass `--input sources.bin` to the comparison. It concatenates the 39 source files in path order with their original line endings.

```python
from pathlib import Path
import subprocess

rev = "46ff7361f735a2a7956c9a0b5c476693021d6d87"
files = subprocess.check_output(
    ["git", "ls-tree", "-r", "--name-only", rev, "--", "src", "runtime", "build.rs"],
    text=True,
).splitlines()
Path("sources.bin").write_bytes(b"".join(
    subprocess.check_output(["git", "show", f"{rev}:{path}"])
    for path in sorted(files) if path.endswith((".rs", ".c", ".h"))
))
```

## Decoder sizes

Pass the release build directory containing `ranges.rs` and `x86_64-windows-plz-dec.o`. The optional source directory must contain the generated headers from the [UPX 5.3.1 source release](https://github.com/upx/upx/releases/tag/v5.3.1).

```sh
python benchmarks/decoder_size.py path/to/out --upx-source path/to/upx-5.3.1-src
```

The release build with Clang 23.1.3 stores 97,078 bytes in `runtime.bin` across all four targets, including the pre-link runtime objects.

| Windows x86-64 | Decoder bytes | Complete code stub bytes |
| --- | ---: | ---: |
| PLZ single-worker | 1,952 | 2,688 |
| PLZ eager | 3,054 | 5,004 |
| PLZ lazy | 3,135 | 6,316 |
| UPX NRV2B | 227 | — |
| UPX NRV2E | 266 | — |
| UPX LZMA | 2,673 | — |

The trace reports `plz_direct=1` when a single-worker eager PE image uses the compact decoder. All other packed images use the full decoder. Stage A data records can use a separate full decoder.

For packld the decoder column counts live code and read-only constants in the decoder object after section garbage collection. The full code stub includes startup support and internal alignment, before PE file alignment. For UPX the decoder column sums the [method-specific PE sections](https://github.com/upx/upx/blob/v5.3.1/src/p_w64pe_amd64.cpp#L100-L110). These counts exclude the rest of the UPX loader. The optional ELF output gives individual method sizes from the [folded ELF stub](https://github.com/upx/upx/blob/v5.3.1/src/p_lx_elf.cpp#L1833-L1847). An ELF image can use several methods.

## Historical probe results (Windows 11 x86_64, rustc 1.100.0, UPX 5.3.1)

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
