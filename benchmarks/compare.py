"""Compare native, PLZ and UPX file sizes and first-line latency for packld and two probes."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import platform
import random
import re
import shutil
import tempfile

from bench import EXE, HERE, catalog, launch, launch_orders, pack_upx, probe_command, run, summary
from winc import paired


UPX = {"upx": [], "upx-lzma": ["--best", "--lzma"]}
METHODS = {2: "NRV2B", 5: "NRV2D", 8: "NRV2E", 14: "LZMA"}
MODES = ["native", "plz", *UPX]
CASES = ("self", "plain", "assets", "input")


def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def build(work, upx, env, extra=None, baseline=None):
    data = work / "catalog"
    catalog(data, 8 << 20)
    target = work / "target"
    build_env = dict(env, CARGO_TARGET_DIR=str(target), CATALOG=str(data), RUSTC_WRAPPER="",
                     RUSTFLAGS="-Ctarget-feature=+crt-static" if os.name == "nt" else "")
    build_env.pop("CARGO_ENCODED_RUSTFLAGS", None)
    exe = "packld" + EXE
    driver = work / "self" / "native" / exe
    cargo = ["cargo", "rustc", "--release", "--locked", "--offline", "--bin", "packld",
             "--manifest-path", HERE.parent / "Cargo.toml"]
    files, cases = {}, {}
    modes = [m for m in MODES if upx or m not in UPX]
    if baseline:
        modes.append("baseline-plz")
    for case in CASES:
        if case == "input" and extra is None:
            continue
        variants = {}
        unavailable = {}
        for mode in modes:
            path = work / case / mode / (exe if case == "self" else "probe" + EXE)
            path.parent.mkdir(parents=True)
            row = {}
            if mode in UPX:
                if not pack_upx([upx, "-q", *UPX[mode], "-o", path, files[case, "native"]], env):
                    unavailable[mode] = "NotCompressibleException"
                    print(f"{case:7} {mode:10} unavailable (incompressible input)", flush=True)
                    continue
                run([upx, "-t", path], env)
                info = run([upx, "--fileinfo", path], env)
                match = re.search(r"method (\d+), level (\d+)", info)
                if match:
                    row.update(method=METHODS.get(int(match[1]), match[1]), level=int(match[2]))
            else:
                settings = build_env.copy()
                if case == "self":
                    cmd = cargo.copy()
                else:
                    cmd = probe_command("assets" if case == "input" else case, path)
                    if case == "input":
                        settings["CATALOG"] = str(extra)
                if mode != "native":
                    settings.update(PACKLD_ALGORITHM="plz", PACKLD_JOBS="8", PACKLD_TRACE="1")
                    linker = baseline if mode == "baseline-plz" else driver
                    if case == "self":
                        # Distinct linker paths force a fresh final link with identical dependencies.
                        copy = work / "drivers" / mode / exe
                        copy.parent.mkdir(parents=True)
                        shutil.copy2(linker, copy)
                        linker = copy
                        cmd.append("--")
                    cmd.append(f"-Clinker={linker}")
                trace = run(cmd, settings, diagnostics=True)
                if case == "self":
                    shutil.copy2(target / "release" / exe, path)
                if mode != "native":
                    metrics = re.findall(r"\b(assets|raw|packed|code_raw|code_saved|code_packed|"
                                         r"decode_jobs|parallel_assets|bcj_blocks|bcj_saved|shuffle_saved|plz_direct)=(\d+)", trace)
                    row["metrics"] = {key: int(value) for key, value in metrics}
                    if not row["metrics"].get("code_saved") and not row["metrics"].get("assets"):
                        raise RuntimeError(f"No compression for {case} {mode}\n{trace}")
            files[case, mode] = path
            variants[mode] = row
            row.update(bytes=path.stat().st_size, sha256=sha(path), start_us=[])
            row["pct_of_native"] = round(100 * row["bytes"] / variants["native"]["bytes"], 4)
            print(f"{case:7} {mode:10} {row['bytes']:10,} bytes", flush=True)
        cases[case] = {"variants": variants, "orders": []}
        if unavailable:
            cases[case]["unavailable"] = unavailable
    return files, cases


def verify(work, files, env, modes):
    digests = {}
    for mode in modes:
        path = work / "verify" / mode / ("verify" + EXE)
        path.parent.mkdir(parents=True)
        run(["rustc", HERE.parent / "tests/fixtures/plain.rs", "--edition=2024", "-Copt-level=2",
             "-Ccodegen-units=1", "-Cstrip=symbols", f"-Clinker={files['self', mode]}", "-o", path],
            dict(env, PACKLD_ALGORITHM="plz"))
        if run([path], env) != "524289 123":
            raise RuntimeError(f"Unexpected fixture output with {mode}")
        digests[mode] = sha(path)
    if len(set(digests.values())) != 1:
        raise RuntimeError(f"Driver outputs differ: {digests}")
    return digests


def measure(cases, files, env, rounds, rng):
    for case, result in cases.items():
        modes = list(result["variants"])

        def sample(mode):
            latency, output = launch(files[case, mode], env, version=case == "self")
            lines = output.decode().splitlines()
            if result.setdefault("output", lines) != lines:
                raise RuntimeError(f"Unexpected output from {case} {mode}")
            return round(latency, 3)

        for _ in range(3):
            for mode in rng.sample(modes, len(modes)):
                sample(mode)
        for order in launch_orders(modes, rounds, rng):
            result["orders"].append(order)
            for mode in order:
                result["variants"][mode]["start_us"].append(sample(mode))
        for mode, row in result["variants"].items():
            row.update(summary(row["start_us"]))
            print(f"{case:7} {mode:10} {row['pct_of_native']:6.2f}%  "
                  f"start p50/p95 {row['p50']/1000:6.2f}/{row['p95']/1000:6.2f} ms", flush=True)


def compare_pair(cases, files, env, sessions):
    """Repeat the two larger workloads with adaptive PLZ and the baseline driver."""
    rng = random.Random(6119)
    modes = ("baseline-plz", "plz")
    results = {"sessions": sessions, "warmups": 3, "seed": 6119, "units": "microseconds",
               "paired_us": "current minus baseline, median and two-sided sign-test 95% interval",
               "cases": {}}
    for case in ("self", "assets"):
        source = cases[case]
        rows = {m: {"pct_of_native": source["variants"][m]["pct_of_native"], "start_us": []}
                for m in modes}
        group = {"variants": rows, "output": source["output"], "orders": []}
        for rounds in sessions:
            measure({case: group}, files, env, rounds, rng)
        times = {m: rows[m]["start_us"] for m in modes}
        results["cases"][case] = {
            "paired_us": paired(times["plz"], times["baseline-plz"]),
            "orders": group["orders"], "start_us": times,
            "sha256": {m: source["variants"][m]["sha256"] for m in modes},
        }
    return results


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    compressors = parser.add_mutually_exclusive_group()
    compressors.add_argument("--upx", default=shutil.which("upx"))
    compressors.add_argument("--no-upx", action="store_true",
                             help="compare native and packld builds without requiring UPX")
    parser.add_argument("--baseline", type=Path, help="also link the same inputs with another PLZ driver")
    parser.add_argument("--starts", type=int, nargs="+", default=[80, 120],
                        help="number of timed rounds in each session")
    parser.add_argument("--pair-starts", type=int, nargs="+",
                        help="pair adaptive PLZ with the baseline driver on packld and the catalog")
    parser.add_argument("--input", type=Path, help="also embed this file in the assets probe")
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    if args.no_upx:
        args.upx = None
    elif not args.upx or not shutil.which(args.upx):
        parser.error("install UPX, specify its path with --upx or pass --no-upx")
    if min(args.starts) < 1:
        parser.error("starts must be positive")
    if args.pair_starts and (not args.baseline or min(args.pair_starts) < 1):
        parser.error("--pair-starts requires --baseline and positive round counts")
    if args.baseline:
        args.baseline = args.baseline.resolve()
        if not args.baseline.is_file():
            parser.error("--baseline requires a packld executable with PLZ support")
    if args.input:
        args.input = args.input.resolve()
        if not args.input.is_file() or not args.input.stat().st_size:
            parser.error("--input requires a nonempty file")
    env = {k: v for k, v in os.environ.items() if not k.startswith("PACKLD_")}
    results = {
        "host": f"{platform.system()} {platform.release()} {platform.machine()}",
        "rust": run(["rustc", "-V"], env),
        "clang": run(["clang", "--version"], env).splitlines()[0],
        "upx": run([args.upx, "--version"], env).splitlines()[0] if args.upx else None,
        "sessions": args.starts, "warmups": 3,
    }
    with tempfile.TemporaryDirectory(prefix="packld-compare-") as tmp:
        work = Path(tmp)
        files, cases = build(work, args.upx, env, args.input, args.baseline)
        if args.baseline:
            results["baseline_sha256"] = sha(args.baseline)
        if args.input:
            results.update(input_bytes=args.input.stat().st_size, input_sha256=sha(args.input))
        results["catalog_sha256"] = sha(work / "catalog")
        results["self_link_verified"] = verify(work, files, env, cases["self"]["variants"])
        results["cases"] = cases
        rng = random.Random(71821)
        for rounds in args.starts:
            measure(cases, files, env, rounds, rng)
        if args.pair_starts:
            results["adaptive_repeat"] = compare_pair(cases, files, env, args.pair_starts)
    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_text(json.dumps(results, indent=2) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main()
