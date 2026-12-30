"""Build a Slurm backend archive from a verified local/deploy.py stage."""
import argparse
import hashlib
from io import BytesIO
import json
from pathlib import Path
import tarfile

ROOT = Path(__file__).resolve().parent
STAGE = ROOT.parent/"bin/remote-package"


def build(output):
    files = {name:(ROOT/name).read_bytes().replace(b"\r\n",b"\n") for name in
             ("tubectl.py","install.py","storage.py","bundle.py","service.py","scheduler.py","node.py")}
    for line in (STAGE/"SHA256SUMS").read_text(encoding="ascii").splitlines():
        digest, name = line.split("  ")
        data = (STAGE/name).read_bytes()
        if not name.startswith("local/") or hashlib.sha256(data).hexdigest() != digest:
            raise SystemExit("execution package digest mismatch")
        files[name] = data
    hashes = {k:hashlib.sha256(v).hexdigest() for k,v in files.items()}
    release = "0.3.0-"+hashlib.sha256(json.dumps(hashes,sort_keys=True).encode()).hexdigest()[:12]
    files["manifest.json"] = json.dumps(dict(release=release,protocol=1,files=hashes),
                                         indent=2,sort_keys=True).encode()+b"\n"
    folder = "TubeFDTD-backend-"+release
    dest = output/(folder+".tar.gz")
    if not dest.exists():
        with tarfile.open(dest,"x:gz") as tar:
            for name,data in sorted(files.items()):
                item = tarfile.TarInfo(folder+"/"+name)
                item.size, item.mode = len(data), 0o600
                tar.addfile(item,BytesIO(data))
    with tarfile.open(dest,"r:gz") as tar:
        if {n.name:tar.extractfile(n).read() for n in tar} != {folder+"/"+k:v for k,v in files.items()}:
            raise SystemExit("archive mismatch")
    return dest, folder, hashlib.sha256(dest.read_bytes()).hexdigest()


if __name__ == "__main__":
    p = argparse.ArgumentParser()
    p.add_argument("outdir", type=Path)
    print(build(p.parse_args().outdir))
