"""Pack the four verified host distributions into one Native AOT build package."""

import argparse
import hashlib
from pathlib import Path
import shutil
import subprocess
import tarfile
import tempfile
import zipfile

from package import ROOT, VERSION, check_executable

HOSTS = {
    "win-x64": "x86_64-pc-windows-msvc",
    "win-arm64": "aarch64-pc-windows-msvc",
    "linux-x64": "x86_64-unknown-linux-musl",
    "linux-arm64": "aarch64-unknown-linux-musl",
}


def read_driver(directory, target):
    # Actions downloads each job's archive and SHA256SUMS into its own directory.
    job = directory / f"packld-{target}"
    if job.is_dir():
        directory = job
    prefix = f"packld-{VERSION}-{target}"
    windows = "windows" in target
    path = directory / (prefix + (".zip" if windows else ".tar.gz"))
    digest = hashlib.sha256(path.read_bytes()).hexdigest()
    sums = (directory / "SHA256SUMS").read_text(encoding="ascii").splitlines()
    if f"{digest}  {path.name}" not in sums:
        raise ValueError(f"checksum mismatch or missing entry for {path}")

    name = "packld.exe" if windows else "packld"
    member = f"{prefix}/{name}"
    if windows:
        with zipfile.ZipFile(path) as archive:
            data = archive.read(member)
    else:
        with tarfile.open(path, "r:gz") as archive:
            entry = archive.getmember(member)
            if not entry.isfile():
                raise ValueError(f"expected a regular file at {member}")
            data = archive.extractfile(entry).read()
    check_executable(target, data, path)
    return name, data


def pack(directory, output):
    output.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory() as tmp:
        stage = Path(tmp)
        for file in ("LICENSE-MIT", "LICENSE-APACHE", "THIRD_PARTY_NOTICES.txt"):
            shutil.copyfile(ROOT / file, stage / file)
        for file in ("Packld.nuspec", "Packld.targets", "README.md"):
            shutil.copyfile(ROOT / "nuget" / file, stage / file)
        for rid, target in HOSTS.items():
            name, driver = read_driver(directory, target)
            folder = stage / "tools" / rid
            folder.mkdir(parents=True)
            (folder / name).write_bytes(driver)
        script = (ROOT / "nuget" / "packld-cc.sh").read_text(encoding="utf-8")
        (stage / "tools" / "packld-cc.sh").write_text(script, encoding="utf-8", newline="\n")
        subprocess.run(["dotnet", "pack", str(stage / "Packld.nuspec"),
                        f"--property:version={VERSION}", "--output", str(output)], check=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--dist", type=Path, default=ROOT / "target" / "dist")
    parser.add_argument("--output", type=Path, default=ROOT / "target" / "nuget")
    options = parser.parse_args()
    pack(options.dist, options.output)
