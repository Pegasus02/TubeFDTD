"""v1 scheduler interface for the Windows service archive only."""
import os

if os.name != "nt":
    raise RuntimeError("The Windows workstation queue requires Windows")

from winqueue import PYTHON, Stop, capabilities, prepare, submit, inspect_job, cancel

__all__ = ["PYTHON", "Stop", "capabilities", "prepare", "submit", "inspect_job", "cancel"]
