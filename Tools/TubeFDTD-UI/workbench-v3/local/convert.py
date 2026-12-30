"""Local-only, resource-limited CAD conversion and material sampling."""
from pathlib import Path
import os
import io
from common import Fault, atomic, encode, decode, inside, read_limit, sha


def memory_limit():
    """Keep native parsers and their allocations in a separate 2 GiB process."""
    if __import__("sys").platform == "darwin":
        # macOS maps the dyld shared cache above 2 GiB. Bound data, not address space.
        import resource
        soft, hard = resource.getrlimit(resource.RLIMIT_DATA)
        resource.setrlimit(resource.RLIMIT_DATA, (min(2 << 30, hard) if hard > 0 else 2 << 30, hard))
        return
    if os.name != "nt":
        import resource
        limit = 2 << 30
        hard = resource.getrlimit(resource.RLIMIT_AS)[1]
        resource.setrlimit(resource.RLIMIT_AS, (min(limit, hard) if hard > 0 else limit, hard))
        return
    import ctypes as c
    from ctypes import wintypes as w
    class Limits(c.Structure):
        _fields_ = [("time", c.c_int64*2), ("flags", w.DWORD), ("working", c.c_size_t*2),
                    ("active", w.DWORD), ("affinity", c.c_size_t), ("pri", w.DWORD*2),
                    ("io", c.c_uint64*6), ("process", c.c_size_t), ("rest", c.c_size_t*3)]
    k = c.WinDLL("kernel32", use_last_error=True)
    k.CreateJobObjectW.restype = w.HANDLE
    job = w.HANDLE(k.CreateJobObjectW(None, None))
    info = Limits(flags=0x100, process=2 << 30)
    if (not job or not k.SetInformationJobObject(job, 9, c.byref(info), c.sizeof(info))
            or not k.AssignProcessToJobObject(job, w.HANDLE(-1))):
        raise Fault("BUDGET", "无法为转换进程设置 2 GiB 内存限制", "path", "请检查 Windows 作业对象限制")


def distinct(path):
    path = Path(path)
    if os.path.lexists(path):
        raise Fault("STALE", "已有同名输出，请使用本轮独立工作目录", path.name)
    return path


def placement(m):
    """Polar axes of a right-handed instance; return xyzw, including 180°."""
    import numpy as np
    from raster import require
    scale = np.linalg.norm(m[:3,:3], axis=0)
    r = m[:3,:3]/scale
    require(np.linalg.det(r)>0 and np.allclose(r.T@r,np.eye(3),rtol=0,atol=1e-9),
            "装配变换含剪切或未转换的镜像，请导出正交变换", "transform")
    # The largest eigenvector of Davenport's symmetric matrix is the quaternion.
    t = np.trace(r)
    u = np.array([r[2,1]-r[1,2],r[0,2]-r[2,0],r[1,0]-r[0,1]])
    k = np.block([[r+r.T-t*np.eye(3),u[:,None]],[u[None,:],np.array([[t]])]])
    q = np.linalg.eigh(k)[1][:,-1]
    if q[3] < 0:
        q = -q
    return dict(translation_nm=m[:3,3].tolist(), rotation_xyzw=q.tolist(), scale=scale.tolist())


def import_file(body):
    from mesh import read_mesh
    from raster import aligned, apply, positive, require, keys
    import numpy as np
    keys(body, "path unit up chord_nm handedness min_wall_nm", "import")
    path = inside(body["path"])
    digest = sha(read_limit(path, 64<<20))
    chord = positive(body["chord_nm"], "chord_nm")
    if "min_wall_nm" in body:
        chord = min(chord, positive(body["min_wall_nm"], "min_wall_nm")/10)
    hand = body.get("handedness", "right")
    parts = read_mesh(path, body.get("unit"), body["up"], chord, hand)
    require(sha(read_limit(path, 64<<20))==digest, "转换期间原件已变化", "path", "HASH")
    manifest = distinct("import.json")
    folder = distinct("triangles")
    folder.mkdir()
    groups, objects, group_ids = [], [], {}
    total = 0
    for i, part in enumerate(parts):
        parent, trail = None, ()
        for label in part["parents"]:
            trail += (label,)
            if trail not in group_ids:
                group_ids[trail] = f"group{len(groups)}"
                groups.append(dict(id=group_ids[trail], name=label, parent=parent))
            parent = group_ids[trail]
        # OBJ contains local coordinates; the instance transform is applied
        # exactly once to obtain world coordinates, before scene editing.
        obj = io.StringIO()
        obj.write(f"o solid{i}\n")
        local, initial = aligned(part)
        np.savetxt(obj, local, fmt="v %.17g %.17g %.17g")
        np.savetxt(obj, np.asarray(part["faces"])+1, fmt="f %d %d %d")
        blob = obj.getvalue().encode("ascii")
        total += len(blob)
        require(total <= 128<<20, "预览网格超过 128 MiB，请分件导入", "path", "BUDGET")
        out = folder / f"solid{i}.obj"
        atomic(out, blob)
        world = apply(local,initial)
        objects.append(dict(id=f"solid{i}", object_index=i, parent=parent,
                            name=part["name"], source_unit=part["source_unit"],
                            transform=placement(initial), mesh=out.as_posix(),
                            sha256=sha(blob), metadata=part["metadata"], triangles=len(part["faces"]),
                            aabb_nm=[world.min(axis=0).tolist(),world.max(axis=0).tolist()]))
    result = dict(schema="tube-import/2.0", source_sha256=digest, up=body["up"],
                  handedness=hand, chord_nm=chord, mesh_unit="nm", groups=groups, objects=objects)
    atomic(manifest, encode(result))
    return "imported", dict(manifest=manifest.name, diagnostics=[])


def prepare(body, versions, *, login=False):
    from raster import Raster, OFFSETS, DIRECTION, keys, require
    import numpy as np
    keys(body, "project", "prepare")
    project = inside(body["project"])
    raw = read_limit(project, 8<<20)
    scene = decode(raw)
    if "optics" in scene:
        from optics import verify_scene
        verify_scene(scene)
    physics = scene["physics"]
    if not login:
        from engine import validate
        validate(physics)
    else:
        # No solver imports on the login host. Only the bounded primitive subset.
        from optics import small_model
        small_model(scene)
    raster = Raster(scene, project.parent)
    bundle, preview = distinct("bundle"), distinct("preview.json")
    bundle.mkdir()
    folder = distinct("slices")
    folder.mkdir()
    eps = np.empty((3,*raster.shape), "<f4")
    paths, hashes = {}, {}
    for i,key in enumerate(OFFSETS):
        indices = raster.sample(key)
        data = indices.tobytes(order="C")
        out = folder / (key+".bin")
        atomic(out, data)
        paths[key], hashes[key] = out.as_posix(), sha(data)
        if i:
            eps[i-1] = raster.eps[indices]
    require(raw == read_limit(project,8<<20), "生成网格期间工程已改变", "project", "STALE")
    raster.check_assets()
    data = eps.tobytes(order="C")
    eps_hash = sha(data)
    frozen = dict(schema="tube-input/2.0", physics=physics, scene_sha256=sha(raw),
                  assets_sha256=raster.assets, **versions,
                  eps=dict(file="eps.bin", dtype="<f4", shape=list(eps.shape), order="C", sha256=eps_hash))
    if "optics" in scene:
        frozen["optical_scene"] = raw.decode("utf8")
    packed = encode(frozen)
    require(len(packed)<=1<<20, "输入摘要超过 1 MiB", "project","BUDGET")
    if not np.any(eps!=raster.eps[raster.bg]):
        raster.warnings.append("全部电边与背景介电常数相同，请检查材料和覆盖优先级")
    diagnostics = list(dict.fromkeys(raster.warnings))
    view = dict(schema="tube-preview/2.0", **paths, files=paths, sha256=hashes, dtype="<u4",
                order="C", axes="XYZ", shape=raster.shape, origin_nm=raster.origin.tolist(),
                pitch_nm=raster.pitch.tolist(), offsets_cells=OFFSETS, materials=scene["materials"],
                effective_voxels=raster.counts, overlaps=raster.overlap, feature_cells=raster.features,
                meshes=raster.parts, tolerance_nm=raster.tol, direction=DIRECTION.tolist(),
                bounds_nm={n:[a.tolist() for a in raster.bounds[(n,)][:2]] for n in raster.roots},
                diagnostics=diagnostics, eps_sha256=eps_hash, input_sha256=sha(packed),
                physics_sha256=sha(encode(dict(physics=physics,eps_sha256=eps_hash))))
    atomic(preview, encode(view))
    atomic(bundle/"eps.bin", data)
    atomic(bundle/"input.json", packed)
    return "prepared", dict(bundle="bundle", input_sha256=sha(packed), eps_sha256=eps_hash,
                            preview=preview.name, diagnostics=diagnostics)
