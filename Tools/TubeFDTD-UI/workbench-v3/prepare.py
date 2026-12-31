"""Prepare the pinned workbench kernel from a public checkout, entirely offline."""
import argparse
import hashlib
import json
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[2]
LOCAL = HERE / "local"
MIRROR = ROOT / "Tools/TubeFDTD-rc1"
STAGE = Path("bin/remote-package")


def check_path(path):
    if path.resolve() != path:
        raise SystemExit(f"Refusing a redirected path: {path}")
    return path


def install_matching(files):
    """Check the whole component before adding any missing files."""
    pending = {}
    for target, data in files.items():
        check_path(target)
        if not target.exists():
            pending[target] = data
        elif target.read_bytes() != data:
            raise SystemExit(f"Refusing to overwrite a different file: {target}")
    for target, data in pending.items():
        target.parent.mkdir(parents=True, exist_ok=True)
        with target.open("xb") as stream:
            stream.write(data)


def prepare_kernel():
    pinned = json.loads((LOCAL / "rc1.json").read_bytes())
    if len(pinned) != 7 or any(Path(key).parent != Path("src/tube_fdtd") for key in pinned):
        raise SystemExit("Unexpected kernel file list in local/rc1.json")
    pending = {}
    for name, digest in pinned.items():
        source = check_path(ROOT / name)
        data = source.read_bytes()
        if hashlib.sha256(data).hexdigest() != digest:
            raise SystemExit(f"Kernel checksum mismatch: {source} (check LF line endings)")
        pending[MIRROR / name] = data
    install_matching(pending)


def deploy(*args):
    cmd = [sys.executable, "-I", "-B", LOCAL / "deploy.py", *args]
    result = subprocess.run(cmd, cwd=HERE)
    if result.returncode:
        raise SystemExit(result.returncode)


def files(folder):
    return {p.relative_to(folder) for p in folder.rglob("*") if check_path(p).is_file()}


def prepare_large():
    """Stage only the two client files embedded in studio's large/client.rs."""
    client = {HERE / "bin/large" / name: check_path(HERE / "large" / name).read_bytes()
              for name in ("control.py", "preset_protocol.py")}
    install_matching(client)
    for path, data in client.items():
        print("Verified", path.relative_to(HERE).as_posix(), hashlib.sha256(data).hexdigest())


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--stage", nargs="?", const=STAGE, type=Path, choices=[STAGE],
                        help="also create or verify bin/remote-package")
    parser.add_argument("--large", action="store_true",
                        help="install or verify the optional Windows fixed-preset client")
    args = parser.parse_args()
    prepare_kernel()
    if args.large:
        prepare_large()
    if not args.stage:
        deploy()
        return
    stage = check_path(HERE / STAGE)
    if not stage.exists():
        deploy("--stage", stage)
    else:
        # deploy.py writes only to a new directory. Rebuild separately for comparison.
        with TemporaryDirectory(dir=stage.parent) as temp:
            fresh = Path(temp) / "package"
            deploy("--stage", fresh)
            expected = files(fresh)
            changes = files(stage) ^ expected
            if changes:
                raise SystemExit(f"Unexpected or missing staged files: {sorted(map(str, changes))}")
            for name in expected:
                if (stage / name).read_bytes() != (fresh / name).read_bytes():
                    raise SystemExit(f"Modified staged file: {stage / name}")
    print(f"Verified {STAGE.as_posix()}")


if __name__ == "__main__":
    try:
        main()
    except OSError as exc:
        raise SystemExit(str(exc)) from exc
