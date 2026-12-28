"""Stable single-precision coordinate change for the modal source only."""
from types import SimpleNamespace

import numpy as np

from .broadband import BroadbandPulse


class CenteredPulse(BroadbandPulse):
    """Rebase almost parallel spatial profiles before rounding source tables.

    Let D be the central profile and w the row weights. Replace
    sum_j w_j F_j by sum_j w_j D + sum_{j!=center} w_j (F_j-D).
    Do the basis change once in double. Each actual injected component
    still takes N products and N-1 additions at the solver precision.
    """

    def _rows(self, solver, magnetic):
        # The base builder needs only the array module, row material and
        # destination dtype. Do not allocate an additional field volume.
        tables = SimpleNamespace(xp=solver.xp, e=np.empty(0,dtype=np.float64),
                                 _inv_eps=solver._inv_eps)
        k = len(self.modes)//2
        for site, field, weights in super()._rows(tables, magnetic):
            # rows can share backing storage on the CPU
            f = field - field[k]
            f[k] = field[k]
            w = weights.copy()
            w[:,k] = weights.sum(axis=1)
            yield site, f.astype(solver.e.dtype), w.astype(solver.e.dtype)
