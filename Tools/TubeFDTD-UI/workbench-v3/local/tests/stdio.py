"""Real subprocess interface test. Always create a fresh, private work directory."""
import argparse
from copy import deepcopy
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import time
import uuid
import numpy as np

HERE = Path(__file__).resolve().parents[1]
FIX = HERE.parent/"spec/fixtures"
PY = [sys.executable,"-I","-B","-X","utf8"]
ENTRY = "mac_worker.py" if sys.platform == "darwin" else "worker.py"
WORKER = [*PY,str(HERE/ENTRY),"--stdio"]
read = lambda p:json.loads(p.read_bytes())
pack = lambda x:(json.dumps(x,ensure_ascii=False,allow_nan=False)+"\n").encode()
digest = lambda path:hashlib.sha256(path.read_bytes()).hexdigest()
TARGETS = read(FIX/"targets.json")
summary = []


def request(cwd, op, body, expect=None, prefix="", cancel=False, worker=WORKER, raw=None):
    rid = "r"+uuid.uuid4().hex
    query = dict(v=2,id=rid,op=op,body=body)
    line = pack(query) if raw is None else raw
    path = lambda name:cwd/(prefix+name)
    with path("request.json").open("xb") as f:
        f.write(line)
    events = []
    t = time.monotonic()
    with path("events.jsonl").open("xb") as log, path("stderr.log").open("xb") as err:
        with subprocess.Popen(worker,cwd=cwd,stdin=subprocess.PIPE,stdout=subprocess.PIPE,stderr=err) as proc:
            with proc.stdin:
                proc.stdin.write(line)
            for row in proc.stdout:
                log.write(row)
                evt = json.loads(row)
                assert len(row)<=1<<20 and evt["seq"]==len(events)+1 and evt["v"]==2
                assert raw or (evt["id"]==rid and evt["run_id"]==body.get("run_id"))
                events.append(evt)
                if cancel and evt["type"]=="progress" and not (cwd/"cancel.request").exists():
                    (cwd/"cancel.tmp").write_bytes(b"")
                    (cwd/"cancel.tmp").replace(cwd/"cancel.request")
            rc = proc.wait(timeout=15)
    path("exit.json").write_bytes(pack(dict(code=rc,elapsed_s=time.monotonic()-t)))
    last = events[-1]
    reply = last["body"]
    print(cwd.name,prefix+op,rc,reply.get("state",reply.get("code",last["type"])),flush=True)
    if expect:
        assert rc!=0 and last["type"]=="error" and reply["code"]==expect, last
        assert reply["hint"]
    else:
        assert rc==0 and not any(e["type"]=="error" for e in events),events
    summary.append([cwd.name,prefix+op,rc,reply.get("state",reply.get("code",last["type"]))])
    return reply,events


def verify(cwd, body, events, response):
    data = read(cwd/"result.json")
    target = body["target"]
    assert events[-1]["type"]=="state" and response["state"]=="exported"
    assert response["manifest_sha256"]==digest(cwd/"result.json")
    assert [x["body"]["state"] for x in events if x["type"]=="state"]==[
        "checked","running","solver_exited","exporting","exported"]
    assert [e["body"]["step"] for e in events if e["type"]=="progress"]==list(range(8,161,8))
    assert data["id"]==events[0]["id"] and data["run_id"]==body["run_id"]
    assert data["input_sha256"]==body["input_sha256"]==digest(cwd/"bundle/input.json")
    assert data["eps_sha256"]==digest(cwd/"bundle/eps.bin")
    assert data["engine"]==target["engine"] and data["precision"]==target["precision"]
    assert data["device"]["index"]==target["device_index"]
    assert data["backend"]==("numpy" if target["device_index"] is None else "cuda")
    assert data["steps_done"]==160 and data["physical_acceptance"]=="not_performed"
    mon = data["monitor"][0]
    assert (mon["e_time"],mon["h_time"],mon["time_unit"],mon["first_step"],mon["sample_count"])==("n","n-1/2","dt",1,160)
    assert all(read(cwd/"bundle/input.json")[k]==data["versions"][k] for k in
               ("kernel_commit","worker_sha256","adapter_manifest_sha256"))
    expected = read(FIX/"protocol.json")["expected_files"]
    assert len(expected)==len(data["arrays"])
    for (name,dtype,shape),record in zip(expected,data["arrays"]):
        if target["precision"]=="fp64" and dtype=="<f4":
            dtype="<f8"
        assert record["file"]==name and record["dtype"]==dtype and record["shape"]==shape
        assert record["order"]=="C" and record["axes"]==("CXYZ" if len(shape)==4 else "FCXYZ")
        assert digest(cwd/name)==record["sha256"] and (cwd/name).stat().st_size==record["bytes"]
        a = np.fromfile(cwd/name,dtype).reshape(shape)
        assert np.isfinite(a).all() and np.abs(a).max()>0
    assert not list(cwd.glob("*.part"))
    (cwd/"verification.json").write_bytes(pack(dict(complete=True,manifest_sha256=digest(cwd/"result.json"),
                                                        exit_code=0,physical_acceptance="not_performed")))


def prepare(base, scene=None):
    base.mkdir()
    for file in ("tube.obj","box.stl"):
        shutil.copyfile(FIX/file,base/file)
    project = base/"project.json"
    if scene is None:
        shutil.copyfile(FIX/"imported.json",project)
    else:
        project.write_bytes(pack(scene))
    body,_ = request(base,"prepare",dict(project="project.json"))
    frozen = read(base/"bundle/input.json")
    assert digest(project)==frozen["scene_sha256"]
    assert body["input_sha256"]==digest(base/"bundle/input.json") and body["eps_sha256"]==digest(base/"bundle/eps.bin")
    preview = read(base/body["preview"])
    eps = np.fromfile(base/"bundle/eps.bin","<f4").reshape(frozen["eps"]["shape"])
    for i,k in enumerate(("Ex","Ey","Ez")):
        file = base/preview[k]
        assert digest(file)==preview["sha256"][k]
        labels = np.fromfile(file,"<u4").reshape(eps.shape[1:])
        values = np.array([m["eps_r"] for m in preview["materials"]],"<f4")
        assert np.array_equal(values[labels],eps[i])
    return body,eps


def launch(root, base, name, target, cancel=False, worker=WORKER):
    cwd = root/name
    cwd.mkdir()
    shutil.copytree(base/"bundle",cwd/"bundle")
    query = dict(bundle="bundle",input_sha256=digest(cwd/"bundle/input.json"),target=target)
    pre,_ = request(cwd,"preflight",query,prefix="check-",worker=worker)
    assert pre["target"]==target and pre["eps_sha256"]==digest(cwd/"bundle/eps.bin")
    body = dict(**query,run_id=str(uuid.uuid4()),ticket=pre["ticket"])
    reply,events = request(cwd,"launch",body,cancel=cancel,worker=worker)
    if cancel:
        progressed = [e["body"]["step"] for e in events if e["type"]=="progress"]
        assert progressed and progressed[-1]<=16 and reply["state"]=="cancelled",events
        assert not (cwd/"result.json").exists()
    else:
        verify(cwd,body,events,reply)
    return body


def real(root):
    cap = root/"devices"
    cap.mkdir()
    _,ev = request(cap,"capabilities",{})
    assert len(ev)==2 and all(e["body"]["available"] for e in ev)
    base = root/"prepared"
    prepared,eps = prepare(base)
    assert digest(base/"project.json")==digest(FIX/"imported.json")
    assert set(np.unique(eps))==set(np.array([1,2.1025,4],"<f4"))
    scene = read(base/"project.json")
    # Change only the material of the imported wall. Keep the core intact.
    scene["nodes"][-1]["material"]="oxide"
    modified,new = prepare(root/"modified",scene)
    assert modified["input_sha256"]!=prepared["input_sha256"] and modified["eps_sha256"]!=prepared["eps_sha256"]
    for c,offset in enumerate(((.5,0,0),(0,.5,0),(0,0,.5))):
        x,y,z = np.indices(eps.shape[1:])*50 + (np.array(offset)*50+1e-4*np.sqrt([1,2,3]))[:,None,None,None]
        radius = np.hypot(x-1600,z-1400)
        shell = (radius>=400)&(radius<600)&(y>=400)&(y<1600)
        assert np.array_equal(eps[c]!=new[c],shell)
        assert np.all(eps[c][shell]==4) and np.all(new[c][shell]==np.float32(2.1025))
    (root/"material-change.json").write_bytes(pack(dict(changed_edges=int((eps!=new).sum()),
            by_component=[int((a!=b).sum()) for a,b in zip(eps,new)],outside_wall=0)))
    cpu = launch(root,base,"cpu",TARGETS[0])
    launch(root,base,"gpu",TARGETS[1])
    launch(root,base,"cpu64",dict(TARGETS[0],precision="fp64"))
    launch(root,root/"modified","changed",TARGETS[0])
    for i in (0,1):
        launch(root,base,"cancel"+str(i),TARGETS[i],True)
    # A fresh directory and clean interpreter with only deployed modules.
    staged = [*PY,str(root/"deploy/local/worker.py"),"--stdio"]
    launch(root,base,"stage-cancel",TARGETS[0],True,staged)
    request(root/"cpu","launch",cpu,"STALE","duplicate-")
    bad = root/"refusals"
    bad.mkdir()
    shutil.copytree(base/"bundle",bad/"bundle")
    pre = {k:cpu[k] for k in ("input_sha256","target","bundle")}
    request(bad,"launch",dict(cpu,ticket=cpu["ticket"]+"0"),"STALE","ticket-")
    request(bad,"launch",dict(cpu,target=dict(TARGETS[0],precision="fp64")),"STALE","reuse-")
    request(bad,"preflight",dict(pre,target=dict(TARGETS[1],precision="fp64")),"UNSUPPORTED","precision-")
    request(bad,"preflight",dict(pre,target=dict(TARGETS[1],device_index=99)),"NO_DEVICE","device-")
    request(bad,"preflight",dict(pre,target=TARGETS[2]),"NO_QUOTA","allocation-")
    request(bad,"preflight",dict(pre,fixture_only=True),"UNSUPPORTED","fixture-")
    request(bad,"preflight",dict(pre,bundle="../prepared/bundle"),"UNSUPPORTED","escape-")
    request(bad,"preflight",dict(pre,input_sha256="f"*64),"HASH","wrong-")
    request(bad,"capabilities",{},"UNSUPPORTED","key-",raw=b'{"v":2,"v":2}\n')
    request(bad,"capabilities",{},"UNSUPPORTED","numeric-",raw=b'{"v":NaN}\n')
    bad_eps = bad/"bundle/eps.bin"
    damaged=bytearray(bad_eps.read_bytes())
    damaged[0]^=1
    bad_eps.write_bytes(damaged)
    request(bad,"launch",cpu,"HASH","damage-")
    assert not (bad/"result.json").exists()


def imports(root,fixtures):
    for fname,unit,reason in [
        ("box.step",None,None),("box.stp",None,None),("tube.stp",None,None),
        ("assembly.step",None,None),("mixed-two.step",None,None),
        ("open.step",None,"OPEN_SHELL"),("missing.step",None,"UNIT_REQUIRED"),
        ("box-bin.stl","um",None),("multi.obj","um",None),("box.stl","um",None),
        ("tube.obj","um",None),("tube.obj",None,"UNIT_REQUIRED"),("open.obj","um","OPEN_SHELL"),
        ("intersect.obj","um","SELF_INTERSECTION"),("oversize.stl","um","BUDGET")]:
        f = next(p/fname for p in (FIX,fixtures/"cad",fixtures/"mesh") if (p/fname).exists())
        cwd = root/(fname+("-reject" if reason else ""))
        cwd.mkdir()
        shutil.copyfile(f,cwd/fname)
        body,_ = request(cwd,"import",dict(path=fname,unit=unit,up="+Z",chord_nm=6.25),reason)
        assert digest(f)==digest(cwd/fname)
        if reason:
            assert not (cwd/"import.json").exists()
            continue
        meta = read(cwd/body["manifest"])
        assert meta["source_sha256"]==digest(f)
        for part in meta["objects"]:
            assert digest(cwd/part["mesh"])==part["sha256"]
        if fname in ("assembly.step","mixed-two.step"):
            assert len(meta["objects"])>=2 and meta["groups"]
        if fname=="assembly.step":
            scene = read(FIX/"imported.json")
            scene.pop("assembly")
            scene["physics"]["grid"]["shape"]=[72,84,48]
            nodes = []
            for part in meta["objects"]:
                item = deepcopy(scene["nodes"][2])
                item.update(id=part["id"],parent=None,transform=part["transform"])
                item["geometry"].update(path=fname,unit=None,unit_basis="metadata",sha256=digest(f),
                                        object_index=part["object_index"],chord_nm=6.25)
                nodes.append(item)
            scene["nodes"]=nodes
            (cwd/"project.json").write_bytes(pack(scene))
            request(cwd,"prepare",dict(project="project.json"),prefix="scene-")
            view=read(cwd/"preview.json")
            for part in meta["objects"]:
                assert np.allclose(view["bounds_nm"][part["id"]],part["aabb_nm"],atol=1e-6,rtol=0)
        if fname.startswith("box"):
            assert np.allclose(meta["objects"][0]["aabb_nm"],[[400,700,400],[2800,1300,600]],rtol=0,atol=.001)


if __name__=="__main__":
    parser=argparse.ArgumentParser()
    parser.add_argument("suite",choices=["real","imports"])
    parser.add_argument("evidence",type=Path)
    parser.add_argument("round")
    opt=parser.parse_args()
    root=opt.evidence.resolve()/opt.round
    root.mkdir(parents=True,exist_ok=False)
    result=dict(worker=digest(HERE/"worker.py"),adapter=digest(HERE/"adapter.json"),events=summary,passed=False)
    try:
        if opt.suite=="real":
            subprocess.run([*PY,str(HERE/"deploy.py"),"--stage",str(root/"deploy")],check=True)
            real(root)
        else:
            imports(root,opt.evidence.resolve())
        result["passed"]=True
        print("PASS",len(summary))
    finally:
        (root/"suite.json").write_text(json.dumps(result,indent=2),encoding="utf8")
