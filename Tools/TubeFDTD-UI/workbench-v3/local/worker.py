"""TubeFDTD 2.0. One isolated invocation per request; stdout is JSONL only."""
import math
import os
from pathlib import Path
import re
import subprocess
import sys
import time
import uuid

HERE = Path(__file__).resolve().parent
KERNEL = next((p for p in (HERE/"src", HERE.parent/"TubeFDTD-rc1/src",
                           HERE.parents[2]/"TubeFDTD-rc1/src") if (p/"tube_fdtd").is_dir()),
              HERE/"src")
sys.path[:0] = [str(HERE),str(KERNEL)]
for key in ("MKL_NUM_THREADS","OPENBLAS_NUM_THREADS","OMP_NUM_THREADS","NUMEXPR_NUM_THREADS"):
    os.environ[key] = "1"
from common import Fault, sha, encode, decode, atomic, inside, read_limit

VERSION = "d0159fb6ce5824fdf5510d803454feb290904187"
LIMIT = 1 << 20
DIGEST = r"[0-9a-f]{64}"


def need(ok, message, field="", code="UNSUPPORTED", hint=""):
    if not ok:
        raise Fault(code, message, field, hint)


def identity(converter=False):
    manifest = read_limit(HERE/"adapter.json", LIMIT)
    meta = decode(manifest)
    need(meta["kernel_commit"] == VERSION, "需要重新核对 rc1 版本", "kernel_commit", "STALE")
    # The local and headless installations have the same sealed manifest.
    # The latter deliberately omits every CAD implementation file.
    for name, digest in meta["files"].items():
        if name in meta["local_only"] and not converter and (HERE/"src").is_dir():
            continue
        src = (KERNEL/name[4:]) if name.startswith("src/") else (HERE/name)
        need(src.is_file() and sha(src.read_bytes()) == digest,
             f"程序文件 {name} 与清单不符", "adapter", "STALE", "请核对部署版本并重新准备工程")
    return dict(kernel_commit=VERSION, worker_sha256=meta["files"]["worker.py"],
                adapter_manifest_sha256=sha(manifest))


def read_bundle(body, version):
    from engine import validate
    import numpy as np
    bundle = body["bundle"]
    need(isinstance(bundle, str), "需要提供数值包目录", "bundle")
    path = inside(bundle if bundle.endswith("/input.json") else bundle+"/input.json")
    raw = read_limit(path,LIMIT)
    need(sha(raw) == body["input_sha256"], "输入摘要不符", "input_sha256", "HASH")
    item = decode(raw)
    if "optical_scene" in item or item.get("physics",{}).get("source",{}).get("kind") == "electric_dipole":
        from optics import verify_bundle
        verify_bundle(item)
    need(item.keys() - {"optical_scene"} == {"schema","physics","assets_sha256","scene_sha256","eps",*version}
         and item["schema"]=="tube-input/2.0", "数值包字段或版本不匹配", "bundle")
    need(all(item[k] == v for k,v in version.items()), "适配器或内核已更新，请重新预检","bundle","STALE")
    need(re.fullmatch(DIGEST,item["scene_sha256"]) and
         all(re.fullmatch("[A-Za-z][A-Za-z0-9_-]{0,63}",k) and re.fullmatch(DIGEST,v)
             for k,v in item["assets_sha256"].items()), "场景或原文件摘要格式不正确", "bundle","HASH")
    validate(item["physics"])
    shape = [3, *item["physics"]["grid"]["shape"]]
    info = item["eps"]
    need(info == dict(file="eps.bin", dtype="<f4", order="C", shape=shape, sha256=info["sha256"]),
         "仅接受 <f4 CXYZ 电边网格", "eps","BAD_GRID")
    size = math.prod(shape)*4
    data = read_limit(inside("eps.bin",path.parent),size)
    need(len(data)==size and sha(data)==info["sha256"], "电边材料网格被修改或截断", "eps","HASH")
    eps = np.frombuffer(data, "<f4").reshape(shape)
    need(np.isfinite(eps).all() and eps.min()>=1, "介电常数必须是 ≥1 的有限值", "eps","MISSING_MATERIAL")
    if "optical_scene" in item and not item["assets_sha256"]:
        # For inline solids, reconstruct the edge array in the compute allocation.
        from raster import Raster, OFFSETS
        scene = decode(item["optical_scene"].encode())
        need(all(n["kind"] != "mesh" for n in scene["nodes"]), "未提供 CAD 摘要")
        raster = Raster(scene, path.parent)
        for i, field in enumerate(list(OFFSETS)[1:]):
            need(np.array_equal(raster.eps[raster.sample(field)],eps[i]),
                 "材料网格与光学工程不一致", "eps","HASH")
    return item,eps


def conversion(op, body):
    # Native CAD bindings run only in the disposable, memory-capped child.
    try:
        child = subprocess.run([sys.executable,"-I","-B","-X","utf8",str(HERE/"worker.py"),"--convert"],
                               input=encode(dict(op=op,body=body)), stdout=subprocess.PIPE,
                               stderr=subprocess.DEVNULL, timeout=120, check=False)
    except subprocess.TimeoutExpired as exc:
        raise Fault("BUDGET", "模型转换超过 120 秒", "project", "请分件或简化模型") from exc
    need(child.returncode==0 and len(child.stdout)<=LIMIT, "转换进程异常退出或超限",
         "project","INCOMPLETE","请检查几何、CAD 组件和资源占用")
    result = decode(child.stdout)
    if "error" in result:
        raise Fault(**result["error"])
    return result["event"],result["body"]


def slurm(engine):
    """An allocation is mandatory on the compute host, including CPU-only runs."""
    if engine.startswith("local."):
        need(not (HERE/"src").is_dir() or os.name == "nt", "无界面集群包只可在计算分配中运行", "target","NO_QUOTA")
        return dict(job_id=None, node=None, allocation=None)
    need(engine in ("remote.cpu","remote.gpu"), "未知引擎", "target")
    job = os.getenv("SLURM_JOB_ID","")
    node = os.getenv("SLURMD_NODENAME","")
    if not node:
        node = os.getenv("SLURM_JOB_NODELIST","")
    import socket
    current = socket.gethostname().split(".")[0]
    need(os.name=="posix" and re.fullmatch("[0-9]+",job) and node.split(".")[0] == current
         and os.getenv("SLURM_JOB_NUM_NODES","1") == "1"
         and os.getenv("SLURM_NTASKS","1") == "1"
         and os.getenv("SLURM_CPUS_PER_TASK","1") == "1",
         "需要在本轮单节点、单进程、单线程 Slurm 分配内执行", "target","NO_QUOTA")
    allocation = {k:os.getenv("SLURM_"+k.upper()) for k in
                  ("job_partition","cpus_per_task","job_num_nodes","ntasks","mem_per_node",
                   "mem_per_cpu","gpus_on_node","job_gpus","tres_per_node")}
    if engine.endswith(".gpu"):
        need(os.getenv("SLURM_GPUS_ON_NODE","1")=="1" and
             bool(os.getenv("CUDA_VISIBLE_DEVICES") or allocation["job_gpus"] or allocation["gpus_on_node"]),
             "需要 Slurm 明确分配一张 GPU","target","NO_QUOTA")
    return dict(job_id=job, node=node, allocation=allocation)


def ticket(digest, target, checked, allocation, issued):
    device = checked["device"]
    binding = [issued,digest,target,device["index"],device["id"],checked["versions"],allocation]
    return f"v2.{issued}.{sha(encode(binding))}"


def check_ticket(value, digest, target, checked, allocation):
    # node.py runs a fresh preflight under the exact Slurm allocation.
    match = re.fullmatch(r"v2\.(\d+)\.[a-f0-9]{64}", value) if isinstance(value,str) else None
    if match:
        issued = int(match[1])
        if 0 <= time.time()-issued < 900 and ticket(digest,target,checked,allocation,issued)==value:
            return
    raise Fault("STALE","预检已失效或当前设备、版本、输入有变","ticket","请重新预检后再启动")


def cancelled():
    return os.path.lexists("cancel.request")


def execute(req, emit):
    op, body = req["op"], req["body"]
    allowed = {"capabilities","import","prepare","preflight","launch"}
    need(op in allowed, "此操作应由工作台任务管理器处理", "op")
    if op in ("import","prepare"):
        emit("state",dict(state="preparing"))
        emit(*conversion(op,body))
        return
    target = body.get("target")
    if target is not None and target["engine"].endswith(".cpu"):
        os.environ["CUDA_VISIBLE_DEVICES"] = ""
    version = identity()
    if op == "capabilities":
        need(not body.keys()-{"target"}, "不支持的探测参数", "body")
        from engine import capabilities
        for name in ([target["engine"]] if target else ["local.cpu","local.gpu"]):
            slurm(name)
            emit("capabilities",capabilities(name))
        return
    allocation = slurm(target["engine"])
    if "project" in body and op=="preflight":
        need(body.keys()=={"project","target"} and not allocation["job_id"], "工程预处理仅可在本机执行")
        emit("state", dict(state="preparing"))
        event, prep = conversion("prepare", dict(project=body["project"]))
        emit(event,prep)
        body = dict(target=target,bundle=prep["bundle"],input_sha256=prep["input_sha256"])
    fields = {"bundle","input_sha256","target"}
    if op=="launch":
        fields.update(("ticket","run_id"))
        need(not os.path.lexists("result.json") and not os.path.lexists("launch.lock"),
             "该目录已经启动过任务", "run_id","STALE")
        if cancelled():
            raise Fault("CANCELLED","任务已取消")
    need(body.keys()==fields, "请求缺少必要字段或含未知参数","body")
    from engine import check, solve
    item, eps = read_bundle(body,version)
    digest, eps_hash, physics = body["input_sha256"],item["eps"]["sha256"],item["physics"]
    checked = check(physics,target)
    if op=="preflight":
        emit("checked",dict(target=target,**checked, input_sha256=digest,eps_sha256=eps_hash,
                            ticket=ticket(digest,target,checked,allocation,int(time.time()))))
        return
    check_ticket(body["ticket"],digest,target,checked,allocation)
    with open("launch.lock","xb") as lock:
        lock.write(encode({"run_id":body["run_id"],"input_sha256":digest}))
    emit("state",dict(state="checked"))
    answer = solve(physics,target,eps,emit,cancelled)
    need(answer["device"]["id"]==checked["device"]["id"] and answer["versions"]==checked["versions"],
         "执行设备或版本与预检不同","target","STALE")
    read_bundle(body,identity())
    answer["versions"].update(version)
    answer["versions"]["kernel_files"] = {k:v for k,v in decode((HERE/"adapter.json").read_bytes())["files"].items()
                                           if k.startswith("src/")}
    for array in answer["arrays"]:
        need(sha(read_limit(inside(array["file"]), array["bytes"])) == array["sha256"],
             "导出文件读回失败",array["file"],"HASH")
    result = dict(schema="tube-result/2.0", id=req["id"], run_id=body["run_id"],
                  input_sha256=digest,eps_sha256=eps_hash,engine=target["engine"],
                  physical_acceptance="not_performed",**allocation,**answer)
    packed = encode(result)
    need(len(packed)<=LIMIT, "结果清单超过 1 MiB，请减少监视器", "monitors","BUDGET")
    if cancelled():
        raise Fault("CANCELLED","任务已取消")
    atomic("result.json",packed)
    emit("state",dict(state="exported",manifest="result.json",manifest_sha256=sha(packed)))


def fault(exc):
    if isinstance(exc, Fault):
        return exc
    if isinstance(exc, MemoryError):
        return Fault("BUDGET","进程内存超限",hint="请缩小网格或拆分模型")
    if isinstance(exc, (ImportError, ModuleNotFoundError)):
        return Fault("UNSUPPORTED",f"缺少运行库 {exc.name}",hint="请使用已验证的独立 Python 环境")
    if isinstance(exc, OSError):
        return Fault("INCOMPLETE",f"文件或运行库访问失败（{exc.errno}）",hint="请检查权限、空间和随附文件")
    if isinstance(exc, KeyError):
        return Fault("UNSUPPORTED",f"缺少或无法识别字段 {str(exc)[:80]}")
    return Fault("UNSUPPORTED",f"输入或运行环境异常（{type(exc).__name__}）",hint="核对工程格式、单位和运行库")


def error_body(exc):
    f = fault(exc)
    return dict(code=f.code,message=str(f.message)[:2000],field=str(f.field)[:256],
                hint=str(f.hint or "请修正输入并重新预检")[:500])


def child():
    # Keep arbitrary native parser diagnostics out of the JSONL wire.
    out = os.dup(1)
    with open(os.devnull,"wb") as sink:
        os.dup2(sink.fileno(),1)
    try:
        import convert
        convert.memory_limit()
        req = decode(sys.stdin.buffer.read(LIMIT+1))
        version = identity(converter=True)
        if req["op"]=="import":
            event,body = convert.import_file(req["body"])
        else:
            event,body = convert.prepare(req["body"], version)
        result = encode(dict(event=event,body=body))
    except Exception as exc:
        result = encode(dict(error=error_body(exc)))
    with os.fdopen(out,"wb") as stream:
        stream.write(result)


def main():
    seq, rid, run = 0, "invalid", None
    def emit(kind,body):
        nonlocal seq
        data = encode(dict(v=2,id=rid,seq=seq+1,run_id=run,type=kind,body=body))
        need(len(data)<=LIMIT,"事件超过 1 MiB","body","BUDGET")
        seq += 1
        sys.stdout.buffer.write(data)
        sys.stdout.buffer.flush()
    try:
        line = sys.stdin.buffer.readline(LIMIT+1)
        need(len(line)<=LIMIT and line.endswith(b"\n"), "请求须以 LF 结束且不超过 1 MiB")
        req = decode(line)
        need(isinstance(req,dict) and isinstance(req.get("id"),str) and
             re.fullmatch("[A-Za-z0-9_-]{1,128}", req["id"]),
             "请求标识不合法","id")
        rid = req["id"]
        need(req.keys()=={"v","op","id","body"} and
             type(req["v"]) is int and req["v"]==2 and isinstance(req["body"],dict)
             and "fixture_only" not in req["body"],"不接受演示请求、未知字段或协议版本")
        if req["op"]=="launch":
            value = req["body"]["run_id"]
            need(isinstance(value,str) and str(uuid.UUID(value))==value,"必须使用本次运行的 UUID","run_id")
            run = value
        execute(req,emit)
    except Exception as exc:
        if isinstance(exc,Fault) and exc.code=="CANCELLED":
            emit("state",dict(state="cancelled"))
            return 0
        err = error_body(exc)
        emit("error",dict(**err,retryable=err["code"] in ("BUDGET","STALE","NO_DEVICE","INCOMPLETE")))
        return 1
    return 0


if __name__=="__main__":
    if sys.argv[1:]==["--convert"]:
        child()
    elif sys.argv[1:]==["--stdio"]:
        sys.exit(main())
    else:
        sys.exit(2)
