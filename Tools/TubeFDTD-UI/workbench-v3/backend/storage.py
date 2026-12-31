"""Private v1 storage. Every transition is one immutable event with its snapshot."""
import hashlib
import json
import math
import os
from pathlib import Path
import time
import uuid

MIB = 1 << 20
RELEASE = Path(__file__).resolve().parent
if os.name == "nt":
    from windows_storage import WindowsStore as Store, UID, OWNER, VERSION
    HOME = RELEASE.parents[1]
else:
    from posix_storage import PosixStore as Store, UID, OWNER, VERSION
    HOME = Path.home().resolve()
ROOT = HOME / "TubeFDTD_Workbench_03"


class Refused(Exception):
    pass


# Isolate malformed persistent records at the task boundary on both platforms.
RECORD_ERRORS = (Refused, OSError, ValueError, TypeError, KeyError, IndexError,
                 AttributeError, OverflowError, RecursionError)


def require(condition, code="INCOMPLETE"):
    if not condition:
        raise Refused(code)


def uid(value):
    require(isinstance(value, str) and str(uuid.UUID(value)) == value, "BAD_UUID")
    return value


def sha(raw):
    return hashlib.sha256(raw).hexdigest()


def encode(data, *, ensure_ascii=True):
    return (json.dumps(data, sort_keys=True, allow_nan=False, ensure_ascii=ensure_ascii,
                       separators=(",", ":")) + "\n").encode("utf8")


def decode(raw):
    def pairs(data):
        obj = dict(data)
        require(len(obj) == len(data) and "fixture_only" not in obj, "UNSUPPORTED")
        return obj

    def number(value):
        val = float(value)
        require(math.isfinite(val), "UNSUPPORTED")
        return val
    return json.loads(raw.decode("utf8"), object_pairs_hook=pairs,
                      parse_float=number, parse_constant=number)


_store = Store(ROOT, require)
private, read = _store.private, _store.read
sync_dir, locked = _store.sync_dir, _store.locked
if os.name == "nt":
    checked = _store.checked


def load(path):
    return decode(read(path))


def publish_task(temp, run):
    """Publish once under catalog.lock, before any scheduler call."""
    require(not os.path.lexists(run), "CONFLICT")
    if os.name == "nt":
        _store.publish(temp, run, replace=False)
    else:
        temp.rename(run)
    sync_dir(run.parent)


def save(path, data, replace=False):
    """Write and flush a new sibling before the platform-specific atomic rename."""
    private(path.parent)
    tmp = path.with_name("." + uuid.uuid4().hex)
    stream = tmp.open("xb")
    try:
        with stream:
            stream.write(data if isinstance(data, bytes) else encode(data))
            stream.flush()
            os.fsync(stream.fileno())
        _store.publish(tmp, path, replace)
    finally:
        tmp.unlink(missing_ok=True)


def identity():
    obj = load(ROOT/"instance.json")
    require(obj["owner"] == OWNER and obj["uid"] == UID and obj["v"] == 1, "OWNER")
    uid(obj["backend_id"])
    return obj


def audit(op, actor, outcome, **fields):
    # Do not persist arbitrary request data, SSH details or pairing proof.
    row = dict(at_ns=time.time_ns(), actor=actor, op=op, outcome=outcome, **fields)
    directory = private(ROOT/"audit")
    save(directory / ("%020d-%s.json" % (row["at_ns"], uuid.uuid4().hex)), row)


def task_id(instance, request_id):
    return str(uuid.uuid5(uuid.UUID(instance["backend_id"]), uid(request_id)))


class Journal:
    """Append only under catalog.lock. A staged task becomes visible by one directory rename."""
    def __init__(self, base, instance, actor, initial=None):
        self.path = private(base)
        self.folder = private(base/"events")
        self.instance = instance
        self.actor = actor
        self.rows = []
        self.tail = ""
        if initial is not None:
            self.task = initial
            self.add("accepted")
            return
        try:
            for file in sorted(self.folder.glob("*.json")):
                i = len(self.rows) + 1
                raw = read(file)
                row = decode(raw)
                require(file.name == f"{i:010}.json" and row["seq"] == i and
                        row["previous"] == self.tail and row["task"]["task_id"] == base.name, "GAP")
                self.rows.append(row)
                self.tail = sha(raw)
            require(self.rows, "GAP")
            self.task = self.rows[-1]["task"]
            # A checkpoint may lag after an abrupt exit. It can never be ahead.
            if (base/"cursor").exists():
                anchor = load(base/"cursor")
                require(0 < anchor["seq"] <= len(self.rows) and
                        anchor["sha256"] == sha(encode(self.rows[anchor["seq"]-1])), "GAP")
        except (ValueError, KeyError, IndexError, TypeError) as e:
            raise Refused("GAP") from e
        t = self.task
        require(t["backend_id"] == instance["backend_id"] and t["owner"] == OWNER and
                task_id(instance, t["request_id"]) == base.name, "OWNER")
        require(sha(read(base/"intent.json")) == t["intent_sha256"], "HASH")

    def add(self, kind, updates=None, bump=False, **details):
        i = len(self.rows) + 1
        task = dict(self.task, **(updates or {}))
        if bump:
            task["revision"] += 1
        row = dict(seq=i, at_ns=time.time_ns(), type=kind, actor=self.actor, previous=self.tail,
                   task=task, **details)
        raw = encode(row)
        save(self.folder / f"{i:010}.json", raw)
        self.rows.append(row)
        self.task, self.tail = task, sha(raw)
        save(self.path/"cursor", dict(seq=i, sha256=self.tail), replace=True)
