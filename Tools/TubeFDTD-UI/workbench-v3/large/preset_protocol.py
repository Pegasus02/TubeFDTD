"""Wire format for the fixed ring preset, shared by the client and manager.

The ordinary v1 worker and result reader do not import this module.
"""
import json
import re

MIB = 1024 * 1024
SUMMARY_BYTES = 8 * MIB
LOG_BYTES = MIB
METADATA_BYTES = 64 * 1024
ARCHIVE_BYTES = 9 * MIB
FETCH_BYTES = 12 * MIB
JOB = r"[1-9][0-9]{0,19}"
ACCOUNT = r"[A-Za-z0-9_][A-Za-z0-9_.-]{0,63}"
PIN = r"[0-9a-f]{64}"
LABEL = r"(?:ring|e189)_[a-f0-9]{16}"
LOGS = frozenset(("events.jsonl", "job.log"))
# Priority matters when the complete summary would exceed the budget.
FILES = ("intent.json", "progress.json", "summary.json", "model.json", "validation.json",
         "memory.json", "events.jsonl", "job.log", "traces.npz")
LISTS = ("included", "truncated", "skipped", "missing")


def arguments(args):
    if not args or args[0] not in ("status", "logs", "submit", "fetch", "cancel"):
        raise ValueError("操作无效")
    if args[0] == "cancel":
        if len(args) == 2 and re.fullmatch(JOB, args[1]):
            return args[0], args[1]
    elif len(args) == 1:
        return args[0], ""
    raise ValueError("仅取消操作接受十进制作业号")


def limit_for(name, remaining):
    if name in LOGS:
        return min(remaining, LOG_BYTES)
    return remaining if name in FILES else METADATA_BYTES


def _unique(pairs):
    result = {}
    for key, value in pairs:
        if key in result:
            raise ValueError("JSON 含重复字段")
        result[key] = value
    return result


def object_from(data):
    """Reject ambiguous configuration, job identity and manifest fields."""
    obj = json.loads(data, object_pairs_hook=_unique)
    if not isinstance(obj, dict):
        raise ValueError("需要 JSON 对象")
    return obj
