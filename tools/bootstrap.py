#!/usr/bin/env python3
import argparse
import hashlib
import json
import os
import shutil
import struct
import subprocess
import sys
from pathlib import Path


def sha256(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        while chunk := f.read(65536):
            h.update(chunk)
    return h.hexdigest()


def check_wx_pe(path: Path) -> list[tuple[str, int]]:
    data = path.read_bytes()
    e_lfanew = struct.unpack_from("<I", data, 0x3C)[0]
    assert data[e_lfanew : e_lfanew + 4] == b"PE\0\0"
    num_sec = struct.unpack_from("<H", data, e_lfanew + 6)[0]
    opt_sz = struct.unpack_from("<H", data, e_lfanew + 20)[0]
    sec_off = e_lfanew + 24 + opt_sz
    sections = []
    for i in range(num_sec):
        o = sec_off + i * 40
        name = data[o : o + 8].rstrip(b"\0").decode(errors="replace")
        chars = struct.unpack_from("<I", data, o + 36)[0]
        rwx = (chars & 0x80000000) != 0 and (chars & 0x20000000) != 0
        assert not rwx, f"{path}: section {name} is RWX ({hex(chars)})"
        sections.append((name, chars))
    return sections


def check_wx_elf(path: Path) -> list[tuple[int, int]]:
    data = path.read_bytes()
    assert data[:4] == b"\x7fELF"
    e_phoff = struct.unpack_from("<Q", data, 32)[0]
    e_phentsize = struct.unpack_from("<H", data, 54)[0]
    e_phnum = struct.unpack_from("<H", data, 56)[0]
    segs = []
    for i in range(e_phnum):
        o = e_phoff + i * e_phentsize
        p_type, p_flags = struct.unpack_from("<II", data, o)
        if p_type == 1:  # PT_LOAD
            rwx = (p_flags & 2) != 0 and (p_flags & 1) != 0
            assert not rwx, f"{path}: PT_LOAD[{i}] is RWX ({hex(p_flags)})"
            segs.append((p_type, p_flags))
    return segs


def check_wx(path: Path) -> None:
    head = path.read_bytes()[:4]
    if head[:2] == b"MZ":
        secs = [name for name, _ in check_wx_pe(path)]
        assert ".pkstub" in secs and ".pkdata" in secs and ".pkmeta" in secs, (
            f"{path}: missing .pkstub/.pkdata/.pkmeta in {secs}"
        )
    elif head == b"\x7fELF":
        check_wx_elf(path)
    else:
        raise AssertionError(f"Unknown binary format: {path}")


def host_triple() -> str:
    out = subprocess.check_output(["rustc", "-vV"], text=True)
    for line in out.splitlines():
        if line.startswith("host:"):
            return line.split(":", 1)[1].strip()
    raise RuntimeError("Could not determine rustc host triple")


def build_stage(
    root: Path,
    dest: Path,
    target: str | None,
    linker: Path | None,
    jobs: int,
    static_crt: bool,
    offline: bool,
) -> Path:
    triple = target or host_triple()
    windows = "windows" in triple
    exe = "packld.exe" if windows else "packld"
    built = (
        root / "target" / target / "release" / exe
        if target
        else root / "target" / "release" / exe
    )
    if built.exists():
        built.unlink()
    env = os.environ.copy()
    if linker is None:
        env["PACKLD_DISABLE"] = "1"
    else:
        env.pop("PACKLD_DISABLE", None)
    env.pop("PACKLD_CODE", None)
    env["PACKLD_JOBS"] = str(jobs)
    env["PACKLD_TRACE"] = "1"
    if static_crt and windows:
        flags = env.get("RUSTFLAGS", "")
        if "+crt-static" not in flags:
            env["RUSTFLAGS"] = f"{flags} -Ctarget-feature=+crt-static".strip()
    # Changing RUSTFLAGS between stages rebuilds dependencies with different
    # crate identities and can change ThinLTO code layout before linking.
    # Apply the stage linker only to the final binary being compared.
    cmd = ["cargo", "rustc", "--bin", "packld", "--locked", "--release"]
    if target:
        cmd.extend(["--target", target])
    if offline:
        cmd.append("--offline")
    if linker is not None:
        cmd.extend(["--", f"-Clinker={linker}"])
    subprocess.run(cmd, cwd=root, env=env, check=True)
    dest.parent.mkdir(parents=True, exist_ok=True)
    shutil.copy2(built, dest)
    return dest


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--target", default=None)
    parser.add_argument("--offline", action="store_true")
    parser.add_argument("--static-crt", action="store_true")
    parser.add_argument("--jobs", type=int, default=8)
    args = parser.parse_args()

    root = Path(__file__).resolve().parent.parent
    host = host_triple()
    triple = args.target or host
    windows = "windows" in triple
    boot = root / "target" / "bootstrap" / triple
    if boot.exists():
        shutil.rmtree(boot)
    boot.mkdir(parents=True, exist_ok=True)

    exe = "packld.exe" if windows else "packld"
    s0_dir = boot / "stage0" / exe
    s1_dir = boot / "stage1" / exe
    s2_dir = boot / "stage2" / exe

    print(f"Building stage 0 (native, {triple})...")
    s0 = build_stage(root, s0_dir, args.target, None, 1, args.static_crt, args.offline)
    print(f"stage0: {s0.stat().st_size} bytes")

    print("Building stage 1 (linked by stage 0, 1 job)...")
    s1 = build_stage(root, s1_dir, args.target, s0, 1, args.static_crt, args.offline)
    check_wx(s1)
    h1 = sha256(s1)
    print(f"stage1: {s1.stat().st_size} bytes sha256={h1}")

    print(f"Building stage 2 (linked by stage 1, {args.jobs} jobs)...")
    s2 = build_stage(root, s2_dir, args.target, s1, args.jobs, args.static_crt, args.offline)
    check_wx(s2)
    h2 = sha256(s2)
    print(f"stage2: {s2.stat().st_size} bytes sha256={h2}")

    assert h1 == h2, f"Stage 1 != Stage 2 SHA-256: {h1} vs {h2}"
    assert s2.stat().st_size < s0.stat().st_size, (
        f"Expected bootstrapped binary ({s2.stat().st_size}) to shrink below native ({s0.stat().st_size})"
    )
    subprocess.run([str(s2), "--packld-version"], check=True)

    # Verify stage 2 can link and run pure-code & embedded-asset Rust fixtures
    probe_out = boot / ("probe.exe" if os.name == "nt" else "probe")
    plain_out = boot / ("plain.exe" if os.name == "nt" else "plain")
    for src, out in [
        (root / "benchmarks" / "probe.rs", probe_out),
        (root / "tests" / "fixtures" / "plain.rs", plain_out),
    ]:
        env = os.environ.copy()
        env["PACKLD_JOBS"] = str(args.jobs)
        subprocess.run(
            [
                "rustc",
                str(src),
                "--edition=2024",
                "-Copt-level=2",
                "-Ccodegen-units=1",
                "-Cstrip=symbols",
                "-Cpanic=unwind",
                f"-Clinker={s2}",
                "-o",
                str(out),
            ],
            env=env,
            check=True,
        )
        check_wx(out)
        res = subprocess.run([str(out)], capture_output=True, text=True, check=True)
        print(f"verified {out.name}: {out.stat().st_size} bytes -> {res.stdout.strip()}")

    ratio = s2.stat().st_size / s0.stat().st_size * 100.0
    report = {
        "host": host,
        "target": triple,
        "stage0_bytes": s0.stat().st_size,
        "stage1_bytes": s1.stat().st_size,
        "stage2_bytes": s2.stat().st_size,
        "size_pct_native": round(ratio, 2),
        "stage1_sha256": h1,
        "stage2_sha256": h2,
        "identical": h1 == h2,
    }
    (boot / "report.json").write_text(json.dumps(report, indent=2) + "\n")
    print(f"Bootstrap PASS: {s0.stat().st_size} -> {s2.stat().st_size} ({ratio:.2f}%), sha256 identical")
    return 0


if __name__ == "__main__":
    sys.exit(main())
