"""Repackage a complete approved preset offline. This tool never deploys it."""
import argparse
from io import BytesIO
from pathlib import Path
import tarfile
import sys

if __package__:
    from .manager import verify_release
else:
    if sys.flags.isolated:
        sys.path.insert(0, str(Path(__file__).resolve().parent))
    from manager import verify_release


def build(source, sha256, output):
    files, stamp = verify_release(source.resolve(strict=True), sha256)
    for name, data in files.items():
        if b"\r" in data:
            raise ValueError(f"Expected LF in {name}")
        if name.endswith(".py"):
            compile(data, name, "exec")
    dest = output / ("ring-" + stamp[:16] + ".tar")
    if not dest.exists():
        with tarfile.open(dest, mode="x:") as archive:
            for name, data in sorted(files.items()):
                item = tarfile.TarInfo(name)
                item.size = len(data)
                item.mode = 0o700 if name == "job.sh" else 0o600
                archive.addfile(item, BytesIO(data))
    with tarfile.open(dest, mode="r:") as archive:
        if (archive.getnames() != sorted(files) or any(
                not item.isfile() or item.size != len(files[item.name])
                or item.mode != (0o700 if item.name == "job.sh" else 0o600)
                or archive.extractfile(item).read() != files[item.name] for item in archive)):
            raise ValueError("Preset archive verification failed")
    return dest


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path, help="approved release directory with SHA256SUMS")
    parser.add_argument("sha256", help="independently approved SHA-256 of SHA256SUMS")
    parser.add_argument("output", type=Path, help="existing local destination directory")
    args = parser.parse_args()
    try:
        print(build(args.source, args.sha256, args.output))
    except (OSError, ValueError, RuntimeError, SyntaxError, tarfile.TarError) as exc:
        parser.error(str(exc))
