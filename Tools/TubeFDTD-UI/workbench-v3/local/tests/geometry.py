"""Independent analytical edges, real fixtures, booleans and malformed scenes."""
from copy import deepcopy
import hashlib
import json
import os
from pathlib import Path
import sys
import numpy as np

HERE = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(HERE))
from common import Fault
from raster import Raster, OFFSETS
spec = HERE.parent/"spec"
fixtures = spec/"fixtures"
load = lambda path:json.loads(path.read_bytes())
sha = lambda p:hashlib.sha256(p.read_bytes()).hexdigest()
root = Path(sys.argv[1]).resolve()
out = root / sys.argv[2]
out.mkdir(parents=True,exist_ok=False)
report = {}
editable, imported = (load(fixtures/(s+".json")) for s in ("editable","imported"))
assert sha(spec/"SHA256SUMS")=="c3e6ecd9a924514c0418073798b3770d5d797eae2f8ceb58b65d90ee7f2a74a6"
for line in (spec/"SHA256SUMS").read_text().splitlines():
    digest,name = line.split("  ")
    assert sha(spec/name)==digest
report["spec_files"] = len((spec/"SHA256SUMS").read_bytes().splitlines())


def sample(scene, source=fixtures):
    r = Raster(scene,source)
    return {k:r.sample(k) for k in OFFSETS}


def equal(test, expected, label):
    diffs = {key:int((expected[key]!=test[key]).sum()) for key in expected}
    report[label] = diffs
    assert not any(diffs.values()), (label,diffs)


def asset(scene, name, file, unit="um"):
    import shutil
    folder = out/"assets"/sha(file)
    folder.mkdir(parents=True,exist_ok=True)
    path = folder/file.name
    if not path.exists():
        shutil.copyfile(file,path)
    node = next(n for n in scene["nodes"] if n["id"]==name)
    geo = deepcopy(imported["nodes"][2]["geometry"])
    geo.update(path=path.relative_to(out).as_posix(),unit=unit,sha256=sha(path),
               unit_basis="metadata" if unit is None else "explicit")
    node.update(kind="mesh",geometry=geo)
    return node


def negative(tag, change, reason, template=editable):
    scene = deepcopy(template)
    change(scene,scene["nodes"],scene["physics"])
    try:
        sample(scene)
    except Fault as exc:
        assert exc.code==reason, (tag, exc.code, exc)
        report.setdefault("rejected",{})[tag] = [exc.code, str(exc)]
    else:
        raise AssertionError(tag)


def main():
    native = sample(editable)
    actual = sample(imported)
    # Derive sample coordinates and test all materials independently.
    geom = load(fixtures/"geometry.json")
    tol = 0.0001
    margin = 600*(1-np.cos(np.pi/128))
    assert margin<=.181
    report.update(chord_error_nm=margin, comparison={}, probes=[])
    for k,off in geom["offsets_cells"].items():
        xyz = np.indices((64,40,48),dtype=float)*50 + np.array(off)[:,None,None,None]*50
        x,y,z = xyz + tol*np.sqrt([1.,2.,3.])[:,None,None,None]
        rho = np.hypot(x-1600,z-1400)
        tube = (rho<600)&(rho>=400)&(y>=400)&(y<1600)
        base = (x>=400)&(x<2800)&(y>=250)&(y<1750)&(z>=200)&(z<400)
        strip = (x>=400)&(x<2800)&(y>=700)&(y<1300)
        core = strip&(z>=400)&(z<600)
        cap = strip&(z>=600)&(z<700)
        expected = (base|cap)*2 + (tube|core)
        assert np.array_equal(expected,native[k])
        mismatch = expected!=actual[k]
        near = np.minimum.reduce([abs(rho-400),abs(rho-600),abs(y-400),abs(y-1600)])
        assert np.all(near[mismatch] <= 0.2)
        report["comparison"][k] = dict(differing=int(mismatch.sum()),ijk=np.argwhere(mismatch).tolist(),
                                        n_tube=int((actual[k][z>=799]==1).sum()),
                                        n_analytic=int(tube.sum()), total=int(tube.size))
        for probe in geom["probes"]:
            idx = tuple(probe["ijk"])
            which = ("tube.obj" if z[idx]>799 else "box.stl") if actual[k][idx]==1 else None
            assert which == probe["inside"], (k,idx,which)
            report["probes"].append([k,probe["name"],which])
        # Each Y section throughout the bore must have air along the axis,
        # no filled interior points and a closed wall (sampled on every radial line).
        in_y = (y>=400)&(y<1600)
        assert np.all(actual[k][(rho<399.8)&in_y&(z>700)]==0)
        assert np.all(actual[k][(rho>400.2)&(rho<599.8)&in_y]==1)
        assert np.all(actual[k][(z>=700)&(z<799)]==0)
        for j in np.flatnonzero(in_y[0,:,0]):
            for band in (actual[k][:,j,28],actual[k][32,j,15:]):
                one = band==1
                edges = np.diff(np.r_[False,one,False].astype(int))
                widths = np.where(edges==-1)[0]-np.where(edges==1)[0]
                assert len(widths)==2 and np.all(widths==4), (k,j,widths)
    volume = report["comparison"]["center"]["n_tube"]*.05**3
    exact = geom["assets"][0]["volume_um3"]
    report.update(volume_um3=volume, mesh_volume_um3=exact, volume_relative_error=(volume-exact)/exact,
                  nominal_wall_grid_cells=4, inner_diameter_nm=800)
    assert abs(volume/exact-1)<.1
    # Recreate the binary and multi-object fixtures from the public ASCII solid.
    import struct
    mesh = out/"variants"
    mesh.mkdir()
    points = [tuple(map(float, line.split()[1:]))
              for line in (fixtures/"box.stl").read_text().splitlines()
              if line.strip().startswith("vertex ")]
    triangles = [points[i:i+3] for i in range(0,len(points),3)]
    for filename, scale in [("box-bin.stl",1), ("box-bin-nm.stl",1000)]:
        with (mesh/filename).open("xb") as stream:
            stream.write(struct.pack("<80sI", b"box", len(triangles)))
            for tri in triangles:
                stream.write(struct.pack("<12fH",0,0,0,*(v*scale for p in tri for v in p),0))
    vertices = list(dict.fromkeys(points))
    def obj(index):
        rows = [f"o core{index}"]
        rows += [f"v {x+index*5} {y} {z}" for x,y,z in vertices]
        for tri in triangles:
            rows.append("f "+" ".join(str(1+vertices.index(p)+index*len(vertices)) for p in tri))
        return "\n".join(rows)+"\n"
    (mesh/"box.obj").write_text(obj(0),encoding="ascii")
    (mesh/"multi.obj").write_text(obj(0)+obj(1),encoding="ascii")
    cad = HERE.parent/"Examples/CAD"
    boxes = [(fixtures/"box.stl","um"),(mesh/"box-bin.stl","um"),
             (mesh/"box-bin-nm.stl","nm"),(mesh/"box.obj","um"),
             (mesh/"multi.obj","um"),(cad/"box.step",None),(cad/"box.stp",None)]
    for file,unit in boxes:
        scene = deepcopy(editable)
        asset(scene,"core",file,unit)
        equal(sample(scene,out),native,file.name)
    scene = deepcopy(editable)
    n = scene["nodes"]
    tube = n[-1]
    for name,dia in (("outer",1200),("inner",800)):
        cyl = deepcopy(tube)
        cyl.update(kind="cylinder",id=name,geometry=dict(axis="Y",center_nm=[1600,1000,1400],
                                                         diameter_nm=dia,length_nm=1200))
        n.append(cyl)
    tube.update(kind="boolean",geometry=dict(op="difference",operands=["outer","inner"]))
    equal(sample(scene),native,"hollow_difference")
    for op in ("union","intersection"):
        s = deepcopy(editable)
        nodes = s["nodes"]
        core = nodes[2]
        left,right = deepcopy(core),deepcopy(core)
        left["id"], right["id"] = "west","east"
        if op=="union":
            left["geometry"]["hi_nm"][0]=1700
            right["geometry"]["lo_nm"][0]=1600
        else:
            left["geometry"]["hi_nm"][0]=2850
            right["geometry"]["lo_nm"][0]=350
        nodes.extend([left,right])
        core.update(kind="boolean",geometry=dict(op=op,operands=["west","east"]))
        equal(sample(s),native,op)
    for hidden in ("bus","tube"):
        scene = deepcopy(editable)
        next(n for n in scene["nodes"] if n["id"]==hidden)["visible"]=False
        equal(sample(scene),native,"hide_"+hidden)
    scene["nodes"][0]["enabled"]=False
    only = sample(scene)
    assert all((v[:,:,:15]==0).all() for v in only.values())
    scene = deepcopy(editable)
    scene.pop("assembly")
    node = scene["nodes"][2]
    node["geometry"]["lo_nm"][2] -= 100
    shifted = sample(scene)
    assert shifted["center"][10,18,7]==1 and shifted["center"][10,18,5]==2
    # A rotated, translated and scaled parent maps a local cube into the target box.
    n = scene["nodes"]
    n[0]["transform"].update(rotation_xyzw=[0,0,1,1],translation_nm=[2800,700,400],scale=[600,2400,200])
    n[2]["geometry"].update(lo_nm=[0,0,0],hi_nm=[1,1,1])
    for i in (1,3):
        n[i]["parent"]=None
    equal(sample(scene),native,"rotated_parent")
    negative("overlap",lambda s,n,p:n[2].update(priority=10,geometry=dict(
        lo_nm=[400,700,300],hi_nm=[2800,1300,600])),"MATERIAL_CONFLICT")
    negative("material",lambda s,n,p:n[2].update(material=None),"MISSING_MATERIAL")
    negative("wall",lambda s,n,p:n[4]["geometry"].update(wall_nm=90),"TOO_THIN")
    negative("air",lambda s,n,p:(n[4]["geometry"]["center_nm"].__setitem__(2,1375),
                                s["assembly"].update(external_gap_nm=75)),"TOO_THIN")
    negative("film",lambda s,n,p:n[1]["geometry"]["lo_nm"].__setitem__(2,330),"TOO_THIN")
    negative("into_pml",lambda s,n,p:n[1]["geometry"]["lo_nm"].__setitem__(2,100),"OUT_OF_DOMAIN")
    negative("duplicate",lambda s,n,p:n[4].update(id="core"),"UNSUPPORTED")
    negative("cycle",lambda s,n,p:n[0].update(parent="bus"),"UNSUPPORTED")
    negative("stale",lambda s,n,p:n[4]["geometry"].update(sha256="0"*64),"HASH",imported)
    negative("unit",lambda s,n,p:n[2]["geometry"].update(unit=None),"UNIT_REQUIRED",imported)
    negative("absent",lambda s,n,p:n[2]["geometry"].update(path="absent.stl"),"INCOMPLETE",imported)
    negative("outside",lambda s,n,p:n[2]["geometry"].update(path="../fixtures/box.stl"),"UNSUPPORTED",imported)
    print("PASS",report["comparison"],report["volume_relative_error"],len(report["probes"]),"probes")


if __name__ == "__main__":
    try:
        main()
        report["passed"]=True
    finally:
        (out/"geometry.json").write_text(json.dumps(report,indent=2,ensure_ascii=False),encoding="utf8")
