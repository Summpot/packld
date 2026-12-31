"""Build deterministic local release archives from Cargo target directories (Python 3.11+)."""

import argparse
import gzip
import hashlib
import io
from pathlib import Path
import struct
import tarfile
import tomllib
import zipfile

ROOT = Path(__file__).resolve().parents[1]
VERSION = tomllib.loads((ROOT / "Cargo.toml").read_text(encoding="utf-8"))["package"]["version"]
TARGETS = {
    "x86_64-pc-windows-msvc": 0x8664,
    "aarch64-pc-windows-msvc": 0xAA64,
    "x86_64-unknown-linux-musl": 62,
    "aarch64-unknown-linux-musl": 183,
}


def check_executable(target, data, binary):
    windows = "windows" in target
    if windows and data.startswith(b"MZ"):
        offset = struct.unpack_from("<I", data, 60)[0]
        if data[offset:offset + 4] != b"PE\0\0":
            raise ValueError(f"invalid executable: {binary}")
        machine = struct.unpack_from("<H", data, offset + 4)[0]
    elif not windows and data.startswith(b"\x7fELF\x02\x01"):
        machine = struct.unpack_from("<H", data, 18)[0]
    else:
        raise ValueError(f"unexpected executable format: {binary}")
    if machine != TARGETS[target]:
        raise ValueError(f"wrong architecture for {target}: {binary}")


def executable(directory, target):
    name = "packld.exe" if "windows" in target else "packld"
    binary = directory / target / "release" / name
    data = binary.read_bytes()
    check_executable(target, data, binary)
    return name, data


def distribution_files():
    for name in ["README.md", "LICENSE-MIT", "LICENSE-APACHE", "THIRD_PARTY_NOTICES.txt",
                 "Cargo.toml", "Cargo.lock", "cargo-packld.toml", "build.rs", ".github/workflows/test.yml",
                 ".github/workflows/publish.yml", "tools/package.py", "tools/bootstrap.py",
                 "tools/nuget.py", "tools/test_nuget.py", "nuget/Packld.nuspec",
                 "nuget/Packld.targets", "nuget/packld-cc.sh", "nuget/README.md",
                 "src/codec/plz.md", "benchmarks/README.md", "benchmarks/bench.py",
                 "benchmarks/compare.py", "benchmarks/decoder_size.py", "benchmarks/prelink.py",
                 "benchmarks/probe.rs", "benchmarks/winc.py"]:
        yield name, (ROOT / name).read_bytes()
    for directory in ["src", "runtime", "tests", "benchmarks/results"]:
        for path in sorted((ROOT / directory).rglob("*")):
            relative = path.relative_to(ROOT)
            if (path.is_file() and not path.is_symlink() and "target" not in relative.parts
                    and path.suffix in {".rs", ".c", ".cpp", ".h", ".S", ".ld", ".in", ".json", ".svg"}):
                yield relative.as_posix(), path.read_bytes()


def release(target, directory, output):
    prefix = f"packld-{VERSION}-{target}"
    binary, data = executable(directory, target)
    files = [(binary, data), *distribution_files()]
    if "windows" in target:
        product = output / (prefix + ".zip")
        with zipfile.ZipFile(product, "w") as archive:
            for name, body in files:
                entry = zipfile.ZipInfo(f"{prefix}/{name}")
                entry.create_system = 3
                entry.external_attr = (0o100755 if name == binary else 0o100644) << 16
                archive.writestr(entry, body, compress_type=zipfile.ZIP_DEFLATED, compresslevel=9)
    else:
        product = output / (prefix + ".tar.gz")
        with product.open("wb") as raw, gzip.GzipFile(filename="", fileobj=raw, mode="wb", mtime=0) as zipped:
            with tarfile.open(fileobj=zipped, mode="w", format=tarfile.GNU_FORMAT) as archive:
                for name, body in files:
                    entry = tarfile.TarInfo(f"{prefix}/{name}")
                    entry.mode = 0o755 if name == binary else 0o644
                    entry.size = len(body)
                    archive.addfile(entry, io.BytesIO(body))
    return product


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--target", action="append", choices=TARGETS)
    parser.add_argument("--target-dir", type=Path, default=ROOT / "target")
    parser.add_argument("--output", type=Path, default=ROOT / "target" / "dist")
    opts = parser.parse_args()
    opts.output.mkdir(parents=True, exist_ok=True)
    results = []
    for target in sorted(set(opts.target or TARGETS)):
        path = release(target, opts.target_dir, opts.output)
        results.append(f"{hashlib.sha256(path.read_bytes()).hexdigest()}  {path.name}\n")
    (opts.output / "SHA256SUMS").write_text("".join(results), encoding="ascii", newline="\n")
    print("".join(results), end="")


if __name__ == "__main__":
    main()
