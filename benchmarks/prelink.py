"""Time data-only links against fixed native objects using Python 3.10+."""

import argparse
import ctypes
import hashlib
import json
import os
from pathlib import Path
import platform
import re
import shutil
import statistics
import subprocess
import tempfile
import time

FIXTURES = Path(__file__).resolve().parents[1] / "tests/fixtures/c"
MSVC = os.name == "nt"
APP = "probe.exe" if MSVC else "probe"


def fixtures(root, size):
    arch = "aarch64" if platform.machine().lower() in ("arm64", "aarch64") else "x86_64"
    cc = ["clang", "-O2", "-c"]
    if MSVC:
        cc.append(f"--target={arch}-pc-windows-msvc")

    def build(src, obj, *flags):
        subprocess.run([*cc, *flags, src, "-o", obj], cwd=root, check=True)

    def library(name, objects):
        lib = name + (".lib" if MSVC else ".a")
        args = ["llvm-lib", f"/out:{lib}"] if MSVC else ["llvm-ar", "rcs", lib]
        subprocess.run([*args, *objects], cwd=root, check=True)
        return lib

    (root / "main.c").write_text("""
extern const unsigned char *get_catalog(void);
extern int tail_value(void);
int main(void) {
#ifdef CATALOG
    const unsigned char *p = get_catalog();
    if (p[0] != 0x71 || p[3] != 0xa4 || p[2097200]) return 1;
#endif
    return tail_value() != 17;
}
""")
    build(FIXTURES / "unused.c", "unused.o", f"-DUNUSED_MIB={size}")
    build("main.c", "main.o")
    build("main.c", "catalog.o", "-DCATALOG")
    build(FIXTURES / "asset.c", "asset.o")
    build(FIXTURES / "tail.c", "tail.o")
    build(FIXTURES / "group.c", "group.o")
    build(FIXTURES / "group.c", "reader.o", "-DGROUP_MAIN")
    return {
        "unchanged": ["main.o", library("unchanged", ["unused.o", "tail.o"])],
        "one_member": ["catalog.o", library("mixed", ["asset.o", "unused.o", "tail.o"])],
        "small_tables": ["reader.o", "group.o"],
    }


def peak_mib(proc):
    # Read the driver's own peak working set, excluding the native linker.
    class Counters(ctypes.Structure):
        _fields_ = [("size", ctypes.c_uint32), ("faults", ctypes.c_uint32),
                    ("peak", ctypes.c_size_t), ("other", ctypes.c_size_t * 7)]

    counters = Counters()
    handle = ctypes.c_void_p(int(proc._handle))
    if not ctypes.windll.psapi.GetProcessMemoryInfo(
        handle, ctypes.byref(counters), ctypes.sizeof(counters)
    ):
        raise ctypes.WinError()
    return counters.peak / 1048576


def measure(driver, objects, root, env):
    args = [driver, *objects]
    if MSVC:
        args += ["/NOLOGO", "/DEFAULTLIB:libcmt", "/DEFAULTLIB:kernel32", f"/OUT:{APP}"]
    else:
        args += ["-o", APP]
    out = root / APP
    out.unlink(missing_ok=True)
    start = time.perf_counter_ns()
    with subprocess.Popen(args, cwd=root, env=env, stdout=subprocess.PIPE,
                          stderr=subprocess.STDOUT) as proc:
        log = proc.communicate()[0].decode(errors="replace")
        elapsed = (time.perf_counter_ns() - start) / 1e6
        if proc.returncode:
            raise RuntimeError(log)
        result = {"link_ms": elapsed}
        if MSVC:
            result["peak_mib"] = peak_mib(proc)
    trace = re.search(r"members=(\d+) assets=(\d+) .*?prelink_ms=([\d.]+)", log)
    if not trace:
        raise RuntimeError(f"Missing packld trace\n{log}")
    subprocess.run([out], cwd=root, check=True, timeout=30)
    result.update(members=int(trace[1]), assets=int(trace[2]), prelink_ms=float(trace[3]),
                  output_bytes=out.stat().st_size, sha256=hashlib.sha256(out.read_bytes()).hexdigest())
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--packld", default="packld")
    parser.add_argument("--baseline")
    parser.add_argument("--output", type=Path)
    parser.add_argument("--jobs", type=int, default=8)
    parser.add_argument("--rounds", type=int, default=5)
    parser.add_argument("--mib", type=int, default=64)
    opts = parser.parse_args()
    if opts.rounds < 1 or not 1 <= opts.mib <= 1024:
        parser.error("Use at least one round and a library size of 1 to 1024 MiB")
    drivers = {"current": opts.packld}
    if opts.baseline:
        drivers["baseline"] = opts.baseline
    for key, value in drivers.items():
        found = shutil.which(value)
        if not found:
            parser.error(f"Missing driver {value}")
        drivers[key] = Path(found).resolve()
    env = {k: v for k, v in os.environ.items() if not k.startswith("PACKLD_")}
    env.update(PACKLD_CODE="off", PACKLD_DEBUG="off", PACKLD_TRACE="1",
               PACKLD_FLAVOR="msvc" if MSVC else "cc", PACKLD_JOBS=str(opts.jobs))
    clang = subprocess.check_output(["clang", "--version"], text=True).splitlines()[0]
    drivers_sha256 = {name: hashlib.sha256(path.read_bytes()).hexdigest()
                      for name, path in drivers.items()}
    report = {"host": platform.platform(), "arch": platform.machine(), "clang": clang,
              "drivers_sha256": drivers_sha256, "rounds": opts.rounds, "jobs": opts.jobs,
              "unused_mib": opts.mib, "workloads": {}}
    with tempfile.TemporaryDirectory(prefix="packld-prelink-") as directory:
        root = Path(directory)
        for workload, objects in fixtures(root, opts.mib).items():
            samples = {label: [] for label in drivers}
            for i in range(opts.rounds + 1):
                order = list(drivers) if i % 2 == 0 else list(reversed(drivers))
                for label in order:
                    sample = measure(drivers[label], objects, root, env)
                    if i:
                        samples[label].append(sample)
            rows = report["workloads"][workload] = {}
            for label, group in samples.items():
                if len({x["sha256"] for x in group}) != 1:
                    raise RuntimeError(f"Inconsistent output in {workload} for {label}")
                rows[label] = {k: round(statistics.median(s[k] for s in group), 3)
                               for k in group[0] if k != "sha256"}
                rows[label]["sha256"] = group[0]["sha256"]
    text = json.dumps(report, indent=2)
    if opts.output:
        opts.output.write_text(text + "\n", encoding="utf-8")
    else:
        print(text)


if __name__ == "__main__":
    main()
