"""Private POSIX shared storage. Every transition is one immutable event with its snapshot."""
import contextlib
import fcntl
import hashlib
import json
import math
import os
from pathlib import Path
import pwd
import re
import stat
import time
import uuid

MIB = 1 << 20
HOME = Path.home().resolve()
ROOT = HOME / "TubeFDTD_Workbench_03"
UID = os.getuid()
OWNER = pwd.getpwuid(UID).pw_name
VERSION = "0.3.0-r03.2"
RELEASE = Path(__file__).resolve().parent


class Refused(Exception):
    pass


def require(condition, code="INCOMPLETE"):
    if not condition:
        raise Refused(code)


def uid(value):
    require(isinstance(value, str) and str(uuid.UUID(value)) == value, "BAD_UUID")
    return value


def sha(raw):
    return hashlib.sha256(raw).hexdigest()


def encode(data):
    return (json.dumps(data, sort_keys=True, allow_nan=False, separators=(",", ":")) + "\n").encode()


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


def private(path):
    st = path.lstat()
    require(path.resolve() == path and stat.S_ISDIR(st.st_mode) and
            st.st_uid == UID and st.st_mode & 0o077 == 0, "PERMISSION")
    return path


def read(path, limit=MIB):
    require(path.resolve() == path, "PERMISSION")
    with os.fdopen(os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK), "rb") as f:
        st = os.fstat(f.fileno())
        require(stat.S_ISREG(st.st_mode) and st.st_uid == UID and st.st_nlink == 1, "PERMISSION")
        require(st.st_size <= limit, "BUDGET")
        data = f.read(limit + 1)
        require(len(data) <= limit, "BUDGET")
        return data


def load(path):
    return decode(read(path))


def sync_dir(path):
    fd = os.open(path, os.O_RDONLY | os.O_DIRECTORY)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def save(path, data, replace=False):
    tmp = path.with_name("." + uuid.uuid4().hex)
    with tmp.open("xb") as f:
        f.write(data if isinstance(data, bytes) else encode(data))
        f.flush()
        os.fsync(f.fileno())
    require(replace or not os.path.lexists(path), "CONFLICT")
    os.replace(tmp, path)
    sync_dir(path.parent)


@contextlib.contextmanager
def locked():
    os.umask(0o077)
    private(ROOT)
    with os.fdopen(os.open(ROOT/"catalog.lock", os.O_RDWR | os.O_NOFOLLOW | os.O_CREAT, 0o600), "r+b") as f:
        fcntl.lockf(f, fcntl.LOCK_EX)
        yield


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
