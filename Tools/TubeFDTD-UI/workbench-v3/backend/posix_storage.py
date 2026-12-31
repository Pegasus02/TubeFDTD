"""Private, owner-checked POSIX storage for the Slurm service archive."""
import contextlib
import fcntl
import os
import pwd
import stat

UID = os.getuid()
OWNER = pwd.getpwuid(UID).pw_name
VERSION = "0.3.0-r03.2"


class PosixStore:
    def __init__(self, root, require):
        self.root = root
        self.require = require

    def private(self, path):
        st = path.lstat()
        self.require(path.resolve() == path and stat.S_ISDIR(st.st_mode) and
                     st.st_uid == UID and st.st_mode & 0o077 == 0, "PERMISSION")
        return path

    def read(self, path, limit=1 << 20):
        self.require(path.resolve() == path, "PERMISSION")
        with os.fdopen(os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK), "rb") as stream:
            st = os.fstat(stream.fileno())
            self.require(stat.S_ISREG(st.st_mode) and st.st_uid == UID and st.st_nlink == 1,
                         "PERMISSION")
            self.require(st.st_size <= limit, "BUDGET")
            data = stream.read(limit + 1)
            self.require(len(data) <= limit, "BUDGET")
            return data

    def sync_dir(self, path):
        fd = os.open(path, os.O_RDONLY | os.O_DIRECTORY)
        try:
            os.fsync(fd)
        finally:
            os.close(fd)

    def publish(self, tmp, path, replace):
        self.require(replace or not os.path.lexists(path), "CONFLICT")
        os.replace(tmp, path)
        self.sync_dir(path.parent)

    @contextlib.contextmanager
    def locked(self):
        os.umask(0o077)
        self.private(self.root)
        flags = os.O_RDWR | os.O_NOFOLLOW | os.O_CREAT
        with os.fdopen(os.open(self.root / "catalog.lock", flags, 0o600), "r+b") as stream:
            fcntl.lockf(stream, fcntl.LOCK_EX)
            yield
