"""Install side-by-side, verify and atomically activate a release. All jobs retain their own code."""
import argparse
import fcntl
import hashlib
import json
import os
from pathlib import Path
import pwd
import re
import uuid

ROOT = Path.home().resolve()/"TubeFDTD_Workbench_03"
BASE = Path(__file__).resolve().parent
LAUNCHER = b'''#!/bin/sh
set -eu
umask 077
exec /usr/bin/python3 -I -B -X utf8 "$HOME/TubeFDTD_Workbench_03/current/tubectl.py" "$@"
'''


def check(ok):
    if not ok:
        raise SystemExit("Unsafe directory, wrong owner, release or digest")


def own(path):
    check(path.resolve() == path and path.is_dir() and path.stat().st_uid == os.getuid()
          and path.stat().st_mode & 0o077 == 0)


def write(path, raw, mode=0o600):
    tmp = path.with_name("."+uuid.uuid4().hex)
    with tmp.open("xb") as f:
        f.write(raw)
        f.flush()
        os.fsync(f.fileno())
    tmp.chmod(mode)
    tmp.replace(path)


def check_release(path):
    check(path.resolve() == path)
    manifest = json.loads((path/"manifest.json").read_bytes())
    check(manifest["protocol"] == 1 and re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9.-]{1,63}",manifest["release"]))
    names = set(manifest["files"])
    required = {"tubectl.py", "service.py", "node.py", "scheduler.py",
                "local/adapter.json", "storage.py", "bundle.py"}
    # Already installed v1 releases used inline POSIX storage and can be reactivated.
    if path == BASE:
        required.add("posix_storage.py")
    check(required <= names)
    for name, digest in manifest["files"].items():
        p = path/name
        check(name and p.resolve() == p and path in p.parents and p.is_file() and
              hashlib.sha256(p.read_bytes()).hexdigest() == digest)
    return manifest


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--activate", help="switch to an already installed release")
    ap.add_argument("--list", action="store_true")
    args = ap.parse_args()
    os.umask(0o077)
    ROOT.mkdir(exist_ok=True)
    own(ROOT)
    with os.fdopen(os.open(ROOT/"catalog.lock", os.O_RDWR|os.O_NOFOLLOW|os.O_CREAT,0o600),"r+b") as lock:
        fcntl.lockf(lock, fcntl.LOCK_EX)
        for folder in ("releases","tasks","uploads","clients","audit","staging","bin"):
            path = ROOT/folder
            path.mkdir(exist_ok=True)
            own(path)
        releases = ROOT/"releases"
        if args.list:
            print(json.dumps(dict(active=(ROOT/"current").resolve().name,
                                  releases=sorted(p.name for p in releases.iterdir() if not p.name.startswith(".")))))
            return
        if args.activate:
            check(re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9.-]{1,63}",args.activate))
        src = releases/args.activate if args.activate else BASE
        meta = check_release(src)
        dest = releases/meta["release"]
        if not dest.exists():
            tmp = releases/("."+uuid.uuid4().hex)
            tmp.mkdir()
            for name in [*meta["files"],"manifest.json"]:
                p = tmp/name
                p.parent.mkdir(parents=True,exist_ok=True)
                write(p,(src/name).read_bytes(),0o400)
            check(check_release(tmp) == meta)
            tmp.rename(dest)
        own(dest)
        check(check_release(dest) == meta and
              {p.relative_to(dest).as_posix() for p in dest.rglob("*") if not p.is_dir()}
              == set(meta["files"]) | {"manifest.json"})
        info = ROOT/"instance.json"
        account = pwd.getpwuid(os.getuid()).pw_name
        if not info.exists():
            write(info,json.dumps(dict(backend_id=str(uuid.uuid4()), owner=account, uid=os.getuid(),v=1)).encode())
        state = json.loads(info.read_bytes())
        check(state["owner"] == account and state["uid"] == os.getuid() and state["v"] == 1)
        current = ROOT/"current"
        check(not os.path.lexists(current) or current.is_symlink())
        tmp = ROOT/("."+uuid.uuid4().hex)
        tmp.symlink_to(dest.relative_to(ROOT))
        tmp.replace(current)
        write(ROOT/"bin/tubectl",LAUNCHER,0o700)
        print(json.dumps(dict(backend_id=state["backend_id"], active=dest.name, protocol=1)))


if __name__ == "__main__":
    main()
