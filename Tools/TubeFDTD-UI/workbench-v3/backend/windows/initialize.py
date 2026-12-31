"""Initialize the instance under HOME/releases/<release>, using private NTFS ACLs."""
import argparse
import ipaddress
import json
import os
from pathlib import Path
import subprocess
import sys
import uuid
sys.path.insert(0, str(Path(__file__).resolve().parent))
import asyncssh
from storage import ROOT, UID, OWNER, RELEASE, identity, save, load, require, read, sha


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--bind", default="127.0.0.1", type=ipaddress.ip_address)
    ap.add_argument("--port", required=True, type=int)
    ap.add_argument("--pub", type=Path, required=True)
    opt = ap.parse_args()
    require(RELEASE.parent.name == "releases" and os.name == "nt")
    require(not opt.bind.is_unspecified and not opt.bind.is_multicast and 1024 <= opt.port <= 65535)
    manifest = load(RELEASE/"manifest.json")
    require(manifest["protocol"] == 1 and manifest["release"] == RELEASE.name)
    require({"windows_storage.py", "scheduler.py", "storage.py", "winqueue.py", "service.py",
             "endpoint.py", "initialize.py", "tubectl.py", "bundle.py", "local/adapter.json"}
            <= manifest["files"].keys())
    for path, digest in manifest["files"].items():
        require((RELEASE/path).resolve().is_relative_to(RELEASE), "PERMISSION")
        require(sha(read(RELEASE/path, 8<<20)) == digest, "HASH")
    key = asyncssh.read_public_key(opt.pub).export_public_key("openssh")
    ROOT.mkdir(exist_ok=True)
    require(ROOT.resolve()==ROOT)
    user = subprocess.check_output(["whoami.exe"], text=True).strip()
    subprocess.run(["icacls.exe", str(ROOT), "/inheritance:r", "/grant:r",
                    user+":(OI)(CI)F", "*S-1-5-18:(OI)(CI)F"], check=True,
                    stdout=subprocess.DEVNULL)
    for sub in ("tasks","uploads","staging","clients","audit"):
        (ROOT/sub).mkdir(exist_ok=True)
    if not (ROOT/"instance.json").exists():
        save(ROOT/"instance.json",dict(v=1,owner=OWNER,uid=UID,backend_id=str(uuid.uuid4())))
    if not (ROOT/"host_key").exists():
        save(ROOT/"host_key",asyncssh.generate_private_key("ssh-ed25519").export_private_key())
    if not (ROOT/"client.pub").exists():
        save(ROOT/"client.pub",key)
    require(read(ROOT/"client.pub")==key, "different client key")
    host = asyncssh.read_private_key(ROOT/"host_key")
    settings = dict(user=OWNER,bind=str(opt.bind),port=opt.port)
    save(ROOT/"endpoint.json",settings,replace=True)
    print(json.dumps(dict(**identity(),fingerprint=host.get_fingerprint("sha256"),
                          host_pub=host.export_public_key().decode().strip(),
                          port=opt.port,release=RELEASE.name)))


if __name__ == "__main__":
    main()
