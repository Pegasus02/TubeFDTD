"""Sample validated solids on the three Yee edge lattices and the display lattice.

No geometry is inferred from a preview. All coordinates here are in nm.
"""
from itertools import product
import math
import re
import numpy as np
from common import Fault, inside, read_limit, sha

OFFSETS = {"center": (.5, .5, .5), "Ex": (.5, 0, 0), "Ey": (0, .5, 0), "Ez": (0, 0, .5)}
DIRECTION = np.sqrt([1., 2., 3.])
UNITS = ("nm", "um", "mm", "m")


def require(condition, message, field="", code="UNSUPPORTED", hint=""):
    if not condition:
        raise Fault(code, message, field, hint)


def positive(x, field):
    require(type(x) in (int, float) and math.isfinite(x) and x > 0, "尺寸必须为有限正数", field)
    return x


def vector(v, field, n=3):
    require(isinstance(v, list) and len(v) == n and all(
        type(t) in (int, float) and math.isfinite(t) for t in v), f"请填写 {n} 个有限数", field)
    return np.array(v, float)


def keys(data, allowed, field):
    require(isinstance(data, dict) and not (data.keys() - set(allowed.split())),
            "存在本版本无法解释的字段，请核对工程版本", field)


def identifier(name):
    require(isinstance(name, str) and re.fullmatch("[a-zA-Z][a-zA-Z0-9_-]{0,63}", name),
            "标识须以英文字母开头，限 64 位字母、数字、下划线或连字符", "id")
    return name


def by_id(items, field, limit):
    require(isinstance(items, list) and 0 < len(items) <= limit, f"数量应在 1 到 {limit} 之间", field)
    mapping = {identifier(t["id"]): t for t in items}
    require(len(mapping) == len(items), "存在重复标识", field)
    return mapping


def matrix(spec, field):
    keys(spec, "translation_nm rotation_xyzw scale", field)
    scale = vector(spec["scale"], field)
    q = vector(spec["rotation_xyzw"], field, 4)
    length = np.linalg.norm(q)
    require(np.all(scale > 0) and np.isfinite(length) and length > 0, "请使用正缩放和非零旋转四元数", field)
    x, y, z, w = q / length
    result = np.eye(4)
    result[:3, :3] = np.array([
        [1-2*(y*y+z*z), 2*(x*y-z*w), 2*(x*z+y*w)],
        [2*(x*y+z*w), 1-2*(x*x+z*z), 2*(y*z-x*w)],
        [2*(x*z-y*w), 2*(y*z+x*w), 1-2*(x*x+y*y)]]) * scale
    result[:3, 3] = vector(spec["translation_nm"], field)
    return result


def apply(points, mat):
    return points @ mat[:3, :3].T + mat[:3, 3]


def aligned(part):
    """Factor out the up-axis conversion. Scene TRS owns the instance placement."""
    from mesh import UP
    u = np.eye(4)
    u[:3,:3] = UP[part["metadata"]["up"]]
    if part["metadata"]["handedness"] == "left":
        # read_mesh has already reflected the local vertices and winding.
        mirror = np.diag([1., -1., 1., 1.])
        u = mirror @ u @ mirror
    return apply(part["vertices"], u), part["matrix"] @ u.T


def mesh_hits(vertices, faces, axes, name):
    """Scan along +X. Use a half-open projected edge test for shared triangles.

    Sort hits along each line and XOR intervals. Adjacent triangles on either
    side of a diagonal contribute one crossing, a tangency contributes 0 or 2.
    """
    _, ys, zs = axes
    nz = len(zs)
    normals = np.cross(vertices[faces[:, 1]] - vertices[faces[:, 0]],
                       vertices[faces[:, 2]] - vertices[faces[:, 0]])
    hits = []
    total = 0
    for idx in np.flatnonzero(normals[:, 0]):
        tri = vertices[faces[idx]]
        lo = tri.min(axis=0)
        hi = tri.max(axis=0)
        yl, yh = np.searchsorted(ys, [lo[1], hi[1]], "left")
        zl, zh = np.searchsorted(zs, [lo[2], hi[2]], "left")
        if yl == yh or zl == zh:
            continue
        y = ys[yl:yh, None]
        z = zs[None, zl:zh]
        accept = np.ones((yh-yl, zh-zl), bool)
        if normals[idx, 0] < 0:
            tri = tri[::-1]
        for a, b in zip(tri, (tri[1], tri[2], tri[0])):
            dy, dz = b[1:] - a[1:]
            # Include left and lower edges. Evaluate each shared edge in
            # canonical endpoint order to avoid a double hit from roundoff.
            if dz < 0 or (dz == 0 and dy > 0):
                accept &= dy*(z-a[2]) >= dz*(y-a[1])
            else:
                accept &= (-dy)*(z-b[2]) < (-dz)*(y-b[1])
        j, k = np.nonzero(accept)
        if len(j):
            j += yl
            k += zl
            a = tri[0]
            n = normals[idx]
            x = a[0] - (n[1]*(ys[j]-a[1]) + n[2]*(zs[k]-a[2])) / n[0]
            hits.append((j*nz+k, x, np.full(len(j), idx)))
            total += len(j)
            require(total <= 4000000, "投影交点过多，请分件或缩小网格", name, "BUDGET")
    if hits:
        lines, pos, ids = (np.concatenate(group) for group in zip(*hits))
        order = np.lexsort((pos, lines))
        lines, pos, ids = lines[order], pos[order], ids[order]
        if len(lines) % 2 or np.any(lines[::2] != lines[1::2]):
            i = int(np.flatnonzero(np.bincount(lines) % 2)[0])
            raise Fault("OPEN_SHELL", f"{name} 的射线交点不成对，截面索引 {divmod(i,nz)}",
                        name, "检查闭合性、重合面和坐标精度")
        return lines, pos, normals[ids]
    return np.empty(0, int), np.empty(0), np.empty((0, 3))


def mesh_mask(vertices, faces, axes, name, pitch, check_feature=None):
    nx, ny, nz = map(len, axes)
    xs = axes[0]
    lines, pos, n = mesh_hits(vertices, faces, axes, name)
    mask = np.zeros((nx, ny*nz), bool)
    if len(lines):
        if check_feature:
            # Opposed, nearly parallel boundaries give a normal width.
            # Ignore grazing rays at a silhouette or a sharp convex corner.
            n /= np.linalg.norm(n, axis=1)[:, None]
            opposite = (n[:-1]*n[1:]).sum(axis=1) < -.97
            projected = np.abs(n[:-1, 0])
            paired = opposite & (lines[:-1] == lines[1:]) & (projected > .7)
            if paired.any():
                cells = np.diff(pos)[paired] * projected[paired] / np.linalg.norm(
                    n[:-1][paired]*pitch, axis=1)
                check_feature(float(cells.min()), name + " 对向面之间的壁或间隙")
        cut = np.searchsorted(xs, pos, side="left")
        edges = np.zeros((nx+1, ny*nz), np.uint8)
        np.bitwise_xor.at(edges, (cut, lines), 1)
        np.bitwise_xor.accumulate(edges[:-1], axis=0, out=edges[:-1])
        mask[:] = edges[:-1]
    return mask.reshape(nx, ny, nz)


def exposed(parts, op="union"):
    """Merge paired per-ray entry/exit positions before rounding to grid cells.

    For A-B, use depth A minus depth B and reverse B's normals. Entries sort
    before exits at coincident surfaces, so a joint does not split a union.
    The fourth column records the actual solid on each exposed boundary.
    """
    require(sum(len(part[0]) for part in parts)<=4000000,
            "间距检查交点过多，请简化模型","nodes","BUDGET")
    if len(parts)==1:
        return parts[0]
    line, pos, normal, owner = (np.concatenate(col) for col in zip(*parts))
    step = np.ones(len(line), np.int32)
    step[1::2] = -1
    if op == "difference":
        start = len(parts[0][0])
        step[start:] *= -1
        normal[start:] *= -1
    order = np.lexsort((-step, pos, line))
    delta = step[order]
    # Every participating interval closes on the same ray where it starts.
    depth = np.cumsum(delta)
    level = 2 if op == "intersection" else 1
    ix = order[(depth >= level) != (depth-delta >= level)]
    del order, depth, delta, step
    # Drop tangencies (zero-width intersections).
    ix = ix[np.repeat(pos[ix[1::2]] > pos[ix[::2]], 2)]
    return line[ix], pos[ix], normal[ix], owner[ix]


def round_hits(inv, data, axes, order, owner):
    """Exact intersections with a transformed finite cylinder or annulus."""
    _, y, z = axes
    lines = np.arange(len(y)*len(z))
    m = inv[:3, order]
    center = inv[:3, 3]-data["center"]
    base = center + y[lines//len(z), None]*m[:, 1] + z[lines%len(z), None]*m[:, 2]
    direction = m[:, 0]
    axis, radial, half = data["axis"], data["radial"], data["half"]
    h, dh = base[:, axis], direction[axis]
    if abs(dh) <= 1e-13*np.linalg.norm(m[axis]):
        low = np.where(abs(h)<half, -np.inf, np.inf)
        high = np.full_like(h,np.inf)
    else:
        low, high = -h/dh-half/abs(dh), -h/dh+half/abs(dh)
    u, v = base[:, radial], direction[radial]
    speed = np.linalg.norm(v)
    flat = speed <= 1e-13*np.linalg.norm(m[radial])
    if not flat:
        along = u @ (v/speed)
        distance = np.abs(u[:, 0]*v[1]-u[:, 1]*v[0])/speed

    def solid(radius):
        if flat:
            start = np.where(np.linalg.norm(u,axis=1)<radius, -np.inf, np.inf)
            end = np.full_like(start,np.inf)
        else:
            span = np.sqrt(np.maximum(0., (radius-distance)*(radius+distance)))
            start, end = (-along-span)/speed, (-along+span)/speed
        enter, leave = np.maximum(low,start), np.minimum(high,end)
        ok = leave > enter
        pos = np.stack((enter[ok],leave[ok]),axis=1).ravel()
        line = np.repeat(lines[ok],2)
        caps = np.stack((low[ok]>=start[ok], high[ok]<=end[ok]),axis=1).ravel()
        normal = base[line] + pos[:,None]*direction
        normal[:,axis] = 0.
        normal[caps] = 0.
        normal[caps,axis] = np.sign(h[line[caps]]+pos[caps]*dh)
        return line, pos, normal @ m, np.full(len(line),owner)
    outer = solid(data["r"])
    if data["inner"]:
        return exposed([outer,solid(data["inner"])],"difference")
    return outer


class Raster:
    def __init__(self, scene, directory):
        keys(scene, "schema id revision display_unit note materials background nodes assembly physics optics", "project")
        require(scene["schema"] == "tube-scene/2.0" and scene["display_unit"] in UNITS,
                "只读支持的工程格式为 tube-scene/2.0，请确认显示单位", "schema")
        identifier(scene["id"])
        require(type(scene["revision"]) is int and scene["revision"] >= 0, "版本号必须为非负整数", "revision")
        self.materials = by_id(scene["materials"], "materials", 1024)
        self.index = {m:i for i, m in enumerate(self.materials)}
        require(scene["background"] in self.index, "请指定背景材料", "background", "MISSING_MATERIAL")
        self.bg = self.index[scene["background"]]
        for name, mat in self.materials.items():
            keys(mat, "id eps_r name color", name)
            er = mat.get("eps_r")
            require(type(er) in (float, int) and 1 <= er <= np.finfo("f4").max,
                    "仅支持静态、非磁、实数相对介电常数 ≥ 1", name, "MISSING_MATERIAL")
        self.eps = np.array([m["eps_r"] for m in self.materials.values()], "<f4")
        self.nodes = by_id(scene["nodes"], "nodes", 512)
        self.scene, self.directory = scene, directory
        self.enabled, self.world, self.consumed = {}, {}, set()
        self.assets, self.imports, self.parts, self.bounds = {}, {}, {}, {}
        self.counts, self.overlap, self.features, self.warnings = {}, [], {}, []
        g = scene["physics"]["grid"]
        self.pitch = vector(g["pitch_nm"], "grid.pitch_nm")
        self.origin = vector(g["origin_nm"], "grid.origin_nm")
        self.shape = tuple(g["shape"])
        self.pml = np.array(scene["physics"]["boundary"]["cpml_cells"])
        require(math.prod(self.shape) <= 2000000, "工作台小工程限 200 万格，请缩小计算域", "grid", "BUDGET")
        self.tol = min(self.pitch) * 2e-6
        self.low = self.origin + self.pitch*self.pml
        self.high = self.origin + self.pitch*(np.array(self.shape)-self.pml)
        require(np.max(np.abs([self.low, self.high]))*1e-14 < self.tol,
                "坐标量级超过当前格距能分辨的范围，请靠近原点", "origin_nm", "BAD_GRID")
        for name in self.nodes:
            self.link(name, ())
        self.visited = set()
        for name in self.nodes:
            self.boolean(name, ())
        self.roots = sorted((i for i in self.nodes if self.enabled[i] and i not in self.consumed
                            and self.nodes[i]["kind"] != "group"), key=lambda i:self.nodes[i]["priority"])
        require(self.roots, "没有参与求解的实体，请启用并赋材", "nodes", "MISSING_MATERIAL")
        self.check_assets()
        for name in self.roots:
            self.build(name, np.eye(4), ())
        self.assembly()
        self.surface_gaps()

    def link(self, name, chain):
        if name in self.world:
            return
        require(name not in chain and len(chain)<64, "父组循环或层级超过 64", name)
        node = self.nodes[name]
        keys(node, "id name parent kind material priority visible enabled transform geometry", name)
        kind = node["kind"]
        require(type(node["priority"]) is int and type(node["enabled"]) is bool and type(node["visible"]) is bool,
                "请检查优先级、显示和启用开关", name)
        require(kind in ("group", "box", "mesh", "cylinder", "hollow_tube", "boolean"), "不支持此几何类型", name)
        if kind == "group":
            require(node["geometry"] == {}, "组不允许带实体参数", name)
        else:
            require(node.get("material") in self.index, "请为实体指定材料", name, "MISSING_MATERIAL")
        mat = matrix(node["transform"], name)
        active = node["enabled"]
        parent = node["parent"]
        if parent is not None:
            require(parent in self.nodes and self.nodes[parent]["kind"] == "group", "父节点必须是现有组", name)
            self.link(parent, chain+(name,))
            mat = self.world[parent] @ mat
            active &= self.enabled[parent]
        self.world[name], self.enabled[name] = mat, active

    def boolean(self, name, chain):
        node = self.nodes[name]
        if name in self.visited or node["kind"] != "boolean":
            return
        require(name not in chain and len(chain)<32, "布尔表达式循环或层级超过 32", name)
        geo = node["geometry"]
        keys(geo, "op operands", name)
        children = geo["operands"]
        require(geo["op"] in ("union", "intersection", "difference") and isinstance(children, list)
                and len(children) == 2 and children[0] != children[1], "请指定布尔运算和两个不同实体", name)
        for child in children:
            require(child in self.nodes and self.nodes[child]["kind"] != "group", "请选择有效布尔操作数", name)
            require(not self.enabled[name] or self.enabled[child], "已启用布尔体引用了停用的操作数", name)
            self.boolean(child, chain+(name,))
            self.consumed.add(child)
        self.visited.add(name)

    def feature(self, cells, name):
        cells = float(cells)
        if cells >= self.features.get(name, float("inf")):
            return
        self.features[name] = cells
        # Inter-solid widths use continuous surface coordinates. They need
        # roundoff tolerance only, not the bias used to sample on a boundary.
        tol = 1e-10 if name.endswith("向间距") else 5e-6
        require(cells >= 2-tol, f"{name} 仅 {cells:.10g} 格，至少需要 2 格", name,
                "TOO_THIN", "减小格距并同步调整网格数和监视器")
        if cells <= 3+tol:
            self.warnings.append(f"{name} 约 {cells:.4g} 格，采用阶梯近似，建议加密复核")

    def check_assets(self):
        for name, node in self.nodes.items():
            if node["kind"] != "mesh":
                continue
            geo = node["geometry"]
            keys(geo, "path sha256 unit unit_basis up handedness object_index chord_nm min_wall_nm", name)
            path = inside(geo["path"], self.directory)
            digest = sha(read_limit(path, 64<<20))
            require(geo["sha256"] == digest, "原始文件与工程摘要不同，请重新定位并预检", name, "HASH")
            self.assets[name] = digest
            require(geo.get("unit_basis") in ("explicit","metadata") and
                    (geo["unit_basis"] == "explicit" or path.suffix.lower() in (".step",".stp")) and
                    (geo.get("unit") in UNITS or (geo["unit_basis"] == "metadata" and geo.get("unit") is None)),
                    "请核对原文件单位", name, "UNIT_REQUIRED")

    def imported(self, name, geo, mat):
        from mesh import read_mesh
        path = inside(geo["path"], self.directory)
        scale_max = np.linalg.norm(mat[:3,:3], ord=2)
        wall = positive(geo.get("min_wall_nm", 2*float(min(self.pitch))), name)
        chord = min(min(self.pitch)/8, wall/10, positive(geo.get("chord_nm", wall), name))
        key = (path, geo["unit"], geo["up"], geo["handedness"], chord/scale_max)
        if key not in self.imports:
            try:
                self.imports[key] = read_mesh(path, *key[1:3], key[4], key[3])
            except Fault as exc:
                raise Fault(exc.code, f"{name} · {exc.message}", name, exc.hint) from exc
            require(sha(read_limit(path, 64<<20)) == self.assets[name], "转换期间模型已改变", name, "HASH")
        ix = geo["object_index"]
        require(type(ix) is int and 0 <= ix < len(self.imports[key]), "实体编号超出文件内的范围", name)
        obj = self.imports[key][ix]
        local, initial = aligned(obj)
        vertices = apply(local, mat)
        faces = np.asarray(obj["faces"], dtype=np.int64)
        self.parts[name] = dict(sha256=self.assets[name], object_index=ix, chord_nm=key[4],
                                triangles=len(faces), vertices=len(vertices), source_unit=obj["source_unit"],
                                mesh_sha256=sha(vertices.astype("<f8").tobytes()+faces.astype("<i8").tobytes()),
                                source_placement_nm=initial.tolist(), metadata=obj["metadata"])
        return vertices, faces

    def build(self, name, outer, chain):
        require(len(chain)<32 and len(self.bounds)<4096, "布尔体展开超过 32 层或 4096 项，请简化", name,"BUDGET")
        node = self.nodes[name]
        kind, geo = node["kind"], node["geometry"]
        key = chain+(name,)
        mat = outer @ self.world[name]
        a = mat[:3, :3]
        inv = np.linalg.inv(mat)
        require(np.isfinite(inv).all() and np.linalg.cond(a) < 1e10, "缩放比例过大或坐标无效", name)
        local_pitch = np.linalg.norm(inv[:3,:3]*self.pitch, axis=1)
        data = {}
        if kind == "mesh":
            v, f = self.imported(name, geo, mat)
            lo, hi = v.min(axis=0), v.max(axis=0)
            data = dict(v=v, f=f)
        elif kind == "boolean":
            # Apply a boolean's local operation to both operands in its
            # parent's frame, without reapplying their shared parent.
            parent = self.world.get(node["parent"], np.eye(4))
            bounds = [self.build(child, mat @ np.linalg.inv(parent), key) for child in geo["operands"]]
            (lo, hi), (b, c) = bounds
            if geo["op"] == "intersection":
                lo, hi = np.maximum(lo,b), np.minimum(hi,c)
            elif geo["op"] == "union":
                lo, hi = np.minimum(lo,b), np.maximum(hi,c)
            else:
                # Detect nested box and coaxial wall widths even before sampling.
                left, right = (self.nodes[x] for x in geo["operands"])
                if left["kind"] == right["kind"] and left["kind"] in ("box", "cylinder"):
                    for gap in ((b-lo)/self.pitch, (hi-c)/self.pitch):
                        if np.all(gap >= -1e-8) and np.any(gap > 1e-8):
                            self.feature(min(gap[gap>1e-8]), name+" 差集边距")
        elif kind == "box":
            keys(geo, "lo_nm hi_nm", name)
            low = vector(geo["lo_nm"], name)
            high = vector(geo["hi_nm"], name)
            require(np.all(high > low), "盒子的上界必须逐轴大于下界", name)
            corners = apply(np.array(list(product(*zip(low, high)))), mat)
            lo, hi = corners.min(axis=0), corners.max(axis=0)
            self.feature(min((high-low)/local_pitch), name)
            data = dict(low=low, high=high)
        else:
            tube = kind == "hollow_tube"
            keys(geo, "center_nm axis length_nm "+("outer_diameter_nm wall_nm" if tube else "diameter_nm"), name)
            require(geo["axis"] in ("X","Y","Z"), "轴向请选择 X、Y 或 Z", name)
            d = "XYZ".index(geo["axis"])
            radial = [i for i in range(3) if i!=d]
            r = positive(geo["outer_diameter_nm" if tube else "diameter_nm"], name)/2
            half = positive(geo["length_nm"], name)/2
            inner = r-positive(geo["wall_nm"], name) if tube else 0.
            require(not tube or inner > 0, "管壁厚度必须小于外半径", name, "TOO_THIN")
            radial_pitch = np.linalg.norm((inv[:3,:3]*self.pitch)[radial], ord=2)
            self.feature(2*half/local_pitch[d], name+" 轴长")
            self.feature((r-inner if tube else 2*r)/radial_pitch, name+" 径向")
            if tube:
                self.feature(2*inner/radial_pitch, name+" 内腔")
            center = vector(geo["center_nm"], name)
            span = np.abs(a[:,d])*half+np.linalg.norm(a[:,radial], axis=1)*r
            origin = apply(center,mat)
            lo, hi = origin-span, origin+span
            data = dict(center=center, axis=d, radial=radial, r=r, inner=inner, half=half)
        require(np.isfinite([lo,hi]).all() and np.all(hi>lo), "几何没有有效包围盒或交集为空", name)
        if kind in ("mesh","boolean"):
            self.feature(min((hi-lo)/self.pitch), name+" 包围盒")
        if not chain:
            require(np.all(lo >= self.low-self.tol) and np.all(hi <= self.high+self.tol),
                    f"{name} 范围 {lo.tolist()} 至 {hi.tolist()} nm 越出内部域或进入 PML",
                    name,"OUT_OF_DOMAIN","扩大计算域或移动实体，预留两侧吸收层")
        self.bounds[key] = (lo, hi, inv, data)
        return lo, hi

    def assembly(self):
        assy = self.scene.get("assembly")
        if not assy:
            return
        keys(assy, "turns top_clad_nm external_gap_nm interfilm_gap_nm", "assembly")
        require(assy.get("turns") == 1 and assy.get("interfilm_gap_nm") is None,
                "单圈示例的卷膜间隙应为空，多层请用独立实体", "assembly")
        if not {"cap","tube","core"}.issubset(self.roots):
            self.warnings.append("示例的管、芯或上包层已停用或重组，未应用示例约束")
            return
        cap, tube, core = [self.bounds[(k,)] for k in ("cap","tube","core")]
        for field, value in (("top_clad_nm",cap[1][2]-cap[0][2]), ("external_gap_nm",tube[0][2]-cap[1][2])):
            require(abs(assy[field]-value) <= self.tol and value >= -self.tol,
                    f"示例约束与几何不一致，按 Z 包围盒测得 {value:.6g} nm", field,
                    "BAD_GRID","同步修改实体坐标与示例约束，自由建模请解除 assembly")
            if value > self.tol:
                self.feature(value/self.pitch[2], field)
        require(abs(core[1][2]-cap[0][2]) <= self.tol, "示例芯层顶部须连接上包层底部", "assembly")

    def boundary_hits(self, key, axes, order, owners, frame):
        """Closed intervals in world nm, parameterized along order[0]."""
        name = key[-1]
        node = self.nodes[name]
        lo, hi, inv, data = self.bounds[key]
        if node["kind"] == "boolean":
            geo = node["geometry"]
            return exposed([self.boundary_hits(key+(n,),axes,order,owners,frame)
                            for n in geo["operands"]],geo["op"])
        owner = owners[key]
        if node["kind"] == "mesh":
            v, f = data["v"], data["f"]
        elif node["kind"] == "box":
            corners = np.array(list(product(*zip(data["low"],data["high"]))))
            v = apply(corners,np.linalg.inv(inv))
            f = np.array([[0,1,3],[0,3,2],[4,6,7],[4,7,5],[0,4,5],[0,5,1],
                          [2,3,7],[2,7,6],[0,2,6],[0,6,4],[1,5,7],[1,7,3]])
        else:
            return round_hits(inv if frame is None else inv @ frame,data,axes,order,owner)
        if frame is not None:
            v = (v-frame[:3,3]) @ frame[:3,:3]
        line, pos, normal = mesh_hits(v[:,order],f,axes,name)
        return line, pos, normal, np.full(len(line),owner)

    def material_intervals(self, axes, order, owners, frame):
        """Apply background cuts and subsequent fills in the raster's priority order."""
        parts, count = [], 0
        for name in self.roots:
            hits = self.boundary_hits((name,),axes,order,owners,frame)
            if not len(hits[0]):
                continue
            count += len(hits[0])
            require(count<=4000000,"间距检查交点过多，请简化模型",name,"BUDGET")
            if self.index[self.nodes[name]["material"]] == self.bg:
                if parts:
                    combined = exposed(parts)
                    parts.clear()
                    parts.append(exposed([combined,hits],"difference"))
                    del combined
            else:
                parts.append(hits)
        return exposed(parts) if parts else None

    def gap_rays(self, probes, cylinders):
        for order in ([0,1,2],[1,2,0],[2,0,1]):
            yield [probes[i] for i in order],order,None
        # Parallel cylinders can have their closest points on an oblique
        # centerline with both coordinate projections overlapping. Intersect
        # the scene, including any blockers, along that line as well.
        extra = 0
        for i,(center,axis,half,r) in enumerate(cylinders):
            for other,direction,span,r2 in cylinders[:i]:
                if abs(direction @ axis)<1-1e-12:
                    continue
                offset = other-center
                z = offset @ axis
                left, right = max(-half,z-span), min(half,z+span)
                radial = offset-axis*z
                distance = np.linalg.norm(radial)
                if right-left<=self.tol or distance<=self.tol or distance>r+r2+3*max(self.pitch)+self.tol:
                    continue
                extra += 1
                require(extra<=512,"圆柱邻接对过多，请简化模型","nodes","BUDGET")
                ray = radial/distance
                side = np.cross(axis,ray)
                frame = np.eye(4)
                frame[:3,:3] = np.column_stack((ray,side,axis))
                frame[:3,3] = center
                n = min(2048,math.ceil((right-left)/min(self.pitch)))
                z = left + (np.arange(n)+.5)*(right-left)/n
                yield [None,np.array([0.]),z],[0,1,2],frame

    def surface_gaps(self):
        """Inspect consecutive exposed intervals, not bounding-box distances.

        For aligned boxes, a ray in every projected rectangle is exact even
        for a subpixel overlap. Otherwise use the transverse coordinates of all
        four Yee/display lattices. Width along the ray remains continuous.
        """
        # Keep the leaf identities through CSG, including two disconnected
        # components of one union. The root supplies priority and material.
        leaves = [key for key in self.bounds if self.nodes[key[-1]]["kind"]!="boolean"]
        owners = {key:i for i,key in enumerate(leaves)}
        names = [key[-1] for key in leaves]
        if len(names)<2:
            return
        air = np.array([self.index[self.nodes[key[0]]["material"]]==self.bg for key in leaves])
        # Keep the raster's contact tolerance. A binary STL value of 0.4 µm
        # is decoded as 400.00000596 nm and still contacts a 400 nm box.
        limit = self.tol
        minima = {}
        aligned_boxes, extrema, cylinders = [], [], []
        bounds = np.array([self.bounds[key][:2] for key in leaves])
        for key,n in zip(leaves,names):
            lo, hi, inv, data = self.bounds[key]
            if self.nodes[n]["kind"]=="box":
                a = inv[:3,:3]
                if np.all(np.sum(abs(a)>np.max(abs(a),axis=1)[:,None]*1e-12,axis=1)==1):
                    aligned_boxes.append((lo,hi))
                else:
                    corners = np.array(list(product(*zip(data["low"],data["high"]))))
                    extrema.extend(apply(corners,np.linalg.inv(inv)))
            elif self.nodes[n]["kind"]=="mesh":
                v = data["v"]
                if len(data["f"])==12:
                    # Only a closed mesh with each triangle on a support plane
                    # qualifies. Rotated boxes, slopes and cavities do not.
                    t = v[data["f"]]
                    if np.all(np.any((np.max(abs(t-lo),axis=1)<limit) |
                                     (np.max(abs(t-hi),axis=1)<limit),axis=1)):
                        aligned_boxes.append((lo,hi))
                        continue
                extrema.extend(v[np.r_[v.argmin(axis=0),v.argmax(axis=0)]])
            else:
                mat = np.linalg.inv(inv)
                center = apply(data["center"],mat)
                axis = mat[:3,data["axis"]]
                length = np.linalg.norm(axis)
                radius = data["r"]*np.linalg.norm(mat[:3,data["radial"]],ord=2)
                cylinders.append((center,axis/length,data["half"]*length,radius))
        probes = []
        for i in range(3):
            edges = np.unique([corner[i] for box in aligned_boxes for corner in box])
            mid = .5*(edges[1:]+edges[:-1])
            if len(aligned_boxes)!=len(names):
                grid = self.origin[i]+np.arange(2*self.shape[i])*(self.pitch[i]/2)+self.tol*DIRECTION[i]
                mid = np.union1d(mid,grid)
                # Probe just inside the edges of overlapping projections. This
                # catches e.g. the near end of a sloped plate between grid lines.
                edge = np.unique(np.r_[edges,[q[i] for q in extrema]])
                bias = limit*.01*DIRECTION[i]
                mid = np.union1d(mid,np.r_[edge-bias,edge+bias])
                mid = np.union1d(mid,[c[0][i] for c in cylinders])
            probes.append(mid)
        for axes,order,frame in self.gap_rays(probes,cylinders):
            require(len(axes[1])*len(axes[2])<=1500000,
                    "间距检查的投影过大，请分件或缩小横截面","nodes","BUDGET")
            hits = self.material_intervals(axes,order,owners,frame)
            if hits is None:
                continue
            line, pos, normal, owner = hits
            # Odd indices are exits and the following even index is the next
            # entry. Contacts and overlaps have no positive open interval.
            end = np.arange(1,len(line)-1,2)
            end = end[(line[end]==line[end+1]) & ((owner[end]!=owner[end+1]) | air[owner[end]])
                      & (pos[end+1]-pos[end]>limit)]
            if not len(end):
                continue
            a, b = normal[end], normal[end+1]
            a /= np.linalg.norm(a,axis=1)[:,None]
            b /= np.linalg.norm(b,axis=1)[:,None]
            # Convert the ray length to normal cells. Use the larger estimate
            # when the two normals differ slightly: projecting a plane-to-
            # vertex gap onto a tilted facet can otherwise underestimate it.
            # A wedge with a touching tip has arbitrarily small positive
            # chords. Accept oblique facing surfaces only when a separating
            # coordinate plane proves strictly positive clearance globally.
            # Parallel faces can be compared even with overlapping AABBs.
            dot = (a*b).sum(axis=1)
            separated = frame is None and (bounds[owner[end+1],0,order[0]]-bounds[owner[end],1,order[0]]>limit)
            take = ((dot < -1+1e-10) | (separated & (dot < -.5))) & (a[:,0]>.45) & (b[:,0]<-.45)
            end = end[take]
            basis = np.eye(3)[order] if frame is None else frame[:3,:3].T
            factors = [abs(n[take,0])/np.linalg.norm((n[take] @ basis)*self.pitch,axis=1)
                       for n in (a,b)]
            cells = (pos[end+1]-pos[end])*np.maximum(*factors)
            cells[abs(cells-3)*self.pitch[order[0]]<=limit] = 3.
            short = cells<=3+1e-10
            if not short.any():
                continue
            end, cells = end[short], cells[short]
            pairs = np.minimum(owner[end],owner[end+1])*len(names)+np.maximum(owner[end],owner[end+1])
            order_by_pair = np.argsort(pairs)
            unique, starts = np.unique(pairs[order_by_pair],return_index=True)
            for pair,width in zip(unique,np.minimum.reduceat(cells[order_by_pair],starts)):
                if pair not in minima or width<minima[pair][0]:
                    minima[pair] = width,order[0] if frame is None else 3
        for pair,(width,axis) in minima.items():
            i,j = divmod(pair,len(names))
            if any(self.parts.get(names[k],{}).get("metadata",{}).get("format")=="STL binary"
                   for k in (i,j)) and abs(width-2)*max(self.pitch) <= limit:
                width = 2.
            source = f"{names[i]} 与 {names[j]} 的" if i!=j else f"{names[i]} 切出的"
            direction = "XYZ"[axis]+" " if axis<3 else "斜"
            self.feature(width, f"{source} {direction}向间距")

    def mask(self, name, axes, lattice, chain=()):
        key = chain+(name,)
        lo, hi, inv, data = self.bounds[key]
        node = self.nodes[name]
        if node["kind"] == "boolean":
            geo = node["geometry"]
            x, y = (self.mask(child, axes, lattice, key) for child in geo["operands"])
            return {"intersection":np.logical_and, "union":np.logical_or,
                    "difference":lambda u,v:u & ~v}[geo["op"]](x,y)
        if node["kind"] == "mesh":
            result = mesh_mask(data["v"], data["f"], axes, name, self.pitch,
                               self.feature if lattice=="center" else None)
            if lattice == "center":
                for order in ([1,2,0],[2,0,1]):
                    other = mesh_mask(data["v"][:,order], data["f"], [axes[i] for i in order],
                                      name, self.pitch[order], self.feature)
                    require(np.array_equal(result.transpose(order), other), "三轴射线内外判定不一致，请检查面片",
                            name, "OPEN_SHELL")
            return result
        ranges = tuple(slice(np.searchsorted(ax,l-self.tol), np.searchsorted(ax,h+self.tol))
                       for ax,l,h in zip(axes,lo,hi))
        xyz = np.ix_(*(ax[s] for ax,s in zip(axes,ranges)))
        local = [row[3] + row[0]*xyz[0] + row[1]*xyz[1] + row[2]*xyz[2] for row in inv[:3]]
        mask = np.zeros(self.shape, bool)
        if node["kind"] == "box":
            mask[ranges] = np.logical_and.reduce([(low<=x)&(x<high) for x,low,high in
                                                   zip(local,data["low"],data["high"])])
        else:
            delta = [c-v for c,v in zip(local,data["center"])]
            z = delta[data["axis"]]
            rho2 = sum(delta[i]**2 for i in data["radial"])
            mask[ranges] = ((-data["half"]<=z)&(z<data["half"]) &
                            (rho2<data["r"]**2)&(rho2>=data["inner"]**2))
        return mask

    def sample(self, lattice):
        axes = [o+(np.arange(n)+f)*p+self.tol*d for o,n,f,p,d in
                zip(self.origin,self.shape,OFFSETS[lattice],self.pitch,DIRECTION)]
        owner = np.zeros(self.shape, np.int32)
        labels = np.full(self.shape, self.bg, "<u4")
        layer = np.zeros(self.shape, bool)
        last = None
        for ix, name in enumerate(self.roots, 1):
            node = self.nodes[name]
            material = self.index[node["material"]]
            if node["priority"] != last:
                layer.fill(False)
                last = node["priority"]
            mask = self.mask(name, axes, lattice)
            require(mask.any(), f"{name} 在 {lattice} 上消失", name, "TOO_THIN", "检查布尔结果、单位与网格")
            shared = (owner!=0) & mask
            if shared.any():
                if "optics" in self.scene:
                    # Independent backstop for transformed contacts, meshes and CSG.
                    # Compare the original material constants before FP32 rounding.
                    for prior in np.unique(owner[shared]):
                        other = self.roots[prior-1]
                        old = self.nodes[other]
                        require(self.materials[old["material"]]["eps_r"] ==
                                self.materials[node["material"]]["eps_r"],
                                f'{other} {str(old.get("name",""))[:72]} 与 {name} {str(node.get("name",""))[:72]} 在 {lattice} 异材重叠',
                                name, "MATERIAL_CONFLICT", "消除重叠后重新检查，不能依赖优先级")
                    conflict = np.zeros_like(shared)
                else:
                    conflict = layer & shared & (labels!=material)
                points = np.argwhere(conflict if conflict.any() else shared)
                others = [self.roots[i-1] for i in np.unique(owner[tuple(points.T)])]
                bounds = [points.min(axis=0).tolist(), points.max(axis=0).tolist()]
                require(not conflict.any(), f"{name} 与 {others} 同优先级异材重叠，{lattice} 索引 {bounds}",
                        name, "MATERIAL_CONFLICT", "指定不同的覆盖优先级或修正位置")
                self.overlap.append(dict(node=name, previous=others, lattice=lattice, ijk=bounds, count=len(points)))
            layer |= mask
            owner[mask], labels[mask] = ix, material
        counts = np.bincount(owner.ravel(), minlength=len(self.roots)+1)
        self.counts[lattice] = dict(zip(self.roots, map(int,counts[1:])))
        for name, count in self.counts[lattice].items():
            if not count:
                self.warnings.append(f"{name} 在 {lattice} 上完全被覆盖，请核对优先级")
        return labels
