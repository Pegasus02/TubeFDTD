"""Offline v1 release assembly. No service, site, scheduler or solver imports."""
import hashlib
import json
from pathlib import Path

BACKEND = Path(__file__).resolve().parent
WORKBENCH = BACKEND.parent
STAGE = WORKBENCH / "bin/remote-package"
COMMON = ("storage.py", "service.py", "tubectl.py", "bundle.py")


def sha(data):
    return hashlib.sha256(data).hexdigest()


def _read(base, name):
    path = base / name
    if path.resolve() != path or not path.is_relative_to(base) or not path.is_file():
        raise ValueError(f"Missing or redirected release file: {name}")
    return path.read_bytes()


def execution_files(stage):
    """Only the checkout's adapter can authorize the files in a generated stage."""
    adapter = _read(WORKBENCH, "local/adapter.json")
    meta = json.loads(adapter)
    expected = {"local/" + name: digest for name, digest in meta["files"].items()
                if name not in meta["local_only"]}
    expected["local/adapter.json"] = sha(adapter)
    files = {}
    for line in _read(stage, "SHA256SUMS").decode("ascii").splitlines():
        digest, _, name = line.partition("  ")
        if expected.get(name) != digest or name in files:
            raise ValueError(f"Unexpected, changed or duplicate execution entry: {name}")
        data = _read(stage, name)
        if sha(data) != digest:
            raise ValueError(f"Execution package digest mismatch: {name}")
        files[name] = data
    if files.keys() != expected.keys():
        raise ValueError("Incomplete execution package")
    return files


def assemble(stage, platform_dir, platform_files, prefix, *, indent=None):
    files = execution_files(stage)
    for folder, names in ((BACKEND, COMMON), (platform_dir, platform_files)):
        for name in names:
            if name in files:
                raise ValueError(f"Duplicate release file: {name}")
            files[name] = _read(folder, name).replace(b"\r\n", b"\n")
    hashes = {name: sha(data) for name, data in files.items()}
    release = prefix + sha(json.dumps(hashes, sort_keys=True).encode())[:12]
    manifest = dict(release=release, protocol=1, files=hashes)
    files["manifest.json"] = json.dumps(manifest, indent=indent, sort_keys=True).encode()
    if indent is not None:
        files["manifest.json"] += b"\n"
    return release, files
