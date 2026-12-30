"""Build a relocatable project copy. Test reconstruction before and after a cache miss."""
from pathlib import Path
import hashlib
import json
import shutil
import sys
import zipfile
import numpy as np

sys.path.insert(0,str(Path(__file__).resolve().parent))
from stdio import HERE, FIX, request, read, digest, pack, summary

root = Path(sys.argv[1]).resolve()
scene = root/"wire02/prepared"
imports = root/"import02"
out = root/sys.argv[2]
out.mkdir()
book = out/"TubeDemo"
book.mkdir()
shutil.copyfile(FIX/"imported.json",book/"project.json")
data = read(book/"project.json")
for item in data["nodes"]:
    if item["kind"]!="mesh":
        continue
    g = dict(item["geometry"])
    source = g.pop("path")
    key = hashlib.sha256(json.dumps(g,sort_keys=True,separators=(",",":")).encode()).hexdigest()
    folder = book/"cache"/key
    folder.mkdir(parents=True)
    shutil.copyfile(FIX/source,book/source)
    assert digest(book/source)==g["sha256"]
    inf = imports/source
    meta = read(inf/"import.json")["objects"][g["object_index"]]
    shutil.copyfile(inf/meta["mesh"],folder/"mesh.obj")
    assert digest(folder/"mesh.obj")==meta["sha256"]
    meta["mesh"]="mesh.obj"
    (folder/"object.json").write_bytes(pack(meta))


def archive(folder,name):
    target=out/name
    with zipfile.ZipFile(target,"x",compression=zipfile.ZIP_DEFLATED) as z:
        for f in sorted(folder.rglob("*")):
            if f.is_file():
                z.write(f,f.relative_to(folder).as_posix())
    with zipfile.ZipFile(target) as z:
        assert not z.testzip()
        for entry in z.namelist():
            assert z.read(entry)==(folder/entry).read_bytes()
    return digest(target)


same = {}
for cached in (True,False):
    copy = out/("withCache" if cached else "withoutCache")
    shutil.copytree(book,copy/"模型",ignore=None if cached else shutil.ignore_patterns("cache"))
    prep,_ = request(copy,"prepare",dict(project="模型/project.json"))
    for f in ("bundle/input.json","bundle/eps.bin","preview.json","slices/center.bin","slices/Ex.bin",
              "slices/Ey.bin","slices/Ez.bin"):
        assert digest(copy/f)==digest(scene/f)
        same[f]=digest(copy/f)

# Reorient a CAD tube's +Z axis to +Y and translate into the main test domain.
# The CAD object transform belongs in the scene once, not once per reopening.
sample = out/"tube-stp"
sample.mkdir()
source = root/"cad/tube.stp"
shutil.copyfile(source,sample/source.name)
test = read(FIX/"editable.json")
tube = test["nodes"][-1]
tube.update(kind="mesh",geometry=dict(path=source.name,sha256=digest(source),unit=None,unit_basis="metadata",
                                      up="-Y",handedness="right",object_index=0,chord_nm=6.25))
tube["transform"].update(translation_nm=[1600,400,1400])
# Tessellated B-rep bounds may differ from the nominal cylinder's extrema.
test.pop("assembly")
(sample/"project.json").write_bytes(pack(test))
request(sample,"prepare",dict(project="project.json"))
v=read(sample/"preview.json")
deviation = v["meshes"]["tube"]["metadata"]["occt_reported_deflection_nm"]
assert deviation < 6.25
maximum=0.
deltas={}
for key,offset in v["offsets_cells"].items():
    mask=np.fromfile(sample/v[key],"<u4").reshape(v["shape"])
    x,y,z = np.indices(mask.shape)*50 + (np.array(offset)*50+1e-4*np.sqrt([1,2,3]))[:,None,None,None]
    radius = np.hypot(x-1600,z-1400)
    diff=((mask==1)&(z>700))!=((radius>=400)&(radius<600)&(y>=400)&(y<1600))
    assert mask[32,20,28]==0 and mask[42,20,28]==1
    deltas[key]=int(diff.sum())
    if diff.any():
        maximum=max(maximum,float(np.minimum(abs(radius-400),abs(radius-600))[diff].max()))
assert maximum<=deviation+1e-4
report = dict(passed=True,events=summary,unchanged_sha256=same,step_tube=dict(
    mismatched_samples=deltas,max_radial_distance_nm=maximum,deflection_nm=deviation),
    archives={"TubeDemo.zip":archive(book,"TubeDemo.zip"),
              "TubeFDTD-headless-2.0.zip":archive(root/"wire02/deploy","TubeFDTD-headless-2.0.zip")})
(out/"reopen.json").write_text(json.dumps(report,indent=2),encoding="utf8")
print(report)
