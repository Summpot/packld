"""Measure clean rustc builds and time to first flushed line. Requires Python 3.10+."""

import argparse
import hashlib
import json
import math
import os
from pathlib import Path
import platform
import random
import re
import shutil
import statistics
import subprocess
import tempfile
import threading
import time

HERE = Path(__file__).resolve().parent
EXE = ".exe" if os.name == "nt" else ""


def run(args, env, *, diagnostics=False):
    p = subprocess.run(args, env=env, capture_output=True, timeout=300)
    if p.returncode:
        raise RuntimeError(f"{args[0]} failed ({p.returncode})\n"
                           + (p.stdout + p.stderr).decode(errors="replace"))
    return (p.stderr if diagnostics else p.stdout).decode(errors="replace").strip()


def pack_upx(args, env):
    """An incompressible input has no UPX variant to measure."""
    try:
        run(args, env)
    except RuntimeError as exc:
        if not re.search(r"\bNotCompressibleException\b", str(exc)):
            raise
        return False
    return True


def catalog(path, size):
    """An embedded text catalog with varied keys and repeated records."""
    with path.open("wb") as f:
        i = 0
        while f.tell() < size:
            line = (f'{{"id":{i},"lang":"en","category":"group-{i % 73:02}",'
                    f'"title":"Sample item {i:08}","price":{(i * 97) % 10000},'
                    f'"in_stock":{str(i % 5 != 0).lower()},"path":"/items/{i % 503}/{i}.json"}}\n')
            f.write(line.encode()[:size - f.tell()])
            i += 1


def launch(path, env, *, version=False):
    proc = None
    args = [path, "--packld-version"] if version else [path]
    prefix = b"packld " if version else b"ready "

    def stop_stalled_child():
        if proc is not None and proc.poll() is None:
            proc.kill()

    timer = threading.Timer(30, stop_stalled_child)
    timer.start()
    try:
        start = time.perf_counter_ns()
        with subprocess.Popen(args, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, env=env) as proc:
            ready = proc.stdout.readline()
            elapsed_us = (time.perf_counter_ns() - start) / 1000
            output = ready + proc.stdout.read()
            if proc.wait(timeout=30) != 0 or not ready.startswith(prefix):
                raise RuntimeError(f"{path}: {output.decode(errors='replace')}")
        return elapsed_us, output
    finally:
        timer.cancel()
        timer.join()


def summary(values):
    return {"p50": round(statistics.median(values), 3),
            "p95": round(sorted(values)[math.ceil(len(values) * 0.95) - 1], 3)}


def launch_orders(variants, count, rng):
    """Balance positions over each complete group of launch rounds."""
    for start in range(0, count, len(variants)):
        order = rng.sample(variants, len(variants))
        for i in rng.sample(range(len(order)), min(len(order), count - start)):
            yield order[i:] + order[:i]


def probe_command(case, path):
    cmd = ["rustc", HERE / "probe.rs", "--edition=2024", "-Copt-level=2",
           "-Ccodegen-units=1", "-Cstrip=symbols", "-Cpanic=unwind", "-o", path]
    if case == "assets":
        cmd += ["--cfg", "assets"]
    return cmd


def benchmark(case, opts, root, env):
    root.mkdir()
    data = opts.input or root / "catalog.jsonl"
    if case == "assets" and not opts.input:
        catalog(data, opts.mib * (1 << 20))
    variants = ["native", "plz", "upx"]
    if opts.compare_jobs:
        variants.append("plz-1t")
    outputs = {v: root / v / ("probe" + EXE) for v in variants}
    for path in outputs.values():
        path.parent.mkdir()
    samples = {v: {"build_ms": [], "start_us": []} for v in variants}
    digests = {v: set() for v in variants}
    rng = random.Random(32891)
    oracle = None
    unavailable = {}

    def build(variant):
        path = outputs[variant]
        path.unlink(missing_ok=True)
        path.with_suffix(".pdb").unlink(missing_ok=True)
        build_env = dict(env, CATALOG=str(data))
        cmd = probe_command(case, path)
        if variant in ("plz", "plz-1t"):
            workers = 1 if variant == "plz-1t" else opts.jobs
            build_env.update(PACKLD_ALGORITHM="plz", PACKLD_JOBS=str(workers))
            if opts.compare_jobs:
                build_env["PACKLD_TRACE"] = "1"
            cmd += [f"-Clinker={opts.packld}"]
        start = time.perf_counter_ns()
        stderr = run(cmd, build_env, diagnostics=True)
        if variant == "upx":
            level = [f"-{opts.upx_level}"] if opts.upx_level else []
            if not pack_upx([opts.upx, "-q", *level, path], env):
                unavailable[variant] = "NotCompressibleException"
                print(f"{case:9} {variant:9} unavailable (incompressible input)", flush=True)
                return None
        elapsed = (time.perf_counter_ns() - start) / 1e6
        digests[variant].add(hashlib.sha256(path.read_bytes()).hexdigest())
        trace = re.search(r"\bprelink_ms=(\d+\.\d+)", stderr)
        return elapsed, float(trace[1]) if trace else None

    for v in variants.copy():
        if build(v) is None:
            variants.remove(v)
            continue
        _, result = launch(outputs[v], env)
        if oracle is None:
            oracle = result
        if result != oracle:
            raise RuntimeError(f"{case} {v} output differs from native")
    for _ in range(opts.builds):
        rng.shuffle(variants)
        for v in variants.copy():
            result = build(v)
            if result is None:
                variants.remove(v)
                continue
            duration, prelink = result
            samples[v]["build_ms"].append(round(duration, 3))
            if prelink is not None:
                samples[v].setdefault("prelink_ms", []).append(prelink)
    for v in variants:
        if launch(outputs[v], env)[1] != oracle:
            raise RuntimeError(f"{case} {v} output differs from native")
    for order in launch_orders(variants, opts.starts, rng):
        for v in order:
            latency, result = launch(outputs[v], env)
            if result != oracle:
                raise RuntimeError(f"{case} {v} output differs from native")
            samples[v]["start_us"].append(round(latency, 3))

    rows = {}
    for v, path in outputs.items():
        if v in unavailable:
            continue
        size = path.stat().st_size
        rows[v] = row = {
            "bytes": size,
            "distinct_binaries": len(digests[v]),
            "size_pct_native": round(size * 100 / outputs["native"].stat().st_size, 3),
            "build_ms": summary(samples[v]["build_ms"]),
            "start_us": summary(samples[v]["start_us"]),
            "samples": samples[v],
        }
        prelink = ""
        if len(digests[v]) == 1:
            row["binary_sha256"] = next(iter(digests[v]))
        if len(samples[v].get("prelink_ms", [])) == opts.builds:
            row["prelink_ms"] = summary(samples[v]["prelink_ms"])
            prelink = f"   prelink p50 {row['prelink_ms']['p50']:.2f} ms"
        if v.endswith("-1t"):
            shared = digests[v] | digests[v.removesuffix("-1t")]
            row["identical_across_jobs"] = len(shared) == 1
        print(f"{case:9} {v:9} {size:>10,} B   {row['size_pct_native']:>7.2f}%   "
              f"build p50 {row['build_ms']['p50']:>8.2f} ms   "
              f"start p50/p95 {row['start_us']['p50'] / 1000:>6.2f}"
              f"/{row['start_us']['p95'] / 1000:>6.2f} ms{prelink}", flush=True)
    return {"stdout": oracle.decode().splitlines(), "variants": rows, "unavailable": unavailable,
            "catalog_bytes": data.stat().st_size if case == "assets" else 0,
            "catalog_sha256": hashlib.sha256(data.read_bytes()).hexdigest() if case == "assets" else None}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--packld", type=Path, default=HERE.parent / "target" / "release" / ("packld" + EXE))
    parser.add_argument("--upx", default=shutil.which("upx"))
    parser.add_argument("--case", choices=["assets", "plain", "both"], default="both")
    parser.add_argument("--builds", type=int, default=7)
    parser.add_argument("--starts", type=int, default=41)
    parser.add_argument("--jobs", type=int, default=min(8, os.cpu_count() or 1))
    parser.add_argument("--compare-jobs", action="store_true",
                        help="also run PLZ with one worker and record packld trace timings")
    parser.add_argument("--mib", type=int, default=8)
    parser.add_argument("--input", type=Path, help="replace the generated catalog with a local file")
    parser.add_argument("--upx-level", type=int, choices=range(10), default=0,
                        help="UPX compression level, 0 uses its default")
    parser.add_argument("--output", type=Path)
    opts = parser.parse_args()
    if min(opts.builds, opts.starts, opts.jobs, opts.mib) < 1:
        parser.error("builds, starts, jobs and mib must be positive")
    if opts.jobs > 256 or (opts.compare_jobs and opts.jobs == 1):
        parser.error("jobs must be at most 256, and at least 2 for --compare-jobs")
    if opts.input:
        opts.input = opts.input.resolve()
        if opts.case == "plain" or not opts.input.is_file() or not opts.input.stat().st_size:
            parser.error("--input requires a nonempty file and --case assets or both")
    if not opts.upx or not shutil.which(opts.upx):
        parser.error("install UPX or specify its path with --upx")
    if not opts.packld.is_file():
        parser.error("build packld with cargo build --release --locked or set --packld")
    opts.packld = opts.packld.resolve()
    env = {k: v for k, v in os.environ.items() if not k.startswith("PACKLD_")}
    results = {
        "host": f"{platform.system()} {platform.release()} {platform.machine()}",
        "rustc": run(["rustc", "--version", "--verbose"], env).splitlines(),
        "packld": run([opts.packld, "--packld-version"], env),
        "packld_sha256": hashlib.sha256(opts.packld.read_bytes()).hexdigest(),
        "logical_cpus": os.cpu_count(),
        "upx": run([opts.upx, "--version"], env).splitlines()[0],
        "parameters": {k: v for k, v in vars(opts).items() if k not in ("packld", "upx", "output", "input")},
        "catalog": "local file" if opts.input else "generated JSON Lines",
        "cases": {},
    }
    print(results["host"], results["rustc"][0], results["upx"], flush=True)
    with tempfile.TemporaryDirectory(prefix="packld-bench-") as work:
        for case in (["plain", "assets"] if opts.case == "both" else [opts.case]):
            results["cases"][case] = benchmark(case, opts, Path(work) / case, env)
    if opts.output:
        opts.output.parent.mkdir(parents=True, exist_ok=True)
        opts.output.write_text(json.dumps(results, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main()
