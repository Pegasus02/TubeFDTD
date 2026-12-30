"""Read an in-memory STEP exchange model with the local, external XCAF component.

The subprocess limit and source digest live in convert.py.  OCCT converts all
representations to micrometres.  Only occurrence matrices are accumulated here,
never the display transform.  The resulting triangles still pass mesh.py.
"""
from contextlib import contextmanager
from importlib.metadata import distributions
import io
import math
import os
from pathlib import Path
import re
import sys

import numpy as np
from common import Fault, read_limit

_KEYS = {"nm": 1., "um": 1000., "mm": 1e6, "m": 1e9}
_PREFIXES = {"StepBasic_spMilli": "mm", "StepBasic_spMicro": "um", "StepBasic_spNano": "nm"}
_VERSION = "8.0.1.2.0"
_ANGLE = 0.1


def _component():
    root = Path(os.environ.get("LOCALAPPDATA", "")) / "TubeFDTD/cad-v2"
    try:
        if not root.is_absolute() or not root.is_dir():
            raise ImportError
        found = {d.name.replace("_", "-").lower(): d.version
                 for d in distributions(path=[str(root)])}
        if any(found.get(package) != _VERSION for package in
               ("cadquery-ocp-novtk", "cadquery-ocp-proxy")):
            raise ImportError
        if str(root) not in sys.path:
            sys.path.insert(0, str(root))
        import OCP
        if not Path(OCP.__file__).resolve().is_relative_to(root.resolve()):
            raise ImportError
        return OCP
    except (ImportError, OSError, RuntimeError) as exc:
        raise Fault("UNSUPPORTED", "STEP 需外置 OCCT 转换器（CPython 3.11 x64）", "path",
                    "按 cad_requirements.txt 将指定版本安装到本机 TubeFDTD/cad-v2，重试导入") from exc


@contextmanager
def _silence():
    """No library diagnostic, embedded path or product name belongs on stdout."""
    from OCP.Message import Message
    messenger = Message.DefaultMessenger_s()
    printers = list(messenger.Printers())
    for printer in printers:
        messenger.RemovePrinter(printer)
    try:
        yield
    finally:
        for printer in printers:
            messenger.AddPrinter(printer)


def _unit_of(ctx, number):
    found = []
    for k in range(1, getattr(ctx, "NbUnits", lambda: 0)() + 1):
        unit = ctx.UnitsValue(k)
        if unit is None or not hasattr(unit, "LengthUnit"):
            continue
        if not hasattr(unit, "Prefix") or unit.Name().name != "StepBasic_sunMetre":
            raise Fault("UNSUPPORTED", f"STEP 表示 {number} 使用非公制长度", "unit",
                        "请将原件导出为 nm、μm、mm 或 m")
        found.append(_PREFIXES.get(unit.Prefix().name) if unit.HasPrefix() else "m")
    if not found:
        return None
    if len(found) != 1 or found[0] is None:
        raise Fault("UNIT_REQUIRED", f"STEP 表示 {number} 单位有冲突或不支持", "unit",
                    "请按 nm、μm、mm 或 m 重新导出")
    return found[0]


def _representations(model, chosen):
    """Track length metadata by representation item, including mixed-unit assemblies."""
    from OCP.StepShape import StepShape_ShapeRepresentation, StepShape_SolidModel
    quantities, by_solid = set(), {}
    if model.NbEntities() == 0 or model.GlobalCheck().NbFails():
        raise Fault("UNSUPPORTED", "STEP 数据区解析失败", "path", "请从源软件重新导出实体")
    for k in range(1, model.NbEntities() + 1):
        if model.IsErrorEntity(k):
            raise Fault("UNSUPPORTED", f"STEP 第 {k} 个实体解析失败", "path",
                        "请核对坐标、实体引用和闭合性")
        item = model.Value(k)
        cls = type(item).__name__
        if any(tag in cls for tag in ("DocumentFile", "ExternalSource", "ExternallyDefined")):
            raise Fault("UNSUPPORTED", f"STEP 第 {k} 项有外部引用", "path",
                        "请将所有零件导出在单份 STEP 内")
        if cls in ("StepShape_OpenShell", "StepShape_ManifoldSurfaceShapeRepresentation"):
            raise Fault("OPEN_SHELL", f"STEP 第 {k} 项为开口壳或未定义内外的曲面", "path",
                        "请在 CAD 中封闭并确认为实体")
        if not isinstance(item, StepShape_ShapeRepresentation):
            continue
        unit = _unit_of(item.ContextOfItems(), k)
        quantities.add(unit)
        for j in range(1, item.NbItems() + 1):
            body = item.ItemsValue(j)
            if isinstance(body, StepShape_SolidModel):
                if by_solid.setdefault(body, unit) != unit:
                    raise Fault("UNIT_REQUIRED", f"STEP 第 {k} 项重复引用的实体单位冲突", "unit")
    if not quantities or None in quantities:
        if len(quantities) > 1:
            raise Fault("UNIT_REQUIRED", "装配中部分上下文缺少单位，无法安全确定逐体比例", "unit",
                        "请在 CAD 中为缺失单位的零件补齐单位后导出")
        if chosen is None:
            raise Fault("UNIT_REQUIRED", "STEP 缺少长度单位", "unit", "请选择原文件长度单位")
        # OCCT reads a unitless context in system units, with scale factor one.
        return {chosen}, {}, _KEYS[chosen], "explicit"
    if chosen is not None and quantities != {chosen}:
        raise Fault("UNIT_REQUIRED", "指定单位与 STEP 长度元数据不一致", "unit",
                    "清除指定单位，按文件内各实体的长度单位导入")
    return quantities, by_solid, 1000., "metadata"


def _name(label, fallback):
    from OCP.TDataStd import TDataStd_Name
    attr = TDataStd_Name()
    if label.FindAttribute(TDataStd_Name.GetID_s(), attr):
        value = attr.Get().ToExtString().strip()
        if len(value) > 512 or any(ord(c) < 32 for c in value):
            raise Fault("UNSUPPORTED", "STEP 标签超过 512 字符或含控制字符", "path")
        return value or fallback
    return fallback


def _explore(shape, kind, exclude=None):
    from OCP.TopExp import TopExp_Explorer
    it = TopExp_Explorer(shape, kind) if exclude is None else TopExp_Explorer(shape, kind, exclude)
    while it.More():
        yield it.Current()
        it.Next()


def _location(location, factor):
    trsf = location.Transformation()
    result = np.eye(4)
    result[:3, :] = [[trsf.Value(i, j) for j in range(1, 5)] for i in range(1, 4)]
    result[:3, 3] *= factor
    if not np.isfinite(result).all() or np.linalg.det(result[:3, :3]) <= 0:
        raise Fault("UNSUPPORTED", "STEP 装配含不可用的实例变换", "transform",
                    "请将镜像或异常缩放固化至实体后导出")
    return result


def _triangles(solid, factor, chord, budget, tag):
    from OCP.BRep import BRep_Tool
    from OCP.BRepCheck import BRepCheck_Analyzer
    from OCP.BRepMesh import BRepMesh_IncrementalMesh
    from OCP.IMeshData import IMeshData_Reused
    from OCP.TopAbs import TopAbs_FACE, TopAbs_SHELL, TopAbs_FORWARD, TopAbs_REVERSED
    from OCP.TopLoc import TopLoc_Location
    from OCP.TopoDS import TopoDS

    for number, shell in enumerate(_explore(solid, TopAbs_SHELL), 1):
        if not BRep_Tool.IsClosed_s(shell):
            raise Fault("OPEN_SHELL", f"{tag} 第 {number} 个壳不闭合", "path", "请先修复开口")
    check = BRepCheck_Analyzer(solid, True)
    if not check.IsValid():
        bad = [k for k, f in enumerate(_explore(solid, TopAbs_FACE), 1) if not check.IsValid(f)]
        raise Fault("OPEN_SHELL", f"{tag} 边界表示无效，异常面 {bad[:8]}，请检查壳和边连接", "path")
    if chord / factor < 1.e-7:
        raise Fault("TOO_THIN", f"{tag} 弦差小于转换器可解析长度", "chord_nm",
                    "请核对源文件单位并适当调整弦差")
    mesher = BRepMesh_IncrementalMesh(solid, chord / factor, False, _ANGLE, False)
    # An identical referenced definition may legitimately reuse its facets.
    if not mesher.IsDone() or (mesher.GetStatusFlags() & ~int(IMeshData_Reused)):
        raise Fault("UNSUPPORTED", f"{tag} 三角化未完整完成（状态 {mesher.GetStatusFlags()}）",
                    "path", "请检查曲面和边界精度")
    vertices, faces, max_deflection = [], [], 0.
    for k, raw in enumerate(_explore(solid, TopAbs_FACE), 1):
        face, loc = TopoDS.Face(raw), TopLoc_Location()
        mesh = BRep_Tool.Triangulation_s(face, loc)
        if mesh is None or not mesh.NbTriangles() or face.Orientation() not in (TopAbs_FORWARD, TopAbs_REVERSED):
            raise Fault("OPEN_SHELL", f"{tag} 第 {k} 面缺少定向三角网格", "path")
        if len(faces) + mesh.NbTriangles() > budget:
            raise Fault("BUDGET", f"{tag} 第 {k} 面超出 100 万三角面预算", "path", "请分件或简化")
        actual = mesh.Deflection() * factor
        if not math.isfinite(actual) or actual > chord:
            raise Fault("UNSUPPORTED", f"{tag} 第 {k} 面报告弦差 {actual:g} nm，超过 {chord:g} nm",
                        "chord_nm", "请提高原 CAD 曲面精度")
        max_deflection = max(max_deflection, actual)
        offset = len(vertices) - 1
        trsf = loc.Transformation()
        vertices.extend(mesh.Node(i).Transformed(trsf).Coord() for i in range(1, mesh.NbNodes()+1))
        reverse = face.Orientation() == TopAbs_REVERSED
        for i in range(1, mesh.NbTriangles()+1):
            a, b, c = mesh.Triangle(i).Get()
            faces.append((a + offset, (c if reverse else b) + offset, (b if reverse else c) + offset))
    if not faces:
        raise Fault("EMPTY", f"{tag} 无面可离散", "path")
    xyz = np.array(vertices, np.float64) * factor
    if not np.isfinite(xyz).all() or np.max(np.abs(xyz)) > 1e12:
        raise Fault("BAD_COORDINATE", f"{tag} 存在非法或过大坐标", "path", "请核对单位")
    # OCCT triangulates B-rep faces separately. Share floating-point copies of
    # seam vertices to roundoff only. Never patch a missing face or open edge.
    tolerance = max(1e-10, np.max(np.abs(xyz)) * np.finfo(float).eps * 32)
    _, idx, ids = np.unique(np.rint(xyz/tolerance), axis=0, return_index=True, return_inverse=True)
    return xyz[idx], ids.ravel()[np.asarray(faces)], float(tolerance), max_deflection


def _read(data, chosen, chord_nm, ocp):
    from OCP.IFSelect import IFSelect_RetDone
    from OCP.STEPCAFControl import STEPCAFControl_Reader
    from OCP.TCollection import TCollection_ExtendedString
    from OCP.TDF import TDF_Label
    from OCP.TDocStd import TDocStd_Document
    from OCP.TopAbs import TopAbs_FACE, TopAbs_SOLID, TopAbs_EDGE
    from OCP.XCAFDoc import XCAFDoc_DocumentTool, XCAFDoc_ShapeTool as Tool
    from OCP.collections import Sequence_TDF_Label

    reader = STEPCAFControl_Reader()
    reader.SetNameMode(True)
    if reader.ReadStream("input.step", io.BytesIO(data)) != IFSelect_RetDone:
        raise Fault("UNSUPPORTED", "STEP 语法错误或数据区为空", "path", "请导出单文件 STEP 实体")
    core = reader.ChangeReader()
    units, by_solid, factor, basis = _representations(core.StepModel(), chosen)
    core.SetSystemLengthUnit(.001)  # mm per OCCT coordinate
    doc = TDocStd_Document(TCollection_ExtendedString("BinXCAF"))
    XCAFDoc_DocumentTool.SetLengthUnit_s(doc, 1e-6)  # m per coordinate
    if not reader.Transfer(doc):
        raise Fault("OPEN_SHELL", "STEP 不能转为有效实体", "path", "请检查实体与装配引用")
    tr = core.WS().TransferReader()
    # XCAF can report a successfully transferred shape after silently changing
    # e.g. the orientation of a shell. Never consume that repaired geometry.
    checks = tr.LastCheckList()
    checks.Start()
    while checks.More():
        check = checks.Value()
        if check.NbFails() or check.NbWarnings():
            oriented = any("orient" in check.CWarning(i).lower() for i in range(1, check.NbWarnings()+1))
            issue = "法向或绕序不一致" if oriented else "存在转换警告或错误"
            raise Fault("NORMAL" if oriented else "UNSUPPORTED",
                        f"STEP 实体 {checks.Number()} {issue}，未采用自动修复结果", "path",
                        "请在 CAD 中复核并另存封闭实体")
        checks.Next()
    st = XCAFDoc_DocumentTool.ShapeTool_s(doc.Main())
    roots = Sequence_TDF_Label()
    st.GetFreeShapes(roots)
    if roots.IsEmpty():
        raise Fault("EMPTY", "STEP 没有可放置的根实体", "path")
    parts = []
    remaining = 1_000_000

    def visit(label, parents, world, chain, ancestors):
        nonlocal remaining
        if len(ancestors) >= 64:
            raise Fault("BUDGET", "STEP 装配深度超过 64 层，请简化层级", "path")
        target = TDF_Label()
        reference = Tool.GetReferredShape_s(label, target)
        if not reference:
            target = label
        if any(a.IsEqual(target) for a in ancestors):
            raise Fault("UNSUPPORTED", "STEP 装配含循环引用", "path")
        name = _name(target, f"part-{target.Tag()}")
        instance = _name(label, name) if reference else name
        local = _location(Tool.GetLocation_s(label), factor) if reference else np.eye(4)
        world = world @ local
        chain = chain + [dict(name=instance, definition=name, tag=label.Tag(), local_nm=local.tolist())]
        if Tool.IsAssembly_s(target):
            children = Sequence_TDF_Label()
            if not Tool.GetComponents_s(target, children) or children.IsEmpty():
                raise Fault("EMPTY", f"STEP 装配「{instance}」无零件", "path")
            for kid in children:
                visit(kid, parents+[instance], world, chain, ancestors+[target])
            return
        shape = Tool.GetShape_s(target)
        if shape.IsNull() or any(next(_explore(shape, k, TopAbs_SOLID), None) is not None
                                 for k in (TopAbs_FACE, TopAbs_EDGE)):
            raise Fault("OPEN_SHELL", f"STEP「{instance}」有孤立曲面或边", "path",
                        "请在 CAD 中确认封闭实体并移除辅助曲面和线")
        solids = list(_explore(shape, TopAbs_SOLID))
        if not solids:
            raise Fault("OPEN_SHELL", f"STEP「{instance}」不是封闭实体", "path")
        if len(parts) + len(solids) > 256:
            raise Fault("BUDGET", f"STEP「{instance}」超过 256 实体限额，请分件导入", "path")
        for i, solid in enumerate(solids, 1):
            tag = f"STEP「{instance}」实体 {i}"
            source = (next(iter(units)) if len(units) == 1 else
                      by_solid.get(tr.EntityFromShapeResult(solid, 1)))
            if source is None:
                raise Fault("UNIT_REQUIRED", f"{tag} 无法关联其原始长度上下文", "unit",
                            "请按统一长度单位重新导出装配")
            chord = chord_nm / np.linalg.norm(world[:3, :3], ord=2)
            verts, faces, tolerance, deviation = _triangles(solid, factor, chord, remaining, tag)
            remaining -= len(faces)
            metadata = dict(format="STEP", converter="OCCT/XCAF", ocp=ocp.__version__,
                            distribution=_VERSION, unit_basis=basis, file_units=sorted(units),
                            chain=chain, solid_index=i-1, chord_nm=float(chord), angle_rad=_ANGLE,
                            occt_reported_deflection_nm=deviation, seam_bin_nm=tolerance)
            parts.append(dict(name=instance if len(solids)==1 else f"{instance} {i}",
                              parents=parents if len(solids)==1 else parents+[instance],
                              source_unit=source, vertices=verts, faces=faces, matrix=world,
                              metadata=metadata))
    for root in roots:
        visit(root, [], np.eye(4), [], [])
    return parts


def read_step(path: Path, unit: str | None, chord_nm: float) -> list[dict]:
    if unit is not None and (not isinstance(unit, str) or unit not in _KEYS):
        raise Fault("UNIT_REQUIRED", "STEP 单位应取 nm、um、mm、m 或按文件元数据", "unit")
    if not math.isfinite(chord_nm) or chord_nm <= 0:
        raise Fault("UNSUPPORTED", "弦差应为正数，单位 nm", "chord_nm")
    data = read_limit(path, 64 << 20)
    if not data.strip():
        raise Fault("EMPTY", "STEP 文件为空", "path")
    if re.search(rb"\b(DOCUMENT_FILE|EXTERNAL_SOURCE|EXTERNAL_IDENTIFICATION_ASSIGNMENT|REFERENCE|ANCHOR)\s*[(;]", data, re.I):
        raise Fault("UNSUPPORTED", "仅支持无外部引用的单文件 STEP", "path", "请内嵌全部零件")
    if not re.search(rb"END-ISO-10303-21\s*;\s*$", data, re.I):
        raise Fault("INCOMPLETE", "STEP 结束标记缺失", "path", "请重新导出完整 STEP 文件")
    ocp = _component()
    try:
        with _silence():
            return _read(data, unit, chord_nm, ocp)
    except (MemoryError, Fault):
        raise
    except Exception as exc:
        raise Fault("UNSUPPORTED", f"STEP 实体转换失败（{type(exc).__name__}）", "path",
                    "请核查源文件的单位和实体拓扑，并导出独立 STEP") from exc
