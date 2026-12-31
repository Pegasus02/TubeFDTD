"""Build a reproducible Slurm backend archive from prepare.py --stage, offline."""
import argparse
import gzip
from io import BytesIO
from pathlib import Path
import sys
import tarfile

ROOT = Path(__file__).resolve().parent
sys.path.insert(0, str(ROOT))
from release_files import STAGE, assemble, sha
sys.path.pop(0)

SLURM = ("install.py", "posix_storage.py", "scheduler.py", "node.py")


def build(output):
    release, files = assemble(STAGE, ROOT, SLURM, "0.3.0-", indent=2)
    folder = "TubeFDTD-backend-" + release
    output.mkdir(parents=True, exist_ok=True)
    dest = output / (folder + ".tar.gz")
    entries = {f"{folder}/{name}": data for name, data in sorted(files.items())}
    if not dest.exists():
        with dest.open("xb") as raw, gzip.GzipFile("", "wb", fileobj=raw, mtime=0) as stream, \
                tarfile.open(fileobj=stream, mode="w") as tar:
            for name, data in entries.items():
                item = tarfile.TarInfo(name)
                item.size, item.mode = len(data), 0o600
                tar.addfile(item, BytesIO(data))
    with tarfile.open(dest, "r:gz") as tar:
        if tar.getnames() != list(entries) or any(
                not member.isfile() or member.size != len(entries[member.name]) or
                tar.extractfile(member).read() != entries[member.name] for member in tar):
            raise ValueError("Slurm archive verification failed")
    return dest, folder, sha(dest.read_bytes())


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("outdir", type=Path)
    try:
        print(build(p.parse_args().outdir))
    except (OSError, ValueError, tarfile.TarError) as exc:
        p.error(str(exc))
