"""Windows TubeFDTD backend. Only v1 RPC and exact, short-lived transfer grants."""
import asyncio
import ipaddress
from pathlib import Path
import sys
import time
import logging

sys.path.insert(0, str(Path(__file__).resolve().parent))
import asyncssh as ssh
from storage import HOME, ROOT, MIB, load, decode, encode, private, checked
import service

RPC = "TubeFDTD_Workbench_03/bin/tubectl rpc"
ACCESS = {}
CONFIG = {}
CLIENT = None


def grant(reply):
    now = time.monotonic()
    for path, entry in list(ACCESS.items()):
        if entry[0] < now:
            ACCESS.pop(path, None)
    if "stage" in reply:
        ACCESS[reply["stage"]] = (now + 600, True, {"input.json": MIB, "eps.bin": 64*MIB})
    if "files" in reply:
        ACCESS[reply["dir"]] = (now + 600, False, {k:v[0] for k,v in reply["files"].items()})


def denied(*args, **kwargs):
    raise ssh.SFTPPermissionDenied("TubeFDTD only")


def resolve(raw):
    if raw in (b"", b".", b"/"):
        return "", HOME, None, 0
    name = raw.decode("ascii").removeprefix("/").removesuffix("/")
    if not name or "\\" in name or ":" in name or any(p in ("", ".", "..") for p in name.split("/")):
        denied()
    base = "/".join(name.split("/")[:3])
    item = ACCESS.get(base)
    if not item or item[0] < time.monotonic():
        denied()
    _, upload, files = item
    directory = private(HOME / base)
    if directory.parent not in (ROOT/"uploads", ROOT/"tasks"):
        denied()
    path = HOME / name
    if name == base or (not upload and name == base + "/bundle"):
        return name, private(path), None, 0
    rel = name[len(base)+1:]
    if rel not in files or path.resolve() != path or not path.is_relative_to(directory):
        denied()
    return name, path, upload, files[rel]


class Transfers(ssh.SFTPServer):
    # No underlying unrestricted filesystem methods, links or extensions.
    map_path = reverse_map_path = remove = mkdir = rmdir = rename = posix_rename = denied
    setstat = fsetstat = lsetstat = readlink = link = symlink = open56 = denied
    statvfs = fstatvfs = scandir = denied

    def realpath(self, path):
        return b"/"+resolve(path)[0].encode("ascii")

    def stat(self, path):
        _, file, _, _ = resolve(path)
        return checked(file)

    lstat = stat

    def open(self, path, pflags, attrs):
        _, file, upload, limit = resolve(path)
        if upload is None:
            denied()
        if upload:
            if not pflags & ssh.FXF_WRITE or pflags & (ssh.FXF_READ | ssh.FXF_APPEND):
                denied()
            handle = file.open("xb")
        else:
            if pflags != ssh.FXF_READ:
                denied()
            state = checked(file)
            if state.st_nlink != 1 or state.st_size != limit:
                denied()
            handle = file.open("rb")
        handle.max_bytes = limit
        return handle

    def write(self, file_obj, offset, data):
        if not file_obj.writable() or offset + len(data) > file_obj.max_bytes:
            denied()
        return super().write(file_obj, offset, data)

    def read(self, file_obj, offset, size):
        if not file_obj.readable():
            denied()
        return super().read(file_obj, offset, min(size, MIB))


class OnlyClient(ssh.SSHServer):
    def begin_auth(self, username):
        return True

    def public_key_auth_supported(self):
        return True

    def validate_public_key(self, username, key):
        return username == CONFIG["user"] and key == CLIENT

    def connection_requested(self, *args):
        return False

    def server_requested(self, *args):
        return False


async def rpc(proc):
    if proc.command != RPC:
        proc.exit(126)
        return
    try:
        data = await asyncio.wait_for(read_request(proc.stdin), 12)
        q = decode(data)
        reply = await asyncio.to_thread(service.handle, q)
        if reply.get("ok") and q["op"] in ("fetch", "stage"):
            grant(reply)
    except Exception:
        logging.exception("RPC failed")
        reply = dict(v=1, ok=False, error="PROTOCOL")
    proc.stdout.write(encode(reply))
    proc.exit(0)


async def read_request(stream):
    """Bound memory before decoding the single v1 request."""
    frame = bytearray()
    while len(frame) < 65536:
        block = await stream.read(min(4096, 65536 - len(frame)))
        if not block:
            break
        frame.extend(block)
        if b"\n" in block:
            if frame.count(b"\n") != 1 or not frame.endswith(b"\n"):
                break
            return bytes(frame)
    raise ValueError("Invalid RPC frame")


async def main():
    global CONFIG, CLIENT
    CONFIG = load(ROOT/"endpoint.json")
    CLIENT = ssh.read_public_key(ROOT/"client.pub")
    addr = ipaddress.ip_address(CONFIG["bind"])
    if addr.is_unspecified or addr.is_multicast:
        raise ValueError("specific interface required")
    server = await ssh.listen(str(addr), CONFIG["port"], server_factory=OnlyClient,
        server_host_keys=[str(ROOT/"host_key")], encoding=None, sftp_factory=Transfers,
        process_factory=rpc, allow_pty=False, agent_forwarding=False, x11_forwarding=False,
        password_auth=False, kbdint_auth=False, login_timeout=30, window=131072,
        rdns_lookup=False, gss_host=None, gss_kex=False, gss_auth=False, host_based_auth=False)
    logging.warning("TubeFDTD endpoint ready")
    await server.wait_closed()


if __name__ == "__main__":
    logging.basicConfig(filename=ROOT/"endpoint.log", level=logging.WARNING,
                        format="%(asctime)s %(message)s")
    try:
        asyncio.run(main())
    except Exception:
        logging.exception("Service stopped")
        raise
