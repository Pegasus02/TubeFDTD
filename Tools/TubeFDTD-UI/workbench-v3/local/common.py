"""Shared errors, bounded input and atomic publication for the 2.0 adapter."""
from pathlib import Path, PureWindowsPath
import json
import hashlib
import os
import math
import re


class Fault(Exception):
    def __init__(self, code, message, field="", hint=""):
        self.code, self.message = code, str(message)
        self.field, self.hint = field, hint
        super().__init__(self.message)


def sha(data):
    return hashlib.sha256(data).hexdigest()


def encode(obj):
    return (json.dumps(obj, sort_keys=True, ensure_ascii=False, allow_nan=False,
                       separators=(",", ":")) + "\n").encode("utf8")


def atomic(path, data):
    path = Path(path)
    part = path.with_name(path.name + ".part")
    with part.open("xb") as stream:
        stream.write(data)
        stream.flush()
        os.fsync(stream.fileno())
    if sha(part.read_bytes()) != sha(data):
        raise Fault("HASH", "临时文件写后读回不符", path.name, "检查可用磁盘空间并在新目录中重试")
    os.replace(part, path)


def _object(pairs):
    result = {}
    for k, v in pairs:
        if k in result:
            raise Fault("UNSUPPORTED", "JSON 存在重名字段", k[:64])
        result[k] = v
    return result


def _float(value):
    x = float(value)
    if not math.isfinite(x):
        raise Fault("UNSUPPORTED", "JSON 出现非有限数")
    return x


def decode(raw):
    try:
        return json.loads(raw.decode("utf8"), object_pairs_hook=_object,
                          parse_constant=_float, parse_float=_float)
    except (UnicodeError, RecursionError, ValueError) as exc:
        raise Fault("UNSUPPORTED", "请检查 UTF-8 JSON 格式") from exc


def inside(value, base=None):
    """Resolve a regular file without following links, junctions or drive aliases."""
    if not isinstance(value, str) or not value or len(value) > 1024:
        raise Fault("UNSUPPORTED", "路径为空或过长", "path")
    path = (Path.cwd() if base is None else base).resolve()
    for part in value.split("/"):
        if (not part or part in (".", "..") or part.endswith((".", " ")) or
                re.search(r'[\x00-\x1f\\:<>|"?*]', part) or PureWindowsPath(part).is_reserved()):
            raise Fault("UNSUPPORTED", "路径须在本次目录内且使用正斜杠", "path")
        path = path / part
        try:
            attrs = path.lstat()
        except OSError as exc:
            raise Fault("INCOMPLETE", "缺少工程资源，请重新定位", "path") from exc
        if path.is_symlink() or getattr(attrs, "st_file_attributes", 0) & 1024:
            raise Fault("UNSUPPORTED", "工程资源不允许使用链接", "path")
    if not path.is_file():
        raise Fault("INCOMPLETE", "请指定普通文件", "path")
    return path


def read_limit(path, limit):
    if path.stat().st_size > limit:
        raise Fault("BUDGET", f"文件超过 {limit} 字节，请拆分或简化", "path")
    with path.open("rb") as stream:
        data = stream.read(limit + 1)
    if len(data) > limit:
        raise Fault("BUDGET", "文件在读取时超过限额", "path")
    return data
