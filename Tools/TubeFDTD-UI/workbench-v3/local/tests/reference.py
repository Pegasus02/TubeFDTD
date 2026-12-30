"""Independent direct rc1 solve and comparison for the approved four-engine fixture.

Run on a main stdio.py real directory. Additional verified result folders can
be compared on the same command line, e.g. remote CPU and GPU after integration.
No adapter, worker or CAD modules imported.
"""
import hashlib
import json
import math
import os
from pathlib import Path
import sys
for var in ("OMP_NUM_THREADS","OPENBLAS_NUM_THREADS","MKL_NUM_THREADS"):
    os.environ[var]="1"
import numpy as np
here = Path(__file__).resolve().parents[1]
sys.path.insert(0,str(here.parents[2]/"TubeFDTD-rc1/src"))
from tube_fdtd import Grid, PML, Solver
from tube_fdtd.monitors import Spectrum

read = lambda p:json.loads(p.read_bytes())
digest = lambda p:hashlib.sha256(p.read_bytes()).hexdigest()
points = ((13,17,9),(32,21,17),(42,19,28),(50,23,11))
cut = {"XY":np.s_[:,:,10],"XZ":np.s_[:,19,:],"YZ":np.s_[50,:,:]}
fields = ("e.bin","z0h.bin","out.e.bin","out.h.bin")
limits = (2e-6,2e-6,3e-20,8e-23)
reuse = sys.argv[1]=="--reuse"
root = Path(sys.argv[2 if reuse else 1]).resolve()
out = Path(sys.argv[3]).resolve() if reuse else root/sys.argv[2]
out.mkdir(exist_ok=False)
base = Path(sys.argv[4]).resolve() if reuse else root/"prepared/bundle"
bundle = read(base/"input.json")
p = bundle["physics"]
assert p==read(here.parent/"spec/fixtures/imported.json")["physics"]
assert digest(base/"eps.bin")==bundle["eps"]["sha256"]
h = 50 / 1e9
grid = Grid(*([h]*n for n in (64,40,48)),courant=.9,x_order=2,x_closure="legacy")
report = dict(input_sha256=digest(base/"input.json"),eps_sha256=digest(base/"eps.bin"),
              dt_s=grid.dt,steps=160,physical_acceptance="not_performed",
              reference={},comparisons={},passed=False)
refs = report["reference"]
checks = report["comparisons"]


def direct():
    eps = np.fromfile(base/"eps.bin","<f4").reshape(3,64,40,48).astype("f8")
    core = Solver(grid,eps_r=eps,backend="numpy",dtype=np.float64,
                  pml=PML((3,3,3),3,1.e-9,2.e12),optimized=False)
    f = 299792458.0 / 1.55e-6
    assert f == p["source"]["frequency_hz"] == p["monitors"][0]["frequencies_hz"][0]
    plane = Spectrum(grid,(slice(50,51),slice(5,35),slice(5,43)),[f])
    # Independent source and integration order. Inject after each whole step,
    # then explicitly sample the resulting E(n), H(n-1/2) pair.
    n = np.arange(1,161,dtype="f8")
    waveform = np.exp(-((n-32)**2)/128)*np.cos((n-32)*(2*np.pi*f*grid.dt))
    waveform.tofile(out/"source.f64")
    for term in waveform:
        core.step()
        core.e[1,12,19,10]+=term
        plane.sample(core)
    assert core.steps==plane.count==160 and plane.first_step==1
    for key,arr in zip(fields,(core.e,core.h,*plane.result())):
        assert np.isfinite(arr).all()
        arr.tofile(out/key)
        refs[key] = dict(dtype=arr.dtype.str,shape=list(arr.shape),sha256=digest(out/key))
    refs["flux"] = float(plane.flux(0)[0])
    return {key:np.fromfile(out/key,refs[key]["dtype"]).reshape(refs[key]["shape"]) for key in fields}


def read_arrays(path, changed=False):
    manifest = read(path/"result.json")
    ref = root/"modified/bundle" if changed else base
    assert manifest["input_sha256"]==digest(ref/"input.json")
    assert manifest["eps_sha256"]==digest(ref/"eps.bin")
    assert manifest["dt_s"]==grid.dt and manifest["steps_done"]==160
    record = manifest["monitor"][0]
    assert all(record[k]==v for k,v in p["monitors"][0].items())
    assert (record["e_time"],record["h_time"],record["time_unit"],record["normal"],record["window"],
            record["sample_count"],record["first_step"])==("n","n-1/2","dt","+X","rectangular",160,1)
    arrays = {}
    for data in manifest["arrays"]:
        name = data["file"]
        assert name in fields and data["sha256"]==digest(path/name) and data["shape"]==refs[name]["shape"]
        arrays[name] = np.fromfile(path/name,data["dtype"]).reshape(data["shape"])
        assert np.isfinite(arrays[name]).all()
    return arrays,manifest


def cells(arrays):
    e,hfield = arrays["out.e.bin"][0],arrays["out.h.bin"][0]
    return 0.5*(e[1]*hfield[2].conj()-e[2]*hfield[1].conj()).real*h*h


def error(x,y,a,r):
    diff = abs(x-y)
    i = np.unravel_index(diff.argmax(),diff.shape)
    rel_l2 = float(np.linalg.norm(diff.ravel())/max(np.linalg.norm(y.ravel()),math.sqrt(y.size)*a/r))
    worst = float(np.max(diff/(a+r*abs(y))))
    return dict(max_abs=float(diff[i]),worst_abs_at=list(map(int,i)),
                pointwise_fraction=worst,l2=rel_l2,l2_fraction=rel_l2/r,
                passed=worst<=1 and rel_l2<=r)


def compare(title, sample, reference, manifest):
    wide=manifest["precision"]=="fp64"
    scale = 1e-6 if wide else 1.
    r = 1e-10 if wide else 5e-4
    checks[title] = result = dict(r=r,fields={},engine=manifest["engine"],precision=manifest["precision"])
    allstats = []
    for idx,name in enumerate(fields):
        x,y=sample[name],reference[name]
        a = limits[idx]*scale
        stats = {}
        if idx<2:
            for c in range(3):
                vx,vy=x[c],y[c]
                for plane,sl in cut.items():
                    stats[f"{c}_{plane}"]=error(vx[sl],vy[sl],a,r)
                stats[f"{c}_points"]=error(np.array([vx[t] for t in points]),np.array([vy[t] for t in points]),a,r)
                stats[f"{c}_points"].update(values=[float(vx[t]) for t in points],
                                             reference=[float(vy[t]) for t in points])
        else:
            for c in range(3):
                stats[f"{c}_complex"]=error(x[0,c],y[0,c],a,r)
        stats["all"]=error(x,y,a,r)
        allstats.extend(stats.values())
        result["fields"][name]=dict(a=a,tests=stats)
    value,expected = cells(sample),cells(reference)
    observed,ref = float(value.sum()),float(expected.sum())
    assert abs(observed-manifest["flux_w_s2"]["out"][0]) < 1e-14*float(abs(value).sum())+1e-65
    area_sum = float(abs(expected).sum())
    bound = scale*(.002*abs(ref)+1e-6*area_sum)+1e-60
    flux_ratio = abs(observed-ref)/bound
    result.update(flux=dict(expected=ref,observed=observed,absolute_sum=area_sum,bound=bound,
                            near_zero=abs(ref)<=1e-6*area_sum,threshold_fraction=flux_ratio),
                  max_point_fraction=max(t["pointwise_fraction"] for t in allstats),
                  max_l2_fraction=max(t["l2_fraction"] for t in allstats),
                  passed=all(t["passed"] for t in allstats) and flux_ratio<=1)
    print(title,result["passed"],result["max_point_fraction"],result["max_l2_fraction"],flux_ratio)
    return result["passed"]


def main():
    ref = direct()
    assert abs(float(cells(ref).sum())-refs["flux"])<1e-14*abs(refs["flux"])
    actual = {}
    for label,folder in [("cpu",root/"cpu"),("gpu",root/"gpu"),("cpu64",root/"cpu64"),
                          *[(f"extra{i}",Path(p)) for i,p in enumerate(sys.argv[3:])]]:
        values,meta = read_arrays(folder)
        compare(label+"_direct",values,ref,meta)
        if label!="cpu" and meta["precision"]=="fp32":
            compare(label+"_cpu",values,actual["cpu"],meta)
        actual[label]=values
    altered,m=read_arrays(root/"changed",True)
    sensitivity = {}
    for name in fields[:2]:
        for c in range(3):
            for plane,sl in cut.items():
                a,b=altered[name][c][sl],actual["cpu"][name][c][sl]
                sensitivity[f"{name}_{c}_{plane}"]=error(a,b,2e-6,5e-4)
    report.update(sensitivity=sensitivity, changed_flux=m["flux_w_s2"]["out"][0],
                  max_changed_l2_fraction=max(t["l2_fraction"] for t in sensitivity.values()))
    print("change L2 / limit",report["max_changed_l2_fraction"])
    assert report["max_changed_l2_fraction"]>10 and all(x["passed"] for x in checks.values())
    report["passed"]=True


def compare_saved():
    """Use the audited FP64 arrays for the same physics and eps; never synthesize a job."""
    original = read(root/"comparison.json")
    assert original["passed"] and original["eps_sha256"]==report["eps_sha256"]
    assert original["dt_s"]==report["dt_s"] and original["steps"]==p["steps"]
    assert read(root.parent/"prepared/bundle/input.json")["kernel_commit"]==bundle["kernel_commit"]
    refs.update(original["reference"])
    saved = {}
    for name in fields:
        assert digest(root/name)==refs[name]["sha256"]
        saved[name]=np.fromfile(root/name,refs[name]["dtype"]).reshape(refs[name]["shape"])
    actual={}
    for directory in map(Path,sys.argv[5:]):
        arrays,meta=read_arrays(directory)
        assert meta["precision"]=="fp32"
        engine=meta["engine"]
        assert engine in ("local.cpu","local.gpu","remote.cpu","remote.gpu") and engine not in actual
        assert all(meta["versions"][k]==bundle[k] for k in ("kernel_commit","worker_sha256","adapter_manifest_sha256"))
        actual[engine]=(arrays,meta)
        compare(engine+"_direct",arrays,saved,meta)
    assert "local.cpu" in actual
    for engine,(arrays,meta) in actual.items():
        if engine!="local.cpu":
            compare(engine+"_cpu",arrays,actual["local.cpu"][0],meta)
    report["engines_compared"]=list(actual)
    report["reference_reused"]=True
    report["passed"]=all(row["passed"] for row in checks.values())
    assert report["passed"]


if __name__=="__main__":
    try:
        compare_saved() if reuse else main()
    finally:
        (out/"comparison.json").write_text(json.dumps(report,indent=2,allow_nan=False),encoding="utf8")
