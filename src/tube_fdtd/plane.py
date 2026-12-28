"""Position-aware mode sheets for archived finite traces."""
import math
import numpy as np

from .sampled import SampledPulse


class PlanePulse(SampledPulse):
    """Assign the supplied real waveform to an independently known x plane.

    plane_delta_m = x_waveform - x_sheet. Offset changes the incident
    solution only. The crossing mask and the field grid are untouched.
    Opt-in full precision before the final add, and exact support pruning.
    """
    def __init__(self, *args, plane_delta_m, accurate=False, **kwargs):
        super().__init__(*args, **kwargs)
        shift = float(plane_delta_m)
        if not math.isfinite(shift) or abs(shift) > self.mode.dx/2:
            raise ValueError("waveform plane must be within half a local cell")
        self.delta = shift
        self.accurate = bool(accurate)
        # Last possible nonzero incident time, including the final delayed tap.
        self.stop = min(self.steps, 2+int((self.trace_time[-1]+3*self.lag)/self.mode.dt))

    def taps(self, offset):
        return super().taps(offset - self.delta/self.mode.dx)

    def _rows(self, solver, magnetic):
        if not self.accurate:
            yield from super()._rows(solver, magnetic)
            return
        # Keep the uncentred double table: no cancellation of two rounded
        # modal fields at the weak front. No extra grid-sized allocation.
        from types import SimpleNamespace
        from .broadband import BroadbandPulse
        stub = SimpleNamespace(xp=solver.xp, e=np.empty(0, np.float64),
                               _inv_eps=solver._inv_eps)
        yield from BroadbandPulse._rows(self, stub, magnetic)

    def _apply(self, solver, rows, dest):
        if solver.steps >= self.steps:
            raise ValueError("excitation window exhausted")
        if solver.steps < self.stop or not self.accurate:
            super()._apply(solver, rows, dest)
