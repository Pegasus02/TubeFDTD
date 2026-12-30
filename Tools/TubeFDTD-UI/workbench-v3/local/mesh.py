"""Bounded read-only STL/OBJ decoding and common closed-solid checks.

Indices in diagnostics are 1-based, local to the triangulated object. No
welding by distance, hole filling, topology repair or loading of sidecars.
"""
from array import array
from io import BytesIO
import math
from pathlib import Path

import numpy as np

from common import Fault, read_limit


MAX_BYTES = 64 * 1024**2
MAX_TRIANGLES = 1_000_000
MAX_SOLIDS = 256
UNITS = {"nm": 1., "um": 1e3, "mm": 1e6, "m": 1e9}
# Each maps the indicated up vector to +Z by a proper rotation.
UP = {
    "+Z": [[1, 0, 0], [0, 1, 0], [0, 0, 1]],
    "-Z": [[1, 0, 0], [0, -1, 0], [0, 0, -1]],
    "+Y": [[1, 0, 0], [0, 0, -1], [0, 1, 0]],
    "-Y": [[1, 0, 0], [0, 0, 1], [0, -1, 0]],
    "+X": [[0, 0, -1], [0, 1, 0], [1, 0, 0]],
    "-X": [[0, 0, 1], [0, 1, 0], [-1, 0, 0]],
}


def _error(code, msg, field="geometry"):
    hints = {
        "BUDGET": "请分件或简化模型后重试，不会自动降精度。",
        "UNIT_REQUIRED": "请明确选择源文件单位 nm、um、mm 或 m。",
        "NORMAL": "请核对三角面顶点顺序、外法向和内部空腔法向。",
        "SCALE": "请核对源单位和坐标原点，将模型移近原点。",
        "OPEN_SHELL": "请在源软件封闭边界后另存副本。",
    }
    raise Fault(code, msg, field, hints.get(code, "请核对问题位置并从源软件另存闭合三角网格。"))


def _budget(count, maximum, what):
    if count > maximum:
        _error("BUDGET", f"{what} {count} 超过限额 {maximum}")


def _lines(data):
    for line, raw in enumerate(BytesIO(data), 1):
        _budget(len(raw), 1024**2, f"第 {line} 行字节数")
        try:
            text = raw.decode("utf-8-sig" if line == 1 else "utf-8")
        except UnicodeError:
            _error("UNSUPPORTED", f"第 {line} 行并非 UTF-8，或二进制 STL 长度有误")
        if "\0" in text:
            _error("UNSUPPORTED", f"第 {line} 行含空字符，请核对文件格式")
        fields = text.partition("#")[0].split()
        if fields:
            yield line, fields


def _numbers(words, line):
    try:
        values = tuple(float(w) for w in words)
    except ValueError:
        _error("BAD_COORDINATE", f"第 {line} 行数值非法")
    if not all(math.isfinite(x) for x in values):
        _error("BAD_COORDINATE", f"第 {line} 行坐标或法向非有限")
    return values


def _solid(name, unit, vertices, faces, fmt, normals=None):
    if not len(faces):
        _error("EMPTY", f"{name} 没有三角面")
    _budget(len(name), 512, "对象名字符数")
    with np.errstate(over="ignore"):
        vertices = np.asarray(vertices, dtype=np.float64) * UNITS[unit]
    return dict(name=name, parents=[], source_unit=unit, vertices=vertices, faces=faces,
                matrix=np.eye(4), normals=normals, metadata={"format": fmt})


def _stl(path, data, unit):
    # A binary header can start with the word "solid".
    n = int.from_bytes(data[80:84], "little")
    if 84 + 50 * n == len(data):
        _budget(n, MAX_TRIANGLES, "三角面数")
        dtype = [("n", "<f4", 3), ("p", "<f4", (3, 3)), ("attr", "<u2")]
        records = np.frombuffer(data, dtype=dtype, count=n, offset=84)
        return [_solid(path.stem, unit, records["p"].reshape(-1, 3),
                       np.arange(n * 3).reshape(-1, 3), "STL binary",
                       records["n"].astype(float))]
    if b"\0" in data[:512]:
        _budget(n, MAX_TRIANGLES, "STL 声明三角面数")
        _error("INCOMPLETE", f"STL 声明 {n} 面，应有 {84 + n * 50} 字节，实有 {len(data)}")
    lines = iter(_lines(data))
    total = 0
    result = []
    for line, start in lines:
        if start[0].lower() != "solid":
            _error("UNSUPPORTED", f"STL 第 {line} 行缺少 solid 起始记录")
        name = " ".join(start[1:]) or path.stem
        vertices, normals = array("d"), array("d")
        for pos, words in lines:
            if words[0].lower() == "endsolid":
                break
            if len(words) != 5 or [x.lower() for x in words[:2]] != ["facet", "normal"]:
                _error("UNSUPPORTED", f"{name} 第 {pos} 行需要 facet normal 和三维法向")
            total += 1
            _budget(total, MAX_TRIANGLES, "三角面数")
            normals.extend(_numbers(words[2:], pos))
            for want in ("outer loop", "vertex", "vertex", "vertex", "endloop", "endfacet"):
                j, row = next(lines, (pos, []))
                if want == "vertex" and len(row) == 4 and row[0].lower() == want:
                    vertices.extend(_numbers(row[1:], j))
                elif want == "vertex" or " ".join(row).lower() != want:
                    _error("INCOMPLETE", f"{name} 第 {j} 行附近缺少 {want}")
        else:
            _error("INCOMPLETE", f"{name} 自第 {line} 行起缺少 endsolid")
        _budget(len(result) + 1, MAX_SOLIDS, "STL 实体数")
        result.append(_solid(name, unit, np.asarray(vertices).reshape(-1, 3),
                             np.arange(len(vertices) // 3).reshape(-1, 3), "STL ASCII",
                             np.asarray(normals).reshape(-1, 3)))
    return result


def _index(word, size, line):
    try:
        val = int(word)
    except ValueError:
        _error("BAD_INDEX", f"OBJ 第 {line} 行索引非法")
    if not val or abs(val) > size:
        _error("BAD_INDEX", f"OBJ 第 {line} 行索引 {val} 越界，有效条目 {size}")
    return val - 1 if val > 0 else size + val


def _triangulate(points, line):
    """Ear clipping, after checking planarity and simple polygon edges."""
    p = points - points[0]
    extent = np.abs(p).max()
    if extent == 0 or not np.isfinite(extent) or extent > 1e13:
        _error("DEGENERATE", f"OBJ 第 {line} 行多边形跨度异常")
    p /= extent
    normal = np.cross(p, np.roll(p, -1, axis=0))
    axis = normal[np.argmax(np.linalg.norm(normal, axis=1))]
    if np.linalg.norm(axis) <= 1e-13:
        _error("DEGENERATE", f"OBJ 第 {line} 行多边形共线")
    axis /= np.linalg.norm(axis)
    if np.max(np.abs(p @ axis)) > 1e-9:
        _error("UNSUPPORTED", f"OBJ 第 {line} 行多边形不共面，请先三角化")
    q = np.delete(p, np.argmax(np.abs(axis)), axis=1)
    r = np.roll(q, -1, axis=0)
    lo, hi = np.minimum(q, r), np.maximum(q, r)
    tol = 1e-13

    def side(a, b, c):
        ab, ac = b - a, c - a
        return ab[..., 0] * ac[..., 1] - ab[..., 1] * ac[..., 0]

    for i in range(len(q) - 2):
        ids = np.arange(i + 2, len(q) - int(i == 0))
        ids = ids[np.all(np.maximum(lo[ids], lo[i]) <= np.minimum(hi[ids], hi[i]) + tol, axis=1)]
        if not len(ids):
            continue
        if np.any((side(q[i], r[i], q[ids]) * side(q[i], r[i], r[ids]) <= tol**2) &
                  (side(q[ids], r[ids], q[i]) * side(q[ids], r[ids], r[i]) <= tol**2)):
            _error("SELF_INTERSECTION", f"OBJ 第 {line} 行多边形自交，边 {i + 1}")
    sign = np.sign(side(np.zeros(2), q, r).sum())
    remaining = list(range(len(p)))
    while len(remaining) > 3:
        for k, b in enumerate(remaining):
            a, c = remaining[k - 1], remaining[(k + 1) % len(remaining)]
            if side(q[a], q[b], q[c]) * sign <= tol:
                continue
            rest = q[[x for x in remaining if x not in (a, b, c)]]
            if not np.any((side(q[a], q[b], rest) * sign >= -tol) &
                          (side(q[b], q[c], rest) * sign >= -tol) &
                          (side(q[c], q[a], rest) * sign >= -tol)):
                yield a, b, c
                remaining.pop(k)
                break
        else:
            _error("DEGENERATE", f"OBJ 第 {line} 行缺少可分解的简单多边形")
    yield tuple(remaining)


def _obj(path, data, unit):
    coords, normals = array("d"), array("d")
    total = uv = 0
    obj_name, group = path.stem, ()
    groups, objects = {}, []
    for line, words in _lines(data):
        command, tail = words[0], words[1:]
        if command == "o":
            if groups:
                objects.append((obj_name, groups))
                groups = {}
                _budget(len(objects) + 1, MAX_SOLIDS, "OBJ 对象数")
            obj_name, group = " ".join(tail) or path.stem, ()
            _budget(len(obj_name), 512, "对象名字符数")
        elif command == "g":
            _budget(sum(map(len, tail)), 512, "组名字符数")
            group = tuple(tail)
        elif command in ("v", "vn", "vt"):
            values = _numbers(tail, line)
            if command == "vt" and 1 <= len(values) <= 3:
                uv += 1
            elif command == "vn" and len(values) == 3:
                if not any(values):
                    _error("NORMAL", f"OBJ 第 {line} 行显式法向为零")
                normals.extend(values)
            elif command == "v" and (len(values) == 3 or len(values) == 4 and values[3] == 1):
                coords.extend(values[:3])
            else:
                _error("UNSUPPORTED", f"OBJ 第 {line} 行 {command} 坐标维数不符合几何规格")
        elif command == "f":
            if len(tail) < 3:
                _error("DEGENERATE", f"{obj_name} 第 {line} 行面顶点不足")
            _budget(len(tail), 1024, f"第 {line} 行多边形顶点数")
            total += len(tail) - 2
            _budget(total, MAX_TRIANGLES, "三角面数")
            indices, normal_ids = [], []
            for token in tail:
                parts = token.split("/")
                if len(parts) > 3 or not parts[-1]:
                    _error("BAD_INDEX", f"{obj_name} 第 {line} 行面索引格式错误")
                indices.append(_index(parts[0], len(coords) // 3, line))
                if len(parts) > 1 and parts[1]:
                    _index(parts[1], uv, line)
                normal_ids.append(_index(parts[2], len(normals) // 3, line) if len(parts) == 3 else -1)
            if group not in groups:
                _budget(len(groups) + 1, 65536, "OBJ 分组数")
                groups[group] = (array("i"), array("i"))
            faces, vns = groups[group]
            if len(tail) == 3:
                faces.extend(indices)
                vns.extend(normal_ids)
            else:
                points = np.asarray(coords).reshape(-1, 3)[indices]
                for tri in _triangulate(points, line):
                    faces.extend(indices[k] for k in tri)
                    vns.extend(normal_ids[k] for k in tri)
        elif command not in ("usemtl", "mtllib", "s"):
            _error("UNSUPPORTED", f"OBJ 第 {line} 行记录不受支持，请导出仅含面的对象")
    if groups:
        objects.append((obj_name, groups))
    result = []
    vertices = np.asarray(coords).reshape(-1, 3)
    supplied = np.asarray(normals).reshape(-1, 3)
    for name, groups in objects:
        # Groups may label patches or a nested cavity of one shell. Split
        # only independently outward-oriented solids, otherwise retain
        # triangle counts in group order on one object.
        splits = [((g,), np.asarray(fs).reshape(-1, 3), np.asarray(ns).reshape(-1, 3))
                  for g, (fs, ns) in groups.items()]
        if len(splits) > 1 and not all(_closed_group(vertices, fs) for _, fs, _ in splits):
            splits = [(tuple(groups), np.concatenate([s[1] for s in splits]),
                       np.concatenate([s[2] for s in splits]))]
        for labels, fs, ns in splits:
            parent = len(labels) == 1 and bool(labels[0])
            label = " ".join(labels[0]) if parent else name
            vi, fi = np.unique(fs.ravel(), return_inverse=True)
            obj = _solid(label, unit, vertices[vi], fi.reshape(-1, 3), "OBJ")
            obj["parents"] = [name] if parent else []
            obj["metadata"]["groups"] = [
                {"labels": list(g), "triangles": len(groups[g][0]) // 3} for g in labels
            ]
            if np.any(ns >= 0):
                vns = supplied[ns]
                vns[ns < 0] = 0
                obj["normals"] = vns
            _budget(len(result) + 1, MAX_SOLIDS, "OBJ 实体数")
            result.append(obj)
    return result


def _closed_group(vertices, f):
    if len(f) < 4:
        return False
    e = np.stack((f, np.roll(f, -1, axis=1)), axis=-1).reshape(-1, 2)
    _, count = np.unique(np.sort(e, axis=1), axis=0, return_counts=True)
    if not np.all(count == 2):
        return False
    with np.errstate(invalid="ignore", over="ignore"):
        local = vertices[f] - vertices[f[0, 0]]
        return np.einsum("ij,ij->i", local[:, 0], np.cross(local[:, 1], local[:, 2])).sum() > 0


def _topology(faces):
    """Find opposite directed edges, then ensure each vertex has one fan."""
    n = len(faces)
    start, end = faces.ravel(), np.roll(faces, -1, axis=1).ravel()
    edges = np.minimum(start, end).astype(np.int64) * (int(start.max()) + 1) + np.maximum(start, end)
    order = edges.argsort()
    boundaries = np.flatnonzero(np.diff(edges[order])) + 1
    counts = np.diff(np.r_[0, boundaries, len(order)])
    for issue, mask, text in (("NON_MANIFOLD", counts > 2, "非流形边"), ("OPEN_SHELL", counts == 1, "开口边")):
        if np.any(mask):
            edge = np.flatnonzero(mask)[0]
            first = boundaries[edge - 1] if edge else 0
            ids = order[first:first + min(counts[edge], 8)]
            _error(issue, f"{mask.sum()} 条{text}，顶点 {start[ids[0]] + 1}–{end[ids[0]] + 1} "
                   f"位于面 {(ids // 3 + 1).tolist()}")
    left, right = order[::2], order[1::2]
    bad = np.flatnonzero(start[left] == start[right])
    if len(bad):
        k = bad[0]
        _error("NORMAL", f"{len(bad)} 条边法向冲突，面 {left[k] // 3 + 1} 和 {right[k] // 3 + 1}")
    twin = np.empty_like(order)
    twin[left], twin[right] = right, left
    cycle = twin + np.where(twin % 3 == 2, -2, 1)
    roots = np.arange(3 * n)
    for _ in range(int((3 * n).bit_length())):
        roots = np.minimum(roots, roots[cycle])
        cycle = cycle[cycle]
    if np.count_nonzero(roots == np.arange(3 * n)) != int(start.max()) + 1:
        first = np.full(int(start.max()) + 1, 3 * n)
        np.minimum.at(first, start, roots)
        k = np.flatnonzero(roots != first[start])[0]
        _error("NON_MANIFOLD", f"顶点 {start[k] + 1} 有分离面扇，"
               f"面 {k // 3 + 1} 和 {first[start[k]] // 3 + 1}")
    return twin.reshape(-1, 3) // 3


def _candidate_pairs(triangles, tol):
    """Traverse pairs of bounding boxes of a binary spatial partition."""
    lo, hi = triangles.min(axis=1) - tol, triangles.max(axis=1) + tol
    center = (lo + hi) * .5

    def tree(idx):
        a, b = lo[idx].min(axis=0), hi[idx].max(axis=0)
        if len(idx) <= 64:
            return a, b, idx, ()
        mid = len(idx) // 2
        axis = np.ptp(center[idx], axis=0).argmax()
        idx = idx[np.argpartition(center[idx, axis], mid)]
        return a, b, None, (tree(idx[:mid]), tree(idx[mid:]))

    def visit(one, two):
        a, b, i, children = one
        c, d, j, other = two
        if np.any(a > d) or np.any(c > b):
            return
        if children and one is two:
            yield from visit(children[0], children[0])
            yield from visit(children[0], children[1])
            yield from visit(children[1], children[1])
        elif children and (not other or max(b - a) >= max(d - c)):
            for child in children:
                yield from visit(child, two)
        elif other:
            for child in other:
                yield from visit(one, child)
        else:
            ok = np.all(lo[i, None] <= hi[j], axis=2) & np.all(hi[i, None] >= lo[j], axis=2)
            if one is two:
                ok = np.triu(ok, 1)
            u, v = np.nonzero(ok)
            if len(u):
                yield np.stack((i[u], j[v]), axis=1)

    hierarchy = tree(np.arange(len(triangles)))
    chunks, size = [], 0
    for pairs in visit(hierarchy, hierarchy):
        chunks.append(pairs)
        size += len(pairs)
        if size >= 8192:
            yield np.concatenate(chunks).T
            chunks, size = [], 0
    if chunks:
        yield np.concatenate(chunks).T


def _separating_axes(a, b):
    ea, eb = np.roll(a, -1, axis=1) - a, np.roll(b, -1, axis=1) - b
    na, nb = np.cross(ea[:, 0], ea[:, 1]), np.cross(eb[:, 0], eb[:, 1])
    yield na
    yield nb
    for k in range(3):
        # In-plane separating axes are needed for coplanar triangle pairs.
        yield np.cross(na, ea[:, k])
        yield np.cross(nb, eb[:, k])
        for l in range(3):
            yield np.cross(ea[:, k], eb[:, l])


def _intersections(f, t, normals, tol):
    def reject(a, b):
        _error("SELF_INTERSECTION", f"面 {a + 1} 与 {b + 1} 相交或重叠，数值容差 {tol:.3g} nm")

    for i, j in _candidate_pairs(t, tol):
        shared = f[i, :, None] == f[j, None, :]
        count = shared.sum(axis=(1, 2))
        if np.any(count == 3):
            k = np.argmax(count)
            reject(i[k], j[k])
        # Faces sharing an edge can only overlap beyond that edge when
        # coplanar and on the same side, i.e. oppositely oriented normals.
        adjacent = count == 2
        if np.any(adjacent):
            x, y = i[adjacent], j[adjacent]
            dist = np.einsum("ijk,ik->ij", t[y] - t[x, :1], normals[x])
            bad = (np.abs(dist).max(axis=1) <= tol) & ((normals[x] * normals[y]).sum(axis=1) < 0)
            if bad.any():
                k = bad.argmax()
                reject(x[k], y[k])
        keep = count < 2
        if not keep.any():
            continue
        x, y = i[keep], j[keep]
        a, b = t[x] - t[x, :1], t[y] - t[x, :1]
        # If one point is common, only a contact involving either opposite
        # edge can witness an intersection beyond the allowed common point.
        # Project those segments separately onto the same SAT axes.
        common = shared[keep]
        u, v = common.any(axis=2), common.any(axis=1)
        hit_a = np.ones(len(a), dtype=bool)
        hit_b = hit_a.copy()
        for axis in _separating_axes(a, b):
            padding = np.linalg.norm(axis, axis=1) * tol
            pa = np.einsum("ijk,ik->ij", a, axis)
            pb = np.einsum("ijk,ik->ij", b, axis)
            hit_a &= (np.where(u, np.inf, pa).min(axis=1) <= pb.max(axis=1) + padding)
            hit_a &= (np.where(u, -np.inf, pa).max(axis=1) >= pb.min(axis=1) - padding)
            hit_b &= (np.where(v, np.inf, pb).min(axis=1) <= pa.max(axis=1) + padding)
            hit_b &= (np.where(v, -np.inf, pb).max(axis=1) >= pa.min(axis=1) - padding)
            if not hit_a.any() and not hit_b.any():
                break
        if hit_a.any() or hit_b.any():
            k = np.argmax(hit_a | hit_b)
            reject(x[k], y[k])


def _shells(t, neighbors, tol):
    # Pointer jumping on minimum-neighbor labels. A single shell can have
    # arbitrary genus. Disconnected inner shells require opposite winding.
    labels = np.arange(len(t))
    while True:
        update = np.minimum(labels, labels[neighbors].min(axis=1))
        if np.array_equal(labels, update):
            break
        np.minimum.at(labels, labels.copy(), update)
        labels = labels[labels]
    roots = np.unique(labels)
    _budget(len(roots), MAX_SOLIDS * 2, "封闭壳数量")
    shells = []
    for root in roots:
        part = t[labels == root]
        local = part - part[0, 0]
        vol = np.einsum("ij,ij->i", local[:, 0], np.cross(local[:, 1], local[:, 2])).sum() / 6
        if not np.isfinite(vol) or abs(vol) <= tol**3:
            _error("DEGENERATE", f"面 {root + 1} 所在壳体积过小")
        shells.append((root, part, part.min(axis=(0, 1)), part.max(axis=(0, 1)), vol))
    solids = 0
    for root, part, lo, hi, vol in shells:
        depth = 0
        for other, triangles, a, b, _ in shells:
            if root == other or np.any(lo < a) or np.any(hi > b):
                continue
            # Winding at a vertex is unambiguous after intersection checks.
            dirs = triangles - part[0, 0]
            dirs /= np.linalg.norm(dirs, axis=2, keepdims=True)
            det = np.einsum("ij,ij->i", dirs[:, 0], np.cross(dirs[:, 1], dirs[:, 2]))
            dot = (dirs * np.roll(dirs, 1, axis=1)).sum(axis=(1, 2))
            winding = abs(np.arctan2(det, 1 + dot).sum()) / (2 * np.pi)
            if min(abs(winding), abs(winding - 1)) > 1e-6:
                _error("NON_MANIFOLD", f"面 {root + 1} 内外关系不确定，请核对封闭壳")
            depth += round(winding)
        if (vol < 0) != (depth % 2 == 1):
            _error("NORMAL", f"面 {root + 1} 所在壳的法向与嵌套深度 {depth} 不符")
        solids += int(vol > 0)
    return len(roots), solids, sum(float(s[-1]) for s in shells)


def _validate(obj):
    v, f = np.asarray(obj["vertices"], dtype=float), np.asarray(obj["faces"])
    if not len(f) or not len(v):
        _error("EMPTY", "对象没有三角面")
    if v.ndim != 2 or v.shape[1] != 3 or f.ndim != 2 or f.shape[1] != 3:
        _error("BAD_INDEX", "需要三维顶点和三角面")
    if f.dtype.kind not in "iu" or f.min() < 0 or f.max() >= len(v):
        _error("BAD_INDEX", "三角面顶点索引越界")
    invalid = ~np.isfinite(v).all(axis=1)
    if np.any(invalid):
        _error("BAD_COORDINATE", f"顶点 {invalid.argmax() + 1} 非有限")
    scale = np.abs(v).max()
    if scale > 1e12:
        _error("SCALE", f"顶点 {np.abs(v).argmax() // 3 + 1} 坐标绝对值超过 10¹² nm")
    tol = max(1e-12, scale * np.finfo(float).eps * 128)
    # Exact coordinate equality identifies only repeated records, including
    # the three vertex records per facet required by STL.
    v, ids = np.unique(v, axis=0, return_inverse=True)
    f = ids.ravel()[f]
    t = v[f]
    u, w = t[:, 1] - t[:, 0], t[:, 2] - t[:, 0]
    normals = np.cross(u, w)
    area = np.linalg.norm(normals, axis=1)
    bad = area <= tol * np.maximum(np.linalg.norm(u, axis=1), np.linalg.norm(w, axis=1))
    if np.any(bad):
        _error("DEGENERATE", f"退化或零面积面 {(np.flatnonzero(bad)[:8] + 1).tolist()}，共 {bad.sum()} 面")
    normals /= area[:, None]
    supplied = obj.pop("normals", None)
    if supplied is not None:
        bad = ~np.isfinite(supplied).all(axis=-1)
        if np.any(bad):
            _error("NORMAL", f"面 {np.nonzero(bad)[0][0] + 1} 法向非有限")
        if supplied.ndim == 2:
            # STL normals of (0,0,0) indicate unspecified normals.
            length = np.linalg.norm(supplied, axis=1)
            obj["metadata"]["unspecified_normals"] = int(np.count_nonzero(length == 0))
            bad = (supplied * normals).sum(axis=1) < length * .999
        else:
            bad = np.einsum("ik,ijk->ij", normals, supplied) < 0
        if np.any(bad):
            _error("NORMAL", f"面 {np.nonzero(bad)[0][0] + 1} 声明法向与顶点绕序冲突")
    neighbors = _topology(f)
    _intersections(f, t, normals, tol)
    shells, solids, volume = _shells(t, neighbors, tol)
    obj["vertices"], obj["faces"] = v, f
    obj["metadata"].update(shell_count=shells, solid_count=solids, volume_nm3=volume,
                           topology_tolerance_nm=float(tol), triangles=len(f), vertices=len(v))


def read_mesh(path: Path, unit: str | None, up: str, chord_nm: float, handedness="right") -> list[dict]:
    """Read geometry in local nm coordinates with a proper placement matrix."""
    path = Path(path)
    _budget(path.stat().st_size, MAX_BYTES, "源模型字节数")
    if not path.stat().st_size:
        _error("EMPTY", "空模型文件", "path")
    if not isinstance(up, str) or up not in UP or handedness not in ("right", "left"):
        _error("UNSUPPORTED", "请选择上轴 ±X、±Y 或 ±Z 及左右手系", "up")
    if isinstance(chord_nm, bool) or not isinstance(chord_nm, (int, float)) or not 0 < chord_nm < math.inf:
        _error("UNSUPPORTED", "弦差必须为有限正数，单位 nm", "chord_nm")
    ext = path.suffix.lower()
    if ext in (".step", ".stp"):
        from cad import read_step
        objects = read_step(path, unit, chord_nm)
    elif ext in (".stl", ".obj"):
        if not isinstance(unit, str) or unit not in UNITS:
            _error("UNIT_REQUIRED", f"{ext[1:].upper()} 缺少可用长度单位", "unit")
        objects = (_stl if ext == ".stl" else _obj)(path, read_limit(path, MAX_BYTES), unit)
    else:
        _error("UNSUPPORTED", "请导入 STEP/STP、STL 或 OBJ", "path")
    if not objects:
        _error("EMPTY", "文件中没有可赋材的实体")
    _budget(len(objects), MAX_SOLIDS, "对象数")
    _budget(sum(len(o["faces"]) for o in objects), MAX_TRIANGLES, "三角面数")
    rotation = np.eye(4)
    rotation[:3, :3] = UP[up]
    mirror = np.diag([1., -1., 1., 1.])
    solids = 0
    for idx, obj in enumerate(objects):
        try:
            _validate(obj)
            solids += obj["metadata"]["solid_count"]
            _budget(solids, MAX_SOLIDS, "实体数")
            mat = rotation @ obj["matrix"]
            if handedness == "left":
                # Mirror world Y after up alignment. Factor the reflection
                # out of the placement so the UI only needs proper rotations.
                mat = mirror @ mat @ mirror
                obj["vertices"][:, 1] *= -1
                obj["faces"] = obj["faces"][:, [0, 2, 1]]
            world = obj["vertices"] @ mat[:3, :3].T + mat[:3, 3]
            if not np.isfinite(world).all() or np.abs(world).max() > 1e12:
                _error("SCALE", "实例世界坐标非有限或超过 10¹² nm")
            obj["matrix"] = mat
            obj["metadata"].update(up=up, handedness=handedness)
        except Fault as exc:
            raise Fault(exc.code, f"对象 {idx + 1}「{str(obj['name'])[:96]}」{exc.message}",
                        f"objects[{idx}].{exc.field}", exc.hint) from exc
    return objects
