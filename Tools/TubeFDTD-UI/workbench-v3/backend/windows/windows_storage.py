"""NTFS primitives for a single-user v1 instance initialized with private ACLs."""
import contextlib
import getpass
import msvcrt
import os
from pathlib import Path
import re
import stat
import time

UID = getpass.getuser().casefold()
OWNER = UID if re.fullmatch("[a-z0-9][a-z0-9._-]{0,63}", UID) else "workbench"
VERSION = "0.3.0-home-win1"


class WindowsStore:
    def __init__(self, root, require):
        self.root = root
        self.require = require

    def checked(self, path):
        path = Path(path)
        state = path.lstat()
        self.require(path.resolve() == path and
                     not (state.st_file_attributes & stat.FILE_ATTRIBUTE_REPARSE_POINT), "PERMISSION")
        return state

    def private(self, path):
        path = Path(path)
        self.require(stat.S_ISDIR(self.checked(path).st_mode), "PERMISSION")
        return path

    def read(self, path, limit=1 << 20):
        state = self.checked(path)
        self.require(stat.S_ISREG(state.st_mode) and state.st_nlink == 1, "PERMISSION")
        self.require(state.st_size <= limit, "BUDGET")
        with open(path, "rb") as stream:
            self.require(os.path.samestat(os.fstat(stream.fileno()), state), "PERMISSION")
            data = stream.read(limit + 1)
        self.require(len(data) <= limit, "BUDGET")
        return data

    def sync_dir(self, path):
        # NTFS has no POSIX directory fsync. Flush each file before renaming.
        self.private(path)

    def publish(self, tmp, path, replace):
        # A transient open handle can also block the first directory rename.
        # Windows rename is create-only. Never retry submission or overwrite a task.
        for retry in range(20):
            try:
                if replace:
                    os.replace(tmp, path)
                else:
                    tmp.rename(path)
                return
            except FileExistsError:
                if replace:
                    raise
                self.require(False, "CONFLICT")
            except PermissionError:
                if not replace:
                    self.require(not os.path.lexists(path), "CONFLICT")
                if retry == 19:
                    raise
                time.sleep(.02)

    @contextlib.contextmanager
    def locked(self):
        self.private(self.root)
        with (self.root/"catalog.lock").open("a+b") as lock:
            lock.seek(0)
            msvcrt.locking(lock.fileno(), msvcrt.LK_LOCK, 1)
            try:
                yield
            finally:
                lock.seek(0)
                msvcrt.locking(lock.fileno(), msvcrt.LK_UNLCK, 1)
