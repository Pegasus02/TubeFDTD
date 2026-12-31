"""Build a reproducible Windows service archive from prepare.py --stage, offline."""
import argparse
from pathlib import Path
import sys
import zipfile

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))
from release_files import STAGE, assemble, sha
sys.path.pop(0)

WINDOWS = ("windows_storage.py", "scheduler.py", "winqueue.py", "endpoint.py", "initialize.py")


def build(output):
    tag, files = assemble(STAGE, HERE, WINDOWS, "home03-")
    output.mkdir(parents=True, exist_ok=True)
    dest = output/(tag + ".zip")
    entries = {f"{tag}/{name}": data for name, data in sorted(files.items())}
    if not dest.exists():
        with zipfile.ZipFile(dest, "x") as archive:
            for name, data in entries.items():
                archive.writestr(zipfile.ZipInfo(name), data, compress_type=zipfile.ZIP_DEFLATED,
                                 compresslevel=9)
    with zipfile.ZipFile(dest) as archive:
        if archive.namelist() != list(entries) or any(
                archive.read(name) != data for name, data in entries.items()):
            raise ValueError("Windows archive verification failed")
    return dest


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("outdir", type=Path)
    try:
        path = build(parser.parse_args().outdir)
        print(path, sha(path.read_bytes()), path.stat().st_size)
    except (OSError, ValueError, zipfile.BadZipFile) as exc:
        parser.error(str(exc))
