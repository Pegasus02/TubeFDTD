"""Build and verify the common execution manifest. No network operations."""
import argparse
import hashlib
import json
from pathlib import Path

HERE = Path(__file__).resolve().parent
SRC = HERE.parents[2]/"TubeFDTD-rc1/src"
EXECUTION = ["worker.py","common.py","engine.py","devices.py","optics.py","optics_fields.json","convert.py","raster.py"]
CONVERSION = ["mesh.py","cad.py","cad_requirements.txt"]
CORE = ["__init__.py","core.py","pml.py","probe.py","monitors.py","cuda.py","yee.cu"]
COMMIT = "d0159fb6ce5824fdf5510d803454feb290904187"


def digest(data):
    return hashlib.sha256(data).hexdigest()


def sources():
    files = {name: HERE/name for name in EXECUTION + CONVERSION}
    files.update({"src/tube_fdtd/"+name:SRC/"tube_fdtd"/name for name in CORE})
    return files


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--freeze",action="store_true",help="maintainer: regenerate adapter.json after source review")
    ap.add_argument("--stage",type=Path,help="new local staging root for headless compute deployment")
    args = ap.parse_args()
    files = sources()
    sums = {name:digest(p.read_bytes()) for name,p in files.items()}
    pinned = json.loads((HERE/"rc1.json").read_bytes())
    if {name:h for name,h in sums.items() if name.startswith("src/")} != pinned:
        raise SystemExit("rc1 source mismatch. Restore the approved kernel.")
    content = dict(schema="tube-adapter/2.0",kernel_commit=COMMIT,files=sums,local_only=CONVERSION)
    manifest = (json.dumps(content,sort_keys=True,indent=2)+"\n").encode("ascii")
    path = HERE/"adapter.json"
    if args.freeze:
        tmp = path.with_suffix(".json.part")
        with tmp.open("xb") as f:
            f.write(manifest)
        tmp.replace(path)
    if manifest != path.read_bytes():
        raise SystemExit("Source manifest mismatch. Rebuild after reviewing the changes.")
    print("worker",sums["worker.py"],"adapter",digest(manifest))
    if args.stage:
        base = args.stage
        base.mkdir(parents=True,exist_ok=False)
        listing = []
        for name,p in {**files,"adapter.json":path}.items():
            if name in CONVERSION:
                continue
            out = base/"local"/name
            out.parent.mkdir(parents=True,exist_ok=True)
            data = p.read_bytes()
            with out.open("xb") as f:
                f.write(data)
            assert digest(out.read_bytes()) == digest(data)
            listing.append(digest(data)+"  "+out.relative_to(base).as_posix())
        (base/"SHA256SUMS").write_bytes(("\n".join(sorted(listing))+"\n").encode("ascii"))


if __name__ == "__main__":
    main()
