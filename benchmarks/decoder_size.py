"""Measure isolated packld decoders and optionally UPX 5.3.1 x86-64 decoder sections."""
import argparse
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile


def find_lld():
    libdir = subprocess.check_output(["rustc", "--print", "target-libdir"], text=True).strip()
    name = "rust-lld.exe" if os.name == "nt" else "rust-lld"
    lld = Path(libdir).parent / "bin" / name
    if lld.is_file():
        return [lld, "-flavor", "gnu"]
    if shutil.which("ld.lld"):
        return ["ld.lld"]
    raise RuntimeError("rust-lld or ld.lld is required")


def decoder_sizes(build):
    """Count live code and constants without headers, alignment or shared helpers."""
    ranges = (build / "ranges.rs").read_text()
    lld = find_lld()
    results = {}
    with tempfile.TemporaryDirectory(prefix="packld-sizes-") as tmp:
        link_map = Path(tmp) / "decoder.map"
        for arch in ("x86_64", "aarch64"):
            for system in ("windows", "linux"):
                variants = ("plz", "plz_lazy", "plz_single") if system == "windows" else ("plz", "plz_lazy")
                for variant in variants:
                    key = f"{arch}-{system}-{variant}"
                    obj = build / (key + "-dec.o")
                    entry = "pk_plz_compact" if arch == "x86_64" and variant == "plz_single" else "packld_decode_v1"
                    args = ["-r", "--gc-sections", "-u", entry]
                    if variant == "plz_lazy":
                        args.extend(["-u", "pk_plz_history"])
                    subprocess.run([*lld, *args, obj, f"-Map={link_map}",
                                    "-o", Path(tmp) / "decoder.o"], check=True)
                    sections = {"text": 0, "rodata": 0}
                    for line in link_map.read_text(encoding="utf-8").splitlines():
                        fields = line.split()
                        if len(fields) == 5:
                            name = fields[-1].split(".")
                            if len(name) >= 2 and not name[0] and name[1] in sections:
                                sections[name[1]] += int(fields[2], 16)
                    tag = key.replace("-", "_").upper() + "_STUB"
                    match = re.search(rf"const {tag}: .* = (\d+)\.\.(\d+);", ranges)
                    if not match or not sections["text"]:
                        raise ValueError(f"missing linked sections for {key}")
                    results[key] = {**sections, "decoder": sum(sections.values()),
                                    "stub": int(match[2]) - int(match[1])}
    return results


def upx_sections(header):
    """Read the decimal byte array and its appended section list in a UPX release header."""
    source = header.read_text(encoding="utf-8")
    array = source.split("] = {", 1)[1].split("}", 1)[0]
    array = re.sub(r"/\*.*?\*/", "", array)
    data = bytes(map(int, re.findall(r"\d+", array)))
    pattern = rb"(?m)^ *\d+ +(\w+) +([0-9a-fA-F]+) +0 +0 +\w+ +2\*\*\d+ +CONTENTS"
    return {name.decode(): int(size, 16) for name, size in re.findall(pattern, data)}


def upx_sizes(root):
    stubs = root / "src" / "stub"
    pe = upx_sections(stubs / "amd64-win64.pe.h")
    elf = upx_sections(stubs / "amd64-linux.elf-fold.h")
    result = {}
    for method in ("NRV2B", "NRV2D", "NRV2E", "LZMA"):
        is_lzma = method == "LZMA"
        win = ["LZMA_HEAD", "LZMA_ELF00", "LZMA_DEC20", "LZMA_TAIL"] if is_lzma else ["NRV_HEAD", method]
        linux = ["LZMA_DAISY", "LZMA_ELF00", "LZMA_DEC20", "LZMA_DEC30"] if is_lzma else [method]
        for system, sections, names in (("windows", pe, win),
                                        ("linux", elf, ["EXP_HEAD", *linux, "EXP_TAIL"])):
            counted = {k: sections[k] for k in names}
            result[f"x86_64-{system}-{method}"] = {"decoder": sum(counted.values()), "sections": counted}
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("build", type=Path, help="packld build output directory containing ranges.rs")
    parser.add_argument("--upx-source", type=Path, help="unpacked UPX 5.3.1 source release")
    opts = parser.parse_args()
    summary = {"runtime_bytes": (opts.build / "runtime.bin").stat().st_size,
               "packld": decoder_sizes(opts.build)}
    if opts.upx_source:
        summary["upx"] = upx_sizes(opts.upx_source)
    print(json.dumps(summary, indent=2))


if __name__ == "__main__":
    main()
