"""Geometric regression only. No CPU/GPU solver or remote access."""
from copy import deepcopy
import hashlib
import json
from pathlib import Path
import sys
import numpy as np

LOCAL = Path(__file__).resolve().parents[1]
sys.path.insert(0,str(LOCAL))
from common import Fault
from raster import Raster, OFFSETS

FIX = LOCAL.parent/"spec/fixtures"
sha = lambda p: hashlib.sha256(p.read_bytes()).hexdigest()
load = lambda p: json.loads(p.read_bytes())
out = Path(sys.argv[1]).resolve()
out.mkdir(parents=True,exist_ok=False)
cases = []


def check(name, scene, expected, axis=None, raw=False, directory=FIX):
    r = {"name":name,"expected":expected,"scene":deepcopy(scene)}
    cases.append(r)
    try:
        sample = Raster(scene,directory)
        warnings = [w for w in sample.warnings if "向间距" in w]
        r.update(status="warn" if warnings else "ok",warnings=warnings,
                 features={k:v for k,v in sample.features.items() if "向间距" in k})
        if raw:
            d = out/name
            d.mkdir()
            r["files"] = {}
            for k in OFFSETS:
                a = sample.sample(k)
                p = d/(k+".bin")
                p.write_bytes(a.tobytes())
                r["files"][k] = sha(p)
                if k!="center":
                    p = d/(k+"-eps.bin")
                    p.write_bytes(sample.eps[a].tobytes())
                    r["files"][p.name] = sha(p)
    except Fault as exc:
        r.update(status=exc.code, message=exc.message, field=exc.field)
    assert r["status"]==expected,(name,r["status"],expected,r.get("message"),r.get("warnings"))
    if axis and expected!="ok":
        msg=r["message"] if "message" in r else r["warnings"][0]
        assert "lower" in msg and "upper" in msg and (axis+" 向间距") in msg,(name,msg)


def box(n, low=(400,700,400), high=(2800,1300,600)):
    n.update(kind="box",geometry={"lo_nm":list(low),"hi_nm":list(high)})
    return n


def pair(gap, kind="mesh"):
    s = load(FIX/"imported.json")
    del s["assembly"]
    lower = s["nodes"][2]
    lower.update(id="lower",parent=None)
    lower["transform"]["translation_nm"]=[0,0,10]
    upper = deepcopy(lower)
    upper["id"]="upper"
    upper["transform"]["translation_nm"]=[0,0,210+gap]
    if kind in ("mixed","box"):
        box(lower)
    if kind=="box":
        box(upper)
    s["nodes"]=[lower,upper]
    return s


def tilt(node, degrees, scale, from_pt, to_pt):
    t = np.radians(degrees)
    c,s = np.cos(t),np.sin(t)
    a = np.array([[c,0,s],[0,1,0],[-s,0,c]])*np.asarray(scale)
    node["transform"] = dict(translation_nm=(np.array(to_pt)-a@from_pt).tolist(),
                             rotation_xyzw=[0.,float(np.sin(t/2)),0.,float(np.cos(t/2))],scale=scale)


def test():
    for kind in ("mesh","mixed","box"):
        for gap in (0,5,99.999,100,125,150,151):
            expected = "ok" if gap==0 or gap>150 else "warn" if gap>=100 else "TOO_THIN"
            for axis in "XYZ":
                scene = pair(gap,kind)
                for n in scene["nodes"]:
                    # Use a smaller footprint to allow the 90° rotation into Z.
                    z = n["transform"]["translation_nm"][2]
                    if axis=="X":
                        tilt(n,90,[.5,1,1],[1600,1000,400],[700+z,1000,1200])
                    elif axis=="Y":
                        n["transform"].update(rotation_xyzw=[-1,0,0,1],translation_nm=[0,200+z,2200])
                check(f"{kind}-{axis}-{gap}",scene,expected,axis,
                      raw=kind=="mesh" and axis=="Z" and gap in (100,125,150))
            # Common nonuniformly scaled, rotated parent. The nominal gap
            # is measured along the world normal, not the raster axis.
            scene=pair(gap/1.25,kind)
            for n in scene["nodes"]:
                n["parent"]="stack"
            parent=deepcopy(load(FIX/"imported.json")["nodes"][0])
            parent.update(id="stack")
            tilt(parent,30,[.65,1.,1.25],[1600,1000,710],[1600,1000,1200])
            scene["nodes"].append(parent)
            check(f"{kind}-parent-{gap}",scene,expected)
            for angle in (20,30):
                scene=pair(0,kind)
                # The upper plate is hinged at its lowest edge. Gap=0 is
                # intentional line contact, not a separated pair of plates.
                tilt(scene["nodes"][1],angle,[.5,1.,1.],[2800,1000,400],[2100,1000,610+gap])
                check(f"{kind}-wedge-{angle}-{gap}",scene,expected,"Z")
        for fill in ("full","partial","off"):
            scene=pair(5,kind)
            bridge=box(deepcopy(scene["nodes"][0]),[400,700,510],[1600 if fill=="partial" else 2800,1300,710])
            bridge.update(id="bridge",material="oxide",priority=30,enabled=fill!="off")
            bridge["transform"]["translation_nm"]=[0,0,0]
            scene["nodes"].append(bridge)
            check(f"{kind}-fill-{fill}",scene,"ok" if fill=="full" else "TOO_THIN")
        for dy, expected in [(600,"ok"),(599.99,"TOO_THIN"),(700,"ok")]:
            scene=pair(5,kind)
            scene["nodes"][0]["transform"]["translation_nm"][1]=-300
            scene["nodes"][1]["transform"]["translation_nm"][1]=dy-300
            check(f"{kind}-projected-overlap-{dy}",scene,expected)
    for template in ("editable","imported"):
        scene=load(FIX/(template+".json"))
        check(template,scene,"warn",raw=True)
        del scene["assembly"]
        scene["nodes"]=[scene["nodes"][4],box(scene["nodes"][2],[1500,1605,1300],[1700,1805,1500])]
        scene["nodes"][1]["parent"]=None
        check(template+"-in-front-of-bore",scene,"ok",raw=True)
    for radius,name in [(0,"cylinder"),(100,"hollow_tube")]:
        for gap,expected in ((0,"ok"),(5,"TOO_THIN"),(100,"warn"),(150,"warn"),(155,"ok")):
            scene=pair(gap)
            n=scene["nodes"][1]
            geo=dict(axis="Z",center_nm=[1600,1000,710+gap],length_nm=200)
            geo.update(dict(outer_diameter_nm=500,wall_nm=radius) if radius else dict(diameter_nm=500))
            n.update(kind=name,geometry=geo)
            n["transform"]["translation_nm"]=[0,0,0]
            check(name+f"-cap-{gap}",scene,expected)
    for k in OFFSETS:
        assert (out/"editable"/(k+".bin")).read_bytes()==(out/"imported"/(k+".bin")).read_bytes()


passed=False
try:
    test()
    passed=True
finally:
    summary = {"raster_sha256":sha(LOCAL/"raster.py"),"test_sha256":sha(Path(__file__)),
               "passed":passed,"count":len(cases),"cases":cases}
    (out/"checks.json").write_text(json.dumps(summary,ensure_ascii=False,indent=2),encoding="utf8")
    print("passed",passed,"count",len(cases),"raster",summary["raster_sha256"])
